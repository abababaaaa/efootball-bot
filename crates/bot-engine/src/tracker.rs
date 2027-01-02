//! 场次跟踪 + 流程记忆：对应正式版 `Core/Bot/Match/MatchFlowMemory.cs`。
//!
//! 正式版这里踩过四次坑，逐条照搬（不要自己另做一套）：
//!
//! 1. **重开冷却 90 秒**（`RestartCooldown`）：结算页/回放页偶尔会被角区兜底误判成
//!    InMatch，关场后一两秒就"又开一场"，一场比赛被反复计数。真实流程里两场之间
//!    必然要回主页/选难度/加载，远不止这么多秒 —— 用户 2026-11-13 反馈「完成场次 76、
//!    游戏战绩 29 场」就是这么来的。
//! 2. **关场后必须先见到菜单才能开下一场**（`MenuGateMaxWait` 5 分钟兜底）：结算链
//!    （回放、统计、奖励弹窗）里角区探针经常把某一帧判成 InMatch，靠时间冷却挡不住。
//! 3. **「回到菜单」关场的最小时长 60 秒**（`MenuCloseMinDuration`）：真比赛一场 6~20
//!    分钟，绝无可能 60 秒内打完；但进球庆祝/回放 CG 只要几秒就能骗出一次菜单类判定
//!    （2026-11-20 实机 00:34:35：进球后庆祝 CG 被判 MatchHub，一场走了 21 秒的「比赛」
//!    被计入完成场次）。
//! 4. **超时收尾不计场次**（`MatchEndReason::Timeout`）：连续 5 分钟没再出现比赛特征
//!    就关场，但没见到终场页，不能算打完 —— 这条专治「场次虚高」。
//!
//! 架构约束：**场次 +1 只允许发生在 `Session::record_match`**，本模块只回答
//! 「这一帧是否结束了一场比赛、这次结束可不可信」。模块/决策层都不许自己加场次。

use crate::decide::Screen;

/// 关场后的重开冷却：结算/回放页被误判成 InMatch 时靠它挡住「一场算两次」。
pub const RESTART_COOLDOWN_MS: u64 = 90_000;
/// 「须先见菜单」的门最多挡这么久：某些场景没有显式的主页回调，死守会变成永远不开赛。
pub const MENU_GATE_MAX_WAIT_MS: u64 = 300_000;
/// 「回到菜单」关场的最小时长：真比赛不可能 60 秒打完，拦下的都是误判。
pub const MENU_CLOSE_MIN_DURATION_MS: u64 = 60_000;
/// 比赛内连续这么久没有任何比赛特征 → 按超时关场（不可信、不计场次）。
pub const IN_MATCH_TIMEOUT_MS: u64 = 300_000;
/// 「菜单类关场被拦下」日志的节流间隔（进球 CG 可能连续几帧都像菜单，别刷屏）。
pub const MENU_VETO_LOG_INTERVAL_MS: u64 = 30_000;
/// 比赛内挂机节奏日志的节流间隔：比赛动辄 20 分钟，每拍一条会把日志刷爆。
pub const IDLE_LOG_INTERVAL_MS: u64 = 60_000;

/// 一场比赛是怎么收尾的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchEndReason {
    /// 还没结束过。
    #[default]
    None,
    /// 见到终场页/结算页（比分 + 球员评价）—— 权威信号。
    FullTime,
    /// 直接回到比赛页/主菜单 —— 没看到终场页也算结束（弹窗链被跳过的场景）。
    Menu,
    /// 连续 5 分钟没再出现比赛特征：可能卡在回放/结算页，也可能画面判定丢了。
    /// **这种「结束」不可靠，调用方不得计入完成场次。**
    Timeout,
}

impl MatchEndReason {
    /// 这次「结束」是否可信（见到终场页或直接回到菜单）。
    pub fn is_trusted(self) -> bool {
        matches!(self, Self::FullTime | Self::Menu)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "未知",
            Self::FullTime => "终场页",
            Self::Menu => "回到菜单",
            Self::Timeout => "超时",
        }
    }
}

/// 一帧喂给跟踪器的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MatchTick {
    /// 这一帧刚开赛。
    pub started: bool,
    /// 这一帧判到一场结束（含超时收尾）。
    pub ended: bool,
    /// 这次结束可信（见到终场页 / 回到菜单）。**只有可信的才计入场次。**
    pub ended_trusted: bool,
    /// 刚结束的这场是关键比赛。
    pub key_match: bool,
    /// 刚结束这场的用时（毫秒）。
    pub duration_ms: Option<u64>,
    /// 本轮因为「本场才刚开始」把一次菜单类关场拦下了（供上层打日志）。
    pub menu_close_suppressed: bool,
}

impl MatchTick {
    pub fn duration_text(&self) -> String {
        match self.duration_ms {
            // 负时长（系统时钟被校正/回拨）不再输出「-4 分钟」这种误导文字。
            Some(ms) if ms > 0 => format!("{:02}:{:02}", ms / 60_000, (ms % 60_000) / 1000),
            Some(_) => "时长异常(时钟回拨)".to_string(),
            None => "--:--".to_string(),
        }
    }
}

/// 比赛场次跟踪器：首次 InMatch 视为开赛；终场页 / 回到菜单 / 5 分钟无比赛特征
/// 视为一场结束。Unknown / Popup / Loading 不会误关场次。
#[derive(Debug, Clone, Default)]
pub struct MatchTracker {
    active: bool,
    last_in_match_ms: u64,
    /// `None` = 从未结束过；`Some(t)` = 上次关场时刻。
    last_end_ms: Option<u64>,
    saw_key: bool,
    /// 关场后必须先见到菜单，才允许开下一场（会话开始时允许半途接管直接开赛）。
    need_menu_before_restart: bool,
    need_menu_since_ms: u64,
    started_at_ms: Option<u64>,
    was_key: bool,
    last_end_reason: MatchEndReason,
    menu_close_suppressed: bool,
    /// 上一帧是否在比赛内（供上层做「刚开赛/刚结束」的推断，也用于日志）。
    last_screen: Screen,
}

impl MatchTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// 本场首次被判为 InMatch 的时刻。
    pub fn started_at_ms(&self) -> Option<u64> {
        self.started_at_ms
    }

    pub fn was_key_match(&self) -> bool {
        self.was_key
    }

    pub fn last_end_reason(&self) -> MatchEndReason {
        self.last_end_reason
    }

    pub fn last_end_trusted(&self) -> bool {
        self.last_end_reason.is_trusted()
    }

    pub fn last_screen(&self) -> Screen {
        self.last_screen
    }

    /// 场景识别到自己的主页/菜单时调用：解除「须先见菜单」的门。
    ///
    /// 为什么需要外部通知：国服天梯/周活动这类没有显式的「主页」分类，
    /// 光靠 `Screen::MatchHub` 判不出来，死守会变成永远不开赛。
    pub fn mark_at_menu(&mut self) {
        self.need_menu_before_restart = false;
    }

    /// 主动作废当前场次（重启游戏跳过普通比赛后调用）：清在场状态与关键比赛标记，
    /// 否则重启后回到联赛主页会被误判成「一场比赛结束」，凭空多算一场。
    pub fn abort(&mut self) {
        self.active = false;
        self.last_end_ms = None;
        self.need_menu_before_restart = false;
        self.started_at_ms = None;
        self.saw_key = false;
        self.was_key = false;
        self.last_end_reason = MatchEndReason::None;
        self.menu_close_suppressed = false;
    }

    /// 作废「当前这一场」，但**保留开赛前的菜单门**（比赛超时专用）。
    ///
    /// 与 [`MatchTracker::abort`] 的差别只有一点：`abort` 是「这场根本没发生过」，
    /// 连门一起拆；这里是「这场打太久了，认输不记场次，等我回到菜单再开下一场」——
    /// 门必须立起来，否则下一帧还在 `InMatch` 就会立刻当新一场重新计时，
    /// 30 分钟后再超时一次，等于死循环。
    ///
    /// 不清 `last_end_ms` 之外的记账位、也不写 `last_end_reason`：这场比赛**没有结束**，
    /// 只是不再等了，所以场次不会 +1（`MatchTick::ended` 走不到记账分支）。
    pub fn void_active(&mut self, now_ms: u64) {
        self.active = false;
        self.started_at_ms = None;
        self.saw_key = false;
        self.was_key = false;
        self.menu_close_suppressed = false;
        self.last_end_reason = MatchEndReason::None;
        self.need_menu_before_restart = true;
        self.need_menu_since_ms = now_ms;
    }

    /// 会话开始/停止时清空全部状态（等价正式版的「重启游戏后 `MatchFlowMemory.Clear()`」）。
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// 观察一帧；返回本轮的比赛状态变化。
    ///
    /// `saw_key_hint`：这一帧是否见到关键比赛证据（弹窗/文案）。
    pub fn observe(&mut self, screen: Screen, now_ms: u64, saw_key_hint: bool) -> MatchTick {
        self.last_screen = screen;
        // 预告在开赛前出现。取消返回菜单、重启或终场后不再沿用。
        if !self.active
            && (screen.is_hub_screen()
                || matches!(screen, Screen::BootSplash | Screen::TitleScreen | Screen::NotLoggedIn))
        {
            self.saw_key = false;
        }
        if saw_key_hint
            && (self.active || matches!(screen, Screen::KeyMatchDialog | Screen::DifficultyPage | Screen::MatchStartPage))
        {
            self.saw_key = true;
        }
        self.menu_close_suppressed = false;

        // 回到菜单/主页：解除「必须先见菜单才能开下一场」的门。
        // 用 `is_hub_screen()`（MainMenu / MatchHub / LeaguePage）严格对应
        // 正式版 `MatchHub | MainMenu | (LeaguePage && isHome)`——**不能**换成
        // `is_menu_like()`，那还含说明页/比赛历史/积分页，从主页点进去就算关场。
        let at_menu = screen.is_hub_screen();
        if at_menu {
            self.need_menu_before_restart = false;
        }

        if screen == Screen::InMatch {
            if !self.active {
                // 结算链里的「比赛帧」（回放/统计/奖励页误判）：没回菜单、或还在冷却期内，
                // 都不是新的一场。
                if self.need_menu_before_restart
                    && now_ms.saturating_sub(self.need_menu_since_ms) < MENU_GATE_MAX_WAIT_MS
                {
                    return MatchTick::default();
                }
                if let Some(last_end) = self.last_end_ms {
                    if now_ms.saturating_sub(last_end) < RESTART_COOLDOWN_MS {
                        return MatchTick::default();
                    }
                }
                self.started_at_ms = Some(now_ms);
                self.saw_key |= saw_key_hint;
            }
            self.last_in_match_ms = now_ms;
            self.active = true;
            return MatchTick {
                started: self.started_at_ms == Some(now_ms),
                ..MatchTick::default()
            };
        }

        if !self.active {
            return MatchTick::default();
        }

        // `FullTime` 是「比分 + 球员评价」的终场/结算页 —— 对应正式版
        // `MatchEndReason.FullTime` 的触发条件（`MatchBrain.Classify` 第 17 条）。
        let match_over = screen.is_result_like();
        let mut back_to_menus = screen.is_hub_screen();
        let timed_out = now_ms.saturating_sub(self.last_in_match_ms) >= IN_MATCH_TIMEOUT_MS;

        // 「回到菜单」类关场的最小感知时长：拦下的都是进球 CG 之类的单帧误判。
        if back_to_menus && !timed_out {
            if let Some(started) = self.started_at_ms {
                if now_ms.saturating_sub(started) < MENU_CLOSE_MIN_DURATION_MS {
                    back_to_menus = false;
                    self.menu_close_suppressed = true;
                }
            }
        }

        if !(match_over || back_to_menus || timed_out) {
            return MatchTick {
                menu_close_suppressed: self.menu_close_suppressed,
                ..MatchTick::default()
            };
        }

        let duration_ms = self
            .started_at_ms
            .map(|started| now_ms.saturating_sub(started));

        self.active = false;
        self.need_menu_before_restart = true;
        self.need_menu_since_ms = now_ms;
        self.was_key = std::mem::take(&mut self.saw_key);
        self.last_end_reason = if match_over {
            MatchEndReason::FullTime
        } else if back_to_menus {
            MatchEndReason::Menu
        } else {
            MatchEndReason::Timeout
        };
        self.last_end_ms = Some(now_ms);
        self.started_at_ms = None;

        MatchTick {
            started: false,
            ended: true,
            ended_trusted: self.last_end_reason.is_trusted(),
            key_match: self.was_key,
            duration_ms,
            menu_close_suppressed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(
        tracker: &mut MatchTracker,
        screen: Screen,
        now: u64,
    ) -> MatchTick {
        tracker.observe(screen, now, false)
    }

    #[test]
    fn first_in_match_starts_a_match() {
        let mut t = MatchTracker::new();
        let tick = feed(&mut t, Screen::InMatch, 1_000);
        assert!(tick.started);
        assert!(t.active());
        assert_eq!(t.started_at_ms(), Some(1_000));
    }

    #[test]
    fn full_time_end_is_trusted() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        feed(&mut t, Screen::InMatch, 60_000);
        let tick = feed(&mut t, Screen::FullTime, 600_000);
        assert!(tick.ended && tick.ended_trusted);
        assert_eq!(tick.duration_ms, Some(600_000));
        assert_eq!(t.last_end_reason(), MatchEndReason::FullTime);
        assert_eq!(tick.duration_text(), "10:00");
    }

    #[test]
    fn menu_close_needs_a_minute() {
        // 进球庆祝 CG 被判成菜单：21 秒的「比赛」不能被算作结束。
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        let tick = feed(&mut t, Screen::MatchHub, 21_000);
        assert!(!tick.ended);
        assert!(tick.menu_close_suppressed);
        assert!(t.active(), "拦下的一轮不改任何状态，继续观察");
    }

    #[test]
    fn menu_close_after_a_minute_counts() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        let tick = feed(&mut t, Screen::MatchHub, 300_000);
        assert!(tick.ended && tick.ended_trusted);
        assert_eq!(t.last_end_reason(), MatchEndReason::Menu);
    }

    #[test]
    fn timeout_end_is_not_trusted() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        // 中间一直是 Unknown（画面判定丢了），超过 5 分钟
        let tick = feed(&mut t, Screen::Unknown, 400_000);
        assert!(tick.ended);
        assert!(!tick.ended_trusted, "超时收尾不得计入完成场次");
        assert_eq!(t.last_end_reason(), MatchEndReason::Timeout);
    }

    #[test]
    fn restart_cooldown_blocks_double_count() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        feed(&mut t, Screen::FullTime, 600_000); // 关场
        t.mark_at_menu();
        // 结算页残留被误判成 InMatch：3 秒后不行
        let tick = feed(&mut t, Screen::InMatch, 603_000);
        assert!(!tick.started, "冷却期内不得开新场");
        // 撑过 90 秒才可以
        let tick = feed(&mut t, Screen::InMatch, 691_000);
        assert!(tick.started);
    }

    #[test]
    fn menu_gate_blocks_restart_until_menu_seen() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        feed(&mut t, Screen::FullTime, 600_000); // 关场，need_menu = true
        // 冷却期过后仍必须先见到菜单
        let tick = feed(&mut t, Screen::InMatch, 800_000);
        assert!(!tick.started, "没回菜单不得开新场");
        // 见到菜单解除门
        feed(&mut t, Screen::MatchHub, 810_000);
        let tick = feed(&mut t, Screen::InMatch, 820_000);
        assert!(tick.started);
    }

    #[test]
    fn menu_gate_expires_after_five_minutes() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        feed(&mut t, Screen::FullTime, 600_000);
        // 场景没有主页回调（国服天梯），5 分钟后必须放行，否则永远不开赛
        let tick = feed(&mut t, Screen::InMatch, 600_000 + MENU_GATE_MAX_WAIT_MS + 1_000);
        assert!(tick.started);
    }

    #[test]
    fn popup_and_loading_never_close_a_match() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        for (i, screen) in [Screen::HasConfirm, Screen::Loading, Screen::Unknown].iter().enumerate() {
            let tick = feed(&mut t, *screen, 60_000 * (i as u64 + 1));
            assert!(!tick.ended, "{screen:?} 不该关场");
        }
        assert!(t.active());
    }

    #[test]
    fn cancelled_key_dialog_and_repeated_results_do_not_tag_next_match() {
        let mut t = MatchTracker::new();
        t.observe(Screen::KeyMatchDialog, 0, true);
        feed(&mut t, Screen::LeaguePage, 1_000);
        feed(&mut t, Screen::InMatch, 5_000);
        assert!(!feed(&mut t, Screen::FullTime, 605_000).key_match);
        feed(&mut t, Screen::LeaguePage, 610_000);
        t.observe(Screen::FullTime, 620_000, true);
        feed(&mut t, Screen::InMatch, 710_000);
        assert!(!feed(&mut t, Screen::FullTime, 1_310_000).key_match);
    }

    #[test]
    fn key_match_hint_is_sticky_within_the_match() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        t.observe(Screen::InMatch, 1_000, true);
        let tick = feed(&mut t, Screen::FullTime, 600_000);
        assert!(tick.key_match, "本场见过关键比赛证据，收尾时必须是关键场");
        // 下一场从干净状态开始
        feed(&mut t, Screen::MatchHub, 610_000);
        feed(&mut t, Screen::InMatch, 700_000);
        // 这一场没有任何关键比赛证据 → 收尾时不该是关键场
        // （`was_key_match()` 在比赛进行中仍返回上一场的值，与正式版
        // `WasKeyMatch` 语义一致，所以只能在收尾后判）。
        let tick = feed(&mut t, Screen::FullTime, 1_400_000);
        assert!(!tick.key_match, "新一场不得继承上一场的关键标记");
        assert!(!t.was_key_match());
    }

    #[test]
    fn abort_clears_pending_state() {
        let mut t = MatchTracker::new();
        feed(&mut t, Screen::InMatch, 0);
        t.abort();
        assert!(!t.active());
        assert!(t.last_end_reason() == MatchEndReason::None);
        // 重启后回联赛主页不该被误判成「一场结束」
        let tick = feed(&mut t, Screen::MatchHub, 1_000);
        assert!(!tick.ended);
    }
}
