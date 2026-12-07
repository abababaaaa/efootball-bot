//! 黑底 + 居中浅色面板探针。对应 C# `PopupBrain.IsDialogPanelOnBlack` 那一套像素闸门
//! （`PanelRect` / `BrightExtent` / `RingLuma` / `OutsideDarkShareOf` / `MedianChroma`）。
//!
//! # 为什么单开一层
//!
//! 掉线重连弹窗是**系统级**的：游戏与服务器通讯中断时自己弹出来，盖在任何界面上，
//! 场景层看不见它（判 `Unknown` 后盲按 A，正好按在默认焦点「取消」上 = 放弃重连，
//! 游戏退回标题/黑屏，挂机整夜空转）。所以只能在引擎层用像素版式认它。
//!
//! # 立论原文（正式版注释，逐字保留）
//!
//! 「面板矩形之外整屏的暗像素占比：系统弹窗背后是一整层黑遮罩 —— 实机重连帧实测 0.999；
//! 而活动页里浮起来的浅色面板（2026-11-20 16:04 教练天梯赛「请选择参赛模式」）只有 0.614。」
//!
//! 「2026-11-20 15:23 实机误判（天梯活动页被当弹窗连点「下 + A」）的原因就是老版只查
//! 『四周暗 + 中央亮』，深色活动页、过场图全能过；收紧到『真是一枚居中矩形面板』后，
//! 191 张实机帧里只有 7 张（真弹窗 / 结算确认页）能过，还都要再过一遍 OCR 词数闸。」
//!
//! # 顶带的那个坑（必须照抄，改回去会整套失效）
//!
//! 正式版 2026-11-25 实测：`FrameData` 是 WGC **整窗帧**（客户区 + 标题栏/边框），
//! 顶部 4~5% 帧高是窗口标题栏而不是画面。标题栏一旦是浅色（Win11 浅色主题/白标题栏），
//! 旧带 `0.02~0.10` 的中位亮度直接 > 30 → 这条闸恒 false → 整套弹窗识别失效。
//! 收到 `0.055~0.13` 之后既避开标题栏，又仍落在面板上方那条黑遮罩带里。

use crate::region;

/// 面板亮像素的亮度下限（实机弹窗面板是 200–232 浅灰，聚焦键青蓝 RGB(33,150,243) 亮度 131）。
const PANEL_LUMA: i32 = 110;
/// 面板外「暗像素」的亮度上限。
const OUTSIDE_DARK_PIXEL: i32 = 12;
/// 面板外整屏里暗像素的最低占比（重连帧 0.999 / 天梯活动页 0.614）。
const OUTSIDE_DARK_SHARE: f64 = 0.90;
/// 扫描线两侧的「黑遮罩」中位亮度上限。
const MASK_LUMA: i32 = 30;
/// 面板外那一圈的中位亮度上限。
const RING_LUMA_MAX: i32 = 45;
/// 面板内部的浅灰下限与低饱和上限。
const INNER_LUMA_MIN: i32 = 150;
const INNER_CHROMA_MAX: i32 = 32;

/// 面板矩形（归一化 x0/x1/y0/y1）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelRect {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
}

impl PanelRect {
    pub fn width(&self) -> f64 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f64 {
        self.y1 - self.y0
    }

    pub fn center_x(&self) -> f64 {
        (self.x0 + self.x1) / 2.0
    }

    pub fn center_y(&self) -> f64 {
        (self.y0 + self.y1) / 2.0
    }
}

#[inline]
fn valid(bgra: &[u8], w: u32, h: u32) -> bool {
    w >= 16 && h >= 16 && bgra.len() >= (w * h * 4) as usize
}

/// 一个像素的整数亮度 `(b+g+r)/3`（与 C# 弹窗探针同一套算法，注意**不是** RegionProbe 的加权亮度）。
#[inline]
fn avg_luma(b: u8, g: u8, r: u8) -> i32 {
    (b as i32 + g as i32 + r as i32) / 3
}

#[inline]
fn median_f64(values: &mut Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values[values.len() / 2]
}

#[inline]
fn median_i32(values: &mut Vec<i32>) -> i32 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

/// 某条扫描线上的亮段范围（归一化 start/end）：亮度 ≥ 110 的最早/最末采样点，
/// 并要求该线至少 35% 是亮的（碎亮块不是面板）。
pub fn bright_extent(bgra: &[u8], w: u32, h: u32, horizontal: bool, at: f64) -> Option<(f64, f64)> {
    if !valid(bgra, w, h) {
        return None;
    }
    let n = if horizontal { w } else { h } as i32;
    let fixed_max = if horizontal { h } else { w } as i32 - 1;
    let fixed = ((if horizontal { h } else { w } as f64) * at) as i32;
    let fixed = fixed.clamp(0, fixed_max);
    let mut first: i32 = -1;
    let mut last: i32 = -1;
    let mut hits: i32 = 0;
    let mut samples: i32 = 0;
    let mut i = 0i32;
    while i < n {
        samples += 1;
        let (x, y) = if horizontal {
            (i as u32, fixed as u32)
        } else {
            (fixed as u32, i as u32)
        };
        let p = ((y * w + x) * 4) as usize;
        if avg_luma(bgra[p], bgra[p + 1], bgra[p + 2]) >= PANEL_LUMA {
            hits += 1;
            if first < 0 {
                first = i;
            }
            last = i;
        }
        i += 2;
    }
    if first < 0 || hits * 100 < samples * 35 {
        return None;
    }
    Some((first as f64 / n as f64, (last + 1) as f64 / n as f64))
}

/// 沿 9 条横线 / 9 条竖线各取「亮度 ≥ 110 的最左、最右像素」，用中位数收敛成一枚矩形，
/// 并要求至少 60% 的线跟中位数对得上（漂移大 = 不是一枚面板，是页面亮区）。
///
/// 注意不能用「最长连续亮段」：实机弹窗里标题和按钮都是深色，会把纵向亮段打断成好几截
/// （测得纵向最长 run 覆盖只有 0.45，而整个面板 0.49 —— 必须用 min/max extent）。
pub fn panel_rect(bgra: &[u8], w: u32, h: u32) -> Option<PanelRect> {
    if !valid(bgra, w, h) {
        return None;
    }
    let mut h_starts: Vec<f64> = Vec::with_capacity(9);
    let mut h_ends: Vec<f64> = Vec::with_capacity(9);
    let mut y = 0.30;
    while y <= 0.7001 {
        if let Some((a, b)) = bright_extent(bgra, w, h, true, y) {
            h_starts.push(a);
            h_ends.push(b);
        }
        y += 0.05;
    }
    let mut v_starts: Vec<f64> = Vec::with_capacity(9);
    let mut v_ends: Vec<f64> = Vec::with_capacity(9);
    let mut x = 0.30;
    while x <= 0.7001 {
        if let Some((a, b)) = bright_extent(bgra, w, h, false, x) {
            v_starts.push(a);
            v_ends.push(b);
        }
        x += 0.05;
    }
    if h_starts.len() < 5 || v_starts.len() < 5 {
        return None;
    }
    let mut hs = h_starts.clone();
    let mut he = h_ends.clone();
    let mut vs = v_starts.clone();
    let mut ve = v_ends.clone();
    let hx0 = median_f64(&mut hs);
    let hx1 = median_f64(&mut he);
    let vy0 = median_f64(&mut vs);
    let vy1 = median_f64(&mut ve);
    if hx1 - hx0 < 0.20 || vy1 - vy0 < 0.12 {
        return None;
    }
    let h_agree = h_starts
        .iter()
        .zip(h_ends.iter())
        .filter(|(a, b)| (**a - hx0).abs() <= 0.06 && (**b - hx1).abs() <= 0.06)
        .count();
    let v_agree = v_starts
        .iter()
        .zip(v_ends.iter())
        .filter(|(a, b)| (**a - vy0).abs() <= 0.06 && (**b - vy1).abs() <= 0.06)
        .count();
    if h_agree * 10 < h_starts.len() * 6 || v_agree * 10 < v_starts.len() * 6 {
        return None;
    }
    Some(PanelRect {
        x0: hx0,
        x1: hx1,
        y0: vy0,
        y1: vy1,
    })
}

/// 面板外面那圈（左右上下各 0.012–0.05 宽的一条）中位亮度的最大值；
/// 判不出来的条数不足两条时返回 999（按「亮」处理 = 不认）。
pub fn ring_luma(bgra: &[u8], w: u32, h: u32, rect: PanelRect) -> i32 {
    if !valid(bgra, w, h) {
        return 999;
    }
    let mut worst = -1i32;
    let mut bands = 0u32;
    let mut band = |x0: f64, x1: f64, y0: f64, y1: f64| {
        if x1 - x0 < 0.008 || y1 - y0 < 0.008 {
            return;
        }
        if x0 < 0.0 || y0 < 0.0 || x1 > 1.0 || y1 > 1.0 {
            return;
        }
        bands += 1;
        let l = region::median_luma(bgra, w, h, x0, x1, y0, y1);
        if l > worst {
            worst = l;
        }
    };
    band(rect.x0 - 0.05, rect.x0 - 0.012, rect.y0 + 0.04, rect.y1 - 0.04);
    band(rect.x1 + 0.012, rect.x1 + 0.05, rect.y0 + 0.04, rect.y1 - 0.04);
    band(rect.x0 + 0.04, rect.x1 - 0.04, rect.y0 - 0.05, rect.y0 - 0.012);
    band(rect.x0 + 0.04, rect.x1 - 0.04, rect.y1 + 0.012, rect.y1 + 0.05);
    if bands < 2 {
        return 999;
    }
    worst
}

/// 面板矩形之外整屏的暗像素（亮度 ≤ 12）占比（4px 网格取样，跳过面板内部）。
pub fn outside_dark_share_of(bgra: &[u8], w: u32, h: u32, rect: PanelRect) -> f64 {
    if !valid(bgra, w, h) {
        return 0.0;
    }
    let ix0 = (rect.x0 * w as f64) as i64;
    let ix1 = (rect.x1 * w as f64) as i64;
    let iy0 = (rect.y0 * h as f64) as i64;
    let iy1 = (rect.y1 * h as f64) as i64;
    let mut dark: i64 = 0;
    let mut total: i64 = 0;
    let mut y: u32 = 0;
    while y < h {
        let mut x: u32 = 0;
        while x < w {
            let inside = (x as i64) >= ix0
                && (x as i64) < ix1
                && (y as i64) >= iy0
                && (y as i64) < iy1;
            if !inside {
                total += 1;
                let i = ((y * w + x) * 4) as usize;
                if avg_luma(bgra[i], bgra[i + 1], bgra[i + 2]) <= OUTSIDE_DARK_PIXEL {
                    dark += 1;
                }
            }
            x += 4;
        }
        y += 4;
    }
    if total == 0 {
        0.0
    } else {
        dark as f64 / total as f64
    }
}

/// 区域色度中位数（每像素 max−min 通道差）：浅灰弹窗 ≈0，金色徽章 / 彩色海报 ≫30。
pub fn median_chroma(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let px0 = (x0 * w as f64).clamp(0.0, w as f64 - 1.0) as u32;
    let px1 = (x1 * w as f64).clamp(px0 as f64 + 1.0, w as f64) as u32;
    let py0 = (y0 * h as f64).clamp(0.0, h as f64 - 1.0) as u32;
    let py1 = (y1 * h as f64).clamp(py0 as f64 + 1.0, h as f64) as u32;
    let mut vals: Vec<i32> = Vec::new();
    let mut y = py0;
    while y < py1 {
        let mut x = px0;
        while x < px1 {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            let mx = b.max(g).max(r);
            let mn = b.min(g).min(r);
            vals.push(mx - mn);
            x += 3;
        }
        y += 3;
    }
    median_i32(&mut vals)
}

/// 按钮周围的青蓝填充占比。实机焦点键是填充青蓝（RGB 33,150,243，亮度 131），
/// 未聚焦是纯白（255）—— 亮度阈值 120 两枚都过，所以焦点必须靠色相判。
///
/// `word` 是 `(中心 x, 中心 y, 宽, 高)`，全部归一化 —— 与 `OcrWord` 的字段语义一致
/// （C# 的 `OcrWord.X/Y` 是左上角、另有 `CenterX/CenterY`；Rust 侧 `x/y` 直接就是中心，
/// 所以这里按「中心 ± 半宽半高」还原成矩形，不要照抄 C# 的 `w.X … w.X + w.W`）。
pub fn accent_share(bgra: &[u8], w: u32, h: u32, word: (f64, f64, f64, f64)) -> f64 {
    if w == 0 || h == 0 || !valid(bgra, w, h) {
        return 0.0;
    }
    let (cx, cy, ww, wh) = word;
    let pad_x = 0.06;
    let pad_y = wh * 0.6;
    let x0 = ((cx - ww / 2.0 - pad_x) * w as f64).clamp(0.0, w as f64 - 1.0) as u32;
    let x1 = ((cx + ww / 2.0 + pad_x) * w as f64).clamp(0.0, w as f64) as u32;
    let y0 = ((cy - wh / 2.0 - pad_y) * h as f64).clamp(0.0, h as f64 - 1.0) as u32;
    let y1 = ((cy + wh / 2.0 + pad_y) * h as f64).clamp(0.0, h as f64) as u32;
    let mut hit = 0i64;
    let mut total = 0i64;
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            total += 1;
            if b >= 150 && b - r >= 70 && b - g >= 40 {
                hit += 1;
            }
            x += 1;
        }
        y += 1;
    }
    if total == 0 {
        0.0
    } else {
        hit as f64 / total as f64
    }
}

/// 黑底 + 居中浅色面板：浮在近黑画面上的一枚系统弹窗（重连弹窗的版式特征）。
///
/// 只作 OCR 读不出字时的兜底，五道闸缺一不可：
/// 1. 四条边框近黑（弹窗背后是整屏黑遮罩）；
/// 2. 九条横线 + 九条竖线上的亮段收敛到同一枚矩形；
/// 3. 矩形外面一圈仍是黑的；
/// 4. 面板外整屏几乎全黑（暗像素 ≥ 90%）；
/// 5. 矩形内部浅灰、低饱和、平整（金色徽章 / 彩色海报 / 渐变加载图都不算）。
pub fn is_dialog_panel_on_black(bgra: &[u8], w: u32, h: u32) -> bool {
    if w < 320 || h < 240 || !valid(bgra, w, h) {
        return false;
    }
    // ★顶带 0.055~0.13（不是 0.02~0.10）：FrameData 是整窗帧，顶部 4~5% 是窗口标题栏。
    if region::median_luma(bgra, w, h, 0.05, 0.95, 0.055, 0.13) > MASK_LUMA {
        return false;
    }
    if region::median_luma(bgra, w, h, 0.05, 0.95, 0.90, 0.98) > MASK_LUMA {
        return false;
    }
    if region::median_luma(bgra, w, h, 0.02, 0.10, 0.30, 0.70) > MASK_LUMA {
        return false;
    }
    if region::median_luma(bgra, w, h, 0.90, 0.98, 0.30, 0.70) > MASK_LUMA {
        return false;
    }
    let Some(rect) = panel_rect(bgra, w, h) else {
        return false;
    };
    let pw = rect.width();
    let ph = rect.height();
    if !(0.25..=0.92).contains(&pw) || !(0.15..=0.88).contains(&ph) {
        return false;
    }
    if (rect.center_x() - 0.5).abs() > 0.12 {
        return false;
    }
    let cy = rect.center_y();
    if !(0.28..=0.72).contains(&cy) {
        return false;
    }
    if ring_luma(bgra, w, h, rect) > RING_LUMA_MAX {
        return false;
    }
    if outside_dark_share_of(bgra, w, h, rect) < OUTSIDE_DARK_SHARE {
        return false;
    }
    let ix0 = rect.x0 + 0.06;
    let ix1 = rect.x1 - 0.06;
    let iy0 = rect.y0 + 0.06;
    let iy1 = rect.y1 - 0.06;
    if ix1 - ix0 < 0.05 || iy1 - iy0 < 0.03 {
        return false;
    }
    if region::median_luma(bgra, w, h, ix0, ix1, iy0, iy1) < INNER_LUMA_MIN {
        return false;
    }
    median_chroma(bgra, w, h, ix0, ix1, iy0, iy1) <= INNER_CHROMA_MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一帧 BGRA（BGRA 顺序），默认全黑，按矩形涂色。
    fn frame(w: u32, h: u32, rects: &[(f64, f64, f64, f64, (u8, u8, u8))]) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for (x0, x1, y0, y1, (b, g, r)) in rects {
            let ys = (h as f64 * y0) as u32;
            let ye = (h as f64 * y1) as u32;
            let xs = (w as f64 * x0) as u32;
            let xe = (w as f64 * x1) as u32;
            for y in ys..ye {
                for x in xs..xe {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = *b;
                    buf[i + 1] = *g;
                    buf[i + 2] = *r;
                    buf[i + 3] = 255;
                }
            }
        }
        buf
    }

    #[test]
    fn black_screen_with_a_centered_gray_panel_is_recognised() {
        // 实机重连帧的版式：整屏黑 + 面板 x 0.21–0.79 / y 0.19–0.81 / 浅灰 232
        let f = frame(1280, 720, &[(0.21, 0.79, 0.19, 0.81, (232, 232, 232))]);
        assert!(is_dialog_panel_on_black(&f, 1280, 720));
    }

    #[test]
    fn window_title_bar_does_not_break_the_top_band() {
        // Win11 浅色主题：整窗帧顶部 0.02~0.05 是白标题栏。
        // 旧带 0.02~0.10 会被它拉亮 → 恒 false；现在的带 0.055~0.13 完全避开。
        let f = frame(
            1280,
            720,
            &[
                (0.0, 1.0, 0.02, 0.05, (255, 255, 255)),
                (0.21, 0.79, 0.19, 0.81, (232, 232, 232)),
            ],
        );
        assert!(is_dialog_panel_on_black(&f, 1280, 720));
    }

    #[test]
    fn activity_page_with_light_panel_is_rejected_by_the_dark_share_gate() {
        // 2026-11-20 16:04 教练天梯赛「请选择参赛模式」：面板几何和重连弹窗一模一样，
        // 但面板外还浮着活动页的卡片与金色文字 → 暗像素占比只有 0.614。
        let mut rects = vec![(0.21, 0.79, 0.19, 0.81, (232, 232, 232))];
        // 面板外四块彩色卡片（亮度够高，不算暗像素）
        rects.push((0.02, 0.19, 0.20, 0.60, (40, 40, 200)));
        rects.push((0.81, 0.98, 0.20, 0.60, (40, 40, 200)));
        rects.push((0.21, 0.79, 0.84, 0.94, (30, 30, 180)));
        let f = frame(1280, 720, &rects);
        assert!(!is_dialog_panel_on_black(&f, 1280, 720));
    }

    #[test]
    fn bright_frames_are_never_a_dialog_panel() {
        let f = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (240, 240, 240))]);
        assert!(!is_dialog_panel_on_black(&f, 1280, 720));
    }

    #[test]
    fn colour_heavy_panel_interior_is_rejected() {
        // 面板内部是彩色海报（高饱和）→ 内部色度闸拦下
        let f = frame(1280, 720, &[(0.21, 0.79, 0.19, 0.81, (20, 200, 240))]);
        assert!(!is_dialog_panel_on_black(&f, 1280, 720));
    }

    #[test]
    fn tiny_frame_is_rejected() {
        let f = vec![0u8; 100 * 80 * 4];
        assert!(!is_dialog_panel_on_black(&f, 100, 80));
        assert!(panel_rect(&f, 100, 80).is_none());
    }

    #[test]
    fn dark_share_only_counts_outside_the_panel() {
        let f = frame(1280, 720, &[(0.21, 0.79, 0.19, 0.81, (232, 232, 232))]);
        let rect = panel_rect(&f, 1280, 720).expect("应当识别出面板");
        let share = outside_dark_share_of(&f, 1280, 720, rect);
        assert!(share > 0.98, "面板外应几乎全黑，实际 {share}");
    }

    #[test]
    fn accent_share_separates_the_focused_blue_button_from_a_white_one() {
        // 焦点键填充青蓝 RGB(33,150,243) → BGRA=(243,150,33)
        let blue = frame(1280, 720, &[(0.30, 0.70, 0.50, 0.56, (243, 150, 33))]);
        let white = frame(1280, 720, &[(0.30, 0.70, 0.50, 0.56, (255, 255, 255))]);
        let word = (0.50, 0.53, 0.10, 0.030);
        let sb = accent_share(&blue, 1280, 720, word);
        let sw = accent_share(&white, 1280, 720, word);
        assert!(sb >= 0.35, "青蓝按钮占比应远超 0.35，实际 {sb}");
        assert!(sw < 0.05, "白按钮不该有色相命中，实际 {sw}");
    }

    #[test]
    fn median_chroma_tells_gray_from_gold() {
        let gray = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (232, 232, 232))]);
        // 金色徽章 (255,200,30) → BGRA=(30,200,255)
        let gold = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (30, 200, 255))]);
        assert!(median_chroma(&gray, 1280, 720, 0.2, 0.8, 0.2, 0.8) <= 32);
        assert!(median_chroma(&gold, 1280, 720, 0.2, 0.8, 0.2, 0.8) > 32);
    }
}
