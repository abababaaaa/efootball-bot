//! 国服赛后「白卡」推进按钮的落点定位（对应正式版
//! `src/EfootballBot/Core/Bot/Match/ResultCardProbe.cs`，逐条移植）。
//!
//! ## 为什么单独一层（正式版 2026-11-25 实机，两次都是同一页）
//!
//! 「球员评价」那页是国服客户端的**网页层**：底栏不印「RT 下一步」，
//! 推进键就是左侧那块白色大卡本身，卡面在设计上就是按下去整块吃鼠标的按钮
//! （蓝色箭头 + 「下一步」三个字都在卡内）。
//!
//! 但卡的**位置和大小随页面版本变**，实机两版帧：
//!
//! | 版式 | 卡 x 范围 | 卡 y 范围 | 箭头中心 |
//! |---|---|---|---|
//! | A（`fulltime_user_1.png`） | 0.028~0.239 | 0.031~0.444 | (0.130, 0.215) |
//! | B（用户新截图） | 0.026~0.242 | 0.019~0.881 | (0.130, 0.428) |
//!
//! 所以**不能写死一个 y**。旧实现两档都退到「国服右下兜底 0.870,0.920」，
//! 而这一页右下角是「RS ● ● ●」翻页指示 —— 点什么都没反应，日志里就是
//! 「全场结束→下一步：第150轮·鼠标」一路刷到用户手动停挂机
//! （现场连续 150+ 轮、约 8 分钟原地不动）。
//!
//! ## 定位顺序（越靠前越准）
//!
//! 1. OCR 在**左 1/3** 读到「下一步 / 坚持 / 继续」的整词 → 点字的中心；
//! 2. 整帧漏读按钮字 → **像素探针找白卡**（左 1/3 里近白的竖条 + 右半屏是深色）
//!    → 点卡内箭头位置（卡高 46% 处，两版帧实测误差 < 0.02）；
//! 3. 连帧都拿不到 → 仅当本页命中结算页签名词时，按标定落点轮换。
//!
//! 纯函数 + 只读采样，无锁无状态。

use crate::{OcrResult, OcrText};

// ---------------- 卡面几何（实机标定，1280×720 内容帧） ----------------

/// 左 1/3 搜索窗的左边界（卡最左边实机 0.026，外面留一点余量）。
pub const SEARCH_LEFT: f64 = 0.005;
/// 搜索窗右边界：卡最宽实机 0.242，留到 0.30 消化窗口化缩放。
pub const SEARCH_RIGHT: f64 = 0.30;
/// 搜索窗上边界（卡顶实机 0.019~0.031）。
pub const SEARCH_TOP: f64 = 0.010;
/// 搜索窗下边界（卡底实机 0.444~0.881）。
pub const SEARCH_BOTTOM: f64 = 0.95;
/// 白卡像素判据：亮度均值过这条线算卡面（实机白底 235~255，游戏深色 UI 25~70）。
pub const WHITE_LUMA: u32 = 200;
/// 卡面最小宽度（归一化）。实机两版 0.211 / 0.216。
pub const MIN_CARD_WIDTH: f64 = 0.06;
/// 卡面最小高度。实机两版 0.413 / 0.862。
pub const MIN_CARD_HEIGHT: f64 = 0.12;
/// 卡面最大宽度：再宽就不是这张卡，而是整幅白底文档页（我的联赛说明页那种）。
pub const MAX_CARD_WIDTH: f64 = 0.34;
/// 卡顶必须在画面上部（实机 0.019~0.031）：白横条出现在中下部一律不当这张卡。
pub const MAX_CARD_TOP: f64 = 0.15;
/// 右半屏亮度上限：结算页背景是深色面板，白底文档页右半屏同样雪白，用它分开。
pub const MAX_BACKDROP_LUMA: u32 = 120;
/// 箭头在卡内的纵向位置（卡高比例）。两版帧实测 0.446 / 0.474，取中。
pub const ARROW_HEIGHT_RATIO: f64 = 0.46;

/// 卡面上的推进词（网页层大卡只印箭头 + 这几个字，没有按键前缀）。
pub const CARD_WORDS: [&str; 3] = ["下一步", "下一步骤", "继续"];

/// 结算 / 赛后页的签名词（只在拿不到帧时用来决定「敢不敢按标定落点」）。
pub const PAGE_SIGNS: [&str; 4] = ["球员评价", "玩家评价", "全场", "比赛统计"];

/// 拿不到帧时的标定落点（两版实机帧的箭头 / 文字中心）。轮换着点，
/// 不在同一个坐标上无限连点 —— 旧版「固定右下 0.870,0.920」连点 961 轮就是这么卡死的。
pub const FALLBACK_POINTS: [(f64, f64); 3] = [
    (0.130, 0.215), // 版式 A：短卡，箭头在卡上部
    (0.130, 0.428), // 版式 B：长卡，箭头在画面中部
    (0.132, 0.500), // 版式 B 的「下一步」文字行（箭头正下方一档）
];

/// 一次命中的落点（归一化 + 人话说明，直接进日志）。
#[derive(Debug, Clone, PartialEq)]
pub struct CardHit {
    pub x: f64,
    pub y: f64,
    /// 怎么定位到的（进日志，方便对照实机帧）。
    pub where_: &'static str,
}

impl CardHit {
    pub fn new(x: f64, y: f64, where_: &'static str) -> Self {
        Self { x, y, where_ }
    }
}

/// 定位白卡推进按钮。
///
/// 返回 `None` = 这一帧既读不到卡面文字、也找不到白卡，调用方用自己的兜底。
///
/// * `ocr` —— 当前帧 OCR（可为空）
/// * `frame` —— 当前帧 BGRA 像素（可为 `None`：只走 OCR 与标定落点两条路）
/// * `attempt` —— 同一页面上的第几轮（≥0，用于标定落点轮换）
pub fn locate(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
    attempt: u32,
) -> Option<CardHit> {
    // ① OCR 读到卡面推进词：字的中心就是按钮中心（最准的一档）
    if let Some(w) = ocr.and_then(find_card_word) {
        return Some(CardHit::new(w.0, w.1, "白卡「下一步」文字"));
    }

    // ② 按钮字整帧漏读：像素探针找白卡，点卡内箭头位置
    if let Some((x0, y0, x1, y1)) = find_card(frame) {
        let y = y0 + (y1 - y0) * ARROW_HEIGHT_RATIO;
        return Some(CardHit::new((x0 + x1) / 2.0, y, "白卡像素探针"));
    }

    // ③ 连帧都没有：只有本页确实是结算页才敢按标定落点轮换（宁可不点也不乱点别处）
    if ocr.map(looks_like_card_page).unwrap_or(false) {
        let (x, y) = FALLBACK_POINTS[(attempt as usize) % FALLBACK_POINTS.len()];
        return Some(CardHit::new(x, y, "白卡标定落点"));
    }

    None
}

/// 在 OCR 里找**左 1/3 区域**的卡面推进词：只要整词 / 短行（长度 ≤ 关键词 + 2）。
///
/// 合并长行的中心不可信（同 `cn_advance::find_button` 的 2026-11-25 事故：
/// 「确定奖励累计领取210次」的合并行中心 x=0.716 落在按钮外面），一律不作锚点。
/// 同一档里取**最靠左**的一枚（白卡贴着左边缘，卡外的长文本都在右边）。
pub fn find_card_word(ocr: &OcrResult) -> Option<(f64, f64)> {
    let mut best: Option<&crate::OcrWord> = None;
    for w in &ocr.words {
        if w.x > SEARCH_RIGHT {
            continue; // 只看左 1/3
        }
        if w.center_y() < 0.03 || w.center_y() > 0.95 {
            continue; // 标题栏 / 底边噪声
        }
        let norm = w.norm();
        let plain = norm.norm();
        let Some(key) = CARD_WORDS
            .iter()
            .find(|k| plain.to_lowercase().contains(&k.to_lowercase()))
        else {
            continue;
        };
        if plain.chars().count() > key.chars().count() + 2 {
            continue; // 合并长行不作锚点
        }
        if best.map(|b| w.x < b.x).unwrap_or(true) {
            best = Some(w);
        }
    }
    best.map(|w| (w.x, w.y))
}

/// 本页是不是「结算页」家族（球员评价 / 玩家评价 / 全场 / 比赛统计）。
///
/// 只在拿不到帧时用于决定敢不敢按标定落点，不参与正常定位。
pub fn looks_like_card_page(ocr: &OcrResult) -> bool {
    let joined = OcrText::new(&ocr.joined_text());
    PAGE_SIGNS.iter().any(|s| joined.contains(s))
}

/// 像素探针：在左 1/3 里找那块近白白卡，返回归一化包围盒 `(x0,y0,x1,y1)`。
///
/// 判据三重（缺一不可）：
/// 1. 该列 / 该行有足够比例的近白像素（亮度 ≥ [`WHITE_LUMA`]）；
/// 2. 卡宽 0.06~0.34、卡高 ≥ 0.12、卡顶在 0.15 以上；
/// 3. 右半屏是深色（亮度 ≤ [`MAX_BACKDROP_LUMA`]）—— 白底文档页右半屏同样白，靠这条排除。
pub fn find_card(frame: Option<(&[u8], u32, u32)>) -> Option<(f64, f64, f64, f64)> {
    let (bgra, w, h) = frame?;
    let (w, h) = (w as usize, h as usize);
    if w < 200 || h < 200 || bgra.len() < w * h * 4 {
        return None;
    }

    const STEP: usize = 4;
    let x0 = ((w as f64) * SEARCH_LEFT) as usize;
    let x1 = (((w as f64) * SEARCH_RIGHT) as usize).min(w - 1);
    let y0 = ((h as f64) * SEARCH_TOP) as usize;
    let y1 = (((h as f64) * SEARCH_BOTTOM) as usize).min(h - 1);
    if x1.saturating_sub(x0) < STEP * 8 || y1.saturating_sub(y0) < STEP * 8 {
        return None;
    }
    let rows = (y1 - y0) / STEP + 1;
    let rows_need = (rows as f64 * 0.25) as usize; // 版式 A 的卡只占左列 ~44% 高度，阈值必须放低

    // ---- 第一遍：逐列找近白的连续列段（取最宽的一段）----
    let mut run_start: Option<usize> = None;
    let (mut best_l, mut best_r, mut best_w) = (usize::MAX, usize::MAX, 0usize);
    let mut x = x0;
    while x <= x1 {
        let mut cnt = 0usize;
        let mut y = y0;
        while y <= y1 {
            if is_white(bgra, (y * w + x) * 4) {
                cnt += 1;
            }
            y += STEP;
        }
        if cnt >= rows_need {
            run_start.get_or_insert(x);
        } else if let Some(start) = run_start.take() {
            let end = x - STEP;
            if end > start && end - start > best_w {
                best_w = end - start;
                best_l = start;
                best_r = end;
            }
        }
        x += STEP;
    }
    if let Some(start) = run_start {
        if x1 > start && x1 - start > best_w {
            best_w = x1 - start;
            best_l = start;
            best_r = x1;
        }
    }
    if best_l == usize::MAX || best_r - best_l < (w as f64 * MIN_CARD_WIDTH) as usize {
        return None;
    }

    // ---- 第二遍：在这几列里逐行找近白的连续行段（取最高的一段 = 卡本体）----
    let cols = (best_r - best_l) / STEP + 1;
    let cols_need = ((cols as f64 * 0.6) as usize).max(1);
    let (mut top, mut bot, mut best_h) = (usize::MAX, usize::MAX, 0usize);
    let mut r_start: Option<usize> = None;
    let mut y = y0;
    while y <= y1 {
        let mut cnt = 0usize;
        let mut x = best_l;
        while x <= best_r {
            if is_white(bgra, (y * w + x) * 4) {
                cnt += 1;
            }
            x += STEP;
        }
        if cnt >= cols_need {
            r_start.get_or_insert(y);
        } else if let Some(start) = r_start.take() {
            let end = y - STEP;
            if end > start && end - start > best_h {
                best_h = end - start;
                top = start;
                bot = end;
            }
        }
        y += STEP;
    }
    if let Some(start) = r_start {
        if y1 > start && y1 - start > best_h {
            best_h = y1 - start;
            top = start;
            bot = y1;
        }
    }
    if top == usize::MAX {
        return None;
    }

    let card_w = best_w as f64 / w as f64;
    let card_h = best_h as f64 / h as f64;
    if card_w > MAX_CARD_WIDTH {
        return None; // 整幅白底文档页
    }
    if card_h < MIN_CARD_HEIGHT {
        return None; // 白横条（顶栏）不当卡
    }
    if top as f64 / h as f64 > MAX_CARD_TOP {
        return None; // 白卡只贴在画面上部
    }
    if backdrop_luma(bgra, w, h) > MAX_BACKDROP_LUMA {
        return None; // 右半屏也白 → 不是结算页
    }

    Some((
        best_l as f64 / w as f64,
        top as f64 / h as f64,
        (best_l + best_w) as f64 / w as f64,
        bot as f64 / h as f64,
    ))
}

fn is_white(bgra: &[u8], i: usize) -> bool {
    (bgra[i] as u32 + bgra[i + 1] as u32 + bgra[i + 2] as u32) / 3 >= WHITE_LUMA
}

/// 右半屏平均亮度（x 0.35~0.95 / y 0.10~0.90，8px 步进）：
/// 区分「深色结算页」与「白底文档页」。
fn backdrop_luma(bgra: &[u8], w: usize, h: usize) -> u32 {
    const STEP: usize = 8;
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut y = (h as f64 * 0.10) as usize;
    while y < (h as f64 * 0.90) as usize {
        let mut x = (w as f64 * 0.35) as usize;
        while x < (w as f64 * 0.95) as usize {
            let i = (y * w + x) * 4;
            sum += (bgra[i] as u64 + bgra[i + 1] as u64 + bgra[i + 2] as u64) / 3;
            n += 1;
            x += STEP;
        }
        y += STEP;
    }
    if n == 0 {
        255
    } else {
        (sum / n) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    /// 造一帧：底色 `bg`，在给定归一化矩形里画白卡。
    fn frame_with_card(
        w: usize,
        h: usize,
        bg: u8,
        card: Option<(f64, f64, f64, f64)>,
    ) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let nx = x as f64 / w as f64;
                let ny = y as f64 / h as f64;
                let inside = card
                    .map(|(x0, y0, x1, y1)| nx >= x0 && nx <= x1 && ny >= y0 && ny <= y1)
                    .unwrap_or(false);
                let c = if inside { 250 } else { bg };
                v[i] = c;
                v[i + 1] = c;
                v[i + 2] = c;
                v[i + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn card_word_in_left_third_is_the_first_choice() {
        let mut ocr = OcrResult::default();
        ocr.words.push(OcrWord::new("下一步", 0.13, 0.43, 0.08, 0.02));
        let hit = locate(Some(&ocr), None, 0).expect("应当命中");
        assert_eq!(hit.where_, "白卡「下一步」文字");
        assert!((hit.x - 0.13).abs() < 1e-9);
    }

    #[test]
    fn merged_row_far_right_is_not_an_anchor() {
        // 合并长行中心在右半屏：不能当锚点（否则点进空白）。
        let mut ocr = OcrResult::default();
        ocr.words.push(OcrWord::new(
            "确定奖励累计领取210次",
            0.716,
            0.60,
            0.30,
            0.02,
        ));
        assert!(find_card_word(&ocr).is_none());
    }

    #[test]
    fn long_row_on_the_left_is_still_rejected() {
        // 左 1/3 但文本太长（合并行）：同样不作锚点。
        let mut ocr = OcrResult::default();
        ocr.words
            .push(OcrWord::new("下一步继续查看详细数据", 0.13, 0.43, 0.2, 0.02));
        assert!(find_card_word(&ocr).is_none());
    }

    #[test]
    fn leftmost_word_wins_within_the_third() {
        let mut ocr = OcrResult::default();
        ocr.words.push(OcrWord::new("继续", 0.22, 0.50, 0.05, 0.02));
        ocr.words.push(OcrWord::new("下一步", 0.10, 0.30, 0.05, 0.02));
        let (x, _) = find_card_word(&ocr).expect("应当命中");
        assert!((x - 0.10).abs() < 1e-9, "取最靠左的一枚，实际 {x}");
    }

    #[test]
    fn pixel_probe_finds_the_long_card_and_points_at_the_arrow() {
        let (w, h) = (640, 360);
        // 版式 B：x 0.03~0.24 / y 0.02~0.88，右半屏深色。
        let v = frame_with_card(w, h, 40, Some((0.03, 0.02, 0.24, 0.88)));
        let (x0, y0, x1, y1) = find_card(Some((&v, w as u32, h as u32))).expect("应当找到白卡");
        assert!((x0 - 0.03).abs() < 0.02, "x0={x0}");
        assert!((x1 - 0.24).abs() < 0.02, "x1={x1}");
        let hit = locate(None, Some((&v, w as u32, h as u32)), 0).expect("应当命中");
        assert_eq!(hit.where_, "白卡像素探针");
        let expect_y = y0 + (y1 - y0) * ARROW_HEIGHT_RATIO;
        assert!((hit.y - expect_y).abs() < 1e-9);
        // 关键回归：绝不能落到右下「RS ● ● ●」那一片。
        assert!(hit.x < 0.30 && hit.y < 0.95, "落点 {}.{}", hit.x, hit.y);
    }

    #[test]
    fn short_card_version_is_also_found() {
        let (w, h) = (640, 360);
        // 版式 A：卡只占上 44% 高度。
        let v = frame_with_card(w, h, 30, Some((0.028, 0.031, 0.239, 0.444)));
        let (_, y0, _, y1) = find_card(Some((&v, w as u32, h as u32))).expect("应当找到白卡");
        assert!(y1 > y0);
        assert!((y1 - y0 - 0.413).abs() < 0.03, "卡高 {}", y1 - y0);
    }

    #[test]
    fn full_white_document_page_is_rejected() {
        let (w, h) = (640, 360);
        // 整幅白底：右半屏也白 → 不是结算页。
        let v = frame_with_card(w, h, 250, None);
        assert!(find_card(Some((&v, w as u32, h as u32))).is_none());
    }

    #[test]
    fn white_banner_mid_screen_is_rejected() {
        let (w, h) = (640, 360);
        // 白横条出现在画面中部（不是卡）：卡顶 > 0.15 一律不当卡。
        let v = frame_with_card(w, h, 30, Some((0.03, 0.40, 0.24, 0.80)));
        assert!(find_card(Some((&v, w as u32, h as u32))).is_none());
    }

    #[test]
    fn tiny_white_speck_is_rejected() {
        let (w, h) = (640, 360);
        let v = frame_with_card(w, h, 30, Some((0.03, 0.02, 0.06, 0.06)));
        assert!(find_card(Some((&v, w as u32, h as u32))).is_none());
    }

    #[test]
    fn fallback_points_rotate_only_on_a_result_page() {
        let mut ocr = OcrResult::default();
        ocr.words
            .push(OcrWord::new("球员评价", 0.5, 0.10, 0.1, 0.02));
        assert!(looks_like_card_page(&ocr));
        // 三档轮换：第 0 / 1 / 2 轮互不相同，第 3 轮回到第 0 轮。
        let a = locate(Some(&ocr), None, 0).expect("结算页应当给标定落点");
        let b = locate(Some(&ocr), None, 1).expect("结算页应当给标定落点");
        let c = locate(Some(&ocr), None, 2).expect("结算页应当给标定落点");
        assert_eq!(a.where_, "白卡标定落点");
        assert_ne!((a.x, a.y), (b.x, b.y));
        assert_ne!((b.x, b.y), (c.x, c.y));
        let d = locate(Some(&ocr), None, 3).unwrap();
        assert_eq!((a.x, a.y), (d.x, d.y));
        // 关键：三个落点都不是右下 0.870,0.920（那是「RS ● ● ●」的位置）。
        for hit in [a, b, c] {
            assert!(hit.x < 0.30, "落点不能跑到右半屏：{}", hit.x);
        }
    }

    #[test]
    fn non_result_page_without_pixels_returns_none() {
        // 读不到卡面文字、没有帧、也不是结算页 → 不点（宁可不点也不乱点）。
        let mut ocr = OcrResult::default();
        ocr.words.push(OcrWord::new("我的球队", 0.5, 0.10, 0.1, 0.02));
        assert!(locate(Some(&ocr), None, 0).is_none());
    }

    #[test]
    fn empty_frame_buffer_does_not_panic() {
        assert!(find_card(Some((&[], 640, 360))).is_none());
        assert!(find_card(Some((&[1, 2, 3, 4], 640, 360))).is_none());
        assert!(find_card(None).is_none());
    }
}
