//! 比赛页（大活动页）磁贴行的 OCR 动态定位 —— 共享层。
//!
//! 对应正式版 `src/EfootballBot/Core/Bot/Match/HubTileLocator.cs`。
//!
//! ## 为什么必须动态定位
//!
//! 磁贴行会随服务器活动增减：用户实机 2026-11-22 活动结束后第一格消失，
//! 「eFootball联赛」从第 3 卡左移到第 2 卡。任何写死「第 N 卡」的导航都会在
//! 活动轮换后按错 —— 而按错的表现是「一直卡在比赛页」，不报错。
//!
//! 周活动 / AI 天梯 / 我的联赛都靠这个共享能力实时定位；**读不全时返回 `None`，
//! 调用方退回原来的饱和扫描（左×6），绝不瞎猜格位**。
//!
//! ## 焦点白框（v8.2.0 修的「标题可见 ≠ 光标选中」）
//!
//! 游戏用**闪烁白框**包住选中的卡：用户 2026-11-23 实机，卡片四周边框近白，
//! 5~10 秒闪一次、亮约 1 秒。只凭「标题读到了」就按 A，会在一半的帧上按错卡。
//!
//! 做法是按**固定三格**采样卡片边框环的近白像素（活动轮换只是换每格印的标题，
//! 屏幕上始终是三格布局）：8 张用户实机帧标定，聚焦卡边框环 151~591、
//! 未聚焦卡 0~41。白框熄灭且卡面图案不亮的帧（用户「焦点活动没闪」那一帧）
//! 全员 <100 → 返回 `None`，让调用方继续等，**绝不在读不出时误判成「已经在目标卡上」**。

use bot_engine::decide::{ActionKind, Screen};
use bot_vision::OcrResult;

/// 共享主菜单/比赛页允许的页面通行证集合：
/// 共享分类器在新主菜单与比赛页之间偶发抖动（`MainMenu` ↔ `MatchHub`），
/// 导航序列绑定这对页面通行证，避免抖动时中途清空队列重头再走一遍。
pub const MENU_HUB_SCREENS: [Screen; 2] = [Screen::MainMenu, Screen::MatchHub];

/// 主菜单底部卡片行共 5 格、纵向最多 2~3 层：下×3 + 左×5 足以饱和归位，避免无意义的超量连按。
pub const MAIN_MENU_DOWN_SAT: usize = 3;
pub const MAIN_MENU_LEFT_SAT: usize = 5;

/// 比赛大厅磁贴行仅 3~4 格：左×4 足以饱和归位最左卡。
pub const HUB_LEFT_SAT: usize = 4;

/// 构造「主菜单 → 比赛大厅」导航键序：下×3 → 左×5 → 右×offset → A。
pub fn main_menu_match_seq(offset: usize) -> Vec<ActionKind> {
    let mut seq = Vec::with_capacity(MAIN_MENU_DOWN_SAT + MAIN_MENU_LEFT_SAT + offset + 1);
    seq.extend(std::iter::repeat_n(ActionKind::Down, MAIN_MENU_DOWN_SAT));
    seq.extend(std::iter::repeat_n(ActionKind::Left, MAIN_MENU_LEFT_SAT));
    seq.extend(std::iter::repeat_n(ActionKind::Right, offset));
    seq.push(ActionKind::Confirm);
    seq
}

/// 构造「比赛大厅 → 第 `slot` 格磁贴」导航键序：左×4 → 右×slot → A。
pub fn hub_tile_seq(slot: usize) -> Vec<ActionKind> {
    let mut seq = Vec::with_capacity(HUB_LEFT_SAT + slot + 1);
    seq.extend(std::iter::repeat_n(ActionKind::Left, HUB_LEFT_SAT));
    seq.extend(std::iter::repeat_n(ActionKind::Right, slot));
    seq.push(ActionKind::Confirm);
    seq
}

/// 比赛大厅磁贴智能导航：
/// - 若白框已确认落在 `target` 卡上，直接返回 `(true, [Confirm])` 一步进入，省去整套归位重扫；
/// - 否则返回 `(false, hub_tile_seq(slot))` 饱和归位后移到目标格进入。
pub fn hub_nav_seq(
    ocr: &OcrResult,
    frame: Option<Frame<'_>>,
    target: &str,
    slot: usize,
) -> (bool, Vec<ActionKind>) {
    if is_focused_on_target(ocr, frame, target) == Some(true) {
        (true, vec![ActionKind::Confirm])
    } else {
        (false, hub_tile_seq(slot))
    }
}

/// 磁贴标题（大字印在卡片下半部；描述句不是整词，不参与）。
const TITLES: [&str; 3] = ["锦标赛", "活动", "我的联赛"];

/// 主菜单底部卡片行的固定标签词。
///
/// 用户实机 2026-11-23 截图：比赛 / 我的球队 / 合约 / 任务 / 每日小游戏，
/// 横向排列，文字在图标下方。
const MAIN_MENU_LABELS: [&str; 5] = ["比赛", "我的球队", "合约", "任务", "每日小游戏"];

/// 焦点白框的绝对下限（8 张实机帧：聚焦 151~591，未聚焦 0~41）。
const FOCUS_RING_MIN: i32 = 100;

/// 三格布局的横向范围（左闭右开）。
const SLOTS: [(f64, f64); 3] = [(0.050, 0.340), (0.355, 0.645), (0.650, 0.950)];

/// 卡片框的纵向范围。
const CARD_TOP: f64 = 0.22;
const CARD_BOTTOM: f64 = 0.78;

/// 边框环的宽度（占卡宽的 0.5%）。
const RING_SHARE: f64 = 0.005;

/// 一帧画面（BGRA，行序自上而下）。
pub type Frame<'a> = (&'a [u8], u32, u32);

/// 目标磁贴在磁贴行里的序号（0 起，按屏幕从左到右）。
///
/// 读不全（少于 2 枚）返回 `None`：只读到 1 枚时大概率是别的页面的文字，
/// 这时候猜格位等于随机按。
pub fn find_tile_offset(ocr: &OcrResult, target: &str) -> Option<usize> {
    let mut tiles = collect_tiles(ocr);
    if tiles.len() < 2 {
        return None;
    }
    tiles.sort_by(|a, b| a.0.total_cmp(&b.0));
    tiles.iter().position(|(_, t)| *t == target)
}

/// 这一帧认出几枚磁贴标题。
///
/// 用途：判断「画面真的是比赛页磁贴行」—— 从别的页（如锦标赛子页）按 B 退回时，
/// 单看分类可能仍判 MatchHub，但那一页只有一枚「锦标赛」标题，凑不出磁贴行。
pub fn visible_title_count(ocr: &OcrResult) -> usize {
    collect_tiles(ocr).len()
}

/// 焦点是否确实落在目标磁贴上。
///
/// - `Some(true)`：焦点确认在 `target` 卡上（可以安全按 A）
/// - `Some(false)`：焦点明确在别的卡上（应继续右移换焦点，绝不按 A）
/// - `None`：本帧读不出（白框全灭 / 卡面反光 / 帧太小），调用方保持导航、不误判
pub fn is_focused_on_target(ocr: &OcrResult, frame: Option<Frame<'_>>, target: &str) -> Option<bool> {
    let tiles = collect_tiles_for_focus(ocr);
    let (bgra, w, h) = frame?;
    if tiles.len() < 2 || w < 100 || h < 100 {
        return None;
    }
    if bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }

    let mut sorted = tiles;
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    // 一格可能同时有大字和底部标签两个标题词，只取一个避免同格重复计分。
    let mut scores: Vec<(&'static str, i32)> = Vec::new();
    for (x0, x1) in SLOTS {
        let first = sorted.iter().find(|(x, _)| *x >= x0 && *x < x1);
        let Some((_, title)) = first else { continue };
        let white = count_white_ring(bgra, w, h, x0, x1, CARD_TOP, CARD_BOTTOM, RING_SHARE);
        scores.push((title, white));
    }
    if scores.is_empty() {
        return None;
    }

    let best = scores
        .iter()
        .max_by_key(|(_, white)| *white)
        .copied()
        .expect("scores 非空");
    let rest_max = scores
        .iter()
        .filter(|(t, _)| *t != best.0)
        .map(|(_, w)| *w)
        .max()
        .unwrap_or(0);
    // 聚焦卡边框须过绝对下限且显著领先（≥2 倍）。白框全灭帧全员低 → None。
    if best.1 < FOCUS_RING_MIN || best.1 < rest_max * 2 {
        return None;
    }
    Some(best.0 == target)
}

/// 主菜单「比赛」磁贴在底部卡片行的格位（0 起，按屏幕从左到右）。
///
/// 只在底部行 `y ≈ 0.62~0.92` 且认出 **≥3 个不同标签** 时才可信；否则返回 `None`
/// 让调用方回退原「下×2 → 左×6」饱和归位 —— 主菜单标签 OCR 偶发读不全，
/// 绝不瞎猜格位。
pub fn find_main_menu_match_offset(ocr: &OcrResult) -> Option<usize> {
    let mut tiles: Vec<(f64, &'static str)> = Vec::new();
    for w in &ocr.words {
        // 底部卡片行：标签文字在图标下方，实机 y≈0.75~0.88；放宽到 0.62~0.92。
        if !(0.62..=0.92).contains(&w.y) {
            continue;
        }
        let text = w.norm().norm().replace(' ', "");
        // 精确匹配固定标签（「比赛」须整词，避免「比赛记录 / 前往比赛」混入）。
        let Some(label) = MAIN_MENU_LABELS.iter().find(|l| **l == text) else {
            continue;
        };
        if tiles.iter().any(|(x, _)| (x - w.x).abs() < 0.02) {
            continue;
        }
        tiles.push((w.x, *label));
    }
    // 交叉验证：至少认出 3 个不同标签，才认为这帧的底部行读全了。
    let mut distinct: Vec<&str> = tiles.iter().map(|(_, l)| *l).collect();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() < 3 {
        return None;
    }
    tiles.sort_by(|a, b| a.0.total_cmp(&b.0));
    tiles.iter().position(|(_, l)| *l == "比赛")
}

/// 磁贴行里能认出的标题（未排序；同一格的碎词 / 合并整行只留第一次命中）。
fn collect_tiles(ocr: &OcrResult) -> Vec<(f64, &'static str)> {
    collect(ocr, 0.40)
}

/// 焦点检测专用：y 下限放宽到 0.30。
///
/// 聚焦卡滚入后标题大字在卡面中部 y≈0.37，常规 `collect_tiles` 的 0.40 下限会漏掉。
fn collect_tiles_for_focus(ocr: &OcrResult) -> Vec<(f64, &'static str)> {
    collect(ocr, 0.30)
}

fn collect(ocr: &OcrResult, min_y: f64) -> Vec<(f64, &'static str)> {
    let mut out: Vec<(f64, &'static str)> = Vec::new();
    for w in &ocr.words {
        if w.y < min_y || w.y > 0.90 || w.x > 0.99 {
            continue;
        }
        let Some(title) = normalize_title(&w.norm().norm().to_string()) else {
            continue;
        };
        if out.iter().any(|(x, _)| (x - w.x).abs() < 0.02) {
            continue;
        }
        out.push((w.x, title));
    }
    out
}

/// 磁贴标题归一：「eFootball™联赛」被拆写时也归为「eFootball联赛」。
fn normalize_title(norm: &str) -> Option<&'static str> {
    if let Some(t) = TITLES.iter().find(|t| **t == norm) {
        return Some(t);
    }
    let lower = norm.to_lowercase();
    if lower.contains("efootball") && norm.contains("联赛") {
        return Some("eFootball联赛");
    }
    None
}

/// 卡片矩形边框环上的近白像素数（r/g/b 都高且彼此接近 = 白色亮边）。
fn count_white_ring(
    bgra: &[u8],
    w: u32,
    h: u32,
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    ring: f64,
) -> i32 {
    let xa = (w as f64 * x0) as i32;
    let xb = (w as f64 * x1) as i32;
    let ya = (h as f64 * y0) as i32;
    let yb = (h as f64 * y1) as i32;
    let rx = ((w as f64 * ring) as i32).max(1);
    let ry = ((h as f64 * ring) as i32).max(1);
    let mut count = 0;
    for y in ya.max(0)..yb.max(0) {
        if y >= h as i32 {
            break;
        }
        for x in xa.max(0)..xb.max(0) {
            if x >= w as i32 {
                break;
            }
            let on_ring = x < xa + rx || x >= xb - rx || y < ya + ry || y >= yb - ry;
            if !on_ring {
                continue;
            }
            let i = ((y as usize * w as usize) + x as usize) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            let mx = r.max(g).max(b);
            let mn = r.min(g).min(b);
            if mx >= 215 && mx - mn <= 35 {
                count += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.08, 0.03).with_confidence(0.9)
    }

    fn ocr(words: &[OcrWord]) -> OcrResult {
        OcrResult {
            words: words.to_vec(),
            ..OcrResult::empty()
        }
    }

    /// 造一帧：深色底 + 指定格位的白框。
    fn frame_with_rings(lit_slots: &[usize]) -> Vec<u8> {
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.chunks_mut(4) {
            px[0] = 20;
            px[1] = 18;
            px[2] = 16;
            px[3] = 255;
        }
        for slot in lit_slots {
            let (x0, x1) = SLOTS[*slot];
            let xa = (w as f64 * x0) as u32;
            let xb = (w as f64 * x1) as u32;
            let ya = (h as f64 * CARD_TOP) as u32;
            let yb = (h as f64 * CARD_BOTTOM) as u32;
            let rx = ((w as f64 * RING_SHARE) as u32).max(1);
            let ry = ((h as f64 * RING_SHARE) as u32).max(1);
            for y in ya..yb {
                for x in xa..xb {
                    let on_ring = x < xa + rx || x >= xb - rx || y < ya + ry || y >= yb - ry;
                    if !on_ring {
                        continue;
                    }
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = 250;
                    buf[i + 1] = 250;
                    buf[i + 2] = 250;
                }
            }
        }
        buf
    }

    #[test]
    fn tile_offset_sorts_left_to_right() {
        let o = ocr(&[
            word("活动", 0.52, 0.45),
            word("锦标赛", 0.20, 0.45),
            word("我的联赛", 0.80, 0.45),
        ]);
        assert_eq!(find_tile_offset(&o, "锦标赛"), Some(0));
        assert_eq!(find_tile_offset(&o, "活动"), Some(1));
        assert_eq!(find_tile_offset(&o, "我的联赛"), Some(2));
    }

    #[test]
    fn after_the_first_tile_disappears_the_rest_shift_left() {
        // 2026-11-22 实机：活动结束，「锦标赛」格消失，联赛从第 3 卡左移到第 2 卡。
        let o = ocr(&[word("活动", 0.20, 0.45), word("我的联赛", 0.52, 0.45)]);
        assert_eq!(find_tile_offset(&o, "我的联赛"), Some(1));
    }

    #[test]
    fn a_single_tile_is_not_enough_to_guess_positions() {
        let o = ocr(&[word("锦标赛", 0.20, 0.45)]);
        assert_eq!(find_tile_offset(&o, "锦标赛"), None);
        assert_eq!(find_tile_offset(&o, "活动"), None);
    }

    #[test]
    fn efotball_league_title_is_normalised() {
        let o = ocr(&[word("活动", 0.20, 0.45), word("eFootball联赛", 0.80, 0.45)]);
        assert_eq!(find_tile_offset(&o, "eFootball联赛"), Some(1));
        assert_eq!(visible_title_count(&o), 2);
    }

    #[test]
    fn focus_needs_the_ring_to_clearly_lead() {
        let o = ocr(&[
            word("锦标赛", 0.20, 0.45),
            word("活动", 0.52, 0.45),
            word("我的联赛", 0.80, 0.45),
        ]);
        // 第 2 格亮 → 焦点在「活动」。
        let lit = frame_with_rings(&[1]);
        assert_eq!(is_focused_on_target(&o, Some((&lit, 640, 360)), "活动"), Some(true));
        assert_eq!(
            is_focused_on_target(&o, Some((&lit, 640, 360)), "锦标赛"),
            Some(false)
        );
    }

    #[test]
    fn no_ring_lit_means_unknown_not_wrong() {
        // 白框正好处在熄灭相：全员低 → 必须返回 None（读不出），不能判成「不在目标卡」，
        // 否则调用方会一直右移，焦点绕圈。
        let o = ocr(&[
            word("锦标赛", 0.20, 0.45),
            word("活动", 0.52, 0.45),
            word("我的联赛", 0.80, 0.45),
        ]);
        let dark = frame_with_rings(&[]);
        assert_eq!(is_focused_on_target(&o, Some((&dark, 640, 360)), "活动"), None);
    }

    #[test]
    fn a_missing_frame_is_unknown() {
        let o = ocr(&[word("锦标赛", 0.20, 0.45), word("活动", 0.52, 0.45)]);
        assert_eq!(is_focused_on_target(&o, None, "活动"), None);
    }

    #[test]
    fn main_menu_match_offset_needs_three_labels() {
        let full = ocr(&[
            word("比赛", 0.20, 0.80),
            word("我的球队", 0.40, 0.80),
            word("合约", 0.60, 0.80),
            word("任务", 0.75, 0.80),
        ]);
        assert_eq!(find_main_menu_match_offset(&full), Some(0));
        // 只有两个标签 → 不可信，交给固定归位。
        let two = ocr(&[word("比赛", 0.20, 0.80), word("我的球队", 0.40, 0.80)]);
        assert_eq!(find_main_menu_match_offset(&two), None);
    }

    #[test]
    fn main_menu_ignores_longer_phrases() {
        // 「前往比赛」「比赛记录」不是底部卡片标签。
        let o = ocr(&[
            word("前往比赛", 0.20, 0.80),
            word("比赛记录", 0.40, 0.80),
            word("合约", 0.60, 0.80),
            word("任务", 0.75, 0.80),
        ]);
        assert_eq!(find_main_menu_match_offset(&o), None);
    }

    #[test]
    fn hub_nav_seq_short_circuits_when_already_focused() {
        let o = ocr(&[
            word("锦标赛", 0.20, 0.45),
            word("活动", 0.52, 0.45),
            word("我的联赛", 0.80, 0.45),
        ]);
        let lit = frame_with_rings(&[1]);
        let (focused, seq) = hub_nav_seq(&o, Some((&lit, 640, 360)), "活动", 1);
        assert!(focused);
        assert_eq!(seq, vec![ActionKind::Confirm]);

        let dark = frame_with_rings(&[]);
        let (focused2, seq2) = hub_nav_seq(&o, Some((&dark, 640, 360)), "活动", 1);
        assert!(!focused2);
        assert_eq!(
            seq2,
            vec![
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Left,
                ActionKind::Right,
                ActionKind::Confirm,
            ]
        );
    }

    #[test]
    fn main_menu_match_seq_uses_compact_saturation() {
        let seq = main_menu_match_seq(0);
        assert_eq!(
            seq.iter().filter(|a| **a == ActionKind::Down).count(),
            MAIN_MENU_DOWN_SAT
        );
        assert_eq!(
            seq.iter().filter(|a| **a == ActionKind::Left).count(),
            MAIN_MENU_LEFT_SAT
        );
        assert_eq!(seq.last(), Some(&ActionKind::Confirm));
    }
}
