//! 会话层：状态机 + 场次记账 + 超时判定。
//!
//! 对应正式版 `MatchPlay`：**场次 +1 只允许发生在这里**（架构锁 ARCH-MATCHPLAY-OWNED）。
//! 模块/决策层都不许自己 `matches_done += 1`。

use crate::decide::{ActionKind, Screen};
use crate::tracker::{MatchTick, MatchTracker, IDLE_LOG_INTERVAL_MS, MENU_VETO_LOG_INTERVAL_MS};
use crate::Observation;
use bot_core::catalog;

/// 作废本场后补按 B 的重试间隔（毫秒）。
///
/// 作废时发的第一下 B 会丢（过场动画、回放、「跳过」遮罩都会吞输入）。丢了之后
/// `match_voided` 让比赛计时永久停摆，画面却还在比赛里 —— 那是比「反复超时」更
/// 糟的静默卡死。所以只要帧还判在比赛内，就按这个节奏补按，直到看见菜单。
const VOID_ESCAPE_RETRY_MS: u64 = 8_000;
/// 补按上限。到这个数还不出去就当真的不动了：解除作废标记，让比赛计时重新走，
/// 半小时后至少会再有一轮「作废 + B」的机会，而不是彻底躺平。
///
/// 8 秒 × 15 ≈ 2 分钟，足够覆盖任何一次进球回放/中场休息。
const VOID_ESCAPE_MAX_TRIES: u32 = 15;

/// 引擎可调参数。全部来自 `AppConfig`（见 `bot_core::config`），不在这里写死业务值。
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub ocr_interval_ms: u64,
    pub ocr_interval_in_match_ms: u64,
    pub page_timeout_s: u64,
    /// 「加载中」页的超时（秒）。比 `page_timeout_s` 长得多。
    ///
    /// 为什么必须单列：国服点「下一步」后是**纯黑 + 白色 spinner** 的加载画面，
    /// 实测要 45 秒才进比赛；而普通菜单页 45 秒不动就是真卡死了。
    /// 用同一个阈值只能二选一 —— 要么误杀正常加载，要么让真卡死等太久。
    /// 配置项 `Timing.LoadingTimeoutS` 默认 300 秒（5 分钟）。
    pub loading_timeout_s: u64,
    pub match_timeout_min: u64,
    pub tap_hold_ms: u32,
    pub poll_ms: u64,
    /// 完成 N 场后自动停（0 = 无限）。
    pub stop_after_matches: u64,
    /// 完成 N 场关键比赛后自动停（0 = 无限）。
    pub stop_after_key_matches: u64,
    pub capture: String,
    pub pad_backend: String,
    /// 同一界面同一动作的重发窗口（毫秒）。按键被吞时靠它补救，
    /// 又不能小到变成连点或把网络/系统卡顿误判为无动作。默认 2800ms。
    pub retap_after_ms: u64,
    /// 比赛内挂机节奏的下限（毫秒）。对应 `Timing.IdleTapMinMs`。
    ///
    /// 为什么要在比赛内主动按：从判到 InMatch 到终场页之间有 6~20 分钟，
    /// 全程零输入会被游戏的「零输入判定」踢出去，也拿不到任何成就。
    /// 节奏压在这个区间内是刻意的 —— 比赛中 A 是传球/逼抢，不会暂停或退出。
    pub idle_tap_min_ms: u64,
    /// 比赛内挂机节奏的上限（毫秒）。对应 `Timing.IdleTapMaxMs`。
    pub idle_tap_max_ms: u64,
    /// 比赛内挂机点 RT 而不是 A。对应正式版 `MatchPlay.UseTriggerForIdleTap`。
    ///
    /// 国服必须开：A 在客户端里不再推进任何东西，且用户 2026-11-25 明确要求
    /// 国服不用 A。国际服保持 A（RT 是冲刺键）。
    pub idle_use_trigger: bool,
    /// 结算页连按 A 的目标次数。对应 `Timing.ResultAKeyCount`（默认 24）。
    pub result_a_key_count: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            ocr_interval_ms: 900,
            ocr_interval_in_match_ms: 2500,
            page_timeout_s: 45,
            loading_timeout_s: 300,
            match_timeout_min: 30,
            tap_hold_ms: 130,
            poll_ms: 200,
            stop_after_matches: 0,
            stop_after_key_matches: 0,
            capture: "Wgc".into(),
            pad_backend: "XInputProxy".into(),
            retap_after_ms: 2800,
            idle_tap_min_ms: 1000,
            idle_tap_max_ms: 4000,
            idle_use_trigger: false,
            result_a_key_count: 24,
        }
    }
}

/// 上报给 GUI 的统计。字段名与 `bot_ipc::Msg` 的 stats 事件一致。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineStats {
    pub matches_done: u64,
    pub key_matches: u64,
    pub players_maxed: u64,
    pub skipped: u64,
    pub elapsed_seconds: u64,
    pub last_error: Option<String>,
    pub perf: Option<String>,
}

/// 会话阶段。与 `bot_core::RunState` 对齐，但多了「已结束原因」。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionPhase {
    #[default]
    Idle,
    Running,
    Paused,
    Finished(String),
}

/// 超时类别。
///
/// 为什么必须分类而不是给一句话：两种超时的**处置完全不同**。
/// - [`TimeoutKind::Match`]：整场卡在 `InMatch`（正常一场 6~20 分钟，30 分钟还在
///   比赛里就是加时/点球，或者认错了界面）。正确处置是「作废本场 + 按一次 B 回
///   菜单 + 继续挂机」—— 会话不能停。用户在一场比赛进行到一半时重启软件，程序
///   唯一能做的也是这个，把它当致命错误直接停会话等于「中断过的比赛永远开不起来」。
/// - [`TimeoutKind::Page`]：同一页按什么都没反应，按多久都不会自己好，必须停会话
///   交给用户处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeoutKind {
    /// 停留在比赛内超过上限。
    Match { elapsed_min: u64, limit_min: u64 },
    /// 同一页面停留超过上限。
    Page { label: &'static str, limit_s: u64 },
}

impl TimeoutKind {
    /// 给用户看的整句（正式版日志是同一种口气：先说是什么，再说多久）。
    pub fn message(&self) -> String {
        match self {
            Self::Match {
                elapsed_min,
                limit_min,
            } => format!("比赛超时：已 {elapsed_min} 分钟（上限 {limit_min} 分钟）"),
            Self::Page { label, limit_s } => format!("页面超时：{label} 停留超过 {limit_s} 秒"),
        }
    }

    /// 这个超时要不要终止整个会话。只有页面超时是致命的。
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Page { .. })
    }
}

pub struct Session {
    phase: SessionPhase,
    module_id: Option<String>,
    /// 连续看到同一界面的轮数。
    streak: u32,
    last_screen: Screen,
    in_match: bool,
    matches_done: u64,
    key_matches: u64,
    last_action: ActionKind,
    /// 上一次「界面发生变化」的时刻（页面超时用）。
    last_change_ms: u64,
    /// 进入比赛的时刻（比赛超时用）。
    match_entered_ms: Option<u64>,
    /// 本场已经因超时被作废，回到菜单之前不再重复计时。
    ///
    /// 为什么需要：作废之后 `in_match` 依然后下一帧维持为真（游戏画面还在比赛里），
    /// 若不禁用，`check_timeout` 会立刻重新记基准、再等 30 分钟又超时一次 —— 用户
    /// 会看到「每半小时刷一条比赛超时」。只有真的离开了比赛（帧不再是 `InMatch`）
    /// 才解除，重新开赛时自然复位。
    match_voided: bool,
    /// 上一次为「作废本场」补按 B 的时刻与已重试次数。
    ///
    /// 为什么需要重试：作废时只发一次 B，但 B 打在过场/回放/停顿上是会丢的。
    /// 一旦丢了，`match_voided` 又让比赛计时永久停摆 —— 从「每半小时超时一次」
    /// 变成「静默卡死在比赛里，再也不动」。所以作废后只要帧还是比赛内，就每隔
    /// [`VOID_ESCAPE_RETRY_MS`] 补一次 B，直到真的看见菜单。
    void_escape_ms: Option<u64>,
    void_escape_tries: u32,
    /// 场次记账的状态机（对应正式版 `MatchSessionTracker`）。
    ///
    /// 它只回答「这一帧是不是比赛结束、这次结束可不可信」，**不碰场次计数**：
    /// +1 永远只发生在 [`Session::record_match`]。分开放是为了让「判定」和
    /// 「记账」各自可单测，也避免模块再自己算一遍（正式版为这事踩过
    /// 「场次虚高/漏计」）。
    tracker: MatchTracker,
    /// 上一次「比赛挂机随机点击」日志的时刻（60 秒节流）。
    last_idle_log_ms: u64,
    /// 上一次「判到菜单但本场不足 1 分钟」日志的时刻（30 秒节流）。
    last_menu_veto_log_ms: u64,
    /// 全部刷完后要接力过去的模块 id（正式版 `BotEngine.HandoffTo` 的落点）。
    ///
    /// 启动时由 `start()` 记下；模块返回 `Done` 时引擎读它决定是「切换模块继续跑」
    /// 还是「停会话」。为空 = 直接停。
    handoff_to: Option<String>,
    /// 上一次「进入当前页面」的时刻（绝对总上限基准，防止页内死循环永久不超时）。
    page_entered_ms: u64,
    /// 本模块自己的场次基线（正式版 `_matchBaseline`）。
    ///
    /// 接力之后「本模块的停止条件」必须从 0 数起，否则周活动设「3 场后停」
    /// 会被上一个模块打过的场次顶满 —— 一切换过去立刻停，等于接力没发生。
    match_baseline: u64,
    key_baseline: u64,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Self {
            phase: SessionPhase::Idle,
            module_id: None,
            streak: 0,
            last_screen: Screen::Unknown,
            in_match: false,
            matches_done: 0,
            key_matches: 0,
            last_action: ActionKind::None,
            last_change_ms: 0,
            page_entered_ms: 0,
            match_entered_ms: None,
            match_voided: false,
            void_escape_ms: None,
            void_escape_tries: 0,
            tracker: MatchTracker::new(),
            last_idle_log_ms: 0,
            last_menu_veto_log_ms: 0,
            handoff_to: None,
            match_baseline: 0,
            key_baseline: 0,
        }
    }

    pub fn phase(&self) -> &SessionPhase {
        &self.phase
    }

    pub fn is_running(&self) -> bool {
        self.phase == SessionPhase::Running
    }

    /// 暂停态。单步排障要在这里破例走一拍。
    pub fn is_paused(&self) -> bool {
        self.phase == SessionPhase::Paused
    }

    pub fn in_match(&self) -> bool {
        self.in_match
    }

    pub fn streak(&self) -> u32 {
        self.streak
    }

    pub fn module_id(&self) -> Option<&str> {
        self.module_id.as_deref()
    }

    pub fn last_action(&self) -> ActionKind {
        self.last_action
    }

    /// 启动前校验：模块必须存在、是 Scenario、接力目标必须在同服候选表里。
    pub fn start(&mut self, module_id: &str, handoff_to: Option<&str>) -> Result<(), String> {
        if self.is_running() || self.phase == SessionPhase::Paused {
            return Err("会话已在运行，请先停止".into());
        }
        let module = catalog::find(module_id).ok_or_else(|| format!("未知模块：{module_id}"))?;
        if module.kind != bot_core::ModuleKind::Scenario {
            return Err(format!("模块「{}」不是挂机场景", module.name));
        }
        if let Some(target) = handoff_to {
            let ok = catalog::handoff_candidates(module.id)
                .iter()
                .any(|m| m.id == target);
            if !ok {
                return Err(format!("接力目标 {target} 不在本服候选表"));
            }
        }

        self.phase = SessionPhase::Running;
        self.module_id = Some(module.id.to_string());
        self.handoff_to = handoff_to.map(|s| s.to_string());
        self.match_baseline = 0;
        self.key_baseline = 0;
        self.streak = 0;
        self.last_screen = Screen::Unknown;
        self.in_match = false;
        self.matches_done = 0;
        self.key_matches = 0;
        self.last_action = ActionKind::None;
        self.last_change_ms = 0;
        self.page_entered_ms = 0;
        self.match_entered_ms = None;
        self.match_voided = false;
        self.void_escape_ms = None;
        self.void_escape_tries = 0;
        self.reset_tracker();
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        if self.phase != SessionPhase::Running {
            return Err("只有运行中才能暂停".into());
        }
        self.phase = SessionPhase::Paused;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), String> {
        if self.phase != SessionPhase::Paused {
            return Err("只有暂停态才能继续".into());
        }
        self.phase = SessionPhase::Running;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        match self.phase {
            SessionPhase::Idle => Ok(()),
            _ => {
                self.phase = SessionPhase::Idle;
                self.module_id = None;
                self.in_match = false;
                self.match_entered_ms = None;
                self.match_voided = false;
                self.void_escape_ms = None;
                self.void_escape_tries = 0;
                self.last_action = ActionKind::None;
                self.reset_tracker();
                Ok(())
            }
        }
    }

    /// 吃一帧观察结果：维护 streak / in_match / 最近变化时刻。
    pub fn observe(&mut self, obs: &Observation) {
        if obs.screen == self.last_screen {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 1;
            self.last_screen = obs.screen;
        }

        // 比赛区间的进入/退出（比赛超时据此计时）
        //
        // **绝不能在这里写 `Some(0)` 当哨兵**。`observe()` 拿不到时钟，曾经用
        // `Some(0)` 表示「基准待定，由 check_timeout 补」，但 `check_timeout`
        // 只在 `is_none()` 时补 —— 哨兵于是永远留着，`now_ms - 0` 变成「进程
        // 启动至今的毫秒数」。后果：程序连续开过 30 分钟后，用户每次点「开始」，
        // 只要第一帧判到 `InMatch` 就立刻报「比赛超时：已 48 分钟」并杀会话，
        // 中断过的比赛再也开不起来（就是这个 bug）。
        // 正确做法是留 `None`，让 `check_timeout` 用真实时钟补基准。
        let now_in_match = obs.screen == Screen::InMatch;
        if now_in_match && !self.in_match {
            self.match_entered_ms = None;
            self.in_match = true;
        } else if !now_in_match && self.in_match {
            self.in_match = false;
            self.match_entered_ms = None;
            // 真的离开比赛了：作废标记解除，下一场重新计时。
            self.match_voided = false;
            self.void_escape_ms = None;
            self.void_escape_tries = 0;
        } else if !now_in_match {
            // 帧一直判在菜单/结算页：作废受理完了，可以重新计时。
            self.match_voided = false;
            self.void_escape_ms = None;
            self.void_escape_tries = 0;
        }
    }

    pub fn note_action(&mut self, action: ActionKind) {
        self.last_action = action;
    }

    /// 吃一帧观察结果并推进场次状态机（需要真实时钟）。
    ///
    /// 与 [`Session::observe`] 的差别只有一点：场次状态机要判断「本场已经走了
    /// 多久」「两场之间隔了多久」，这些都基于 `now_ms`。引擎里两者总是一起调，
    /// 所以合并成一个入口，避免模块漏调其中一半。
    pub fn observe_at(&mut self, obs: &Observation, now_ms: u64) -> MatchTick {
        self.observe(obs);
        use bot_core::catalog::ids;
        let league = matches!(self.module_id(), Some(ids::INTL_LEAGUE | ids::CN_MY_LEAGUE));
        let key_hint = league && (obs.screen == Screen::KeyMatchDialog || obs.key_match_hint);
        let tick = self.tracker.observe(obs.screen, now_ms, key_hint);
        if tick.started {
            self.in_match = true;
        }
        tick
    }

    /// 场次状态机（只读）。
    pub fn tracker(&self) -> &MatchTracker {
        &self.tracker
    }

    /// 会话结束时复位场次状态机。
    ///
    /// 必须清：`need_menu_before_restart` / `last_end_ms` 这些跨会话的残留会让
    /// 下一次点开始后头 90 秒不开赛（正式版 `RestartCooldown` 的副作用）。
    fn reset_tracker(&mut self) {
        self.tracker.reset();
        self.last_idle_log_ms = 0;
        self.last_menu_veto_log_ms = 0;
    }

    /// 这一帧要不要补一次「比赛内挂机随机点击」。
    ///
    /// 返回 `(动作, 本次间隔毫秒)`；`None` 表示不该点（不在比赛里、或还没到点）。
    ///
    /// 为什么要在比赛里主动按：从判到 `InMatch` 到终场页有 6~20 分钟，全程零
    /// 输入会被游戏的「零输入判定」踢出去，也拿不到任何成就。节奏用
    /// `idle_tap_min_ms..idle_tap_max_ms` 随机，不能固定 —— 固定间隔的输入序列
    /// 在回放/日志里一眼是机器人。
    ///
    /// 国服必须按 RT：A 在国服客户端里不再推进任何东西，用户 2026-11-25 明确
    /// 要求国服不用 A。国际服保持 A（RT 是冲刺键，按住会乱跑）。
    pub fn idle_tap(
        &mut self,
        cfg: &EngineConfig,
        screen: Screen,
        now_ms: u64,
        last_idle_ms: Option<u64>,
    ) -> Option<(ActionKind, u64)> {
        if screen != Screen::InMatch {
            return None;
        }
        let lo = cfg.idle_tap_min_ms.max(200);
        let hi = cfg.idle_tap_max_ms.max(lo);
        if hi == 0 {
            return None;
        }
        // 间隔在 [lo, hi] 均匀取；上次点到现在的用时不够就再等。
        let wait = lo + pseudo_random(now_ms ^ (self.streak as u64).wrapping_mul(0x9E37_79B9)) % (hi - lo + 1);
        if let Some(prev) = last_idle_ms {
            if now_ms.saturating_sub(prev) < wait {
                return None;
            }
        }
        let action = if cfg.idle_use_trigger {
            ActionKind::Next
        } else {
            ActionKind::Confirm
        };
        Some((action, wait))
    }

    /// 「比赛挂机中」日志该不该打（60 秒节流）。
    ///
    /// 比赛内每 1~4 秒就点一次，不节流日志会被刷爆 —— 正式版是每分钟一条。
    pub fn idle_log_due(&mut self, now_ms: u64) -> bool {
        // 0 = 从未打过：第一次必须放行，否则开局那一分钟的比赛内点击没有日志可查。
        if self.last_idle_log_ms != 0
            && now_ms.saturating_sub(self.last_idle_log_ms) < IDLE_LOG_INTERVAL_MS
        {
            return false;
        }
        self.last_idle_log_ms = now_ms;
        true
    }

    /// 「判到菜单但本场不足 1 分钟」这条误判警告该不该打（30 秒节流）。
    pub fn menu_veto_log_due(&mut self, now_ms: u64) -> bool {
        if self.last_menu_veto_log_ms != 0
            && now_ms.saturating_sub(self.last_menu_veto_log_ms) < MENU_VETO_LOG_INTERVAL_MS
        {
            return false;
        }
        self.last_menu_veto_log_ms = now_ms;
        true
    }

    /// 记一次比赛结束时的场次 +1。**全工程唯一允许 +1 的地方**。
    ///
    /// 调用方只能是引擎的 `tick`，且必须已经拿到 `ended_trusted == true`。
    pub fn record_match(&mut self, key: bool) {
        if self.phase != SessionPhase::Running {
            return;
        }
        self.matches_done = self.matches_done.saturating_add(1);
        if key {
            self.key_matches = self.key_matches.saturating_add(1);
        }
    }

    pub(crate) fn no_progress_since(&self) -> u64 { self.last_change_ms }

    /// 页内发生真实进展（如物品列表滚到新行、面板文字签名变化）时刷新无进度计时。
    ///
    /// 注意：只刷新 `last_change_ms`（无进度超时基准），不刷新 `page_entered_ms`
    /// （单页硬上限基准 = `page_timeout_s * 3`），防止页内来回抖动导致永久不超时。
    pub fn note_in_page_progress(&mut self, now_ms: u64) {
        if self.phase == SessionPhase::Running && self.last_change_ms > 0 {
            self.last_change_ms = now_ms;
        }
    }

    /// 页面超时 / 比赛超时。`now_ms` 由 IO 提供。
    ///
    /// 超时基准的语义是「**界面最后一次变化**的时刻」，不是「本轮观察」的时刻：
    /// - `streak == 1`（界面刚变）→ 重置基准；
    /// - 同一界面持续停留（streak 增长）→ 基准不动，时间继续累积；
    ///   这样才能判定「卡在同一页多久了」。
    pub fn check_timeout(&mut self, cfg: &EngineConfig, now_ms: u64) -> Option<TimeoutKind> {
        if !self.is_running() {
            return None;
        }
        // 界面刚变化：重置页面超时基准；进出比赛时记录比赛起点
        if self.streak <= 1 {
            self.last_change_ms = now_ms;
            self.page_entered_ms = now_ms;
        }
        if self.in_match && self.match_entered_ms.is_none() && !self.match_voided {
            self.match_entered_ms = Some(now_ms);
        }

        // 比赛超时优先：整场卡死比单页卡死更常见也更严重
        if let Some(entered) = self.match_entered_ms {
            let limit = cfg.match_timeout_min.saturating_mul(60_000);
            if limit > 0 && now_ms.saturating_sub(entered) > limit {
                return Some(TimeoutKind::Match {
                    elapsed_min: now_ms.saturating_sub(entered) / 60_000,
                    limit_min: cfg.match_timeout_min,
                });
            }
        }

        // 页面超时：加载页用更长的阈值。
        //
        // 为什么分开：国服点「下一步」后是纯黑 + 白色 spinner，实测要 45 秒
        // 才进比赛；而普通菜单页 45 秒不动就是真卡死。共用一个阈值只能二选一。
        let (limit_s, label) = if self.last_screen == Screen::Loading {
            (cfg.loading_timeout_s, "加载")
        } else {
            (cfg.page_timeout_s, self.last_screen.label())
        };
        // 比赛进行中（场次跟踪器仍处于 active 状态）时，过场/回放/球员特写卡偶发被判成
        // HasConfirm/Unknown/Loading，绝不能触发 45 秒页面超时把整场挂机直接停掉
        // （2026-12-06 03:43 实机：比赛踢到 11 分钟时因 45s HasConfirm 误判直接停机）。
        // 真卡死由 `match_timeout_min`（30 分钟）与 `tracker` 的 5 分钟无特征超时兜底：
        // 5 分钟后 `tracker.active()` 自动变 false，若仍停在结算弹窗才会触发页面超时。
        let in_active_match_transient = self.tracker.active()
            && matches!(
                self.last_screen,
                Screen::InMatch | Screen::HasConfirm | Screen::Unknown | Screen::Loading
            );
        let page_limit = limit_s.saturating_mul(1000);
        // 普通菜单页即使有页内滚动/焦点推进，也受 3 倍硬上限保护，防止页内死循环永久空转。
        let hard_limit = if self.last_screen == Screen::Loading {
            page_limit
        } else {
            page_limit.saturating_mul(3)
        };
        let idle_exceeded = self.last_change_ms > 0
            && now_ms.saturating_sub(self.last_change_ms) > page_limit;
        let hard_exceeded = self.page_entered_ms > 0
            && now_ms.saturating_sub(self.page_entered_ms) > hard_limit;
        if page_limit > 0
            && (idle_exceeded || hard_exceeded)
            && !self.in_match
            && !in_active_match_transient
        {
            return Some(TimeoutKind::Page { label, limit_s });
        }
        None
    }

    /// 作废「当前这场」但**不停会话**（比赛超时的软处置）。
    ///
    /// 与 [`Session::stop`] 的分工：页面超时按什么都没反应，只能停；而比赛超时
    /// 只是「这场等太久了」，游戏还在跑，正确处置是回菜单重开。这里只做三件事：
    /// 1. 场次状态机作废本场（`MatchTracker::void_active`，不记账，且立起
    ///    「须先见菜单才允许开下一场」的门 —— 否则下一帧还在 `InMatch` 会立刻
    ///    当新一场重新计时，半小时后又超时一次，死循环）；
    /// 2. 清掉比赛计时基准；
    /// 3. 置 `match_voided`：在真的离开比赛之前不再重新计时。
    ///
    /// 场次计数一律不动 —— 没打完的比赛不能算完成（与正式版「超时不计场次」一致）。
    pub fn void_match(&mut self, now_ms: u64) {
        self.tracker.void_active(now_ms);
        self.match_entered_ms = None;
        self.match_voided = true;
        // 让「比赛内挂机随机点击」重新起算：作废之后要按的是 B，不该被
        // 1~4 秒的随机节奏顶掉（那一拍必须立刻发给游戏）。
        self.last_idle_log_ms = 0;
    }

    /// 作废本场之后，是不是该再补一巴掌 B 了。
    ///
    /// 只在「已经作废 + 帧还是比赛内 + 距上次补按超过 8 秒 + 还没到 15 次」时返回
    /// `true`。引擎拿到 `true` 就重发一次 B 并调 [`Session::note_void_escape`]。
    ///
    /// 为什么由 session 判、引擎发：重试节奏属于「本场怎么处置」的一部分，和
    /// 场次记账同源；引擎只管把键发出去。
    pub fn void_escape_due(&self, now_ms: u64) -> bool {
        if !self.is_running() || !self.match_voided || !self.in_match {
            return false;
        }
        if self.void_escape_tries >= VOID_ESCAPE_MAX_TRIES {
            return false;
        }
        match self.void_escape_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= VOID_ESCAPE_RETRY_MS,
        }
    }

    /// 记一次补按。返回这一刻是第几次。到达上限时顺手解除作废标记，
    /// 让比赛计时重新走（否则画面真的不动时就是静默卡死）。
    pub fn note_void_escape(&mut self, now_ms: u64) -> u32 {
        self.void_escape_ms = Some(now_ms);
        self.void_escape_tries = self.void_escape_tries.saturating_add(1);
        if self.void_escape_tries >= VOID_ESCAPE_MAX_TRIES {
            // 补按这么多次还出不去：不再压制计时，至少半小时后能再冲一轮。
            self.match_voided = false;
            self.match_entered_ms = None;
        }
        self.void_escape_tries
    }

    /// 到达停手条件了吗。
    pub fn check_stop_condition(&self, cfg: &EngineConfig) -> Option<String> {
        // 用「本模块自己的场次」（扣掉接力基线）判停止：正式版 `_matchBaseline`
        // 就是干这个的 —— 否则接力过去的模块会立刻被上一个模块的场次顶满。
        let done = self.matches_done.saturating_sub(self.match_baseline);
        let key = self.key_matches.saturating_sub(self.key_baseline);
        if cfg.stop_after_matches > 0 && done >= cfg.stop_after_matches {
            return Some(format!("已完成 {done} 场，达到设定值"));
        }
        if cfg.stop_after_key_matches > 0 && key >= cfg.stop_after_key_matches {
            return Some(format!("已完成 {key} 场关键比赛，达到设定值"));
        }
        None
    }

    /// 已完成场次（模块只读）。
    pub fn matches_done(&self) -> u64 {
        self.matches_done
    }

    /// 已完成关键场（模块只读）。
    pub fn key_matches(&self) -> u64 {
        self.key_matches
    }

    /// 本模块自己的已完成场次（扣掉接力基线）。
    ///
    /// 模块看到的必须是这个：周活动配「3 场后停」，接力过去时上一个模块
    /// 已经打了 20 场，若把 20 传过去，模块第一拍就 `Done`。
    pub fn module_matches_done(&self) -> u64 {
        self.matches_done.saturating_sub(self.match_baseline)
    }

    /// 本模块自己的关键场次（扣掉接力基线）。
    pub fn module_key_matches(&self) -> u64 {
        self.key_matches.saturating_sub(self.key_baseline)
    }

    /// 接力目标（启动时配置的那个，`None` = 全部完成后直接停）。
    pub fn handoff_to(&self) -> Option<&str> {
        self.handoff_to.as_deref()
    }

    /// 接力切换：把会话挪到下一个模块，**会话不停、场次从 0 重新计数**。
    ///
    /// 正式版原文（`BotEngine.cs:720-734`）：「全部完成 → 接力「{next.Name}」继续
    /// 挂机（同一会话，场次从 0 重新计数）」，同时把 `_matchBaseline` /
    /// `_keyMatchBaseline` 重置到当前值 —— 也就是「本模块自己的场次」从 0 数起，
    /// 会话总数保留，成功切换后消费一次性接力目标。
    pub fn hand_off(&mut self, module_id: &str) -> Result<(), String> {
        if self.phase != SessionPhase::Running {
            return Err("只有运行中的会话才能接力".into());
        }
        let module = catalog::find(module_id).ok_or_else(|| format!("未知模块：{module_id}"))?;
        if module.kind != bot_core::ModuleKind::Scenario {
            return Err(format!("模块「{}」不是挂机场景", module.name));
        }
        if let Some(prev) = self.module_id.as_deref() {
            let ok = catalog::handoff_candidates(prev)
                .iter()
                .any(|m| m.id == module_id);
            if !ok {
                return Err(format!("接力目标 {module_id} 不在 {prev} 的本服候选表"));
            }
        }
        // 基线 = 接力那一刻的累计值：`matches_done` 继续累加（GUI 的「完成场次」
        // 是全程总数，用户要看的是「这一晚总共打了多少场」），而模块自己的
        // 停止条件用 `matches_done - match_baseline`，从 0 重新数起。
        self.handoff_to = None;
        self.match_baseline = self.matches_done;
        self.key_baseline = self.key_matches;
        self.module_id = Some(module.id.to_string());
        self.streak = 0;
        self.last_screen = Screen::Unknown;
        self.in_match = false;
        self.last_action = ActionKind::None;
        self.last_change_ms = 0;
        self.page_entered_ms = 0;
        self.match_entered_ms = None;
        // 接力 ≈ 换一套菜单流程：上一个模块的「本场已作废」不能带到新模块，
        // 否则新模块会永久丢掉比赛计时保护。
        self.match_voided = false;
        self.void_escape_ms = None;
        self.void_escape_tries = 0;
        self.reset_tracker();
        Ok(())
    }

    pub fn stats(&self, started: Option<std::time::Instant>) -> EngineStats {
        EngineStats {
            matches_done: self.matches_done,
            key_matches: self.key_matches,
            players_maxed: 0,
            skipped: 0,
            elapsed_seconds: started.map(|s| s.elapsed().as_secs()).unwrap_or(0),
            last_error: None,
            perf: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(screen: Screen) -> Observation {
        Observation {
            screen,
            score: 0.9,
            evidence: String::new(),
            words: 0,
            dets: 0,
            hold: None,
            blind: false,
            ..Default::default()
        }
    }

    #[test]
    fn start_validates_module() {
        let mut s = Session::new();
        assert!(s.start("nope", None).is_err());
        assert!(s.start("intlprematch", None).is_err(), "工具模块不能当场景");
        assert!(s.start("intl", None).is_ok());
    }

    #[test]
    fn cannot_start_twice() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        assert!(s.start("intl", None).is_err());
    }

    #[test]
    fn pause_resume_cycle() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.pause().unwrap();
        assert_eq!(*s.phase(), SessionPhase::Paused);
        s.resume().unwrap();
        assert!(s.is_running());
    }

    #[test]
    fn streak_counts_same_screen() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        for _ in 0..4 {
            s.observe(&obs(Screen::FullTime));
        }
        assert_eq!(s.streak(), 4);
        s.observe(&obs(Screen::MatchHub));
        assert_eq!(s.streak(), 1, "换界面必须重置 streak");
    }

    #[test]
    fn record_match_only_while_running() {
        let mut s = Session::new();
        s.record_match(false);
        assert_eq!(s.matches_done, 0, "未启动不能记账");

        s.start("intl", None).unwrap();
        s.record_match(true);
        assert_eq!(s.matches_done, 1);
        assert_eq!(s.key_matches, 1);

        s.pause().unwrap();
        s.record_match(false);
        assert_eq!(s.matches_done, 1, "暂停态不能记账");
    }

    #[test]
    fn stop_condition_on_matches() {
        let cfg = EngineConfig {
            stop_after_matches: 2,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.record_match(false);
        assert!(s.check_stop_condition(&cfg).is_none());
        s.record_match(false);
        assert!(s.check_stop_condition(&cfg).unwrap().contains("2 场"));
    }

    #[test]
    fn match_timeout_fires() {
        let cfg = EngineConfig {
            match_timeout_min: 1,
            ocr_interval_ms: 0,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe(&obs(Screen::InMatch));
        // 第一次调用设定基准
        assert!(s.check_timeout(&cfg, 1_000).is_none());
        // 超过 1 分钟
        let fired = s.check_timeout(&cfg, 62_000);
        let fired = fired.expect("比赛超时必须触发");
        assert_eq!(fired, TimeoutKind::Match { elapsed_min: 1, limit_min: 1 });
        assert!(fired.message().contains("比赛超时"));
    }

    #[test]
    fn entering_a_match_starts_the_clock_now_not_at_process_start() {
        // 回归用例（2026-12-02 用户报的「中断过的比赛永远开不起来」）：
        // 曾经 `observe()` 用 `Some(0)` 当「基准待定」的哨兵，而 `check_timeout`
        // 只在 `is_none()` 时补真实时钟 —— 哨兵永远留着，`now_ms - 0` 变成
        // 「进程启动至今的毫秒数」。程序开过 30 分钟后，每次点开始只要第一帧
        // 判到 InMatch 就立刻报「比赛超时：已 48 分钟」并杀会话。
        // 这里用 1 小时的大时钟模拟「软件已经开了很久」。
        let cfg = EngineConfig {
            match_timeout_min: 30,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe(&obs(Screen::InMatch));
        assert!(
            s.check_timeout(&cfg, 3_600_000).is_none(),
            "刚判到比赛时不该超时：基准必须从这一刻起算，不是从 0"
        );
        assert!(
            s.check_timeout(&cfg, 3_600_000 + 31 * 60_000).is_some(),
            "从进入比赛起算满 30 分钟才该超时"
        );
    }

    #[test]
    fn void_match_stops_the_clock_until_the_next_match() {
        // 作废之后必须停手：否则下一帧还在比赛里会立刻重新计时，
        // 半小时后再超时一次 —— 用户看到的是「每半小时刷一条」。
        let cfg = EngineConfig {
            match_timeout_min: 1,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe(&obs(Screen::InMatch));
        assert!(s.check_timeout(&cfg, 1_000).is_none());
        s.void_match(2_000);
        s.observe(&obs(Screen::InMatch));
        assert!(
            s.check_timeout(&cfg, 200_000).is_none(),
            "作废后的同一场不该再超时"
        );
        // 真的离开比赛再进来，重新计时。
        s.observe(&obs(Screen::MatchHub));
        s.observe(&obs(Screen::InMatch));
        assert!(
            s.check_timeout(&cfg, 260_000).is_none(),
            "新一场从这一刻起算"
        );
        assert!(s.check_timeout(&cfg, 400_000).is_some(), "新一场照样会超时");
    }

    #[test]
    fn void_match_does_not_count_the_match() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe(&obs(Screen::InMatch));
        s.void_match(1_000);
        assert_eq!(s.matches_done(), 0, "没打完的比赛不能算完成");
        assert!(!s.tracker().active(), "本场必须从状态机里作废");
    }

    #[test]
    fn page_timeout_fires_outside_match() {
        let cfg = EngineConfig {
            page_timeout_s: 45,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();

        // 真实时序：每轮先 observe 再 check_timeout
        s.observe(&obs(Screen::Unknown)); // streak=1：界面刚出现，设基准
        assert!(s.check_timeout(&cfg, 1_000).is_none());

        // 同一界面持续停留：streak 增长，基准不再重置
        s.observe(&obs(Screen::Unknown)); // streak=2
        assert!(
            s.check_timeout(&cfg, 47_000).is_some(),
            "同一页停留超过 45 秒必须报页面超时"
        );
    }

    #[test]
    fn page_timeout_resets_when_screen_changes() {
        let cfg = EngineConfig {
            page_timeout_s: 45,
            ..Default::default()
        };
        let mut s = Session::new();
        s.start("intl", None).unwrap();

        s.observe(&obs(Screen::Unknown));
        assert!(s.check_timeout(&cfg, 1_000).is_none());

        // 界面变了 → 基准重置，之前的等待不该继续累计
        s.observe(&obs(Screen::MatchHub));
        assert!(
            s.check_timeout(&cfg, 47_000).is_none(),
            "换页后必须重新计时"
        );
    }

    #[test]
    fn match_interval_tracks_enter_exit() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        assert!(!s.in_match());
        s.observe(&obs(Screen::InMatch));
        assert!(s.in_match());
        s.observe(&obs(Screen::FullTime));
        assert!(!s.in_match());
    }

    #[test]
    fn idle_tap_only_inside_a_match() {
        let cfg = EngineConfig::default();
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        assert!(s.idle_tap(&cfg, Screen::MatchHub, 1_000, None).is_none());
        let hit = s.idle_tap(&cfg, Screen::InMatch, 1_000, None);
        assert!(hit.is_some(), "比赛内必须按节奏点击");
        let (action, _) = hit.unwrap();
        assert_eq!(action, ActionKind::Confirm, "国际服默认按 A");
    }

    #[test]
    fn idle_tap_uses_trigger_on_cn() {
        let mut cfg = EngineConfig::default();
        cfg.idle_use_trigger = true;
        let mut s = Session::new();
        s.start("cndaily", None).unwrap();
        let (action, _) = s.idle_tap(&cfg, Screen::InMatch, 0, None).unwrap();
        assert_eq!(action, ActionKind::Next, "国服必须按 RT，A 不推进");
    }

    #[test]
    fn idle_tap_respects_the_configured_window() {
        let mut cfg = EngineConfig::default();
        cfg.idle_tap_min_ms = 2_000;
        cfg.idle_tap_max_ms = 3_000;
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        let (_, wait) = s.idle_tap(&cfg, Screen::InMatch, 0, None).unwrap();
        assert!(
            (2_000..=3_000).contains(&wait),
            "间隔必须落在配置窗口内，实际 {wait}"
        );
        // 刚点过 → 还没到间隔 → 不点
        assert!(s.idle_tap(&cfg, Screen::InMatch, 500, Some(0)).is_none());
        // 超过窗口上限 → 必点
        assert!(s.idle_tap(&cfg, Screen::InMatch, 10_000, Some(0)).is_some());
    }

    #[test]
    fn idle_log_is_throttled_to_a_minute() {
        let mut s = Session::new();
        assert!(s.idle_log_due(1_000));
        assert!(!s.idle_log_due(30_000), "60 秒内不该重复打日志");
        assert!(s.idle_log_due(61_000 + 1_000));
    }

    #[test]
    fn menu_veto_log_is_throttled_to_half_a_minute() {
        let mut s = Session::new();
        assert!(s.menu_veto_log_due(1_000));
        assert!(!s.menu_veto_log_due(20_000));
        assert!(s.menu_veto_log_due(31_000 + 1_000));
    }

    #[test]
    fn stop_resets_the_match_tracker() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe_at(&obs(Screen::InMatch), 1_000);
        assert!(s.tracker().active());
        s.stop().unwrap();
        assert!(!s.tracker().active());
        assert_eq!(
            s.tracker().last_end_reason(),
            crate::tracker::MatchEndReason::None,
            "停止后不该残留上一场的结束原因"
        );
    }

    #[test]
    fn trusted_end_counts_but_timeout_does_not() {
        let mut s = Session::new();
        s.start("intl", None).unwrap();
        s.observe_at(&obs(Screen::InMatch), 0);
        // 终场页：可信
        let tick = s.observe_at(&obs(Screen::FullTime), 600_000);
        assert!(tick.ended && tick.ended_trusted);
        if tick.ended_trusted {
            s.record_match(tick.key_match);
        }
        assert_eq!(s.matches_done(), 1);

        // 再开一场：必须先回菜单解锁「须先见菜单」的门，然后进比赛、再 5 分钟无特征。
        s.observe_at(&obs(Screen::MatchHub), 650_000);
        s.observe_at(&obs(Screen::InMatch), 700_000);
        let tick = s.observe_at(&obs(Screen::HasConfirm), 700_000 + 300_001);
        assert!(tick.ended && !tick.ended_trusted, "超时不该记账");
        if tick.ended_trusted {
            s.record_match(tick.key_match);
        }
        assert_eq!(s.matches_done(), 1, "超时必须不计场次");
    }

    #[test]
    fn active_match_does_not_fatal_page_timeout_on_45s_has_confirm_glitch() {
        // 2026-12-06 03:43 实机回归：比赛进行中（tracker.active()==true）持续 50 秒被误判为
        // HasConfirm，绝不能触发 45 秒页面超时停机。
        let mut s = Session::new();
        let cfg = EngineConfig::default();
        s.start("intlweekly", None).unwrap();
        s.observe_at(&obs(Screen::InMatch), 1_000);
        assert!(s.check_timeout(&cfg, 1_000).is_none());

        // 切入 HasConfirm（streak=1 设 last_change_ms=10_000），50 秒后仍处于同一场活跃比赛中
        s.observe_at(&obs(Screen::HasConfirm), 10_000);
        assert!(s.check_timeout(&cfg, 10_000).is_none());
        s.observe_at(&obs(Screen::HasConfirm), 60_000);
        assert!(
            s.check_timeout(&cfg, 60_000).is_none(),
            "活跃比赛期间的 HasConfirm 误判不能触发 45s 致命页面超时"
        );
    }

    #[test]
    fn in_page_progress_extends_idle_timeout_until_hard_cap() {
        let mut s = Session::new();
        let cfg = EngineConfig {
            page_timeout_s: 45,
            ..EngineConfig::default()
        };
        s.start("intl", None).unwrap();
        s.observe_at(&obs(Screen::ItemList), 1_000);
        assert!(s.check_timeout(&cfg, 1_000).is_none());

        // 慢机逐行扫描：每 25 秒有真实页内进展，80 秒内不触发 45 秒无进度超时
        s.observe_at(&obs(Screen::ItemList), 26_000);
        s.note_in_page_progress(26_000);
        assert!(s.check_timeout(&cfg, 26_000).is_none());

        s.observe_at(&obs(Screen::ItemList), 55_000);
        s.note_in_page_progress(55_000);
        assert!(s.check_timeout(&cfg, 55_000).is_none());

        s.observe_at(&obs(Screen::ItemList), 80_000);
        assert!(
            s.check_timeout(&cfg, 80_000).is_none(),
            "距离上次页内进展仅 25 秒，不应触发 45 秒页面超时"
        );

        // 超过 3 倍硬上限（135 秒）即使不断有页内变动也必须停机防死循环
        s.note_in_page_progress(120_000);
        s.observe_at(&obs(Screen::ItemList), 137_000);
        assert!(
            matches!(s.check_timeout(&cfg, 137_000), Some(TimeoutKind::Page { .. })),
            "超过 3 倍页内硬上限必须超时"
        );
    }
}

/// 极简伪随机：`bot-engine` 不引 `rand`（多一个依赖就多一份构建风险）。
///
/// 只用在这里决定「这次挂机点击隔多久」，对分布没有统计要求，只要同一输入稳定、
/// 相邻输入离散即可。SplitMix64 的收尾位混合足够。
fn pseudo_random(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
