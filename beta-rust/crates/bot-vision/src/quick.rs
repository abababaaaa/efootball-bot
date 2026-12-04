//! 「右下角下一步」快通道 + 比赛中推进键识别。
//!
//! 对应 C# `MatchBrain.Decide.cs:34-61` 的 `quickAdvance` 段与 `MatchBrain.Classify.cs`
//! 的 `IsInMatchAdvance` / `FindBottomPushWord` / `IsDifficultyChoice` /
//! `IsGameSettingsDialog`。
//!
//! ## 为什么需要它
//!
//! 国服/国际服大量过渡页只在右下角印一枚推进键，OCR 经常读不到那小字，
//! 而引擎默认节奏是 1~4 秒一拍 —— 一次过渡要空等好几秒，整场下来就是几十次白等。
//!
//! ## 用户定的优先级（2026-11-25 实机收紧）
//!
//! **弹窗 > 设置/难度面板 > 右下角下一步**。
//!
//! 旧版把 `InMatchPushWords` 里的「确定 / 确认 / OK」也算进这条快通道，于是
//! 「奖励已发放至收件箱」这类**屏幕中央的单键弹窗**（一枚蓝色「确定」）被判成
//! 「右下角下一步」，日志连刷「右下角下一步：立刻点」、RT/A 却一动不动
//! （这页只有鼠标点「确定」关得掉），整晚空转。
//!
//! 现在：
//! - 「下一步 / 继续」= 纯推进覆盖层 → 仍然立刻点（这是本快通道存在的理由）；
//! - 「确定 / 确认 / OK」只在**不是弹窗**（`popup::find_buttons` 挑不出候选、
//!   也没有设置/难度面板词）时才当快通道，否则交回弹窗阶梯走「上移/单键确认」。
//!
//! ## 像素兜底
//!
//! 进球庆祝帧右下角的「跳过 A ▶」是 12px 蓝底白字，OCR 常整块漏读
//! （实机 2026-11-25）。带这枚按钮的帧右下蓝占比 **0.374**，其余比赛帧
//! **0.000~0.002** —— 差两个数量级，像素探针比 OCR 稳。

use crate::probe::blue_advance_ratio;
use crate::{popup, OcrResult, OcrText};

/// 比赛中覆盖层上的推进键（对应 C# `InMatchPushWords`）。
pub const IN_MATCH_PUSH_WORDS: [&str; 8] = [
    "下一步", "下一步骤", "继续比赛", "继续", "确认", "确定", "领取", "获取",
];

/// 难度名。≥2 个落在不同纵坐标即视为难度选择页（对应 `MatchBrain.Types.cs:198`）。
pub const DIFFICULTIES: [&str; 7] = [
    "新手",
    "业余",
    "标准",
    "职业",
    "顶尖球员",
    "超级球星",
    "传奇",
];

/// 难度选择页的标题词。
pub const DIFFICULTY_TITLE: &str = "选择赛事等级";

/// 底栏推进键的纵坐标下限（0.78 以下才算「底栏」，避免误吃中部的说明文字）。
pub const BOTTOM_PUSH_MIN_Y: f64 = 0.78;

/// 快通道命中的时机与理由。
#[derive(Debug, Clone, PartialEq)]
pub struct QuickHit {
    /// 日志理由（对应 C# `MatchAction.Reason`）。
    pub reason: &'static str,
    /// 依据说明（进日志第二段，便于现场定位是哪条判据命中的）。
    pub note: String,
    /// 建议的下一拍间隔（毫秒）。纯推进覆盖层 200、像素兜底 350、比赛中 400。
    pub hold_ms: u32,
}

fn joined(ocr: &OcrResult) -> String {
    ocr.joined_text()
}

fn has_word(ocr: &OcrResult, word: &str) -> bool {
    ocr.contains(word)
}

/// 难度选择页（确认键是默认焦点，**绝不上移**改难度）。
pub fn is_difficulty_choice(ocr: &OcrResult) -> bool {
    if ocr
        .lines()
        .iter()
        .any(|l| l.text.replace(' ', "").contains(DIFFICULTY_TITLE))
    {
        return true;
    }
    // HasDifficultyList：≥2 个难度名落在不同的纵坐标（四舍五入到 0.1）
    let mut ys: Vec<i64> = Vec::new();
    for d in DIFFICULTIES {
        for w in &ocr.words {
            if w.text.replace(' ', "").contains(d) {
                let y = (w.y * 10.0).round() as i64;
                if !ys.contains(&y) {
                    ys.push(y);
                }
                break;
            }
        }
    }
    ys.len() >= 2
}

/// 游戏启动设定窗（画面模式/分辨率）：确认键是默认焦点，不上移。
pub fn is_game_settings_dialog(ocr: &OcrResult) -> bool {
    has_word(ocr, "画面模式") || has_word(ocr, "分辨率")
}

/// 设置类页面 = 难度选择页 或 启动设定窗。
pub fn settings_like(ocr: &OcrResult) -> bool {
    is_difficulty_choice(ocr) || is_game_settings_dialog(ocr)
}

/// 弹窗上带「取消 / 关闭」—— 见到就交回弹窗阶梯，绝不走快通道。
pub fn popup_has_cancel(ocr: &OcrResult) -> bool {
    has_word(ocr, "取消") || has_word(ocr, "关闭")
}

/// 「下一步 / 继续」类纯推进覆盖层。
pub fn has_next_step_word(ocr: &OcrResult) -> bool {
    has_word(ocr, "下一步") || has_word(ocr, "继续")
}

/// 比赛的推进键判据（对应 `MatchBrain.Classify.cs:505-508` 的 `IsInMatchAdvance`）。
///
/// `OK` 走整词 O/0 归一（白底白字小字常读成 `0K`），不用拼接子串 ——
/// 球员名 `Koke` / `Opoku` 会误命中。
pub fn is_in_match_advance(ocr: &OcrResult) -> bool {
    let j = joined(ocr);
    if IN_MATCH_PUSH_WORDS
        .iter()
        .any(|w| j.contains(OcrText::new(*w).norm()))
    {
        return true;
    }
    ocr.words
        .iter()
        .any(|w| normalize_ok(&w.text) == "OK")
}

fn normalize_ok(text: &str) -> String {
    let t: String = text
        .chars()
        .map(|c| if c == '0' { 'O' } else { c })
        .collect();
    t.trim().to_uppercase()
}

/// 底栏上的推进键（`y >= min_y`），返回命中的词。
///
/// 对应 C# `FindBottomPushWord(ocr, 0.78)`：词表没整词命中但底栏确实印着一枚推进键
/// （新版换文案/整行并读，如「继续比赛」「点击继续」「进入」）时，同样快节奏连点，
/// 别干等。
pub fn find_bottom_push_word(ocr: &OcrResult, min_y: f64) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for w in ocr.merged_words() {
        if w.y < min_y {
            continue;
        }
        let norm = w.norm().norm().to_string();
        if norm.chars().count() < 2 || norm.chars().count() > 8 {
            continue;
        }
        let hit = IN_MATCH_PUSH_WORDS
            .iter()
            .any(|k| norm.contains(*k))
            || popup::CONFIRM_WORDS.iter().any(|k| norm.contains(*k));
        if !hit {
            continue;
        }
        // 取最靠下的一条（底栏那枚），同高取更靠右
        let better = match &best {
            None => true,
            Some((y, _)) => w.y > *y + 0.02 || ((w.y - *y).abs() <= 0.02 && w.x > 0.5),
        };
        if better {
            best = Some((w.y, norm));
        }
    }
    best.map(|(_, s)| s)
}

/// 右下角「下一步」快通道。
///
/// 返回 `Some` 时调用方应立刻按 A（`hold_ms` 决定下一拍间隔），不再等挂机节奏。
///
/// 判定顺序（用户定的优先级）：**弹窗 > 设置/难度面板 > 右下角下一步**。
pub fn quick_advance(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<QuickHit> {
    let ocr = ocr?;
    if ocr.words.is_empty() {
        return None;
    }
    // ① 弹窗 / 设置面板优先：见到「取消/关闭」或难度/设定窗词，一律交回弹窗阶梯。
    if popup_has_cancel(ocr) || settings_like(ocr) {
        return None;
    }

    // ② 「下一步 / 继续」= 纯推进覆盖层，立刻点。
    if has_next_step_word(ocr) {
        return Some(QuickHit {
            reason: "右下角下一步：立刻点",
            note: "命中「下一步/继续」".into(),
            hold_ms: 200,
        });
    }

    // ③ 像素兜底：右下角确实挂着一枚蓝底推进键，且不是弹窗按钮行。
    let blue = frame.map(|(bgra, w, h)| blue_advance_ratio(bgra, w, h) >= 0.12);
    if blue == Some(true) && popup::find_buttons(Some(ocr), frame).is_empty() {
        return Some(QuickHit {
            reason: "右下推进键（像素探针）：快按 A 跳过",
            note: "右下蓝占比 ≥ 0.12 且无弹窗按钮".into(),
            hold_ms: 350,
        });
    }

    None
}

/// 比赛中分支的补充判据（对应 `MatchBrain.Decide.cs:303-320` 那三段）。
///
/// 只在 `Screen::InMatch` 下用：真在踢的画面里 A 是传球/逼抢，快按无副作用，
/// 但**不能**在菜单页按（会开赛/进二级页）。
pub fn in_match_advance(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<QuickHit> {
    let ocr = ocr?;
    if ocr.words.is_empty() {
        // 纯图形页（过场动画）：只能靠像素。
        let blue = frame.map(|(bgra, w, h)| blue_advance_ratio(bgra, w, h) >= 0.12);
        return if blue == Some(true) {
            Some(QuickHit {
                reason: "右下推进键（像素探针）：快按 A 跳过",
                note: "OCR 无词，右下蓝占比 ≥ 0.12".into(),
                hold_ms: 350,
            })
        } else {
            None
        };
    }
    if is_in_match_advance(ocr) {
        return Some(QuickHit {
            reason: "比赛中推进键：快按 A",
            note: "命中比赛中推进键词表".into(),
            hold_ms: 400,
        });
    }
    if let Some(push) = find_bottom_push_word(ocr, BOTTOM_PUSH_MIN_Y) {
        return Some(QuickHit {
            reason: "比赛中底栏推进键：快按 A",
            note: format!("底栏读到「{push}」"),
            hold_ms: 400,
        });
    }
    let blue = frame.map(|(bgra, w, h)| blue_advance_ratio(bgra, w, h) >= 0.12);
    if blue == Some(true) {
        return Some(QuickHit {
            reason: "右下推进键（像素探针）：快按 A 跳过",
            note: "右下蓝占比 ≥ 0.12（OCR 读丢小字）".into(),
            hold_ms: 350,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    fn ocr_words(words: &[(&str, f64, f64)]) -> OcrResult {
        let mut o = OcrResult::empty();
        for (t, x, y) in words {
            o.words
                .push(OcrWord::new(*t, *x, *y, 0.06, 0.03).with_confidence(0.9));
        }
        o
    }

    /// 1280×720 黑底，右下角按给定归一化矩形涂成深蓝。
    fn frame_with_blue_button() -> Vec<u8> {
        let (w, h) = (1280u32, 720u32);
        let mut v = vec![0u8; (w * h * 4) as usize];
        // 右下角「跳过 A ▶」：x 0.88~0.99 / y 0.90~0.95，BGRA 深蓝 (151, 0, 0)
        let x0 = (w as f64 * 0.88) as u32;
        let x1 = (w as f64 * 0.99) as u32;
        let y0 = (h as f64 * 0.90) as u32;
        let y1 = (h as f64 * 0.95) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                v[i] = 151;
                v[i + 1] = 0;
                v[i + 2] = 0;
                v[i + 3] = 255;
            }
        }
        v
    }

    #[test]
    fn next_step_word_triggers_the_quick_channel() {
        let o = ocr_words(&[("下一步", 0.90, 0.92)]);
        let hit = quick_advance(Some(&o), None).expect("必须命中");
        assert_eq!(hit.hold_ms, 200);
        assert!(hit.reason.contains("右下角下一步"));
    }

    #[test]
    fn continue_word_also_triggers_it() {
        let o = ocr_words(&[("继续", 0.90, 0.92)]);
        assert!(quick_advance(Some(&o), None).is_some());
    }

    #[test]
    fn a_cancel_word_vetoes_the_quick_channel() {
        // 「奖励已发放至收件箱」那类中央单键弹窗：必须交回弹窗阶梯，
        // 否则日志连刷「右下角下一步：立刻点」而画面一动不动。
        let o = ocr_words(&[("确定", 0.50, 0.79), ("取消", 0.50, 0.87)]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn difficulty_page_vetoes_the_quick_channel() {
        let o = ocr_words(&[
            ("选择赛事等级", 0.50, 0.20),
            ("新手", 0.30, 0.40),
            ("职业", 0.30, 0.55),
            ("下一步", 0.90, 0.92),
        ]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn game_settings_dialog_vetoes_the_quick_channel() {
        let o = ocr_words(&[("画面模式", 0.30, 0.40), ("分辨率", 0.30, 0.50)]);
        assert!(quick_advance(Some(&o), None).is_none());
    }

    #[test]
    fn blue_button_at_the_bottom_right_is_a_pixel_fallback() {
        let f = frame_with_blue_button();
        // 词放在 y 0.95：超出弹窗按钮带（MAX_BUTTON_Y = 0.92），
        // 所以不会被 `popup::find_buttons` 当成果一个按钮候选。
        // 真实帧也一样：「跳过 A ▶」贴在可视区最底边。
        let o = ocr_words(&[("跳过", 0.90, 0.95)]);
        let hit = quick_advance(Some(&o), Some((&f, 1280, 720))).expect("像素兜底必须命中");
        assert_eq!(hit.hold_ms, 350);
    }

    #[test]
    fn a_real_dialog_button_row_blocks_the_pixel_fallback() {
        // 弹窗按钮带里真有按钮时，像素兜底必须让位（优先级：弹窗 > 右下角下一步）。
        let f = frame_with_blue_button();
        let o = ocr_words(&[("确定", 0.50, 0.80)]);
        assert!(quick_advance(Some(&o), Some((&f, 1280, 720))).is_none());
    }

    #[test]
    fn no_words_and_no_blue_button_is_nothing() {
        let f = vec![0u8; (1280 * 720 * 4) as usize];
        let o = OcrResult::empty();
        assert!(quick_advance(Some(&o), Some((&f, 1280, 720))).is_none());
        assert!(quick_advance(None, Some((&f, 1280, 720))).is_none());
    }

    #[test]
    fn ok_button_is_matched_whole_word_not_substring() {
        // 「Opoku」含 ok，但不是整词 OK
        let o = ocr_words(&[("Opoku", 0.40, 0.50)]);
        assert!(!is_in_match_advance(&o));
        let o = ocr_words(&[("0K", 0.50, 0.90)]);
        assert!(is_in_match_advance(&o), "0K 归一后应等于 OK");
    }

    #[test]
    fn bottom_push_word_prefers_the_lowest_one() {
        let o = ocr_words(&[("继续", 0.50, 0.40), ("进入", 0.50, 0.93)]);
        let w = find_bottom_push_word(&o, BOTTOM_PUSH_MIN_Y).expect("应命中底栏");
        assert!(w.contains("进入"), "应取最靠下的一条，实际 {w}");
    }

    #[test]
    fn in_match_advance_prefers_words_over_pixels() {
        let f = frame_with_blue_button();
        let o = ocr_words(&[("下一步", 0.50, 0.60)]);
        let hit = in_match_advance(Some(&o), Some((&f, 1280, 720))).expect("应命中");
        assert_eq!(hit.hold_ms, 400, "词表命中优先，节奏 400ms");
    }

    #[test]
    fn in_match_advance_falls_back_to_pixels_on_a_graphic_page() {
        let f = frame_with_blue_button();
        let o = OcrResult::empty();
        let hit = in_match_advance(Some(&o), Some((&f, 1280, 720))).expect("纯图形页应走像素");
        assert_eq!(hit.hold_ms, 350);
    }
}
