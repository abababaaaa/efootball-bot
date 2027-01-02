//! 周活动（国际服）状态机。对应 C# `WeeklyEventScenario.cs`（1009 行）+ 4 个分部类。
//!
//! ## 与上一版的根本差别
//!
//! 上一版是「按 OCR 规则名硬分派 → 按一下 A」：19 个界面里只认 13 个，每个界面
//! 一个固定动作，没有阶段、没有计数、没有子流程。正式版的骨架是
//! **拦截层（10 项，顺序即优先级）+ 11 个阶段的状态机 + 每一步都带重试上限**，
//! 本文件照搬这个骨架。
//!
//! ## 为什么必须有「阶段」
//!
//! 同一个界面在不同阶段要做不同的事：
//!
//! - 活动主页出现在 `Flow` 是「刚打开，进 AtHome」，出现在 `AtHome` 是「按 X 开设置」，
//!   出现在 `LaunchReady` 是「按 A 前往比赛」，出现在 `Retreating` 是「按 B 退出去」；
//! - 活动设置出现在 `AtHome` 是「刚按了 X」，出现在 `LevelDropdown` 是「下拉还开着」。
//!
//! 只按界面名分派必然把「已经在等开赛」当成「刚进来」反复重走流程。
//!
//! ## 节奏怎么表达（与 C# 的主动差异）
//!
//! C# 每个分支 `return 2200` 表示「这一拍发完键，等 2.2 秒再调我」。Rust 侧
//! `StepOutcome` 没有「延时」语义，所以用 `cooldown` 拍数模拟：`frames(ms)` 按
//! `poll_ms = 200` 折算，导航序列的每一枚键各占一拍，序列发完后再等剩余拍数。
//! 行为等价（C# 的 await 期间同样什么都不做），只是把「时间」换成了「拍数」。
//!
//! 每拍先复核页面分类，切页时撤销旧导航。

use std::collections::BTreeSet;

use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;

use crate::hub_tile;
use crate::weekly_brain::{self as brain, Frame, WkIntroAction, WkPickAction, WkScreen};
use crate::{advance, check_stop, ModuleContext, Scenario, StepOutcome};

/// 周活动的阶段。对应 C# `WkPhase`（11 值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkPhase {
    /// 找门：比赛页扫磁贴 → 活动列表 → 介绍页 → 主页。
    Flow,
    /// 入场弹窗 / 介绍页推进。
    IntroPopups,
    /// 活动主页：核验设置 → 前往比赛。
    AtHome,
    /// 活动设置三项核验。
    Settings,
    /// 赛事等级下拉。
    LevelDropdown,
    /// 开赛前：把光标对准「前往比赛」再按 A。
    LaunchReady,
    /// 比赛计划修复（红点）。
    MatchPlanSetup,
    /// 退出：拉黑槽位回列表换下一个活动。
    Retreating,
    /// 挑战清单逐卡挑战。
    ChallengeList,
    /// 退出挑战活动。
    ChallengeRetreat,
    /// 全部刷完，接力给目标模块。
    Handoff,
}

impl WkPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Flow => "找门",
            Self::IntroPopups => "入场",
            Self::AtHome => "主页",
            Self::Settings => "设置",
            Self::LevelDropdown => "等级下拉",
            Self::LaunchReady => "开赛前",
            Self::MatchPlanSetup => "比赛计划",
            Self::Retreating => "退出",
            Self::ChallengeList => "挑战清单",
            Self::ChallengeRetreat => "退出挑战",
            Self::Handoff => "接力",
        }
    }
}

/// 比赛计划修复的子步骤。对应 C# `PlanStep`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStep {
    Open,
    Waiting,
    Lineup,
    Options,
}

pub const MAX_PLAN_FIX_ATTEMPTS: u32 = 3;
pub const MAX_COMPLETED_RETREATS: u32 = 5;
pub const MAX_PLAN_INVALID_PRESSES: u32 = 5;
pub const MAX_SQUAD_POPUP_PRESSES: u32 = 6;
pub const MAX_UNLOCK_POPUP_PRESSES: u32 = 6;
pub const MAX_ACTIVITY_SLOTS: usize = 4;
pub const MAX_CHALLENGE_FOCUS_RETRIES: u32 = 3;
pub const MAX_CHALLENGE_ADJUSTS: u32 = 3;
pub const MAX_CHALLENGE_OCR_RECOVERIES: u32 = 2;
pub const MAX_CHALLENGE_HOMINGS: u32 = 2;
pub const MAX_CHALLENGE_RECOVERY_BUDGET: u32 = 6;

/// C# 的 `NavEscapeStreak`：连续 20 拍同一页就 B 一次。
pub const NAV_ESCAPE_STREAK: u32 = 20;

/// 引擎实际节流间隔（`OcrIntervalMs` 默认 900ms）。
const POLL_MS: u32 = 900;

/// 毫秒 → 拍数。
const fn frames(ms: u32) -> u32 {
    ms.div_ceil(POLL_MS)
}

pub struct WeeklyEvent {
    phase: WkPhase,

    // ---- 导航队列与节奏 ----
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    list_rechecking: bool,
    /// 主菜单/比赛页 OCR 身份（0=其他，1=主菜单底部卡行，2=比赛页磁贴行），用于区分真切页与分类抖动。
    last_menu_kind: u8,
    cooldown: u32,
    effects: Vec<SideEffect>,
    in_match: bool,

    // ---- 界面记忆 ----
    last_screen: WkScreen,
    streak: u32,

    // ---- 阶段内计数 ----
    attempts: u32,
    hub_step: u32,
    hub_round: u32,
    slot_index: usize,
    journey_slot: Option<usize>,
    reward_seen: bool,
    done_slots: BTreeSet<usize>,
    blacklist_escape: u32,
    launch_nudge: u32,
    focus_miss_at_advice: bool,
    advice_open: bool,
    advice_backs: u32,
    history_backs: u32,
    intro_enter_tries: u32,
    intro_stuck_flagged: bool,
    level_attempts: u32,
    dropdown_moves: u32,
    diff_attempts: u32,

    // ---- 比赛计划修复 ----
    plan_step: PlanStep,
    plan_option_picked: bool,
    plan_blind_step: u32,
    plan_fix_attempts: u32,
    plan_invalid_presses: u32,
    squad_popup_presses: u32,

    // ---- 完成态 / 提示去重 ----
    completed_retreats: u32,
    probe_note_logged: bool,
    squad_note_logged: bool,
    unlock_popup_presses: u32,

    // ---- 挑战子流程 ----
    challenge_mode: bool,
    ch_scan_ready: bool,
    ch_scan: i64,
    ch_missing: u32,
    ch_cursor_done: bool,
    ch_vanish_rescans: u32,
    ch_homings: u32,
    ch_moved_right: bool,
    ch_focus_unclear: u32,
    ch_focus_adjusts: u32,
    ch_window_lefts: u32,
    ch_ocr_recoveries: u32,
    ch_recovery_budget: u32,
    ch_inferred_confirmed: Option<(i64, usize)>,
    ch_pending_confirm: Option<(i64, usize)>,
    ch_pending_confirm_refreshed: bool,
    ch_last_window_min: Option<i64>,
    ch_last_focus_sig: Option<(i64, usize, usize)>,
    ch_no_progress_steps: u32,
    ch_current_card: i64,
    ch_reentry: u32,
    ch_contradictions: u32,
    ch_stuck_bouts: u32,
    ch_local_done: BTreeSet<i64>,
    ch_blocked: BTreeSet<i64>,
    ch_retreat_reenter: bool,
    ch_retreat_blacklist: bool,

    // ---- 选择页（地区 / 球队）----
    pick_page: Option<WkScreen>,
    pick_attempts: u32,
    pick_random_pressed: bool,
    pick_same_page_frames: u32,
    pick_escapes: u32,
    team_confirm_attempts: u32,

    // ---- 接力（`Weekly.AfterCompleteModule` 的每拍快照）----
    handoff_target: String,

    /// 赛后活动任务页（活动地图）控制器。
    ///
    /// 对应正式版 `WeeklyEventScenario.cs:133` 的 `_postMatch.StepAsync(...)`：
    /// 周活动同样 `SupportsPostMatchActivity => true`。这一页可能是「上一场
    /// 活动比赛结束 → 弹出赛后活动图」，也可能是「开赛前先看到地图」，
    /// 两种情况都必须由它接管，否则会被 `Flow` 的空转导航按 A 点空。
    post_match: crate::post_match::PostMatchActivity,
}

impl Default for WeeklyEvent {
    fn default() -> Self {
        Self::new()
    }
}

/// 按框中心归属卡片，避免跨边界的图标同时影响两张卡。
/// 按框中心归属卡片，避免跨边界的图标同时影响两张卡。
pub(crate) fn card_mark(ctx: &ModuleContext<'_>, left: f64, right: f64) -> Option<bot_engine::DetClass> {
    use bot_engine::DetClass::{CheckMark, LockIcon};
    ctx.dets.iter().filter(|d| {
        matches!(d.class, CheckMark | LockIcon) && d.score >= 0.55
            && (left as f32..right as f32).contains(&d.cx())
            && (0.14..=0.85).contains(&d.cy())
    }).max_by(|a, b| a.score.total_cmp(&b.score)).map(|d| d.class)
}

fn journey_title(ocr: &bot_vision::OcrResult, left: f64, right: f64, top: f64, bottom: f64) -> bool {
    let mut title = String::new();
    for w in &ocr.words {
        if (left..right).contains(&w.x) && (top..bottom).contains(&w.y) {
            title.extend(w.text.chars().filter(|c| !c.is_whitespace()));
            if title.to_ascii_lowercase().starts_with("longjourney") { return true; }
            if !title.eq_ignore_ascii_case("Long") { title.clear(); }
        }
    }
    false
}

fn journey_card(ctx: &ModuleContext<'_>, slot: usize) -> bool {
    let right = brain::CARD_RIGHT_EDGES[slot.min(2)];
    journey_title(ctx.ocr, right - 0.29, right, 0.14, 0.40)
}

// 只读顶部总活动积分，排除同排胜场积分、右侧奖励和弹出的奖励表。
fn journey_total(ocr: &bot_vision::OcrResult) -> Option<u32> {
    let mut values = ocr.words.iter().filter(|w|
        (0.355..0.50).contains(&w.x) && (0.222..0.294).contains(&w.y)
    ).filter_map(|w| {
        let s = w.text.replace(['，', ',', ' '], "");
        s.parse::<u32>().ok()
    });
    let score = values.next()?;
    values.next().is_none().then_some(score)
}

fn event_mark(ctx: &ModuleContext<'_>, slot: usize) -> bool {
    // 第四格需横向滚动，无法仅凭屏幕第三列的标记确定归属。
    if slot >= 3 { return false; }
    let Some(&right) = brain::CARD_RIGHT_EDGES.get(slot) else { return false };
    if journey_card(ctx, slot) {
        return ctx.dets.iter().any(|d| d.class == bot_engine::DetClass::LockIcon
            && d.score >= 0.55 && (right as f32 - 0.29..right as f32).contains(&d.cx())
            && (0.14..=0.85).contains(&d.cy()));
    }
    card_mark(ctx, right - 0.29, right).is_some()
}

impl WeeklyEvent {
    pub fn new() -> Self {
        Self {
            phase: WkPhase::Flow,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            list_rechecking: false,
            last_menu_kind: 0,
            cooldown: 0,
            effects: Vec::new(),
            in_match: false,
            last_screen: WkScreen::None,
            streak: 0,
            attempts: 0,
            hub_step: 0,
            hub_round: 0,
            slot_index: 0,
            journey_slot: None,
            reward_seen: false,
            done_slots: BTreeSet::new(),
            blacklist_escape: 0,
            launch_nudge: 0,
            focus_miss_at_advice: false,
            advice_open: false,
            advice_backs: 0,
            history_backs: 0,
            intro_enter_tries: 0,
            intro_stuck_flagged: false,
            level_attempts: 0,
            dropdown_moves: 0,
            diff_attempts: 0,
            plan_step: PlanStep::Open,
            plan_option_picked: false,
            plan_blind_step: 0,
            plan_fix_attempts: 0,
            plan_invalid_presses: 0,
            squad_popup_presses: 0,
            completed_retreats: 0,
            probe_note_logged: false,
            squad_note_logged: false,
            unlock_popup_presses: 0,
            challenge_mode: false,
            ch_scan_ready: false,
            ch_scan: 1,
            ch_missing: 0,
            ch_cursor_done: false,
            ch_vanish_rescans: 0,
            ch_homings: 0,
            ch_moved_right: false,
            ch_focus_unclear: 0,
            ch_focus_adjusts: 0,
            ch_window_lefts: 0,
            ch_ocr_recoveries: 0,
            ch_recovery_budget: 0,
            ch_inferred_confirmed: None,
            ch_pending_confirm: None,
            ch_pending_confirm_refreshed: false,
            ch_last_window_min: None,
            ch_last_focus_sig: None,
            ch_no_progress_steps: 0,
            ch_current_card: 0,
            ch_reentry: 0,
            ch_contradictions: 0,
            ch_stuck_bouts: 0,
            ch_local_done: BTreeSet::new(),
            ch_blocked: BTreeSet::new(),
            ch_retreat_reenter: false,
            ch_retreat_blacklist: false,
            pick_page: None,
            pick_attempts: 0,
            pick_random_pressed: false,
            pick_same_page_frames: 0,
            pick_escapes: 0,
            team_confirm_attempts: 0,
            handoff_target: String::new(),
            post_match: crate::post_match::PostMatchActivity::new(false),
        }
    }

    pub fn phase(&self) -> WkPhase {
        self.phase
    }

    /// 已拉黑的活动槽位（测试与排障用）。
    pub fn done_slots(&self) -> &BTreeSet<usize> {
        &self.done_slots
    }

    // =======================================================================
    // 小工具
    // =======================================================================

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

    fn error(&mut self, text: impl Into<String>) {
        self.log("Error", text);
    }

    /// 赛后活动任务页（活动地图）的一拍。
    ///
    /// 对应正式版 `WeeklyEventScenario.cs:133`：
    /// ```text
    /// var pmWait = await _postMatch.StepAsync(_engine, obs, autoAdvance, _log, Name, ct);
    /// if (pmWait is not null) return pmWait.Value;
    /// ```
    fn step_post_match(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        // 开关以 `ctx.config` 为准：`registry::create` 不带配置，模块是按 id 造的，
        // 只有 `brain_adapter::module_config` 知道这个模块该读哪一段。
        if self.post_match.auto_advance() != ctx.config.auto_advance_post_match {
            self.post_match
                .set_auto_advance(ctx.config.auto_advance_post_match);
        }
        let pm = crate::post_match::classify(ctx.ocr);
        self.post_match.step(pm, ctx.ocr, "周活动")
    }

    /// 切阶段（并清零该阶段的尝试计数，照 C# `SetPhase`）。
    fn set_phase(&mut self, phase: WkPhase) {
        self.phase = phase;
        self.reward_seen = false;
        self.attempts = 0;
        match phase {
            WkPhase::AtHome => {
                self.level_attempts = 0;
            }
            WkPhase::LevelDropdown => {
                self.dropdown_moves = 0;
            }
            WkPhase::MatchPlanSetup => {
                self.plan_step = PlanStep::Open;
                self.plan_option_picked = false;
                self.plan_blind_step = 0;
            }
            WkPhase::IntroPopups => {
                self.intro_enter_tries = 0;
                self.intro_stuck_flagged = false;
            }
            WkPhase::ChallengeList => {
                self.ch_scan_ready = false;
                self.ch_scan = 1;
                self.ch_missing = 0;
                self.ch_cursor_done = false;
                self.ch_vanish_rescans = 0;
                self.ch_homings = 0;
                self.ch_moved_right = false;
                self.ch_ocr_recoveries = 0;
                self.reset_challenge_target_recovery();
            }
            _ => {}
        }
    }

    /// 压一段导航并开拍。
    ///
    /// `wait_ms` 是序列发完之后的等待（对齐 C# 每个分支 `return N`）。序列本身每枚
    /// 键各占一拍，所以冷却 = 序列长度 + 等待拍数。
    fn begin(&mut self, seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.begin_on(&[self.queue_screen], seq, wait_ms)
    }

    fn begin_on(&mut self, allowed: &[Screen], seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.queue.replace(allowed, seq.iter().copied());
        self.cooldown = frames(wait_ms);
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => {
                self.cooldown = frames(wait_ms);
                StepOutcome::Wait
            }
        }
    }

    /// 根据 OCR 识别当前属于主菜单底部卡行(1)、比赛页磁贴行(2)还是其他页面(0)。
    fn menu_kind(ocr: &bot_vision::OcrResult) -> u8 {
        if hub_tile::find_main_menu_match_offset(ocr).is_some() {
            1
        } else if hub_tile::visible_title_count(ocr) >= 2 {
            2
        } else {
            0
        }
    }

    /// 单个动作 + 等待。
    fn begin_one(&mut self, action: ActionKind, wait_ms: u32) -> StepOutcome {
        self.begin(&[action], wait_ms)
    }

    /// 重复发一枚键 `n` 次。
    fn rep(action: ActionKind, n: u32) -> Vec<ActionKind> {
        std::iter::repeat_n(action, n as usize).collect()
    }

    /// 不按键，只等。
    fn wait(&mut self, wait_ms: u32) -> StepOutcome {
        self.cooldown = frames(wait_ms);
        StepOutcome::Wait
    }

    /// 「手柄 A：{what}」+ 等待（C# `PressConfirmAsync`）。
    fn press_confirm(&mut self, what: &str) -> StepOutcome {
        self.info(format!("手柄 A：{what}"));
        self.begin_one(ActionKind::Confirm, 2500)
    }

    /// 弹窗推进（C# `HandlePopupAsync`）。
    fn handle_popup(&mut self, ctx: &ModuleContext<'_>, context: &str) -> StepOutcome {
        let (action, note) = bot_vision::popup::decide(Some(ctx.ocr), ctx.frame);
        match action {
            bot_vision::popup::PopupAction::DownThenConfirm => {
                self.info(format!("{context}：{note}"));
                self.begin(&[ActionKind::Down, ActionKind::Confirm], 2400)
            }
            bot_vision::popup::PopupAction::UpThenConfirm => {
                self.info(format!("{context}：{note}"));
                // 上移后留时给游戏刷新焦点，否则 A 落在旧焦点（取消）。
                self.begin(&[ActionKind::Up, ActionKind::Confirm], 2600)
            }
            bot_vision::popup::PopupAction::PressConfirm => {
                self.info(format!("{context}：{note}"));
                self.begin_one(ActionKind::Confirm, 2400)
            }
            bot_vision::popup::PopupAction::None => {
                const CANCEL: [&str; 2] = ["取消", "关闭"];
                if ctx.ocr.contains_any(&CANCEL) {
                    self.info(format!("{context}：兜底上移避开取消/关闭后再 A"));
                    self.begin(&[ActionKind::Up, ActionKind::Confirm], 2600)
                } else if ctx.ocr.contains_any(&[
                    "下一步", "OK", "确认", "进入", "继续", "前往比赛", "進行",
                ]) {
                    self.info(format!("{context}：{note}"));
                    self.begin_one(ActionKind::Confirm, 2400)
                } else if let Some(hit) =
                    bot_vision::quick::quick_advance_for(Some(ctx.ocr), ctx.frame, false)
                {
                    self.info(format!("{context}：{}（{}）", hit.reason, hit.note));
                    self.begin_one(ActionKind::Confirm, 1200)
                } else if ctx.ocr.contains_any(&["查看经验值", "经验值"])
                    && !ctx.ocr.contains_any(&["使用物品", "购买", "消耗"])
                {
                    self.info(format!("{context}：赛后经验值升级页 → 按 A 下一步"));
                    self.begin_one(ActionKind::Confirm, 1200)
                } else {
                    self.info(format!("{context}：暂不按键等一拍重判（{note}）"));
                    self.wait(1200)
                }
            }
        }
    }
}

// ===========================================================================
// 拦截层
// ===========================================================================

impl WeeklyEvent {
    fn handle_overrides(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;

        // 1) 建议面板盖在主页上：B 关闭。首帧记一次，`LaunchReady` 里据此改归位档位。
        if screen == S::AdvicePanel {
            if !self.advice_open {
                self.advice_open = true;
                if self.phase == WkPhase::LaunchReady && self.launch_nudge < 3 {
                    self.launch_nudge += 1;
                    self.focus_miss_at_advice = true;
                }
            }
            self.advice_backs += 1;
            if self.advice_backs > 3 {
                self.warn(format!(
                    "建议面板反复出现（第 {} 次）：A 一直按在左列「建议」上",
                    self.advice_backs
                ));
            }
            self.info(format!(
                "建议面板盖在主页上（A 按在「建议」上，第 {} 次），B 关闭（焦点归位档位 {}）",
                self.advice_backs, self.launch_nudge
            ));
            return Some(self.begin_one(ActionKind::Back, 1600));
        }
        self.advice_open = false;

        // 2) 球员卡限制弹窗（进入活动后必弹一次，只有一枚 OK）。
        if screen == S::PlayerCardRestrictPopup {
            return Some(self.handle_player_card_restrict());
        }
        // 弹窗消失才清零：计数必须在弹窗还在时跨拍累积，否则「连按 6 次仍未消失」
        // 这条兜底永远触发不了（每拍都被清零）。
        self.squad_popup_presses = 0;

        // 3) 「无法进行比赛」弹窗：A 继续，随后按红点检查比赛计划。
        if screen == S::MatchPlanInvalidPopup {
            return Some(self.handle_match_plan_invalid());
        }
        self.plan_invalid_presses = 0;

        // 4) 比赛计划编辑页接管。★只有「还没在修」时接管 ——
        //    旧写法无条件接管并立刻返回，等于每帧把子步骤重置成 Lineup，
        //    手柄一个方向键都发不出去（用户实测卡一整天）。
        let plan_editor = matches!(screen, S::SquadLineupEdit | S::AutoConfigOptions);
        if plan_editor && self.phase != WkPhase::MatchPlanSetup {
            self.set_phase(WkPhase::MatchPlanSetup);
            self.plan_step = if screen == S::AutoConfigOptions {
                PlanStep::Options
            } else {
                PlanStep::Lineup
            };
            self.plan_blind_step = 0;
            self.info(format!(
                "接管比赛计划页（{}）：按侧边栏「自动配置球员」修复阵容",
                screen.label()
            ));
            return Some(self.wait(900));
        }

        // 5) 完成态主页：退出该活动不再开赛。
        if screen == S::TeamEffortHome && brain::is_activity_completed(ctx.ocr) {
            return Some(self.retire_completed_event());
        }

        // 6) 挑战解锁弹窗。
        if screen == S::ChallengeUnlockPopup {
            return Some(self.handle_challenge_unlock_popup());
        }

        // 7) 误入比赛历史页。
        if screen == S::MatchHistory {
            if self.phase == WkPhase::LaunchReady && self.launch_nudge < 3 {
                self.launch_nudge += 1;
            }
            self.history_backs += 1;
            if self.history_backs > 4 {
                self.warn(format!(
                    "反复落在比赛历史页（第 {} 次）：前往比赛的光标归位一直没对准",
                    self.history_backs
                ));
            }
            self.info(format!(
                "误入比赛历史页，B 退回活动主页（焦点归位档位 {}）",
                self.launch_nudge
            ));
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        // 8) 介绍页「详情」说明面板：页内没有「进入」，只能 B 关掉再上移对准。
        if screen == S::None && brain::is_intro_detail_panel(ctx.ocr) {
            if self.intro_enter_tries < brain::INTRO_ENTER_TRIES_BEFORE_NUDGE {
                self.intro_enter_tries = brain::INTRO_ENTER_TRIES_BEFORE_NUDGE;
            }
            self.warn(
                "打开的是介绍页「详情」说明面板（页内无「进入」按钮），B 关闭回介绍页，\
                 下一轮先上移把光标对准「进入」",
            );
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        // 9) 球队流程：确认弹窗 → 地区 → 球队。
        //
        // ★选择页的计数**不能**在处理完就清零：`decide_pick_step` 靠
        // `pick_random_pressed` 记住「本页已经随机过一次」。每拍都清，就会变成
        // 「每帧按一次 Y」——用户 2026-11-08 明确说过「随机点一次就行了」。
        // 换页由 `handle_team_pick` 里的 `pick_page` 判定重置。
        if screen == S::TeamConfirm {
            let out = self.handle_team_confirm();
            return Some(out);
        }
        self.team_confirm_attempts = 0;
        if matches!(screen, S::RegionSelect | S::TeamSelect) {
            return Some(self.handle_team_pick(screen, ctx, frame));
        }
        self.pick_page = None;

        // 10) 难度页：★先于盖层弹窗门控。
        if screen == S::EventDifficulty {
            return Some(self.handle_event_difficulty(ctx, frame));
        }

        None
    }

    fn handle_player_card_restrict(&mut self) -> StepOutcome {
        if self.squad_popup_presses >= MAX_SQUAD_POPUP_PRESSES {
            self.squad_popup_presses = 0;
            self.warn("「球员卡限制」弹窗连按 A 未消失，暂停 5s 回屏幕驱动重判");
            self.set_phase(WkPhase::Flow);
            return self.wait(5000);
        }
        self.squad_popup_presses += 1;
        self.attempts = 0;
        self.info(format!(
            "入场弹窗「球员卡限制」（第 {} 次）：A 确认关闭",
            self.squad_popup_presses
        ));
        self.begin_one(ActionKind::Confirm, 2200)
    }

    fn handle_match_plan_invalid(&mut self) -> StepOutcome {
        if self.plan_invalid_presses >= MAX_PLAN_INVALID_PRESSES {
            self.plan_invalid_presses = 0;
            self.warn("赛后弹窗「无法进行比赛」连按 A 未消失，暂停 5s 回屏幕驱动重判");
            self.set_phase(WkPhase::Flow);
            return self.wait(5000);
        }
        self.plan_invalid_presses += 1;
        self.info(format!(
            "赛后弹窗「无法进行比赛」（第 {} 次）：A 继续，随后按红点检查比赛计划",
            self.plan_invalid_presses
        ));
        self.set_phase(WkPhase::MatchPlanSetup);
        self.plan_step = PlanStep::Waiting;
        self.begin_one(ActionKind::Confirm, 2200)
    }

    fn handle_challenge_unlock_popup(&mut self) -> StepOutcome {
        if self.unlock_popup_presses >= MAX_UNLOCK_POPUP_PRESSES {
            self.unlock_popup_presses = 0;
            self.warn("解锁弹窗连按 A 未消失，暂停 5s 回屏幕驱动重判");
            self.set_phase(WkPhase::Flow);
            return self.wait(5000);
        }
        self.unlock_popup_presses += 1;
        if !self.challenge_mode {
            self.challenge_mode = true;
            self.success("检测到挑战解锁弹窗：确认本活动为挑战活动，进入挑战子流程");
        }
        self.info(format!(
            "「挑战已解锁」弹窗盖在清单上（第 {} 次）：A 确认关闭，关闭后重新归位扫描",
            self.unlock_popup_presses
        ));
        self.set_phase(WkPhase::ChallengeList);
        self.begin_one(ActionKind::Confirm, 2200)
    }

    /// 完成态主页：拉黑槽位 → 回列表换下一个。
    fn retire_completed_event(&mut self) -> StepOutcome {
        if self.completed_retreats >= MAX_COMPLETED_RETREATS {
            self.warn(
                "完成态主页连续 B 5 次未退出，按用户规则直接结束本周活动（接力/停止）",
            );
            return self.finish_all_events();
        }
        self.completed_retreats += 1;
        let slot = self.slot_index;
        if self.done_slots.insert(slot) {
            self.success(format!(
                "主页「活动已完成」（赛程已全部打完），退出该活动不再开赛：拉黑槽位 {} → B 回活动列表",
                slot + 1
            ));
        } else {
            self.info(format!(
                "完成态主页（槽位 {} 已拉黑），B 退出活动（第 {} 次）",
                slot + 1,
                self.completed_retreats
            ));
        }
        self.set_phase(WkPhase::Retreating);
        self.begin_one(ActionKind::Back, 2200)
    }
}

// ===========================================================================
// 阶段分派
// ===========================================================================

impl WeeklyEvent {
    fn handle_phase(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        match self.phase {
            WkPhase::Flow => self.phase_flow(screen, ctx, frame),
            WkPhase::IntroPopups => self.phase_intro(screen, ctx, frame),
            WkPhase::AtHome => self.phase_at_home(screen, ctx, frame),
            WkPhase::Settings => self.phase_settings(screen, ctx, frame),
            WkPhase::LevelDropdown => self.phase_level_dropdown(screen, ctx, frame),
            WkPhase::LaunchReady => self.phase_launch_ready(screen, ctx, frame),
            WkPhase::MatchPlanSetup => self.phase_match_plan(screen, ctx, frame),
            WkPhase::Retreating => self.phase_retreating(screen, ctx),
            WkPhase::ChallengeList => self.phase_challenge_list(screen, ctx, frame),
            WkPhase::ChallengeRetreat => self.phase_challenge_retreat(screen, ctx),
            WkPhase::Handoff => self.phase_handoff(screen, ctx),
        }
    }

    // -----------------------------------------------------------------------
    // Flow：找门
    // -----------------------------------------------------------------------
    fn phase_flow(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;

        // 扫磁贴时误进了大活动页第 1 格「锦标赛」：B 退回比赛页改试下一格。
        if self.hub_step > 0 && screen == S::EventIntro && brain::is_tournament_page(ctx.ocr) {
            self.warn(
                "打开的是大活动页第 1 格「锦标赛」页面（不是活动介绍页），B 退回比赛页改试下一格",
            );
            return Some(self.begin_one(ActionKind::Back, 2400));
        }

        match screen {
            S::EventsList => {
                return Some(self.enter_next_event(ctx, frame));
            }
            S::EventIntro | S::EntryPopup => {
                if self.done_slots.contains(&self.slot_index) {
                    self.blacklist_escape += 1;
                    if self.blacklist_escape > 3 {
                        self.blacklist_escape = 0;
                        self.challenge_mode = false;
                        self.slot_index += 1;
                        self.warn(format!(
                            "已拉黑槽位 {} 仍停在介绍页，强制顺延改刷槽位 {}",
                            self.slot_index,
                            self.slot_index + 1
                        ));
                    } else {
                        self.warn(format!(
                            "已拉黑槽位 {} 的介绍页，B 退出不重进",
                            self.slot_index + 1
                        ));
                    }
                    return Some(self.begin_one(ActionKind::Back, 2200));
                }
                self.hub_step = 0;
                self.hub_round = 0;
                self.set_phase(WkPhase::IntroPopups);
                if screen == S::EventIntro {
                    return Some(self.press_intro_enter(ctx, frame));
                }
                return Some(self.handle_popup(ctx, "入场弹窗"));
            }
            S::EventHome | S::TeamEffortHome => {
                self.hub_step = 0;
                self.hub_round = 0;
                if self.streak < 1 {
                    return Some(self.wait(800));
                }
                self.set_phase(WkPhase::AtHome);
                return Some(self.wait(600));
            }
            S::EventSettings => {
                self.hub_step = 0;
                self.hub_round = 0;
                self.set_phase(WkPhase::Settings);
                return Some(self.wait(800));
            }
            S::ChallengeList => {
                self.hub_step = 0;
                self.hub_round = 0;
                return Some(self.enter_challenge_list_phase());
            }
            _ => {}
        }

        // 主菜单：共享阶梯负责下×5 + 磁贴定位 + A；这里只加「多轮无效就 B」的逃生。
        //
        // ★门控只看 OCR，不看 `ctx.screen`：共享分类对「主菜单 vs 比赛页」只有
        // 一个 `MatchMenu/MatchHub` 档，新主页改成 7 磁贴后分类还会飘（实机
        // 2026-12-05：`Screen::MatchHub` 落在主菜单上），用 `Screen` 当门必然漏抓。
        // 两页靠 OCR 天然互斥：比赛页底部被磁贴行占满、卡行固定标签一个都读不到，
        // `find_main_menu_match_offset` 恒 `None`；主菜单的磁贴标题也一个都不在
        // `TITLES` 里。`ladder.rs` / `myleague.rs` 早就是这个判法，这里对齐。
        if let Some(offset) = hub_tile::find_main_menu_match_offset(ctx.ocr) {
            if self.streak >= NAV_ESCAPE_STREAK && (self.streak - NAV_ESCAPE_STREAK) % 5 == 0 {
                self.warn("主菜单导航多轮无效，B 清盖层/回上级重试");
                return Some(self.begin_one(ActionKind::Back, 2400));
            }
            // 主菜单开赛序列：下×3 → 左×5 → 右×offset → A（共享构造器，减少冗余连按）。
            let seq = hub_tile::main_menu_match_seq(offset);
            let cur_screen = self.queue_screen;
            let allowed = if hub_tile::MENU_HUB_SCREENS.contains(&cur_screen) {
                hub_tile::MENU_HUB_SCREENS.as_slice()
            } else {
                std::slice::from_ref(&cur_screen)
            };
            self.info(format!(
                "主菜单导航：下×{}→左×{}→右×{offset}→A（OCR 定位比赛在第 {} 格）",
                hub_tile::MAIN_MENU_DOWN_SAT,
                hub_tile::MAIN_MENU_LEFT_SAT,
                offset + 1
            ));
            return Some(self.begin_on(allowed, &seq, 3000));
        }

        // 比赛页：扫活动磁贴。
        //
        // ★这里原来还挂着 `ctx.screen == Screen::MainMenu`，而比赛页被判成
        // `Screen::MatchHub`，于是整段永不接管 —— 模块既不按方向键也不按 A，引擎
        // 只好走共享决策的 `StartMatch`（映射成 A），每 `retap_after_ms`（1.5s）
        // 打在当前焦点卡上。表现就是用户报的「进入比赛模块后无动作」（2026-12-05）。
        // 判法改成纯 OCR：磁贴行能认出 ≥2 枚标题（锦标赛 / 活动 / eFootball™联赛）即为比赛页。
        if hub_tile::visible_title_count(ctx.ocr) >= 2 {
            // ★原来是 wait(5000) 的无限等 —— 旧门下不可达，去掉门后就变成真·卡死。
            // 现在照 ladder.rs 的 NavEscapeStreak 周期 B 一次，退回主菜单重进。
            if self.streak >= NAV_ESCAPE_STREAK && (self.streak - NAV_ESCAPE_STREAK) % 5 == 0 {
                self.warn("比赛页停留过久，B 退回主菜单重进（重进后光标回默认位）");
                self.hub_step = 0;
                return Some(self.begin_one(ActionKind::Back, 2500));
            }
            if self.hub_step > 3 {
                self.hub_round += 1;
                if self.hub_round > 2 {
                    self.error("比赛页多轮未进入活动板块，暂停 30s 后重扫");
                    self.hub_step = 0;
                    self.hub_round = 0;
                    return Some(self.wait(30000));
                }
                self.warn("活动板块扫描一轮未中，B 退出由主菜单重进（重进后光标回默认位）");
                self.hub_step = 0;
                return Some(self.begin_one(ActionKind::Back, 2500));
            }
            let target = if self.hub_step == 0 {
                hub_tile::find_tile_offset(ctx.ocr, "活动")
            } else {
                None
            };
            let start_slot = target.unwrap_or(self.hub_step as usize);
            let (focused, seq) = hub_tile::hub_nav_seq(ctx.ocr, frame, "活动", start_slot);
            if focused {
                self.info("比赛页：焦点已在「活动」磁贴，直接按 A 进入（跳过重复归位）");
            } else if let Some(off) = target {
                self.info(format!(
                    "比赛页：磁贴行识别到「活动」在第 {} 格（第 1 格是锦标赛，跳过不按）\
                     → 左×{}后右×{} → A",
                    off + 1,
                    hub_tile::HUB_LEFT_SAT,
                    off
                ));
            } else {
                self.info(format!(
                    "比赛页：左×{}后右×{start_slot} → A（试第 {}/4 格找活动板块）",
                    hub_tile::HUB_LEFT_SAT,
                    start_slot + 1
                ));
            }
            self.hub_step = start_slot as u32 + 1;
            let cur_screen = self.queue_screen;
            let allowed = if hub_tile::MENU_HUB_SCREENS.contains(&cur_screen) {
                hub_tile::MENU_HUB_SCREENS.as_slice()
            } else {
                std::slice::from_ref(&cur_screen)
            };
            return Some(self.begin_on(allowed, &seq, 2800));
        }

        // 单键弹窗（`HasConfirm`）：★必须清零 hub_step，否则残留计数会让
        // B 在弹窗上反复空转（2026-11-09 夜间事故：单键弹窗按 B 空转 6 小时）。
        if screen == S::None && ctx.screen == Screen::HasConfirm {
            self.hub_step = 0;
            self.hub_round = 0;
            return Some(self.handle_popup(ctx, "弹窗"));
        }

        // 扫格途中进了别的板块页。
        if self.hub_step > 0 && screen == S::None {
            self.info("打开的是其他板块页面，B 退回比赛页继续扫描");
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        None
    }

    /// 活动列表：复位计数 → 回调最左 → 找下一个未完成槽位 → 进。
    fn enter_next_event(&mut self, ctx: &ModuleContext<'_>, frame: Frame<'_>) -> StepOutcome {
        self.hub_step = 0;
        self.hub_round = 0;
        self.blacklist_escape = 0;
        self.launch_nudge = 0;
        self.focus_miss_at_advice = false;
        self.plan_fix_attempts = 0;
        self.completed_retreats = 0;

        let slot = self.resolve_next_event_slot(ctx, frame);
        if slot >= MAX_ACTIVITY_SLOTS {
            return self.finish_all_events();
        }
        self.slot_index = slot;
        self.journey_slot = (slot < 3 && journey_card(ctx, slot)).then_some(slot);
        // 页签行 → 卡行 → 饱和最左 → 右移到位 → A。
        let mut seq = vec![ActionKind::Down];
        seq.extend(Self::rep(ActionKind::Left, hub_tile::HUB_LEFT_SAT as u32));
        seq.extend(Self::rep(ActionKind::Right, slot as u32));
        seq.push(ActionKind::Confirm);
        self.info(format!("活动列表：进入槽位 {}", slot + 1));
        self.set_phase(WkPhase::IntroPopups);
        if hub_tile::MENU_HUB_SCREENS.contains(&ctx.screen) {
            self.begin_on(&hub_tile::MENU_HUB_SCREENS, &seq, 2800)
        } else {
            self.begin(&seq, 2800)
        }
    }

    /// 从当前槽位往后找第一张「既没拉黑、也没打勾」的卡。
    ///
    /// 打勾的卡顺手记进 `done_slots` —— 与 C# 一致（`ResolveNextEventSlot` 的
    /// `onGreenCheck` 回调）。
    fn resolve_next_event_slot(&mut self, ctx: &ModuleContext<'_>, frame: Frame<'_>) -> usize {
        let mut slot = self.slot_index;
        let mut marks: Vec<usize> = Vec::new();
        while slot < MAX_ACTIVITY_SLOTS {
            let blacklisted = self.done_slots.contains(&slot);
            let green = slot < 3 && !blacklisted && !journey_card(ctx, slot) && brain::detect_green_check(frame, slot);
            let marked = slot < 3 && event_mark(ctx, slot);
            if !blacklisted && !green && !marked {
                break;
            }
            if green {
                marks.push(slot);
            }
            slot += 1;
        }
        for m in marks {
            if self.done_slots.insert(m) {
                self.info(format!("活动列表：槽位 {} 卡右上角绿勾（已完成），跳过", m + 1));
            }
        }
        slot
    }

    /// 可见槽位全部刷完：有接力配置就交给目标模块，否则结束会话。
    fn finish_all_events(&mut self) -> StepOutcome {
        self.success("可见活动槽位已全部刷完（完成或跳过）");
        if !self.after_complete_module().is_empty() {
            self.set_phase(WkPhase::Handoff);
            self.info("已配置全部完成后接力，B 退回比赛页后交给目标模块");
            return self.begin_one(ActionKind::Back, 2200);
        }
        StepOutcome::Done("周活动挂机结束".into())
    }

    /// 接力目标模块 id（`Weekly.AfterCompleteModule`）。
    ///
    /// 每一步开头从 `ModuleContext.config` 刷新一次缓存：`finish_all_events`
    /// 与 `retire_completed_event` 是在拦截层深处被调的，没有 `ctx` 可传；
    /// 每拍刷新的代价是一个 `String` 克隆，比给整条调用链加参数便宜也少改动。
    fn after_complete_module(&self) -> &str {
        &self.handoff_target
    }

    // -----------------------------------------------------------------------
    // IntroPopups
    // -----------------------------------------------------------------------
    fn phase_intro(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;
        match screen {
            S::EventHome | S::TeamEffortHome => {
                self.intro_enter_tries = 0;
                self.intro_stuck_flagged = false;
                self.set_phase(WkPhase::AtHome);
                return Some(self.wait(600));
            }
            S::EventsList => {
                self.set_phase(WkPhase::Flow);
                return Some(self.wait(800));
            }
            S::EventIntro => return Some(self.press_intro_enter(ctx, frame)),
            S::ChallengeList => return Some(self.enter_challenge_list_phase()),
            S::EntryPopup => return Some(self.handle_popup(ctx, "入场弹窗")),
            _ => {}
        }

        // 进来就已经在比赛 / 比赛中：直接回 Flow。
        if ctx.screen == Screen::InMatch || ctx.screen == Screen::FullTime {
            self.intro_enter_tries = 0;
            self.intro_stuck_flagged = false;
            self.set_phase(WkPhase::Flow);
            return None;
        }

        self.attempts += 1;
        if self.attempts > 15 {
            self.warn(format!(
                "介绍页/入场弹窗长时间未结束（{}），B 退回列表重试",
                screen.label()
            ));
            self.set_phase(WkPhase::Flow);
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        if self.attempts == 6 && !self.intro_stuck_flagged {
            self.intro_stuck_flagged = true;
            self.warn("介绍页推进受阻：已连按 A 六次页面未变，继续尝试（建议人工看一眼）");
        }
        if ctx
            .ocr
            .contains_any(&["下一步", "OK", "确认", "进入"])
        {
            return Some(self.press_confirm("入场推进"));
        }
        Some(self.wait(1500))
    }

    /// 介绍页推进（C# `PressIntroEnterAsync`）。
    fn press_intro_enter(&mut self, ctx: &ModuleContext<'_>, frame: Frame<'_>) -> StepOutcome {
        let focus = brain::detect_focused_intro_button(frame, ctx.ocr);
        let step = brain::decide_intro_entry(focus, self.intro_enter_tries);
        self.intro_enter_tries += 1;
        match step {
            WkIntroAction::PressEnter => {
                self.info(
                    "介绍页：光标在「进入」（白底高亮|聚焦探针未读出，按默认光标在「进入」）\
                     → 直接 A，不按方向键",
                );
                self.begin_one(ActionKind::Confirm, 2500)
            }
            WkIntroAction::UpThenEnter => {
                self.warn(format!(
                    "介绍页：光标在「详情」（第 {} 次尝试）→ 上×1 归位到「进入」后 A",
                    self.intro_enter_tries
                ));
                self.begin(&[ActionKind::Up, ActionKind::Confirm], 2600)
            }
        }
    }

    // -----------------------------------------------------------------------
    // AtHome
    // -----------------------------------------------------------------------
    fn phase_at_home(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;

        // 阵容挑战主页：跳过活动设置，直接开赛（完成态已在上游拦截里退出）。
        if screen == S::TeamEffortHome {
            if !self.squad_note_logged {
                self.squad_note_logged = true;
                self.info(
                    "主页：还有下一场比赛（完成态在上游拦截里退出），按规则跳过活动设置，\
                     直接前往比赛开始比赛",
                );
            }
            self.set_phase(WkPhase::LaunchReady);
            return Some(self.wait(400));
        }

        if self.challenge_mode || brain::is_challenge_card_home(ctx.ocr) {
            return Some(self.handle_challenge_card_home(screen, ctx, frame));
        }

        if screen != S::EventHome {
            self.set_phase(WkPhase::Flow);
            return Some(self.wait(600));
        }

        if journey_title(ctx.ocr, 0.04, 0.42, 0.02, 0.145) {
            self.journey_slot = Some(self.slot_index);
        }
        let journey = self.journey_slot == Some(self.slot_index);
        let complete = if journey {
            let Some(score) = journey_total(ctx.ocr) else {
                self.reward_seen = false;
                self.attempts += 1;
                if self.attempts >= 10 {
                    return Some(StepOutcome::Error("Long Journey 总活动积分无法确认，暂停开赛".into()));
                }
                return Some(self.wait(800));
            };
            self.info(format!("Long Journey 总活动积分 {score}/15000"));
            score >= 15_000
        } else {
            // 普通巡回活动的奖励图标也会落在绿色探针内，必须有明确文案。
            brain::is_main_reward_done(ctx.ocr, None)
        };
        if complete {
            if !self.reward_seen {
                self.reward_seen = true;
                return Some(self.wait(900));
            }
            let slot = self.slot_index;
            self.done_slots.insert(slot);
            self.success(format!(
                "活动（槽位 {}）连续两次确认{}，返回列表换下一个",
                slot + 1, if journey { "总活动积分达到 15000" } else { "获得的主要奖励" }
            ));
            self.set_phase(WkPhase::Retreating);
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        if !journey && !brain::main_reward_pending(ctx.ocr) && !self.probe_note_logged {
            self.probe_note_logged = true;
            self.info(
                "未读到明确的主要奖励完成文案，继续刷当前活动",
            );
        }

        self.set_phase(WkPhase::Settings);
        self.info("按 X 打开活动设置（核验赛事等级/自动控制/弹性）");
        Some(self.begin_one(ActionKind::X, 1800))
    }

    // -----------------------------------------------------------------------
    // Settings（单场）+ 挑战变体
    // -----------------------------------------------------------------------
    fn phase_settings(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;

        if screen == S::EventSettings && brain::is_event_settings_dropdown(ctx.ocr) {
            self.set_phase(WkPhase::LevelDropdown);
            return Some(self.handle_settings_dropdown(ctx, frame));
        }

        if screen == S::EventSettings {
            let s = brain::parse_activity_settings(ctx.ocr);
            if self.challenge_mode || ctx.ocr.joined_contains("完成的条件") {
                return Some(self.handle_challenge_settings(&s));
            }
            self.warn_unreadable(&s);

            self.attempts += 1;
            if self.attempts > 6 {
                self.warn("设置核验多轮未收敛，B 返回直接开赛");
                self.set_phase(WkPhase::LaunchReady);
                return Some(self.begin_one(ActionKind::Back, 2000));
            }

            let wanted = &ctx.config.event_level;

            // ① 赛事等级：读到了但不对 → 展开下拉改选（最多两次）。
            if let Some(level) = s.level.as_deref() {
                if !wanted.is_empty() && level != wanted {
                    if self.level_attempts < 2 {
                        self.level_attempts += 1;
                        self.info(format!(
                            "赛事等级 {level} → {wanted}：展开下拉（第 {} 次）",
                            self.level_attempts
                        ));
                        self.set_phase(WkPhase::LevelDropdown);
                        let mut seq = Self::rep(ActionKind::Up, 4);
                        seq.push(ActionKind::Confirm);
                        return Some(self.begin(&seq, 2200));
                    }
                    self.warn(format!(
                        "赛事等级设置未成功：想要「{wanted}」但游戏仍为「{level}」，\
                         本次按当前等级开赛（非配置等级）"
                    ));
                } else {
                    self.level_attempts = 0;
                }
            }

            // ② 自动控制必须开（强制项）。
            if s.auto_control == Some(false) {
                self.info("自动控制为关：上×4 归位 → 下×2 → A 改为开（强制项）");
                let mut seq = Self::rep(ActionKind::Up, 4);
                seq.extend(Self::rep(ActionKind::Down, 2));
                seq.push(ActionKind::Confirm);
                return Some(self.begin(&seq, 2000));
            }

            // ③ 弹性自动控制必须关（强制项）。
            if s.flexible_auto_control == Some(true) {
                self.info("弹性自动控制为开：上×4 归位 → 下×3 → A 改为关（强制项）");
                let mut seq = Self::rep(ActionKind::Up, 4);
                seq.extend(Self::rep(ActionKind::Down, 3));
                seq.push(ActionKind::Confirm);
                return Some(self.begin(&seq, 2000));
            }

            self.success("设置核验完成，B 返回主页开赛");
            self.set_phase(WkPhase::LaunchReady);
            return Some(self.begin_one(ActionKind::Back, 1800));
        }

        if screen == S::EventHome {
            self.attempts += 1;
            if self.attempts <= 2 {
                self.warn("活动设置未打开，重按 X");
                return Some(self.begin_one(ActionKind::X, 1800));
            }
            self.warn("活动设置打不开，跳过核验直接开赛");
            self.set_phase(WkPhase::LaunchReady);
            return Some(self.wait(600));
        }

        if screen == S::EntryPopup {
            return Some(self.press_confirm("设置层弹窗：确认"));
        }

        if ctx.screen == Screen::HasConfirm {
            self.set_phase(WkPhase::IntroPopups);
            return Some(self.press_confirm("设置层弹窗：确认"));
        }

        self.attempts += 1;
        if self.attempts > 4 {
            self.set_phase(WkPhase::Flow);
            return Some(self.wait(600));
        }
        Some(self.wait(1200))
    }

    fn warn_unreadable(&mut self, s: &brain::WkActivitySettings) {
        let mut missing: Vec<&str> = Vec::new();
        if s.level.is_none() {
            missing.push("赛事等级");
        }
        if s.auto_control.is_none() {
            missing.push("自动控制");
        }
        if s.flexible_auto_control.is_none() {
            missing.push("弹性自动控制");
        }
        if !missing.is_empty() {
            self.warn(format!(
                "设置项未读出（{}），保守跳过不按键",
                missing.join("、")
            ));
        }
    }

    /// 挑战卡的设置核验：挑战卡没有难度，只核验自动控制与弹性。
    fn handle_challenge_settings(&mut self, s: &brain::WkActivitySettings) -> StepOutcome {
        self.warn_unreadable(s);
        self.attempts += 1;
        if self.attempts > 6 {
            self.warn("设置核验多轮未收敛，B 返回直接开赛");
            self.set_phase(WkPhase::LaunchReady);
            return self.begin_one(ActionKind::Back, 2000);
        }
        if s.auto_control == Some(false) {
            self.info("自动控制为关：上×4 归位 → A 改为开（强制项）");
            let mut seq = Self::rep(ActionKind::Up, 4);
            seq.push(ActionKind::Confirm);
            return self.begin(&seq, 2000);
        }
        if s.flexible_auto_control == Some(true) {
            self.info("弹性自动控制为开：上×4 归位 → 下×1 → A 改为关（强制项）");
            let mut seq = Self::rep(ActionKind::Up, 4);
            seq.push(ActionKind::Down);
            seq.push(ActionKind::Confirm);
            return self.begin(&seq, 2000);
        }
        self.success("设置核验完成，B 返回卡详情页开赛");
        self.set_phase(WkPhase::LaunchReady);
        self.begin_one(ActionKind::Back, 1800)
    }

    // -----------------------------------------------------------------------
    // LevelDropdown
    // -----------------------------------------------------------------------
    fn phase_level_dropdown(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;
        if brain::is_event_settings_dropdown(ctx.ocr) {
            return Some(self.handle_settings_dropdown(ctx, frame));
        }
        if screen == S::EventDifficulty {
            return Some(self.handle_level_options(ctx, frame));
        }
        self.attempts += 1;
        if self.attempts > 3 {
            self.warn(
                "赛事等级下拉样式未识别，B 收起（等级保持游戏当前值，待校准截图）",
            );
            self.set_phase(WkPhase::Settings);
            return Some(self.begin_one(ActionKind::Back, 1800));
        }
        Some(self.wait(1000))
    }

    /// 设置浮层里的下拉：读完当前项 → 算步数 → 上下移动 → 复核。
    fn handle_settings_dropdown(
        &mut self,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        let wanted = ctx.config.event_level.trim().to_string();
        let focused = brain::detect_dropdown_focused_level(frame, ctx.ocr);
        let checked = brain::detect_dropdown_checked_level(frame, ctx.ocr);
        let current = focused.clone().or_else(|| checked.clone());

        let Some(current) = current else {
            self.warn("赛事等级下拉当前项未读出（焦点/勾选都读不到），B 收起");
            self.set_phase(WkPhase::Settings);
            return self.begin_one(ActionKind::Back, 1800);
        };
        if wanted.is_empty() || !brain::LEVELS.contains(&wanted.as_str()) {
            self.warn(format!(
                "配置的赛事等级「{wanted}」不在难度表内，B 收起（保持游戏当前值）"
            ));
            self.set_phase(WkPhase::Settings);
            return self.begin_one(ActionKind::Back, 1800);
        }
        if current == wanted {
            self.success(format!("赛事等级下拉：焦点已在「{wanted}」，A 确认选中"));
            self.set_phase(WkPhase::Settings);
            return self.begin_one(ActionKind::Confirm, 1800);
        }
        self.dropdown_moves += 1;
        if self.dropdown_moves > 6 {
            self.warn(format!(
                "赛事等级下拉多次移位未对齐「{wanted}」（当前「{current}」），B 收起"
            ));
            self.set_phase(WkPhase::Settings);
            return self.begin_one(ActionKind::Back, 1800);
        }
        let delta = brain::compute_dropdown_step_delta(ctx.ocr, &current, &wanted);
        if delta == 0 {
            self.info(format!("步距为 0（当前「{current}」），A 确认"));
            self.set_phase(WkPhase::Settings);
            return self.begin_one(ActionKind::Confirm, 1800);
        }
        self.attempts = 0;
        let dir = if delta > 0 {
            ActionKind::Down
        } else {
            ActionKind::Up
        };
        let steps = delta.unsigned_abs().clamp(1, 6);
        self.info(format!(
            "赛事等级下拉：{current} → {wanted}（{}×{steps}，下帧复核焦点）",
            if delta > 0 { "下" } else { "上" }
        ));
        let seq = Self::rep(dir, steps);
        self.begin(&seq, 900)
    }

    /// 难度整页列表（`MatchScreen.DifficultyPage` 走这里，不是下拉）。
    fn handle_level_options(&mut self, ctx: &ModuleContext<'_>, frame: Frame<'_>) -> StepOutcome {
        let wanted = ctx.config.event_level.trim().to_string();
        let options = brain::detect_dropdown_options(ctx.ocr);
        let selected = brain::detect_dropdown_checked_level(frame, ctx.ocr)
            .or_else(|| brain::detect_focused_difficulty(frame, ctx.ocr));
        self.set_phase(WkPhase::Settings);
        let Some(selected) = selected else {
            self.info("赛事等级下拉：所选读不出，直接确认");
            return self.begin_one(ActionKind::Confirm, 2500);
        };
        if wanted.is_empty() || !options.iter().any(|o| *o == wanted) {
            self.info(format!("赛事等级下拉：所选「{selected}」，直接确认"));
            return self.begin_one(ActionKind::Confirm, 2500);
        }
        if selected == wanted {
            self.success(format!("赛事等级已选「{wanted}」，A 确认"));
            return self.begin_one(ActionKind::Confirm, 2500);
        }
        let n = options.len() as u32;
        let k = options.iter().position(|o| *o == wanted).unwrap_or(0) as u32 + 1;
        let steps = (n + 1 - k).clamp(1, 8);
        self.info(format!(
            "赛事等级 {selected} → {wanted}（{n} 项第 {k} 行）：上×{steps} 勾选 → 下×{steps} 右×1 确认"
        ));
        let mut seq = Self::rep(ActionKind::Up, steps);
        seq.push(ActionKind::Confirm);
        seq.extend(Self::rep(ActionKind::Down, steps));
        seq.push(ActionKind::Right);
        seq.push(ActionKind::Confirm);
        self.begin(&seq, 3500)
    }

    // -----------------------------------------------------------------------
    // LaunchReady
    // -----------------------------------------------------------------------
    fn phase_launch_ready(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;
        if screen == S::EventSettings {
            self.warn("设置浮层未关闭，按 B 返回");
            return Some(self.begin_one(ActionKind::Back, 1800));
        }

        let on_home = matches!(screen, S::EventHome | S::TeamEffortHome)
            || (self.challenge_mode && brain::is_challenge_card_home(ctx.ocr));
        if !on_home {
            self.set_phase(WkPhase::Flow);
            return None;
        }

        // 比赛计划红点：得先修阵容，否则「前往比赛」只会弹「无法进行比赛」。
        if screen == S::TeamEffortHome && brain::detect_plan_badge(frame, ctx.ocr) {
            return Some(self.begin_match_plan_fix());
        }

        self.attempts += 1;
        if self.attempts > 4 {
            self.launch_nudge = 0;
            self.warn("前往比赛多次未生效，B 退回列表重新走流程");
            self.set_phase(WkPhase::Flow);
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        let mut seq: Vec<ActionKind> = Vec::new();
        match self.launch_nudge {
            0 => self.info("手柄 A：前往比赛"),
            1 if self.focus_miss_at_advice => {
                self.info("焦点不在前往比赛（落在左列「建议」上）：上×2 归位后 A");
                seq.extend(Self::rep(ActionKind::Up, 2));
            }
            1 => {
                self.info("焦点不在前往比赛（已落到比赛历史）：上×1 归位后 A");
                seq.push(ActionKind::Up);
            }
            2 => {
                self.info("左×2+上×2 归位后 A");
                seq.extend(Self::rep(ActionKind::Left, 2));
                seq.extend(Self::rep(ActionKind::Up, 2));
            }
            _ => {
                self.info("饱和归位（左×4+上×6）后 A");
                seq.extend(Self::rep(ActionKind::Left, 4));
                seq.extend(Self::rep(ActionKind::Up, 6));
            }
        }
        seq.push(ActionKind::Confirm);
        Some(self.begin(&seq, 3000))
    }

    // -----------------------------------------------------------------------
    // MatchPlanSetup
    // -----------------------------------------------------------------------
    fn phase_match_plan(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;
        if screen == S::EntryPopup || ctx.screen == Screen::HasConfirm {
            return Some(self.handle_popup(ctx, "比赛计划弹窗"));
        }
        match self.plan_step {
            PlanStep::Lineup => Some(self.plan_lineup(screen, ctx, frame)),
            PlanStep::Options => Some(self.plan_options(screen, ctx)),
            _ => Some(self.plan_waiting(screen, ctx, frame)),
        }
    }

    fn begin_match_plan_fix(&mut self) -> StepOutcome {
        if self.plan_fix_attempts >= MAX_PLAN_FIX_ATTEMPTS {
            self.error("比赛计划红色叹号连续 3 次未修好，停止挂机（请手动检查比赛计划）");
            return StepOutcome::Error("比赛计划失效修复失败".into());
        }
        self.plan_fix_attempts += 1;
        self.info(format!(
            "底栏「比赛计划」有红色叹号（第 {} 次修复）：Y 打开比赛计划",
            self.plan_fix_attempts
        ));
        self.set_phase(WkPhase::MatchPlanSetup);
        self.plan_step = PlanStep::Waiting;
        self.begin_one(ActionKind::Y, 2600)
    }

    fn abandon_plan_fix(&mut self, why: &str) -> StepOutcome {
        self.warn(format!("比赛计划修复中断（{why}），B 退回活动主页后重试"));
        self.plan_step = PlanStep::Open;
        self.plan_option_picked = false;
        self.set_phase(WkPhase::LaunchReady);
        self.begin_one(ActionKind::Back, 2400)
    }

    fn plan_waiting(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        use WkScreen as S;
        if screen == S::SquadLineupEdit {
            self.plan_step = PlanStep::Lineup;
            self.attempts = 0;
            return self.wait(900);
        }
        if screen == S::AutoConfigOptions {
            self.plan_step = PlanStep::Options;
            self.attempts = 0;
            return self.wait(900);
        }
        if screen == S::TeamEffortHome {
            if brain::detect_plan_badge(frame, ctx.ocr) {
                self.attempts += 1;
                if self.attempts > 3 {
                    return self.abandon_plan_fix("修完红点仍在");
                }
                self.warn(format!(
                    "比赛计划仍有红色叹号（第 {} 次）：再按 Y 重进修一次",
                    self.attempts
                ));
                return self.begin_one(ActionKind::Y, 2600);
            }
            self.success("比赛计划红色叹号已消失：回主页开下一场");
            self.plan_fix_attempts = 0;
            self.plan_step = PlanStep::Open;
            self.set_phase(WkPhase::LaunchReady);
            return self.wait(900);
        }
        self.attempts += 1;
        if screen == S::None {
            if self.attempts > 4 {
                return self.abandon_plan_fix("B 退不回活动主页");
            }
            self.info("停在比赛计划周边页面：B 退回活动主页");
            return self.begin_one(ActionKind::Back, 2200);
        }
        if self.plan_step == PlanStep::Open {
            if self.attempts > 4 {
                return self.abandon_plan_fix("Y 没打开比赛计划");
            }
            self.info(format!("Y 打开比赛计划（第 {} 次）", self.attempts));
            self.plan_step = PlanStep::Waiting;
            return self.begin_one(ActionKind::Y, 2600);
        }
        if self.attempts > 8 {
            return self.abandon_plan_fix("停在未识别界面");
        }
        self.wait(1200)
    }

    fn plan_lineup(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        use WkScreen as S;
        if screen == S::AutoConfigOptions {
            self.plan_step = PlanStep::Options;
            self.attempts = 0;
            return self.wait(900);
        }
        if screen == S::TeamEffortHome {
            self.plan_step = PlanStep::Waiting;
            self.attempts = 0;
            return self.wait(900);
        }
        if screen != S::SquadLineupEdit {
            self.attempts += 1;
            if self.attempts > 8 {
                return self.abandon_plan_fix("阵容页不可见");
            }
            return self.wait(1000);
        }
        self.attempts += 1;
        if self.attempts > 16 {
            return self.abandon_plan_fix("阵容页导航未到位（侧边栏没走到自动配置球员）");
        }
        let focus = brain::detect_focused_sidebar_item(frame, ctx.ocr);
        match focus.as_deref() {
            Some("自动配置球员") => {
                self.info("侧边栏已聚焦「自动配置球员」：A 下一步（打开自动配置选项）");
                self.plan_step = PlanStep::Options;
                self.plan_option_picked = false;
                self.attempts = 0;
                self.plan_blind_step = 0;
                self.begin_one(ActionKind::Confirm, 2400)
            }
            Some(other) => {
                self.plan_blind_step = 0;
                self.info(format!("侧边栏焦点「{other}」：下×1（目标：自动配置球员）"));
                self.begin_one(ActionKind::Down, 1100)
            }
            None => match self.plan_blind_step {
                0 => {
                    self.plan_blind_step = 1;
                    self.info(
                        "焦点还在阵容板上（侧边栏无白底高亮行）：左×6 饱和进左列侧边栏\
                         （到头多按无害）",
                    );
                    let seq = Self::rep(ActionKind::Left, 6);
                    self.begin(&seq, 1200)
                }
                1 => {
                    self.plan_blind_step = 2;
                    self.warn(
                        "侧边栏高亮探针读不出：上×5 饱和到最顶「战术」再下移（到头多按无害）",
                    );
                    let seq = Self::rep(ActionKind::Up, 5);
                    self.begin(&seq, 1100)
                }
                2 => {
                    self.plan_blind_step = 3;
                    self.info("「战术」→ 下×4 落到最后一项「自动配置球员」");
                    let seq = Self::rep(ActionKind::Down, 4);
                    self.begin(&seq, 1100)
                }
                _ => {
                    self.plan_blind_step = 0;
                    self.info(
                        "盲走到位（战术→球队→替补球员→后备球员→自动配置球员）：A 下一步",
                    );
                    self.plan_step = PlanStep::Options;
                    self.plan_option_picked = false;
                    self.attempts = 0;
                    self.begin_one(ActionKind::Confirm, 2400)
                }
            },
        }
    }

    fn plan_options(&mut self, screen: WkScreen, _ctx: &ModuleContext<'_>) -> StepOutcome {
        use WkScreen as S;
        if screen == S::AutoConfigOptions {
            self.attempts += 1;
            if self.attempts > 5 {
                return self.abandon_plan_fix("自动配置选项弹窗未推进");
            }
            if !self.plan_option_picked {
                self.plan_option_picked = true;
                self.info("自动配置选项：下×1 选中「重视能力值」→ A 下一步");
                return self.begin(&[ActionKind::Down, ActionKind::Confirm], 2800);
            }
            self.info("选项弹窗仍在（光标可能已在「重视能力值」上）：直接 A");
            return self.begin_one(ActionKind::Confirm, 2600);
        }
        if screen == S::SquadLineupEdit {
            self.success("自动配置已执行（阵容已重排）：B 完成退出比赛计划");
            self.plan_step = PlanStep::Waiting;
            self.attempts = 0;
            return self.begin_one(ActionKind::Back, 2800);
        }
        if screen == S::TeamEffortHome {
            self.plan_step = PlanStep::Waiting;
            self.attempts = 0;
            return self.wait(900);
        }
        self.attempts += 1;
        if self.attempts > 8 {
            return self.abandon_plan_fix("选项确认后未回到编辑页");
        }
        self.wait(1000)
    }

    // -----------------------------------------------------------------------
    // Retreating
    // -----------------------------------------------------------------------
    fn phase_retreating(&mut self, screen: WkScreen, _ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        use WkScreen as S;
        if screen == S::EventsList {
            self.slot_index += 1;
            self.set_phase(WkPhase::Flow);
            self.info(format!("已返回活动列表，改刷槽位 {}", self.slot_index + 1));
            return Some(self.wait(800));
        }
        if matches!(screen, S::EventHome | S::EventIntro | S::TeamEffortHome) {
            self.attempts += 1;
            if self.attempts <= 3 {
                return Some(self.begin_one(ActionKind::Back, 2200));
            }
            self.set_phase(WkPhase::Flow);
            return Some(self.wait(800));
        }
        if screen == S::EntryPopup {
            return Some(self.press_confirm("返回途中弹窗：确认"));
        }
        self.attempts += 1;
        if self.attempts > 5 {
            self.set_phase(WkPhase::Flow);
        }
        Some(self.wait(1500))
    }

    // -----------------------------------------------------------------------
    // 挑战子流程
    // -----------------------------------------------------------------------
    fn enter_challenge_list_phase(&mut self) -> StepOutcome {
        self.hub_step = 0;
        self.hub_round = 0;
        if self.done_slots.contains(&self.slot_index) {
            self.ch_retreat_reenter = false;
            self.ch_retreat_blacklist = true;
            self.ch_stuck_bouts += 1;
            if self.ch_stuck_bouts > 8 {
                self.error("已放弃的挑战活动清单反复弹回，退出受阻，停止挂机");
                return StepOutcome::Error("挑战活动清单反复弹回".into());
            }
            self.warn("已放弃的挑战活动清单仍在屏上，B 继续退出");
            self.set_phase(WkPhase::ChallengeRetreat);
            return self.begin_one(ActionKind::Back, 2200);
        }
        if !self.challenge_mode {
            self.success("检测到挑战清单：进入挑战子流程（逐卡挑战，卡难度固定不可选）");
        }
        self.challenge_mode = true;
        self.set_phase(WkPhase::ChallengeList);
        self.wait(1500)
    }

    fn reset_challenge_target_recovery(&mut self) {
        self.ch_missing = 0;
        self.ch_focus_unclear = 0;
        self.ch_focus_adjusts = 0;
        self.ch_window_lefts = 0;
        self.ch_recovery_budget = 0;
        self.ch_inferred_confirmed = None;
        self.ch_pending_confirm = None;
        self.ch_pending_confirm_refreshed = false;
        self.ch_last_window_min = None;
        self.ch_last_focus_sig = None;
        self.ch_no_progress_steps = 0;
    }

    fn challenge_focus(&self, ctx: &ModuleContext<'_>, frame: Frame<'_>) -> brain::WkChallengeFocus {
        use bot_engine::DetClass::{DialogBox, FocusRing};
        use brain::WkChallengeFocus as F;

        let dialog_occluded = ctx.dets.iter().any(|d| {
            d.class == DialogBox
                && d.score >= 0.55
                && (0.20..=0.80).contains(&d.cx())
                && (0.20..=0.85).contains(&d.cy())
        });
        if dialog_occluded {
            return F::Occluded;
        }

        let mut ring_scores = [0.0f32; 2];
        for d in ctx.dets {
            if d.class != FocusRing || d.score < 0.55 || !(0.14..=0.85).contains(&d.cy()) {
                continue;
            }
            for slot in 0..brain::CHALLENGE_SLOT_RIGHTS.len() {
                if let Some((left, right)) = brain::challenge_slot_bounds(slot) {
                    if (left as f32..=right as f32).contains(&d.cx()) && d.score > ring_scores[slot]
                    {
                        ring_scores[slot] = d.score;
                    }
                }
            }
        }
        let det_slot = match (ring_scores[0] >= 0.55, ring_scores[1] >= 0.55) {
            (true, true) => return F::Ambiguous,
            (true, false) => Some((0usize, ring_scores[0])),
            (false, true) => Some((1usize, ring_scores[1])),
            (false, false) => None,
        };

        let (pixel_focus, pixel_conflict) = brain::detect_challenge_slot_focus_detail(frame);
        match (pixel_focus, det_slot) {
            (F::Occluded, _) => F::Occluded,
            (F::Slot(p), Some((d, _))) if p == d => F::Slot(p),
            (F::Slot(_), Some(_)) => F::Ambiguous,
            (F::Slot(p), None) => F::Slot(p),
            (F::Unavailable, Some((d, _))) => F::Slot(d),
            (F::Unavailable, None) => F::Unavailable,
            (F::Ambiguous, Some((d, score)))
                if !pixel_conflict
                    && score >= 0.65
                    && brain::challenge_slot_has_card_surface(frame, d) =>
            {
                F::Slot(d)
            }
            (F::Ambiguous, _) => F::Ambiguous,
        }
    }

    fn abort_challenge_list(&mut self, tag: &str, reason: String) -> StepOutcome {
        self.warn(reason.clone());
        self.effects.push(SideEffect::Capture {
            tag: tag.into(),
            reason,
        });
        self.ch_retreat_blacklist = true;
        self.ch_retreat_reenter = false;
        let slot = self.slot_index;
        self.done_slots.insert(slot);
        self.ch_stuck_bouts = 0;
        self.error(format!(
            "卡 {} 挑战清单状态无法安全确证，放弃本活动（拉黑槽位 {}）",
            self.ch_scan,
            slot + 1
        ));
        self.set_phase(WkPhase::ChallengeRetreat);
        self.begin_one(ActionKind::Back, 2200)
    }

    fn phase_challenge_list(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> Option<StepOutcome> {
        use brain::WkChallengeFocus as F;
        use WkScreen as S;
        match screen {
            S::EventHome => {
                self.ch_reentry = 0;
                self.ch_pending_confirm = None;
                self.ch_pending_confirm_refreshed = false;
                self.set_phase(WkPhase::AtHome);
                return Some(self.wait(600));
            }
            S::EventSettings => {
                self.set_phase(WkPhase::Settings);
                return Some(self.wait(800));
            }
            S::EventsList => {
                self.challenge_mode = false;
                self.set_phase(WkPhase::Flow);
                return Some(self.wait(800));
            }
            S::EntryPopup => {
                self.attempts += 1;
                if self.attempts > 6 {
                    self.set_phase(WkPhase::Flow);
                    return Some(self.wait(600));
                }
                return Some(self.handle_popup(ctx, "挑战清单弹窗"));
            }
            S::ChallengeList => {}
            _ => {
                self.attempts += 1;
                if self.attempts > 10 {
                    self.set_phase(WkPhase::Flow);
                    return Some(self.wait(600));
                }
                return Some(self.wait(1200));
            }
        }

        self.unlock_popup_presses = 0;

        let focus = self.challenge_focus(ctx, frame);
        if focus == F::Occluded {
            self.ch_focus_unclear += 1;
            self.ch_recovery_budget += 1;
            if self.ch_focus_unclear > MAX_CHALLENGE_FOCUS_RETRIES
                || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
            {
                let reason = format!(
                    "挑战清单持续被弹窗遮挡（目标卡 {}，OCR {} 词）",
                    self.ch_scan,
                    ctx.ocr.words.len()
                );
                return Some(self.abort_challenge_list("challenge-occluded", reason));
            }
            self.effects.push(SideEffect::RefreshNavigation);
            self.warn(format!(
                "挑战清单疑似被弹窗遮挡（第 {}/{} 次），暂停按键等待刷新",
                self.ch_focus_unclear, MAX_CHALLENGE_FOCUS_RETRIES
            ));
            return Some(self.wait(1000));
        }

        if !self.ch_scan_ready {
            self.ch_scan_ready = true;
            self.ch_scan = 1;
            self.ch_cursor_done = false;
            self.ch_moved_right = false;
            self.ch_homings += 1;
            self.reset_challenge_target_recovery();
            self.info("挑战清单：饱和左移归位到第 1 张卡");
            let seq = Self::rep(ActionKind::Left, 6);
            return Some(self.begin(&seq, 1500));
        }

        let cards = brain::scan_challenge_cards(ctx.ocr, frame);
        let visible: Vec<_> = cards.iter().map(|c| (c.index, c.slot)).collect();
        let target = brain::resolve_challenge_target(ctx.ocr, frame, &cards, self.ch_scan, focus);
        let (cur, inferred_anchor) = match target {
            brain::WkChallengeRecover::Direct(c) => (c, None),
            brain::WkChallengeRecover::Inferred { card, anchor_index } => (card, Some(anchor_index)),
            brain::WkChallengeRecover::Conflict => {
                self.ch_inferred_confirmed = None;
                self.ch_missing += 1;
                self.ch_recovery_budget += 1;
                if self.ch_missing > MAX_CHALLENGE_FOCUS_RETRIES
                    || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
                {
                    let reason = format!(
                        "挑战清单卡号冲突（目标卡 {}，可见 {visible:?}，焦点 {focus:?}）",
                        self.ch_scan
                    );
                    return Some(self.abort_challenge_list("challenge-conflict", reason));
                }
                self.effects.push(SideEffect::RefreshNavigation);
                self.warn(format!(
                    "挑战清单直接卡号冲突（{visible:?}），刷新复核（第 {} 次）",
                    self.ch_missing
                ));
                return Some(self.wait(1000));
            }
            brain::WkChallengeRecover::WindowRightOfTarget { min_visible } => {
                self.ch_inferred_confirmed = None;
                self.ch_pending_confirm = None;
                self.ch_pending_confirm_refreshed = false;
                if self.ch_last_window_min == Some(min_visible) {
                    self.ch_no_progress_steps += 1;
                    if self.ch_no_progress_steps == 1 {
                        self.effects.push(SideEffect::RefreshNavigation);
                        self.warn(format!(
                            "挑战清单左移后窗口仍停在卡 {min_visible}（目标卡 {}），刷新一帧复核旧帧",
                            self.ch_scan
                        ));
                        return Some(self.wait(1000));
                    }
                    let reason = format!(
                        "挑战清单窗口右偏且左移无进展（目标卡 {}，可见 {visible:?}，焦点 {focus:?}）",
                        self.ch_scan
                    );
                    return Some(self.abort_challenge_list("challenge-wrong-landing", reason));
                }
                self.ch_last_window_min = Some(min_visible);
                self.ch_no_progress_steps = 0;
                self.ch_window_lefts += 1;
                self.ch_recovery_budget += 1;
                if self.ch_window_lefts > MAX_CHALLENGE_ADJUSTS
                    || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
                {
                    let reason = format!(
                        "挑战清单窗口右偏恢复达上限（目标卡 {}，可见 {visible:?}，左移 {} 次）",
                        self.ch_scan, self.ch_window_lefts
                    );
                    return Some(self.abort_challenge_list("challenge-wrong-landing", reason));
                }
                self.effects.push(SideEffect::RefreshNavigation);
                self.warn(format!(
                    "挑战清单窗口右偏（可见最小卡 {min_visible} > 目标卡 {}），左移 1 格有限恢复（第 {}/{} 次）",
                    self.ch_scan, self.ch_window_lefts, MAX_CHALLENGE_ADJUSTS
                ));
                return Some(self.begin_one(ActionKind::Left, 1100));
            }
            brain::WkChallengeRecover::Missing => {
                self.ch_inferred_confirmed = None;
                if brain::is_challenge_card_home(ctx.ocr) {
                    self.ch_reentry = 0;
                    self.ch_pending_confirm = None;
                    self.ch_pending_confirm_refreshed = false;
                    self.set_phase(WkPhase::AtHome);
                    return Some(self.wait(900));
                }
                self.ch_missing += 1;
                if self.ch_missing == 1 {
                    // 缺卡时先强制取新帧重读整屏，不能拿旧缓存连续判卡片消失。
                    self.effects.push(SideEffect::RefreshNavigation);
                }
                // 仅当目标 > 1 且当前直接 OCR 仍能看到前置卡、未见后续卡、焦点未落在右侧/不明时，
                // 才具备末尾完成实证；全漏读绝不能误判成「全部挑战已完成」。
                let has_prior_card_evidence = self.ch_scan > 1
                    && !cards.is_empty()
                    && cards.iter().any(|c| c.index < self.ch_scan)
                    && !cards.iter().any(|c| c.index >= self.ch_scan)
                    && !matches!(focus, F::Slot(1) | F::Ambiguous | F::Occluded);
                match brain::decide_challenge_vanish_safe(
                    self.ch_missing,
                    self.ch_cursor_done,
                    self.ch_vanish_rescans,
                    has_prior_card_evidence,
                ) {
                    brain::ChallengeVanish::WaitFrame => return Some(self.wait(1000)),
                    brain::ChallengeVanish::ConfirmTail => {
                        let slot = self.slot_index;
                        self.done_slots.insert(slot);
                        self.ch_stuck_bouts = 0;
                        self.success(format!(
                            "卡 {} 之后没有更多卡（重扫确证且前置卡可见）：全部挑战已完成，拉黑槽位 {}，B 退出挑战活动",
                            self.ch_scan,
                            slot + 1
                        ));
                        self.set_phase(WkPhase::ChallengeRetreat);
                        return Some(self.begin_one(ActionKind::Back, 2200));
                    }
                    brain::ChallengeVanish::Abort => {
                        let reason = format!(
                            "挑战清单未读到卡 {}，可见 {visible:?}，焦点 {focus:?}，OCR {} 词",
                            self.ch_scan,
                            ctx.ocr.words.len()
                        );
                        return Some(self.abort_challenge_list("challenge-missing", reason));
                    }
                    brain::ChallengeVanish::Rescan => {
                        self.ch_missing = 0;
                        self.ch_vanish_rescans += 1;
                        self.ch_recovery_budget += 1;
                        if self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET {
                            let reason = format!(
                                "挑战清单卡 {} 漏读恢复预算耗尽，可见 {visible:?}，焦点 {focus:?}",
                                self.ch_scan
                            );
                            return Some(self.abort_challenge_list("challenge-missing", reason));
                        }
                        let can_rehome = (self.ch_scan > 1 || self.ch_moved_right)
                            && self.ch_homings < MAX_CHALLENGE_HOMINGS;
                        if can_rehome {
                            self.info(format!(
                                "卡 {} 不可见：有限重新归位扫描确证（第 {} 次）",
                                self.ch_scan, self.ch_vanish_rescans
                            ));
                            self.ch_scan_ready = false;
                            return Some(self.wait(1200));
                        }
                        if self.ch_vanish_rescans >= 2 && !has_prior_card_evidence {
                            let reason = format!(
                                "挑战清单卡 {} 多次刷新仍未读出（避免反复左移），可见 {visible:?}，焦点 {focus:?}",
                                self.ch_scan
                            );
                            return Some(self.abort_challenge_list("challenge-missing", reason));
                        }
                        self.effects.push(SideEffect::RefreshNavigation);
                        self.warn(format!(
                            "卡 {} 不可见且已在首卡位/达归位上限，刷新重读避免反复左移（第 {} 次）",
                            self.ch_scan, self.ch_vanish_rescans
                        ));
                        return Some(self.wait(1200));
                    }
                }
            }
        };

        self.ch_missing = 0;
        self.ch_last_window_min = None;
        if inferred_anchor.is_none() {
            self.ch_inferred_confirmed = None;
            self.ch_ocr_recoveries = 0;
        }

        // 推断卡在执行任何跳过或确认之前，必须先核对焦点并完成一次新帧复核。
        if let Some(anchor_index) = inferred_anchor {
            match focus {
                F::Slot(focused_slot) if focused_slot != cur.slot => {
                    return Some(self.adjust_challenge_focus_mismatch(
                        cur.index,
                        cur.slot,
                        focused_slot,
                        &visible,
                    ));
                }
                F::Slot(focused_slot) if focused_slot == cur.slot => {
                    self.ch_focus_unclear = 0;
                    self.ch_last_focus_sig = None;
                    self.ch_no_progress_steps = 0;
                    if self.ch_inferred_confirmed != Some((cur.index, cur.slot)) {
                        self.ch_inferred_confirmed = Some((cur.index, cur.slot));
                        self.effects.push(SideEffect::RefreshNavigation);
                        self.info(format!(
                            "卡 {} 卡号漏读（邻卡 {anchor_index} 可见且焦点在槽位 {}），刷新一帧复核",
                            cur.index,
                            cur.slot + 1
                        ));
                        return Some(self.wait(900));
                    }
                    let pending_stale = self.ch_pending_confirm == Some((cur.index, cur.slot))
                        && !self.ch_pending_confirm_refreshed;
                    if !pending_stale {
                        self.ch_ocr_recoveries += 1;
                        self.ch_recovery_budget += 1;
                        if self.ch_ocr_recoveries > MAX_CHALLENGE_OCR_RECOVERIES
                            || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
                        {
                            let reason = format!(
                                "挑战清单卡 {} 漏读有限恢复达上限（邻卡 {anchor_index}，可见 {visible:?}）",
                                cur.index
                            );
                            return Some(self.abort_challenge_list("challenge-missing", reason));
                        }
                        self.info(format!(
                            "卡 {} 卡号漏读有限恢复：邻卡 {anchor_index} 与槽位 {} 焦点连续复核通过（第 {}/{} 次）",
                            cur.index,
                            cur.slot + 1,
                            self.ch_ocr_recoveries,
                            MAX_CHALLENGE_OCR_RECOVERIES
                        ));
                    }
                }
                _ => {
                    self.ch_inferred_confirmed = None;
                    self.ch_focus_unclear += 1;
                    self.ch_recovery_budget += 1;
                    if self.ch_focus_unclear > MAX_CHALLENGE_FOCUS_RETRIES
                        || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
                    {
                        let reason = format!(
                            "挑战清单卡 {} 漏读且焦点不明确（{focus:?}，可见 {visible:?}），拒绝盲按确认",
                            cur.index
                        );
                        return Some(self.abort_challenge_list("challenge-focus", reason));
                    }
                    self.effects.push(SideEffect::RefreshNavigation);
                    self.warn(format!(
                        "卡 {} 卡号漏读且焦点未确证（{focus:?}，第 {}/{} 次），刷新复核",
                        cur.index, self.ch_focus_unclear, MAX_CHALLENGE_FOCUS_RETRIES
                    ));
                    return Some(self.wait(1000));
                }
            }
        }

        // 已通关：勾 / 本运行内通关 / 多次进入未生效被拉黑。
        let idx = cur.index;
        if let Some(&right) = brain::CHALLENGE_SLOT_RIGHTS.get(cur.slot) {
            if let Some(mark) = card_mark(ctx, right - 0.29, right) {
                self.ch_cursor_done = mark == bot_engine::DetClass::CheckMark;
                self.ch_scan += 1;
                self.reset_challenge_target_recovery();
                if matches!(focus, F::Slot(s) if s > cur.slot) {
                    self.info(format!("卡 {idx} 检出 {mark:?} 且焦点已在右槽，直接复核下一张"));
                    return Some(self.wait(600));
                }
                self.ch_moved_right = true;
                self.info(format!("卡 {idx} 检出 {mark:?}，右移跳过"));
                return Some(self.begin_one(ActionKind::Right, 1100));
            }
        }
        let local_done = self.ch_local_done.contains(&idx);
        let blocked = self.ch_blocked.contains(&idx);
        if cur.checked || local_done || blocked {
            let blocked_only = blocked && !cur.checked && !local_done;
            self.ch_cursor_done = !blocked_only;
            let why = if cur.checked {
                "绿勾"
            } else if local_done {
                "本运行内已通关"
            } else {
                "多次进入未生效已拉黑"
            };
            self.ch_scan += 1;
            self.reset_challenge_target_recovery();
            if matches!(focus, F::Slot(s) if s > cur.slot) {
                self.info(format!("卡 {idx} 已完成（{why}）且焦点已在右槽，直接复核下一张"));
                return Some(self.wait(600));
            }
            self.ch_moved_right = true;
            self.info(format!("卡 {idx} 已完成（{why}），右移下一张"));
            return Some(self.begin_one(ActionKind::Right, 1100));
        }

        // 锁定：前置卡应已通关却没解开 → 重进刷新锁态，两次不一致就拉黑。
        if cur.locked {
            self.ch_contradictions += 1;
            self.ch_retreat_blacklist = self.ch_contradictions > 2;
            let lock_why = if self.ch_scan <= 1 {
                "首张卡显示锁定（活动未开放或进度未同步）"
            } else {
                "卡显示锁定但前置卡应已通关"
            };
            let slot = self.slot_index;
            if self.ch_retreat_blacklist {
                self.done_slots.insert(slot);
                self.ch_stuck_bouts = 0;
                self.warn(format!(
                    "卡 {idx} {lock_why}，重进未解锁，放弃本活动（拉黑槽位 {}）",
                    slot + 1
                ));
            } else {
                self.warn(format!(
                    "卡 {idx} {lock_why}，B 重进清单刷新锁态（第 {} 次）",
                    self.ch_contradictions
                ));
            }
            self.ch_retreat_reenter = !self.ch_retreat_blacklist;
            self.set_phase(WkPhase::ChallengeRetreat);
            return Some(self.begin_one(ActionKind::Back, 2200));
        }

        // 待挑战确认前的焦点复核与错误落点处理（无像素/无焦点框单测保持 Unavailable 兼容）。
        match focus {
            F::Slot(focused_slot) if focused_slot != cur.slot => {
                return Some(self.adjust_challenge_focus_mismatch(
                    idx,
                    cur.slot,
                    focused_slot,
                    &visible,
                ));
            }
            F::Ambiguous => {
                self.ch_focus_unclear += 1;
                self.ch_recovery_budget += 1;
                if self.ch_focus_unclear > MAX_CHALLENGE_FOCUS_RETRIES
                    || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
                {
                    let reason = format!(
                        "挑战清单焦点持续不明确（目标卡 {idx} 槽位 {}，可见 {visible:?}），拒绝盲按确认",
                        cur.slot + 1
                    );
                    return Some(self.abort_challenge_list("challenge-focus", reason));
                }
                self.effects.push(SideEffect::RefreshNavigation);
                self.warn(format!(
                    "挑战清单焦点不明确（目标卡 {idx} 槽位 {}，第 {}/{} 次），刷新复核并拒绝盲按确认",
                    cur.slot + 1,
                    self.ch_focus_unclear,
                    MAX_CHALLENGE_FOCUS_RETRIES
                ));
                return Some(self.wait(1000));
            }
            F::Slot(_) => {
                self.ch_focus_unclear = 0;
                self.ch_last_focus_sig = None;
                self.ch_no_progress_steps = 0;
            }
            F::Unavailable | F::Occluded => {}
        }

        // 已发确认但仍见清单：优先刷新一帧，防止在旧帧上连续重复按 A。
        if self.ch_pending_confirm == Some((idx, cur.slot))
            && !self.ch_pending_confirm_refreshed
            && focus != F::Unavailable
        {
            self.ch_pending_confirm_refreshed = true;
            self.effects.push(SideEffect::RefreshNavigation);
            self.info(format!(
                "卡 {idx} 确认后仍见挑战清单，先刷新复核防止旧帧重复确认"
            ));
            return Some(self.wait(1000));
        }

        // 待挑战：进卡。连续进入未生效时，直接卡拉黑跳过，推断卡直接安全放弃。
        self.ch_cursor_done = false;
        if self.ch_current_card == idx {
            self.ch_reentry += 1;
            if self.ch_reentry > 2 {
                if inferred_anchor.is_some() {
                    let reason = format!(
                        "推断恢复的卡 {idx} 连续确认未进入，安全放弃（可见 {visible:?}）"
                    );
                    return Some(self.abort_challenge_list("challenge-missing", reason));
                }
                self.ch_blocked.insert(idx);
                self.ch_scan += 1;
                self.ch_cursor_done = false;
                self.ch_moved_right = true;
                self.reset_challenge_target_recovery();
                self.warn(format!("卡 {idx} 连续进入未生效，拉黑跳过"));
                return Some(self.begin_one(ActionKind::Right, 1100));
            }
        } else {
            self.ch_current_card = idx;
            self.ch_reentry = 1;
        }
        self.ch_pending_confirm = Some((idx, cur.slot));
        self.ch_pending_confirm_refreshed = false;
        self.info(format!("进入卡 {idx}"));
        Some(self.begin_one(ActionKind::Confirm, 2600))
    }

    fn adjust_challenge_focus_mismatch(
        &mut self,
        target_index: i64,
        target_slot: usize,
        focused_slot: usize,
        visible: &[(i64, usize)],
    ) -> StepOutcome {
        self.ch_pending_confirm = None;
        self.ch_pending_confirm_refreshed = false;
        self.ch_inferred_confirmed = None;
        let sig = (target_index, target_slot, focused_slot);
        if self.ch_last_focus_sig == Some(sig) {
            self.ch_no_progress_steps += 1;
            if self.ch_no_progress_steps == 1 {
                self.effects.push(SideEffect::RefreshNavigation);
                self.warn(format!(
                    "挑战清单纠偏后焦点仍在槽位 {}（目标卡 {target_index} 槽位 {}），刷新一帧复核旧帧",
                    focused_slot + 1,
                    target_slot + 1
                ));
                return self.wait(900);
            }
            let reason = format!(
                "挑战清单焦点错位且纠偏无进展（当前槽位 {}，目标卡 {target_index} 槽位 {}，可见 {visible:?}）",
                focused_slot + 1,
                target_slot + 1
            );
            return self.abort_challenge_list("challenge-focus", reason);
        }
        self.ch_last_focus_sig = Some(sig);
        self.ch_no_progress_steps = 0;
        self.ch_focus_adjusts += 1;
        self.ch_recovery_budget += 1;
        if self.ch_focus_adjusts > MAX_CHALLENGE_ADJUSTS
            || self.ch_recovery_budget > MAX_CHALLENGE_RECOVERY_BUDGET
        {
            let reason = format!(
                "挑战清单焦点纠偏达上限（当前槽位 {}，目标卡 {target_index} 槽位 {}，可见 {visible:?}）",
                focused_slot + 1,
                target_slot + 1
            );
            return self.abort_challenge_list("challenge-focus", reason);
        }
        let (action, dir) = if focused_slot > target_slot {
            (ActionKind::Left, "左")
        } else {
            self.ch_moved_right = true;
            (ActionKind::Right, "右")
        };
        self.effects.push(SideEffect::RefreshNavigation);
        self.warn(format!(
            "挑战清单焦点错位：当前在槽位 {}，目标卡 {target_index} 在槽位 {}，{dir}移 1 格纠偏（第 {}/{} 次）",
            focused_slot + 1,
            target_slot + 1,
            self.ch_focus_adjusts,
            MAX_CHALLENGE_ADJUSTS
        ));
        self.begin_one(action, 1100)
    }

    fn handle_challenge_card_home(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        use WkScreen as S;
        self.challenge_mode = true;
        let on_home = screen == S::EventHome || brain::is_challenge_card_home(ctx.ocr);
        if screen == S::ChallengeList && !on_home {
            self.set_phase(WkPhase::ChallengeList);
            return self.wait(800);
        }
        if screen == S::EventSettings {
            self.set_phase(WkPhase::Settings);
            return self.wait(800);
        }
        if !on_home {
            self.set_phase(WkPhase::Flow);
            return self.wait(600);
        }
        if brain::is_main_reward_done(ctx.ocr, frame) || brain::challenge_progress_done(ctx.ocr) {
            if self.ch_current_card > 0 {
                self.ch_local_done.insert(self.ch_current_card);
            }
            self.success(format!(
                "卡 {} 已通关，B 返回挑战清单换下一张",
                self.ch_current_card
            ));
            self.set_phase(WkPhase::ChallengeList);
            return self.begin_one(ActionKind::Back, 2200);
        }
        self.set_phase(WkPhase::Settings);
        self.info("按 X 打开活动设置（挑战卡无难度，只核验自动控制/弹性）");
        self.begin_one(ActionKind::X, 1800)
    }

    fn phase_challenge_retreat(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
    ) -> Option<StepOutcome> {
        use WkScreen as S;
        if screen == S::EventsList {
            if self.ch_retreat_blacklist {
                let slot = self.slot_index;
                self.done_slots.insert(slot);
            }
            self.slot_index += 1;
            self.challenge_mode = false;
            self.ch_current_card = 0;
            self.ch_reentry = 0;
            self.ch_contradictions = 0;
            self.ch_stuck_bouts = 0;
            self.ch_homings = 0;
            self.ch_moved_right = false;
            self.ch_ocr_recoveries = 0;
            self.reset_challenge_target_recovery();
            self.ch_local_done.clear();
            self.ch_blocked.clear();
            self.set_phase(WkPhase::Flow);
            self.success(format!("已退出挑战活动，改刷槽位 {}", self.slot_index + 1));
            return Some(self.wait(800));
        }
        if screen == S::ChallengeList {
            self.attempts += 1;
            if self.attempts > 6 {
                self.set_phase(WkPhase::Flow);
                return Some(self.wait(800));
            }
            return Some(self.begin_one(ActionKind::Back, 2000));
        }
        if screen == S::EventIntro {
            if self.ch_retreat_reenter {
                self.set_phase(WkPhase::ChallengeList);
                // 介绍页光标默认在「进入」，直接 A。
                return Some(self.begin_one(ActionKind::Confirm, 2600));
            }
            self.attempts += 1;
            if self.attempts <= 4 {
                return Some(self.begin_one(ActionKind::Back, 2200));
            }
            self.set_phase(WkPhase::Flow);
            return Some(self.wait(800));
        }
        if screen == S::EntryPopup || ctx.screen == Screen::HasConfirm {
            self.attempts += 1;
            if self.attempts <= 5 {
                return Some(self.press_confirm("挑战退出途中弹窗：确认"));
            }
            return Some(self.begin_one(ActionKind::Back, 2000));
        }
        self.attempts += 1;
        if self.attempts > 8 {
            self.set_phase(WkPhase::Flow);
        }
        Some(self.wait(1500))
    }

    // -----------------------------------------------------------------------
    // Handoff
    // -----------------------------------------------------------------------
    fn phase_handoff(&mut self, screen: WkScreen, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        use WkScreen as S;
        let neutral = screen == S::EventsList
            || screen == S::None
            || ctx.screen == Screen::MainMenu
            || ctx.screen == Screen::Unknown;
        self.attempts += 1;
        if neutral || self.attempts > 8 {
            let target = self.after_complete_module();
            if target.is_empty() {
                return Some(StepOutcome::Done("周活动挂机结束（未配置接力模块）".into()));
            }
            return Some(StepOutcome::Done(format!("周活动挂机结束，接力给 {target}")));
        }
        if screen == S::EntryPopup {
            return Some(self.press_confirm("退出途中弹窗：确认"));
        }
        self.info(format!("接力准备：B 退出当前页面（{}）", screen.label()));
        Some(self.begin_one(ActionKind::Back, 2200))
    }

    // -----------------------------------------------------------------------
    // 选择页（地区 / 球队）
    // -----------------------------------------------------------------------
    fn handle_team_pick(
        &mut self,
        screen: WkScreen,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        if self.pick_page != Some(screen) {
            self.pick_page = Some(screen);
            self.pick_attempts = 0;
            self.pick_random_pressed = false;
            self.pick_same_page_frames = 0;
        }
        let _ = ctx;
        let _ = frame;
        let step = brain::decide_pick_step(
            self.pick_random_pressed,
            self.pick_same_page_frames,
            self.pick_attempts,
            self.pick_escapes,
        );
        let page = screen.label();
        match step {
            WkPickAction::PressRandom => {
                self.pick_random_pressed = true;
                self.pick_same_page_frames = 0;
                self.info(format!(
                    "{page}页：Y 随机×1（随机只按这一次，按完直接下一步）"
                ));
                self.begin_one(ActionKind::Y, 2000)
            }
            WkPickAction::Wait => {
                self.pick_same_page_frames += 1;
                self.wait(1400)
            }
            WkPickAction::PressNext => {
                self.pick_attempts += 1;
                self.info(format!(
                    "随机已按过、页面未跳（该页无确认键），A 下一步（第 {} 次）",
                    self.pick_attempts
                ));
                self.begin_one(ActionKind::Confirm, 2000)
            }
            WkPickAction::Escape => {
                self.pick_escapes += 1;
                self.pick_attempts = 0;
                self.pick_same_page_frames = 0;
                self.warn(format!(
                    "随机后 A 下一步多次未推进，B 退出该子流程（第 {} 次）",
                    self.pick_escapes
                ));
                self.begin_one(ActionKind::Back, 2500)
            }
            WkPickAction::Stop => {
                self.error(format!(
                    "B 退出受阻（连续 {} 次仍在原页），停止挂机（请手动检查活动状态）",
                    self.pick_escapes
                ));
                StepOutcome::Error("球队/地区选择页退出受阻".into())
            }
        }
    }

    fn handle_team_confirm(&mut self) -> StepOutcome {
        self.team_confirm_attempts += 1;
        if self.team_confirm_attempts > 3 {
            self.team_confirm_attempts = 0;
            self.warn("球队确认弹窗多次未推进，B 取消后回到球队页重选");
            return self.begin_one(ActionKind::Back, 2400);
        }
        if self.team_confirm_attempts <= 2 {
            self.info("球队确认弹窗（默认焦点在「取消」）：上×1 → A 进入");
            return self.begin(&[ActionKind::Up, ActionKind::Confirm], 2600);
        }
        self.info("弹窗仍在：焦点可能已在「进入」，直接 A");
        self.begin_one(ActionKind::Confirm, 2400)
    }

    // -----------------------------------------------------------------------
    // 难度页（整页列表）
    // -----------------------------------------------------------------------
    fn handle_event_difficulty(
        &mut self,
        ctx: &ModuleContext<'_>,
        frame: Frame<'_>,
    ) -> StepOutcome {
        // ① 说明弹窗「OK」。
        if let Some(ok) = brain::find_button(ctx.ocr, "OK") {
            if ok.center_y() < 0.85 {
                return self.press_confirm("选择赛事等级·说明弹窗 OK");
            }
        }
        // ①' 最终确认弹窗（默认焦点在「取消」）。
        if brain::is_difficulty_confirm_popup(ctx.ocr) {
            self.diff_attempts = 0;
            self.info("难度最终确认弹窗（默认焦点在取消）：上×1 → A 进入");
            return self.begin(&[ActionKind::Up, ActionKind::Confirm], 2600);
        }

        let wanted = ctx.config.event_level.trim().to_string();
        let focus = brain::detect_focused_difficulty(frame, ctx.ocr);
        let target = ctx
            .ocr
            .words
            .iter()
            .find(|w| w.x < 0.25 && !wanted.is_empty() && w.norm().contains(&wanted));

        // ④ 焦点已在目标档：A 确认。
        if focus.as_deref() == Some(wanted.as_str()) && target.is_some() {
            self.diff_attempts = 0;
            self.success(format!("赛事等级已选「{wanted}」，A 确认"));
            return self.begin_one(ActionKind::Confirm, 2400);
        }

        self.diff_attempts += 1;
        if self.diff_attempts > 12 {
            self.diff_attempts = 0;
            self.warn("选择赛事等级多轮未收敛，按当前焦点 A 兜底继续");
            return self.begin_one(ActionKind::Confirm, 2400);
        }

        // ② 目标或焦点读不出：下移一格试。
        let (Some(target), Some(focus_name)) = (target, focus.clone()) else {
            self.info("难度列表：目标或焦点未读出，下移一格重试");
            return self.begin_one(ActionKind::Down, 1200);
        };
        let focus_word = ctx
            .ocr
            .words
            .iter()
            .find(|w| w.x < 0.25 && w.norm().contains(&focus_name));
        let Some(focus_word) = focus_word else {
            return self.begin_one(ActionKind::Down, 1200);
        };

        // ③ 行距 0.11，步数夹到 1~6。
        let steps = (((target.center_y() - focus_word.center_y()).abs() / 0.11).round() as u32)
            .clamp(1, 6);
        let dir = if target.center_y() > focus_word.center_y() {
            ActionKind::Down
        } else {
            ActionKind::Up
        };
        self.info(format!(
            "难度列表：焦点 {focus_name} → 目标 {wanted}（{}×{steps}）",
            if target.center_y() > focus_word.center_y() {
                "下"
            } else {
                "上"
            }
        ));
        let seq = Self::rep(dir, steps);
        self.begin(&seq, 1400)
    }
}

impl Scenario for WeeklyEvent {
    fn on_page_change(&mut self, page: Screen) {
        if !self.queue.permits(page) {
            self.invalidate_plan();
        }
    }

    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.cooldown = 0;
        self.list_rechecking = false;
        self.ch_inferred_confirmed = None;
        self.ch_pending_confirm = None;
        self.ch_pending_confirm_refreshed = false;
        self.ch_last_focus_sig = None;
        self.post_match.invalidate_plan();
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
        self.post_match.on_action_receipt(action, receipt);
    }

    fn id(&self) -> &'static str {
        // 注意：本结构体同时被 `intlweekly` 与（未来）`cnweekly` 复用，
        // 但注册表里 `WeeklyEvent::new()` 只接国际服周活动。
        bot_core::catalog::ids::INTL_WEEKLY
    }

    fn in_match(&self) -> bool {
        self.in_match
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        let mut out = self.post_match.take_effects();
        out.extend(std::mem::take(&mut self.effects));
        out
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        let frame = ctx.frame;
        let screen = brain::classify(ctx.ocr, frame);
        let cur_menu_kind = Self::menu_kind(ctx.ocr);
        // 共享分类在主菜单/比赛页之间偶发抖动（MainMenu ↔ MatchHub）但 OCR 页面身份未变时，
        // 绝不中途清空导航队列，避免把整段「首页 → 比赛页 → 活动」导航从头重跑一遍。
        let same_list = screen == WkScreen::EventsList && self.last_screen == screen;
        // 已确认活动列表且导航未完时，允许共享分类短暂丢失一帧。
        // 不在未知画面发键，下一帧仍未恢复就按原有页面保护清空队列。
        if same_list && !self.list_rechecking && self.phase == WkPhase::IntroPopups
            && !self.queue.is_empty() && hub_tile::MENU_HUB_SCREENS.contains(&self.queue_screen)
            && ctx.screen == Screen::Unknown
        {
            self.list_rechecking = true;
            return check_stop(ctx).map_or(StepOutcome::Wait, StepOutcome::Done);
        }
        self.list_rechecking = false;
        let menu_flicker = (same_list || (cur_menu_kind != 0 && cur_menu_kind == self.last_menu_kind))
            && hub_tile::MENU_HUB_SCREENS.contains(&self.queue_screen)
            && hub_tile::MENU_HUB_SCREENS.contains(&ctx.screen);
        let menu_switched = !same_list && cur_menu_kind != self.last_menu_kind;
        if (!menu_flicker && self.queue_screen != ctx.screen)
            || menu_switched
            || screen != self.last_screen
            || ctx.screen.is_in_match_like()
            || ctx.screen == Screen::FullTime
        {
            self.queue.clear();
        }
        self.queue_screen = ctx.screen;
        self.last_menu_kind = cur_menu_kind;
        // 倒计时只在「队列已经清空」的拍上走：队列里还剩几个键就说明序列还没发完，
        // 此时开始计时会让最后那枚 A 之后的等待缩水成「预设等待 - 序列长度」。
        if self.queue.is_empty() {
            self.cooldown = self.cooldown.saturating_sub(1);
        }

        // 每拍刷新接力目标：配置在会话中改不了，但拦截层深处（`finish_all_events`
        // / `retire_completed_event`）没有 `ctx` 可传，缓存一份最省事。
        if self.handoff_target != ctx.config.after_complete_module {
            self.handoff_target = ctx.config.after_complete_module.clone();
        }

        if let Some(reason) = check_stop(ctx) {
            return StepOutcome::Done(reason);
        }

        // 比赛内：跳过横幅 或 回放/进球庆祝/右上角跳过胶囊 → 立刻按 A；其余不按。
        if ctx.screen == Screen::InMatch {
            self.in_match = true;
            if ctx.ocr.contains_any(&["跳过比赛", "略過比賽", "跳过"])
                || crate::is_in_match_cutscene_skip(ctx.ocr, ctx.frame)
            {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Yield;
        }
        self.in_match = false;

        if ctx.screen == Screen::CampaignGridPage && !crate::post_match::is_map(ctx.ocr) {
            self.queue.clear();
            return StepOutcome::Act(ActionKind::Confirm);
        }

        // 赛后活动任务页（活动地图）：不是任何模块的流程，命中就交出去。
        //
        // 正式版 `WeeklyEventScenario.cs:133` 在 `RunOnceAsync` 最开头拦一次。
        // 放在比赛内早退之后、队列之前是刻意的：地图页上按方向键会被
        // `Flow` 的导航序列当成「找门」动作，把光标推到不可控的位置。
        if let Some(out) = self.step_post_match(ctx) {
            self.queue.clear();
            return out;
        }

        if let Some(action) = self.queue.peek_for(ctx.screen) {
            if action == ActionKind::Confirm && screen == WkScreen::EventsList
                && self.phase == WkPhase::IntroPopups && journey_card(ctx, self.slot_index)
            {
                self.journey_slot = Some(self.slot_index);
            }
            if action == ActionKind::Confirm && screen == WkScreen::EventsList
                && self.phase == WkPhase::IntroPopups && event_mark(ctx, self.slot_index)
            {
                self.queue.clear();
                self.slot_index += 1;
                self.set_phase(WkPhase::Flow);
                return StepOutcome::Wait;
            }
            return StepOutcome::Act(action);
        }

        // 冷却期内只等，不重新分类（否则会在页面变化之前把同一段导航再发一遍，
        // 变成「每 1.5 秒按一次 A」—— 正是正式版连按 A 45 秒被页面超时杀掉的原因）。
        if self.cooldown > 0 {
            return StepOutcome::Wait;
        }



        // 界面记忆：同一界面连拍计数（C# 的 `_streak`）。
        if screen == self.last_screen {
            self.streak = self.streak.saturating_add(1);
        } else {
            if screen != WkScreen::None {
                self.info(format!("界面：周活动.{}", screen.label()));
            }
            self.streak = 0;
            self.reward_seen = false;
            self.last_screen = screen;
        }

        // 拦截层（顺序即优先级）。
        if let Some(out) = self.handle_overrides(screen, ctx, frame) {
            return out;
        }

        // 阶段分派。
        if let Some(out) = self.handle_phase(screen, ctx, frame) {
            return out;
        }

        // 阶段没接管：交给通用阶梯（认不出的页面至少还能推进）。
        advance(ctx)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn third_card_mark_cannot_skip_fourth_event() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        let mut c = ctx(&o, Screen::MainMenu);
        let dets = [bot_engine::DetBox {
            class: bot_engine::DetClass::CheckMark, score: 0.95,
            x: 0.89, y: 0.18, w: 0.02, h: 0.02,
        }];
        c.dets = &dets;
        assert!(event_mark(&c, 2));
        assert!(!event_mark(&c, 3));
        let mut w = WeeklyEvent::new();
        w.slot_index = 3;
        assert_eq!(w.resolve_next_event_slot(&c, None), 3);
    }

    #[test]
    fn event_list_skips_marked_first_slot() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        for class in [bot_engine::DetClass::LockIcon, bot_engine::DetClass::CheckMark] {
            let mut c = ctx(&o, Screen::MainMenu);
            let dets = [bot_engine::DetBox {
                class, score: 0.55, x: 0.30, y: 0.18, w: 0.02, h: 0.02,
            }];
            c.dets = &dets;
            let mut m = WeeklyEvent::new();
            let out = m.step(&c);
            assert_eq!(out, StepOutcome::Act(ActionKind::Down));
            assert_eq!(m.slot_index, 1);
        }
    }

    #[test]
    fn challenge_marks_only_skip_the_target_at_threshold() {
        use bot_engine::DetClass::{CheckMark, LockIcon};
        let o = ocr(vec![
            word("挑战清单", 0.50, 0.10),
            big("01", 0.20, 0.25, 0.10), big("02", 0.55, 0.25, 0.10),
            word("返回", 0.50, 0.93),
        ]);

        for (class, score, x, expected) in [
            (LockIcon, 0.55, 0.29, ActionKind::Right),
            (CheckMark, 0.95, 0.29, ActionKind::Right),
            (LockIcon, 0.54, 0.29, ActionKind::Confirm),
            (CheckMark, 0.95, 0.58, ActionKind::Confirm),
        ] {
            let dets = [bot_engine::DetBox { class, score, x, y: 0.22, w: 0.02, h: 0.02 }];
            let mut c = ctx(&o, Screen::MainMenu);
            c.dets = &dets;
            let mut m = WeeklyEvent::new();
            m.challenge_mode = true;
            m.phase = WkPhase::ChallengeList;
            m.ch_scan_ready = true;
            let out = m.step(&c);
            assert_eq!(out, StepOutcome::Act(expected));
        }
    }

    #[test]
    fn popup_revokes_navigation_and_reset_drops_retry() {
        let mut w = WeeklyEvent::new();
        let o = texts(&[]);
        w.queue_screen = Screen::MainMenu;
        w.begin(&[ActionKind::Left, ActionKind::Confirm], 0);
        w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Deferred);
        assert_eq!(w.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Act(ActionKind::Left));
        w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Sent);
        let _ = w.step(&ctx(&o, Screen::HasConfirm));
        assert!(w.queue.is_empty());
        w.begin(&[ActionKind::Back], 0);
        w.reset();
        assert!(w.queue.is_empty());
    }
    use super::*;
    use crate::ModuleConfig;
    use bot_vision::{OcrResult, OcrWord};

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, 0.025)
    }

    fn big(text: &str, x: f64, y: f64, h: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, h)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words,
            width: 1280,
            height: 720,
        }
    }

    fn texts(items: &[&str]) -> OcrResult {
        ocr(items.iter().map(|t| word(t, 0.5, 0.5)).collect())
    }

    fn ctx<'a>(o: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        }
    }

    fn ctx_cfg<'a>(o: &'a OcrResult, screen: Screen, cfg: ModuleConfig) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        }
    }

    /// 跑到「真的发出一个动作」为止，返回那一拍的结果。
    ///
    /// 阶段切换那一拍本身只 `wait(...)`（正式版也是先切阶段再等），所以断言动作
    /// 必须跳过这些空拍；否则测试断言的是「冷却还剩几拍」，与业务无关。
    fn run(w: &mut WeeklyEvent, c: &ModuleContext<'_>) -> StepOutcome {
        for _ in 0..120 {
            let out = w.step(c);
            if !matches!(out, StepOutcome::Wait) {
                return out;
            }
        }
        StepOutcome::Wait
    }

    #[test]
    fn id_matches_catalog() {
        assert_eq!(WeeklyEvent::new().id(), bot_core::catalog::ids::INTL_WEEKLY);
        assert_eq!(WeeklyEvent::new().meta().name, "周活动");
    }

    #[test]
    fn starts_in_flow_phase() {
        assert_eq!(WeeklyEvent::new().phase(), WkPhase::Flow);
    }

    #[test]
    fn events_list_enters_the_first_slot() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        let out = w.step(&c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Down), "先下移页签行→卡行");
        assert_eq!(w.slot_index, 0);
        assert_eq!(w.phase(), WkPhase::IntroPopups);
    }

    #[test]
    fn event_list_waits_out_one_unknown_frame_without_restarting_navigation() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Act(ActionKind::Down));
        w.on_action_receipt(ActionKind::Down, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.step(&ctx(&o, Screen::Unknown)), StepOutcome::Wait);
        assert_eq!(w.step(&ctx(&o, Screen::MatchHub)), StepOutcome::Act(ActionKind::Left));
        assert_eq!(w.step(&ctx(&o, Screen::Unknown)), StepOutcome::Wait);
        assert_eq!(w.step(&ctx(&o, Screen::Unknown)), StepOutcome::Wait);
        assert!(w.queue.is_empty());
    }

    #[test]
    fn home_opens_settings_with_x() {
        let o = texts(&["前往比赛", "总活动积分", "胜场积分", "主要奖励"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        // 第一次见主页只切阶段（streak 从 0 涨到 1），第二拍才进 AtHome。
        w.step(&c);
        assert_eq!(w.phase(), WkPhase::Flow, "首拍只记界面");
        let out = run(&mut w, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::X), "主页按 X 开设置");
        assert_eq!(w.phase(), WkPhase::Settings);
    }

    #[test]
    fn team_effort_home_skips_settings() {
        let o = texts(&["前往比赛", "赛程", "下一场比赛"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        // 首拍记界面 → 第二拍进 AtHome → 第三拍 AtHome 分支直接开赛。
        let out = run(&mut w, &c);
        assert_eq!(w.phase(), WkPhase::LaunchReady, "阵容挑战主页直接开赛");
        assert_eq!(out, StepOutcome::Act(ActionKind::Confirm), "前往比赛：A");
    }

    #[test]
    fn advice_panel_is_backed_out_first() {
        let o = texts(&["建议列表", "前往比赛", "下一步"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert!(w.advice_open);
    }

    #[test]
    fn player_card_restrict_popup_confirms() {
        let o = texts(&["球员卡限制", "OK"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.squad_popup_presses, 1);
    }

    #[test]
    fn match_plan_invalid_moves_into_plan_setup() {
        let o = texts(&["无法进行比赛", "OK"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.phase(), WkPhase::MatchPlanSetup);
        assert_eq!(w.plan_step, PlanStep::Waiting);
    }

    #[test]
    fn plan_editor_is_taken_over_only_once() {
        let o = ocr(vec![
            word("自动配置球员", 0.12, 0.60),
            word("实时更新评价", 0.5, 0.95),
            word("球队", 0.12, 0.30),
            word("替补球员", 0.12, 0.40),
            word("后备球员", 0.12, 0.50),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Wait, "接管那一拍只等");
        assert_eq!(w.phase(), WkPhase::MatchPlanSetup);
        assert_eq!(w.plan_step, PlanStep::Lineup);
        // 冷却跑完之后走 Lineup 子步骤，不再重置。
        let out = run(&mut w, &c);
        assert!(
            matches!(out, StepOutcome::Act(_)),
            "接管后应该按方向键/确认，实际 {out:?}"
        );
        assert_eq!(w.plan_step, PlanStep::Lineup);
    }

    #[test]
    fn challenge_unlock_popup_resets_the_list_scan() {
        let o = texts(&["已解锁", "OK", "挑战清单"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(w.challenge_mode);
        assert_eq!(w.phase(), WkPhase::ChallengeList);
        assert!(!w.ch_scan_ready, "关闭后必须重新归位扫描");
    }

    #[test]
    fn match_history_backs_out() {
        let o = ocr(vec![
            word("比赛历史", 0.5, 0.10),
            word("返回", 0.05, 0.95),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.history_backs, 1);
    }

    #[test]
    fn completed_event_is_blacklisted_and_retreated() {
        let o = texts(&["前往比赛", "赛程", "活动已完成", "收件箱领取奖励"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.step(&c); // 分类 → 拦截层直接退
        assert!(w.done_slots.contains(&0), "完成态必须拉黑槽位");
        assert_eq!(w.phase(), WkPhase::Retreating);
    }

    #[test]
    fn long_journey_only_uses_total_points() {
        for (title, score, done) in [
            ("Long Journey", "0", false), ("Long Journey", "6,000", false),
            ("LongJourney", "14,999", false), ("Long Journey", "15，000", true),
            ("Long Journey", "16000", true), ("Other Journey", "6,000", true),
        ] {
            let o = ocr(vec![word(title, 0.22, 0.09), word("前往比赛", 0.13, 0.24),
                word("总活动积分", 0.39, 0.21), word(score, 0.40, 0.25),
                word("2,030", 0.85, 0.25), word("15,000点", 0.25, 0.58),
                word("获得的主要奖励", 0.75, 0.60)]);
            let mut w = WeeklyEvent::new();
            let action = run(&mut w, &ctx(&o, Screen::MainMenu));
            assert_eq!(action, StepOutcome::Act(if done { ActionKind::Back } else { ActionKind::X }));
            assert_eq!(w.done_slots.contains(&0), done);
        }
    }

    #[test]
    fn fourth_slot_does_not_retire_on_green_reward_icon_or_one_read() {
        let mut w = WeeklyEvent::new();
        w.slot_index = 3;
        w.set_phase(WkPhase::AtHome);
        let done = texts(&["前往比赛", "总活动积分", "获得的主要奖励"]);
        let unknown = texts(&["前往比赛", "总活动积分", "主要奖励"]);
        let pixels = [0u8, 255, 0, 255].repeat(640 * 360);
        let frame = Some((pixels.as_slice(), 640, 360));
        assert!(brain::is_main_reward_done(&unknown, frame));
        assert_eq!(w.phase_at_home(WkScreen::EventHome, &ctx(&done, Screen::MainMenu), frame),
            Some(StepOutcome::Wait));
        assert_eq!(w.phase_at_home(WkScreen::EventHome, &ctx(&unknown, Screen::MainMenu), frame),
            Some(StepOutcome::Act(ActionKind::X)));
        assert!(!w.done_slots.contains(&3));
    }

    #[test]
    fn journey_list_title_survives_missing_home_title() {
        let mut w = WeeklyEvent::new();
        let list = ocr(vec![word("Long Journey Further", 0.2, 0.24)]);
        w.enter_next_event(&ctx(&list, Screen::MainMenu), None);
        let home = ocr(vec![word("获得的主要奖励", 0.75, 0.60), word("14000", 0.41, 0.25)]);
        w.set_phase(WkPhase::AtHome);
        assert_eq!(w.phase_at_home(WkScreen::EventHome, &ctx(&home, Screen::MainMenu), None),
            Some(StepOutcome::Act(ActionKind::X)));
        assert!(w.done_slots.is_empty());
    }

    #[test]
    fn main_reward_done_retreats_to_the_list() {
        let o = texts(&["前往比赛", "总活动积分", "获得的主要奖励"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        let out = run(&mut w, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
        assert!(w.done_slots.contains(&0));
        assert_eq!(w.phase(), WkPhase::Retreating);
    }

    #[test]
    fn unreadable_settings_still_reach_launch_ready() {
        // 标题必须落在 y<0.2 的标题带里，否则分类器根本认不出「活动设置」页。
        let o = ocr(vec![word("活动设置", 0.07, 0.067)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        let out = run(&mut w, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back), "读不出就 B 返回开赛");
        assert_eq!(w.phase(), WkPhase::LaunchReady);
    }

    #[test]
    fn auto_control_off_is_forced_on() {
        let o = ocr(vec![
            word("活动设置", 0.07, 0.067),
            word("自动控制", 0.30, 0.330),
            word("关", 0.60, 0.380),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        let out = run(&mut w, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Up), "上×4 归位的第一步");
        w.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.queue.len(), 6, "剩 3 个 Up + 2 个 Down + Confirm");
    }

    #[test]
    fn flexible_auto_control_on_is_forced_off() {
        let o = ocr(vec![
            word("活动设置", 0.07, 0.067),
            word("弹性自动控制", 0.30, 0.400),
            word("开", 0.60, 0.450),
            word("自动控制", 0.30, 0.520),
            word("开", 0.60, 0.570),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        let out = run(&mut w, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Up));
        w.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.queue.len(), 7, "剩 3 Up + 3 Down + Confirm");
    }

    #[test]
    fn launch_ready_nudges_toward_go_match() {
        let o = texts(&["前往比赛", "总活动积分"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.set_phase(WkPhase::LaunchReady);
        assert_eq!(
            w.step(&c),
            StepOutcome::Act(ActionKind::Confirm),
            "档位 0：直接 A"
        );
        w.launch_nudge = 1;
        w.cooldown = 0;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Up), "档位 1：上×1");
        w.launch_nudge = 2;
        w.cooldown = 0;
        w.queue.clear();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Left), "档位 2：左×2 起手");
    }

    #[test]
    fn plan_badge_starts_the_fix_path() {
        let o = ocr(vec![
            word("前往比赛", 0.15, 0.50),
            word("赛程", 0.15, 0.55),
            word("下一场比赛", 0.50, 0.40),
            word("比赛计划", 0.75, 0.93),
        ]);
        let (w0, h0) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w0 * h0 * 4) as usize];
        for y in ((0.87 * h0 as f64) as u32)..((0.96 * h0 as f64) as u32) {
            for x in ((0.71 * w0 as f64) as u32)..((0.79 * w0 as f64) as u32) {
                let i = ((y * w0 + x) * 4) as usize;
                bgra[i] = 21;
                bgra[i + 1] = 26;
                bgra[i + 2] = 112;
            }
        }
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&bgra, w0, h0)),
            dets: &[], config: ModuleConfig::default(),
        };
        let mut w = WeeklyEvent::new();
        w.set_phase(WkPhase::LaunchReady);
        let out = w.step(&c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Y), "红点 → Y 打开比赛计划");
        assert_eq!(w.phase(), WkPhase::MatchPlanSetup);
    }

    #[test]
    fn challenge_list_positions_then_enters_the_first_card() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Left), "先饱和左移归位");
        // 把归位序列跑完。
        while !w.queue.is_empty() {
            let _ = w.step(&c);
        }
        w.cooldown = 0;
        w.queue.clear();
        let out = w.step(&c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Confirm), "进第 1 张卡");
        assert_eq!(w.ch_current_card, 1);
    }

    #[test]
    fn challenge_overlay_interrupts_left_sequence_without_counting_missing_cards() {
        let mut m = WeeklyEvent::new();
        m.challenge_mode = true;
        m.phase = WkPhase::ChallengeList;
        let mut o = ocr(vec![word("挑战清单", 0.2, 0.09), word("返回", 0.1, 0.92),
            word("确认", 0.9, 0.92)]);
        assert_eq!(m.step(&ctx(&o, Screen::HasConfirm)), StepOutcome::Act(ActionKind::Left));
        o.words.push(word("确认", 0.5, 0.65));
        assert_eq!(brain::classify(&o, None), WkScreen::EntryPopup);
        for _ in 0..12 {
            assert_ne!(m.step(&ctx(&o, Screen::HasConfirm)), StepOutcome::Act(ActionKind::Left));
        }
        assert_eq!((m.ch_missing, m.ch_vanish_rescans), (0, 0));
        assert!(m.done_slots.is_empty());
    }

    #[test]
    fn challenge_missing_first_card_refreshes_before_retry() {
        let mut m = WeeklyEvent::new();
        m.challenge_mode = true;
        m.phase = WkPhase::ChallengeList;
        m.ch_scan_ready = true;
        let mut o = ocr(vec![word("挑战清单", 0.2, 0.09), word("返回", 0.1, 0.92)]);
        assert_eq!(m.step(&ctx(&o, Screen::HasConfirm)), StepOutcome::Wait);
        assert!(m.take_effects().contains(&SideEffect::RefreshNavigation));
        o.words.push(big("1", 0.20, 0.25, 0.065));
        for _ in 1..frames(1000) {
            assert_eq!(m.step(&ctx(&o, Screen::HasConfirm)), StepOutcome::Wait);
        }
        assert_eq!(m.step(&ctx(&o, Screen::HasConfirm)), StepOutcome::Act(ActionKind::Confirm));
        assert!(m.done_slots.is_empty());
    }

    #[test]
    fn checked_card_moves_right() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_local_done.insert(1);
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Right));
        assert_eq!(w.ch_scan, 2);
        assert!(w.ch_cursor_done);
    }

    #[test]
    fn locked_card_backs_out_and_asks_to_reenter() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let (w0, h0) = (1280u32, 720u32);
        let mut bgra = vec![0u8; (w0 * h0 * 4) as usize];
        // 左卡锁区 x 0.297~0.347 / y 0.760~0.850 填灰。
        for y in ((0.77 * h0 as f64) as u32)..((0.84 * h0 as f64) as u32) {
            for x in ((0.30 * w0 as f64) as u32)..((0.345 * w0 as f64) as u32) {
                let i = ((y * w0 + x) * 4) as usize;
                bgra[i] = 128;
                bgra[i + 1] = 128;
                bgra[i + 2] = 128;
            }
        }
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&bgra, w0, h0)),
            dets: &[], config: ModuleConfig::default(),
        };
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        let out = w.step(&c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back), "锁定 → B 重进");
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        assert!(w.ch_retreat_reenter);
    }

    fn challenge_frame(focused: Option<usize>, both_bright: bool) -> (Vec<u8>, u32, u32) {
        let (w, h) = (640u32, 360u32);
        let mut bgra = vec![15u8; (w * h * 4) as usize];
        for px in bgra.chunks_mut(4) {
            px[3] = 255;
        }
        for slot in 0..2 {
            let (left, right) = brain::challenge_slot_bounds(slot).unwrap();
            let val = if both_bright || focused == Some(slot) { 240u8 } else { 60u8 };
            let xa = (left * w as f64) as u32;
            let xb = ((right * w as f64) as u32).min(w);
            let ya = (0.16 * h as f64) as u32;
            let yb = ((0.85 * h as f64) as u32).min(h);
            for y in ya..yb {
                for x in xa..xb {
                    let i = ((y * w + x) * 4) as usize;
                    bgra[i] = val;
                    bgra[i + 1] = val;
                    bgra[i + 2] = val;
                    bgra[i + 3] = 255;
                }
            }
        }
        (bgra, w, h)
    }

    fn ctx_frame<'a>(
        o: &'a OcrResult,
        screen: Screen,
        frame: Option<(&'a [u8], u32, u32)>,
        dets: &'a [bot_engine::DetBox],
    ) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame,
            dets,
            config: ModuleConfig::default(),
        }
    }

    #[test]
    fn challenge_focus_mismatch_adjusts_single_step_instead_of_confirming() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let (b1, fw, fh) = challenge_frame(Some(1), false);
        let c1 = ctx_frame(&o, Screen::MainMenu, Some((&b1, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        assert_eq!(w.step(&c1), StepOutcome::Act(ActionKind::Left), "焦点在槽 2 时先左移 1 格，绝不盲按 A");
        assert_eq!(w.queue.len(), 1, "方向键与确认禁止同队列预排");
        assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));

        w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Sent);
        w.cooldown = 0;
        let (b0, _, _) = challenge_frame(Some(0), false);
        let c0 = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        assert_eq!(w.step(&c0), StepOutcome::Act(ActionKind::Confirm), "焦点回到槽 1 后确认进入卡 1");
        assert_eq!(w.ch_current_card, 1);
    }

    #[test]
    fn challenge_ambiguous_or_conflicting_focus_refuses_confirm_and_safely_aborts() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let (both, fw, fh) = challenge_frame(None, true);
        let c_both = ctx_frame(&o, Screen::MainMenu, Some((&both, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        for _ in 0..MAX_CHALLENGE_FOCUS_RETRIES {
            w.cooldown = 0;
            assert_eq!(w.step(&c_both), StepOutcome::Wait);
            assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
        }
        w.cooldown = 0;
        assert_eq!(w.step(&c_both), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        let effects = w.take_effects();
        assert!(effects.iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "challenge-focus")));
        assert!(!effects.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("全部挑战已完成"))));

        // 像素焦点指槽 1、YOLO FocusRing 指槽 2 的冲突也必须拒绝确认。
        let (b0, _, _) = challenge_frame(Some(0), false);
        let conflict_dets = [bot_engine::DetBox {
            class: bot_engine::DetClass::FocusRing,
            score: 0.90,
            x: 0.45,
            y: 0.40,
            w: 0.10,
            h: 0.20,
        }];
        let c_conflict = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &conflict_dets);
        let mut w2 = WeeklyEvent::new();
        w2.challenge_mode = true;
        w2.phase = WkPhase::ChallengeList;
        w2.ch_scan_ready = true;
        assert_eq!(w2.step(&c_conflict), StepOutcome::Wait);
        assert!(w2.take_effects().contains(&SideEffect::RefreshNavigation));
    }

    #[test]
    fn challenge_dialog_box_occlusion_pauses_without_left_or_confirm_or_missing() {
        let o = ocr(vec![
            big("01", 0.20, 0.25, 0.10),
            big("02", 0.55, 0.25, 0.10),
            word("返回", 0.05, 0.95),
            word("挑战清单", 0.5, 0.08),
        ]);
        let dets = [bot_engine::DetBox {
            class: bot_engine::DetClass::DialogBox,
            score: 0.85,
            x: 0.30,
            y: 0.30,
            w: 0.40,
            h: 0.30,
        }];
        let c = ctx_frame(&o, Screen::MainMenu, None, &dets);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        for _ in 0..MAX_CHALLENGE_FOCUS_RETRIES {
            w.cooldown = 0;
            assert_eq!(w.step(&c), StepOutcome::Wait);
            assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
            assert_eq!(w.ch_missing, 0);
            assert!(!w.ch_scan_ready, "遮挡期间不得触发左移归位");
        }
        w.cooldown = 0;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        assert!(w.take_effects().iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "challenge-occluded")));
    }

    #[test]
    fn challenge_historical_card1_vanished_recovers_via_card2_and_slot0_focus() {
        let o = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big("02", 0.50, 0.25, 0.065),
        ]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_homings = 1;
        // 推断卡先刷新一帧复核（防旧帧单帧误确认）。
        assert_eq!(w.step(&c), StepOutcome::Wait);
        assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
        w.cooldown = 0;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.ch_current_card, 1);
        assert_eq!(w.ch_ocr_recoveries, 1);
        assert_eq!(w.ch_homings, 1, "漏读恢复不应额外触发反复左移");
        assert!(w.done_slots.is_empty());
    }

    #[test]
    fn challenge_historical_card1_vanished_wrong_focus_adjusts_left_never_confirms_card2() {
        let o = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big("02", 0.50, 0.25, 0.065),
        ]);
        let (b1, fw, fh) = challenge_frame(Some(1), false);
        let c1 = ctx_frame(&o, Screen::MainMenu, Some((&b1, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_homings = 1;
        assert_eq!(w.step(&c1), StepOutcome::Act(ActionKind::Left), "卡 1 漏读且焦点落在卡 2 时只左移 1 格纠偏");
        assert_eq!(w.queue.len(), 1);
        w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Sent);
        w.cooldown = 0;

        let (b0, _, _) = challenge_frame(Some(0), false);
        let c0 = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        assert_eq!(w.step(&c0), StepOutcome::Wait);
        w.cooldown = 0;
        assert_eq!(w.step(&c0), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.ch_current_card, 1);
    }

    #[test]
    fn challenge_historical_card1_all_ocr_missing_no_repeated_left_and_never_marks_all_done() {
        let o = ocr(vec![word("挑战清单", 0.2, 0.09), word("返回", 0.1, 0.92)]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;

        // 首次进入只做 1 次饱和左移归位（6 键）。
        let mut homing_lefts = 0;
        for _ in 0..6 {
            assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Left));
            w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Sent);
            homing_lefts += 1;
        }
        assert_eq!(homing_lefts, 6);
        assert_eq!(w.ch_homings, 1);

        let mut post_actions = Vec::new();
        let mut all_effects = Vec::new();
        for _ in 0..40 {
            let out = w.step(&c);
            all_effects.extend(w.take_effects());
            if let StepOutcome::Act(act) = out {
                post_actions.push(act);
                w.on_action_receipt(act, bot_engine::ActionReceipt::Sent);
                if w.phase() == WkPhase::ChallengeRetreat {
                    break;
                }
            }
        }
        assert_eq!(post_actions, vec![ActionKind::Back], "不得反复左移或盲按确认，必须安全退出");
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        assert!(w.done_slots.contains(&0));
        assert!(all_effects.iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "challenge-missing")));
        assert!(!all_effects.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("全部挑战已完成"))));
    }

    #[test]
    fn challenge_all_missing_after_done_card_never_triggers_confirm_tail() {
        let o = ocr(vec![word("挑战清单", 0.2, 0.09), word("返回", 0.1, 0.92)]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_scan = 2;
        w.ch_cursor_done = true;
        w.ch_vanish_rescans = 1;
        w.ch_homings = MAX_CHALLENGE_HOMINGS;

        assert_eq!(w.step(&c), StepOutcome::Wait);
        assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
        w.cooldown = 0;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        let effects = w.take_effects();
        assert!(effects.iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "challenge-missing")));
        assert!(!effects.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("全部挑战已完成"))));
    }

    #[test]
    fn challenge_window_right_of_target_steps_left_with_bounded_no_progress_exit() {
        let o = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big("02", 0.20, 0.25, 0.065),
            big("03", 0.50, 0.25, 0.065),
        ]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_homings = 1;

        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Left));
        assert_eq!(w.queue.len(), 1, "窗口右偏只单步左移，不重新发左×6");
        w.on_action_receipt(ActionKind::Left, bot_engine::ActionReceipt::Sent);
        w.cooldown = 0;

        // 首次仍停在 [2, 3]：先刷新复核旧帧。
        assert_eq!(w.step(&c), StepOutcome::Wait);
        assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
        w.cooldown = 0;

        // 刷新后仍无进展：安全退出并保留诊断截图。
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        assert!(w.take_effects().iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "challenge-wrong-landing")));
    }

    #[test]
    fn challenge_pending_confirm_refreshes_stale_frame_before_retrying() {
        let o = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big("01", 0.20, 0.25, 0.065),
            big("02", 0.50, 0.25, 0.065),
        ]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;

        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.ch_pending_confirm, Some((1, 0)));
        assert_eq!(w.ch_reentry, 1);
        w.on_action_receipt(ActionKind::Confirm, bot_engine::ActionReceipt::Sent);
        w.cooldown = 0;

        // 确认后若首拍仍返回旧清单帧，先刷新复核而非立刻重按 A。
        assert_eq!(w.step(&c), StepOutcome::Wait);
        assert!(w.take_effects().contains(&SideEffect::RefreshNavigation));
        w.cooldown = 0;

        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(w.ch_reentry, 2);
    }

    #[test]
    fn challenge_true_tail_completion_still_confirms_with_prior_card_evidence() {
        let o = ocr(vec![
            word("挑战清单", 0.2, 0.09),
            word("返回", 0.1, 0.92),
            big("01", 0.20, 0.25, 0.065),
        ]);
        let (b0, fw, fh) = challenge_frame(Some(0), false);
        let c = ctx_frame(&o, Screen::MainMenu, Some((&b0, fw, fh)), &[]);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.phase = WkPhase::ChallengeList;
        w.ch_scan_ready = true;
        w.ch_homings = 1;
        w.ch_local_done.insert(1);

        let mut all_effects = Vec::new();
        let mut hit_back = false;
        for _ in 0..60 {
            let out = w.step(&c);
            all_effects.extend(w.take_effects());
            if let StepOutcome::Act(act) = out {
                w.on_action_receipt(act, bot_engine::ActionReceipt::Sent);
                if act == ActionKind::Back {
                    hit_back = true;
                    break;
                }
            }
        }
        assert!(hit_back);
        assert_eq!(w.phase(), WkPhase::ChallengeRetreat);
        assert!(w.done_slots.contains(&0));
        assert!(all_effects.iter().any(|e| matches!(e, SideEffect::Log { text, .. } if text.contains("全部挑战已完成"))));
    }

    #[test]
    fn retreat_from_challenge_advances_the_slot() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.ch_retreat_blacklist = true;
        w.phase = WkPhase::ChallengeRetreat;
        w.step(&c);
        assert_eq!(w.slot_index, 1);
        assert_eq!(w.phase(), WkPhase::Flow);
        assert!(!w.challenge_mode);
    }

    #[test]
    fn region_pick_presses_random_once() {
        let o = ocr(vec![word("选择地区", 0.6, 0.5), word("随机", 0.5, 0.94)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Y), "先 Y 随机");
        assert!(w.pick_random_pressed);
    }

    #[test]
    fn team_confirm_moves_up_before_confirming() {
        let o = texts(&["要使用", "取消"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Up));
        w.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.queue.peek_for(c.screen), Some(ActionKind::Confirm));
    }

    #[test]
    fn all_slots_done_finishes_the_module() {
        let o = ocr(vec![
            big("", 0.20, 0.25, 0.10),
            word("对阵AI", 0.37, 0.057),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        for s in 0..MAX_ACTIVITY_SLOTS {
            w.done_slots.insert(s);
        }
        match w.step(&c) {
            StepOutcome::Done(msg) => assert!(msg.contains("周活动")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    #[test]
    fn stop_condition_respected() {
        let o = OcrResult::empty();
        let mut cfg = ModuleConfig::default();
        cfg.stop_after_matches = 2;
        let c = ctx_cfg(&o, Screen::MainMenu, cfg.clone());
        let mut w = WeeklyEvent::new();
        let mut c2 = c;
        c2.matches_done = 2;
        match w.step(&c2) {
            StepOutcome::Done(_) => {}
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    #[test]
    fn match_waits_except_for_the_skip_banner() {
        let o = OcrResult::empty();
        let c = ctx(&o, Screen::InMatch);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Yield);

        let o = texts(&["跳过比赛"]);
        let c = ctx(&o, Screen::InMatch);
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn reset_clears_the_phase() {
        let o = ocr(vec![word("挑战清单", 0.2, 0.09)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.challenge_mode = true;
        w.step(&c);
        assert_ne!(w.phase(), WkPhase::Flow);
        w.reset();
        assert_eq!(w.phase(), WkPhase::Flow);
        assert!(!w.challenge_mode);
    }

    #[test]
    fn unknown_page_falls_back_to_advance() {
        let o = OcrResult::empty();
        let c = ctx(&o, Screen::FullTime);
        assert_eq!(
            WeeklyEvent::new().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult),
            "认不出页面时走通用阶梯"
        );
    }

    #[test]
    fn effects_carry_the_navigation_log() {
        let o = ocr(vec![word("对阵AI", 0.37, 0.057)]);
        let c = ctx(&o, Screen::MainMenu);
        let mut w = WeeklyEvent::new();
        w.step(&c);
        let effects = w.take_effects();
        assert!(effects.iter().any(|e| matches!(e, SideEffect::Log { .. })));
    }

    /// 国际服比赛页（实机 2026-12-05 抓帧）的原文 OCR 词表。
    ///
    /// 三枚磁贴标题 + 各自的说明句 + 左上角「比赛」页签名 + 左下「返回」。
    /// 坐标就是 assets/vision-svc.exe --ocr-test
    /// tests/EfootballBot.Tests/TestData/hub_intl_new_ui.png 的真实输出，一字未改 ——
    /// 定位逻辑吃的是真 OCR 的误差，不是理想值。
    fn hub_page_ocr() -> OcrResult {
        ocr(vec![
            word("锦标赛", 0.069, 0.701),
            word("活动", 0.379, 0.698),
            word("eFootballr 联赛", 0.679, 0.696),
            word("初", 0.978, 0.696),
            word("赢得", 0.978, 0.756),
            word("参加锦标赛形制的活动。", 0.072, 0.768),
            word("参加活动以获得丰厚奖励！", 0.378, 0.757),
            word("争取升级至更高组别！", 0.679, 0.757),
            word("比赛", 0.057, 0.071),
            word("返回", 0.081, 0.909),
        ])
    }

    /// 新主页 7 磁贴（比赛 / 我的球队 / 合约 / 任务 / 每日小游戏 / 社区 / 退出游戏）。
    fn home_row_ocr() -> OcrResult {
        let labels = [
            "比赛",
            "我的球队",
            "合约",
            "任务",
            "每日小游戏",
            "社区",
            "退出游戏",
        ];
        ocr(labels
            .iter()
            .enumerate()
            .map(|(i, t)| word(t, 0.05 + 0.14 * i as f64, 0.700))
            .collect())
    }

    fn log_texts(w: &mut WeeklyEvent) -> Vec<String> {
        w.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                SideEffect::Log { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn hub_page_and_home_row_are_mutually_exclusive() {
        let hub = hub_page_ocr();
        let home = home_row_ocr();
        assert_eq!(hub_tile::visible_title_count(&hub), 3, "比赛页认得出 3 枚标题");
        assert!(
            hub_tile::find_main_menu_match_offset(&hub).is_none(),
            "比赛页底部没有主菜单卡行，不该定位到「比赛」卡"
        );
        assert_eq!(
            hub_tile::visible_title_count(&home),
            0,
            "主菜单没有比赛页磁贴标题"
        );
        assert_eq!(
            hub_tile::find_main_menu_match_offset(&home),
            Some(0),
            "主菜单「比赛」在第 1 格"
        );
    }

    /// 用户 m00467 报的现场：模块进了比赛页就再不动。
    ///
    /// 旧代码把这段导航挂在 ctx.screen == Screen::MainMenu 上，而比赛页被共享分类
    /// 判成 Screen::MatchHub，于是模块整段不接管 → 引擎退回共享决策的 StartMatch
    /// （映射成 A），每 1.5s 打一次当前焦点卡。
    #[test]
    fn match_hub_page_scans_the_activity_tile() {
        let o = hub_page_ocr();
        let c = ctx(&o, Screen::MatchHub);
        let mut w = WeeklyEvent::new();
        assert_eq!(
            w.step(&c),
            StepOutcome::Act(ActionKind::Left),
            "比赛页必须自己发键：先饱和归位最左"
        );
        assert_eq!(w.hub_step, 2, "「活动」在第 2 格 → start_slot=1 → hub_step=2");
        // 队列里剩：左×3 → 右×1 → A。
        let rest: Vec<_> = std::iter::from_fn(|| w.queue.peek_for(c.screen)).collect();
        let want = [
            ActionKind::Left,
            ActionKind::Left,
            ActionKind::Left,
            ActionKind::Right,
            ActionKind::Confirm,
        ];
        assert_eq!(rest, want.to_vec(), "归位最左后右移 1 格再按 A");
        let logs = log_texts(&mut w);
        assert!(
            logs.iter().any(|t| t.contains("「活动」在第 2 格")),
            "日志要写清定位结果，排障靠它：{logs:?}"
        );
    }

    /// 共享分类把主菜单飘成 MatchHub（新主页 7 磁贴）时，比赛页分支也不能抢跑。
    #[test]
    fn hub_scan_ignores_the_shared_screen_label() {
        let o = hub_page_ocr();
        for screen in [Screen::MatchHub, Screen::MainMenu, Screen::Unknown] {
            let c = ctx(&o, screen);
            let mut w = WeeklyEvent::new();
            assert_eq!(
                w.step(&c),
                StepOutcome::Act(ActionKind::Left),
                "{screen:?} 下同样要扫比赛页磁贴"
            );
            assert_eq!(w.hub_step, 2, "{screen:?} 下格位定位一致");
        }
    }

    /// 反向：主菜单即使被判成 MatchHub，也还是走共享紧凑序列「下×3 → 左×5 → 右×偏移 → A」。
    #[test]
    fn home_row_still_navigates_by_card_row_labels() {
        let o = home_row_ocr();
        let c = ctx(&o, Screen::MatchHub);
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Down), "主菜单先下到卡行");
        // begin() 只吐首键，剩下的 8 键还在队列里：下×2 → 左×5 → A（offset=0 无右键）。
        let rest: Vec<_> = std::iter::from_fn(|| w.queue.peek_for(c.screen)).collect();
        assert_eq!(rest.len(), 8, "下×2 + 左×5 + A");
        assert_eq!(
            rest.iter().filter(|a| **a == ActionKind::Down).count(),
            hub_tile::MAIN_MENU_DOWN_SAT - 1,
            "总共下×3，首键已经吐出去了"
        );
        assert_eq!(
            rest.iter().filter(|a| **a == ActionKind::Left).count(),
            hub_tile::MAIN_MENU_LEFT_SAT,
            "必须饱和归位最左"
        );
        assert_eq!(rest[7], ActionKind::Confirm, "最后一键才是 A");
        assert!(
            !rest.contains(&ActionKind::Right),
            "「比赛」在第 1 格，不该右移"
        );
        let logs = log_texts(&mut w);
        assert!(
            logs.iter().any(|t| t.contains("主菜单导航")),
            "主菜单分支要留日志：{logs:?}"
        );
    }

    /// 共享分类在主菜单上 MainMenu ↔ MatchHub 抖动时，不得清空队列重头再走一遍。
    #[test]
    fn main_menu_flicker_does_not_restart_navigation_queue() {
        let o = home_row_ocr();
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Act(ActionKind::Down));
        w.on_action_receipt(ActionKind::Down, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.step(&ctx(&o, Screen::MatchHub)), StepOutcome::Act(ActionKind::Down));
        w.on_action_receipt(ActionKind::Down, bot_engine::ActionReceipt::Sent);
        assert_eq!(w.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Act(ActionKind::Down));
        w.on_action_receipt(ActionKind::Down, bot_engine::ActionReceipt::Sent);
        // 3 个 Down 消费完后应直接进入 Left，绝不能被抖动重置回第 1 个 Down。
        assert_eq!(w.step(&ctx(&o, Screen::MatchHub)), StepOutcome::Act(ActionKind::Left));
    }

    /// 比赛页焦点白框已落在「活动」磁贴上时，直接按 A 进入，不做多余左移归位。
    #[test]
    fn match_hub_already_focused_on_activity_skips_rehoming() {
        let o = hub_page_ocr();
        let (fw, fh) = (640u32, 360u32);
        let mut buf = vec![0u8; (fw * fh * 4) as usize];
        for px in buf.chunks_mut(4) {
            px[0] = 20;
            px[1] = 18;
            px[2] = 16;
            px[3] = 255;
        }
        // 点亮第 2 格（索引 1 = 「活动」）的白框环
        let (x0, x1) = (0.355f64, 0.645f64);
        let (xa, xb) = ((fw as f64 * x0) as u32, (fw as f64 * x1) as u32);
        let (ya, yb) = ((fh as f64 * 0.22) as u32, (fh as f64 * 0.78) as u32);
        let (rx, ry) = (((fw as f64 * 0.005) as u32).max(1), ((fh as f64 * 0.005) as u32).max(1));
        for y in ya..yb {
            for x in xa..xb {
                if x < xa + rx || x >= xb - rx || y < ya + ry || y >= yb - ry {
                    let i = ((y * fw + x) * 4) as usize;
                    buf[i] = 250;
                    buf[i + 1] = 250;
                    buf[i + 2] = 250;
                }
            }
        }
        let mut c = ctx(&o, Screen::MatchHub);
        c.frame = Some((&buf, fw, fh));
        let mut w = WeeklyEvent::new();
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(w.queue.len() <= 1, "直接按 A 进入，不该再排左×4/右×1");
    }

    /// 比赛页停太久（20 拍起，每 5 拍一次）要 B 退回主菜单重进，不能原地等。
    #[test]
    fn hub_page_escape_returns_to_main_menu() {
        let o = hub_page_ocr();
        let c = ctx(&o, Screen::MatchHub);
        let mut w = WeeklyEvent::new();
        w.hub_step = 2;
        // 模块自己数的是「同界面连拍」：先摆到 19 拍，这一拍 step() 自增到 20 → 正好触发
        // NAV_ESCAPE_STREAK（20 起每 5 拍一次）。ctx.streak 是引擎侧的东西，这里不用。
        w.last_screen = WkScreen::None;
        w.streak = NAV_ESCAPE_STREAK - 1;
        assert_eq!(w.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(w.hub_step, 0, "退回主菜单要清零格位计数");
        let logs = log_texts(&mut w);
        assert!(
            logs.iter().any(|t| t.contains("比赛页停留过久")),
            "逃生要留日志：{logs:?}"
        );
    }
}
