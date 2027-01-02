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
/// 设置页左侧列表滚轮锚点。
const SETTINGS_LIST_SCROLL_XY: (f64, f64) = (0.280, 0.550);
/// 礼包码弹窗底部「粘贴」按钮中心坐标（`[Y] 粘贴`）。
const FALLBACK_DIALOG_PASTE: (f64, f64) = (0.500, 0.734);
/// 礼包码弹窗「确认」按钮中心坐标。
const FALLBACK_DIALOG_CONFIRM: (f64, f64) = (0.500, 0.545);
/// 礼包码弹窗「取消」按钮中心坐标。
const FALLBACK_DIALOG_CANCEL: (f64, f64) = (0.500, 0.646);
/// 结果弹窗（如「礼包码使用成功」）居中蓝色「确认」按钮兜底坐标。
const FALLBACK_RESULT_OK: (f64, f64) = (0.500, 0.595);
/// 启动页「开始游戏」兜底坐标。
const FALLBACK_BOOT_START: (f64, f64) = (0.517, 0.808);

/// 单个码粘贴失败时的最大重试次数。
const MAX_PASTE_RETRIES: u32 = 3;
/// 点击确认后在弹窗停留最多等待拍数（超过则认为浮动错误提示已消失且未弹出成功窗口，按无效跳过并点取消）。
const MAX_WAIT_RESULT_TICKS: u32 = 5;
/// 关闭礼包码弹窗或结果弹窗的最大重试次数。
const MAX_CLOSE_DIALOG_RETRIES: u32 = 4;
/// 推荐页下排查找「设置」卡片的最大手柄步数（前 2 步 Down 落底排 + 最多 8 步 Right）。
const MAX_HOME_NAV_STEPS: u32 = 10;
/// 已滚到底排最右端（看到「退出游戏」）却未读出「设置」时，最多原地纯 OCR 复查拍数。
const MAX_QUIT_EDGE_WAITS: u32 = 2;

/// 居中「退出实况足球在线？」弹窗蓝色「取消」按钮兜底坐标。
const FALLBACK_EXIT_CANCEL: (f64, f64) = (0.500, 0.646);
/// 推荐页点击「设置」或取消退出弹窗后的冷却拍数（防止过渡动画期间重复点击）。
const HOME_CLICK_COOLDOWN_TICKS: u32 = 2;
/// 推荐页「设置」卡片连续两帧坐标稳定阈值（过滤横向滚动动画中的漂移坐标）。
const SETTINGS_STABLE_EPS: f64 = 0.025;
/// 推荐页「设置」坐标持续抖动时的最大等待拍数（防止无限等待）。
const MAX_SETTINGS_SETTLE_WAITS: u32 = 8;
/// 居中「退出实况足球在线？」弹窗蓝色「取消」按钮最大重试次数。
const MAX_EXIT_CANCEL_RETRIES: u32 = 4;

/// 礼包码流程涉及的画面分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcScreen {
    /// 居中浅灰「礼包码」输入弹窗。
    GiftDialog,
    /// 提交后的兑换结果弹窗（成功 / 已使用 / 无效 / 过期）。
    ResultPopup,
    /// 误触「退出游戏」弹出的确认框（「退出实况足球在线？」）。
    ExitConfirm,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum DialogPhase {
    PrepareClipboard,
    PressY,
    VerifyAndConfirm { waited: u32 },
    WaitResult { ticks: u32 },
    /// 已判定当前码结果，正在关闭弹窗（成功弹窗点「确认」/ 错误或超时留在输入弹窗点「取消」），
    /// 待确认退回 `SettingsPage` 后再统一调用 `record_current` 推进下一码。
    CloseDialog {
        status: RedeemStatus,
        from_timeout: bool,
        retries: u32,
    },
}

/// 判定当前 OCR 画面类别。
pub fn classify(ocr: &OcrResult) -> GcScreen {
    if is_gift_dialog(ocr) {
        return GcScreen::GiftDialog;
    }
    if is_result_popup(ocr) {
        return GcScreen::ResultPopup;
    }
    if is_exit_confirm(ocr) {
        return GcScreen::ExitConfirm;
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
    if ocr.joined_contains_any(&["开始游戏", "開始遊戲"]) {
        return GcScreen::BootStart;
    }
    GcScreen::Unknown
}

fn is_gift_dialog(ocr: &OcrResult) -> bool {
    if ocr.joined_contains_any(&["请输入正确的礼包码", "請輸入正確的禮包碼"]) {
        return true;
    }
    let has_cancel = find_word_in_band(ocr, &["取消"], 0.30..=0.70, 0.58..=0.72).is_some();
    let has_paste = find_word_in_band(ocr, &["粘贴", "粘貼", "贴上", "貼上"], 0.30..=0.70, 0.68..=0.80).is_some();
    // 即使中部出现灰色浮动错误提示条遮住输入框和「确认」，下方「取消 + 粘贴」结构仍稳定存在。
    if has_cancel && has_paste {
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
    if ocr.joined_contains_any(&["请使用键盘输入", "粘贴"]) {
        return true;
    }
    let has_confirm = find_word_in_band(ocr, &["确认", "確認"], 0.30..=0.70, 0.46..=0.62).is_some();
    has_confirm && has_cancel
}

fn classify_result_with_reason(ocr: &OcrResult) -> Option<(RedeemStatus, String)> {
    const SUCCESS_KW: [&str; 12] = [
        "礼包码使用成功",
        "禮包碼使用成功",
        "使用成功",
        "兑换成功",
        "兌換成功",
        "领取成功",
        "領取成功",
        "请前往收件箱",
        "請前往收件箱",
        "收件箱收取",
        "奖励已发放",
        "已发放至收件箱",
    ];
    if let Some(reason) = find_matching_snippet(ocr, &SUCCESS_KW) {
        return Some((RedeemStatus::Success, reason));
    }
    const USED_KW: [&str; 19] = [
        "已使用",
        "已被使用",
        "已经使用",
        "使用过",
        "已领取",
        "已領取",
        "已经领取",
        "您已领取",
        "领取过",
        "重复使用",
        "重複使用",
        "重复领取",
        "重复兑换",
        "不可重复",
        "无法重复",
        "已兑换",
        "已经兑换",
        "兑换过",
        "仅限使用一次",
    ];
    if let Some(reason) = find_matching_snippet(ocr, &USED_KW) {
        return Some((RedeemStatus::AlreadyUsed, reason));
    }
    const INVALID_KW: [&str; 18] = [
        "礼包码不存在",
        "禮包碼不存在",
        "礼包码无效",
        "無效的禮包碼",
        "无效的礼包码",
        "礼包码错误",
        "礼包码已过期",
        "礼包码已失效",
        "请重新输入",
        "請重新輸入",
        "不存在",
        "已过期",
        "已過期",
        "已失效",
        "超过有效期",
        "未生效",
        "达到上限",
        "兑换失败",
    ];
    if let Some(reason) = find_matching_snippet(ocr, &INVALID_KW) {
        return Some((RedeemStatus::Invalid, reason));
    }
    None
}

fn find_matching_snippet(ocr: &OcrResult, keywords: &[&str]) -> Option<String> {
    for kw in keywords {
        if ocr.joined_contains(kw) {
            if let Some(w) = ocr.words.iter().find(|w| w.norm().contains(kw)) {
                return Some(w.text.trim().to_string());
            }
            return Some((*kw).to_string());
        }
    }
    None
}

#[cfg(test)]
fn classify_result_keywords(ocr: &OcrResult) -> Option<RedeemStatus> {
    classify_result_with_reason(ocr).map(|(st, _)| st)
}

fn is_result_popup(ocr: &OcrResult) -> bool {
    if is_home_top_bar(ocr) {
        return false;
    }
    let Some((status, _)) = classify_result_with_reason(ocr) else {
        return false;
    };
    let has_confirm_btn = find_word_in_band(
        ocr,
        &["确认", "確認", "确定", "確定", "OK", "关闭", "關閉"],
        0.25..=0.75,
        0.50..=0.92,
    )
    .is_some();
    if has_confirm_btn {
        return true;
    }
    // 兜底：实机成功弹窗若「确认」按钮偶发漏字，仍凭强特征标题/副标题识别。
    status == RedeemStatus::Success
        && (ocr.joined_contains_any(&[
            "礼包码使用成功", "禮包碼使用成功", "请前往收件箱",
            "請前往收件箱",
        ]))
}

fn is_exit_confirm(ocr: &OcrResult) -> bool {
    if ocr.joined_contains_any(&["退出实况足球在线", "退出實況足球在線"]) {
        return true;
    }
    let has_prompt = ocr.joined_contains_any(&["想继续游玩", "想繼續遊玩"]);
    let has_center_cancel =
        find_word_in_band(ocr, &["取消"], 0.35..=0.65, 0.56..=0.72).is_some();
    has_prompt && has_center_cancel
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
    if ocr.joined_contains_any(&ROW_KW) {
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

fn find_home_quit_card_x(ocr: &OcrResult) -> Option<f64> {
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.74..=0.92).contains(&cy) || !(0.40..=0.98).contains(&w.x) {
            continue;
        }
        let t = w.norm();
        if t.contains("退出游戏") || t.contains("退出遊戲") {
            return Some(w.x);
        }
    }
    None
}

/// 在推荐页底排卡片标签带中精准定位「设置」图标中心坐标。
///
/// 安全约束：
/// - 仅匹配底排标签带 `y ∈ [0.74, 0.92]`、`x ∈ [0.12, 0.88]`（避开右侧半截露边）；
/// - 必须完整包含「设置 / 設置」，拒收含「退出」或过宽（`w > 0.16`）的合并识别框；
/// - 若同屏出现「退出游戏」，要求「设置」中心严格位于其左侧至少 `0.08`，杜绝误点退出游戏。
fn find_home_settings_card(ocr: &OcrResult) -> Option<(f64, f64)> {
    let quit_x = find_home_quit_card_x(ocr);
    for w in &ocr.words {
        let cy = w.center_y();
        if !(0.74..=0.92).contains(&cy) || !(0.12..=0.88).contains(&w.x) || w.w > 0.16 {
            continue;
        }
        let t = w.norm();
        if t.contains("退出") {
            continue;
        }
        if t.contains("设置") || t.contains("設置") {
            if let Some(qx) = quit_x {
                if w.x + 0.08 >= qx {
                    continue;
                }
            }
            // 「设置」文字在卡片正下方（y≈0.835），往上偏移落在大图标按钮中心（y≈0.715）。
            return Some((w.x, (cy - 0.12).clamp(0.66, 0.78)));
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
    home_nav_steps: u32,
    home_quit_edge_waits: u32,
    last_settings_xy: Option<(f64, f64)>,
    settings_settle_waits: u32,
    exit_cancel_retries: u32,
    home_click_cooldown: u32,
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
            home_nav_steps: 0,
            home_quit_edge_waits: 0,
            last_settings_xy: None,
            settings_settle_waits: 0,
            exit_cancel_retries: 0,
            home_click_cooldown: 0,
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

    fn click_foreground(&mut self, x: f64, y: f64) {
        self.pending.push(SideEffect::Click {
            x,
            y,
            hold_ms: 0,
            foreground: true,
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
        self.home_nav_steps = 0;
        self.home_quit_edge_waits = 0;
        self.last_settings_xy = None;
        self.settings_settle_waits = 0;
        self.exit_cancel_retries = 0;
        self.home_click_cooldown = 0;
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
                    "国服礼包码：没有待兑换的礼包码（未勾选，或所选礼包码均已使用并自动跳过）",
                );
            }
            self.done = true;
            return StepOutcome::Done("未选择任何礼包码".to_string());
        }

        let screen = classify(ctx.ocr);

        match screen {
            GcScreen::ExitConfirm => {
                self.last_settings_xy = None;
                self.settings_settle_waits = 0;
                self.home_nav_steps = 0;
                self.home_quit_edge_waits = 0;
                if self.home_click_cooldown > 0 {
                    self.home_click_cooldown -= 1;
                    return StepOutcome::Wait;
                }
                if self.exit_cancel_retries >= MAX_EXIT_CANCEL_RETRIES {
                    let msg = "关闭「退出实况足球在线？」确认弹窗失败（多次点击取消未生效），已停止".to_string();
                    self.log("Error", msg.clone());
                    return StepOutcome::Error(msg);
                }
                self.exit_cancel_retries += 1;
                self.home_click_cooldown = HOME_CLICK_COOLDOWN_TICKS;
                let (cx, cy) =
                    find_word_in_band(ctx.ocr, &["取消"], 0.35..=0.65, 0.56..=0.72)
                        .unwrap_or(FALLBACK_EXIT_CANCEL);
                self.click(cx, cy);
                self.log(
                    "Warn",
                    format!(
                        "国服礼包码：检测到「退出实况足球在线？」确认弹窗，点击「取消」({cx:.3},{cy:.3})返回主菜单"
                    ),
                );
                StepOutcome::Wait
            }

            GcScreen::ResultPopup => {
                let (detected_status, reason) = classify_result_with_reason(ctx.ocr)
                    .map(|(st, r)| (st, Some(r)))
                    .unwrap_or((RedeemStatus::Submitted, None));

                match self.dialog_phase.clone() {
                    DialogPhase::WaitResult { .. } | DialogPhase::VerifyAndConfirm { .. } => {
                        if let Some(ref r) = reason {
                            if self.current_idx < self.codes.len() {
                                let code = &self.codes[self.current_idx];
                                let idx_display = self.current_idx + 1;
                                let total = self.codes.len();
                                self.log(
                                    if detected_status == RedeemStatus::Invalid {
                                        "Warn"
                                    } else {
                                        "Success"
                                    },
                                    format!(
                                        "国服礼包码：[{idx_display}/{total}] {code} 弹窗提示「{r}」，点击确认关闭"
                                    ),
                                );
                            }
                        }
                        self.dialog_phase = DialogPhase::CloseDialog {
                            status: detected_status,
                            from_timeout: false,
                            retries: 1,
                        };
                    }
                    DialogPhase::CloseDialog {
                        status: prev_status,
                        from_timeout,
                        retries,
                    } => {
                        // 若此前超时推断为 Invalid 但延迟弹出了真实成功/已使用弹窗，允许纠正，
                        // 避免已使用码被错误保留为 KEEP_UNREDEEMED。
                        let final_status = if from_timeout
                            && matches!(
                                detected_status,
                                RedeemStatus::Success | RedeemStatus::AlreadyUsed
                            ) {
                            detected_status
                        } else {
                            prev_status
                        };
                        if retries >= MAX_CLOSE_DIALOG_RETRIES {
                            if self.current_idx < self.codes.len() {
                                self.record_current(final_status);
                            }
                            let msg = "关闭礼包码结果弹窗失败（多次点击确认未生效），已停止".to_string();
                            self.log("Error", msg.clone());
                            return StepOutcome::Error(msg);
                        }
                        self.dialog_phase = DialogPhase::CloseDialog {
                            status: final_status,
                            from_timeout: false,
                            retries: retries + 1,
                        };
                    }
                    _ => {}
                }

                let (x, y) = find_word_in_band(
                    ctx.ocr,
                    &["确认", "確認", "确定", "確定", "OK", "关闭", "關閉"],
                    0.25..=0.75,
                    0.50..=0.92,
                )
                .unwrap_or(FALLBACK_RESULT_OK);
                self.click(x, y);
                StepOutcome::Wait
            }

            GcScreen::GiftDialog => {
                self.scroll_attempts = 0;
                self.home_nav_steps = 0;
                self.home_quit_edge_waits = 0;
                self.last_settings_xy = None;
                self.settings_settle_waits = 0;
                self.exit_cancel_retries = 0;
                self.home_click_cooldown = 0;
                if self.current_idx >= self.codes.len() {
                    self.done = true;
                    let summary = self.summary();
                    self.log("Success", summary.clone());
                    return StepOutcome::Done(summary);
                }
                let code = self.codes[self.current_idx].clone();
                let idx_display = self.current_idx + 1;
                let total = self.codes.len();

                match self.dialog_phase.clone() {
                    DialogPhase::PrepareClipboard => {
                        // 只写入系统剪贴板，绝不后台点击文本输入框：
                        // 在非前台/透明穿透停靠状态下点击 UE Slate 文本输入框会激活 Windows TSF/IME
                        // (`textinputframework.dll`)，实机触发 0xc000041d 导致游戏闪退。
                        self.pending.push(SideEffect::SetClipboard(code.clone()));
                        self.log(
                            "Info",
                            format!("国服礼包码：[{idx_display}/{total}] 已复制礼包码到剪贴板 → {code}"),
                        );
                        self.dialog_phase = DialogPhase::PressY;
                        StepOutcome::Wait
                    }
                    DialogPhase::PressY => {
                        // 再次写入剪贴板避免期间被外部覆盖。
                        // 4 轮策略：第 0 轮手柄 Y（无焦点打扰）→ 第 1 轮后台点击「[Y] 粘贴」
                        // → 第 2 轮前台真点击「[Y] 粘贴」（实机录像验证不点输入框直接可粘贴）
                        // → 第 3 轮手柄 Y（借助前台激活焦点）。
                        self.pending.push(SideEffect::SetClipboard(code.clone()));
                        self.dialog_phase = DialogPhase::VerifyAndConfirm { waited: 0 };
                        match self.paste_retries {
                            0 | 3 => {
                                self.log(
                                    "Info",
                                    format!("国服礼包码：[{idx_display}/{total}] 按手柄 Y 粘贴 {code}"),
                                );
                                StepOutcome::Act(ActionKind::Y)
                            }
                            _ => {
                                let (px, py) = find_word_in_band(
                                    ctx.ocr,
                                    &["粘贴", "粘貼", "贴上", "貼上"],
                                    0.35..=0.65,
                                    0.68..=0.80,
                                )
                                .unwrap_or(FALLBACK_DIALOG_PASTE);
                                // OCR「粘贴」字样偏右，左移 0.012 落在「[Y] 粘贴」整块视觉中心。
                                let click_x = (px - 0.012).clamp(0.475, 0.515);
                                let use_fg = self.paste_retries == 2;
                                if use_fg {
                                    self.click_foreground(click_x, py);
                                } else {
                                    self.click(click_x, py);
                                }
                                self.log(
                                    "Info",
                                    format!(
                                        "国服礼包码：[{idx_display}/{total}] {}弹窗底部「粘贴」({click_x:.3},{py:.3}) → {code}",
                                        if use_fg { "前台点击" } else { "后台点击" }
                                    ),
                                );
                                StepOutcome::Wait
                            }
                        }
                    }
                    DialogPhase::VerifyAndConfirm { waited } => {
                        if input_box_is_placeholder(ctx.ocr) {
                            // 实机 264ms 即复检可能赶在 UE Slate 渲染粘贴结果之前，先等待 1 拍复核。
                            if waited == 0 {
                                self.dialog_phase = DialogPhase::VerifyAndConfirm { waited: 1 };
                                return StepOutcome::Wait;
                            }
                            if self.paste_retries < MAX_PASTE_RETRIES {
                                self.paste_retries += 1;
                                self.log(
                                    "Warn",
                                    format!(
                                        "国服礼包码：输入框仍为占位提示，切换粘贴方式重试（{}/{}）",
                                        self.paste_retries, MAX_PASTE_RETRIES
                                    ),
                                );
                                self.dialog_phase = DialogPhase::PressY;
                                return StepOutcome::Wait;
                            }
                            let msg = format!(
                                "礼包码 {code} 粘贴失败（手柄 Y、后台及前台点击「粘贴」均未填入输入框），已停止以免空提交"
                            );
                            self.log("Error", msg.clone());
                            return StepOutcome::Error(msg);
                        }
                        // 防止 OCR 偶发漏字把空框误判成非占位：要求输入框区域确有内容文字。
                        let has_input_text = ctx.ocr.words.iter().any(|w| {
                            let cy = w.center_y();
                            (0.37..=0.51).contains(&cy)
                                && (0.24..=0.76).contains(&w.x)
                                && !w.norm().is_empty()
                        });
                        if !has_input_text {
                            if waited == 0 {
                                self.dialog_phase = DialogPhase::VerifyAndConfirm { waited: 1 };
                                return StepOutcome::Wait;
                            }
                            if self.paste_retries < MAX_PASTE_RETRIES {
                                self.paste_retries += 1;
                                self.log(
                                    "Warn",
                                    format!(
                                        "国服礼包码：未识别到输入框内容，切换粘贴方式重试（{}/{}）",
                                        self.paste_retries, MAX_PASTE_RETRIES
                                    ),
                                );
                                self.dialog_phase = DialogPhase::PressY;
                                return StepOutcome::Wait;
                            }
                            let msg = format!(
                                "礼包码 {code} 粘贴后未识别到有效输入内容，已停止以免空提交"
                            );
                            self.log("Error", msg.clone());
                            return StepOutcome::Error(msg);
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
                        if let Some((status, reason)) = classify_result_with_reason(ctx.ocr) {
                            let (cx, cy) = find_word_in_band(
                                ctx.ocr,
                                &["取消"],
                                0.30..=0.70,
                                0.58..=0.72,
                            )
                            .unwrap_or(FALLBACK_DIALOG_CANCEL);
                            self.click(cx, cy);
                            self.log(
                                if status == RedeemStatus::Invalid {
                                    "Warn"
                                } else {
                                    "Info"
                                },
                                format!(
                                    "国服礼包码：[{idx_display}/{total}] {code} 提示「{reason}」，点击取消关闭弹窗并跳过"
                                ),
                            );
                            self.dialog_phase = DialogPhase::CloseDialog {
                                status,
                                from_timeout: false,
                                retries: 1,
                            };
                            return StepOutcome::Wait;
                        }
                        if ticks + 1 >= MAX_WAIT_RESULT_TICKS {
                            // 实机中无效/过期礼包码只闪现 1~2 秒浮动提示后消失，画面留在输入弹窗且旧码未清空。
                            // 若超时仍留在输入弹窗且未弹出「礼包码使用成功」，按无效跳过并点击「取消」重置弹窗。
                            let (cx, cy) = find_word_in_band(
                                ctx.ocr,
                                &["取消"],
                                0.30..=0.70,
                                0.58..=0.72,
                            )
                            .unwrap_or(FALLBACK_DIALOG_CANCEL);
                            self.click(cx, cy);
                            self.log(
                                "Warn",
                                format!(
                                    "国服礼包码：[{idx_display}/{total}] {code} 提交后未弹出使用成功窗口（可能无效/过期，浮动提示已消失），点击取消关闭弹窗并跳过"
                                ),
                            );
                            self.dialog_phase = DialogPhase::CloseDialog {
                                status: RedeemStatus::Invalid,
                                from_timeout: true,
                                retries: 1,
                            };
                            return StepOutcome::Wait;
                        }
                        self.dialog_phase = DialogPhase::WaitResult { ticks: ticks + 1 };
                        StepOutcome::Wait
                    }
                    DialogPhase::CloseDialog {
                        status,
                        from_timeout,
                        retries,
                    } => {
                        let (next_status, next_from_timeout) = if from_timeout {
                            if let Some((detected, reason)) = classify_result_with_reason(ctx.ocr) {
                                self.log(
                                    if detected == RedeemStatus::Invalid {
                                        "Warn"
                                    } else {
                                        "Info"
                                    },
                                    format!(
                                        "国服礼包码：[{idx_display}/{total}] {code} 补捕获提示「{reason}」"
                                    ),
                                );
                                (detected, false)
                            } else {
                                (status, from_timeout)
                            }
                        } else {
                            (status, from_timeout)
                        };

                        if retries >= MAX_CLOSE_DIALOG_RETRIES {
                            self.record_current(next_status);
                            let msg = format!(
                                "关闭礼包码弹窗失败（{code} 已按「{}」跳过，但多次点击取消未生效），已停止",
                                next_status.label()
                            );
                            self.log("Error", msg.clone());
                            return StepOutcome::Error(msg);
                        }

                        let next_retries = retries + 1;
                        self.dialog_phase = DialogPhase::CloseDialog {
                            status: next_status,
                            from_timeout: next_from_timeout,
                            retries: next_retries,
                        };
                        // 优先鼠标点击「取消」；第 3 次重试若仍被遮挡/未响应，辅以一次手柄 B 退出弹窗。
                        if next_retries == 3 {
                            self.log(
                                "Info",
                                format!(
                                    "国服礼包码：[{idx_display}/{total}] 弹窗仍未关闭，按手柄 B 重试关闭（{next_retries}/{MAX_CLOSE_DIALOG_RETRIES}）"
                                ),
                            );
                            StepOutcome::Act(ActionKind::Back)
                        } else {
                            let (cx, cy) = find_word_in_band(
                                ctx.ocr,
                                &["取消"],
                                0.30..=0.70,
                                0.58..=0.72,
                            )
                            .unwrap_or(FALLBACK_DIALOG_CANCEL);
                            self.click(cx, cy);
                            self.log(
                                "Info",
                                format!(
                                    "国服礼包码：[{idx_display}/{total}] 重试点击「取消」关闭弹窗（{next_retries}/{MAX_CLOSE_DIALOG_RETRIES}）"
                                ),
                            );
                            StepOutcome::Wait
                        }
                    }
                }
            }

            GcScreen::SettingsPage => {
                self.home_nav_steps = 0;
                self.home_quit_edge_waits = 0;
                self.last_settings_xy = None;
                self.home_click_cooldown = 0;
                // 弹窗已确认关闭退回设置页：在此统一结算当前码并推进索引，
                // 确保上一码的输入框已彻底清空，且最后一码不会在弹窗未关闭前提前结束。
                match self.dialog_phase.clone() {
                    DialogPhase::CloseDialog { status, .. } if self.current_idx < self.codes.len() => {
                        self.record_current(status);
                    }
                    DialogPhase::WaitResult { .. } if self.current_idx < self.codes.len() => {
                        self.record_current(RedeemStatus::Submitted);
                    }
                    _ => {}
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
                if self.home_click_cooldown > 0 {
                    self.home_click_cooldown -= 1;
                    return StepOutcome::Wait;
                }
                self.exit_cancel_retries = 0;
                // 优先判定：若底排「设置」卡片已完整可见（如 21:9 宽屏或已滚动到位），
                // 必须连续两帧坐标差 <= SETTINGS_STABLE_EPS 确认滚动动画停稳后再点击，
                // 杜绝在横向滚动途中误点随后滑入该位置的「退出游戏」。
                if let Some((sx, sy)) = find_home_settings_card(ctx.ocr) {
                    self.home_quit_edge_waits = 0;
                    if let Some((px, py)) = self.last_settings_xy {
                        if (sx - px).abs() <= SETTINGS_STABLE_EPS
                            && (sy - py).abs() <= SETTINGS_STABLE_EPS
                        {
                            self.last_settings_xy = None;
                            self.settings_settle_waits = 0;
                            self.home_nav_steps = 0;
                            self.home_click_cooldown = HOME_CLICK_COOLDOWN_TICKS;
                            self.click(sx, sy);
                            self.log(
                                "Info",
                                format!("国服礼包码：推荐页已确认「设置」卡片稳定，点击 ({sx:.3},{sy:.3})"),
                            );
                            return StepOutcome::Wait;
                        }
                    }
                    self.settings_settle_waits += 1;
                    if self.settings_settle_waits >= MAX_SETTINGS_SETTLE_WAITS {
                        self.last_settings_xy = None;
                        self.settings_settle_waits = 0;
                        let msg = "推荐页「设置」卡片位置持续变化未能稳定，为防误触已停止".to_string();
                        self.log("Error", msg.clone());
                        return StepOutcome::Error(msg);
                    }
                    self.last_settings_xy = Some((sx, sy));
                    self.log(
                        "Info",
                        format!("国服礼包码：推荐页检测到「设置」({sx:.3},{sy:.3})，等待滚动停稳后再点击"),
                    );
                    return StepOutcome::Wait;
                }
                self.last_settings_xy = None;
                self.settings_settle_waits = 0;

                // 安全红线：已看到底排最右端的「退出游戏」却未识别到「设置」，
                // 说明已到列表右边界，停止继续右移（防焦点停在退出游戏），仅原地复查 OCR。
                if find_home_quit_card_x(ctx.ocr).is_some() {
                    if self.home_quit_edge_waits < MAX_QUIT_EDGE_WAITS {
                        self.home_quit_edge_waits += 1;
                        self.log(
                            "Warn",
                            format!(
                                "国服礼包码：推荐页已见「退出游戏」但未读出「设置」，原地复查（{}/{}）",
                                self.home_quit_edge_waits, MAX_QUIT_EDGE_WAITS
                            ),
                        );
                        return StepOutcome::Wait;
                    }
                    let msg = "推荐页已滚到最右端（见「退出游戏」）仍未识别到「设置」卡片，为防误触已停止".to_string();
                    self.log("Error", msg.clone());
                    return StepOutcome::Error(msg);
                }
                self.home_quit_edge_waits = 0;

                if self.home_nav_steps >= MAX_HOME_NAV_STEPS {
                    let msg = format!(
                        "推荐页已尝试滚动 {} 次仍未找到「设置」卡片，请手动进入「设置 → 礼包码」后再启动",
                        self.home_nav_steps
                    );
                    self.log("Error", msg.clone());
                    return StepOutcome::Error(msg);
                }

                self.home_nav_steps += 1;
                // 前 2 步先发 Down（兼容初始焦点在顶栏「推荐」→ 中间 Banner → 底排卡片行），
                // 随后逐拍发 Right 将右侧「设置」卡片滚入画面；全程禁止在底排按 A。
                if self.home_nav_steps <= 2 {
                    self.log(
                        "Info",
                        format!(
                            "国服礼包码：推荐页未见完整「设置」卡片，手柄下移落到底排（第 {} 步）",
                            self.home_nav_steps
                        ),
                    );
                    StepOutcome::Act(ActionKind::Down)
                } else {
                    self.log(
                        "Info",
                        format!(
                            "国服礼包码：推荐页未见完整「设置」卡片，手柄右移滚出「设置」（第 {} 步）",
                            self.home_nav_steps
                        ),
                    );
                    StepOutcome::Act(ActionKind::Right)
                }
            }

            GcScreen::HomeOtherTab => {
                self.home_nav_steps = 0;
                self.home_quit_edge_waits = 0;
                self.last_settings_xy = None;
                self.home_click_cooldown = 0;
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

            GcScreen::Unknown => {
                // 浮动提示偶发遮住弹窗关键文字导致 classify 落到 Unknown 时，
                // 在等待/关闭结果阶段仍继续检测结果文案，避免漏抓 1~2 秒的「已使用」提示。
                match self.dialog_phase.clone() {
                    DialogPhase::WaitResult { ticks } => {
                        if let Some((status, reason)) = classify_result_with_reason(ctx.ocr) {
                            self.log(
                                if status == RedeemStatus::Invalid {
                                    "Warn"
                                } else {
                                    "Info"
                                },
                                format!("国服礼包码：捕获结果提示「{reason}」，等待返回设置页/弹窗"),
                            );
                            self.dialog_phase = DialogPhase::CloseDialog {
                                status,
                                from_timeout: false,
                                retries: 1,
                            };
                        } else if ticks + 1 < MAX_WAIT_RESULT_TICKS {
                            self.dialog_phase = DialogPhase::WaitResult { ticks: ticks + 1 };
                        }
                    }
                    DialogPhase::CloseDialog { from_timeout: true, .. } => {
                        if let Some((detected, reason)) = classify_result_with_reason(ctx.ocr) {
                            self.log(
                                if detected == RedeemStatus::Invalid {
                                    "Warn"
                                } else {
                                    "Info"
                                },
                                format!("国服礼包码：补捕获结果提示「{reason}」"),
                            );
                            self.dialog_phase = DialogPhase::CloseDialog {
                                status: detected,
                                from_timeout: false,
                                retries: 1,
                            };
                        }
                    }
                    _ => {}
                }
                StepOutcome::Wait
            }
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
        self.home_nav_steps = 0;
        self.home_quit_edge_waits = 0;
        self.last_settings_xy = None;
        self.settings_settle_waits = 0;
        self.exit_cancel_retries = 0;
        self.home_click_cooldown = 0;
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
            advance: None, tracked_ui: None, known_points: None,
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

        // 1. 推荐页：首帧检测「设置」等待稳定，次帧确认稳定后点击下排设置图标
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
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })), "首帧应等待稳定");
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

        // 4. 礼包码弹窗：第一拍仅写入剪贴板（禁止点输入框防触发 IME 闪退）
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
        assert!(!eff.iter().any(|e| matches!(e, SideEffect::Click { .. })), "不得点击文本输入框");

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

    #[test]
    fn home_recommend_scrolls_down_then_right_when_settings_offscreen() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["W7B52M31Y0E".to_string()];
        s.apply_config(&cfg);

        // 16:9 默认首页：底排只到「我的战队」，未显示「设置」
        let home_default = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("天梯巅峰赛", 0.145, 0.820),
            ("活动中心", 0.320, 0.820),
            ("球队阵容", 0.495, 0.820),
            ("我的球队", 0.675, 0.820),
            ("我的战队", 0.850, 0.820),
        ]);
        // 前 2 步先 Down 落到底排，绝不盲点固定坐标
        assert_eq!(s.step(&make_ctx(&home_default)), StepOutcome::Act(ActionKind::Down));
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        assert_eq!(s.step(&make_ctx(&home_default)), StepOutcome::Act(ActionKind::Down));
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        // 第 3 步开始 Right 滚出「设置」
        assert_eq!(s.step(&make_ctx(&home_default)), StepOutcome::Act(ActionKind::Right));
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));

        // 滚动后「设置」和「退出游戏」出现 → 首帧等待稳定，连续两帧稳定后精准鼠标点击「设置」，绝不按 A
        let home_scrolled = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("我的球队", 0.320, 0.820),
            ("我的战队", 0.500, 0.820),
            ("设置", 0.680, 0.820),
            ("退出游戏", 0.860, 0.820),
        ]);
        assert_eq!(s.step(&make_ctx(&home_scrolled)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        assert_eq!(s.step(&make_ctx(&home_scrolled)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, .. } if (*x - 0.680).abs() < 0.01 && (*y - 0.700).abs() < 0.02
        )));
    }

    #[test]
    fn home_recommend_stops_safely_if_quit_visible_without_settings() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["W7B52M31Y0E".to_string()];
        s.apply_config(&cfg);

        // 已见「退出游戏」但 OCR 漏读了「设置」：禁止继续 Right，复查 2 拍后安全报错停机
        let home_quit_only = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("我的战队", 0.500, 0.820),
            ("退出游戏", 0.860, 0.820),
        ]);
        assert_eq!(s.step(&make_ctx(&home_quit_only)), StepOutcome::Wait);
        assert_eq!(s.step(&make_ctx(&home_quit_only)), StepOutcome::Wait);
        assert!(matches!(s.step(&make_ctx(&home_quit_only)), StepOutcome::Error(_)));
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
    }

    #[test]
    fn home_recommend_rejects_merged_settings_and_quit_word() {
        let merged = OcrResult {
            words: vec![
                OcrWord::new("设置 退出游戏", 0.770, 0.820, 0.22, 0.04),
            ],
            width: 1280,
            height: 720,
        };
        assert!(find_home_settings_card(&merged).is_none());
    }

    #[test]
    fn gift_dialog_alternates_y_and_click_paste_and_stops_on_exhaustion() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["W7B52M31Y0E".to_string()];
        s.apply_config(&cfg);

        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);

        // 写剪贴板（不点输入框）
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        // 第 0 轮：手柄 Y → 等待 1 拍复核 → 重试 1/3
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        assert!(s.take_effects().is_empty(), "首拍占位仅等待复核，不消耗重试");
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        // 第 1 轮重试：后台点击底部「[Y] 粘贴」视觉中心 (0.498, 0.734)
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: false, .. }
                if (*x - 0.498).abs() < 0.01 && (*y - 0.734).abs() < 0.02
        )));
        // 仍占位 → 等待 1 拍复核 → 重试 2/3
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        // 第 2 轮重试：前台真点击底部「[Y] 粘贴」视觉中心
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: true, .. }
                if (*x - 0.498).abs() < 0.01 && (*y - 0.734).abs() < 0.02
        )));
        // 仍占位 → 等待 1 拍复核 → 重试 3/3 → 手柄 Y
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        // 等待 1 拍复核 → 重试耗尽仍为空 → Error 停止，绝不空提交
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert!(matches!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Error(_)));
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
    }

    #[test]
    fn real_success_modal_clicks_confirm_and_advances_to_next_code() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["2H961T48S0R".to_string(), "51Z7P084J2K".to_string()];
        s.apply_config(&cfg);

        let settings_gift = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("游戏设置", 0.220, 0.460),
            ("礼包码", 0.220, 0.680),
            ("输入礼包码以领取奖励", 0.250, 0.710),
        ]);
        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        let dialog_filled = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("2H961T48S0R", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        // 实机成功弹窗：居中浅灰弹窗 + 蓝色「确认」(y≈0.595)
        let real_success = ocr_words(&[
            ("礼包码使用成功", 0.500, 0.400),
            ("请前往收件箱收取物品", 0.500, 0.490),
            ("确认", 0.500, 0.595),
        ]);

        assert_eq!(classify(&real_success), GcScreen::ResultPopup);
        assert_eq!(classify_result_keywords(&real_success), Some(RedeemStatus::Success));

        // 走完第一码：写剪贴板 → Y 粘贴 → 点确认 → 弹出「礼包码使用成功」
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
        let _ = s.take_effects();

        // 实机成功弹窗 → 点蓝色「确认」(0.500, 0.595)
        assert_eq!(s.step(&make_ctx(&real_success)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.595).abs() < 0.02)));

        // 回到设置页 → 结算第一码为 Success，并自动点击「礼包码」继续第二码
        assert_eq!(s.step(&make_ctx(&settings_gift)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("2H961T48S0R") && text.contains("MARK_REDEEMED"))));
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.680).abs() < 0.02)));
        assert_eq!(s.current_idx, 1);
    }

    #[test]
    fn error_toast_on_gift_dialog_clicks_cancel_skips_and_reopens() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["11".to_string(), "W7B52M31Y0E".to_string()];
        s.apply_config(&cfg);

        let settings_gift = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("游戏设置", 0.220, 0.460),
            ("礼包码", 0.220, 0.680),
            ("输入礼包码以领取奖励", 0.250, 0.710),
        ]);
        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        let dialog_bad = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("11", 0.350, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        // 实机错误浮动条覆盖输入框和确认按钮，下方「取消」「粘贴」仍可见
        let dialog_toast = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("礼包码不存在，请重新输入！", 0.500, 0.500),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        assert_eq!(classify(&dialog_toast), GcScreen::GiftDialog);

        // 输入并提交错误码 11
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_bad)), StepOutcome::Wait);
        let _ = s.take_effects();

        // 捕获浮动错误提示 → 立即点击「取消」(y≈0.646) 并进入 CloseDialog（此时尚不推进索引）
        assert_eq!(s.step(&make_ctx(&dialog_toast)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.646).abs() < 0.02)));
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("礼包码不存在"))));
        assert_eq!(s.current_idx, 0);

        // 假设浮动条消失但首次点击取消被拦住，仍留在弹窗 → 重试点击「取消」而非重新粘贴
        assert_eq!(s.step(&make_ctx(&dialog_bad)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.646).abs() < 0.02)));
        assert!(!eff.iter().any(|e| matches!(e, SideEffect::SetClipboard(_))));

        // 回到设置页 → 结算 11 为 Invalid (KEEP_UNREDEEMED)，并点击「礼包码」重开流程处理第二码
        assert_eq!(s.step(&make_ctx(&settings_gift)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("11") && text.contains("KEEP_UNREDEEMED"))));
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.680).abs() < 0.02)));
        assert_eq!(s.current_idx, 1);
    }

    #[test]
    fn missed_transient_toast_times_out_as_invalid_and_clicks_cancel() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EXPIRED999".to_string()];
        s.apply_config(&cfg);

        let settings_gift = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("游戏设置", 0.220, 0.460),
            ("礼包码", 0.220, 0.680),
            ("输入礼包码以领取奖励", 0.250, 0.710),
        ]);
        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        let dialog_filled = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("EXPIRED999", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);

        // 写剪贴板 → Y 粘贴 → 点确认
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
        let _ = s.take_effects();

        // 浮动提示未抓到，连续停留在输入弹窗 MAX_WAIT_RESULT_TICKS 拍
        for _ in 0..(MAX_WAIT_RESULT_TICKS - 1) {
            assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
            assert!(s.take_effects().is_empty());
        }
        // 第 MAX_WAIT_RESULT_TICKS 拍：按无效跳过并点击「取消」（最后一码在关窗前不得提前 Done）
        assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.646).abs() < 0.02)));

        // 关窗回到设置页 → 结算为「无效 1」（绝非已提交）并 Done
        let out = s.step(&make_ctx(&settings_gift));
        assert!(matches!(out, StepOutcome::Done(msg) if msg.contains("无效 1") && msg.contains("已提交 0")));
    }

    #[test]
    fn late_success_modal_overrides_timeout_invalid() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["SLOWOK123".to_string()];
        s.apply_config(&cfg);

        let settings_gift = ocr_words(&[
            ("设置", 0.115, 0.110),
            ("游戏设置", 0.220, 0.460),
            ("礼包码", 0.220, 0.680),
            ("输入礼包码以领取奖励", 0.250, 0.710),
        ]);
        let dialog_empty = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("请使用键盘输入", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        let dialog_filled = ocr_words(&[
            ("礼包码", 0.500, 0.270),
            ("请输入正确的礼包码", 0.500, 0.340),
            ("SLOWOK123", 0.420, 0.445),
            ("确认", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("粘贴", 0.510, 0.734),
        ]);
        let real_success = ocr_words(&[
            ("礼包码使用成功", 0.500, 0.400),
            ("请前往收件箱收取物品", 0.500, 0.490),
            ("确认", 0.500, 0.595),
        ]);

        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Wait);
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_empty)), StepOutcome::Act(ActionKind::Y));
        let _ = s.take_effects();
        assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
        let _ = s.take_effects();

        // 先超时进入 CloseDialog(Invalid, from_timeout=true)
        for _ in 0..MAX_WAIT_RESULT_TICKS {
            assert_eq!(s.step(&make_ctx(&dialog_filled)), StepOutcome::Wait);
            let _ = s.take_effects();
        }

        // 网络延迟后弹出「礼包码使用成功」→ 纠正为 Success 并点击确认
        assert_eq!(s.step(&make_ctx(&real_success)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(e, SideEffect::Click { y, .. } if (*y - 0.595).abs() < 0.02)));

        // 回到设置页 → 最终统计应为「成功 1」而非「无效 1」
        let out = s.step(&make_ctx(&settings_gift));
        assert!(matches!(out, StepOutcome::Done(msg) if msg.contains("成功 1") && msg.contains("无效 0")));
    }

    #[test]
    fn already_used_takes_priority_over_reenter_prompt() {
        let toast = ocr_words(&[
            ("该礼包码已使用，请重新输入！", 0.500, 0.500),
        ]);
        assert_eq!(classify_result_keywords(&toast), Some(RedeemStatus::AlreadyUsed));
    }

    #[test]
    fn home_recommend_waits_for_settings_stability_during_carousel_slide() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EFB2026".to_string()];
        s.apply_config(&cfg);

        // 复现 2026-12-24 00:09:56 实机日志：动画未停稳时 OCR 在 0.853 读到「设置」
        let sliding = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("设置", 0.853, 0.833),
        ]);
        // 动画停稳后「设置」左移至 0.677，「退出游戏」滑入 0.853
        let settled = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("设置", 0.677, 0.817),
            ("退出游戏", 0.853, 0.833),
        ]);

        // 第 1 帧（0.853）：只记录，绝不点击
        assert_eq!(s.step(&make_ctx(&sliding)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));

        // 第 2 帧（位置漂移到 0.677）：刷新记录，仍不点击
        assert_eq!(s.step(&make_ctx(&settled)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));

        // 第 3 帧（稳定在 0.677）：精准点击「设置」0.677
        assert_eq!(s.step(&make_ctx(&settled)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, .. } if (*x - 0.677).abs() < 0.01 && (*y - 0.697).abs() < 0.02
        )));

        // 点击后冷却 2 拍，即使仍看到旧主页也不得重复点击
        for _ in 0..HOME_CLICK_COOLDOWN_TICKS {
            assert_eq!(s.step(&make_ctx(&settled)), StepOutcome::Wait);
            assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        }
    }

    #[test]
    fn home_recommend_resets_stability_when_settings_disappears() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EFB2026".to_string()];
        s.apply_config(&cfg);

        let with_settings = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("设置", 0.677, 0.817),
            ("退出游戏", 0.853, 0.833),
        ]);
        let without_settings = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("退出游戏", 0.853, 0.833),
        ]);

        // 出现 1 帧 → 消失 1 帧 → 原坐标重新出现：必须重新累计两帧稳定
        assert_eq!(s.step(&make_ctx(&with_settings)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        assert_eq!(s.step(&make_ctx(&without_settings)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        assert_eq!(s.step(&make_ctx(&with_settings)), StepOutcome::Wait);
        assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })), "消失后重现不得立刻点击");
        assert_eq!(s.step(&make_ctx(&with_settings)), StepOutcome::Wait);
        assert!(s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
    }

    #[test]
    fn exit_confirm_popup_clicks_cancel_even_when_settings_visible() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EFB2026".to_string()];
        s.apply_config(&cfg);

        // 实机弹窗背后仍可 OCR 读出顶栏和「设置」
        let exit_modal = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("签约", 0.610, 0.075),
            ("商店", 0.720, 0.075),
            ("退出实况足球在线？", 0.500, 0.350),
            ("想继续游玩的话请选择\"取消\"。", 0.500, 0.440),
            ("退出", 0.500, 0.545),
            ("取消", 0.500, 0.646),
            ("设置", 0.677, 0.817),
            ("退出游戏", 0.853, 0.833),
        ]);

        assert_eq!(classify(&exit_modal), GcScreen::ExitConfirm);
        assert_eq!(s.step(&make_ctx(&exit_modal)), StepOutcome::Wait);
        let eff = s.take_effects();
        assert!(eff.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, .. } if (*x - 0.500).abs() < 0.02 && (*y - 0.646).abs() < 0.02
        )));
        // 点击取消后冷却期间不得重复穿透点击
        for _ in 0..HOME_CLICK_COOLDOWN_TICKS {
            assert_eq!(s.step(&make_ctx(&exit_modal)), StepOutcome::Wait);
            assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        }
    }

    #[test]
    fn home_recommend_errors_if_settings_keeps_jittering() {
        let mut s = CnGiftCode::new();
        let mut cfg = ModuleConfig::default();
        cfg.gift_codes = vec!["EFB2026".to_string()];
        s.apply_config(&cfg);

        let left = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("设置", 0.520, 0.820),
        ]);
        let right = ocr_words(&[
            ("推荐", 0.275, 0.075),
            ("比赛", 0.390, 0.075),
            ("俱乐部", 0.500, 0.075),
            ("设置", 0.720, 0.820),
        ]);

        for i in 0..(MAX_SETTINGS_SETTLE_WAITS - 1) {
            let f = if i % 2 == 0 { &left } else { &right };
            assert_eq!(s.step(&make_ctx(f)), StepOutcome::Wait);
            assert!(!s.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
        }
        let last = if (MAX_SETTINGS_SETTLE_WAITS - 1) % 2 == 0 { &left } else { &right };
        assert!(matches!(s.step(&make_ctx(last)), StepOutcome::Error(_)));
    }
}
