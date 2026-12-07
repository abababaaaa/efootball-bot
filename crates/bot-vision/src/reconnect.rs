//! 掉线重连弹窗的识别与处置。对应 C# `PopupBrain` 的重连段（`IsReconnectDialog` /
//! `DecideReconnect` / `ReconnectWatch`）。
//!
//! # 为什么必须在引擎层拦
//!
//! 正式版注释原文：「掉线重连弹窗（系统级）：与服务器通讯中断时游戏自己弹出，盖在任何界面上
//! （实机 2026-11-20 11:10：天梯巅峰赛跑到一半弹出『要重新连接吗？』和『和 实况足球 进行
//! 通讯时发生未知错误』/ 上＝取消（默认焦点）、下＝重试）。场景层对此页只有『Unknown → 盲按』，
//! 而盲按 A 正好落在『取消』上 = 放弃重连，游戏随后退回标题/黑屏，挂机整夜空转。统一在引擎层
//! 拦截：向下挪一格到『重试』再 A，场内场外、所有模块都逃不掉。识别不到就不碰（绝不盲按）。」
//!
//! # 三档判定（为什么版式证据不能单帧作数）
//!
//! 「文字证据（弹窗带里的标题整词 + 『重试』整词）一票通过；只有版式证据要连成两轮才动手；
//! 没证据就什么都不做。2026-11-20 15:23 实机：天梯活动页被老版『四周暗 + 中央亮』判成掉线
//! 弹窗，于是每 6 秒『下 + A』在活页面上乱点 —— 单帧版式证据从此一律不按键。」
//!
//! # 文字证据为什么必须限定「弹窗纵带里的整词」
//!
//! 同一轮误判的根因：「老的文字证据用的是『整屏拼接文本里的子串』——满屏噪声词很容易凑出
//! 『重新』+『连接』，再撞上一个含『重试』的碎词就成立。现在改为：必须是**落在弹窗纵带里的
//! 整词**。」

use crate::dialog_panel::{accent_share, is_dialog_panel_on_black};
use crate::ocr_result::{OcrResult, OcrWord};

/// 重连弹窗标题词素（含换皮写法，「重新连接/重新连线」）。
pub const TITLE_WORDS: [&str; 2] = ["重新连接", "重新连线"];
/// 重连弹窗里唯一该按的键（推进键 = 重新连上服务器）。
pub const RETRY_WORD: &str = "重试";
/// 取消/放弃键。
pub const CANCEL_WORD: &str = "取消";

/// 焦点键的青蓝填充占比下限（实机焦点键 RGB(33,150,243)，未聚焦是纯白，只能靠色相区分）。
pub const FOCUSED_ACCENT_SHARE: f64 = 0.35;

/// 弹窗文字所在的纵向带（弹窗盖黑整屏后只剩中央这几行字）。
pub const DIALOG_WORD_MIN_Y: f64 = 0.20;
pub const DIALOG_WORD_MAX_Y: f64 = 0.85;
/// 弹窗文字的横向带（面板居中；贴边的页眉/页脚词不算）。
pub const DIALOG_WORD_MIN_X: f64 = 0.18;
pub const DIALOG_WORD_MAX_X: f64 = 0.82;
/// 标题词长度上限（「要重新连接吗」7 字；整行页眉拼出来的是几十字，不是标题）。
pub const TITLE_MAX_CHARS: usize = 12;
/// 标题与「重试」之间的最大纵向距离（一枚弹窗的标题/按钮不会跨越半屏）。
pub const TITLE_RETRY_MAX_GAP: f64 = 0.45;

/// 版式兜底的 OCR 词数上限：掉线弹窗盖黑整屏后只剩自己那几行字（标题 + 正文 + 两枚键，
/// 实测最多五六个词）；读出一大把词说明画面还完整 —— 此时版式再像也不认。
pub const STRUCTURAL_MAX_OCR_WORDS: usize = 6;

/// 只有版式证据（读不出字）时，要连续几轮都成立才动手：加载/过场页会闪出同样的版式。
pub const STRUCTURAL_CONFIRM_ROUNDS: u32 = 2;

/// 别的弹窗的动作词（掉线弹窗只有「取消/返回/重试」，不含这些）。
pub const FOREIGN_DIALOG_WORDS: [&str; 16] = [
    "单场", "连续比赛", "确定", "确认", "进入", "继续", "开始", "下一步", "退出", "结束",
    "领取", "获得", "购买", "关闭", "重来", "重新开始",
];
/// 别的弹窗的标题语义（掉线弹窗标题只有「重新连接/重新连线」）。
pub const FOREIGN_DIALOG_TITLES: [&str; 8] = [
    "选择", "是否", "提示", "奖励", "失败", "成功", "注意", "请稍候",
];

/// 这一轮该按什么（与 C# `PopupAction` 同语义，但只保留重连用到的三种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectAction {
    /// 焦点已在「重试」→ 直接按 A。
    PressConfirm,
    /// 上×1 挪到「重试」再按 A。
    UpThenConfirm,
    /// 下×1 挪到「重试」再按 A。
    DownThenConfirm,
}

impl ReconnectAction {
    /// 挪动方向（`None` 表示不用挪，直接 A）。
    pub fn direction(self) -> Option<bool> {
        match self {
            ReconnectAction::PressConfirm => None,
            ReconnectAction::UpThenConfirm => Some(true),
            ReconnectAction::DownThenConfirm => Some(false),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReconnectAction::PressConfirm => "直接 A",
            ReconnectAction::UpThenConfirm => "上×1 → A",
            ReconnectAction::DownThenConfirm => "下×1 → A",
        }
    }
}

/// 这一帧的判定档位（`None` = 不是掉线弹窗；`Pending` = 只有版式证据；`Act` = 动手）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectVerdict {
    None,
    Pending,
    Act,
}

/// 词块是否落在弹窗的文字带里（贴边的页眉/页脚、角落提示一律不算）。
pub fn in_dialog_band(w: &OcrWord) -> bool {
    w.center_y() >= DIALOG_WORD_MIN_Y
        && w.center_y() <= DIALOG_WORD_MAX_Y
        && w.x >= DIALOG_WORD_MIN_X
        && w.x <= DIALOG_WORD_MAX_X
}

/// 按钮词芯：去掉词尾数字残留（OCR 常把图标读进词尾，如「OK7」「确定2」）。
fn core(text: &str) -> String {
    let mut s = text.to_string();
    while let Some(ch) = s.chars().last() {
        if ch.is_ascii_digit() || ('０'..='９').contains(&ch) {
            s.pop();
        } else {
            break;
        }
    }
    s
}

/// 是不是重连弹窗自己的标题词（换皮标题「是否重新连接？」也在这里被认出来）。
fn is_own_title(text: &str) -> bool {
    if TITLE_WORDS.iter().any(|k| text.contains(k)) {
        return true;
    }
    text.contains("重新") && (text.contains("连接") || text.contains("连线"))
}

/// 弹窗纵带里字高最大的、满足断言的那一枚词。
fn tallest_in_band<F>(ocr: &OcrResult, pred: F) -> Option<OcrWord>
where
    F: Fn(&str) -> bool,
{
    ocr.merged_words()
        .into_iter()
        .filter(|w| in_dialog_band(w))
        .filter(|w| pred(w.norm().norm()))
        .fold(None, |best: Option<OcrWord>, w| match best {
            Some(b) if b.h >= w.h => Some(b),
            _ => Some(w),
        })
}

/// 标题词（含换皮写法）。
pub fn find_title_word(ocr: &OcrResult) -> Option<OcrWord> {
    tallest_in_band(ocr, |t| {
        !t.is_empty() && t.chars().count() <= TITLE_MAX_CHARS && is_own_title(t)
    })
}

/// 「重试」按钮整词。
pub fn find_retry_word(ocr: &OcrResult) -> Option<OcrWord> {
    tallest_in_band(ocr, |t| core(t) == RETRY_WORD)
}

/// 「取消」按钮整词。
pub fn find_cancel_word(ocr: &OcrResult) -> Option<OcrWord> {
    tallest_in_band(ocr, |t| core(t) == CANCEL_WORD)
}

/// 弹窗带里读到了别的弹窗的字（「请选择参赛模式 / 单场比赛 / 连续比赛 …」）。
///
/// 这一屏的版式和掉线弹窗几乎一模一样：暗背景 + 居中浅灰面板 + 底下填充青蓝的高亮键。
/// 单看像素分不出来，但字说得清清楚楚 —— 所以只要读到别的弹窗的动作词或标题语义，
/// 就一律不认（交给场景层按自己的弹窗处理）。
pub fn looks_like_other_dialog(ocr: &OcrResult) -> bool {
    for w in ocr.merged_words() {
        if !in_dialog_band(&w) {
            continue;
        }
        let t = w.norm();
        let t = t.norm();
        let n = t.chars().count();
        if n == 0 || n > TITLE_MAX_CHARS {
            continue;
        }
        if t.contains(RETRY_WORD) || is_own_title(t) {
            continue;
        }
        if FOREIGN_DIALOG_WORDS.iter().any(|k| t.contains(k)) {
            return true;
        }
        if FOREIGN_DIALOG_TITLES.iter().any(|k| t.contains(k)) {
            return true;
        }
    }
    false
}

/// 是不是掉线重连弹窗，以及这次是靠**画面文字**认出来的（`true`）还是靠**版式**兜底（`false`）。
pub fn is_reconnect_dialog(ocr: Option<&OcrResult>, frame: Option<(&[u8], u32, u32)>) -> (bool, bool) {
    if let Some(ocr) = ocr {
        let title = find_title_word(ocr);
        let retry = if title.is_some() {
            find_retry_word(ocr)
        } else {
            None
        };
        if let (Some(t), Some(r)) = (title.as_ref(), retry.as_ref()) {
            if (t.center_y() - r.center_y()).abs() <= TITLE_RETRY_MAX_GAP {
                return (true, true);
            }
        }
        // 读到了别的弹窗的字：这是场景层该处理的弹窗，不是掉线弹窗 —— 版式再像也不认。
        if looks_like_other_dialog(ocr) {
            return (false, false);
        }
        // 满屏字却没读出「标题 + 重试」：画面还完整，不是盖黑整屏的系统弹窗。
        if ocr.words.len() > STRUCTURAL_MAX_OCR_WORDS {
            return (false, false);
        }
    }
    match frame {
        Some((bgra, w, h)) => (is_dialog_panel_on_black(bgra, w, h), false),
        None => (false, false),
    }
}

/// 重连弹窗这一轮按什么：焦点已在「重试」→ 直接 A；焦点在「取消」/判不出 → 向下挪一格再 A；
/// 「重试」在上方（换皮版式）→ 向上挪一格。**绝不返回「直接 A 在未知焦点上」**。
pub fn decide_reconnect(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> (ReconnectAction, String) {
    // 只认弹窗带里的整词：老代码用「任意位置的子串都算」，活动页/加载页的碎词也能当「重试」，
    // 2026-11-20 15:23 就是这么在活页面上乱按的。
    let retry = ocr.and_then(find_retry_word);
    let cancel = ocr.and_then(find_cancel_word);
    let Some(retry) = retry else {
        return (
            ReconnectAction::DownThenConfirm,
            "没读到「重试」按钮：按默认焦点在「取消」处理 → 下移一格再 A".to_string(),
        );
    };
    if let (Some((bgra, w, h)), Some(cancel)) = (frame, cancel.as_ref()) {
        let retry_lit =
            accent_share(bgra, w, h, (retry.x, retry.y, retry.w, retry.h)) >= FOCUSED_ACCENT_SHARE;
        let cancel_lit =
            accent_share(bgra, w, h, (cancel.x, cancel.y, cancel.w, cancel.h)) >= FOCUSED_ACCENT_SHARE;
        if retry_lit && !cancel_lit {
            return (ReconnectAction::PressConfirm, "焦点已在「重试」→ 直接 A".to_string());
        }
        let retry_below = retry.center_y() > cancel.center_y();
        let note = format!(
            "{}，「重试」在{}方 → 挪一格再 A",
            if cancel_lit { "焦点在「取消」" } else { "焦点读不出" },
            if retry_below { "下" } else { "上" }
        );
        return (
            if retry_below {
                ReconnectAction::DownThenConfirm
            } else {
                ReconnectAction::UpThenConfirm
            },
            note,
        );
    }
    (
        ReconnectAction::DownThenConfirm,
        "缺像素帧/「取消」没读到：焦点不可判定，按默认焦点（取消）处理 → 下移一格再 A".to_string(),
    )
}

/// 三档判定器：文字证据一票通过；只有版式证据要连成两轮；没证据什么都不做。
#[derive(Debug, Default, Clone)]
pub struct ReconnectWatch {
    structural_hits: u32,
}

impl ReconnectWatch {
    pub fn new() -> Self {
        Self { structural_hits: 0 }
    }

    pub fn structural_hits(&self) -> u32 {
        self.structural_hits
    }

    pub fn reset(&mut self) {
        self.structural_hits = 0;
    }

    /// 观察一帧。
    pub fn observe(
        &mut self,
        ocr: Option<&OcrResult>,
        frame: Option<(&[u8], u32, u32)>,
    ) -> ReconnectVerdict {
        let (hit, text_evidence) = is_reconnect_dialog(ocr, frame);
        if !hit {
            self.structural_hits = 0;
            return ReconnectVerdict::None;
        }
        if text_evidence {
            self.structural_hits = 0;
            return ReconnectVerdict::Act;
        }
        self.structural_hits = self.structural_hits.saturating_add(1);
        if self.structural_hits >= STRUCTURAL_CONFIRM_ROUNDS {
            ReconnectVerdict::Act
        } else {
            ReconnectVerdict::Pending
        }
    }
}

/// 一次性判定 + 动作（无状态便捷入口，供不需要三档确认的场景使用）。
/// 一次完整的重连识别结论。
///
/// 比 [`probe`] 多带回 `text_evidence`：引擎侧的三档确认（文字一票通过 / 只有版式
/// 证据要连两轮）需要它，否则上层只能再调一次 [`is_reconnect_dialog`] 重算一遍，
/// 两趟扫描之间画面可能已经变了，结论会自相矛盾。
#[derive(Debug, Clone, PartialEq)]
pub struct ReconnectHit {
    /// 是否有文字证据（弹窗带里的标题整词 + 「重试」整词）。
    pub text_evidence: bool,
    /// 该怎么按。
    pub action: ReconnectAction,
    /// 决策理由（给日志用）。
    pub note: String,
}

/// 一次扫描给出「是否掉线弹窗 + 该怎么按」的完整结论。
pub fn probe_hit(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<ReconnectHit> {
    let (hit, text_evidence) = is_reconnect_dialog(ocr, frame);
    if !hit {
        return None;
    }
    let (action, note) = decide_reconnect(ocr, frame);
    Some(ReconnectHit {
        text_evidence,
        action,
        note,
    })
}

pub fn probe(
    ocr: Option<&OcrResult>,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<(ReconnectAction, String)> {
    let (hit, _) = is_reconnect_dialog(ocr, frame);
    if hit {
        Some(decide_reconnect(ocr, frame))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.12, 0.03)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words,
            ..Default::default()
        }
    }

    /// 实机 2026-11-20 11:10 的那一屏。
    fn reconnect_screen() -> OcrResult {
        ocr(vec![
            word("要重新连接吗", 0.50, 0.35),
            word("和实况足球进行通讯时发生未知错误", 0.50, 0.45),
            word("取消", 0.50, 0.60),
            word("重试", 0.50, 0.70),
        ])
    }

    #[test]
    fn title_and_retry_words_are_found_inside_the_dialog_band() {
        let r = reconnect_screen();
        assert!(find_title_word(&r).is_some());
        assert!(find_retry_word(&r).is_some());
        assert!(find_cancel_word(&r).is_some());
    }

    #[test]
    fn words_outside_the_band_are_ignored() {
        // 「重试」贴在屏幕最底部（y 0.95）= 页脚提示，不是弹窗按钮
        let r = ocr(vec![word("重试", 0.50, 0.95)]);
        assert!(find_retry_word(&r).is_none());
    }

    #[test]
    fn text_evidence_needs_both_title_and_retry() {
        let (hit, text) = is_reconnect_dialog(Some(&reconnect_screen()), None);
        assert!(hit);
        assert!(text, "标题 + 重试都在 → 必须算文字证据");

        let only_title = ocr(vec![word("要重新连接吗", 0.50, 0.35)]);
        let (hit, text) = is_reconnect_dialog(Some(&only_title), None);
        assert!(!hit);
        assert!(!text);
    }

    #[test]
    fn foreign_dialog_words_veto_the_geometric_evidence() {
        // 2026-11-20 16:04 教练天梯赛「请选择参赛模式 / 单场比赛 / 连续比赛 / 取消」
        let r = ocr(vec![
            word("请选择参赛模式", 0.50, 0.30),
            word("单场比赛", 0.50, 0.45),
            word("连续比赛", 0.50, 0.55),
            word("取消", 0.50, 0.70),
        ]);
        assert!(looks_like_other_dialog(&r));
        let (hit, _) = is_reconnect_dialog(Some(&r), None);
        assert!(!hit, "读到别的弹窗的字就一律不认");
    }

    #[test]
    fn a_full_page_of_text_is_never_a_system_dialog() {
        let mut words = Vec::new();
        for i in 0..12 {
            words.push(word(&format!("活动第{i}条"), 0.5, 0.30 + 0.04 * i as f64));
        }
        let r = ocr(words);
        let (hit, _) = is_reconnect_dialog(Some(&r), None);
        assert!(!hit);
    }

    #[test]
    fn focus_on_cancel_moves_down_then_confirms() {
        // 取消在上（默认焦点）、重试在下；无帧 → 判不出焦点 → 仍按「默认焦点在取消」处理
        let (action, note) = decide_reconnect(Some(&reconnect_screen()), None);
        assert_eq!(action, ReconnectAction::DownThenConfirm);
        assert!(note.contains("下移一格"));
    }

    #[test]
    fn retry_above_cancel_moves_up_instead() {
        let r = ocr(vec![
            word("要重新连接吗", 0.50, 0.30),
            word("重试", 0.50, 0.55),
            word("取消", 0.50, 0.70),
        ]);
        // 必须有像素帧才会走到「按上下关系挪」那一档 —— 缺帧时 C# 一律按默认焦点（取消）
        // 处理，返 DownThenConfirm（见 `missing_retry_word_still_never_presses_a_blindly`）。
        // 这里两枚按钮都不是青蓝焦点（全黑背景）→ 焦点读不出 → 用纵向关系判方向。
        let (action, note) = decide_reconnect(Some(&r), Some(black_with_panel()));
        assert_eq!(action, ReconnectAction::UpThenConfirm);
        assert!(note.contains("上方"));
    }

    #[test]
    fn missing_retry_word_still_never_presses_a_blindly() {
        let r = ocr(vec![word("要重新连接吗", 0.50, 0.35), word("取消", 0.50, 0.60)]);
        let (action, note) = decide_reconnect(Some(&r), None);
        assert_eq!(action, ReconnectAction::DownThenConfirm);
        assert!(note.contains("没读到「重试」"));
    }

    #[test]
    fn structural_evidence_needs_two_rounds_before_acting() {
        let f = black_with_panel();
        let mut watch = ReconnectWatch::new();
        assert_eq!(watch.observe(None, Some(f)), ReconnectVerdict::Pending);
        assert_eq!(watch.observe(None, Some(f)), ReconnectVerdict::Act);
        assert_eq!(watch.structural_hits(), STRUCTURAL_CONFIRM_ROUNDS);
    }

    #[test]
    fn a_single_structural_frame_never_presses_a_key() {
        let f = black_with_panel();
        let mut watch = ReconnectWatch::new();
        assert_eq!(watch.observe(None, Some(f)), ReconnectVerdict::Pending);
        // 下一帧画面变了（不再像弹窗）→ 计数清零
        assert_eq!(watch.observe(None, None), ReconnectVerdict::None);
        assert_eq!(watch.structural_hits(), 0);
    }

    #[test]
    fn text_evidence_acts_on_the_first_frame_and_clears_the_streak() {
        let f = black_with_panel();
        let mut watch = ReconnectWatch::new();
        assert_eq!(watch.observe(None, Some(f)), ReconnectVerdict::Pending);
        let r = reconnect_screen();
        assert_eq!(watch.observe(Some(&r), Some(f)), ReconnectVerdict::Act);
        assert_eq!(watch.structural_hits(), 0);
    }

    #[test]
    fn retry_digit_suffix_is_stripped_before_matching() {
        // OCR 常把图标读进词尾：「重试7」
        let r = ocr(vec![word("要重新连接吗", 0.50, 0.30), word("重试7", 0.50, 0.70)]);
        assert!(find_retry_word(&r).is_some());
    }

    fn black_with_panel() -> (&'static [u8], u32, u32) {
        // 1280×720 全黑 + 居中浅灰面板（与 dialog_panel 的单测同版式）
        const W: u32 = 1280;
        const H: u32 = 720;
        let buf: &'static mut [u8] = Box::leak(vec![0u8; (W * H * 4) as usize].into_boxed_slice());
        for y in (0.19 * H as f64) as u32..(0.81 * H as f64) as u32 {
            for x in (0.21 * W as f64) as u32..(0.79 * W as f64) as u32 {
                let i = ((y * W + x) * 4) as usize;
                buf[i] = 232;
                buf[i + 1] = 232;
                buf[i + 2] = 232;
                buf[i + 3] = 255;
            }
        }
        (buf, W, H)
    }
}
