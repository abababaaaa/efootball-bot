//! 弹窗按钮焦点判定（对应 C# `PopupBrain.Decide` / `FindButtons` / `Focused`）。
//!
//! ## 为什么需要它
//!
//! 国服的确认弹窗默认焦点**不一定**在推进键上：
//!
//! - 关键比赛提示（P3）：`OK` 在上、`取消` 在下，而默认焦点在 `取消` 上；
//! - 购买道具替换弹窗（2026-11-23 实机）：默认焦点在下方蓝色 `取消`；
//! - 跳过比赛确认窗：默认焦点在 `关闭`。
//!
//! 盲按 A 正好按在取消/关闭上，弹窗关掉了但**该做的事没做** —— 奖励没领、比赛没进。
//! 用户 2026-10-18 定的统一规则：弹窗里出现「取消/关闭」类字眼，一律先上移把光标
//! 挪到「下一步/确定/进入」等推进键上再按 A。单按钮弹窗上移无害（挪不动），
//! 双按钮弹窗恰好从取消挪到推进键。
//!
//! 用户 2026-11-10 补充：多按钮时**看白底高光那枚是不是推进键**，是就直接 A；
//! 不是就按上下关系挪一格再 A。只靠「有没有取消」猜是不够的 ——
//! 有的弹窗把推进键放在下面（此时该下移，上移反而跑到取消上）。
//!
//! ## 高光怎么读
//!
//! 焦点键是白底高亮，未聚焦的是深底白字。取按钮文字周围一条横带的**亮度中位数**
//! （`BandLuma`）：聚焦那枚明显更亮。阈值 120，且要求「最高与次高差 ≥ 40」才敢认，
//! 否则宁可返回 `None` 交给「直接 A」—— 与正式版一致（默认焦点多为推进键）。

use crate::{OcrResult, OcrWord};

/// 高光判定阈值（0~255 的亮度中位数）。
pub const FOCUSED_BUTTON_LUMA: i32 = 120;
/// 最高与次高至少差这么多才认为「读出了焦点」，否则算读不出。
pub const FOCUSED_BUTTON_LUMA_GAP: i32 = 40;

/// 推进键词表。
///
/// 「覆盖」是购买道具替换弹窗的推进键 —— 那页焦点默认在下方蓝色「取消」，
/// 不认「覆盖」就会一直上移错。
pub const CONFIRM_WORDS: [&str; 16] = [
    "确认", "確定", "确定", "下一步", "进行", "进入", "继续", "领取", "获取", "覆盖", "购买",
    "使用", "ok", "yes", "next", "confirm",
];

/// 取消/返回类词表。
pub const CANCEL_WORDS: [&str; 11] = [
    "取消", "返回", "关闭", "稍后", "否", "离开", "退出", "cancel", "back", "close", "no",
];

pub const MIN_BUTTON_Y: f64 = 0.30;
pub const MAX_BUTTON_Y: f64 = 0.92;
pub const MIN_BUTTON_X: f64 = 0.10;
pub const MAX_BUTTON_X: f64 = 0.90;
pub const MIN_BUTTON_H: f64 = 0.022;
pub const MAX_BUTTON_CHARS: usize = 6;

/// 一个候选按钮。
#[derive(Debug, Clone, PartialEq)]
pub struct PopupButton {
    pub label: String,
    /// 中心 x（归一化）。
    pub x: f64,
    /// 中心 y（归一化）。
    pub y: f64,
    /// 宽（归一化）。
    pub w: f64,
    /// 高（归一化）。
    pub h: f64,
    /// 文字周围横带的亮度中位数（没有像素帧时为 0）。
    pub luma: i32,
    pub is_confirm: bool,
}

/// 去掉词尾 ASCII 数字：`「OK7」→「OK」`。
///
/// 实机里 OCR 常把按钮旁的计数（「2/10」）粘到词尾。
pub fn core(text: &str) -> String {
    let trimmed = text.trim();
    let mut end = trimmed.len();
    for (i, ch) in trimmed.char_indices().rev() {
        if ch.is_ascii_digit() {
            end = i;
        } else {
            break;
        }
    }
    trimmed[..end].trim().to_string()
}

fn is_confirm_label(label: &str) -> bool {
    let lower = label.to_lowercase();
    CONFIRM_WORDS
        .iter()
        .any(|w| *w == label || lower == w.to_lowercase())
}

/// 文字周围横带的亮度中位数。
///
/// `pad_x = 0.05`、`pad_y = 字高 * 0.5` —— 取得比字宽一点，覆盖按钮底色而不出界。
fn band_luma(frame: Option<(&[u8], u32, u32)>, w: &OcrWord) -> i32 {
    let Some((bgra, fw, fh)) = frame else {
        return 0;
    };
    let pad_x = 0.05;
    let pad_y = w.h * 0.5;
    let left = w.x - w.w * 0.5;
    let right = w.x + w.w * 0.5;
    let x0 = (left - pad_x).clamp(0.0, 1.0);
    let x1 = (right + pad_x).clamp(0.0, 1.0);
    let y0 = (w.y - w.h * 0.5 - pad_y).clamp(0.0, 1.0);
    let y1 = (w.y + w.h * 0.5 + pad_y).clamp(0.0, 1.0);
    if x1 <= x0 || y1 <= y0 {
        return 0;
    }
    crate::region::median_luma(bgra, fw, fh, x0, x1, y0, y1)
}

/// 收集候选按钮（按中心 y 升序）。
///
/// 三道筛：位置带（下半屏）、字高（太小的当噪声）、字数（超过 6 字是句子不是按钮）。
/// 同标签只留字高最大的一枚 —— OCR 会把同一个按钮识别成两枚（一大一小），
/// 都留着会让「焦点唯一」判据失效。
pub fn find_buttons(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Vec<PopupButton> {
    let Some(ocr) = ocr else {
        return Vec::new();
    };
    let mut out: Vec<PopupButton> = Vec::new();
    for word in ocr.words.iter() {
        let norm = word.norm().norm().to_string();
        if norm.is_empty() {
            continue;
        }
        if word.h < MIN_BUTTON_H {
            continue;
        }
        let cy = word.center_y();
        if !(MIN_BUTTON_Y..=MAX_BUTTON_Y).contains(&cy) {
            continue;
        }
        if !(MIN_BUTTON_X..=MAX_BUTTON_X).contains(&word.x) {
            continue;
        }
        if norm.chars().count() > MAX_BUTTON_CHARS {
            continue;
        }
        let label = core(&norm);
        if label.is_empty() {
            continue;
        }
        let button = PopupButton {
            is_confirm: is_confirm_label(&label),
            luma: band_luma(frame, word),
            label,
            x: word.x,
            y: cy,
            w: word.w,
            h: word.h,
        };
        match out.iter_mut().find(|b| b.label == button.label) {
            Some(existing) => {
                if button.h > existing.h {
                    *existing = button;
                }
            }
            None => out.push(button),
        }
    }
    out.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// 高光的那一枚（下标）。
///
/// 判据：唯一一枚 ≥ 120 → 它；否则按亮度降序，第一比第二高 ≥ 40 → 第一；
/// 都不满足返回 `None`（读不出焦点，交给「直接 A」）。
pub fn focused(buttons: &[PopupButton]) -> Option<usize> {
    if buttons.is_empty() {
        return None;
    }
    let lit: Vec<usize> = buttons
        .iter()
        .enumerate()
        .filter(|(_, b)| b.luma >= FOCUSED_BUTTON_LUMA)
        .map(|(i, _)| i)
        .collect();
    if lit.len() == 1 {
        return Some(lit[0]);
    }
    let mut order: Vec<usize> = (0..buttons.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(buttons[i].luma));
    if order.len() >= 2
        && buttons[order[0]].luma - buttons[order[1]].luma >= FOCUSED_BUTTON_LUMA_GAP
    {
        return Some(order[0]);
    }
    None
}

/// 替换物品确认弹窗（标题含「覆盖」）。
///
/// 这类弹窗的焦点默认在下方「取消」，正式版一律上移一格。
pub fn is_replace_dialog(ocr: &OcrResult) -> bool {
    if !ocr.contains("取消") {
        return false;
    }
    ocr.merged_words().iter().any(|w| {
        let norm = w.norm().norm().to_string();
        let n = norm.chars().count();
        if n == 0 || n > 12 || !norm.contains("覆盖") {
            return false;
        }
        norm.contains("目前")
            || norm.contains("物品")
            || norm.contains("吗")
            || core(&norm) == "覆盖"
    })
}

/// 该怎么按。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    /// 不动（认不出，交给外层兜底）。
    None,
    /// 直接 A。
    PressConfirm,
    /// 上×1 → A。
    UpThenConfirm,
    /// 下×1 → A。
    DownThenConfirm,
}

impl PopupAction {
    /// `Some(true)` = 先上移，`Some(false)` = 先下移，`None` = 不挪。
    pub fn direction(self) -> Option<bool> {
        match self {
            PopupAction::UpThenConfirm => Some(true),
            PopupAction::DownThenConfirm => Some(false),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PopupAction::None => "不动",
            PopupAction::PressConfirm => "直接 A",
            PopupAction::UpThenConfirm => "上×1 → A",
            PopupAction::DownThenConfirm => "下×1 → A",
        }
    }
}

/// 按钮表的一行摘要（日志用）。
pub fn describe(buttons: &[PopupButton]) -> String {
    buttons
        .iter()
        .map(|b| {
            format!(
                "{}·{}@y{:.2} L{}",
                b.label,
                if b.is_confirm { "推进" } else { "取消" },
                b.y,
                b.luma
            )
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

/// 决定弹窗该怎么按。
///
/// 返回 `(动作, 理由)`，理由直接进日志 —— 复盘时「为什么按了上」比「按了上」重要。
pub fn decide(ocr: Option<&OcrResult>, frame: Option<(&[u8], u32, u32)>) -> (PopupAction, String) {
    if let Some(ocr) = ocr {
        if is_replace_dialog(ocr) {
            return (
                PopupAction::UpThenConfirm,
                "替换物品确认弹窗（标题含「覆盖」）：焦点默认在下方「取消」→ 上×1 → A".into(),
            );
        }
    }
    if frame.is_none() {
        return (PopupAction::None, "没有像素帧，高光读不出：不猜".into());
    }
    let buttons = find_buttons(ocr, frame);
    if buttons.is_empty() {
        return (PopupAction::None, "未识别到按钮词".into());
    }
    if buttons.len() == 1 {
        return if buttons[0].is_confirm {
            (
                PopupAction::PressConfirm,
                format!("只有一枚推进键「{}」→ 直接 A", buttons[0].label),
            )
        } else {
            (
                PopupAction::None,
                format!("只有一枚非推进键「{}」，交给兜底策略", buttons[0].label),
            )
        };
    }
    let Some(fi) = focused(&buttons) else {
        return (
            PopupAction::PressConfirm,
            format!("高光读不出（{}）→ 直接 A（默认焦点多为推进键）", describe(&buttons)),
        );
    };
    if buttons[fi].is_confirm {
        return (
            PopupAction::PressConfirm,
            format!("高光在推进键「{}」上 → 直接 A", buttons[fi].label),
        );
    }
    let Some(ci) = buttons.iter().position(|b| b.is_confirm) else {
        return (
            PopupAction::None,
            format!("有高光但没读到推进键（{}）", describe(&buttons)),
        );
    };
    let note = format!(
        "高光在「{}」上，推进键「{}」在{} → {}{}",
        buttons[fi].label,
        buttons[ci].label,
        if buttons[ci].y > buttons[fi].y { "下" } else { "上" },
        if buttons[ci].y > buttons[fi].y {
            "下×1"
        } else {
            "上×1"
        },
        " → A"
    );
    if buttons[ci].y > buttons[fi].y {
        (PopupAction::DownThenConfirm, note)
    } else {
        (PopupAction::UpThenConfirm, note)
    }
}

/// 便捷：只要动作。
pub fn decide_action(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> PopupAction {
    decide(ocr, frame).0
}

/// 给测试用：造一枚按钮词。
#[doc(hidden)]
pub fn test_word(text: &str, x: f64, y: f64, w: f64, h: f64) -> OcrWord {
    OcrWord::new(text, x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ocr(words: Vec<(&str, f64, f64)>) -> OcrResult {
        OcrResult {
            words: words
                .into_iter()
                .map(|(t, x, y)| OcrWord::new(t, x, y, 0.12, 0.030))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    /// 造一帧：黑底 + 指定按钮位置上的亮带（模拟「白底高光」）。
    fn frame_with_lit(lit: &[(f64, f64, f64, f64)]) -> Vec<u8> {
        let (w, h) = (1280usize, 720usize);
        let mut buf = vec![0u8; w * h * 4];
        for &(x0, x1, y0, y1) in lit {
            for yy in (h as f64 * y0) as usize..((h as f64 * y1) as usize).min(h) {
                for xx in (w as f64 * x0) as usize..((w as f64 * x1) as usize).min(w) {
                    let i = (yy * w + xx) * 4;
                    buf[i] = 255;
                    buf[i + 1] = 255;
                    buf[i + 2] = 255;
                    buf[i + 3] = 255;
                }
            }
        }
        buf
    }

    #[test]
    fn trailing_digits_are_stripped() {
        assert_eq!(core("OK7"), "OK");
        // 只剥词尾那一段连续数字：`确定 2/10` → 去掉 `10` 剩 `确定 2/`
        assert_eq!(core("确定 2/10"), "确定 2/");
        assert_eq!(core("下一步"), "下一步");
    }

    #[test]
    fn buttons_outside_the_lower_band_are_ignored() {
        // 页眉 y=0.10 的「确认」不是按钮
        let o = ocr(vec![("确认", 0.50, 0.10), ("取消", 0.50, 0.62)]);
        let b = find_buttons(Some(&o), None);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].label, "取消");
    }

    #[test]
    fn long_sentences_are_not_buttons() {
        let o = ocr(vec![
            ("和 实况足球 进行通讯时发生未知错误", 0.50, 0.62),
            ("重试", 0.50, 0.72),
        ]);
        let b = find_buttons(Some(&o), None);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].label, "重试");
    }

    #[test]
    fn duplicate_labels_keep_the_tallest() {
        let o = OcrResult {
            words: vec![
                OcrWord::new("确定", 0.50, 0.70, 0.10, 0.020),
                OcrWord::new("确定", 0.50, 0.70, 0.12, 0.035),
            ],
            width: 1280,
            height: 720,
        };
        let b = find_buttons(Some(&o), None);
        assert_eq!(b.len(), 1);
        assert!((b[0].h - 0.035).abs() < 1e-9);
    }

    #[test]
    fn focused_requires_a_clear_gap_between_the_top_two() {
        let mk = |label: &str, y: f64, luma: i32| PopupButton {
            label: label.into(),
            x: 0.5,
            y,
            w: 0.12,
            h: 0.03,
            luma,
            is_confirm: label == "确定",
        };
        // 两枚都很亮但差不到 40：读不出
        assert_eq!(focused(&[mk("确定", 0.60, 200), mk("取消", 0.70, 180)]), None);
        // 差够了：取最亮
        assert_eq!(focused(&[mk("确定", 0.60, 200), mk("取消", 0.70, 150)]), Some(0));
        // 恰好一枚 ≥120：就是它（哪怕第二枚 119→降序差只有 1）
        assert_eq!(
            focused(&[mk("确定", 0.60, 30), mk("取消", 0.70, 130)]),
            Some(1)
        );
    }

    #[test]
    fn focus_on_cancel_pushes_the_cursor_to_the_confirm_button() {
        // 取消在上且高光（亮带在 y 0.58），确定在下（暗）→ 必须下移
        let o = ocr(vec![("取消", 0.50, 0.58), ("确定", 0.50, 0.70)]);
        let buf = frame_with_lit(&[(0.42, 0.58, 0.555, 0.605)]);
        let (action, note) = decide(Some(&o), Some((&buf, 1280, 720)));
        assert_eq!(action, PopupAction::DownThenConfirm, "note={note}");
    }

    #[test]
    fn focus_on_a_top_cancel_requires_moving_up_when_confirm_is_above() {
        // 确定在上（暗）、取消在下（高光）→ 该上移
        let o = ocr(vec![("确定", 0.50, 0.58), ("取消", 0.50, 0.70)]);
        let buf = frame_with_lit(&[(0.42, 0.58, 0.675, 0.725)]);
        let (action, _) = decide(Some(&o), Some((&buf, 1280, 720)));
        assert_eq!(action, PopupAction::UpThenConfirm);
    }

    #[test]
    fn focus_already_on_confirm_presses_a_directly() {
        let o = ocr(vec![("确定", 0.50, 0.58), ("取消", 0.50, 0.70)]);
        let buf = frame_with_lit(&[(0.42, 0.58, 0.555, 0.605)]);
        let (action, _) = decide(Some(&o), Some((&buf, 1280, 720)));
        assert_eq!(action, PopupAction::PressConfirm);
    }

    #[test]
    fn no_frame_means_no_guessing() {
        let o = ocr(vec![("取消", 0.50, 0.58), ("确定", 0.50, 0.70)]);
        assert_eq!(decide(Some(&o), None).0, PopupAction::None);
    }

    #[test]
    fn single_confirm_button_is_pressed_directly() {
        let o = ocr(vec![("下一步", 0.50, 0.88)]);
        let buf = frame_with_lit(&[]);
        assert_eq!(
            decide(Some(&o), Some((&buf, 1280, 720))).0,
            PopupAction::PressConfirm
        );
    }

    #[test]
    fn replace_dialog_always_moves_up_first() {
        let o = ocr(vec![
            ("是否覆盖目前的物品？", 0.50, 0.42),
            ("取消", 0.62, 0.62),
            ("覆盖", 0.38, 0.62),
        ]);
        let (action, note) = decide(Some(&o), None);
        assert_eq!(action, PopupAction::UpThenConfirm);
        assert!(note.contains("覆盖"), "note={note}");
    }
}
