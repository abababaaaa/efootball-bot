//! 进程内 ONNX Runtime 极速 OCR 引擎（PP-OCRv6 tiny，动态加载内嵌 `onnxruntime.dll`）。
//!
//! 相比纯 Rust `tract`（`pure-onnx-ocr`），ONNX Runtime C++ 内核自带 AVX2/FMA/oneDNN
//! 向量化算子与内存池复用：
//! - 全图 `1280×720` PP-OCRv6 tiny 推理：~80ms（提速 3~5×）
//! - 叠加语义 ROI 裁剪（弹窗中央 / 右下推进键）：~12~25ms（提速 10~20×）
//! - 进程内常驻线程：零子进程、零 IPC 拷贝、零黑框。

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;

use crate::vision_client::VisionWord;

static ORT_ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// 语义 ROI 区域：按像素探针先验只裁关键 UI 区跑 OCR，大幅降低像素与算力开销。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrRoi {
    /// 全屏识别（未知页 / 首次识别 / ROI 零词自动回退）。
    #[default]
    Full,
    /// 居中弹窗区域（`mask_dark_ratio >= 0.55` 时启用，面积约 46%）。
    PopupCenter,
    /// 右下角推进键 / 过场跳过区（`InMatch` + 蓝键探针命中时启用，面积仅 ~10%）。
    BottomRightAdvance,
}

impl OcrRoi {
    /// 返回归一化裁剪框 `(x0, y0, x1, y1)`。
    pub fn norm_rect(self) -> (f32, f32, f32, f32) {
        match self {
            Self::Full => (0.0, 0.0, 1.0, 1.0),
            Self::PopupCenter => (0.16, 0.18, 0.84, 0.86),
            Self::BottomRightAdvance => (0.60, 0.76, 1.0, 1.0),
        }
    }

    /// 针对当前 ROI 的建议 `det` 长边上限：小 ROI 用更小分辨率即可看清全部按钮。
    pub fn det_limit(self, base_limit: u32) -> u32 {
        match self {
            Self::Full => base_limit.max(480),
            Self::PopupCenter => base_limit.min(640).max(384),
            Self::BottomRightAdvance => 384,
        }
    }
}

/// 进程内全局初始化 `onnxruntime.dll`（只执行一次），返回全局 Environment。
pub fn shared_ort_env(dll_path: &Path) -> Result<ort::environment::Environment, String> {
    ORT_ENV
        .get_or_init(|| {
            ort::init_from(dll_path)
                .map_err(|e| format!("加载 onnxruntime.dll 失败：{e}"))?
                .with_name("ebot")
                .with_telemetry(false)
                .build()
                .map_err(|e| format!("创建 ORT 环境失败：{e}"))
        })
        .clone()
}

fn ensure_ort_env(dll_path: &Path) -> Result<ort::environment::Environment, String> {
    shared_ort_env(dll_path)
}
// 缓存完整批次，保持 padding、排序与批大小不变。缓存只属于当前模型会话。
#[derive(Default)]
struct RecCache {
    entries: Vec<(Vec<u8>, Vec<VisionWord>)>,
    hits: u64,
    batches: u64,
    reused: u64,
    reported: u64,
    warned: bool,
    disabled: bool,
}

fn batch_key(frame: &[u8], w: u32, h: u32, batch: &[(usize, DetBox, f32)], budget: usize) -> Option<Vec<u8>> {
    let mut bytes = 8;
    for (_, b, _) in batch {
        bytes += 16 + (b.x1 - b.x0) as usize * (b.y1 - b.y0) as usize * 4;
        if bytes > budget { return None; }
    }
    let mut key = Vec::with_capacity(bytes);
    key.extend(w.to_le_bytes());
    key.extend(h.to_le_bytes());
    for (_, b, _) in batch {
        for v in [b.x0, b.y0, b.x1, b.y1] { key.extend(v.to_le_bytes()); }
        for y in b.y0..b.y1 {
            let row = y as usize * w as usize;
            key.extend_from_slice(frame.get((row + b.x0 as usize)*4..(row + b.x1 as usize)*4)?);
        }
    }
    Some(key)
}

fn same_words(a: &[VisionWord], b: &[VisionWord]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a,b)| a.t == b.t &&
        [a.x,a.y,a.w,a.h,a.s].map(f32::to_bits) == [b.x,b.y,b.w,b.h,b.s].map(f32::to_bits))
}

pub struct OrtOcrEngine {
    cache: Mutex<RecCache>,
    det: Mutex<Session>,
    rec: Mutex<Session>,
    dict: Vec<String>,
    det_limit: u32,
}

impl OrtOcrEngine {
    pub fn cache_report(&self) -> Option<String> {
        let mut c = self.cache.lock().ok()?;
        if c.disabled && !c.warned {
            c.warned = true;
            return Some("[Warn] OCR 批次复核结果不一致，本次模型会话已停用缓存".into());
        }
        if c.disabled || c.batches - c.reported < 1024 {
            return None;
        }
        c.reported = c.batches;
        Some(format!("OCR 全图批次 {}，缓存命中 {}，实际复用 {}", c.batches, c.hits, c.reused))
    }

    pub fn load(
        dll_path: &Path,
        det_path: &Path,
        rec_path: &Path,
        dict_path: &Path,
        det_limit: u32,
        threads: usize,
    ) -> Result<Self, String> {
        let env = ensure_ort_env(dll_path)?;

        let dict_raw = std::fs::read_to_string(dict_path)
            .map_err(|e| format!("读取字典失败（{}）：{e}", dict_path.display()))?;
        let mut dict: Vec<String> = dict_raw
            .lines()
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect();
        // PaddleOCR CTC 字典：0 = blank，1..=N = dict，末尾追加空格槽位
        dict.push(" ".to_string());

        let t = threads.max(1);
        let mut det_b = Session::builder(&env)
            .map_err(|e| format!("创建 ORT det builder 失败：{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("设置 ORT det 优化级别失败：{e}"))?
            .with_intra_threads(t)
            .map_err(|e| format!("设置 ORT det 线程数失败：{e}"))?
            .with_inter_threads(1)
            .map_err(|e| format!("设置 ORT det inter 线程失败：{e}"))?
            .with_memory_pattern(true)
            .map_err(|e| format!("设置 ORT det 内存池失败：{e}"))?
            ;
        let det = det_b.commit_from_file(det_path)
            .map_err(|e| format!("加载 ORT det 模型失败：{e}"))?;

        let mut rec_b = Session::builder(&env)
            .map_err(|e| format!("创建 ORT rec builder 失败：{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("设置 ORT rec 优化级别失败：{e}"))?
            .with_intra_threads(t)
            .map_err(|e| format!("设置 ORT rec 线程数失败：{e}"))?
            .with_inter_threads(1)
            .map_err(|e| format!("设置 ORT rec inter 线程失败：{e}"))?
            .with_memory_pattern(true)
            .map_err(|e| format!("设置 ORT rec 内存池失败：{e}"))?
            ;
        let rec = rec_b.commit_from_file(rec_path)
            .map_err(|e| format!("加载 ORT rec 模型失败：{e}"))?;

        Ok(Self {
            cache: Mutex::new(RecCache::default()),
            det: Mutex::new(det),
            rec: Mutex::new(rec),
            dict,
            det_limit: if det_limit == 0 { 960 } else { det_limit },
        })
    }

    /// 直接对原始 BGRA 帧的指定语义 ROI 运行 `det + batched rec`，
    /// 返回的词坐标自动映射回**整帧归一化 `[0.0, 1.0]`**。
    pub fn run_bgra_roi(
        &self,
        bgra: &[u8],
        fw: u32,
        fh: u32,
        roi: OcrRoi,
    ) -> Result<Vec<VisionWord>, String> {
        if fw == 0 || fh == 0 || bgra.len() < (fw as usize) * (fh as usize) * 4 {
            return Ok(Vec::new());
        }

        let (rx0, ry0, rx1, ry1) = roi.norm_rect();
        let crop_x = ((rx0 * fw as f32).floor() as u32).min(fw.saturating_sub(1));
        let crop_y = ((ry0 * fh as f32).floor() as u32).min(fh.saturating_sub(1));
        let crop_x1 = ((rx1 * fw as f32).ceil() as u32).clamp(crop_x + 1, fw);
        let crop_y1 = ((ry1 * fh as f32).ceil() as u32).clamp(crop_y + 1, fh);
        let cw = crop_x1 - crop_x;
        let ch = crop_y1 - crop_y;
        if cw < 16 || ch < 16 {
            return Ok(Vec::new());
        }

        // ---- 1) DBNet 检测预处理：缩放到 32 的倍数，ImageNet 归一化 ----
        let limit = roi.det_limit(self.det_limit) as f32;
        let max_side = cw.max(ch) as f32;
        let ratio = if max_side > limit {
            limit / max_side
        } else {
            1.0
        };
        let mut rw = ((cw as f32 * ratio) / 32.0).round() as u32 * 32;
        let mut rh = ((ch as f32 * ratio) / 32.0).round() as u32 * 32;
        rw = rw.max(32);
        rh = rh.max(32);

        let plane = (rw as usize) * (rh as usize);
        let mut det_in = vec![0.0f32; 3 * plane];
        let scale_x = cw as f32 / rw as f32;
        let scale_y = ch as f32 / rh as f32;

        // PaddleOCR DBNet: mean=[0.485, 0.456, 0.406], std=[0.229, 0.224, 0.225] (RGB 通道)
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const INV_STD: [f32; 3] = [1.0 / 0.229, 1.0 / 0.224, 1.0 / 0.225];
        const INV_255: f32 = 1.0 / 255.0;

        for dy in 0..rh as usize {
            let sy = (crop_y as usize + (((dy as f32 + 0.5) * scale_y) as usize).min(ch as usize - 1))
                * (fw as usize)
                * 4;
            let dst_row = dy * (rw as usize);
            for dx in 0..rw as usize {
                let sx = crop_x as usize
                    + (((dx as f32 + 0.5) * scale_x) as usize).min(cw as usize - 1);
                let sp = sy + sx * 4;
                let idx = dst_row + dx;
                let b = bgra[sp] as f32 * INV_255;
                let g = bgra[sp + 1] as f32 * INV_255;
                let r = bgra[sp + 2] as f32 * INV_255;
                det_in[idx] = (r - MEAN[0]) * INV_STD[0];
                det_in[plane + idx] = (g - MEAN[1]) * INV_STD[1];
                det_in[2 * plane + idx] = (b - MEAN[2]) * INV_STD[2];
            }
        }

        let det_tensor = Tensor::from_array(([1usize, 3, rh as usize, rw as usize], det_in))
            .map_err(|e| format!("构造 det 张量失败：{e}"))?;

        let boxes = {
            let mut det = self
                .det
                .lock()
                .map_err(|_| "ORT det 会话锁异常".to_string())?;
            let outputs = det
                .run(ort::inputs![det_tensor])
                .map_err(|e| format!("ORT det 推理失败：{e}"))?;
            let (shape, prob) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("提取 det 输出失败：{e}"))?;
            let out_h = *shape.get(shape.len().saturating_sub(2)).unwrap_or(&0) as usize;
            let out_w = *shape.get(shape.len().saturating_sub(1)).unwrap_or(&0) as usize;
            extract_db_boxes(prob, out_w, out_h, cw, ch)
        };

        if boxes.is_empty() {
            return Ok(Vec::new());
        }

        // ---- 2) 批量 Rec 识别（按宽高比排序减少 padding，每批最多 8 框） ----
        let mut indexed: Vec<(usize, DetBox, f32)> = boxes
            .into_iter()
            .enumerate()
            .map(|(i, b)| {
                let bw = (b.x1 - b.x0).max(1) as f32;
                let bh = (b.y1 - b.y0).max(1) as f32;
                (i, b, bw / bh)
            })
            .collect();
        indexed.sort_by(|a, b| a.2.total_cmp(&b.2));

        const REC_H: usize = 48;
        const REC_MAX_W: usize = 640;
        const BATCH_SIZE: usize = 8;

        let mut words = Vec::with_capacity(indexed.len());
        let fw_f = fw as f32;
        let fh_f = fh as f32;

        let mut rec = self
            .rec
            .lock()
            .map_err(|_| "ORT rec 会话锁异常".to_string())?;

        let mut cache = self.cache.lock().map_err(|_| "识别缓存锁异常")?;
        let mut next = Vec::new();
        let mut budget = 2 * 1024 * 1024;
        for chunk in indexed.chunks(BATCH_SIZE) {
            if roi == OcrRoi::Full { cache.batches += 1; }
            let key = if roi == OcrRoi::Full && !cache.disabled && indexed.len() <= 128 {
                batch_key(bgra, fw, fh, chunk, budget)
            } else { None };
            if let Some(k) = &key { budget -= k.len(); }
            let old = key.as_ref().and_then(|k| cache.entries.iter().position(|(p,_)| p == k));
            if let Some(i) = old {
                cache.hits += 1;
                // 首次及之后每 64 个缓存命中重新推理，比较坐标、置信度和文字。
                if cache.hits % 64 != 1 {
                    cache.reused += 1;
                    let entry = cache.entries.swap_remove(i);
                    words.extend_from_slice(&entry.1);
                    next.push(entry);
                    continue;
                }
            }
            let start = words.len();
            let max_ratio = chunk
                .iter()
                .map(|(_, _, r)| *r)
                .fold(1.0f32, f32::max);
            let batch_w = ((REC_H as f32 * max_ratio).ceil() as usize)
                .clamp(32, REC_MAX_W);
            // 对齐到 4 像素便于 SIMD
            let batch_w = ((batch_w + 3) / 4) * 4;
            let bsz = chunk.len();
            let img_plane = REC_H * batch_w;
            let mut rec_in = vec![0.0f32; bsz * 3 * img_plane];

            for (bi, (_, bx, _)) in chunk.iter().enumerate() {
                let bw = (bx.x1 - bx.x0).max(1);
                let bh = (bx.y1 - bx.y0).max(1);
                let target_w = ((REC_H as f32 * (bw as f32 / bh as f32)).ceil() as usize)
                    .clamp(1, batch_w);
                let sx_step = bw as f32 / target_w as f32;
                let sy_step = bh as f32 / REC_H as f32;
                let base_offset = bi * 3 * img_plane;

                for dy in 0..REC_H {
                    let sy_local = (((dy as f32 + 0.5) * sy_step) as u32).min(bh - 1);
                    let sy = (crop_y + bx.y0 + sy_local) as usize * (fw as usize) * 4;
                    let dst_row = dy * batch_w;
                    for dx in 0..target_w {
                        let sx_local = (((dx as f32 + 0.5) * sx_step) as u32).min(bw - 1);
                        let sx = (crop_x + bx.x0 + sx_local) as usize;
                        let sp = sy + sx * 4;
                        let idx = dst_row + dx;
                        // PP-OCRv6 rec 归一化：(px / 255.0 - 0.5) / 0.5 = px * (2/255) - 1
                        const SCALE: f32 = 2.0 / 255.0;
                        rec_in[base_offset + idx] = bgra[sp + 2] as f32 * SCALE - 1.0;
                        rec_in[base_offset + img_plane + idx] = bgra[sp + 1] as f32 * SCALE - 1.0;
                        rec_in[base_offset + 2 * img_plane + idx] = bgra[sp] as f32 * SCALE - 1.0;
                    }
                }
            }

            let rec_tensor = Tensor::from_array(([bsz, 3, REC_H, batch_w], rec_in))
                .map_err(|e| format!("构造 rec 张量失败：{e}"))?;
            let outputs = rec
                .run(ort::inputs![rec_tensor])
                .map_err(|e| format!("ORT rec 推理失败：{e}"))?;
            let (shape, logits) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("提取 rec 输出失败：{e}"))?;
            if shape.len() < 3 {
                continue;
            }
            let seq_len = shape[1] as usize;
            let num_cls = shape[2] as usize;

            for (bi, (_, bx, _)) in chunk.iter().enumerate() {
                let (text, score) = ctc_decode(
                    &logits[bi * seq_len * num_cls..(bi + 1) * seq_len * num_cls],
                    seq_len,
                    num_cls,
                    &self.dict,
                );
                let trimmed = text.trim();
                if trimmed.is_empty() || score < 0.45 {
                    continue;
                }
                let x0 = (crop_x + bx.x0) as f32 / fw_f;
                let y0 = (crop_y + bx.y0) as f32 / fh_f;
                let x1 = (crop_x + bx.x1) as f32 / fw_f;
                let y1 = (crop_y + bx.y1) as f32 / fh_f;
                words.push(VisionWord {
                    t: trimmed.to_string(),
                    x: x0.clamp(0.0, 1.0),
                    y: y0.clamp(0.0, 1.0),
                    w: (x1 - x0).max(0.0).min(1.0),
                    h: (y1 - y0).max(0.0).min(1.0),
                    s: score,
                });
            }
            if let Some(i) = old {
                if !same_words(&cache.entries[i].1, &words[start..]) {
                    cache.disabled = true;
                    cache.entries.clear();
                    next.clear();
                }
            }
            if !cache.disabled {
                if let Some(k) = key { next.push((k, words[start..].to_vec())); }
            }
        }
        if roi == OcrRoi::Full { cache.entries = next; }

        order_words(&mut words);

        Ok(words)
    }
}

fn order_words(words: &mut [crate::vision_client::VisionWord]) {
    // 相邻框的 y 差小于阈值并不满足传递性。以每行首框为基准，避免跨行串联。
    words.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut start = 0;
    while start < words.len() {
        let y = words[start].y;
        let mut end = start + 1;
        while end < words.len() && words[end].y - y <= 0.018 {
            end += 1;
        }
        words[start..end].sort_by(|a, b| a.x.total_cmp(&b.x));
        start = end;
    }
}

#[test]
#[ignore = "需要 EBOT_REPLAY_DIR 与 ORT 模型"]
fn cache_replay() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let models = root.join("assets/models/v6-tiny");
    let dll = root.join("assets/onnxruntime.dll");
    let load = || OrtOcrEngine::load(&dll, &models.join("PP-OCRv6_det_small.onnx"),
        &models.join("PP-OCRv6_rec_small.onnx"), &models.join("ppocrv6_small_dict.txt"), 960, 2).unwrap();
    let engine = load();
    let uncached = load();
    uncached.cache.lock().unwrap().disabled = true;
    let dir = std::env::var_os("EBOT_REPLAY_DIR").unwrap();
    for prefix in ["0255_", "0846_", "0255_"] {
        let path = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path())
            .find(|p| p.extension().is_some_and(|s| s == "png")
                && p.file_stem().unwrap().to_string_lossy().starts_with(prefix)).unwrap();
        let (pixels, w, h) = bot_capture::load_png_bgra(path.to_str().unwrap()).unwrap();
        let run = || engine.run_bgra_roi(&pixels, w, h, OcrRoi::Full).unwrap();
        let reference = uncached.run_bgra_roi(&pixels, w, h, OcrRoi::Full).unwrap();
        assert!(!reference.is_empty());
        let before = engine.cache.lock().unwrap().reused;
        for _ in 0..5 {
            assert!(same_words(&reference, &run()), "{prefix}");
        }
        let c = engine.cache.lock().unwrap();
        assert!(!c.disabled && c.reused > before);
        eprintln!("{prefix} 复用 {} 批次", c.reused - before);
    }
    assert!(uncached.cache_report().unwrap().contains("停用"));
    assert!(uncached.cache_report().is_none());
}

#[test]
fn exact_rec_cache_respects_pixels_shape_and_budget() {
    let mut pixels = vec![0; 64];
    let batch = [(0, DetBox { x0: 1, y0: 1, x1: 3, y1: 3 }, 1.)];
    let key = batch_key(&pixels, 4, 4, &batch, 40).unwrap();
    assert_ne!(batch_key(&pixels, 4, 3, &batch, 40).unwrap(), key);
    assert!(batch_key(&pixels, 4, 4, &batch, 39).is_none());
    pixels[0] = 1;
    assert_eq!(batch_key(&pixels, 4, 4, &batch, 40).unwrap(), key);
    pixels[20] = 1;
    assert_ne!(batch_key(&pixels, 4, 4, &batch, 40).unwrap(), key);
}

#[test]
fn overlapping_row_tolerances_do_not_chain() {
    let mut words = [(0.8, 0.10), (0.5, 0.113), (0.2, 0.126)].map(|(x, y)|
        crate::vision_client::VisionWord { x, y, t: String::new(), w: 0.1, h: 0.02, s: 1.0 });
    order_words(&mut words);
    assert_eq!(words.map(|w| w.x), [0.5, 0.8, 0.2]);
}

#[derive(Debug, Clone, Copy)]
struct DetBox {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// 从 DBNet 概率图提取水平文本框（8 邻域连通域 + Vatti 等价外扩）。
fn extract_db_boxes(prob: &[f32], w: usize, h: usize, orig_w: u32, orig_h: u32) -> Vec<DetBox> {
    if w == 0 || h == 0 || prob.len() < w * h {
        return Vec::new();
    }
    const THRESH: f32 = 0.30;
    const BOX_THRESH: f32 = 0.50;
    const UNCLIP_RATIO: f32 = 1.55;
    const MAX_BOXES: usize = 96;

    let mut visited = vec![0u8; w * h];
    let mut stack: Vec<(usize, usize)> = Vec::with_capacity(256);
    let mut boxes = Vec::new();

    let sx = orig_w as f32 / w as f32;
    let sy = orig_h as f32 / h as f32;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let idx = row + x;
            if visited[idx] != 0 || prob[idx] < THRESH {
                continue;
            }
            visited[idx] = 1;
            stack.clear();
            stack.push((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut count = 0usize;
            let mut score_sum = 0.0f32;

            while let Some((cx, cy)) = stack.pop() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                count += 1;
                score_sum += prob[cy * w + cx];

                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(w - 1);
                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(h - 1);
                for ny in y_lo..=y_hi {
                    let nrow = ny * w;
                    for nx in x_lo..=x_hi {
                        let nidx = nrow + nx;
                        if visited[nidx] == 0 && prob[nidx] >= THRESH {
                            visited[nidx] = 1;
                            stack.push((nx, ny));
                        }
                    }
                }
            }

            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            if count < 6 || bw < 3 || bh < 3 {
                continue;
            }
            let mean_score = score_sum / count as f32;
            if mean_score < BOX_THRESH {
                continue;
            }

            // DBNet 外扩距离 d = (area * unclip_ratio) / perimeter
            let area = (bw * bh) as f32;
            let perim = 2.0 * (bw + bh) as f32;
            let expand = (area * UNCLIP_RATIO) / perim.max(1.0);
            let expand_x = expand * 1.15;
            let expand_y = expand * 1.05;

            let ox0 = ((min_x as f32 - expand_x) * sx).floor().max(0.0) as u32;
            let oy0 = ((min_y as f32 - expand_y) * sy).floor().max(0.0) as u32;
            let ox1 = ((max_x as f32 + 1.0 + expand_x) * sx).ceil().min(orig_w as f32) as u32;
            let oy1 = ((max_y as f32 + 1.0 + expand_y) * sy).ceil().min(orig_h as f32) as u32;
            if ox1 <= ox0 + 4 || oy1 <= oy0 + 4 {
                continue;
            }
            boxes.push(DetBox {
                x0: ox0,
                y0: oy0,
                x1: ox1,
                y1: oy1,
            });
            if boxes.len() >= MAX_BOXES {
                return boxes;
            }
        }
    }
    boxes
}

/// CTC 贪心解码（跳过 blank=0 与连续重复符号）。
fn ctc_decode(slice: &[f32], seq_len: usize, num_cls: usize, dict: &[String]) -> (String, f32) {
    let mut text = String::new();
    let mut prev_idx: usize = 0;
    let mut prob_sum = 0.0f32;
    let mut prob_cnt = 0usize;

    for t in 0..seq_len {
        let row = &slice[t * num_cls..(t + 1) * num_cls];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != prev_idx {
            if let Some(ch) = dict.get(best_i - 1) {
                text.push_str(ch);
                // PP-OCRv6 rec 输出已是 softmax 概率或 logit；若为原始 logit 则按整行计算真实 softmax
                let p = if best_v > 1.01 || best_v < 0.0 {
                    let denom: f32 = row.iter().map(|&v| (v - best_v).exp()).sum();
                    if denom > 0.0 { 1.0 / denom } else { 0.0 }
                } else {
                    best_v
                };
                prob_sum += p;
                prob_cnt += 1;
            }
        }
        prev_idx = best_i;
    }
    let avg = if prob_cnt == 0 {
        0.0
    } else {
        prob_sum / prob_cnt as f32
    };
    (text, avg)
}

