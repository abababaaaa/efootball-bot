//! 区域像素探针（共享实现）。对应 C# `Core/Vision/RegionProbe.cs`。
//!
//! # 为什么要单开一层
//!
//! 正式版注释原话：「此前 `CountGray`/`CountGreen`/`MedianLuma` 在 WeeklyBrain /
//! CnWeeklyBrain / MyLeagueBrain 各有一份逐字相同的副本，`HasTopTabs` 在
//! PeakLadderBrain / CnWeeklyBrain 各一份 —— 改一处漏两处是历次改判定的常见事故源。
//! 各调用点的**阈值仍留在调用点**（不同界面的绿勾/灰锁实测算出来的计数不同），
//! 本模块只提供计数，不夹带任何判定语义。」
//!
//! # 基准分辨率换算（不是可选的优化，是正确性）
//!
//! 所有探针阈值（≥25 灰、≥40 绿、≥300 蓝…）都是在 **1280×720** 实机帧上标定出来的。
//! 捕获链会把画面高度压到 720，但**宽度随宽高比变**（16:9=1280、16:10=1152、
//! 4:3=960、21:9=1720），而 2px 步进采样的命中点数正比于像素面积 —— 同一个蓝底
//! 在 21:9 上只能数出 74%、在 4:3 上会数出 133%，刚好卡在阈值附近就会漏判「已选中」。
//! 基准取 1280×720 时，**720p 场景的换算系数恰为 1.0（逐像素等价）**，只修正其它几何。

/// 计数基准分辨率（所有探针阈值的标定依据）。
pub const REF_WIDTH: u32 = 1280;
pub const REF_HEIGHT: u32 = 720;

/// 帧相对基准分辨率的面积比（= 基准采样点数 / 当前采样点数）。
pub fn area_factor(w: u32, h: u32) -> f64 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    (REF_WIDTH as f64 * REF_HEIGHT as f64) / (w as f64 * h as f64)
}

/// 把当前帧的采样计数换算到 1280×720 基准（调用点阈值保持不变）。
pub fn to_reference(count: i32, w: u32, h: u32) -> i32 {
    if count == 0 {
        return 0;
    }
    (count as f64 * area_factor(w, h)).round() as i32
}

#[inline]
fn valid(bgra: &[u8], w: u32, h: u32) -> bool {
    w >= 100 && h >= 100 && bgra.len() >= (w * h * 4) as usize
}

/// 亮度（0~255）。**算术平均**——正式版 `RegionProbe.MedianLuma` 用的是
/// `(b+g+r)/3`，而所有调用点阈值（≥120 聚焦 / <170 不算亮 / ≥200 白底…）
/// 都是在这套口径上标定的。早先这里用过 BT.601 加权（0.299R+0.587G+0.114B），
/// 数值比算术平均低 1~6 点，卡在阈值边上的帧就会翻判。
#[inline]
fn luma(b: u8, g: u8, r: u8) -> f64 {
    ((b as u16 + g as u16 + r as u16) / 3) as f64
}

/// 区域内蓝色像素计数（2px 步进）。判据 `b > 110 && b > r+55 && b > g+55`。
///
/// 用于「奖励面板已选中」这类整块变深蓝的判定，以及蓝底按钮的存在性。
pub fn count_blue(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let ystart = ((h as f64 * y0) as u32).max(0);
    let yend = ((h as f64 * y1) as u32).min(h);
    let xstart = ((w as f64 * x0) as u32).max(0);
    let xend = ((w as f64 * x1) as u32).min(w);
    let mut count = 0i32;
    let mut y = ystart;
    while y < yend {
        let mut x = xstart;
        while x < xend {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            if b > 110 && b > r + 55 && b > g + 55 {
                count += 1;
            }
            x += 2;
        }
        y += 2;
    }
    count
}

/// 蓝色计数换算到 1280×720 基准。
pub fn count_blue_ref(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    to_reference(count_blue(bgra, w, h, x0, x1, y0, y1), w, h)
}

/// 区域内灰色像素计数（2px 步进）。判据 `max-min < 30 && 90 <= lum <= 220`。
///
/// 用于「未解锁 / 灰态」列表行判定：周活动挑战卡的锁头图标区
/// （`right-0.055 ~ right-0.005`、`0.760 ~ 0.850`）实机锁态 44 灰像素、
/// 白卡同位只有 3，调用点阈值取 25。
pub fn count_gray(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let ystart = (h as f64 * y0).max(0.0) as u32;
    let yend = ((h as f64 * y1) as u32).min(h);
    let xstart = (w as f64 * x0).max(0.0) as u32;
    let xend = ((w as f64 * x1) as u32).min(w);
    let mut count = 0i32;
    let mut y = ystart;
    while y < yend {
        let mut x = xstart;
        while x < xend {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            let mx = r.max(g).max(b);
            let mn = r.min(g).min(b);
            let lum = (r + g + b) / 3;
            if mx - mn < 30 && (90..=220).contains(&lum) {
                count += 1;
            }
            x += 2;
        }
        y += 2;
    }
    count
}

/// 灰色计数换算到 1280×720 基准。
pub fn count_gray_ref(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    to_reference(count_gray(bgra, w, h, x0, x1, y0, y1), w, h)
}

/// 区域内绿色像素计数（2px 步进）。判据 `g > 100 && g > r+40 && g > b+40`。
///
/// 用于「绿底白勾的完成徽章」。**别和 `probe::count_green` 混用**：那个数的是
/// 整帧绿草比例（球场判据），这里数的是指定小区域的绿像素个数。
pub fn count_green_area(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let ystart = (h as f64 * y0).max(0.0) as u32;
    let yend = ((h as f64 * y1) as u32).min(h);
    let xstart = (w as f64 * x0).max(0.0) as u32;
    let xend = ((w as f64 * x1) as u32).min(w);
    let mut count = 0i32;
    let mut y = ystart;
    while y < yend {
        let mut x = xstart;
        while x < xend {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            if g > 100 && g > r + 40 && g > b + 40 {
                count += 1;
            }
            x += 2;
        }
        y += 2;
    }
    count
}

/// 绿色计数换算到 1280×720 基准。
pub fn count_green_ref(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    to_reference(count_green_area(bgra, w, h, x0, x1, y0, y1), w, h)
}

/// 区域内红色像素计数（2px 步进）。判据 `r >= 80 && r > g+45 && r > b+45`。
///
/// **阈值低到 80 是实机校准出来的**：弹窗打开时整页被压暗，同一个红色徽章
/// 会从 (255,32,26) 掉到 (112,26,21) —— 按 `r > 140` 判会在弹窗帧上漏检，
/// 于是「比赛计划有未读红点」在压暗帧上永远读成没有。
pub fn count_red(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let ystart = (h as f64 * y0).max(0.0) as u32;
    let yend = ((h as f64 * y1) as u32).min(h);
    let xstart = (w as f64 * x0).max(0.0) as u32;
    let xend = ((w as f64 * x1) as u32).min(w);
    let mut count = 0i32;
    let mut y = ystart;
    while y < yend {
        let mut x = xstart;
        while x < xend {
            let i = ((y * w + x) * 4) as usize;
            let (b, g, r) = (bgra[i] as i32, bgra[i + 1] as i32, bgra[i + 2] as i32);
            if r >= 80 && r > g + 45 && r > b + 45 {
                count += 1;
            }
            x += 2;
        }
        y += 2;
    }
    count
}

/// 红色计数换算到 1280×720 基准。
pub fn count_red_ref(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    to_reference(count_red(bgra, w, h, x0, x1, y0, y1), w, h)
}

/// 顶部页签行（`y < 0.15` 的词拼接）是否同时含 推荐 / 签约 / 商店。
///
/// 国服主页（推荐|比赛|签约|商店…）的通用特征，天梯 / 周活动共用。
/// **只取 y<0.15**：页面正文里也可能出现这三个词，不限 y 会把
/// 「活动详情里写着『可前往商店』」判成主页。
pub fn has_top_tabs(ocr: &crate::ocr_result::OcrResult) -> bool {
    let top: String = ocr
        .words
        .iter()
        .filter(|w| w.center_y() < 0.15)
        .map(|w| w.norm().norm().replace(' ', ""))
        .collect::<Vec<_>>()
        .join("|");
    top.contains("推荐") && top.contains("签约") && top.contains("商店")
}

pub const CN_MATCH_TAB: (f64, f64) = (494.0 / 1280.0, 56.0 / 720.0);

pub fn cn_tab_x(index: usize) -> f64 {
    (348.0 + index as f64 * 146.0) / 1280.0
}

/// 至少三个不同的标题在各自的槽位中，过滤正文中的同名词。
pub fn has_cn_home_bar<'a>(words: impl Iterator<Item = (&'a str, f64, f64)>) -> bool {
    let mut hits = 0u8;
    for (text, x, y) in words {
        if (y - CN_MATCH_TAB.1).abs() < 0.035 {
            let label = text.replace(' ', "");
            if let Some(i) = ["推荐", "比赛", "俱乐部", "签约", "商店"].iter().position(|s| *s == label) {
                if (x - cn_tab_x(i)).abs() < 0.045 {
                    hits |= 1 << i;
                }
            }
        }
    }
    hits.count_ones() >= 3
}

/// 区域内亮度中位数（3px 步进）。用中位数抗文字/图标干扰，
/// 用于「聚焦白卡 vs 未聚焦深灰卡」这类整体明暗判别。
pub fn median_luma(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> i32 {
    if !valid(bgra, w, h) {
        return 0;
    }
    let ystart = (h as f64 * y0) as u32;
    let yend = ((h as f64 * y1) as u32).min(h);
    let xstart = (w as f64 * x0) as u32;
    let xend = ((w as f64 * x1) as u32).min(w);
    let mut lumas: Vec<u8> = Vec::new();
    let mut y = ystart;
    while y < yend {
        let mut x = xstart;
        while x < xend {
            let i = ((y * w + x) * 4) as usize;
            let v = luma(bgra[i], bgra[i + 1], bgra[i + 2]);
            lumas.push(v.round().clamp(0.0, 255.0) as u8);
            x += 3;
        }
        y += 3;
    }
    if lumas.is_empty() {
        return 0;
    }
    lumas.sort_unstable();
    lumas[lumas.len() / 2] as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一帧 BGRA：默认全黑，`paint` 里给出矩形与颜色。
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
    fn reference_factor_is_one_at_720p_and_scales_elsewhere() {
        assert!((area_factor(1280, 720) - 1.0).abs() < 1e-9);
        // 21:9（1720×720）采样点更少 → 换算系数 < 1（把少数的点放大回基准）
        assert!(area_factor(1720, 720) < 1.0);
        // 4:3（960×720）采样点更多 → 换算系数 > 1（把多数的点压回基准）
        assert!(area_factor(960, 720) > 1.0);
        // 零尺寸不 panic，退回 1.0
        assert_eq!(area_factor(0, 0), 1.0);
    }

    #[test]
    fn to_reference_keeps_zero_and_rounds() {
        assert_eq!(to_reference(0, 1280, 720), 0);
        assert_eq!(to_reference(100, 1280, 720), 100);
        // 21:9（1720×720）面积更大 → 同一块区域数出的命中点更多，换算回基准要压小（×0.744）
        let scaled = to_reference(100, 1720, 720);
        assert!((scaled - 74).abs() <= 1, "got {scaled}");
    }

    #[test]
    fn deep_blue_panel_counts_as_chosen() {
        // 整块深蓝 (0,0,151)：b=151 > 110 且 b > r+55、b > g+55
        let f = frame(1280, 720, &[(0.10, 0.30, 0.280, 0.330, (151, 0, 0))]);
        let blue = count_blue_ref(&f, 1280, 720, 0.10, 0.30, 0.280, 0.330);
        assert!(blue >= 300, "蓝色计数应远超阈值 300，实际 {blue}");
    }

    #[test]
    fn white_panel_is_not_chosen() {
        let f = frame(1280, 720, &[(0.10, 0.30, 0.280, 0.330, (255, 255, 255))]);
        assert_eq!(count_blue_ref(&f, 1280, 720, 0.10, 0.30, 0.280, 0.330), 0);
    }

    #[test]
    fn tiny_frame_is_rejected_instead_of_false_positive() {
        // 启动瞬间的空帧：宽高不足 100 时一律返回 0（正式版 `Valid` 同口径）
        let f = vec![0u8; 40 * 40 * 4];
        assert_eq!(count_blue(&f, 40, 40, 0.0, 1.0, 0.0, 1.0), 0);
    }

    #[test]
    fn median_luma_separates_bright_and_dark_regions() {
        let bright = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (255, 255, 255))]);
        let dark = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (20, 20, 20))]);
        assert!(median_luma(&bright, 1280, 720, 0.0, 1.0, 0.0, 1.0) > 200);
        assert!(median_luma(&dark, 1280, 720, 0.0, 1.0, 0.0, 1.0) < 60);
    }

    #[test]
    fn gray_lock_badge_clears_the_lock_threshold() {
        // 锁头图标区（周活动挑战卡）：实机锁态 44 灰像素、白卡同位 3，阈值 25。
        let grey = (128u8, 128u8, 128u8); // 三通道相等 → mx-mn=0，lum=128
        let f = frame(1280, 720, &[(0.297, 0.347, 0.760, 0.850, grey)]);
        let n = count_gray_ref(&f, 1280, 720, 0.297, 0.347, 0.760, 0.850);
        assert!(n >= 25, "灰色计数应过锁态阈值 25，实际 {n}");
    }

    #[test]
    fn a_white_card_is_not_a_lock() {
        // 白卡同位：三通道 255，lum=255 超出 90~220 灰带
        let f = frame(1280, 720, &[(0.297, 0.347, 0.760, 0.850, (255, 255, 255))]);
        assert_eq!(count_gray_ref(&f, 1280, 720, 0.297, 0.347, 0.760, 0.850), 0);
    }

    #[test]
    fn a_colourful_badge_is_not_gray() {
        // 通道差 ≥30 的彩色像素不算灰：橙 (0,128,255) → mx-mn=255
        let f = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (0, 128, 255))]);
        assert_eq!(count_gray(&f, 1280, 720, 0.0, 1.0, 0.0, 1.0), 0);
    }

    #[test]
    fn green_check_badge_clears_the_check_threshold() {
        // 绿勾区（周活动挑战卡）：绿底 (60,170,70) → g>100 且比 r、b 各高 110/100
        let f = frame(1280, 720, &[(0.272, 0.347, 0.160, 0.280, (70, 170, 60))]);
        let n = count_green_ref(&f, 1280, 720, 0.272, 0.347, 0.160, 0.280);
        assert!(n >= 40, "绿色计数应过完成阈值 40，实际 {n}");
    }

    #[test]
    fn white_check_area_is_not_green() {
        let f = frame(1280, 720, &[(0.272, 0.347, 0.160, 0.280, (255, 255, 255))]);
        assert_eq!(count_green_ref(&f, 1280, 720, 0.272, 0.347, 0.160, 0.280), 0);
    }

    #[test]
    fn a_dimmed_red_badge_still_counts() {
        // 弹窗压暗后的红徽章 (21,26,112)：r=112 >= 80 且比 g、b 各高 86/91
        // —— 按「r > 140」判就会在这里漏检，正是「比赛计划红点读不到」的根因。
        let f = frame(1280, 720, &[(0.700, 0.800, 0.865, 0.965, (21, 26, 112))]);
        let n = count_red_ref(&f, 1280, 720, 0.700, 0.800, 0.865, 0.965);
        assert!(n >= 60, "压暗红徽章应过阈值 60，实际 {n}");
    }

    #[test]
    fn a_clean_home_page_has_no_red_badge() {
        let f = frame(1280, 720, &[(0.0, 1.0, 0.0, 1.0, (18, 22, 30))]);
        assert_eq!(count_red_ref(&f, 1280, 720, 0.700, 0.800, 0.865, 0.965), 0);
    }

    #[test]
    fn top_tabs_need_all_three_labels_near_the_top() {
        use crate::ocr_result::{OcrResult, OcrWord};
        let make = |items: &[(&str, f64)]| {
            let mut ocr = OcrResult::empty();
            for (t, y) in items {
                ocr.words.push(OcrWord::new(*t, 0.5, *y, 0.08, 0.02));
            }
            ocr
        };
        assert!(has_top_tabs(&make(&[
            ("推荐", 0.05),
            ("签约", 0.06),
            ("商店", 0.07),
        ])));
        // 缺一个就不是主页页签行
        assert!(!has_top_tabs(&make(&[("推荐", 0.05), ("签约", 0.06)])));
        // 同样的词但落在正文区（y≥0.15）不算
        assert!(!has_top_tabs(&make(&[
            ("推荐", 0.55),
            ("签约", 0.60),
            ("商店", 0.65),
        ])));
    }
}
