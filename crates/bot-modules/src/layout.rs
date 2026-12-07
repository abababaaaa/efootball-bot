//! 版面标定：从**真实游戏截图** OCR 出来的坐标常量。
//!
//! ## 这些数字从哪来
//!
//! 全部来自 `training/dataset/images/` 里的真实截图，用 `vision-svc --ocr-test`
//! 跑出来的归一化坐标（0~1）。**不是猜的，也不是估的。**
//!
//! 对应截图与关键坐标：
//!
//! | 截图 | 关键元素 | 坐标 |
//! |---|---|---|
//! | `neg_weekly_events_list.png` | 「进入」三张卡 | x=0.187/0.486/0.786, y=0.779 |
//! | `neg_weekly_events_1029.png` | 「进入」三张卡 | x=0.184/0.486/0.786, y=0.78 |
//! | 两张都 | 顶部页签「对阵AI」 | x=0.37, y=0.057 |
//! | 两张都 | 顶部页签「对阵玩家」 | x=0.575, y=0.058 |
//!
//! ## 为什么要硬编码坐标
//!
//! 因为**行/列位置是稳定的，OCR 文字不是**。同一句话这次读成「对决AI」下次读成
//! 「对阵Al」。而「第 2 张卡的进入按钮在 x=0.486」这件事，只要分辨率不变就不变。
//!
//! ## 分辨率假设
//!
//! 全部是**归一化坐标**，所以 1280×720 / 1920×1080 / 2560×1440 通用。
//! 唯一前提是画面比例接近 16:9——超宽屏会有偏差，那时要按实际宽高比换算。

/// 一个可点击位置的归一化坐标。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// 周活动列表页：三张活动卡的「进入」按钮。
///
/// 实测来源：`neg_weekly_events_list.png`（0.187 / 0.486 / 0.786, y 0.779）
/// 与 `neg_weekly_events_1029.png`（0.184 / 0.486 / 0.786, y 0.78）。
/// 两次几乎一致，取平均。
pub const WEEKLY_ENTER_BUTTONS: [Point; 3] = [
    Point::new(0.185, 0.780),
    Point::new(0.486, 0.780),
    Point::new(0.786, 0.780),
];

/// 周活动列表页顶部页签。
///
/// 实测：「对阵AI」x=0.371 y=0.057；「对阵玩家」x=0.575 y=0.058。
pub const WEEKLY_TAB_VS_AI: Point = Point::new(0.371, 0.058);
pub const WEEKLY_TAB_VS_PLAYER: Point = Point::new(0.575, 0.058);

/// 从「当前在列表页第几张卡」算出该点哪里。
///
/// `index` 0-based。越界时返回最后一张（避免点到空白处）。
pub fn weekly_card_enter(index: usize) -> Point {
    WEEKLY_ENTER_BUTTONS[index.min(WEEKLY_ENTER_BUTTONS.len() - 1)]
}

/// 判断 OCR 里的某个词是否落在预期位置附近（容差 0.05）。
///
/// **这是「坐标 + 文字」双校验**：只靠坐标会因为布局微调而错，
/// 只靠文字会因为 OCR 读错而错。两者一起才可靠。
pub fn near(point: Point, word_x: f64, word_y: f64, tol: f64) -> bool {
    (word_x - point.x).abs() <= tol && (word_y - point.y).abs() <= tol
}

/// 在 OCR 结果里找「在指定位置附近、且文本包含关键词」的词。
///
/// 返回找到的词（供上层做后续判断）。
pub fn find_at<'a>(
    ocr: &'a bot_vision::OcrResult,
    point: Point,
    keyword: &str,
    tol: f64,
) -> Option<&'a bot_vision::OcrWord> {
    let key = bot_vision::OcrText::new(keyword);
    ocr.words.iter().find(|w| {
        near(point, w.x, w.y, tol) && w.norm().contains(key.norm())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr_at(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.05, 0.03))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn enter_buttons_are_evenly_spaced() {
        // 实测三张卡是等距的
        let a = WEEKLY_ENTER_BUTTONS[0].x;
        let b = WEEKLY_ENTER_BUTTONS[1].x;
        let c = WEEKLY_ENTER_BUTTONS[2].x;
        let d1 = b - a;
        let d2 = c - b;
        assert!(
            (d1 - d2).abs() < 0.02,
            "三张卡应等距，实际 {d1:.3} vs {d2:.3}"
        );
    }

    #[test]
    fn enter_buttons_same_row() {
        let ys: Vec<f64> = WEEKLY_ENTER_BUTTONS.iter().map(|p| p.y).collect();
        assert!(
            ys.iter().all(|y| (y - ys[0]).abs() < 0.01),
            "三个进入按钮应同一行"
        );
    }

    #[test]
    fn card_index_clamps() {
        // 越界不该 panic，返回最后一张
        assert_eq!(weekly_card_enter(99), WEEKLY_ENTER_BUTTONS[2]);
    }

    #[test]
    fn card_index_selects_correctly() {
        assert_eq!(weekly_card_enter(0), WEEKLY_ENTER_BUTTONS[0]);
        assert_eq!(weekly_card_enter(1), WEEKLY_ENTER_BUTTONS[1]);
        assert_eq!(weekly_card_enter(2), WEEKLY_ENTER_BUTTONS[2]);
    }

    #[test]
    fn near_matches_expected() {
        let p = Point::new(0.5, 0.5);
        assert!(near(p, 0.51, 0.51, 0.05));
        assert!(!near(p, 0.6, 0.5, 0.05));
    }

    #[test]
    fn find_at_requires_both_position_and_text() {
        // 真实数据：第二张卡的「进入」在 (0.486, 0.779)
        let o = ocr_at(&[
            ("进入", 0.486, 0.779),
            ("奖励", 0.486, 0.628),
        ]);
        let p = WEEKLY_ENTER_BUTTONS[1];
        assert!(
            find_at(&o, p, "进入", 0.05).is_some(),
            "位置和文字都对上时应命中"
        );
    }

    #[test]
    fn find_at_rejects_wrong_text_at_right_place() {
        // 位置对但文字不对：不能命中（防止把「奖励」当成「进入」）
        let o = ocr_at(&[("奖励", 0.486, 0.779)]);
        let p = WEEKLY_ENTER_BUTTONS[1];
        assert!(
            find_at(&o, p, "进入", 0.05).is_none(),
            "文字不符时不能仅凭坐标命中"
        );
    }

    #[test]
    fn find_at_rejects_right_text_at_wrong_place() {
        // 文字对但位置不对：不能命中（防止点到别处的「进入」）
        let o = ocr_at(&[("进入", 0.1, 0.1)]);
        let p = WEEKLY_ENTER_BUTTONS[1];
        assert!(
            find_at(&o, p, "进入", 0.05).is_none(),
            "位置不符时不能仅凭文字命中"
        );
    }

    #[test]
    fn traditional_text_matches() {
        let o = ocr_at(&[("進入", 0.486, 0.779)]);
        assert!(
            find_at(&o, WEEKLY_ENTER_BUTTONS[1], "进入", 0.05).is_some(),
            "繁体也应该匹配"
        );
    }
}
