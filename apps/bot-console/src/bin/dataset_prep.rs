//! 实机截图一键去重 + 自动初分类 + YOLO26n 预标注工具（生成 X-AnyLabeling 直接可打开的数据集）。
//!
//! 用法（在仓库根目录运行）：
//!   cargo run -p bot-console --release --bin dataset_prep

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use bot_engine::classify::{self, ClassifyContext, DetCounts, ProbeInput, Thresholds};
use bot_engine::decide::Screen;
use bot_engine::{OcrSnapshot, OcrSnapshotWord};
use bot_modules::cn_weekly_brain::{self, CwScreen};
use bot_modules::weekly_brain::{self, WkScreen};
use bot_vision::ocr_result::{OcrResult, OcrWord};
use bot_vision::probe::{self, ProbeResult};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use serde_json::json;

#[allow(dead_code)]
mod vision_client {
    #[derive(Debug, Clone)]
    pub struct VisionWord {
        pub t: String,
        pub x: f32,
        pub y: f32,
        pub w: f32,
        pub h: f32,
        pub s: f32,
    }
}

#[allow(dead_code)]
#[path = "../ort_ocr.rs"]
mod ort_ocr;

use ort_ocr::{OcrRoi, OrtOcrEngine};

const YOLO_INPUT_SIZE: usize = 640;
/// 预标注阈值略放宽，宁可多标一个让人工删，减少漏标。
const PRELABEL_MIN_SCORE: f32 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Suspicious,
    TrainingFrame,
    Capture,
}

#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    source: SourceKind,
    rel_tag: String,
}

#[derive(Debug, Clone)]
struct ScannedImage {
    cand: Candidate,
    width: u32,
    height: u32,
    hash: [u64; 2], // 128-bit 块均值感知哈希
    probe: ProbeResult,
}

#[derive(Debug, Clone)]
struct YoloBox {
    cls: usize,
    score: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

struct OrtYolo {
    session: Mutex<Session>,
    classes: Vec<String>,
}

impl OrtYolo {
    fn load(dll_path: &Path, model_path: &Path, classes_path: &Path, threads: usize) -> Result<Self, String> {
        let env = ort_ocr::shared_ort_env(dll_path)?;
        let classes_raw = fs::read_to_string(classes_path)
            .map_err(|e| format!("读取 YOLO 类别表失败：{e}"))?;
        let classes: Vec<String> = classes_raw
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let mut builder = Session::builder(&env)
            .map_err(|e| format!("创建 ORT YOLO builder 失败：{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("设置 ORT YOLO 优化失败：{e}"))?
            .with_intra_threads(threads.max(1))
            .map_err(|e| format!("设置 ORT YOLO 线程失败：{e}"))?
            .with_inter_threads(1)
            .map_err(|e| format!("设置 ORT YOLO inter 线程失败：{e}"))?
            .with_memory_pattern(true)
            .map_err(|e| format!("设置 ORT YOLO 内存池失败：{e}"))?;
        let session = builder
            .commit_from_file(model_path)
            .map_err(|e| format!("加载 ORT YOLO 模型失败：{e}"))?;
        Ok(Self {
            session: Mutex::new(session),
            classes,
        })
    }

    fn detect(&self, bgra: &[u8], fw: u32, fh: u32, min_score: f32) -> Result<Vec<YoloBox>, String> {
        let fw_u = fw as usize;
        let fh_u = fh as usize;
        if fw_u == 0 || fh_u == 0 || bgra.len() < fw_u * fh_u * 4 {
            return Ok(Vec::new());
        }
        let scale = (YOLO_INPUT_SIZE as f32 / fw as f32).min(YOLO_INPUT_SIZE as f32 / fh as f32);
        let new_w = ((fw as f32 * scale).round() as usize).clamp(1, YOLO_INPUT_SIZE);
        let new_h = ((fh as f32 * scale).round() as usize).clamp(1, YOLO_INPUT_SIZE);
        let pad_x = (YOLO_INPUT_SIZE - new_w) / 2;
        let pad_y = (YOLO_INPUT_SIZE - new_h) / 2;

        let plane = YOLO_INPUT_SIZE * YOLO_INPUT_SIZE;
        let mut data = vec![114.0f32 / 255.0; 3 * plane];
        let inv_scale = 1.0 / scale;

        for dy in 0..new_h {
            let sy = (((dy as f32 + 0.5) * inv_scale) as usize).min(fh_u - 1);
            let dst_row = (dy + pad_y) * YOLO_INPUT_SIZE;
            let src_row = sy * fw_u * 4;
            for dx in 0..new_w {
                let sx = (((dx as f32 + 0.5) * inv_scale) as usize).min(fw_u - 1);
                let sp = src_row + sx * 4;
                let idx = dst_row + dx + pad_x;
                data[idx] = bgra[sp + 2] as f32 * (1.0 / 255.0);
                data[plane + idx] = bgra[sp + 1] as f32 * (1.0 / 255.0);
                data[2 * plane + idx] = bgra[sp] as f32 * (1.0 / 255.0);
            }
        }

        let tensor = Tensor::from_array(([1usize, 3, YOLO_INPUT_SIZE, YOLO_INPUT_SIZE], data))
            .map_err(|e| format!("构造 YOLO 张量失败：{e}"))?;

        let mut sess = self.session.lock().map_err(|_| "YOLO 会话锁异常".to_string())?;
        let outputs = sess
            .run(ort::inputs![tensor])
            .map_err(|e| format!("ORT YOLO 推理失败：{e}"))?;
        let (shape, raw) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("读取 YOLO 输出失败：{e}"))?;

        let fw_f = fw as f32;
        let fh_f = fh as f32;
        let pad_x_f = pad_x as f32;
        let pad_y_f = pad_y as f32;
        let mut out = Vec::new();

        let shape_vec: Vec<i64> = shape.iter().copied().collect();
        if shape_vec.len() == 3 && shape_vec[2] == 6 {
            let n = shape_vec[1] as usize;
            for i in 0..n {
                let base = i * 6;
                let score = raw[base + 4];
                if score < min_score {
                    continue;
                }
                let x1 = ((raw[base] - pad_x_f) / scale).clamp(0.0, fw_f);
                let y1 = ((raw[base + 1] - pad_y_f) / scale).clamp(0.0, fh_f);
                let x2 = ((raw[base + 2] - pad_x_f) / scale).clamp(0.0, fw_f);
                let y2 = ((raw[base + 3] - pad_y_f) / scale).clamp(0.0, fh_f);
                if (x2 - x1) < 4.0 || (y2 - y1) < 4.0 {
                    continue;
                }
                let cls = raw[base + 5].round().max(0.0) as usize;
                out.push(YoloBox { cls, score, x1, y1, x2, y2 });
            }
        } else if shape_vec.len() == 3 && shape_vec[1] > 4 && shape_vec[2] > 6 {
            let channels = shape_vec[1] as usize;
            let nc = channels - 4;
            let n = shape_vec[2] as usize;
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
                if best_s < min_score {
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
                if (x2 - x1) < 4.0 || (y2 - y1) < 4.0 {
                    continue;
                }
                out.push(YoloBox { cls: best_c, score: best_s, x1, y1, x2, y2 });
            }
            out = nms_boxes(out, 0.45);
        } else {
            return Err(format!("未知 YOLO 输出 shape: {shape_vec:?}"));
        }
        Ok(out)
    }

    fn class_name(&self, cls: usize) -> &str {
        self.classes.get(cls).map(|s| s.as_str()).unwrap_or("unknown")
    }
}

fn nms_boxes(mut boxes: Vec<YoloBox>, iou_thresh: f32) -> Vec<YoloBox> {
    boxes.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut keep: Vec<YoloBox> = Vec::new();
    for b in boxes {
        let suppressed = keep.iter().any(|k| {
            if k.cls != b.cls {
                return false;
            }
            let ix1 = k.x1.max(b.x1);
            let iy1 = k.y1.max(b.y1);
            let ix2 = k.x2.min(b.x2);
            let iy2 = k.y2.min(b.y2);
            let iw = (ix2 - ix1).max(0.0);
            let ih = (iy2 - iy1).max(0.0);
            let inter = iw * ih;
            let area_a = (k.x2 - k.x1).max(0.0) * (k.y2 - k.y1).max(0.0);
            let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
            let union = area_a + area_b - inter;
            union > 0.0 && (inter / union) > iou_thresh
        });
        if !suppressed {
            keep.push(b);
        }
    }
    keep
}

fn decode_png_bgra(path: &Path) -> Result<(Vec<u8>, u32, u32), String> {
    let file = File::open(path).map_err(|e| format!("打开失败：{e}"))?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| format!("PNG 头失败：{e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("PNG 解码失败：{e}"))?;
    let bytes = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let px_count = (w as usize) * (h as usize);
    let mut bgra = vec![255u8; px_count * 4];
    match info.color_type {
        png::ColorType::Rgba => {
            for i in 0..px_count {
                let s = i * 4;
                bgra[s] = bytes[s + 2];
                bgra[s + 1] = bytes[s + 1];
                bgra[s + 2] = bytes[s];
                bgra[s + 3] = bytes[s + 3];
            }
        }
        png::ColorType::Rgb => {
            for i in 0..px_count {
                let s = i * 3;
                let d = i * 4;
                bgra[d] = bytes[s + 2];
                bgra[d + 1] = bytes[s + 1];
                bgra[d + 2] = bytes[s];
                bgra[d + 3] = 255;
            }
        }
        png::ColorType::Grayscale => {
            for i in 0..px_count {
                let g = bytes[i];
                let d = i * 4;
                bgra[d] = g;
                bgra[d + 1] = g;
                bgra[d + 2] = g;
                bgra[d + 3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for i in 0..px_count {
                let g = bytes[i * 2];
                let d = i * 4;
                bgra[d] = g;
                bgra[d + 1] = g;
                bgra[d + 2] = g;
                bgra[d + 3] = bytes[i * 2 + 1];
            }
        }
        other => return Err(format!("不支持的 PNG 色彩类型：{other:?}")),
    }
    Ok((bgra, w, h))
}

/// 抗噪 128-bit 块均值感知哈希（17×8 网格横向差分 = 16×8 = 128 bit）。
/// 裁掉顶部 5% 标题栏，避免不同窗口边框干扰。
fn block_dhash_128(bgra: &[u8], w: u32, h: u32) -> [u64; 2] {
    const GW: usize = 17;
    const GH: usize = 8;
    let w_u = w as usize;
    let h_u = h as usize;
    if w_u < 32 || h_u < 32 {
        return [0, 0];
    }
    let y_start = (h_u as f32 * 0.05) as usize;
    let usable_h = h_u.saturating_sub(y_start).max(GH);
    let mut grid = [0u32; GW * GH];

    for gy in 0..GH {
        let y0 = y_start + gy * usable_h / GH;
        let y1 = (y_start + (gy + 1) * usable_h / GH).max(y0 + 1).min(h_u);
        for gx in 0..GW {
            let x0 = gx * w_u / GW;
            let x1 = ((gx + 1) * w_u / GW).max(x0 + 1).min(w_u);
            let mut sum = 0u64;
            let mut cnt = 0u64;
            let step_y = ((y1 - y0) / 6).max(1);
            let step_x = ((x1 - x0) / 6).max(1);
            let mut y = y0;
            while y < y1 {
                let row = y * w_u * 4;
                let mut x = x0;
                while x < x1 {
                    let p = row + x * 4;
                    let luma = (bgra[p + 2] as u64 * 3 + bgra[p + 1] as u64 * 6 + bgra[p] as u64) / 10;
                    sum += luma;
                    cnt += 1;
                    x += step_x;
                }
                y += step_y;
            }
            grid[gy * GW + gx] = if cnt > 0 { (sum / cnt) as u32 } else { 0 };
        }
    }

    let mut hi = 0u64;
    let mut lo = 0u64;
    let mut bit = 0usize;
    for gy in 0..GH {
        for gx in 0..(GW - 1) {
            let diff = grid[gy * GW + gx] > grid[gy * GW + gx + 1];
            if diff {
                if bit < 64 {
                    hi |= 1u64 << bit;
                } else {
                    lo |= 1u64 << (bit - 64);
                }
            }
            bit += 1;
        }
    }
    [hi, lo]
}

fn hamming_128(a: [u64; 2], b: [u64; 2]) -> u32 {
    (a[0] ^ b[0]).count_ones() + (a[1] ^ b[1]).count_ones()
}

fn collect_pngs(dir: &Path, source: SourceKind, out: &mut Vec<Candidate>) {
    if !dir.is_dir() {
        return;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("png")).unwrap_or(false) {
                let rel = p.strip_prefix(dir).unwrap_or(&p);
                let tag = rel
                    .to_string_lossy()
                    .replace(['\\', '/', ' '], "_")
                    .trim_end_matches(".png")
                    .to_string();
                out.push(Candidate { path: p, source, rel_tag: tag });
            }
        }
    }
}

fn to_probe_input(p: &ProbeResult, mostly_light: bool) -> ProbeInput {
    ProbeInput {
        lineup_panels: p.lineup_panels,
        broadcast_score: p.broadcast_score,
        campaign_next: p.campaign_next,
        corner_content_ratio: p.corner_content_ratio,
        mean_luma: p.mean_luma,
        pitch_ratio: p.pitch_ratio,
        dark_pitch_ratio: p.dark_pitch_ratio,
        badge_ratio: p.badge_ratio,
        blue_advance_ratio: p.blue_advance_ratio,
        mostly_light,
        mask_dark_ratio: p.mask_dark_ratio,
    }
}

fn classify_folder(
    screen: Screen,
    cw: CwScreen,
    wk: WkScreen,
    source: SourceKind,
    probe: &ProbeResult,
) -> &'static str {
    // 优先看明确的通用/核心场景
    match screen {
        Screen::InMatch => return "01_比赛中",
        Screen::FullTime => return "02_赛后结算",
        Screen::MainMenu | Screen::MatchHub => return "03_主菜单与比赛大厅",
        Screen::KeyMatchDialog
        | Screen::PurchaseDialog
        | Screen::PaymentConfirmDialog
        | Screen::HasConfirm
        | Screen::CnMatchPause => return "04_弹窗与确认框",
        Screen::AnnouncementPage
        | Screen::GachaPage
        | Screen::TitleScreen
        | Screen::BootSplash
        | Screen::NotLoggedIn => return "08_公告抽卡与登录",
        Screen::LeaguePage
        | Screen::DifficultyPage
        | Screen::LeagueSquadPage
        | Screen::MatchStartPage
        | Screen::MatchHistory
        | Screen::LeagueInfoPage
        | Screen::ItemList
        | Screen::PointsPage => return "07_我的联赛与球队管理",
        Screen::CampaignGridPage => return "08_公告抽卡与登录",
        Screen::Loading => return "09_加载与黑屏",
        Screen::CnWeeklyPage => return "05_国服周活动",
        Screen::Unknown => {}
    }

    if cw != CwScreen::None {
        return "05_国服周活动";
    }
    if wk != WkScreen::None {
        return "06_国际服周活动";
    }
    if probe.mask_dark_ratio >= 0.55 {
        return "04_弹窗与确认框";
    }
    if probe.mean_luma < 0.04 {
        return "09_加载与黑屏";
    }
    if source == SourceKind::Suspicious {
        return "10_疑难杂症_待人工核对";
    }
    "10_疑难杂症_待人工核对"
}

#[derive(Debug, Clone)]
struct LabeledBox {
    label: String,
    score: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

fn iou_box(a: &LabeledBox, b: &LabeledBox) -> f32 {
    let ix1 = a.x1.max(b.x1);
    let iy1 = a.y1.max(b.y1);
    let ix2 = a.x2.min(b.x2);
    let iy2 = a.y2.min(b.y2);
    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    let area_a = (a.x2 - a.x1).max(0.0) * (a.y2 - a.y1).max(0.0);
    let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
    let union = area_a + area_b - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

/// 在降采样网格（每 step 像素取样）上找 4-邻域连通域，返回原图坐标下的 (x1, y1, x2, y2, fill_ratio)。
fn find_color_blobs<F>(
    bgra: &[u8],
    w: u32,
    h: u32,
    step: usize,
    y_min_frac: f32,
    y_max_frac: f32,
    pred: F,
) -> Vec<(f32, f32, f32, f32, f32)>
where
    F: Fn(u8, u8, u8) -> bool,
{
    let fw = w as usize;
    let fh = h as usize;
    let gw = fw / step;
    let gh = fh / step;
    if gw < 4 || gh < 4 {
        return Vec::new();
    }
    let gy0 = ((gh as f32 * y_min_frac) as usize).min(gh);
    let gy1 = ((gh as f32 * y_max_frac) as usize).min(gh);
    let mut mask = vec![false; gw * gh];
    for gy in gy0..gy1 {
        let sy = gy * step;
        let row = sy * fw * 4;
        for gx in 0..gw {
            let sx = gx * step;
            let p = row + sx * 4;
            let b = bgra[p];
            let g = bgra[p + 1];
            let r = bgra[p + 2];
            if pred(r, g, b) {
                mask[gy * gw + gx] = true;
            }
        }
    }

    let mut visited = vec![false; gw * gh];
    let mut out = Vec::new();
    let mut queue = Vec::new();

    for gy in gy0..gy1 {
        for gx in 0..gw {
            let start = gy * gw + gx;
            if !mask[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            queue.clear();
            queue.push((gx, gy));
            let mut min_x = gx;
            let mut max_x = gx;
            let mut min_y = gy;
            let mut max_y = gy;
            let mut count = 0usize;
            let mut head = 0usize;
            while head < queue.len() {
                let (cx, cy) = queue[head];
                head += 1;
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                let neighbors = [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < gw && ny >= gy0 && ny < gy1 {
                        let ni = ny * gw + nx;
                        if mask[ni] && !visited[ni] {
                            visited[ni] = true;
                            queue.push((nx, ny));
                        }
                    }
                }
            }
            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            let fill = count as f32 / (bw * bh).max(1.0);
            out.push((
                (min_x * step) as f32,
                (min_y * step) as f32,
                (((max_x + 1) * step).min(fw)) as f32,
                (((max_y + 1) * step).min(fh)) as f32,
                fill,
            ));
        }
    }
    out
}

/// 综合 YOLO + 精准视觉探测器，自动补齐新增的高价值标签（dialog_box, focus_ring, check_mark, red_dot, btn_back, btn_confirm, key_prompt）。
fn auto_enrich_boxes(
    bgra: &[u8],
    w: u32,
    h: u32,
    probe: &ProbeResult,
    mostly_light: bool,
    yolo_boxes: &[YoloBox],
    yolo: &OrtYolo,
) -> (Vec<LabeledBox>, bool) {
    let fw = w as f32;
    let fh = h as f32;
    let mut all: Vec<LabeledBox> = yolo_boxes
        .iter()
        .map(|b| LabeledBox {
            label: yolo.class_name(b.cls).to_string(),
            score: b.score,
            x1: b.x1,
            y1: b.y1,
            x2: b.x2,
            y2: b.y2,
        })
        .collect();

    let push_if_new = |list: &mut Vec<LabeledBox>, cand: LabeledBox| {
        let dup = list
            .iter()
            .any(|e| e.label == cand.label && iou_box(e, &cand) > 0.35);
        if !dup {
            list.push(cand);
        }
    };

    // 1. dialog_box：外围有暗遮罩 + 居中大块灰白/半透明圆角弹窗面板（min_c >= 155 兼容半透明淡入帧）
    let mut has_dialog = false;
    if probe.mask_dark_ratio >= 0.45 && !mostly_light {
        let white_blobs = find_color_blobs(bgra, w, h, 4, 0.06, 0.94, |r, g, b| {
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            min_c >= 155 && (max_c - min_c) <= 35
        });
        for (x1, y1, x2, y2, fill) in white_blobs {
            let bw = (x2 - x1) / fw;
            let bh = (y2 - y1) / fh;
            let cx = ((x1 + x2) * 0.5) / fw;
            if bw >= 0.32 && bw <= 0.82 && bh >= 0.28 && bh <= 0.84 && (cx - 0.5).abs() <= 0.12 && fill >= 0.32 {
                has_dialog = true;
                push_if_new(
                    &mut all,
                    LabeledBox {
                        label: "dialog_box".into(),
                        score: 0.92,
                        x1,
                        y1,
                        x2,
                        y2,
                    },
                );
            }
        }
    }

    // 2. 底部纯蓝条：左下 btn_back + key_prompt；右下 btn_confirm + key_prompt
    let blue_blobs = find_color_blobs(bgra, w, h, 2, 0.85, 0.99, |r, g, b| {
        b >= 150 && r <= 48 && g <= 62 && (b as i32 - r as i32) >= 115
    });
    for (x1, y1, x2, y2, fill) in blue_blobs {
        let bw = (x2 - x1) / fw;
        let bh = (y2 - y1) / fh;
        let cx = ((x1 + x2) * 0.5) / fw;
        if bw >= 0.09 && bw <= 0.30 && bh >= 0.04 && bh <= 0.10 && fill >= 0.55 {
            if cx < 0.35 {
                push_if_new(
                    &mut all,
                    LabeledBox { label: "btn_back".into(), score: 0.94, x1, y1, x2, y2 },
                );
                // 左下返回条里的 (B) 按键图标大致位于按钮左侧偏内
                let kx1 = x1 + (x2 - x1) * 0.10;
                let kx2 = x1 + (x2 - x1) * 0.28;
                push_if_new(
                    &mut all,
                    LabeledBox { label: "key_prompt".into(), score: 0.88, x1: kx1, y1: y1 + 4.0, x2: kx2, y2: y2 - 4.0 },
                );
            } else if cx > 0.65 {
                push_if_new(
                    &mut all,
                    LabeledBox { label: "btn_confirm".into(), score: 0.94, x1, y1, x2, y2 },
                );
                // 右下跳过/推进条里的 (RT)/(A) 按键图标大致位于按钮偏右中
                let kx1 = x1 + (x2 - x1) * 0.55;
                let kx2 = x1 + (x2 - x1) * 0.74;
                push_if_new(
                    &mut all,
                    LabeledBox { label: "key_prompt".into(), score: 0.88, x1: kx1, y1: y1 + 4.0, x2: kx2, y2: y2 - 4.0 },
                );
            }
        }
    }

    let is_pitch = probe.pitch_ratio >= 0.25 || probe.dark_pitch_ratio >= 0.55;

    // 3. check_mark：非球场画面中的鲜绿圆底白勾徽章
    if !is_pitch {
        let green_blobs = find_color_blobs(bgra, w, h, 2, 0.08, 0.92, |r, g, b| {
            g >= 165 && r <= 95 && b <= 115 && (g as i32 - r as i32) >= 75 && (g as i32 - b as i32) >= 55
        });
        for (x1, y1, x2, y2, fill) in green_blobs {
            let bw = (x2 - x1) / fw;
            let bh = (y2 - y1) / fh;
            let aspect = (x2 - x1) / (y2 - y1).max(1.0);
            if bw >= 0.014 && bw <= 0.048 && bh >= 0.022 && bh <= 0.075 && (0.72..=1.38).contains(&aspect) && fill >= 0.40 {
                push_if_new(
                    &mut all,
                    LabeledBox { label: "check_mark".into(), score: 0.90, x1, y1, x2, y2 },
                );
            }
        }
    }

    // 4. red_dot：非球场画面中的鲜红圆点提醒
    if !is_pitch && !has_dialog {
        let red_blobs = find_color_blobs(bgra, w, h, 2, 0.03, 0.88, |r, g, b| {
            r >= 215 && g <= 75 && b <= 75 && (r as i32 - g as i32) >= 145
        });
        for (x1, y1, x2, y2, fill) in red_blobs {
            let bw = (x2 - x1) / fw;
            let bh = (y2 - y1) / fh;
            let aspect = (x2 - x1) / (y2 - y1).max(1.0);
            if bw >= 0.010 && bw <= 0.036 && bh >= 0.016 && bh <= 0.060 && (0.72..=1.38).contains(&aspect) && fill >= 0.48 {
                push_if_new(
                    &mut all,
                    LabeledBox { label: "red_dot".into(), score: 0.89, x1, y1, x2, y2 },
                );
            }
        }
    }

    // 5. focus_ring：非球场、非弹窗、非全白页中的高亮度选中大卡片（如挑战清单里的白底选中卡）
    if !is_pitch && !has_dialog && !mostly_light && probe.mean_luma >= 0.04 {
        let focus_blobs = find_color_blobs(bgra, w, h, 4, 0.10, 0.90, |r, g, b| {
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            min_c >= 230 && (max_c - min_c) <= 20
        });
        for (x1, y1, x2, y2, fill) in focus_blobs {
            let bw = (x2 - x1) / fw;
            let bh = (y2 - y1) / fh;
            if bw >= 0.14 && bw <= 0.40 && bh >= 0.25 && bh <= 0.78 && fill >= 0.55 {
                push_if_new(
                    &mut all,
                    LabeledBox { label: "focus_ring".into(), score: 0.87, x1, y1, x2, y2 },
                );
            }
        }
    }

    (all, has_dialog)
}

fn write_xanylabeling_json_labeled(
    json_path: &Path,
    image_filename: &str,
    w: u32,
    h: u32,
    boxes: &[LabeledBox],
) -> Result<(), String> {
    let shapes: Vec<serde_json::Value> = boxes
        .iter()
        .map(|b| {
            json!({
                "label": b.label,
                "score": (b.score * 1000.0).round() / 1000.0,
                "points": [
                    [(b.x1 * 10.0).round() / 10.0, (b.y1 * 10.0).round() / 10.0],
                    [(b.x2 * 10.0).round() / 10.0, (b.y2 * 10.0).round() / 10.0]
                ],
                "group_id": null,
                "description": "",
                "difficult": false,
                "shape_type": "rectangle",
                "flags": {},
                "attributes": {}
            })
        })
        .collect();

    let doc = json!({
        "version": "2.4.4",
        "flags": {},
        "shapes": shapes,
        "imagePath": image_filename,
        "imageData": null,
        "imageHeight": h,
        "imageWidth": w
    });

    let text = serde_json::to_string_pretty(&doc).map_err(|e| format!("JSON 序列化失败：{e}"))?;
    fs::write(json_path, text).map_err(|e| format!("写 JSON 失败：{e}"))
}

fn draw_rect_rgba(rgba: &mut [u8], w: u32, h: u32, b: &LabeledBox) {
    let (r, g, bl) = match b.label.as_str() {
        "dialog_box" => (255u8, 165u8, 0u8),     // 橙色
        "focus_ring" => (255, 0, 255),           // 品红
        "check_mark" => (0, 255, 100),           // 亮绿
        "red_dot" => (255, 50, 50),              // 鲜红
        "btn_confirm" => (0, 200, 255),          // 青蓝
        "btn_back" => (80, 140, 255),            // 蓝
        "key_prompt" => (255, 255, 0),           // 黄色
        _ => (200, 200, 200),
    };
    let x1 = (b.x1 as i32).clamp(0, w as i32 - 1);
    let y1 = (b.y1 as i32).clamp(0, h as i32 - 1);
    let x2 = (b.x2 as i32).clamp(0, w as i32 - 1);
    let y2 = (b.y2 as i32).clamp(0, h as i32 - 1);
    let fw = w as usize;
    for t in 0..3 {
        for x in x1..=x2 {
            for yy in [y1 + t, y2 - t] {
                if yy >= 0 && yy < h as i32 {
                    let p = (yy as usize * fw + x as usize) * 4;
                    rgba[p] = r; rgba[p + 1] = g; rgba[p + 2] = bl; rgba[p + 3] = 255;
                }
            }
        }
        for y in y1..=y2 {
            for xx in [x1 + t, x2 - t] {
                if xx >= 0 && xx < w as i32 {
                    let p = (y as usize * fw + xx as usize) * 4;
                    rgba[p] = r; rgba[p + 1] = g; rgba[p + 2] = bl; rgba[p + 3] = 255;
                }
            }
        }
    }
}

fn save_preview_png(path: &Path, bgra: &[u8], w: u32, h: u32, boxes: &[LabeledBox]) -> Result<(), String> {
    let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
    for i in 0..((w as usize) * (h as usize)) {
        let p = i * 4;
        rgba[p] = bgra[p + 2];
        rgba[p + 1] = bgra[p + 1];
        rgba[p + 2] = bgra[p];
        rgba[p + 3] = 255;
    }
    for b in boxes {
        draw_rect_rgba(&mut rgba, w, h, b);
    }
    let file = File::create(path).map_err(|e| format!("创建预览 PNG 失败：{e}"))?;
    let mut encoder = png::Encoder::new(file, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| format!("PNG 头写入失败：{e}"))?;
    writer.write_image_data(&rgba).map_err(|e| format!("PNG 数据写入失败：{e}"))
}

fn write_xanylabeling_json(
    json_path: &Path,
    image_filename: &str,
    w: u32,
    h: u32,
    boxes: &[YoloBox],
    yolo: &OrtYolo,
) -> Result<(), String> {
    let shapes: Vec<serde_json::Value> = boxes
        .iter()
        .map(|b| {
            json!({
                "label": yolo.class_name(b.cls),
                "score": (b.score * 1000.0).round() / 1000.0,
                "points": [
                    [(b.x1 * 10.0).round() / 10.0, (b.y1 * 10.0).round() / 10.0],
                    [(b.x2 * 10.0).round() / 10.0, (b.y2 * 10.0).round() / 10.0]
                ],
                "group_id": null,
                "description": "",
                "difficult": false,
                "shape_type": "rectangle",
                "flags": {},
                "attributes": {}
            })
        })
        .collect();

    let doc = json!({
        "version": "2.4.4",
        "flags": {},
        "shapes": shapes,
        "imagePath": image_filename,
        "imageData": null,
        "imageHeight": h,
        "imageWidth": w
    });

    let text = serde_json::to_string_pretty(&doc).map_err(|e| format!("JSON 序列化失败：{e}"))?;
    fs::write(json_path, text).map_err(|e| format!("写 JSON 失败：{e}"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let t_all = Instant::now();
    let root = std::env::current_dir()?;
    println!("工作目录：{}", root.display());

        let prelabel_only = std::env::args().any(|a| a == "--prelabel-only");
    let auto_label = std::env::args().any(|a| a == "--auto-label");
    if prelabel_only || auto_label {
        let dll_path = root.join("assets").join("onnxruntime.dll");
        let models_dir = root.join("assets").join("models");
        let yolo_engine = OrtYolo::load(
            &dll_path,
            &models_dir.join("yolo").join("yolo26n.onnx"),
            &models_dir.join("yolo").join("classes.txt"),
            4,
        )
        .map_err(|e| format!("初始化 ORT YOLO 失败：{e}"))?;

        let xany_dir = root.join("dataset_work").join("for_xanylabeling");
        let preview_dir = root.join("dataset_work").join("preview_check");
        if auto_label {
            if preview_dir.exists() {
                fs::remove_dir_all(&preview_dir)?;
            }
            fs::create_dir_all(&preview_dir)?;
        }
        let mut pngs: Vec<PathBuf> = fs::read_dir(&xany_dir)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("png")).unwrap_or(false))
            .collect();
        pngs.sort();

        let mut boxed_images = 0usize;
        let mut total_boxes = 0usize;
        let mut label_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut preview_saved = 0usize;
        let mut first_err: Option<String> = None;
        let total = pngs.len();
        for (i, p) in pngs.iter().enumerate() {
            let Ok((bgra, w, h)) = decode_png_bgra(p) else { continue };
            let yboxes = match yolo_engine.detect(&bgra, w, h, PRELABEL_MIN_SCORE) {
                Ok(b) => b,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    Vec::new()
                }
            };
            let img_name = p.file_name().unwrap().to_string_lossy().to_string();
            let json_path = p.with_extension("json");
            if auto_label {
                let pr = probe::probe_all(&bgra, w, h);
                let light = probe::is_mostly_light(&bgra, w, h);
                let (enriched, _has_dlg) = auto_enrich_boxes(&bgra, w, h, &pr, light, &yboxes, &yolo_engine);
                if !enriched.is_empty() {
                    boxed_images += 1;
                    total_boxes += enriched.len();
                    for b in &enriched {
                        *label_counts.entry(b.label.clone()).or_insert(0) += 1;
                    }
                }
                write_xanylabeling_json_labeled(&json_path, &img_name, w, h, &enriched)?;
                // 存几张带多标签的典型图做视觉验收
                let has_new = enriched.iter().any(|b| matches!(b.label.as_str(), "dialog_box" | "focus_ring" | "check_mark" | "red_dot"));
                if has_new && preview_saved < 8 && (i % 7 == 0 || preview_saved < 4) {
                    let _ = save_preview_png(&preview_dir.join(&img_name), &bgra, w, h, &enriched);
                    preview_saved += 1;
                }
            } else {
                if !yboxes.is_empty() {
                    boxed_images += 1;
                    total_boxes += yboxes.len();
                }
                write_xanylabeling_json(&json_path, &img_name, w, h, &yboxes, &yolo_engine)?;
            }
            if (i + 1) % 200 == 0 || (i + 1) == total {
                println!("  自动标注进度：{}/{total}（已标出 {boxed_images} 张 / {total_boxes} 框）", i + 1);
            }
        }
        if let Some(err) = first_err {
            eprintln!("警告：YOLO 推理首个错误：{err}");
        }
        println!("全自动标注完成：{boxed_images}/{total} 张标出共 {total_boxes} 个框，耗时 {:.1}s", t_all.elapsed().as_secs_f64());
        if auto_label {
            println!("各类标签数量统计：");
            for (k, v) in &label_counts {
                println!("  {k:<16} : {v} 个");
            }
        }
        return Ok(());
    }

    // 1. 收集所有实机截图
    let mut cands = Vec::new();
    collect_pngs(&root.join("dist").join("suspicious"), SourceKind::Suspicious, &mut cands);
    collect_pngs(&root.join("dist").join("trainingframes"), SourceKind::TrainingFrame, &mut cands);
    collect_pngs(&root.join("dist").join("captures"), SourceKind::Capture, &mut cands);
    println!("共发现实机截图：{} 张", cands.len());

    // 2. 多线程解码并计算 128-bit 感知哈希 + 像素探针
    let t_scan = Instant::now();
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8).min(12);
    let idx = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let total = cands.len();
    let scanned_all: Mutex<Vec<Option<ScannedImage>>> = Mutex::new(vec![None; total]);

    std::thread::scope(|s| {
        for _ in 0..workers {
            let cands_ref = &cands;
            let idx_ref = &idx;
            let done_ref = &done;
            let out_ref = &scanned_all;
            s.spawn(move || loop {
                let i = idx_ref.fetch_add(1, Ordering::Relaxed);
                if i >= cands_ref.len() {
                    break;
                }
                let cand = &cands_ref[i];
                if let Ok((bgra, w, h)) = decode_png_bgra(&cand.path) {
                    let hash = block_dhash_128(&bgra, w, h);
                    let p = probe::probe_all(&bgra, w, h);
                    let mut guard = out_ref.lock().unwrap();
                    guard[i] = Some(ScannedImage {
                        cand: cand.clone(),
                        width: w,
                        height: h,
                        hash,
                        probe: p,
                    });
                }
                let d = done_ref.fetch_add(1, Ordering::Relaxed) + 1;
                if d % 1000 == 0 || d == total {
                    println!("  扫描进度：{d}/{total}");
                }
            });
        }
    });

    let scanned: Vec<ScannedImage> = scanned_all.into_inner().unwrap().into_iter().flatten().collect();
    println!(
        "扫描解码完成：有效 {} 张，用时 {:.1}s",
        scanned.len(),
        t_scan.elapsed().as_secs_f64()
    );

    // 3. 智能去重（优先留 suspicious 错题本 + trainingframes，限流黑屏和重复球场）
    let mut selected: Vec<ScannedImage> = Vec::new();
    let mut kept_hashes: Vec<[u64; 2]> = Vec::new();
    let mut pitch_kept = 0usize;
    let mut black_kept = 0usize;

    const MAX_PITCH: usize = 90;
    const MAX_BLACK: usize = 15;
    const TARGET_MAX: usize = 1400;

    // 尝试两档去重阈值：先用常规精细阈值，若结果超出目标上限，再自动微调对 captures 的去重阈值
    let mut capture_menu_dist = 8u32;
    loop {
        selected.clear();
        kept_hashes.clear();
        pitch_kept = 0;
        black_kept = 0;

        for img in &scanned {
            let is_black = img.probe.mean_luma < 0.04;
            let is_pitch = (img.probe.pitch_ratio >= 0.30 || img.probe.dark_pitch_ratio >= 0.60)
                && img.probe.mask_dark_ratio < 0.55;

            if is_black {
                if black_kept >= MAX_BLACK {
                    continue;
                }
            } else if is_pitch && img.cand.source == SourceKind::Capture {
                if pitch_kept >= MAX_PITCH {
                    continue;
                }
            }

            let min_dist = match img.cand.source {
                SourceKind::TrainingFrame => 0,
                SourceKind::Suspicious => {
                    if is_black { 4 } else { 3 }
                }
                SourceKind::Capture => {
                    if is_pitch {
                        18
                    } else if is_black {
                        6
                    } else {
                        capture_menu_dist
                    }
                }
            };

            let dup = if min_dist == 0 {
                false
            } else {
                kept_hashes.iter().any(|h| hamming_128(*h, img.hash) <= min_dist)
            };
            if dup {
                continue;
            }

            if is_black {
                black_kept += 1;
            } else if is_pitch {
                pitch_kept += 1;
            }
            kept_hashes.push(img.hash);
            selected.push(img.clone());
        }

        if selected.len() <= TARGET_MAX || capture_menu_dist >= 22 {
            break;
        }
        capture_menu_dist += 2;
    }

    let susp_cnt = selected.iter().filter(|x| x.cand.source == SourceKind::Suspicious).count();
    let cap_cnt = selected.iter().filter(|x| x.cand.source == SourceKind::Capture).count();
    let tf_cnt = selected.iter().filter(|x| x.cand.source == SourceKind::TrainingFrame).count();
    println!(
        "去重完成：从 {} 张精简到 {} 张（疑难错题 {} + 常规抓图 {} + 训练帧 {}，球场 {}，黑屏 {}，阈值={}）",
        scanned.len(),
        selected.len(),
        susp_cnt,
        cap_cnt,
        tf_cnt,
        pitch_kept,
        black_kept,
        capture_menu_dist
    );

    // 4. 加载高速 ORT OCR + ORT YOLO26n
    let dll_path = root.join("assets").join("onnxruntime.dll");
    let models_dir = root.join("assets").join("models");
    let ocr_engine = OrtOcrEngine::load(
        &dll_path,
        &models_dir.join("v6-tiny").join("PP-OCRv6_det_small.onnx"),
        &models_dir.join("v6-tiny").join("PP-OCRv6_rec_small.onnx"),
        &models_dir.join("v6-tiny").join("ppocrv6_small_dict.txt"),
        960,
        4,
    )
    .map_err(|e| format!("初始化 ORT OCR 失败：{e}"))?;

    let yolo_engine = OrtYolo::load(
        &dll_path,
        &models_dir.join("yolo").join("yolo26n.onnx"),
        &models_dir.join("yolo").join("classes.txt"),
        4,
    )
    .map_err(|e| format!("初始化 ORT YOLO 失败：{e}"))?;

    // 5. 准备输出目录
    let out_root = root.join("dataset_work");
    let xany_dir = out_root.join("for_xanylabeling");
    let cls_root = out_root.join("classified_pages");
    if xany_dir.exists() {
        fs::remove_dir_all(&xany_dir)?;
    }
    if cls_root.exists() {
        fs::remove_dir_all(&cls_root)?;
    }
    fs::create_dir_all(&xany_dir)?;
    fs::create_dir_all(&cls_root)?;

    // 6. 对每张精华图跑高速 YOLO26n 预标注 + OCR 初分类
    let t_infer = Instant::now();
    let mut folder_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_boxes = 0usize;
    let mut boxed_images = 0usize;
    let sel_total = selected.len();

    for (i, item) in selected.iter().enumerate() {
        let Ok((bgra, w, h)) = decode_png_bgra(&item.cand.path) else {
            continue;
        };

        let boxes = yolo_engine.detect(&bgra, w, h, PRELABEL_MIN_SCORE).unwrap_or_default();
        if !boxes.is_empty() {
            boxed_images += 1;
            total_boxes += boxes.len();
        }

        let mut dets = DetCounts::default();
        dets.center_dialog_panel = item.probe.has_center_dialog_panel;
        let fw_f = w as f32;
        let fh_f = h as f32;
        for b in &boxes {
            if b.score >= 0.45 {
                let cx = ((b.x1 + b.x2) * 0.5) / fw_f;
                let cy = ((b.y1 + b.y2) * 0.5) / fh_f;
                match b.cls {
                    1 => {
                        dets.btn_back += 1;
                        if cx <= 0.35 && cy >= 0.84 {
                            dets.bottom_left_back = true;
                        }
                    }
                    2 => {
                        dets.btn_confirm += 1;
                        if (0.22..=0.78).contains(&cx) && (0.52..=0.86).contains(&cy) {
                            dets.center_confirm = true;
                        } else if cx >= 0.65 && cy >= 0.84 {
                            dets.bottom_right_confirm = true;
                        }
                    }
                    4 => dets.main_menu += 1,
                    5 => dets.item_row += 1,
                    _ => {}
                }
            }
        }

        // 纯黑图免跑 OCR
        let words = if item.probe.mean_luma >= 0.04 {
            ocr_engine.run_bgra_roi(&bgra, w, h, OcrRoi::Full).unwrap_or_default()
        } else {
            Vec::new()
        };

        let snap = OcrSnapshot {
            width: w,
            height: h,
            words: words
                .iter()
                .map(|wd| OcrSnapshotWord {
                    text: wd.t.clone(),
                    x: wd.x as f64,
                    y: wd.y as f64,
                    w: wd.w as f64,
                    h: wd.h as f64,
                })
                .collect(),
        };

        let ocr_res = OcrResult {
            words: words
                .iter()
                .map(|wd| {
                    OcrWord::new(wd.t.clone(), wd.x as f64, wd.y as f64, wd.w as f64, wd.h as f64)
                        .with_confidence(wd.s as f64)
                })
                .collect(),
            width: w,
            height: h,
        };

        let mostly_light = probe::is_mostly_light(&bgra, w, h);
        let classified = classify::classify(
            &snap,
            &to_probe_input(&item.probe, mostly_light),
            dets,
            ClassifyContext {
                allow_corner_in_match: true,
                login_recovery: false,
                cn: true,
            },
            Thresholds::default(),
        );
        let cw = cn_weekly_brain::classify_with_frame(&ocr_res, Some((&bgra, w, h)));
        let wk = weekly_brain::classify(&ocr_res, Some((&bgra, w, h)));
        let (enriched, has_dlg_box) = auto_enrich_boxes(
            &bgra,
            w,
            h,
            &item.probe,
            mostly_light,
            &boxes,
            &yolo_engine,
        );
        let folder = if has_dlg_box || (dets.center_dialog_panel && dets.center_confirm) {
            "04_弹窗与确认框"
        } else if classified.screen == Screen::InMatch
            && (classified.evidence.contains("可跳过") || dets.bottom_right_confirm)
        {
            "01b_比赛过场_可按RT跳过"
        } else {
            classify_folder(classified.screen, cw, wk, item.cand.source, &item.probe)
        };
        *folder_counts.entry(folder.to_string()).or_insert(0) += 1;

        let src_prefix = match item.cand.source {
            SourceKind::Suspicious => "susp",
            SourceKind::TrainingFrame => "tf",
            SourceKind::Capture => "cap",
        };
        let base_name = format!("{:04}_{}_{}_{}", i + 1, folder, src_prefix, item.cand.rel_tag);
        let img_name = format!("{base_name}.png");
        let json_name = format!("{base_name}.json");

        // 复制到 X-AnyLabeling 平铺目录 + 写出 12 类精准标注 JSON
        fs::copy(&item.cand.path, xany_dir.join(&img_name))?;
        write_xanylabeling_json_labeled(&xany_dir.join(&json_name), &img_name, w, h, &enriched)?;

        // 同时复制到初分类目录（供人工微调后训练“一眼认界面”模型）
        let cls_dir = cls_root.join(folder);
        fs::create_dir_all(&cls_dir)?;
        fs::copy(&item.cand.path, cls_dir.join(&img_name))?;

        if (i + 1) % 100 == 0 || (i + 1) == sel_total {
            println!(
                "  初分类与预标注进度：{}/{}（已耗时 {:.1}s）",
                i + 1,
                sel_total,
                t_infer.elapsed().as_secs_f64()
            );
        }
    }

    // 7. 生成 X-AnyLabeling 配置文件、推荐新版类别表、大白话标注指南与统计汇总
    let model_abs = root
        .join("assets")
        .join("models")
        .join("yolo")
        .join("yolo26n.onnx")
        .to_string_lossy()
        .replace('\\', "/");

    let yaml = format!(
        "type: yolov8\n\
         name: efootball_yolo26n\n\
         display_name: eFootball 现有 YOLO 模型\n\
         model_path: \"{model_abs}\"\n\
         input_width: 640\n\
         input_height: 640\n\
         iou_threshold: 0.45\n\
         confidence_threshold: 0.35\n\
         classes:\n\
         - player_card\n\
         - btn_back\n\
         - btn_confirm\n\
         - coin_bar\n\
         - main_menu\n\
         - item_row\n"
    );
    fs::write(out_root.join("xanylabeling_yolo26n.yaml"), yaml)?;

    let classes_v2 = "\
player_card
btn_back
btn_confirm
coin_bar
main_menu
item_row
focus_ring
check_mark
lock_icon
red_dot
dialog_box
key_prompt
";
    fs::write(out_root.join("classes_v2.txt"), classes_v2)?;

    let guide = "\
============================================================
  Ebot-r 实机图精华数据集 —— X-AnyLabeling 标注操作指南
============================================================

一、目录里有什么？（你的原图在 dist\\ 里，一张都没动）
1. for_xanylabeling\\
   - 里面是从 1 万张里去重挑出来的精华图。
   - 每一张图旁边都已经自动配好了同名的 .json 文件，里面画好了现有 YOLO26n 认出来的框！
   - 你用 X-AnyLabeling 直接打开这个文件夹，就能看到已经画好的框，只需要查漏补缺。

2. classified_pages\\
   - 已经按画面类型帮你自动分好了 10 个中文文件夹（比如：01_比赛中、04_弹窗与确认框、05_国服周活动 等）。
   - 以后用来训练“一眼认界面”小模型。你只需要用系统看图器扫一眼每个文件夹，把分错的少数几张拖到正确文件夹即可。

3. classes_v2.txt
   - 推荐的新版 12 个标注名称（保留原有 6 个 + 新增最关键的 6 个）：
     [原有 6 个]
     - player_card  ：球员卡片
     - btn_back     ：返回按钮（B 返回等）
     - btn_confirm  ：确认/继续/下一步/确定按钮
     - coin_bar     ：顶部金币/GP 栏
     - main_menu    ：主菜单大磁贴/导航入口
     - item_row     ：列表里的单行选项（如活动行、难度行、赛程行）

     [强烈建议顺手补标的新增 6 个]
     - focus_ring   ：当前光标选中的高亮框/发光边框（最值钱！标了它以后再也不用盲按方向键）
     - check_mark   ：蓝勾/绿勾/已完成打勾图标
     - lock_icon    ：未解锁的小锁头图标
     - red_dot      ：可领奖/未读小红点
     - dialog_box   ：弹窗/对话框的整个白色或深色方框（区分弹窗和背景）
     - key_prompt   ：屏幕角落的手柄按键提示图标（如 A、B、RT、Start）

二、在 X-AnyLabeling 里怎么开始标？
1. 打开 X-AnyLabeling。
2. 点左上角「打开目录 (Open Dir)」，选中：
     B:\\Efootball挂机软件\\dataset_work\\for_xanylabeling
3. 你会看到大部分图上已经自动画好了框！
4. 按键盘 D 下一张、A 上一张、R 画矩形框、Del 删错框：
   - 看到框歪的拖正，框错的删掉；
   - 顺手把新加的 focus_ring（选中高亮框）、dialog_box（弹窗框）、check_mark（打勾）、lock_icon（小锁）框出来。
5. 如果想在软件里手动再跑一次自动框选，可以在菜单「AI -> 加载自定义模型」里选中：
     B:\\Efootball挂机软件\\dataset_work\\xanylabeling_yolo26n.yaml

标完之后告诉我一声，我直接帮你把这批数据拿去重新训练升级版 YOLO26n + 一眼认界面模型！
";
    fs::write(out_root.join("README_标注指南.txt"), guide)?;

    let summary = json!({
        "total_scanned": scanned.len(),
        "selected_total": selected.len(),
        "selected_suspicious": susp_cnt,
        "selected_capture": cap_cnt,
        "selected_training_frames": tf_cnt,
        "prelabeled_images_with_boxes": boxed_images,
        "prelabeled_total_boxes": total_boxes,
        "dedup_hamming_threshold": capture_menu_dist,
        "classified_counts": folder_counts,
        "elapsed_sec": (t_all.elapsed().as_secs_f64() * 10.0).round() / 10.0,
    });
    fs::write(out_root.join("summary.json"), serde_json::to_string_pretty(&summary)?)?;

    println!("\n================ 全部完成 ================");
    println!("总耗时：{:.1}s", t_all.elapsed().as_secs_f64());
    println!("精选图片：{} 张（其中 {} 张已自动预标出共 {} 个框）", selected.len(), boxed_images, total_boxes);
    println!("自动初分类统计：");
    for (k, v) in &folder_counts {
        println!("  {k:<24} : {v} 张");
    }
    println!("输出目录：{}", out_root.display());
    Ok(())
}
