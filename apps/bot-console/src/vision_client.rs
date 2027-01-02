//! 视觉推理客户端（纯 Rust 进程内实现：PP-OCRv6 + YOLO26n）。
//!
//! 彻底移除外部 `vision-svc.exe` 子进程、`onnxruntime.dll` 动态库、命名管道与共享内存：
//! - OCR：`pure-onnx-ocr`（基于纯 Rust `tract` 推理引擎，直接加载 `v6-tiny/` 或 `v6/` `.onnx` 模型）
//! - YOLO：`tract-onnx`（直接加载 `yolo/yolo26n.onnx`，640×640 letterbox 推理）
//! - 异步执行：单条常驻后台工作线程 `vision-worker`，零进程间通信、零 DLL 释放、零子进程内存开销。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ort_ocr::{OcrRoi, OrtOcrEngine};
use pure_onnx_ocr::{OcrEngine, OcrEngineBuilder};
use serde::Deserialize;
use tract_onnx::prelude::*;

/// 判断当前主机是否适合对关键 OCR 线程启用 EcoQoS 节能调度：
/// 仅在逻辑核心数 ≥ 8（现代多核 / 混合大小核 CPU）时启用；
/// 4~6 核老 CPU（如 7 代 Intel 四核）在运行游戏时启用 BELOW_NORMAL + EXECUTION_SPEED
/// 容易让 OCR 线程被调度器饿死，引发 300ms~数秒长尾延迟。
fn should_enable_ocr_eco_qos() -> bool {
    std::thread::available_parallelism()
        .map(|n| n.get() >= 8)
        .unwrap_or(false)
}

/// Windows 后台推理线程节能调度：降低线程优先级 + 启用 EcoQoS（自动调度至 E-Core，
/// 绝对不抢占游戏主线程与用户前台操作）。
#[cfg(windows)]
fn apply_background_eco_qos() {
    #[repr(C)]
    struct ThreadPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    const THREAD_POWER_THROTTLING: i32 = 3; // ThreadPowerThrottling
    const THREAD_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    const THREAD_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(hthread: isize, npriority: i32) -> i32;
        fn SetThreadInformation(
            hthread: isize,
            thread_information_class: i32,
            thread_information: *const std::ffi::c_void,
            thread_information_size: u32,
        ) -> i32;
    }

    unsafe {
        let th = GetCurrentThread();
        let _ = SetThreadPriority(th, THREAD_PRIORITY_BELOW_NORMAL);
        let state = ThreadPowerThrottlingState {
            version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        };
        let _ = SetThreadInformation(
            th,
            THREAD_POWER_THROTTLING,
            (&state as *const ThreadPowerThrottlingState).cast(),
            std::mem::size_of::<ThreadPowerThrottlingState>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn apply_background_eco_qos() {}

/// 单次 OCR 在飞超过该秒数仍无回包，才允许提交替换请求（避免老 CPU 高负载 4~10s 长尾被误覆盖丢包）。
const OCR_PENDING_REPLACE_SECS: u64 = 15;

/// YOLO 最低置信度门槛（对齐正式版 `YoloConfig.ClassifyScore = 0.45`）。
pub const YOLO_MIN_SCORE: f32 = 0.45;
const YOLO_INPUT_SIZE: usize = 640;

/// 一个 YOLO 检测框（类别 id + 置信度 + 归一化坐标）。
#[derive(Debug, Clone, Deserialize)]
pub struct VisionDet {
    /// 类别编号（对应 `models/yolo/classes.txt`：0=player_card, 1=btn_back,
    /// 2=btn_confirm, 3=coin_bar, 4=main_menu, 5=item_row）。
    pub c: usize,
    pub s: f32,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
}

/// 一个识别出的词（归一化左上角坐标 + 宽高 + 置信度）。
#[derive(Debug, Clone, Deserialize)]
pub struct VisionWord {
    pub t: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub s: f32,
}

impl VisionWord {
    /// 转成引擎的 OCR 快照词（将左上角归一化坐标转为中心坐标 `(cx, cy)`）。
    pub fn to_snapshot(&self) -> bot_engine::OcrSnapshotWord {
        bot_engine::OcrSnapshotWord {
            text: self.t.clone(),
            x: (self.x + self.w * 0.5) as f64,
            y: (self.y + self.h * 0.5) as f64,
            w: self.w as f64,
            h: self.h as f64,
        }
    }
}

/// 视觉服务状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionState {
    Stopped,
    Starting,
    Ready,
    Failed(String),
}

struct RawFrame {
    bgra: Vec<u8>,
    w: u32,
    h: u32,
}

/// 统一 OCR 后端：优先进程内 ONNX Runtime（AVX2/oneDNN 极速 + 语义 ROI 裁剪），
/// 不可用时自动退回纯 Rust `pure-onnx-ocr`（零配置无缝兜底）。
enum OcrBackend {
    Ort(OrtOcrEngine),
    Tract(OcrEngine),
}

impl OcrBackend {
    fn backend_label(&self) -> &'static str {
        match self {
            Self::Ort(_) => "ORT(onnxruntime.dll)",
            Self::Tract(_) => "tract(pure-rust)",
        }
    }

    fn run_roi(&self, frame: &RawFrame, roi: OcrRoi) -> Result<Vec<VisionWord>, String> {
        match self {
            Self::Ort(ort) => ort.run_bgra_roi(&frame.bgra, frame.w, frame.h, roi),
            Self::Tract(engine) => {
                // 对 tract 路径同样应用语义 ROI 裁剪，并把坐标映射回整帧归一化空间
                let (rx0, ry0, rx1, ry1) = roi.norm_rect();
                let fw = frame.w;
                let fh = frame.h;
                let cx = ((rx0 * fw as f32).floor() as u32).min(fw.saturating_sub(1));
                let cy = ((ry0 * fh as f32).floor() as u32).min(fh.saturating_sub(1));
                let cx1 = ((rx1 * fw as f32).ceil() as u32).clamp(cx + 1, fw);
                let cy1 = ((ry1 * fh as f32).ceil() as u32).clamp(cy + 1, fh);
                let cw = cx1 - cx;
                let ch = cy1 - cy;
                let Some(img) = bgra_crop_to_dynamic_rgb(frame, cx, cy, cw, ch) else {
                    return Ok(Vec::new());
                };
                let res = engine
                    .run_from_image(&img)
                    .map_err(|e| format!("tract OCR 推理失败：{e}"))?;
                let mut words = ocr_results_to_words(res, cw, ch);
                if roi != OcrRoi::Full {
                    let sx = cw as f32 / fw.max(1) as f32;
                    let sy = ch as f32 / fh.max(1) as f32;
                    let ox = cx as f32 / fw.max(1) as f32;
                    let oy = cy as f32 / fh.max(1) as f32;
                    for w in &mut words {
                        w.x = (ox + w.x * sx).clamp(0.0, 1.0);
                        w.y = (oy + w.y * sy).clamp(0.0, 1.0);
                        w.w = (w.w * sx).min(1.0);
                        w.h = (w.h * sy).min(1.0);
                    }
                }
                Ok(words)
            }
        }
    }
}

/// 单槽最新帧邮箱：永远只保留最新一帧 + 目标语义 ROI，彻底杜绝队列积压；
/// OCR 与 YOLO 各自独立拥有邮箱与线程，互不阻塞。
#[derive(Default)]
struct MailboxState {
    pending: Option<(Arc<RawFrame>, OcrRoi, u64)>,
    shutdown: bool,
}

struct FrameMailbox {
    state: Mutex<MailboxState>,
    cv: Condvar,
}

impl FrameMailbox {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MailboxState::default()),
            cv: Condvar::new(),
        })
    }

    fn post(&self, frame: Arc<RawFrame>, roi: OcrRoi, request: u64) -> bool {
        if let Ok(mut g) = self.state.lock() {
            if !g.shutdown {
                g.pending = Some((frame, roi, request));
                self.cv.notify_one();
                return true;
            }
        }
        false
    }

    fn take_blocking(&self) -> Option<(Arc<RawFrame>, OcrRoi, u64)> {
        let mut g = self.state.lock().ok()?;
        loop {
            if g.shutdown {
                return None;
            }
            if let Some(f) = g.pending.take() {
                return Some(f);
            }
            g = self.cv.wait(g).ok()?;
        }
    }

    fn shutdown(&self) {
        if let Ok(mut g) = self.state.lock() {
            g.shutdown = true;
            g.pending = None;
            self.cv.notify_all();
        }
    }
}

enum VisionReply {
    Ocr(u64, Vec<VisionWord>, u32, u32),
    Detect(u64, Vec<VisionDet>, f64),
    Log(String),
}

type YoloPlan = Arc<tract_onnx::prelude::TypedRunnableModel>;

enum YoloBackend {
    Ort(Mutex<ort::session::Session>),
    Tract {
        plan: YoloPlan,
        executor: tract_onnx::tract_core::tract_linalg::multithread::Executor,
    },
}

struct YoloRunner {
    backend: YoloBackend,
}

impl YoloRunner {
    /// 优先用进程内 ONNX Runtime（~30~50ms/帧，比纯 Rust tract 快 30~60 倍）；
    /// 不可用时自动无缝回落到 tract-onnx。
    fn load(model_path: &Path, threads: usize) -> Result<Self, String> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        if let Ok(dll_path) = crate::embedded::ensure_ort_dll(&exe_dir) {
            if let Ok(env) = crate::ort_ocr::shared_ort_env(&dll_path) {
                let ort_res: Result<ort::session::Session, String> = (|| {
                    let mut b = ort::session::Session::builder(&env)
                        .map_err(|e| e.to_string())?
                        .with_optimization_level(
                            ort::session::builder::GraphOptimizationLevel::Level3,
                        )
                        .map_err(|e| e.to_string())?
                        .with_intra_threads(threads.max(1))
                        .map_err(|e| e.to_string())?
                        .with_inter_threads(1)
                        .map_err(|e| e.to_string())?
                        .with_memory_pattern(true)
                        .map_err(|e| e.to_string())?;
                    b.commit_from_file(model_path).map_err(|e| e.to_string())
                })();
                if let Ok(session) = ort_res {
                    return Ok(Self {
                        backend: YoloBackend::Ort(Mutex::new(session)),
                    });
                }
            }
        }

        let model = tract_onnx::onnx()
            .model_for_path(model_path)
            .map_err(|e| format!("读取 YOLO 模型失败：{e}"))?
            .with_input_fact(
                0,
                InferenceFact::dt_shape(
                    f32::datum_type(),
                    tvec!(1, 3, YOLO_INPUT_SIZE, YOLO_INPUT_SIZE),
                ),
            )
            .map_err(|e| format!("设置 YOLO 输入张量失败：{e}"))?
            .into_optimized()
            .map_err(|e| format!("优化 YOLO 模型失败：{e}"))?
            .into_runnable()
            .map_err(|e| format!("编译 YOLO 执行图失败：{e}"))?;
        use tract_onnx::tract_core::tract_linalg::multithread::Executor;
        let executor = if threads > 1 {
            std::panic::catch_unwind(|| Executor::multithread_with_name(threads, "vision-yolo-mm"))
                .unwrap_or(Executor::SingleThread)
        } else {
            Executor::SingleThread
        };
        Ok(Self {
            backend: YoloBackend::Tract {
                plan: model,
                executor,
            },
        })
    }

    fn backend_label(&self) -> &'static str {
        match self.backend {
            YoloBackend::Ort(_) => "ORT",
            YoloBackend::Tract { .. } => "tract",
        }
    }

    fn detect(&self, frame: &RawFrame) -> Result<(Vec<VisionDet>, f64), String> {
        let t0 = Instant::now();
        let fw = frame.w as usize;
        let fh = frame.h as usize;
        if fw == 0 || fh == 0 || frame.bgra.len() < fw * fh * 4 {
            return Ok((Vec::new(), 0.0));
        }

        // Letterbox 到 640×640，RGB CHW 归一化到 [0, 1]，灰底 114/255
        let scale = (YOLO_INPUT_SIZE as f32 / fw as f32).min(YOLO_INPUT_SIZE as f32 / fh as f32);
        let new_w = ((fw as f32 * scale).round() as usize).clamp(1, YOLO_INPUT_SIZE);
        let new_h = ((fh as f32 * scale).round() as usize).clamp(1, YOLO_INPUT_SIZE);
        let pad_x = (YOLO_INPUT_SIZE - new_w) / 2;
        let pad_y = (YOLO_INPUT_SIZE - new_h) / 2;

        let plane = YOLO_INPUT_SIZE * YOLO_INPUT_SIZE;
        let mut data = vec![114.0f32 / 255.0; 3 * plane];
        let inv_scale = 1.0 / scale;

        for dy in 0..new_h {
            let sy = (((dy as f32 + 0.5) * inv_scale) as usize).min(fh - 1);
            let dst_y = dy + pad_y;
            let dst_row = dst_y * YOLO_INPUT_SIZE;
            let src_row = sy * fw * 4;
            for dx in 0..new_w {
                let sx = (((dx as f32 + 0.5) * inv_scale) as usize).min(fw - 1);
                let sp = src_row + sx * 4;
                let idx = dst_row + dx + pad_x;
                data[idx] = frame.bgra[sp + 2] as f32 * (1.0 / 255.0);
                data[plane + idx] = frame.bgra[sp + 1] as f32 * (1.0 / 255.0);
                data[2 * plane + idx] = frame.bgra[sp] as f32 * (1.0 / 255.0);
            }
        }

        let (shape, raw): (Vec<usize>, Vec<f32>) = match &self.backend {
            YoloBackend::Ort(sess_mutex) => {
                let tensor = ort::value::Tensor::from_array((
                    [1usize, 3, YOLO_INPUT_SIZE, YOLO_INPUT_SIZE],
                    data,
                ))
                .map_err(|e| format!("构造 ORT YOLO 张量失败：{e}"))?;
                let mut sess = sess_mutex
                    .lock()
                    .map_err(|_| "ORT YOLO 会话锁异常".to_string())?;
                let outputs = sess
                    .run(ort::inputs![tensor])
                    .map_err(|e| format!("ORT YOLO 推理失败：{e}"))?;
                let (s, slice) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("读取 ORT YOLO 输出失败：{e}"))?;
                (s.iter().map(|&d| d as usize).collect(), slice.to_vec())
            }
            YoloBackend::Tract { plan, executor } => {
                let input = tract_ndarray::Array4::from_shape_vec(
                    (1, 3, YOLO_INPUT_SIZE, YOLO_INPUT_SIZE),
                    data,
                )
                .map_err(|e| format!("构造 YOLO 张量失败：{e}"))?;
                let outputs = tract_onnx::tract_core::tract_linalg::multithread::multithread_tract_scope(
                    executor.clone(),
                    || plan.run(tvec!(input.into_tensor().into())),
                )
                .map_err(|e| format!("YOLO 推理失败：{e}"))?;
                let out = outputs[0]
                    .to_plain_array_view::<f32>()
                    .map_err(|e| format!("读取 YOLO 输出失败：{e}"))?;
                (out.shape().to_vec(), out.iter().copied().collect())
            }
        };

        let mut dets = Vec::new();
        let fw_f = fw as f32;
        let fh_f = fh as f32;
        let pad_x_f = pad_x as f32;
        let pad_y_f = pad_y as f32;

        if shape.len() == 3 && shape[2] == 6 {
            // Ultralytics YOLO26n end-to-end NMS-free: [1, N, 6] => [x1, y1, x2, y2, score, class]
            let n = shape[1];
            for i in 0..n {
                let base = i * 6;
                let score = raw[base + 4];
                if score < YOLO_MIN_SCORE {
                    continue;
                }
                let x1 = ((raw[base] - pad_x_f) / scale).clamp(0.0, fw_f);
                let y1 = ((raw[base + 1] - pad_y_f) / scale).clamp(0.0, fh_f);
                let x2 = ((raw[base + 2] - pad_x_f) / scale).clamp(0.0, fw_f);
                let y2 = ((raw[base + 3] - pad_y_f) / scale).clamp(0.0, fh_f);
                let cls = raw[base + 5].round().max(0.0) as usize;
                dets.push(VisionDet {
                    c: cls,
                    s: score,
                    x: x1 / fw_f,
                    y: y1 / fh_f,
                    w: (x2 - x1).max(0.0) / fw_f,
                    h: (y2 - y1).max(0.0) / fh_f,
                });
            }
        } else if shape.len() == 3 && shape[1] > 4 && shape[2] > 6 {
            // 兼容传统 YOLOv8/v11: [1, 4+nc, N]
            let channels = shape[1];
            let nc = channels - 4;
            let n = shape[2];
            for i in 0..n {
                let mut best_c = 0usize;
                let mut best_s = 0.0f32;
                for c in 0..nc {
                    let s = raw[(4 + c) * n + i];
                    if s > best_s {
                        best_s = s;
                        best_c = c;
                    }
                }
                if best_s < YOLO_MIN_SCORE {
                    continue;
                }
                let cx = raw[i];
                let cy = raw[n + i];
                let bw = raw[2 * n + i];
                let bh = raw[3 * n + i];
                let x1 = ((cx - bw * 0.5 - pad_x_f) / scale).clamp(0.0, fw_f);
                let y1 = ((cy - bh * 0.5 - pad_y_f) / scale).clamp(0.0, fh_f);
                let x2 = ((cx + bw * 0.5 - pad_x_f) / scale).clamp(0.0, fw_f);
                let y2 = ((cy + bh * 0.5 - pad_y_f) / scale).clamp(0.0, fh_f);
                dets.push(VisionDet {
                    c: best_c,
                    s: best_s,
                    x: x1 / fw_f,
                    y: y1 / fh_f,
                    w: (x2 - x1).max(0.0) / fw_f,
                    h: (y2 - y1).max(0.0) / fh_f,
                });
            }
            dets = nms_boxes(dets, 0.45);
        }

        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok((dets, ms))
    }
}

fn nms_boxes(mut boxes: Vec<VisionDet>, iou_thresh: f32) -> Vec<VisionDet> {
    boxes.retain(|b| {
        b.s.is_finite()
            && b.x.is_finite()
            && b.y.is_finite()
            && b.w.is_finite()
            && b.h.is_finite()
    });
    boxes.sort_by(|a, b| b.s.total_cmp(&a.s));
    let mut keep = Vec::new();
    for b in boxes {
        let suppressed = keep
            .iter()
            .any(|k: &VisionDet| k.c == b.c && box_iou(k, &b) > iou_thresh);
        if !suppressed {
            keep.push(b);
        }
    }
    keep
}

fn box_iou(a: &VisionDet, b: &VisionDet) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.w).min(b.x + b.w);
    let y2 = (a.y + a.h).min(b.y + b.h);
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = a.w * a.h + b.w * b.h - inter;
    if union <= 1e-6 {
        0.0
    } else {
        inter / union
    }
}

fn bgra_crop_to_dynamic_rgb(
    frame: &RawFrame,
    cx: u32,
    cy: u32,
    cw: u32,
    ch: u32,
) -> Option<image::DynamicImage> {
    let fw = frame.w as usize;
    let fh = frame.h as usize;
    if cw == 0 || ch == 0 || fw == 0 || fh == 0 || frame.bgra.len() < fw * fh * 4 {
        return None;
    }
    let mut rgb = Vec::with_capacity((cw as usize) * (ch as usize) * 3);
    for y in cy..(cy + ch).min(frame.h) {
        let row = (y as usize) * fw * 4;
        for x in cx..(cx + cw).min(frame.w) {
            let sp = row + (x as usize) * 4;
            rgb.push(frame.bgra[sp + 2]);
            rgb.push(frame.bgra[sp + 1]);
            rgb.push(frame.bgra[sp]);
        }
    }
    image::RgbImage::from_raw(cw, ch, rgb).map(image::DynamicImage::ImageRgb8)
}

fn bgra_to_dynamic_rgb(frame: &RawFrame) -> Option<image::DynamicImage> {
    bgra_crop_to_dynamic_rgb(frame, 0, 0, frame.w, frame.h)
}

fn ocr_results_to_words(results: Vec<pure_onnx_ocr::OcrResult>, w: u32, h: u32) -> Vec<VisionWord> {
    let fw = (w.max(1)) as f64;
    let fh = (h.max(1)) as f64;
    let mut out = Vec::with_capacity(results.len());
    for r in results {
        let text = r.text.trim();
        if text.is_empty() {
            continue;
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for c in r.bounding_box.exterior().coords() {
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x);
            max_y = max_y.max(c.y);
        }
        if !min_x.is_finite() || !max_x.is_finite() {
            continue;
        }
        let x0 = (min_x / fw).clamp(0.0, 1.0) as f32;
        let y0 = (min_y / fh).clamp(0.0, 1.0) as f32;
        let x1 = (max_x / fw).clamp(0.0, 1.0) as f32;
        let y1 = (max_y / fh).clamp(0.0, 1.0) as f32;
        out.push(VisionWord {
            t: text.to_string(),
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
            s: r.confidence,
        });
    }
    out
}

/// OCR 推理线程数（rayon 池）。
pub const OCR_THREADS: usize = 2;
/// YOLO 推理线程数（tract 矩阵乘池）。
pub const YOLO_THREADS: usize = 2;

/// 优先构建进程内 ONNX Runtime OCR 后端；若 `onnxruntime.dll` 不可用则自动无缝回落 `tract`。
fn build_ocr_backend(
    models_dir: &Path,
    det_limit: i32,
    _tier: &str,
    threads: usize,
) -> Result<OcrBackend, String> {
    let dir = models_dir.join("v6-tiny");
    let det = dir.join("PP-OCRv6_det_small.onnx");
    let rec = dir.join("PP-OCRv6_rec_small.onnx");
    let dict = dir.join("ppocrv6_small_dict.txt");
    if !det.is_file() || !rec.is_file() || !dict.is_file() {
        return Err(format!("缺少 OCR 模型文件（目录 {}）", dir.display()));
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    if let Ok(dll_path) = crate::embedded::ensure_ort_dll(&exe_dir) {
        if let Ok(ort_eng) = OrtOcrEngine::load(
            &dll_path,
            &det,
            &rec,
            &dict,
            det_limit.max(0) as u32,
            threads,
        ) {
            return Ok(OcrBackend::Ort(ort_eng));
        }
    }

    build_ocr_engine(models_dir, det_limit, "tiny", threads).map(OcrBackend::Tract)
}

fn build_ocr_engine(
    models_dir: &Path,
    det_limit: i32,
    _tier: &str,
    threads: usize,
) -> Result<OcrEngine, String> {
    let dir = models_dir.join("v6-tiny");
    let det = dir.join("PP-OCRv6_det_small.onnx");
    let rec = dir.join("PP-OCRv6_rec_small.onnx");
    let dict = dir.join("ppocrv6_small_dict.txt");
    if !det.is_file() || !rec.is_file() || !dict.is_file() {
        return Err(format!(
            "缺少纯 Rust OCR 模型文件（目录 {}）",
            dir.display()
        ));
    }
    let mut builder = OcrEngineBuilder::new()
        .det_model_path(&det)
        .rec_model_path(&rec)
        .dictionary_path(&dict)
        // 限制线程数：避免 rayon 拉满全部逻辑核造成菜单态 CPU 峰值与多余线程。
        .inference_threads(threads.max(1));
    if det_limit > 0 {
        builder = builder.det_limit_side_len(det_limit as u32);
    }
    builder
        .build()
        .map_err(|e| format!("加载纯 Rust OCR 模型失败：{e}"))
}

/// 进程内纯 Rust 视觉推理客户端（零子进程、零 ONNX Runtime）。
///
/// OCR 与 YOLO 使用**两条完全独立的后台线程 + 单槽最新帧邮箱**：
/// YOLO 绝不会阻塞 OCR，且新帧到来时直接覆盖未处理的旧槽位，杜绝积压与陈旧 OCR 卡死。
pub struct VisionClient {
    state: VisionState,
    ocr_box: Option<Arc<FrameMailbox>>,
    yolo_box: Option<Arc<FrameMailbox>>,
    reply_rx: Option<Receiver<VisionReply>>,
    ocr_worker: Option<JoinHandle<()>>,
    yolo_worker: Option<JoinHandle<()>>,
    latest_frame: Option<Arc<RawFrame>>,
    frame_seq: u64,
    ocr_seq: u64,
    ocr_min_accept_seq: u64,
    pending_ocr: Option<(u64, Instant)>,
    pending_det: Option<u64>,
    ready_ocr: Option<(u64, Vec<VisionWord>, u32, u32)>,
    ready_det: Option<(Vec<VisionDet>, f64)>,
    yolo_enabled: bool,
    log: Vec<String>,
}

impl VisionClient {
    pub fn new() -> Self {
        Self {
            state: VisionState::Stopped,
            ocr_box: None,
            yolo_box: None,
            reply_rx: None,
            ocr_worker: None,
            yolo_worker: None,
            latest_frame: None,
            frame_seq: 0,
            ocr_seq: 0,
            ocr_min_accept_seq: 0,
            pending_ocr: None,
            pending_det: None,
            ready_ocr: None,
            ready_det: None,
            yolo_enabled: false,
            log: Vec::new(),
        }
    }

    pub fn state(&self) -> &VisionState {
        &self.state
    }

    pub fn is_ready(&self) -> bool {
        self.state == VisionState::Ready
    }

    /// 当前是否有尚未收割的在途异步 OCR 请求。
    pub fn has_pending_ocr(&self) -> bool {
        self.pending_ocr.is_some()
    }

    /// 当前是否允许提交新的 OCR 请求（无在途请求，或在途请求已超过替换宽限）。
    pub fn can_submit_ocr(&mut self) -> bool {
        self.pump_replies();
        self.pending_ocr
            .is_none_or(|(_, at)| at.elapsed() >= Duration::from_secs(OCR_PENDING_REPLACE_SECS))
    }

    /// 最近一次已提交的 OCR 请求序号（用于调用方区分发键/黑屏前后的回包代次）。
    pub fn last_ocr_seq(&self) -> u64 {
        self.ocr_seq
    }

    pub fn drain_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// 初始化进程内纯 Rust OCR + YOLO 推理引擎并启动两条独立后台工作线程。
    pub fn start_full(
        &mut self,
        models_dir: Option<&Path>,
        _hwnd: isize,
        det_limit: i32,
        tier: &str,
    ) -> bool {
        self.stop();
        self.state = VisionState::Starting;

        let dir = match models_dir.map(PathBuf::from).or_else(find_models_dir) {
            Some(d) => d,
            None => return self.fail("找不到模型目录，OCR 不可用"),
        };

        let t0 = Instant::now();
        let ocr = match build_ocr_backend(&dir, det_limit, tier, OCR_THREADS) {
            Ok(e) => e,
            Err(e) => return self.fail(e),
        };
        let ocr_label = ocr.backend_label();
        let ocr_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let yolo_path = dir.join("yolo").join("yolo26n.onnx");
        let yolo = if yolo_path.is_file() {
            match YoloRunner::load(&yolo_path, YOLO_THREADS) {
                Ok(y) => Some(y),
                Err(e) => {
                    self.push_log(format!("[Warn] 纯 Rust YOLO 加载失败（降级为纯 OCR）：{e}"));
                    None
                }
            }
        } else {
            None
        };
        let yolo_ok = yolo.is_some();
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let (reply_tx, reply_rx) = mpsc::channel::<VisionReply>();

        let ocr_box = FrameMailbox::new();
        let ocr_box_w = ocr_box.clone();
        let ocr_tx = reply_tx.clone();
        let ocr_eco_qos = should_enable_ocr_eco_qos();
        let ocr_handle = match thread::Builder::new()
            .name("vision-ocr".into())
            .spawn(move || {
                if ocr_eco_qos {
                    apply_background_eco_qos();
                }
                while let Some((frame, roi, request)) = ocr_box_w.take_blocking() {
                    let words = match ocr.run_roi(&frame, roi) {
                        Ok(w) => w,
                        Err(e) => {
                            let _ = ocr_tx
                                .send(VisionReply::Log(format!("[Warn] OCR 推理异常：{e}")));
                            Vec::new()
                        }
                    };
                    let _ = ocr_tx.send(VisionReply::Ocr(request, words, frame.w, frame.h));
                    if let OcrBackend::Ort(engine) = &ocr {
                        if let Some(line) = engine.cache_report() {
                            let _ = ocr_tx.send(VisionReply::Log(line));
                        }
                    }
                }
            }) {
            Ok(h) => h,
            Err(e) => return self.fail(format!("启动 OCR 线程失败：{e}")),
        };

        let (yolo_box, yolo_handle) = if let Some(yolo) = yolo {
            let ybox = FrameMailbox::new();
            let ybox_w = ybox.clone();
            let ytx = reply_tx;
            match thread::Builder::new()
                .name("vision-yolo".into())
                .spawn(move || {
                    apply_background_eco_qos();
                    while let Some((frame, _roi, upload)) = ybox_w.take_blocking() {
                        match yolo.detect(&frame) {
                            Ok((boxes, ms)) => {
                                let _ = ytx.send(VisionReply::Detect(upload, boxes, ms));
                            }
                            Err(e) => {
                                let _ = ytx
                                    .send(VisionReply::Log(format!("[Warn] YOLO 推理异常：{e}")));
                                let _ = ytx.send(VisionReply::Detect(upload, Vec::new(), 0.0));
                            }
                        }
                    }
                }) {
                Ok(h) => (Some(ybox), Some(h)),
                Err(e) => {
                    self.push_log(format!("[Warn] 启动 YOLO 线程失败（降级为纯 OCR）：{e}"));
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        self.ocr_box = Some(ocr_box);
        self.yolo_box = yolo_box;
        self.reply_rx = Some(reply_rx);
        self.ocr_worker = Some(ocr_handle);
        self.yolo_worker = yolo_handle;
        self.yolo_enabled = self.yolo_box.is_some();
        self.state = VisionState::Ready;
        self.push_log(format!(
            "视觉引擎就绪（进程内双线程 {} · {} · tier=tiny · OCR {:.0}ms · 总加载 {:.0}ms · YOLO {}）",
            ocr_label,
            if ocr_eco_qos { "EcoQoS" } else { "标准调度" },
            ocr_ms,
            total_ms,
            if yolo_ok && self.yolo_enabled { "按需" } else { "关" }
        ));
        true
    }

    /// 进程内常驻线程无需子进程存活检查。
    pub fn check_alive(&mut self) -> Option<String> {
        self.pump_replies();
        None
    }

    /// 缓存最新一帧 BGRA 画面（零 IPC 拷贝）。
    pub fn upload_frame(&mut self, bgra: &[u8], w: u32, h: u32) -> Option<u64> {
        if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return None;
        }
        self.frame_seq = self.frame_seq.wrapping_add(1).max(1);
        self.ready_det = None;
        self.pending_det = None;
        self.latest_frame = Some(Arc::new(RawFrame {
            bgra: bgra.to_vec(),
            w,
            h,
        }));
        Some(self.frame_seq)
    }

    pub fn submit_ocr(&mut self) {
        let _ = self.submit_ocr_roi(self.frame_seq, OcrRoi::Full);
    }

    /// 上传序号标识像素，请求序号标识推理。同一帧重试或换 ROI 也要分开。
    /// 只有邮箱实际接收后才返回凭据，忙碌时由调用方保留刷新意图。
    pub fn submit_ocr_roi(&mut self, upload: u64, roi: OcrRoi) -> Option<u64> {
        if !self.is_ready() || upload != self.frame_seq {
            return None;
        }
        self.pump_replies();
        if self
            .pending_ocr
            .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(OCR_PENDING_REPLACE_SECS))
        {
            return None;
        }
        let request = self.ocr_seq.wrapping_add(1).max(1);
        let frame = self.latest_frame.as_ref()?.clone();
        if !self.ocr_box.as_ref()?.post(frame, roi, request) {
            return None;
        }
        self.ocr_seq = request;
        self.pending_ocr = Some((request, Instant::now()));
        // drain 与提交之间到达的旧回包不能留给新请求。
        self.ready_ocr = None;
        Some(request)
    }

    /// 异步提交一次 YOLO 图标检测（独立线程 + 单槽覆盖，绝不阻塞 OCR）。
    pub fn submit_detect_seq(&mut self, up_seq: Option<u64>) {
        let Some(upload) = up_seq else { return; };
        if self.state != VisionState::Ready || !self.yolo_enabled || upload != self.frame_seq {
            return;
        }
        self.pump_replies();
        if self.pending_det == Some(upload) { return; }
        let Some(frame) = self.latest_frame.as_ref().cloned() else { return; };
        if let Some(mbox) = self.yolo_box.as_ref() {
            if !mbox.post(frame, OcrRoi::Full, upload) { return; }
            self.ready_det = None;
            self.pending_det = Some(upload);
        }
    }

    /// 非阻塞收割 OCR 结果（仅词表）。
    pub fn drain_ocr(&mut self) -> Option<Vec<VisionWord>> {
        self.drain_ocr_full().map(|(words, _, _)| words)
    }

    /// 非阻塞收割 OCR 结果 `(请求序号, 词表, 宽, 高)`。
    pub fn drain_ocr_full_seq(&mut self) -> Option<(u64, Vec<VisionWord>, u32, u32)> {
        self.pump_replies();
        self.ready_ocr.take()
    }

    /// 非阻塞收割 OCR 结果 `(词表, 宽, 高)`。
    pub fn drain_ocr_full(&mut self) -> Option<(Vec<VisionWord>, u32, u32)> {
        self.drain_ocr_full_seq().map(|(_, words, w, h)| (words, w, h))
    }

    /// 最多等 `timeout_ms` 毫秒收割在飞的 OCR 结果 `(请求序号, 词表, 宽, 高)`。
    pub fn wait_ocr_full_seq(
        &mut self,
        request: u64,
        timeout_ms: u64,
    ) -> Option<(u64, Vec<VisionWord>, u32, u32)> {
        if request != self.ocr_seq {
            return None;
        }
        self.pump_replies();
        if self
            .ready_ocr
            .as_ref()
            .is_some_and(|(id, _, _, _)| *id == request)
        {
            return self.ready_ocr.take();
        }
        if self.pending_ocr.map(|(id, _)| id) != Some(request) || timeout_ms == 0 {
            return None;
        }
        let deadline = Instant::now().checked_add(Duration::from_millis(timeout_ms));
        loop {
            let recv = match deadline {
                Some(dl) => {
                    let Some(remaining) = dl.checked_duration_since(Instant::now()) else {
                        return None;
                    };
                    if remaining.is_zero() {
                        return None;
                    }
                    self.reply_rx.as_ref()?.recv_timeout(remaining)
                }
                None => self
                    .reply_rx
                    .as_ref()?
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match recv {
                Ok(reply) => {
                    self.handle_reply(reply);
                    if self
                        .ready_ocr
                        .as_ref()
                        .is_some_and(|(id, _, _, _)| *id == request)
                    {
                        return self.ready_ocr.take();
                    }
                    if self.pending_ocr.map(|(id, _)| id) != Some(request) {
                        return None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.pump_replies();
                    if self
                        .ready_ocr
                        .as_ref()
                        .is_some_and(|(id, _, _, _)| *id == request)
                    {
                        return self.ready_ocr.take();
                    }
                    return None;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending_ocr = None;
                    self.pending_det = None;
                    return None;
                }
            }
        }
    }

    /// 最多等 `timeout_ms` 毫秒收割在飞的 OCR 结果（无在飞请求则立刻返回 None）。
    pub fn wait_ocr_full(&mut self, request: u64, timeout_ms: u64) -> Option<(Vec<VisionWord>, u32, u32)> {
        self.wait_ocr_full_seq(request, timeout_ms)
            .map(|(_, words, w, h)| (words, w, h))
    }

    /// 非阻塞收割 YOLO 结果 `(框表, 推理耗时ms)`。
    pub fn invalidate_detections(&mut self) {
        self.pending_det = None;
        self.ready_det = None;
    }

    pub fn drain_detect(&mut self) -> Option<(Vec<VisionDet>, f64)> {
        self.pump_replies();
        self.ready_det.take()
    }

    /// 同步单次 OCR（供输入活性探测与性能基准使用）。
    pub fn ocr(&mut self) -> Vec<VisionWord> {
        if self.state != VisionState::Ready {
            return Vec::new();
        }
        // 活性探测必须重读当前帧。旧任务即使迟到也不会结束本次等待。
        self.pending_ocr = None;
        self.ready_ocr = None;
        self.ocr_min_accept_seq = self.ocr_seq.wrapping_add(1).max(1);
        self.submit_ocr_roi(self.frame_seq, OcrRoi::Full)
            .and_then(|id| self.wait_ocr_full(id, 5_000))
            .map(|(words, _, _)| words)
            .unwrap_or_default()
    }

    pub fn stop(&mut self) {
        if let Some(mbox) = self.ocr_box.take() {
            mbox.shutdown();
        }
        if let Some(mbox) = self.yolo_box.take() {
            mbox.shutdown();
        }
        if let Some(h) = self.ocr_worker.take() {
            let _ = h.join();
        }
        if let Some(h) = self.yolo_worker.take() {
            let _ = h.join();
        }
        self.reply_rx = None;
        self.latest_frame = None;
        self.pending_ocr = None;
        self.pending_det = None;
        self.ready_ocr = None;
        self.ready_det = None;
        self.yolo_enabled = false;
        self.state = VisionState::Stopped;
    }

    fn handle_reply(&mut self, reply: VisionReply) {
        match reply {
            VisionReply::Ocr(request, words, w, h) => {
                if request < self.ocr_min_accept_seq
                    || self.pending_ocr.map(|(id, _)| id) != Some(request)
                {
                    return;
                }
                self.pending_ocr = None;
                self.ready_ocr = Some((request, words, w, h));
            }
            VisionReply::Detect(upload, boxes, ms) => {
                if self.pending_det != Some(upload) || upload != self.frame_seq {
                    return;
                }
                self.pending_det = None;
                self.ready_det = Some((boxes, ms));
            }
            VisionReply::Log(line) => self.push_log(line),
        }
    }

    fn pump_replies(&mut self) {
        loop {
            let next = match self.reply_rx.as_ref() {
                Some(rx) => rx.try_recv(),
                None => return,
            };
            match next {
                Ok(reply) => self.handle_reply(reply),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending_ocr = None;
                    self.pending_det = None;
                    return;
                }
            }
        }
    }

    fn push_log(&mut self, line: String) {
        const MAX_LOGS: usize = 120;
        self.log.push(line);
        if self.log.len() > MAX_LOGS {
            self.log.remove(0);
        }
    }

    fn fail(&mut self, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        self.push_log(reason.clone());
        self.state = VisionState::Failed(reason);
        false
    }
}

impl Default for VisionClient {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VisionClient {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 供 `live.rs` / `replay.rs` 直接对本地图片文件执行进程内纯 Rust OCR。
pub fn run_ocr_on_image_path(
    models_dir: &Path,
    img_path: &Path,
) -> Result<bot_vision::OcrResult, String> {
    let engine = build_ocr_engine(models_dir, 960, "tiny", OCR_THREADS)?;
    let img = image::open(img_path).map_err(|e| format!("读取图片失败：{e}"))?;
    let w = img.width();
    let h = img.height();
    let res = engine
        .run_from_image(&img)
        .map_err(|e| format!("OCR 推理失败：{e}"))?;
    let words = ocr_results_to_words(res, w, h)
        .into_iter()
        .map(|vw| {
            let s = vw.to_snapshot();
            bot_vision::OcrWord::new(s.text, s.x, s.y, s.w, s.h)
        })
        .collect();
    Ok(bot_vision::OcrResult {
        words,
        width: w,
        height: h,
    })
}

/// 离线基准用：同步直调 OCR / YOLO 引擎（绕开后台线程与邮箱），逐段计时。
pub struct BenchEngines {
    ocr: OcrBackend,
    yolo: Option<YoloRunner>,
}

/// 一帧的分段耗时（毫秒）。
pub struct BenchFrame {
    pub convert_ms: f64,
    pub ocr_ms: f64,
    pub words: usize,
    pub yolo_ms: f64,
    pub dets: usize,
}

impl BenchEngines {
    pub fn load(
        models_dir: &Path,
        det_limit: i32,
        tier: &str,
        ocr_threads: usize,
        yolo_threads: usize,
    ) -> Result<Self, String> {
        let ocr = build_ocr_backend(models_dir, det_limit, tier, ocr_threads)?;
        let yp = models_dir.join("yolo").join("yolo26n.onnx");
        let yolo = if yp.is_file() {
            Some(YoloRunner::load(&yp, yolo_threads)?)
        } else {
            None
        };
        Ok(Self { ocr, yolo })
    }

    pub fn has_yolo(&self) -> bool {
        self.yolo.is_some()
    }

    pub fn run(&self, bgra: &[u8], w: u32, h: u32, with_yolo: bool) -> BenchFrame {
        let frame = RawFrame {
            bgra: bgra.to_vec(),
            w,
            h,
        };
        let convert_ms = 0.0;
        let t = Instant::now();
        let words = self
            .ocr
            .run_roi(&frame, OcrRoi::Full)
            .map(|r| r.len())
            .unwrap_or(0);
        let ocr_ms = t.elapsed().as_secs_f64() * 1000.0;
        let (yolo_ms, dets) = match (&self.yolo, with_yolo) {
            (Some(y), true) => {
                let t = Instant::now();
                let n = y.detect(&frame).map(|(d, _)| d.len()).unwrap_or(0);
                (t.elapsed().as_secs_f64() * 1000.0, n)
            }
            _ => (0.0, 0),
        };
        BenchFrame {
            convert_ms,
            ocr_ms,
            words,
            yolo_ms,
            dets,
        }
    }
}

/// 供设置页展示「视觉引擎是否就绪」：纯 Rust 引擎已内置，只要模型目录齐全即就绪。
pub fn find_vision_svc() -> Option<PathBuf> {
    find_models_dir()
}

/// 找模型目录（含 `v6-tiny/`、`v6/`、`yolo/` 的目录）。
pub fn find_models_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            if let Ok(models) = crate::embedded::ensure_models(d) {
                return Some(models);
            }
        }
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("vision").join("models"));
            cands.push(d.join("models"));
            if let Some(up) = d.parent() {
                cands.push(up.join("models"));
                cands.push(up.join("assets").join("models"));
            }
        }
    }
    bot_sys::find_complete_models_dir(&cands)
}

/// 模型缺失时的人话描述（启动时写进日志）。
pub fn models_status(models_dir: Option<&std::path::Path>) -> String {
    match models_dir {
        None => "未找到模型目录".into(),
        Some(d) => {
            let missing = bot_sys::missing_models(d);
            if missing.is_empty() {
                "模型齐全（纯 Rust 进程内推理）".to_string()
            } else {
                let tail = d
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| d.display().to_string());
                format!("{}（目录 {tail}）", bot_sys::describe_missing(&missing))
            }
        }
    }
}

/// 便于单测：把 VisionWord 转成引擎快照。
pub fn to_snapshot(words: &[VisionWord]) -> bot_engine::OcrSnapshot {
    to_snapshot_sized(words, 0, 0)
}

/// 带源帧宽高的快照转换。
pub fn to_snapshot_sized(words: &[VisionWord], width: u32, height: u32) -> bot_engine::OcrSnapshot {
    bot_engine::OcrSnapshot {
        words: words.iter().map(|w| w.to_snapshot()).collect(),
        width,
        height,
    }
}

/// 把 YOLO 检测框汇总成共享分类器所需的 [`bot_engine::classify::DetCounts`]。
/// 把 YOLO 原始框列表转成引擎/模块可消费的强类型 [`bot_engine::DetBox`] 列表（过滤低于置信度门槛的框）。
pub fn to_det_boxes(boxes: &[VisionDet]) -> Vec<bot_engine::DetBox> {
    boxes
        .iter()
        .filter(|b| b.s >= YOLO_MIN_SCORE)
        .filter_map(|b| {
            let class = bot_engine::DetClass::from_id(b.c)?;
            Some(bot_engine::DetBox {
                class,
                score: b.s,
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
            })
        })
        .collect()
}

pub fn to_det_counts(boxes: &[VisionDet]) -> bot_engine::classify::DetCounts {
    let mut out = bot_engine::classify::DetCounts::default();
    for b in boxes {
        if b.s < YOLO_MIN_SCORE {
            continue;
        }
        let cx = b.x + b.w * 0.5;
        let cy = b.y + b.h * 0.5;
        match b.c {
            1 => {
                out.btn_back += 1;
                if cx <= 0.35 && cy >= 0.84 {
                    out.bottom_left_back = true;
                }
            }
            2 => {
                out.btn_confirm += 1;
                if (0.22..=0.78).contains(&cx) && (0.52..=0.86).contains(&cy) {
                    out.center_confirm = true;
                } else if cx >= 0.65 && cy >= 0.84 {
                    out.bottom_right_confirm = true;
                }
            }
            4 => out.main_menu += 1,
            5 => out.item_row += 1,
            10 => {
                // 新版 12 类 YOLO26n 直接检出的居中弹窗大框（dialog_box）
                if (0.25..=0.75).contains(&cx) && (0.20..=0.80).contains(&cy) && b.w >= 0.28 {
                    out.center_dialog_panel = true;
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controlled_client() -> (VisionClient, mpsc::Sender<VisionReply>) {
        let (tx, rx) = mpsc::channel();
        let mut c = VisionClient::new();
        c.state = VisionState::Ready;
        c.reply_rx = Some(rx);
        c.ocr_box = Some(FrameMailbox::new());
        c.upload_frame(&[0; 4], 1, 1).unwrap();
        (c, tx)
    }

    #[test]
    fn navigation_recheck_discards_buffered_and_inflight_detections() {
        let (mut c, tx) = controlled_client();
        c.ready_det = Some((vec![], 5.0));
        c.pending_det = Some(1);
        c.invalidate_detections();
        tx.send(VisionReply::Detect(1, vec![], 10.0)).unwrap();
        assert!(c.drain_detect().is_none());
    }

    #[test]
    fn late_detections_cannot_override_current_frame() {
        let (mut c, tx) = controlled_client();
        c.yolo_enabled = true;
        c.yolo_box = Some(FrameMailbox::new());
        c.submit_detect_seq(Some(1));
        let next = c.upload_frame(&[0; 8], 2, 1).unwrap();
        c.submit_detect_seq(Some(next));
        tx.send(VisionReply::Detect(1, vec![], 10.0)).unwrap();
        assert!(c.drain_detect().is_none());
        assert_eq!(c.pending_det, Some(next));
        tx.send(VisionReply::Detect(next, vec![], 20.0)).unwrap();
        tx.send(VisionReply::Detect(1, vec![], 10.0)).unwrap();
        assert_eq!(c.drain_detect().unwrap().1, 20.0);
        assert!(c.drain_detect().is_none());
    }

    #[test]
    fn busy_then_retry_on_same_static_frame() {
        let (mut c, tx) = controlled_client();
        let first = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();
        let next = c.upload_frame(&[0; 8], 2, 1).unwrap();
        assert_eq!(c.submit_ocr_roi(next, OcrRoi::PopupCenter), None);
        assert_eq!(c.ocr_seq, first);
        tx.send(VisionReply::Ocr(first, vec![], 1, 1)).unwrap();
        // 回包恰好在 drain 与提交之间到达。
        let second = c.submit_ocr_roi(next, OcrRoi::PopupCenter).unwrap();
        assert!(c.wait_ocr_full(second, 0).is_none());
        tx.send(VisionReply::Ocr(second, vec![], 2, 1)).unwrap();
        assert_eq!(c.drain_ocr_full().unwrap().1, 2);
        assert!(c.drain_ocr_full().is_none());
    }

    #[test]
    fn late_reply_cannot_finish_replacement_on_same_upload() {
        let (mut c, tx) = controlled_client();
        let old = c.submit_ocr_roi(1, OcrRoi::PopupCenter).unwrap();
        c.pending_ocr = Some((
            old,
            Instant::now() - Duration::from_secs(OCR_PENDING_REPLACE_SECS + 1),
        ));
        let new = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();
        assert_ne!(old, new);
        tx.send(VisionReply::Ocr(old, vec![], 1, 1)).unwrap();
        assert!(c.wait_ocr_full(new, 0).is_none());
        assert_eq!(c.pending_ocr.unwrap().0, new);
        tx.send(VisionReply::Ocr(new, vec![], 2, 1)).unwrap();
        assert!(c.wait_ocr_full(old, 300).is_none());
        assert_eq!(c.wait_ocr_full(new, 300).unwrap().1, 2);
    }

    #[test]
    fn stale_upload_and_closed_mailbox_are_not_submissions() {
        let (mut c, _tx) = controlled_client();
        assert_eq!(c.submit_ocr_roi(0, OcrRoi::Full), None);
        c.ocr_box.as_ref().unwrap().shutdown();
        assert_eq!(c.submit_ocr_roi(1, OcrRoi::Full), None);
        assert!(c.pending_ocr.is_none());
        assert_eq!(c.ocr_seq, 0);
    }

    #[test]
    #[ignore = "需要本机模型和 EBOT_OCR_TEST_PNG 指定的游戏截图"]
    fn real_worker_static_retry() {
        let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/models");
        let image = image::open(std::env::var_os("EBOT_OCR_TEST_PNG").unwrap())
            .unwrap()
            .to_rgba8();
        let (w, h) = image.dimensions();
        let mut pixels = image.into_raw();
        for p in pixels.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        let mut c = VisionClient::new();
        assert!(
            c.start_full(Some(&models), 0, 960, "tiny"),
            "{:?}",
            c.state()
        );
        eprintln!("{:?}", c.drain_log());
        let upload = c.upload_frame(&pixels, w, h).unwrap();
        let id = c.submit_ocr_roi(upload, OcrRoi::Full).unwrap();
        let start = Instant::now();
        let mut result = c.wait_ocr_full(id, 300);
        eprintln!(
            "first wait {:?}, ready={}",
            start.elapsed(),
            result.is_some()
        );
        if result.is_none() {
            result = c.wait_ocr_full(id, 5000);
        }
        let (words, rw, rh) = result.unwrap();
        assert_eq!((rw, rh), (w, h));
        eprintln!("{w}x{h}: {} words", words.len());
        let retry = c.submit_ocr_roi(upload, OcrRoi::Full).unwrap();
        assert_ne!(id, retry);
        assert!(c.wait_ocr_full(id, 300).is_none());
        let (again, _, _) = c.wait_ocr_full(retry, 5000).unwrap();
        assert_eq!(
            words.iter().map(|w| &w.t).collect::<Vec<_>>(),
            again.iter().map(|w| &w.t).collect::<Vec<_>>()
        );
    }

    #[test]
    fn word_converts_to_snapshot() {
        let w = VisionWord {
            t: "我的联赛".into(),
            x: 0.5,
            y: 0.2,
            w: 0.1,
            h: 0.03,
            s: 0.95,
        };
        let snap = w.to_snapshot();
        assert_eq!(snap.text, "我的联赛");
        assert!((snap.x - 0.55).abs() < 1e-6);
        assert!((snap.y - 0.215).abs() < 1e-6);
        assert!((snap.w - 0.1).abs() < 1e-6);
        assert!((snap.h - 0.03).abs() < 1e-6);
    }

    #[test]
    fn push_log_is_bounded_and_terminates() {
        let mut c = VisionClient::new();
        for i in 0..500 {
            c.push_log(format!("line {i}"));
        }
        assert!(c.drain_log().len() <= 120);
    }

    #[test]
    fn wait_ocr_full_seq_mismatched_request_returns_none_immediately() {
        let (mut c, tx) = controlled_client();
        let req = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();
        let t0 = Instant::now();
        assert!(c.wait_ocr_full_seq(req + 1, 2_000).is_none());
        assert!(c.wait_ocr_full_seq(0, 2_000).is_none());
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "请求号不符时不应阻塞等待"
        );
        // 未消费真实在飞请求
        tx.send(VisionReply::Ocr(req, vec![], 1, 1)).unwrap();
        let got = c.wait_ocr_full_seq(req, 200).unwrap();
        assert_eq!(got.0, req);
    }

    #[test]
    fn wait_ocr_full_seq_without_inflight_returns_none_immediately() {
        let (mut c, _tx) = controlled_client();
        // 从未提交过 OCR（ocr_seq == 0 且 pending_ocr == None）
        let t0 = Instant::now();
        assert!(c.wait_ocr_full_seq(0, 2_000).is_none());
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "无在飞请求时不应阻塞等待"
        );

        // 提交并消费完结果后再次等待，仍应立即返回 None
        let req = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();
        _tx.send(VisionReply::Ocr(req, vec![], 1, 1)).unwrap();
        assert!(c.wait_ocr_full_seq(req, 200).is_some());
        let t1 = Instant::now();
        assert!(c.wait_ocr_full_seq(req, 2_000).is_none());
        assert!(
            t1.elapsed() < Duration::from_millis(200),
            "已完成消费后再次等待不应阻塞"
        );
    }

    #[test]
    fn wait_ocr_full_seq_timeout_and_disconnect_boundaries() {
        let (mut c, tx) = controlled_client();
        let req = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();

        // timeout_ms == 0 立即返回 None
        let t0 = Instant::now();
        assert!(c.wait_ocr_full_seq(req, 0).is_none());
        assert!(t0.elapsed() < Duration::from_millis(100));
        assert!(c.has_pending_ocr());

        // 有界超时正常返回 None 且仍保留在飞状态
        let t1 = Instant::now();
        assert!(c.wait_ocr_full_seq(req, 30).is_none());
        let elapsed = t1.elapsed();
        assert!(
            elapsed >= Duration::from_millis(20) && elapsed < Duration::from_millis(500),
            "超时边界异常：{elapsed:?}"
        );
        assert!(c.has_pending_ocr());

        // 通道断连后立即唤醒返回 None，并清理在飞标记
        drop(tx);
        let t2 = Instant::now();
        assert!(c.wait_ocr_full_seq(req, 2_000).is_none());
        assert!(
            t2.elapsed() < Duration::from_millis(200),
            "通道断连后应立即返回，不应干等到超时"
        );
        assert!(!c.has_pending_ocr());
    }

    #[test]
    fn wait_ocr_full_seq_wakes_promptly_and_ignores_stale_or_unrelated_replies() {
        let (mut c, tx) = controlled_client();
        c.yolo_enabled = true;
        c.yolo_box = Some(FrameMailbox::new());
        c.submit_detect_seq(Some(1));
        let req = c.submit_ocr_roi(1, OcrRoi::Full).unwrap();

        let producer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            let _ = tx.send(VisionReply::Log("bg-log".into()));
            let _ = tx.send(VisionReply::Ocr(req + 99, vec![], 9, 9)); // 乱序/过期请求
            let _ = tx.send(VisionReply::Detect(1, vec![], 12.5));
            thread::sleep(Duration::from_millis(15));
            let _ = tx.send(VisionReply::Ocr(req, vec![], 640, 360));
        });

        let t0 = Instant::now();
        let (got_seq, words, w, h) = c.wait_ocr_full_seq(req, 2_000).unwrap();
        let elapsed = t0.elapsed();
        producer.join().unwrap();

        assert_eq!((got_seq, words.len(), w, h), (req, 0, 640, 360));
        assert!(
            elapsed < Duration::from_millis(500),
            "收到匹配回包后应及时唤醒：{elapsed:?}"
        );
        assert!(!c.has_pending_ocr());
        assert_eq!(c.drain_detect().unwrap().1, 12.5);
        assert!(c.drain_log().iter().any(|l| l == "bg-log"));
    }

    #[test]
    #[ignore = "需要本机 assets/models 与 dist/captures/20270102/133039_dump.png"]
    fn real_frame_ocr_and_yolo_fusion_audit() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let models = root.join("assets/models");
        let yolo = YoloRunner::load(&models.join("yolo/yolo26n.onnx"), 2).expect("load yolo26n");
        let sample = root.join("dist/captures/20270102/133039_dump.png");
        let mut samples = vec![sample];
        let extra_dir = root.join("dist/suspicious/20261206");
        if let Ok(entries) = std::fs::read_dir(extra_dir) {
            let mut extra: Vec<_> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "png"))
                .take(4)
                .collect();
            extra.sort();
            samples.extend(extra);
        }
        let ocr_engine = build_ocr_engine(&models, 960, "tiny", OCR_THREADS).expect("load ocr");
        for path in samples {
            let Ok(img) = image::open(&path) else { continue };
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut bgra = Vec::with_capacity((w * h * 4) as usize);
            for px in rgba.pixels() {
                bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            let frame = RawFrame { bgra, w, h };
            let (dets_raw, yolo_ms) = yolo.detect(&frame).expect("yolo detect");
            let dets = to_det_boxes(&dets_raw);
            let ocr_raw = ocr_engine.run_from_image(&img).expect("ocr run");
            let words = ocr_results_to_words(ocr_raw, w, h);
            let snap = to_snapshot_sized(&words, w, h);
            let scene = bot_engine::ui_fusion::UiScene::from_snapshot(&snap, &dets);
            eprintln!(
                "[fusion] {} | {}x{} | yolo={yolo_ms:.1}ms dets={} words={} | {}",
                path.file_name().unwrap_or_default().to_string_lossy(),
                w,
                h,
                dets.len(),
                snap.words.len(),
                scene.summary()
            );
            for b in &scene.buttons {
                eprintln!(
                    "  btn {:?} score={:.2} rect=({:.2},{:.2},{:.2},{:.2}) role={:?} amb={} dlg={} back={} text={:?}",
                    b.box_.class, b.box_.score, b.box_.x, b.box_.y, b.box_.w, b.box_.h,
                    b.role, b.ambiguous, b.inside_dialog, b.overlaps_back, b.text
                );
            }
            for d in &scene.dialogs {
                eprintln!(
                    "  dlg score={:.2} rect=({:.2},{:.2},{:.2},{:.2}) danger={} confirm={} back={} text={:?}",
                    d.box_.score, d.box_.x, d.box_.y, d.box_.w, d.box_.h,
                    d.is_dangerous, d.has_confirm_btn, d.has_back_btn, d.text.chars().take(48).collect::<String>()
                );
            }
            if let Some(btn) = scene.safe_advance_button(&["下一步", "继续"], (0.68, 0.81, 0.99, 0.99)) {
                eprintln!("  -> safe_advance: {:?} {:?}", btn.click_point(), btn.text);
            }
            if let Some(row) = scene.focused_row() {
                eprintln!("  -> focused_row: score={:.2} text={:?}", row.focus_score, row.text);
            }
        }
    }
}
