//! 赛后活动任务页（活动地图）状态机。
//!
//! 对应 C# `src/EfootballBot/Core/Bot/Scenarios/PostMatchActivity.cs`（350 行）。
//!
//! ## 为什么它是一个共享件而不是某个模块的分支
//!
//! 这一页**不属于任何活动模块**：它由服务器活动推送轮换，在比赛结束后 / 比赛开始前
//! 独立出现，全屏、非弹窗。正式版三个模块（`MyLeagueScenario`、`WeeklyEventScenario`、
//! `AiLadderScenario`）各持一个 `PostMatchActivityController` 实例、在 `RunOnceAsync`
//! 最开头拦一次；国服我的联赛用 `SupportsPostMatchActivity => false` 显式关掉。
//!
//! ## 判定只认固定 UI，不认可变内容
//!
//! 正式版原文：「固定特征只有右上「奖励」胶囊、右下「下一步」与底部
//! 「X 详情 / Y 当前位置」——活动名、小图标、奖励文字全部可变，一律不作判定点（可变内容禁令）。」
//!
//! ## 操作规则（用户 2026-10-22 实机）
//!
//! 勾选自动推进：每轮 `Y` 回当前位置 → `↑` → `下一步` → 弹窗 `↑` → `下一步`，
//! 共 x 轮 → 退出；未勾选：直接退出。退出 = `→` 然后 `下一步`。
//!
//! `x` = **左侧小图标旁边的数字**（不是「总积分 1/9」里的分母/总数）。读不到就不猜，
//! 保守直接退出 —— 正式版原文：「p3 数字为易误判项」。



use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::ocr_result::OcrResult;

use crate::StepOutcome;

/// 轮询间隔（与引擎 `poll_ms` 一致，用来把「等多少毫秒」折算成拍数）。
const POLL_MS: u32 = 900;
const fn frames(ms: u32) -> u32 {
    ms.div_ceil(POLL_MS)
}

/// 屏幕消失几帧后复位（正式版 `_missing >= 3`）。
///
/// 为什么不是 1 帧：OCR 偶发漏读一整帧（换行被并进图标、识别置信度抖动）就把
/// 多轮推进打回 Idle，下一次又从头按 Y、又从第 1 轮数起 —— 表现为「无限循环推进」。
const MISSING_RESET_FRAMES: u32 = 3;
/// 退出动作连发几次仍在地图上就放弃等待重发（正式版 `_exitRetries > 6`）。
const MAX_EXIT_RETRIES: u32 = 6;
/// 按了「下一步」却没等到弹窗时的重试次数（正式版 `_popupMiss <= 1`）。
const POPUP_MISS_RETRIES: u32 = 1;

/// 赛后活动任务页界面类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PmScreen {
    /// 不是赛后活动任务页。
    #[default]
    None,
    /// 活动地图主界面（右上「奖励」、右下「下一步」、底部「X 详情 / Y 当前位置」）。
    Map,
    /// 「获取机会交易 ×1?」确认弹窗（覆盖在地图上）。
    Popup,
}

impl PmScreen {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "非活动页",
            Self::Map => "活动地图",
            Self::Popup => "机会交易弹窗",
        }
    }
}

/// 「机会交易」弹窗判定。
///
/// 坑（实机 2026-10-23 反馈包）：「机会交易」本身是**奖励物品名**，活动列表卡片与
/// 活动主页的奖励栏都会印该词 —— 只看这个词会把活动列表误判成弹窗，随后 `↑ + A`
/// 把光标顶上页签行，直接切到「对阵玩家」（用户看到的正是这个）。
///
/// 因此：活动列表/主页特征词硬否决；该词还须叠加弹窗专属结构词才算弹窗。
/// 「前进步数」只出现在弹窗正文「消耗1点地图前进步数以获得奖励」，单独命中即可。
pub fn is_popup(ocr: &OcrResult) -> bool {
    let progress = ocr.joined_contains("前进步数");
    let trade = ocr.joined_contains("机会交易");
    if !progress && !trade {
        return false;
    }
    if is_list_or_home_page(ocr) {
        return false;
    }
    if progress {
        return true;
    }
    ocr.joined_contains("获取") || ocr.joined_contains("消耗") || ocr.joined_contains("取消")
}

/// 活动列表 / 活动主页特征（卡片奖励栏印着「机会交易」）。
///
/// 弹窗只覆盖在活动地图上，这些页面出现候选词一律不是弹窗。
fn is_list_or_home_page(ocr: &OcrResult) -> bool {
    // 「结束到数」是正式版刻意保留的错别字变体（OCR 把「倒」读成「到」）。
    ocr.joined_contains("结束倒数")
        || ocr.joined_contains("结束到数")
        || ocr.joined_contains("对阵AI")
        || ocr.joined_contains("对阵玩家")
        || ocr.joined_contains("活动设置")
        || ocr.joined_contains("比赛计划")
        || ocr.joined_contains("前往比赛")
}

/// 活动地图主界面：「当前位置」为全游戏唯一词（底部 Y 键说明），
/// 再叠加「下一步」或右上「奖励」任一固定元素。
///
/// 弹窗先行判定 —— 弹窗背景暗化后仍可能读到地图词。
pub fn is_map(ocr: &OcrResult) -> bool {
    ocr.joined_contains("当前位置")
        && (ocr.joined_contains("下一步") || ocr.joined_contains("奖励"))
}

pub fn classify(ocr: &OcrResult) -> PmScreen {
    if is_popup(ocr) {
        PmScreen::Popup
    } else if is_map(ocr) {
        PmScreen::Map
    } else {
        PmScreen::None
    }
}

/// 从词文本提取 1~2 位纯数字（`O/0` 归一，忽略图标字符）。
fn try_parse_count(norm: &str) -> Option<i64> {
    let t = norm.to_uppercase().replace('O', "0");
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let v: i64 = digits.parse().ok()?;
    (1..=99).contains(&v).then_some(v)
}

/// 读取左侧小图标旁的数字 = 本次可推进次数 x。
///
/// 先定位「总积分」行的纵坐标，取其**上方 0.02~0.16** 那一行的纯数字词（图标计数行）；
/// 找不到标签时退回固定区域（左上 `x < 0.35`、`y 0.17~0.34`）。
///
/// 读不到 / 超出范围返回 `None` —— 调用方保守直接退出，**绝不盲猜次数**。
pub fn read_advance_count(ocr: &OcrResult) -> Option<i64> {
    let total_y = ocr
        .words
        .iter()
        .find(|w| w.norm().contains("总积分"))
        .map(|w| w.y);

    let mut best: Option<i64> = None;
    let mut best_h = 0.0_f64;
    for w in &ocr.words {
        if w.x >= 0.35 {
            continue;
        }
        if let Some(ty) = total_y {
            if w.y <= ty - 0.16 || w.y >= ty - 0.02 {
                continue;
            }
        } else if w.y < 0.17 || w.y > 0.34 {
            continue;
        }
        if let Some(v) = try_parse_count(w.norm().norm()) {
            if w.h > best_h {
                best_h = w.h;
                best = Some(v);
            }
        }
    }
    best
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    /// 地图上等待执行下一次「↑ + 下一步」（首次先按一次 Y）。
    Advance,
    /// 已按 ↑+下一步，等待「机会交易」弹窗出现。
    AwaitPopup,
    /// 退出序列（→ 然后 下一步）尚待执行。
    Exit,
    /// 本轮退出动作已发出，等待离屏。
    Done,
}

/// 赛后活动任务状态机（跨帧）。
///
/// 动作按「一帧一步」推进：地图 →（自动）`Y` 回当前位置仅一次 →
/// 循环 [`↑ + 下一步` → `弹窗 ↑ + 下一步`] × x → 退出 [`→` 然后 `下一步`]。
/// 未开启自动推进则直接退出。屏幕消失 3 帧后复位，避免偶发 OCR 漏读把流程打断。
#[derive(Debug)]
pub struct PostMatchActivity {
    phase: Phase,
    /// 配置：自动推进（`PostMatchActivity.AutoAdvanceWeeklyTasks`）。
    auto_advance: bool,
    /// 剩余可推进次数（只在首次进入地图时读一次）。
    remaining: i64,
    steps: i64,
    popup_miss: u32,
    missing: u32,
    exit_retries: u32,
    /// `Y`（回当前位置）只在首次进入时按一次，无论后续推进多少轮（用户 2026-10-22 修正）。
    y_pressed: bool,
    /// 待发出的按键序列与冷却（与 `weekly.rs` / `purchase.rs` 同一套节奏模型）。
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    cooldown: u32,
    effects: Vec<SideEffect>,
    /// 上一次被要求「等多久」（返回给调用方时用于日志/调试）。
    last_wait_ms: u32,
}

impl Default for PostMatchActivity {
    fn default() -> Self {
        Self::new(false)
    }
}

impl PostMatchActivity {
    pub fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
    }

    pub fn new(auto_advance: bool) -> Self {
        Self {
            phase: Phase::Idle,
            auto_advance,
            remaining: 0,
            steps: 0,
            popup_miss: 0,
            missing: 0,
            exit_retries: 0,
            y_pressed: false,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            cooldown: 0,
            effects: Vec::new(),
            last_wait_ms: 0,
        }
    }

    /// 是否正在处理该界面（供调用方日志/统计用）。
    pub fn active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn auto_advance(&self) -> bool {
        self.auto_advance
    }

    pub fn set_auto_advance(&mut self, on: bool) {
        self.auto_advance = on;
    }

    pub fn last_wait_ms(&self) -> u32 {
        self.last_wait_ms
    }

    pub fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    fn log(&mut self, level: &'static str, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level,
            text: text.into(),
        });
    }

    fn info(&mut self, text: impl Into<String>) {
        self.log("Info", text);
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.log("Warn", text);
    }

    fn success(&mut self, text: impl Into<String>) {
        self.log("Success", text);
    }

    /// 压入一段按键并给出「等多久」。返回第一枚要发的键（队空则 `Wait`）。
    fn begin(&mut self, seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.queue.replace_on(self.queue_screen, seq.iter().copied());
        // 冷却要覆盖整段序列 + 等待时间：队列里还剩几枚就补几拍，
        // 否则「右移 + 下一步」这种两键序列发完只等一半时间。
        self.cooldown = frames(wait_ms);
        self.last_wait_ms = wait_ms;
        self.next()
    }

    fn next(&mut self) -> StepOutcome {
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.remaining = 0;
        self.steps = 0;
        self.popup_miss = 0;
        self.missing = 0;
        self.exit_retries = 0;
        self.y_pressed = false;
        self.queue.clear();
        self.cooldown = 0;
        self.last_wait_ms = 0;
    }

    /// 每拍调用：命中活动地图/弹窗时执行一步并返回下一步动作；
    /// 未命中时返回 `None`（屏幕消失 3 帧后自动复位）。
    ///
    /// `module` 只用于日志前缀（正式版 `$"[{module}] 赛后活动…"`）。
    pub fn step(
        &mut self,
        screen: PmScreen,
        ocr: &OcrResult,
        module: &str,
    ) -> Option<StepOutcome> {
        // 屏幕消失优先于队列：画面都已经不在这一页了，队列里剩下的动作没有意义，
        // 继续发只会点在别的页面上（正式版没有队列、每帧重新判定，天然免疫）。
        // 反过来如果把队列放在前面，一次 13 拍的动作序列会把「消失计数」整个拖住，
        // 等它发完早就不止 3 帧了。
        self.queue_screen = match screen {
            PmScreen::Map => Screen::Unknown,
            PmScreen::Popup => Screen::HasConfirm,
            PmScreen::None => {
                self.queue.clear();
                Screen::MainMenu
            }
        };
        if screen == PmScreen::None {
            if self.phase != Phase::Idle {
                self.queue.clear();
                self.cooldown = 0;
                self.missing += 1;
                if self.missing >= MISSING_RESET_FRAMES {
                    self.reset();
                }
            }
            return None;
        }
        self.missing = 0;

        // 队列优先：一段动作没发完就重新判定，会把「序列走一半」当成「页面没变」。
        if self.cooldown > 0 || !self.queue.is_empty() {
            self.cooldown = self.cooldown.saturating_sub(1);
            if let Some(a) = self.queue.peek_for(self.queue_screen) {
                return Some(StepOutcome::Act(a));
            }
            return Some(StepOutcome::Wait);
        }

        // ---- 新一轮：首次进入地图/弹窗 ----
        if self.phase == Phase::Idle {
            if screen == PmScreen::Popup {
                // 半途接管恰好落在弹窗上：当作需要清掉的弹窗处理（上移避开取消），
                // 清完直接走退出。
                self.info(format!(
                    "[{module}] 赛后活动：检测到「机会交易」弹窗，上移确认"
                ));
                self.phase = Phase::Exit;
                return Some(self.begin(&[ActionKind::Up, ActionKind::Confirm], 2200));
            }
            // 首次认定为活动地图时留一帧：`is_map` 靠全文「当前位置 + 下一步/奖励」判定，
            // 若这其实是我方活动页/导航页的误判，这一帧就是定位证据。
            self.effects.push(SideEffect::Capture {
                tag: "pm_activity_first_enter".into(),
                reason: "首次判定为赛后活动地图，供核对 is_map 是否误判".into(),
            });
            if !self.auto_advance {
                self.info(format!(
                    "[{module}] 赛后活动地图：未开启自动推进，直接退出（→ 下一步）"
                ));
                self.phase = Phase::Exit;
            } else {
                match read_advance_count(ocr) {
                    Some(x) if x > 0 => {
                        self.remaining = x;
                        self.steps = 0;
                        self.popup_miss = 0;
                        self.exit_retries = 0;
                        self.y_pressed = false;
                        self.phase = Phase::Advance;
                        self.success(format!(
                            "[{module}] 赛后活动地图：自动推进 {x} 次（先按一次 Y 回到初始位置）"
                        ));
                    }
                    _ => {
                        self.warn(format!(
                            "[{module}] 赛后活动地图：左侧推进次数读取失败（易误判项），保守直接退出"
                        ));
                        self.phase = Phase::Exit;
                    }
                }
            }
        }

        match self.phase {
            Phase::Advance => {
                if self.remaining > 0 && self.steps < self.remaining + 2 {
                    self.popup_miss = 0;
                    if !self.y_pressed {
                        self.y_pressed = true;
                        self.info(format!(
                            "[{module}] 赛后活动：先按 Y 回到当前位置（整个流程仅此一次）"
                        ));
                        return Some(self.begin(&[ActionKind::Y], 1500));
                    }
                    self.steps += 1;
                    let (n, total) = (self.steps, self.remaining);
                    self.info(format!(
                        "[{module}] 赛后活动：推进第 {n}/{total} 次（↑ → 下一步）"
                    ));
                    self.phase = Phase::AwaitPopup;
                    Some(self.begin(&[ActionKind::Up, ActionKind::Confirm], 2200))
                } else {
                    Some(self.exit(module))
                }
            }
            Phase::AwaitPopup => {
                if screen == PmScreen::Popup {
                    self.info(format!(
                        "[{module}] 赛后活动：「机会交易」弹窗：上移选获取 → 下一步"
                    ));
                    self.remaining -= 1;
                    self.phase = Phase::Advance;
                    Some(self.begin(&[ActionKind::Up, ActionKind::Confirm], 2200))
                } else {
                    // 按了下一步却没等到弹窗（次数读多 / 该格无交易）：
                    // 短暂重试后视为本步已消费。
                    self.popup_miss += 1;
                    if self.popup_miss <= POPUP_MISS_RETRIES {
                        Some(self.begin(&[], 1200))
                    } else {
                        self.remaining -= 1;
                        self.phase = Phase::Advance;
                        Some(self.begin(&[], 1000))
                    }
                }
            }
            Phase::Exit => Some(self.exit(module)),
            Phase::Done => {
                // 退出动作已发出：等待画面切走。长时间仍在地图（→/下一步 被吞）重试退出。
                self.exit_retries += 1;
                if self.exit_retries > MAX_EXIT_RETRIES {
                    self.warn(format!(
                        "[{module}] 赛后活动地图：退出动作未生效，重试（→ 下一步）"
                    ));
                    // 卡住实帧收集：退出无效通常意味着「这根本不是赛后活动图，is_map 误判」，
                    // 留下画面供人工核对判定词，不自动改规则。
                    self.effects.push(SideEffect::Capture {
                        tag: "pm_activity_stuck".into(),
                        reason: "退出动作 6 轮未生效，疑似活动图误判".into(),
                    });
                    Some(self.exit(module))
                } else {
                    Some(self.begin(&[], 1500))
                }
            }
            Phase::Idle => None,
        }
    }

    fn exit(&mut self, module: &str) -> StepOutcome {
        self.info(format!("[{module}] 赛后活动地图：退出（→ 然后 下一步）"));
        self.phase = Phase::Done;
        self.exit_retries = 0;
        self.begin(&[ActionKind::Right, ActionKind::Confirm], 2200)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deferred_retries_head_and_page_change_drops_plan() {
        let mut m = PostMatchActivity::new(true);
        assert_eq!(m.step(PmScreen::Popup, &trade_popup(), "test").unwrap(), StepOutcome::Act(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Deferred);
        assert_eq!(m.queue.peek_for(m.queue_screen), Some(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        let _ = m.step(PmScreen::Map, &map_with(Some("2")), "test");
        assert!(m.queue.is_empty());
    }

    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, 0.03)
    }

    fn big_word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.06, 0.05)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        let mut r = OcrResult::empty();
        r.words = words;
        r
    }

    /// 活动地图：底部「当前位置」+ 右下「下一步」+ 右上「奖励」，可选左侧计数。
    fn map_with(count: Option<&str>) -> OcrResult {
        let mut ws = vec![
            word("当前位置", 0.50, 0.94),
            word("下一步", 0.86, 0.90),
            word("奖励", 0.92, 0.06),
            word("总积分", 0.20, 0.62),
        ];
        if let Some(c) = count {
            ws.push(big_word(c, 0.12, 0.55));
        }
        ocr(ws)
    }

    /// 机会交易弹窗：正文「前进步数」+ 获取 / 取消。
    fn trade_popup() -> OcrResult {
        ocr(vec![
            word("消耗1点地图前进步数以获得奖励", 0.50, 0.45),
            word("获取", 0.42, 0.62),
            word("取消", 0.58, 0.62),
        ])
    }

    /// 活动列表页：印着「机会交易」但绝不是弹窗。
    fn event_list() -> OcrResult {
        ocr(vec![
            word("机会交易", 0.30, 0.60),
            word("对阵AI", 0.20, 0.08),
            word("结束倒数", 0.86, 0.06),
        ])
    }

    fn run(
        c: &mut PostMatchActivity,
        screen: PmScreen,
        ocr: &OcrResult,
    ) -> Option<StepOutcome> {
        c.step(screen, ocr, "测试")
    }

    #[test]
    fn the_map_is_recognised_by_its_fixed_furniture() {
        assert_eq!(classify(&map_with(None)), PmScreen::Map);
        // 只有「当前位置」不够：可能是别处的同名词。
        let only_cursor = ocr(vec![word("当前位置", 0.50, 0.94)]);
        assert_eq!(classify(&only_cursor), PmScreen::None);
    }

    #[test]
    fn the_trade_popup_needs_its_own_structure_words() {
        assert_eq!(classify(&trade_popup()), PmScreen::Popup);
    }

    #[test]
    fn the_event_list_is_never_mistaken_for_the_popup() {
        // 2026-10-23 反馈包：只看「机会交易」会把活动列表判成弹窗，
        // 随后 ↑+A 把光标顶上页签行、切到「对阵玩家」。
        assert_eq!(classify(&event_list()), PmScreen::None);
    }

    #[test]
    fn the_popup_wins_over_the_map_beneath_it() {
        let mut ws = map_with(None).words;
        ws.push(word("前进步数", 0.50, 0.45));
        assert_eq!(classify(&ocr(ws)), PmScreen::Popup);
    }

    #[test]
    fn the_advance_count_is_read_above_the_total_points_row() {
        assert_eq!(read_advance_count(&map_with(Some("3"))), Some(3));
    }

    #[test]
    fn a_count_below_the_total_points_row_is_ignored() {
        // 「总积分 1/9」的分母在标签下方，绝不能当成推进次数。
        let mut ws = map_with(None).words;
        ws.push(big_word("9", 0.12, 0.70));
        assert_eq!(read_advance_count(&ocr(ws)), None);
    }

    #[test]
    fn an_unreadable_count_means_exit_instead_of_guessing() {
        let mut c = PostMatchActivity::new(true);
        let o = map_with(None);
        let out = run(&mut c, PmScreen::Map, &o);
        // 读不到次数 → 直接进退出序列：第一枚是 →。
        assert_eq!(out, Some(StepOutcome::Act(ActionKind::Right)));
    }

    #[test]
    fn auto_advance_off_exits_immediately() {
        let mut c = PostMatchActivity::new(false);
        let o = map_with(Some("3"));
        assert_eq!(
            run(&mut c, PmScreen::Map, &o),
            Some(StepOutcome::Act(ActionKind::Right))
        );
    }

    #[test]
    fn auto_advance_presses_y_exactly_once_before_the_first_step() {
        let mut c = PostMatchActivity::new(true);
        let o = map_with(Some("2"));
        // 首次进入那拍只切阶段（正式版也是先判再动），所以先跑到发出按键。
        let mut outs = Vec::new();
        for _ in 0..6 {
            if let Some(StepOutcome::Act(a)) = run(&mut c, PmScreen::Map, &o) {
                outs.push(a);
            }
        }
        assert_eq!(outs.first(), Some(&ActionKind::Y), "第一枚必须是 Y");
        assert_eq!(outs.iter().filter(|a| **a == ActionKind::Y).count(), 1);
    }

    #[test]
    fn each_advance_step_is_up_then_confirm() {
        let mut c = PostMatchActivity::new(true);
        let o = map_with(Some("1"));
        let mut outs = Vec::new();
        for _ in 0..16 {
            if let Some(StepOutcome::Act(a)) = run(&mut c, PmScreen::Map, &o) {
                outs.push(a);
            }
        }
        // Y → 回当前位置；然后 ↑ → A。
        assert_eq!(outs.first(), Some(&ActionKind::Y));
        let after_y = &outs[1..];
        assert!(after_y.starts_with(&[ActionKind::Up, ActionKind::Confirm]));
    }

    #[test]
    fn the_covering_popup_is_cleared_with_up_then_confirm() {
        let mut c = PostMatchActivity::new(true);
        let map = map_with(Some("2"));
        // 推进到 AwaitPopup。
        let mut outs = Vec::new();
        for _ in 0..10 {
            if let Some(StepOutcome::Act(a)) = run(&mut c, PmScreen::Map, &map) {
                outs.push(a);
            }
        }
        // 弹窗出现：↑ → A。
        let popup = trade_popup();
        let mut got = Vec::new();
        for _ in 0..6 {
            if let Some(StepOutcome::Act(a)) = run(&mut c, PmScreen::Popup, &popup) {
                got.push(a);
            }
        }
        assert_eq!(got.first(), Some(&ActionKind::Up), "弹窗要先上移避开取消");
    }

    #[test]
    fn a_landing_that_starts_on_the_popup_clears_it_then_exits() {
        let mut c = PostMatchActivity::new(true);
        let popup = trade_popup();
        let mut outs = Vec::new();
        // 一次 `Up + A` 之后要等 2.2 秒（≈11 拍冷却）才轮到退出序列，
        // 所以循环要够长才看得到 →。
        for _ in 0..24 {
            if let Some(StepOutcome::Act(a)) = run(&mut c, PmScreen::Popup, &popup) {
                outs.push(a);
            }
        }
        assert_eq!(&outs[..2], &[ActionKind::Up, ActionKind::Confirm]);
        assert!(
            outs.contains(&ActionKind::Right),
            "清完弹窗后要走退出序列（→ 下一步），实际 {outs:?}"
        );
    }

    #[test]
    fn three_frames_off_the_map_reset_the_flow() {
        let mut c = PostMatchActivity::new(true);
        let map = map_with(Some("3"));
        let _ = run(&mut c, PmScreen::Map, &map);
        assert!(c.active(), "首次命中即进入该流程");
        let blank = ocr(vec![]);
        let _ = run(&mut c, PmScreen::None, &blank);
        let _ = run(&mut c, PmScreen::None, &blank);
        assert!(c.active(), "两帧消失还不够，OCR 偶发漏读很常见");
        let _ = run(&mut c, PmScreen::None, &blank);
        assert!(!c.active(), "三帧消失必须复位");
    }

    #[test]
    fn an_idle_controller_never_touches_an_unrelated_page() {
        let mut c = PostMatchActivity::new(true);
        let blank = ocr(vec![word("我的联赛", 0.20, 0.10)]);
        assert_eq!(run(&mut c, PmScreen::None, &blank), None);
        assert!(c.take_effects().is_empty(), "认不出的页面不该产生任何日志");
    }

    #[test]
    fn a_first_enter_captures_a_frame_for_later_review() {
        let mut c = PostMatchActivity::new(false);
        let o = map_with(Some("1"));
        let _ = run(&mut c, PmScreen::Map, &o);
        let eff = c.take_effects();
        assert!(
            eff.iter().any(|e| matches!(
                e,
                SideEffect::Capture { tag, .. } if tag == "pm_activity_first_enter"
            )),
            "首次判定为活动地图时留一帧，供核对 is_map 是否误判"
        );
    }

    #[test]
    fn reset_forgets_everything() {
        let mut c = PostMatchActivity::new(true);
        let map = map_with(Some("3"));
        let _ = run(&mut c, PmScreen::Map, &map);
        c.reset();
        assert!(!c.active());
        assert_eq!(c.last_wait_ms(), 0);
        assert_eq!(c.remaining, 0);
        assert!(!c.y_pressed);
    }
}
