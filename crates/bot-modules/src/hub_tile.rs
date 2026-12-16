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
/// 注：不收录与「我的联赛」同列上下叠放的「自定义锦标赛」，避免同 x 去重互相遮蔽。
const TITLES: [&str; 4] = ["锦标赛", "活动", "我的联赛", "初出茅庐"];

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

/// 目标磁贴所在的物理槽位（0..3，对应 `SLOTS`）。
///
/// 与 `find_tile_offset` 的区别：即使中间卡片漏识别，仍返回目标卡片真实的物理槽位，
/// 与 `focused_tile` 的物理槽位保持同一坐标系。读不全（少于 2 枚）返回 `None`。
pub fn find_tile_slot(ocr: &OcrResult, target: &str) -> Option<usize> {
    let tiles = collect_tiles_for_focus(ocr);
    if tiles.len() < 2 {
        return None;
    }
    let (x, _) = tiles.iter().find(|(_, t)| *t == target)?;
    SLOTS.iter().position(|(x0, x1)| *x >= *x0 && *x < *x1)
}

/// 仅在调用方已确认处于 `Screen::MatchHub` 时使用：在磁贴区直接定位 `target` 的物理槽位（0..3），
/// 不要求同屏另有 `TITLES` 里的其他已知磁贴（右滚经过「初级/好友对战/快速比赛」等未收录卡时避免漏判）。
pub fn find_tile_slot_relaxed(ocr: &OcrResult, target: &str) -> Option<usize> {
    let tiles = collect_tiles_for_focus(ocr);
    let (x, _) = tiles.iter().find(|(_, t)| *t == target)?;
    SLOTS.iter().position(|(x0, x1)| *x >= *x0 && *x < *x1)
}

/// 顶部外扩边框检测（2026-12-16 国际服实机标定）：
///
/// 焦点卡会向外放大并在纯黑外边距内绘制顶边：
/// - 全高卡（锦标赛 / 初出茅庐）：顶边 `y ≈ 0.168`；
/// - 上半格半高卡（我的联赛 / 友谊赛）：顶边 `y ≈ 0.175~0.177`；
/// - 未聚焦卡起点 `y ≥ 0.188`，在 `y ∈ [0.162, 0.182]` 条带内全黑（0.000）。
/// 下半格半高卡（如「自定义锦标赛」）顶边在 `y ≈ 0.53`，不会误触本检测。
fn detect_zoomed_top_border_slot(bgra: &[u8], w: u32, h: u32) -> Option<usize> {
    const INNER_SLOTS: [(f64, f64); 3] = [(0.08, 0.32), (0.38, 0.62), (0.68, 0.92)];
    let ya = ((h as f64 * 0.162) as usize).min(h as usize - 1);
    let yb = ((h as f64 * 0.182) as usize).min(h as usize - 1);
    if yb < ya {
        return None;
    }
    let mut ratios = [0.0f64; 3];
    for (slot_idx, (x0, x1)) in INNER_SLOTS.into_iter().enumerate() {
        let xa = (w as f64 * x0) as usize;
        let xb = ((w as f64 * x1) as usize).min(w as usize);
        if xb <= xa {
            continue;
        }
        let span = (xb - xa) as f64;
        let mut best_row = 0usize;
        for y in ya..=yb {
            let mut cnt = 0usize;
            for x in xa..xb {
                let i = (y * w as usize + x) * 4;
                let b = bgra[i] as i32;
                let g = bgra[i + 1] as i32;
                let r = bgra[i + 2] as i32;
                let mx = r.max(g).max(b);
                let mn = r.min(g).min(b);
                if mx >= 100 && mx - mn <= 35 {
                    cnt += 1;
                }
            }
            if cnt > best_row {
                best_row = cnt;
            }
        }
        ratios[slot_idx] = best_row as f64 / span;
    }

    let (best_idx, best_ratio) = ratios
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let rest_max = ratios
        .iter()
        .copied()
        .enumerate()
        .filter(|(idx, _)| *idx != best_idx)
        .map(|(_, r)| r)
        .fold(0.0f64, f64::max);
    // 焦点卡顶边实机覆盖率 ≈ 1.0，非焦点卡 ≈ 0.0；要求 ≥ 0.65 且显著高于其余槽位。
    if best_ratio >= 0.65 && best_ratio >= rest_max * 2.0 && rest_max < 0.30 {
        Some(best_idx)
    } else {
        None
    }
}

/// 检测当前白框聚焦的物理槽位（0..3），不依赖相邻磁贴的 OCR 标题。
///
/// 优先使用顶部外扩边框检测（适配全高卡与右列上半格半高卡「我的联赛」，不受闪烁/卡面反光干扰）；
/// 未命中时回退原有四周边框环采样（兼容旧版布局与测试帧）。
pub fn focused_slot(frame: Option<Frame<'_>>) -> Option<usize> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    if let Some(slot) = detect_zoomed_top_border_slot(bgra, w, h) {
        return Some(slot);
    }
    let mut scores: [(usize, i32); 3] = [(0, 0), (1, 0), (2, 0)];
    for (slot_idx, (x0, x1)) in SLOTS.into_iter().enumerate() {
        let white = count_white_ring(bgra, w, h, x0, x1, CARD_TOP, CARD_BOTTOM, RING_SHARE);
        scores[slot_idx] = (slot_idx, white);
    }
    let best = scores
        .iter()
        .max_by_key(|(_, white)| *white)
        .copied()
        .expect("SLOTS 非空");
    let rest_max = scores
        .iter()
        .filter(|(idx, _)| *idx != best.0)
        .map(|(_, w)| *w)
        .max()
        .unwrap_or(0);
    if best.1 < FOCUS_RING_MIN || best.1 < rest_max * 2 {
        return None;
    }
    Some(best.0)
}

/// 检测当前白框聚焦的磁贴，返回 `(物理槽位 0..3, 标题)`。
///
/// 先对全部 3 个物理槽位计算边框白像素，再检查获胜槽位是否显著领先并映射标题；
/// 若真正高亮的槽位缺少 OCR 标题，返回 `None`，绝不把次高槽位误判为焦点。
///
/// - `Some((slot, title))`：白框明确落在 `slot` 槽位的 `title` 卡上
/// - `None`：本帧读不出（白框全灭 / 卡面反光 / 帧太小 / 标题不足 2 枚 / 获胜槽位无标题）
pub fn focused_tile(ocr: &OcrResult, frame: Option<Frame<'_>>) -> Option<(usize, &'static str)> {
    let tiles = collect_tiles_for_focus(ocr);
    if tiles.len() < 2 {
        return None;
    }
    let best_slot = focused_slot(frame)?;
    let mut sorted = tiles;
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (x0, x1) = SLOTS[best_slot];
    let (_, title) = sorted.iter().find(|(x, _)| *x >= x0 && *x < x1)?;
    Some((best_slot, *title))
}

/// 焦点是否确实落在目标磁贴上。
///
/// - `Some(true)`：焦点确认在 `target` 卡上（可以安全按 A）
/// - `Some(false)`：焦点明确在别的卡上（应继续右移换焦点，绝不按 A）
/// - `None`：本帧读不出（白框全灭 / 卡面反光 / 帧太小），调用方保持导航、不误判
pub fn is_focused_on_target(ocr: &OcrResult, frame: Option<Frame<'_>>, target: &str) -> Option<bool> {
    focused_tile(ocr, frame).map(|(_, title)| title == target)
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

    #[test]
    fn focused_tile_reports_slot_and_title() {
        let o = ocr(&[
            word("锦标赛", 0.20, 0.45),
            word("活动", 0.50, 0.45),
            word("eFootball™联赛", 0.80, 0.45),
        ]);
        let lit0 = frame_with_rings(&[0]);
        assert_eq!(
            focused_tile(&o, Some((&lit0, 640, 360))),
            Some((0, "锦标赛"))
        );
        let lit2 = frame_with_rings(&[2]);
        assert_eq!(
            focused_tile(&o, Some((&lit2, 640, 360))),
            Some((2, "eFootball联赛"))
        );
        let dark = frame_with_rings(&[]);
        assert_eq!(focused_tile(&o, Some((&dark, 640, 360))), None);

        // 真正高亮的格 1 漏识别 OCR 标题时，必须返回 None，绝不误判为格 2
        let missing_mid = ocr(&[word("活动", 0.20, 0.45), word("我的联赛", 0.80, 0.45)]);
        let lit1 = frame_with_rings(&[1]);
        assert_eq!(focused_tile(&missing_mid, Some((&lit1, 640, 360))), None);
        assert_eq!(find_tile_slot(&missing_mid, "我的联赛"), Some(2));
    }

    #[test]
    fn zoomed_top_border_detects_dim_focus_and_half_height_my_league() {
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        // 在格 1（初出茅庐）的 y=0.168 绘制偏暗灰白顶边 (132,133,135)
        let y = (h as f64 * 0.168) as usize;
        for x in (w as f64 * 0.36) as usize..(w as f64 * 0.64) as usize {
            let i = (y * w as usize + x) * 4;
            buf[i] = 135;
            buf[i + 1] = 133;
            buf[i + 2] = 132;
            buf[i + 3] = 255;
        }
        assert_eq!(focused_slot(Some((&buf, w, h))), Some(1));

        // 切到格 1 上半格半高卡「我的联赛」顶边（实机 y≈0.176）
        buf.fill(0);
        let y_half = (h as f64 * 0.176) as usize;
        for x in (w as f64 * 0.36) as usize..(w as f64 * 0.64) as usize {
            let i = (y_half * w as usize + x) * 4;
            buf[i] = 220;
            buf[i + 1] = 220;
            buf[i + 2] = 220;
            buf[i + 3] = 255;
        }
        let o = ocr(&[
            word("初出茅庐", 0.20, 0.72),
            word("我的联赛", 0.45, 0.44),
            word("好友对战", 0.72, 0.44),
        ]);
        assert_eq!(focused_slot(Some((&buf, w, h))), Some(1));
        assert_eq!(focused_tile(&o, Some((&buf, w, h))), Some((1, "我的联赛")));
    }
}
