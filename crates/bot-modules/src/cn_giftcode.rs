//! 国服「礼包码」自动兑换状态机（`cngiftcode`）。
//!
//! ## 页面流程（全流程鼠标操作 + 弹窗手柄 Y 粘贴）
//!
//! ```text
//!   主界面（非推荐页签） → 点击顶栏「推荐」(0.275, 0.075)
//!   主界面（推荐页）     → 点击下排「设置」卡片 (0.800, 0.715)
//!   设置页               → 找到「礼包码」直接点击进入；未看到则滚轮下翻（D-pad Down 兜底）
//!   礼包码输入弹窗       → ① 写入系统剪贴板 + 点击输入框聚焦 (0.500, 0.445)
//!                          ② 刷新剪贴板 + 发送手柄 Y 粘贴
//!                          ③ OCR 确认非占位符 → 点击「确认」(0.500, 0.545)
//!   结果弹窗 / 提示      → 记录结果、点击「确定/确认」关闭 → 切换下一个码直至全部完成
//! ```

use bot_core::catalog::ids;
use bot_engine::decide::ActionKind;
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{ModuleConfig, ModuleContext, Scenario, StepOutcome};

const CLICK_HOLD_MS: u32 = 70;

/// 推荐页顶栏「推荐」兜底坐标。
const FALLBACK_TAB_RECOMMEND: (f64, f64) = (0.275, 0.075);
/// 推荐页下排「设置」卡片图标中心兜底坐标。
const FALLBACK_HOME_SETTINGS: (f64, f64) = (0.800, 0.715);
/// 设置页左侧列表滚轮锚点。
const SETTINGS_LIST_SCROLL_XY: (f64, f64) = (0.280, 0.550);
/// 礼包码弹窗输入框中心坐标。
const FALLBACK_INPUT_BOX: (f64, f64) = (0.500, 0.445);
/// 礼包码弹窗「确认」按钮中心坐标。
const FALLBACK_DIALOG_CONFIRM: (f64, f64) = (0.500, 0.545);
/// 结果弹窗「确定/确认」按钮兜底坐标。
const FALLBACK_RESULT_OK: (f64, f64) = (0.500, 0.720);
/// 启动页「开始游戏」兜底坐标。
const FALLBACK_BOOT_START: (f64, f64) = (0.517, 0.808);

/// 单个码粘贴失败时的最大重试次数。
const MAX_PASTE_RETRIES: u32 = 3;
/// 点击确认后在弹窗停留最多等待拍数（超过则认为提示已内联处理，推进下一码）。
const MAX_WAIT_RESULT_TICKS: u32 = 5;

/// 礼包码流程涉及的画面分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcScreen {
    /// 居中浅灰「礼包码」输入弹窗。
    GiftDialog,
    /// 提交后的兑换结果弹窗（成功 / 已使用 / 无效 / 过期）。
    ResultPopup,
    /// 设置页（左侧功能列表）。
    SettingsPage,
    /// 主界面「推荐」页签（含下排活动中心/球队阵容/设置等大图标）。
    HomeRecommend,
    /// 主界面其它页签（比赛/俱乐部/签约/商店）。
    HomeOtherTab,
    /// 启动页「开始游戏」。
    BootStart,
    /// 过场/加载/未知页面。
    Unknown,
}

/// 单个礼包码的兑换结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedeemStatus {
    Success,
    AlreadyUsed,
    Invalid,
    Submitted,
}

impl RedeemStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Success => "兑换成功",
            Self::AlreadyUsed => "已使用/已领取",
            Self::Invalid => "无效或已过期",
            Self::Submitted => "已提交",
        }
    }

    /// 是否应记入本机「已领」集合（成功或明确提示已领取/已使用）。
    pub fn should_mark_redeemed(self) -> bool {
        matches!(self, Self::Success | Self::AlreadyUsed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogPhase {
    PrepareClipboard,
    PressY,
    VerifyAndConfirm,
    WaitResult { ticks: u32 },
}

/// 判定当前 OCR 画面类别。
pub fn classify(ocr: &OcrResult) -> GcScreen {
    if is_gift_dialog(ocr) {
        return GcScreen::GiftDialog;
    }
    if is_result_popup(ocr) {
        return GcScreen::ResultPopup;
    }
    if is_settings_page(ocr) {
        return GcScreen::SettingsPage;
    }
    if is_home_top_bar(ocr) {
        if is_home_recommend_row(ocr) {
            return GcScreen::HomeRecommend;
        }
        return GcScreen::HomeOtherTab;
    }
    if ocr.joined_contains("开始游戏") || ocr.joined_contains("開始遊戲") {
        return GcScreen::BootStart;
    }
    GcScreen::Unknown
}

fn is_gift_dialog(ocr: &OcrResult) -> bool {
    if ocr.joined_contains("请输入正确的礼包码") || ocr.joined_contains("請輸入正確的禮包碼") {
        return true;
    }
    let has_title = ocr.words.iter().any(|w| {
        let cy = w.center_y();
        let t = w.norm();
        (0.20..=0.35).contains(&cy) && (0.35..=0.65).contains(&w.x) && t.contains("礼包码")
    });
    if !has_title && !ocr.joined_contains("请使用键盘输入") {
        return false;
    }
    if ocr.joined_contains("请使用键盘输入") || ocr.joined_contains("粘贴") {
        return true;
    }
    let has_confirm = find_word_in_band(ocr, &["确认", "確認"], 0.30..=0.70, 0.46..=0.62).is_some();
    let has_cancel = find_word_in_band(ocr, &["取消"], 0.30..=0.70, 0.58..=0.72).is_some();
    has_confirm && has_cancel
}

fn classify_result_keywords(ocr: &OcrResult) -> Option<RedeemStatus> {
    const SUCCESS_KW: [&str; 6] = [
        "兑换成功",
        "兌換成功",
        "领取成功",
        "領取成功",
        "奖励已发放",
        "已发放至收件箱",
    ];
    if SUCCESS_KW.iter().any(|k| ocr.joined_contains(k)) {
        return Some(RedeemStatus::Success);
    }
    const USED_KW: [&str; 8] = [
        "已使用",
        "已被使用",
        "已领取",
        "已領取",
        "重复使用",
        "重複使用",
        "已兑换",
        "已经兑换",
    ];
    if USED_KW.iter().any(|k| ocr.joined_contains(k)) {
        return Some(RedeemStatus::AlreadyUsed);
    }
    const INVALID_KW: [&str; 11] = [
        "礼包码无效",
        "無效的禮包碼",
        "无效的礼包码",
        "礼包码错误",
        "礼包码不存在",
        "不存在",
        "已过期",
        "已過期",
        "超过有效期",
        "达到上限",
        "兑换失败",
    ];
    if INVALID_KW.iter().any(|k| ocr.joined_contains(k)) {
        return Some(RedeemStatus::Invalid);
    }
    None
}

fn is_result_popup(ocr: &OcrResult) -> bool {
    classify_result_keywords(ocr).is_some()
}

fn is_settings_page(ocr: &OcrResult) -> bool {
    const LIST_KW: [&str; 8] = [
        "玩家个性化编辑",
        "精彩回放",
        "玩家信息",
        "游戏设置",
        "网络检测",
        "输入礼包码以领取奖励",
        "操作方式和各种模式玩法",
        "管理账号和帮助",
    ];
    let hits = LIST_KW
        .iter()
        .filter(|k| ocr.joined_contains(k))
        .count();
    if hits >= 2 {
        return true;
    }
    let has_header = ocr.words.iter().any(|w| {
        w.x < 0.28 && w.center_y() < 0.22 && (w.norm().contains("设置") || w.norm().contains("設置"))
    });
    has_header && hits >= 1
}

fn is_home_top_bar(ocr: &OcrResult) -> bool {
    if bot_vision::has_top_tabs(ocr) {
        return true;
    }
    let mut tabs = 0;
    for kw in ["推荐", "比赛", "俱乐部", "签约", "商店"] {
        if ocr
            .words
            .iter()
            .any(|w| w.center_y() < 0.20 && w.norm().contains(kw))
        {
            tabs += 1;
        }
    }
    tabs >= 3
}

fn is_home_recommend_row(ocr: &OcrResult) -> bool {
    const ROW_KW: [&str; 5] = ["活动中心", "球队阵容", "我的球队", "我的战队", "退出游戏"];
    if ROW_KW.iter().any(|k| ocr.joined_contains(k)) {
        return true;
    }
    ocr.words
        .iter()
        .any(|w| w.center_y() > 0.65 && (w.norm().contains("设置") || w.norm().contains("設置")))
}

fn find_word_in_band(
    ocr: &OcrResult,
    keywords: &[&str],
    x_range: std::ops::RangeInclusive<f64>,
    y_range: std::ops::RangeInclusive<f64>,
) -> Option<(f64, f64)> {
    for w in &ocr.words {
        let cy = w.center_y();
        if !x_range.contains(&w.x) || !y_range.contains(&cy) {
            continue;
        }
        let t = w.norm();
        if keywords.iter().any(|k| t.contains(k)) {
            return Some((w.x, cy));
        }
    }
    None
}

fn input_box_is_placeholder(ocr: &OcrResult) -> bool {
    ocr.words.iter().any(|w| {
        let cy = w.center_y();
        (0.37..=0.51).contains(&cy)
            && (0.24..=0.76).contains(&w.x)
            && (w.norm().contains("请使用键盘") || w.norm().contains("键盘输入"))
    })
}

/// 国服礼包码自动兑换状态机。
pub struct CnGiftCode {
    codes: Vec<String>,
    current_idx: usize,
    dialog_phase: DialogPhase,
    paste_retries: u32,
    scroll_attempts: u32,
    results: Vec<(String, RedeemStatus)>,
    pending: Vec<SideEffect>,
    done: bool,
    empty_warned: bool,
}

impl Default for CnGiftCode {
    fn default() -> Self {
        Self::new()
    }
}

impl CnGiftCode {
    pub fn new() -> Self {
        Self {
            codes: Vec::new(),
            current_idx: 0,
            dialog_phase: DialogPhase::PrepareClipboard,
            paste_retries: 0,
            scroll_attempts: 0,
            results: Vec::new(),
            pending: Vec::new(),
            done: false,
            empty_warned: false,
        }
    }

    fn log(&mut self, level: &'static str, text: impl Into<String>) {
        self.pending.push(SideEffect::Log {
            level,
            text: text.into(),
        });
    }

    fn click(&mut self, x: f64, y: f64) {
        self.pending.push(SideEffect::Click {
            x,
            y,
            hold_ms: CLICK_HOLD_MS,
            foreground: false,
        });
    }

    fn record_current(&mut self, status: RedeemStatus) {
        if self.current_idx >= self.codes.len() {
            return;
        }
        let code = self.codes[self.current_idx].clone();
        let idx_display = self.current_idx + 1;
        let total = self.codes.len();
        self.results.push((code.clone(), status));
        let mark = if status.should_mark_redeemed() {
            "MARK_REDEEMED"
        } else {
            "KEEP_UNREDEEMED"
        };
        self.log(
            if status == RedeemStatus::Invalid {
                "Warn"
            } else {
                "Success"
            },
            format!(
                "国服礼包码：[{idx_display}/{total}] {code} → {} [GIFT_CODE_DONE:{code}:{mark}]",
                status.label()
            ),
        );
        self.current_idx += 1;
        self.dialog_phase = DialogPhase::PrepareClipboard;
        self.paste_retries = 0;
    }

    fn summary(&self) -> String {
        let mut ok = 0usize;
        let mut used = 0usize;
        let mut invalid = 0usize;
        let mut submitted = 0usize;
        for (_, st) in &self.results {
            match st {
                RedeemStatus::Success => ok += 1,
                RedeemStatus::AlreadyUsed => used += 1,
                RedeemStatus::Invalid => invalid += 1,
                RedeemStatus::Submitted => submitted += 1,
            }
        }
        format!(
            "礼包码兑换完成（共 {} 个：成功 {}，已使用 {}，无效 {}，已提交 {}）",
            self.results.len(),
            ok,
            used,
            invalid,
            submitted
        )
    }
}

impl Scenario for CnGiftCode {
    fn id(&self) -> &'static str {
        ids::CN_GIFT_CODE
    }

    fn in_match(&self) -> bool {
        false
    }

    fn apply_config(&mut self, cfg: &ModuleConfig) {
        let mut seen = std::collections::HashSet::new();
        self.codes.clear();
        for raw in &cfg.gift_codes {
            let c = raw.trim();
            if c.is_empty() {
                continue;
            }
            if seen.insert(c.to_ascii_uppercase()) {
                self.codes.push(c.to_string());
            }
        }
        self.current_idx = 0;
        self.dialog_phase = DialogPhase::PrepareClipboard;
        self.paste_retries = 0;
        self.scroll_attempts = 0;
        self.results.clear();
        self.done = false;
        self.empty_warned = false;
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.done {
            return StepOutcome::Done(self.summary());
        }
        if self.codes.is_empty() {
            if !self.empty_warned {
                self.empty_warned = true;
                self.log(
                    "Warn",
                    "国服礼包码：未勾选任何礼包码，请先在礼包码库中勾选需要兑换的礼包码",
                );
            }
            self.done = true;
            return StepOutcome::Done("未选择任何礼包码".to_string());
        }

        let screen = classify(ctx.ocr);

        match screen {
            GcScreen::ResultPopup => {
                let status = classify_result_keywords(ctx.ocr).unwrap_or(RedeemStatus::Submitted);
                if self.current_idx < self.codes.len()
                    && matches!(
                        self.dialog_phase,
                        DialogPhase::WaitResult { .. } | DialogPhase::VerifyAndConfirm
                    )
                {
                    self.record_current(status);
                }
                let (x, y) = find_word_in_band(
                    ctx.ocr,
                    &["确定", "確定", "确认", "確認", "OK", "关闭", "關閉"],
                    0.25..=0.75,
                    0.50..=0.92,
                )
                .unwrap_or(FALLBACK_RESULT_OK);
                self.click(x, y);
                StepOutcome::Wait
            }

            GcScreen::GiftDialog => {
                self.scroll_attempts = 0;
                if self.current_idx >= self.codes.len() {
                    self.done = true;
                    let summary = self.summary();
                    self.log("Success", summary.clone());
                    return StepOutcome::Done(summary);
                }
                let code = self.codes[self.current_idx].clone();
                let idx_display = self.current_idx + 1;
                let total = self.codes.len();

                match self.dialog_phase {
                    DialogPhase::PrepareClipboard => {
                        self.pending.push(SideEffect::SetClipboard(code.clone()));
                        self.click(FALLBACK_INPUT_BOX.0, FALLBACK_INPUT_BOX.1);
                        self.log(
                            "Info",
                            format!("国服礼包码：[{idx_display}/{total}] 写入剪贴板并聚焦输入框 → {code}"),
                        );
                        self.dialog_phase = DialogPhase::PressY;
                        StepOutcome::Wait
                    }
                    DialogPhase::PressY => {
                        // 再次写入剪贴板避免期间被外部覆盖；SetClipboard 不与手柄 Y 冲突。
                        self.pending.push(SideEffect::SetClipboard(code.clone()));
                        self.log(
                            "Info",
                            format!("国服礼包码：[{idx_display}/{total}] 按手柄 Y 粘贴 {code}"),
                        );
                        self.dialog_phase = DialogPhase::VerifyAndConfirm;
                        StepOutcome::Act(ActionKind::Y)
                    }
                    DialogPhase::VerifyAndConfirm => {
                        if input_box_is_placeholder(ctx.ocr) && self.paste_retries < MAX_PASTE_RETRIES
                        {
                            self.paste_retries += 1;
                            self.log(
                                "Warn",
                                format!(
                                    "国服礼包码：输入框仍为占位提示，重试 Y 粘贴（{}/{}）",
                                    self.paste_retries, MAX_PASTE_RETRIES
                                ),
                            );
                            self.dialog_phase = DialogPhase::PressY;
                            return StepOutcome::Wait;
                        }
                        let (cx, cy) = find_word_in_band(
                            ctx.ocr,
                            &["确认", "確認"],
                            0.35..=0.65,
                            0.48..=0.62,
                        )
                        .unwrap_or(FALLBACK_DIALOG_CONFIRM);
                        self.click(cx, cy);
                        self.log(
                            "Info",
                            format!("国服礼包码：[{idx_display}/{total}] 点击确认提交 {code}"),
                        );
                        self.dialog_phase = DialogPhase::WaitResult { ticks: 0 };
                        StepOutcome::Wait
                    }
                    DialogPhase::WaitResult { ticks } => {
                        if let Some(status) = classify_result_keywords(ctx.ocr) {
                            self.record_current(status);
                            if self.current_idx >= self.codes.len() {
                                self.done = true;
                                let summary = self.summary();
                                self.log("Success", summary.clone());
                                return StepOutcome::Done(summary);
                            }
                            return StepOutcome::Wait;
                        }
                        if ticks + 1 >= MAX_WAIT_RESULT_TICKS {
                            self.record_current(RedeemStatus::Submitted);
                            if self.current_idx >= self.codes.len() {
                                self.done = true;
                                let summary = self.summary();
                                self.log("Success", summary.clone());
                                return StepOutcome::Done(summary);
                            }
                            return StepOutcome::Wait;
                        }
                        self.dialog_phase = DialogPhase::WaitResult { ticks: ticks + 1 };
                        StepOutcome::Wait
                    }
                }
            }

            GcScreen::SettingsPage => {
                // 若刚提交完礼包码后弹窗自动退回设置页，视为该码已提交并推进。
                if matches!(self.dialog_phase, DialogPhase::WaitResult { .. })
                    && self.current_idx < self.codes.len()
                {
                    self.record_current(RedeemStatus::Submitted);
                }
                if self.current_idx >= self.codes.len() {
                    self.done = true;
                    let summary = self.summary();
                    self.log("Success", summary.clone());
                    return StepOutcome::Done(summary);
                }

                // 优先直接定位「礼包码」或副标题「输入礼包码以领取奖励」并点击。
                if let Some((gx, gy)) = find_word_in_band(
                    ctx.ocr,
                    &["礼包码", "禮包碼", "输入礼包码"],
                    0.08..=0.52,
                    0.16..=0.86,
                ) {
                    self.scroll_attempts = 0;
                    let click_x = gx.clamp(0.16, 0.40);
                    self.click(click_x, gy);
                    self.log(
                        "Info",
                        format!("国服礼包码：设置页点击「礼包码」({click_x:.3},{gy:.3})"),
                    );
                    return StepOutcome::Wait;
                }

                // 没看到礼包码入口则下翻列表（先滚轮，连续未翻出则辅以手柄 Down）。
                self.scroll_attempts += 1;
                if self.scroll_attempts <= 3 || self.scroll_attempts % 2 == 1 {
                    self.pending.push(SideEffect::Scroll {
                        x: SETTINGS_LIST_SCROLL_XY.0,
                        y: SETTINGS_LIST_SCROLL_XY.1,
                        delta: -3,
                    });
                    self.log(
                        "Info",
                        format!("国服礼包码：设置页未见「礼包码」，向下滚动列表（第 {} 次）", self.scroll_attempts),
                    );
                    StepOutcome::Wait
                } else {
                    self.log(
                        "Info",
                        format!("国服礼包码：设置页手柄下翻寻找「礼包码」（第 {} 次）", self.scroll_attempts),
                    );
                    StepOutcome::Act(ActionKind::Down)
                }
            }

            GcScreen::HomeRecommend => {
                if self.current_idx >= self.codes.len() {
                    self.done = true;
                    let summary = self.summary();
                    self.log("Success", summary.clone());
                    return StepOutcome::Done(summary);
                }
                let (sx, sy) = if let Some((wx, wy)) =
                    find_word_in_band(ctx.ocr, &["设置", "設置"], 0.55..=0.95, 0.65..=0.92)
                {
                    // 「设置」文字在卡片正下方（y≈0.835），往上偏移落在大图标按钮中心（y≈0.715）。
                    (wx, (wy - 0.12).clamp(0.65, 0.78))
                } else {
                    FALLBACK_HOME_SETTINGS
                };
                self.click(sx, sy);
                self.log(
                    "Info",
                    format!("国服礼包码：推荐页点击下排「设置」({sx:.3},{sy:.3})"),
                );
                StepOutcome::Wait
            }

            GcScreen::HomeOtherTab => {
                let (rx, ry) = find_word_in_band(ctx.ocr, &["推荐", "推薦"], 0.15..=0.45, 0.02..=0.18)
                    .unwrap_or(FALLBACK_TAB_RECOMMEND);
                self.click(rx, ry);
                self.log(
                    "Info",
                    format!("国服礼包码：主界面切回「推荐」页签 ({rx:.3},{ry:.3})"),
                );
                StepOutcome::Wait
            }

            GcScreen::BootStart => {
                let (bx, by) =
                    find_word_in_band(ctx.ocr, &["开始游戏", "開始遊戲"], 0.30..=0.70, 0.65..=0.92)
                        .unwrap_or(FALLBACK_BOOT_START);
                self.click(bx, by);
                self.log("Info", "国服礼包码：启动页点击「开始游戏」");
                StepOutcome::Wait
            }

            GcScreen::Unknown => StepOutcome::Wait,
        }
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.pending)
    }

    fn reset(&mut self) {
        self.current_idx = 0;
        self.dialog_phase = DialogPhase::PrepareClipboard;
        self.paste_retries = 0;
        self.scroll_attempts = 0;
        self.results.clear();
        self.pending.clear();
        self.done = false;
        self.empty_warned = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_engine::decide::Screen;
    use bot_vision::OcrWord;

    fn ocr_words(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.08, 0.04))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    fn make_ctx<'a>(ocr: &'a OcrResult) -> ModuleContext<'a> {
        ModuleContext {
            screen: Screen::Unknown,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[],
            config: ModuleConfig::default(),
        }
    }

    #[test]
    fn empty_codes_stops_immediately() {
        let mut s = CnGiftCode::new();
        s.apply_config(&ModuleConfig::default());
        let ocr = OcrResult::empty();
        let out = s.step(&make_ctx(&ocr));
        assert!(matches!(out, StepOutcome::Done(_)));
    }

    #[test]
    fn full_happy_path_from_recommend_to_redeem_done() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EFB2026".to_string()];
        s.apply_config(&cfg);

        // 1. 推荐页：点击下排设置图标
        let home = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("活动中心", 0.095, 0.835),
            ("设置", 0.800, 0.835),
        ]);
        assert_eq!(classify(&home), GcScreen::HomeRecommend);
        assert_eq!(s.step(&make_ctx(&home)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { x, y, .. } if (*x - 0.800).abs() < 0.02 && *y < 0.78)));

        // 2. 设置页（未见礼包码）→ 滚轮下翻
        let settings_top = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("玩家个性化编辑", 0.220, 0.238),
            ("精彩回放", 0.220, 0.350),
            ("玩家信息", 0.220, 0.460),
        ]);
        assert_eq!(classify(&settings_top), GcScreen::SettingsPage);
        assert_eq!(s.step(&make_ctx(&settings_top)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Scroll { delta, .. } if *delta < 0)));

        // 3. 设置页（见到礼包码）→ 点击进入
        let settings_gift = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("游戏设置", 0.220, 0.460),
            ("网络检测", 0.220, 0.570),
            ("礼包码", 0.220, 0.680),
            ("输入礼包码以领取奖励", 0.250, 0.710),
        ]);
        assert_eq!(s.step(&make_ctx(&settings_gift)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.680).abs() < 0.02)));

        // 4. 礼包码弹窗：第一拍写剪贴板 + 点输入框
        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        assert_eq!(classify(&dialog_empty), GcScreen::GiftDialog);
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::SetClipboard(t) if t == "EFB2026")));
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { .. })));

        // 5. 第二拍：发送手柄 Y 粘贴
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::SetClipboard(t) if t == "EFB2026")));

        // 6. 第三拍：输入框已变为 EFB2026 → 点击确认
        let dialog_filled = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("EFB2026", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
        ]);
        assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.545).abs() < 0.02)));

        // 7. 结果弹窗：兑换成功 → 点确定关闭
        let result_ok = ocr_words(&[("兑换成功，奖励已发放至收件箱", 0.500, 0.450), ("确定", 0.500, 0.720)]);
        assert_eq!(classify(&result_ok), GcScreen::ResultPopup);
        assert_eq!(s.step(&make_ctx(&result_ok)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { .. })));

        // 8. 回到设置页且无剩余码 → Done
        let out = s.step(&make_ctx(&settings_gift));
        assert!(matches!(out, StepOutcome::Done(msg) if msg.contains("成功 1")));
    }
}
