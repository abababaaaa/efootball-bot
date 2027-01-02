//! 国服周活动状态机（`CnWeeklyScenario.cs` 971 行 + 5 个分部类的逐条移植）。
//!
//! 取代 `cn.rs` 里那个 7 值 `CnPhase` 的粗粒度占位。**为什么必须重写**：
//!
//! 占位版按「页面规则表命中哪个名字就按哪个键」分派，实战里有四处直接卡死：
//!
//! 1. **主页到不了活动列表**。国服主页是「页签 + 卡行」，占位版只按一次 A，
//!    而 A 落在哪张卡上取决于游戏记住的焦点位置（实机 2026-11-05：三拍导航
//!    永远到不了目的地）。切换页签后重新读图，定位左侧「比赛活动」再点击。
//! 2. **难度页两个版本**。2026-10-18 旧版没有底行「取消/确认」（A=勾选、RT=确定），
//!    2026-11-04 起是国际服同款底行。占位版只有横排游标一套配方。
//! 3. **巡回赛主要奖励要靠 i 弹窗核验 x/x**。主页的绿勾只表示「已有奖励被领过」，
//!    不代表拿满。占位版从不进 i，于是「全满」永远判不出来，活动刷不完也不换卡。
//! 4. **挑战活动是一整套子流程**（扫描卡号、锁/勾像素、游标列位、翻页探测、重进刷新），
//!    占位版把挑战清单当成「按 A 就行」的展示页，进去就再也出不来。
//!
//! ## 两个反直觉的硬约束（都来自实机事故，别「优化」掉）
//!
//! - **盖层弹窗的推进词必须在 `y<0.82`**：对阵表底栏的「RT 下一步」在 y≈0.93，
//!   不限 y 会把干净的对阵表判成「有弹窗」→ 交共享流程按 B → B 退不掉 → 死循环。
//!   这一条在判定层 [`crate::cn_weekly_brain::center_popup_word`] 里。
//! - **活动卡指纹**：活动列表右移到末尾只饱和不换卡。不记「刚刷满的是哪张卡」，
//!   就会「全满 → 退列表 → 槽位+1 → 又是同一张卡 → 全满」无限打转
//!   （实机 2026-11-20：槽位从 1 涨到 306，空转 7 小时，接力永不触发）。

use std::collections::BTreeSet;

use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;


use crate::cn_advance;
use crate::cn_weekly_brain as brain;
use crate::cn_weekly_brain::CwScreen;
use crate::{advance, check_stop, ModuleContext, Scenario, StepOutcome};

/// 引擎一拍的实际节流间隔（`Engine::tick` 按 `OcrIntervalMs` 节流，默认 900ms）。
/// 此前按 200ms 折算且叠加了 `seq.len()`，导致 3.2s 冷却在实机上被放大为 26~36 秒并触发 45s 页面超时。
const POLL_MS: u32 = 900;
const fn frames(ms: u32) -> u32 {
    ms.div_ceil(POLL_MS)
}

/// 活动列表的卡位上限（正式版 `MaxEventSlots`）。超过它说明「右移只会饱和」。
pub const MAX_EVENT_SLOTS: i64 = 6;

/// 主页导航连续失败几次后暂停（正式版 `_attempts > 4`）。
const MAX_HOME_ATTEMPTS: u32 = 4;
/// 连续落在识别不出的页面的次数上限（正式版 `_navUnknown > 6`）。
const MAX_UNKNOWN_ESCAPES: u32 = 6;
/// 未知页 OCR 原文的打印节流（正式版 20 秒一条）。
const UNKNOWN_LOG_MS: u64 = 20_000;
/// 卡死时的暂停时长（正式版 `return 8000`）。
const STUCK_PAUSE_MS: u32 = 8000;
/// 主页导航的等待时长（正式版 `return 3200`）。
const HOME_NAV_WAIT_MS: u32 = 3200;
/// B 退的等待时长（正式版 `return 2400`）。
const BACK_WAIT_MS: u32 = 2400;
/// 进场/推进的等待时长（正式版 `return 2800`）。
const ENTER_WAIT_MS: u32 = 2800;
/// 阵容配置的等待时长（正式版 `return 2600`）。
const SQUAD_WAIT_MS: u32 = 2600;
/// 开赛的等待时长（正式版 `return 3400`）。
const LAUNCH_WAIT_MS: u32 = 3400;
/// 控制方式「点小人」的预算（正式版 `MaxAiControlFixPerRun = 5`）。
const MAX_AI_CONTROL_FIX: u32 = 5;
/// 两次点小人之间至少隔多久（正式版 `< 3s → return 1200`）。
const AI_CONTROL_COOLDOWN_MS: u32 = 3000;
/// 控制方式预算耗尽后的告警节流（正式版 60 秒一条）。
const AI_CONTROL_LOG_MS: u64 = 60_000;
/// 阵容配置最多试几次（正式版 `_squadTries < 3`）。
const MAX_SQUAD_TRIES: u32 = 3;
/// 巡回赛设置核验最多试几次（正式版 `_tourSettingsTries < 3`）。
const MAX_TOUR_SETTINGS_TRIES: u32 = 3;
/// 挑战清单重进最多几次（正式版 `_chRefreshs > 3`）。
const MAX_CHALLENGE_REFRESHES: u32 = 3;
/// 挑战清单「连续按 A 未进入」上限（正式版 `_chStaleA >= 3`）。
const MAX_CHALLENGE_STALE_A: u32 = 3;
/// 挑战清单翻页探测上限（正式版 `_chEdgeProbes < 3`）。
const MAX_CHALLENGE_EDGE_PROBES: u32 = 3;
/// 同一张卡反复进入的容忍次数（正式版 `_chRepeatEnters >= 2`）。
const MAX_CHALLENGE_REPEATS: u32 = 2;
/// 未通关就按兜底判通关所需的最少局数（正式版 `_chCurPlays < 2`）。
const MIN_CHALLENGE_PLAYS_BEFORE_CLEAR: u32 = 2;
/// 「重新挑战」鼠标点几次后改按 RT（正式版 `_rechallengeTries < 2`）。
const MAX_RECHALLENGE_CLICKS: u32 = 2;

/// 国服周活动的七个阶段（正式版 `CwPhase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CwPhase {
    /// 找门：主页 → 活动列表 → 介绍页 → 对阵表 → 活动主页。
    #[default]
    Flow,
    /// 阵容配置（RS 菜单选「活动加成」+ 自动配置）。
    SquadSetup,
    /// 开赛前（RT 教练入场）。
    LaunchReady,
    /// 打完一张卡，退回活动列表换下一张。
    Retreating,
    /// 挑战清单：逐卡挑战。
    ChallengeList,
    /// 退出挑战活动（重进清单刷锁态，或拉黑换活动）。
    ChallengeRetreat,
    /// 全部刷完，B 退回主页后交给接力模块。
    Handoff,
}

impl CwPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Flow => "找门",
            Self::SquadSetup => "阵容配置",
            Self::LaunchReady => "开赛前",
            Self::Retreating => "退回列表",
            Self::ChallengeList => "挑战清单",
            Self::ChallengeRetreat => "退出挑战",
            Self::Handoff => "接力",
        }
    }
}

/// 国服周活动状态机。
pub struct CnWeekly {
    phase: CwPhase,
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    cooldown: u32,
    effects: Vec<SideEffect>,
    in_match: bool,

    // ---- 界面记忆 ----
    last_screen: CwScreen,
    streak: u32,
    attempts: u32,
    /// 全局轮数（AI 控制的冷却与日志节流都用它，不依赖 `ctx.streak` 的换屏清零）。
    round: u64,
    /// 上次看到的活动场次（用来判定「一场结束」）。
    last_matches_done: u64,

    // ---- 主页导航 ----
    nav_tries: usize,
    nav_unknown: u32,
    last_unknown_log: Option<u64>,

    /// 本轮队列是否来自「主页导航」（若中途已进入活动列表/介绍页，立刻清空残留键，
    /// 避免主页导航里的 `Right` 误按在「对阵电脑 | 对阵玩家」顶栏上切进 PVP）。
    queue_from_home_nav: bool,
    pending_event_slot: Option<usize>,
    event_move: Option<(u64, u8)>,
    // ---- 活动槽位 ----
    slot_index: i64,
    /// 活动列表中已检测出右上角绿勾的活动槽位（拉黑，绝不再进入）。
    event_done_slots: BTreeSet<i64>,

    // ---- 阵容配置 ----
    squad_configured: bool,
    squad_tries: u32,
    menu_applied: bool,

    // ---- 巡回赛设置核验 ----
    tour_ready: bool,
    tour_settings_tries: u32,
    tour_panel_reopens: u32,

    // ---- 教练签下 ----
    coach_signs: u32,

    // ---- 控制方式（右上角「手柄 | 小人」）----
    ai_fix_tries: u32,
    ai_fix_round: Option<u64>,
    last_ai_log: Option<u64>,

    // ---- 主要奖励 i 弹窗核验 ----
    reward_stage: u8,
    reward_popup_gave_up: bool,
    reward_continue_until_match: bool,
    last_full_card_sig: String,

    // ---- 重新挑战确认 ----
    rechallenge_tries: u32,

    /// 赛后「活动内升级奖励」链（阵容奖励 / 特殊奖励 / 领取结果弹窗 / 重新挑战确认）。
    ///
    /// 单独一个状态机而不是塞进本文件的阶段里：这四页与阶段无关（赛后可能落在
    /// Flow 或 LaunchReady），底栏只有「RT 下一步」，且领取结果弹窗的背景就是
    /// 活动主页 —— 交给阶段分派会被当普通确认页跳过、或按 A 前往比赛后**弹窗
    /// 永远关不掉**。`cn_reward` 已经在国服我的联赛里跑通，直接复用。
    reward: crate::cn_reward::RewardState,

    // ---- 挑战子流程 ----
    challenge_mode: bool,
    ch_local_done: BTreeSet<i64>,
    ch_blocked: BTreeSet<i64>,
    ch_current_card: i64,
    ch_cur_plays: u32,
    ch_stale_a: u32,
    ch_refreshes: u32,
    ch_retreat_reenter: bool,
    ch_repeat_enters: u32,
    ch_match_since_enter: bool,
    ch_edge_probes: u32,
    ch_last_visible: String,

    // ---- 晋级之路「前往比赛」过场保护（避免开赛前 ~2s 过场 None 误发 B）----
    match_transition_since: Option<std::time::Instant>,
    transition_none_since: Option<std::time::Instant>,
}

impl Default for CnWeekly {
    fn default() -> Self {
        Self::new()
    }
}

fn event_mark(ctx: &ModuleContext<'_>, slot: usize) -> bool {
    let (left, right) = [(0.08, 0.36), (0.38, 0.67), (0.69, 0.98)][slot.min(2)];
    crate::weekly::card_mark(ctx, left, right).is_some()
}

impl CnWeekly {
    pub fn new() -> Self {
        Self {
            phase: CwPhase::Flow,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            cooldown: 0,
            effects: Vec::new(),
            in_match: false,
            last_screen: CwScreen::None,
            streak: 0,
            attempts: 0,
            round: 0,
            last_matches_done: 0,
            nav_tries: 0,
            nav_unknown: 0,
            last_unknown_log: None,
            queue_from_home_nav: false,
            pending_event_slot: None,
            event_move: None,
            slot_index: 0,
            event_done_slots: BTreeSet::new(),
            squad_configured: false,
            squad_tries: 0,
            menu_applied: false,
            tour_ready: false,
            tour_settings_tries: 0,
            tour_panel_reopens: 0,
            coach_signs: 0,
            ai_fix_tries: 0,
            ai_fix_round: None,
            last_ai_log: None,
            reward_stage: 0,
            reward_popup_gave_up: false,
            reward_continue_until_match: false,
            last_full_card_sig: String::new(),
            rechallenge_tries: 0,
            reward: crate::cn_reward::RewardState::new(),
            challenge_mode: false,
            ch_local_done: BTreeSet::new(),
            ch_blocked: BTreeSet::new(),
            ch_current_card: 0,
            ch_cur_plays: 0,
            ch_stale_a: 0,
            ch_refreshes: 0,
            ch_retreat_reenter: false,
            ch_repeat_enters: 0,
            ch_match_since_enter: false,
            ch_edge_probes: 0,
            ch_last_visible: String::new(),
            match_transition_since: None,
            transition_none_since: None,
        }
    }

    pub fn phase(&self) -> CwPhase {
        self.phase
    }

    pub fn slot_index(&self) -> i64 {
        self.slot_index
    }

    pub fn is_challenge_mode(&self) -> bool {
        self.challenge_mode
    }

    // ---- 基础设施 ----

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

    /// 压入一串按键并立即吐第一枚。
    ///
    /// 冷却 = 等待拍数 + 键数：等待从**最后一枚键发完**才开始算，否则一段 10 枚键的
    /// 导航会在第 2 枚之后就开始倒计时，最后那枚 A 之后的 3 秒缩水成 1 秒，
    /// 页面还没变就重发一次（正是正式版 2026-11-25「连按 A 45 秒被判超时」的成因）。
    fn begin(&mut self, seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.pending_event_slot = None;
        self.event_move = None;
        self.queue_from_home_nav = false;
        const CN_MENU_SCREENS: [Screen; 4] = [
            Screen::MainMenu,
            Screen::MatchHub,
            Screen::CnWeeklyPage,
            Screen::Unknown,
        ];
        if CN_MENU_SCREENS.contains(&self.queue_screen) {
            self.queue.replace(&CN_MENU_SCREENS, seq.iter().copied());
        } else {
            self.queue.replace_on(self.queue_screen, seq.iter().copied());
        }
        self.cooldown = frames(wait_ms);
        self.next()
    }

    fn begin_one(&mut self, action: ActionKind, wait_ms: u32) -> StepOutcome {
        self.begin(&[action], wait_ms)
    }

    fn wait(&mut self, ms: u32) -> StepOutcome {
        self.cooldown = frames(ms);
        StepOutcome::Wait
    }

    fn next(&mut self) -> StepOutcome {
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    /// 队列优先 / 冷却递减。`None` = 本拍可以继续走业务判定。
    fn gate(&mut self) -> Option<StepOutcome> {
        if !self.queue.is_empty() {
            return Some(self.next());
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return Some(StepOutcome::Wait);
        }
        None
    }

    fn set_phase(&mut self, phase: CwPhase) {
        self.phase = phase;
        self.attempts = 0;
    }

    /// 国服本页推进（严格按本页尝试轮次：第 1 轮手柄 RT → 第 2 轮手柄 A → 第 3 轮起鼠标点按钮）。
    fn cn_advance_here(
        &mut self,
        ctx: &ModuleContext<'_>,
        what: &str,
        fallback: Option<(f64, f64)>,
        words: &[&str],
    ) -> StepOutcome {
        let attempt = if self.attempts > 0 {
            self.attempts as u32
        } else {
            self.streak.max(1)
        };
        cn_advance::advance_at(ctx, attempt, what, fallback, words, &mut self.effects)
    }

    // ---- 控制方式核验（右上角点「小人」）----

    /// 高光如果停在「手柄」上，就点一下右上角的「小人」让 AI 接管。
    ///
    /// 为什么值得为一个图标写 30 行：国服这个开关决定「谁在操控球员」。停在手柄上时
    /// 挂机的按键会真的去操控球员（乱跑、乱传），而且比赛照样结束 —— 从日志上看
    /// 一切正常，只有比分难看。
    /// 核验右上角「手柄 | 小人」控制方式。
    /// 返回 `true` 表示当前处于「手柄」态且正在切「小人」，调用方本拍应等待切完再推进（绝不直接开赛）。
    fn ensure_ai_control(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> bool {
        // 比赛中不折腾：这条 UI 只在赛前页面存在。
        if self.in_match || ctx.screen == Screen::InMatch {
            return false;
        }
        // 「重新挑战」弹窗上点图标会点到弹窗背后。
        if cw == CwScreen::RechallengeConfirm {
            return false;
        }
        let ml_is_league = crate::cn_myleague::is_cn_home(ctx.ocr)
            || crate::cn_myleague::is_peak_ladder_activity_home(ctx.ocr);
        if !brain::is_control_probe_page(cw, ml_is_league) {
            return false;
        }
        let mode = if cw == CwScreen::PromotionRoadHome {
            let pr = brain::detect_promotion_road_control_mode(ctx.frame);
            if pr != brain::ControlMode::Unknown {
                pr
            } else {
                brain::detect_control_mode(ctx.frame)
            }
        } else {
            brain::detect_control_mode(ctx.frame)
        };
        match mode {
            brain::ControlMode::AiAgent => {
                if self.ai_fix_tries > 0 {
                    self.info("控制方式：高光已在「小人（AI 代理）」上，托管正常");
                    self.ai_fix_tries = 0;
                }
                return false;
            }
            brain::ControlMode::Unknown => return false,
            brain::ControlMode::PlayerPad => {}
        }
        if self.ai_fix_tries >= MAX_AI_CONTROL_FIX {
            let due = self
                .last_ai_log
                .map_or(true, |r| self.round.saturating_sub(r) * POLL_MS as u64 >= AI_CONTROL_LOG_MS);
            if due {
                self.last_ai_log = Some(self.round);
                self.warn(format!(
                    "控制方式：已点「小人」{MAX_AI_CONTROL_FIX} 次仍未生效（可能被游戏吞掉），本次运行不再折腾"
                ));
            }
            return false;
        }
        if let Some(r) = self.ai_fix_round {
            let elapsed_ms = self.round.saturating_sub(r) * POLL_MS as u64;
            if elapsed_ms < AI_CONTROL_COOLDOWN_MS as u64 {
                // 刚点过：在所有非主菜单的赛前页面上继续拦住推进，等「小人」真正亮起
                return !cw.is_home();
            }
        }
        self.ai_fix_round = Some(self.round);
        self.ai_fix_tries += 1;
        let tries = self.ai_fix_tries;
        let block_advance = !cw.is_home();
        let foreground = block_advance && tries >= 2;
        self.info(format!(
            "控制方式：高光在「手柄」上 → 先点「小人」切教练模式（第 {tries}/{MAX_AI_CONTROL_FIX} 次，当前页 {}）",
            cw.label()
        ));
        self.effects.push(SideEffect::Click {
            x: brain::AI_AGENT_ICON_X,
            y: brain::AI_AGENT_ICON_Y,
            hold_ms: 70,
            foreground,
        });
        block_advance
    }

    // ---- 重新挑战确认（走鼠标，默认焦点已在「资金」上）----

    fn confirm_rechallenge(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.rechallenge_tries < MAX_RECHALLENGE_CLICKS {
            self.rechallenge_tries += 1;
            let n = self.rechallenge_tries;
            self.info(format!(
                "重新挑战确认：点「资金 5000」确认（第 {n} 次，不走取消）"
            ));
            self.effects.push(SideEffect::Click {
                x: 0.510,
                y: 0.542,
                hold_ms: 70,
                foreground: false,
            });
            return self.wait(1500);
        }
        self.rechallenge_tries = 0;
        self.warn("重新挑战确认：鼠标点两次没生效，改按国服推进键序（RT→A→鼠标）");
        self.cn_advance_here(ctx, "重新挑战确认", None, &["确定", "确认", "下一步"])
    }

    // ---- 主页 → 活动列表 ----

    fn navigate_to_event_list(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        self.nav_tries += 1;
        let (label, target) = if cw == CwScreen::HomeMatch {
            // 下键可能落到天梯。只点左卡标题，不接受中间卡、顶栏或活动说明。
            let card = ctx.ocr.words_in(0.06, 0.46, 0.33, 0.80);
            let title = card.iter().copied().find(|w| {
                let text = w.norm().norm().replace(' ', "");
                text == "比赛活动" || (text == "比赛" && card.iter().any(|right| {
                    right.norm().norm() == "活动"
                        && (right.y - w.y).abs() < 0.02
                        && (0.0..0.10).contains(&(right.x - w.x))
                }))
            });
            ("比赛活动", title)
        } else {
            ("比赛", ctx.ocr.words_in(0.30, 0.025, 0.46, 0.13).into_iter()
                .find(|w| w.norm().norm().replace(' ', "") == "比赛"))
        };
        let point = target.map(|word| (word.x, word.y)).or_else(|| {
            matches!(cw, CwScreen::HomeClub | CwScreen::HomeSigning | CwScreen::HomeShop)
                .then_some(brain::MATCH_TAB)
        });
        if let Some((x, y)) = point {
            self.info(format!("主页导航：点击「{label}」({x:.3}, {y:.3})，等待回读"));
            self.effects.push(SideEffect::Click { x, y, hold_ms: 70, foreground: false });
            return self.wait(HOME_NAV_WAIT_MS);
        }
        if cw == CwScreen::HomeMatch {
            self.warn("未定位到左侧「比赛活动」，等待重读，跳过确认");
            return self.wait(900);
        }
        // 推荐页漏读顶栏时只切页签，绝不预排下移或确认。
        use ActionKind::{Left, Right, Up};
        let out = self.begin(&[Up, Up, Left, Left, Left, Left, Right], 1200);
        self.queue_from_home_nav = true;
        out
    }

    // ---- 活动列表 → 进活动（仅刷「对阵电脑」PVE，绝不碰「对阵玩家」PVP）----

    fn enter_event(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(800);
        }
        // 严防误入 PVP：检测到顶部白色胶囊在「对阵玩家」上，立刻切回「对阵电脑」
        if brain::is_pvp_tab_selected(ctx.frame) {
            self.warn("活动列表当前停在「对阵玩家」（PVP），立刻上左切回「对阵电脑」（PVE）");
            return self.begin(&[ActionKind::Up, ActionKind::Left], 1200);
        }
        // 扫描当前活动列表卡片右上角绿勾：带绿勾的活动卡一律拉黑跳过，绝不误进已完成活动！
        let visible_events = brain::scan_event_list_cards(ctx.frame);
        for &(slot_u, checked) in &visible_events {
            if checked {
                if self.event_done_slots.insert(slot_u as i64) {
                    self.info(format!(
                        "活动列表：槽位 {slot_u} 右上角已有绿勾，已拉黑跳过"
                    ));
                }
            }
        }
        while self.slot_index <= MAX_EVENT_SLOTS && (self.event_done_slots.contains(&self.slot_index)
            || (self.slot_index < 3 && event_mark(ctx, self.slot_index as usize)))
        {
            self.slot_index += 1;
        }
        if !visible_events.is_empty()
            && self.slot_index >= visible_events.len() as i64
            && !brain::has_right_edge_peek_card(ctx.frame)
        {
            return self.finish_all_events(
                "活动列表所有可见活动卡均已打钩且右侧无更多活动，全部完成",
            );
        }
        if self.slot_index > MAX_EVENT_SLOTS {
            return self.finish_all_events(&format!(
                "槽位已刷到 {}（卡位上限 {MAX_EVENT_SLOTS}）：活动列表右移不会再换卡，可见活动已全部刷完",
                self.slot_index
            ));
        }
        self.attempts += 1;
        if self.attempts > 4 {
            if self.slot_index > 0 {
                let n = self.slot_index;
                self.effects.push(SideEffect::Capture { tag: "event-nav".into(), reason: format!("槽位 {n} 进入失败") });
                return StepOutcome::Error(format!("活动槽位 {n} 多次未能确认进入，无法判定全部完成"));
            }
            self.warn("活动列表：多次未进入活动卡，B 退回主页重新导航");
            self.set_phase(CwPhase::Flow);
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        let slot = self.slot_index.clamp(0, MAX_EVENT_SLOTS) as u32;
        self.info(format!(
            "活动列表（对阵电脑）：下进 PVE 卡行 → 左×4 归位首卡 → 右×{slot} 到槽位 {} → A 进活动",
            self.slot_index
        ));
        let mut seq = vec![ActionKind::Down];
        for _ in 0..4 {
            seq.push(ActionKind::Left);
        }
        for _ in 0..slot {
            seq.push(ActionKind::Right);
        }
        seq.push(ActionKind::Confirm);
        let first = self.begin(&seq, ENTER_WAIT_MS);
        self.pending_event_slot = Some(slot as usize);
        first
    }

    // 按下确认前重读当前活动卡，拒绝在另一页、PVP 页或已打勾的卡上消费旧指令。
    fn check_event_queue(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> bool {
        let Some(slot) = self.pending_event_slot else { return true; };
        let head = self.queue.clone().peek_for(ctx.screen);
        let confirm = head == Some(ActionKind::Confirm);
        let same_list = cw == CwScreen::EventsList && !ctx.screen.is_popup_like()
            && !brain::is_pvp_tab_selected(ctx.frame);
        let hash = ctx.frame.map(|(pixels,w,h)| bot_vision::ui_dhash(pixels,w,h));
        // 右移后必须看到卡行发生变化。保持队列不动，给界面三拍完成动画。
        if let (true, Some((before, tries)), Some(current)) = (same_list, self.event_move, hash) {
            if (before ^ current) & 0x0000_ffff_ffff_0000 != 0 {
                self.event_move = None;
            } else if tries < 3 {
                self.event_move = Some((before, tries + 1));
                return false;
            }
        }
        // 横向滚动后槽位是逻辑编号，扫描器给出的是视口内编号。
        if same_list && confirm && event_mark(ctx, slot) {
            self.slot_index = slot as i64 + 1;
        }
        let target_ok = !confirm || (ctx.frame.is_some()
            && !event_mark(ctx, slot)
            && !self.event_done_slots.contains(&(slot as i64))
            && brain::scan_event_list_cards(ctx.frame).iter().any(|&(n, done)| n == slot.min(2) && !done));
        if same_list && self.event_move.is_none() && target_ok && head.is_some() {
            if head == Some(ActionKind::Right) {
                self.event_move = hash.map(|h| (h, 0));
            }

            return true;
        }
        self.queue.clear();
        self.pending_event_slot = None;
        self.event_move = None;
        self.cooldown = 0;
        self.info("活动列表或目标卡状态已变化，撤销剩余按键并重新定位");
        false
    }

    // ---- 全部刷完 ----

    fn after_complete_module(&self, ctx: &ModuleContext<'_>) -> String {
        ctx.config.after_complete_module.trim().to_string()
    }

    fn finish_all_events(&mut self, reason: &str) -> StepOutcome {
        self.success(reason.to_string());
        StepOutcome::Done(format!("国服周活动：{reason}"))
    }

    // ---- 未知页逃生 ----

    fn escape_unknown(&mut self, ctx: &ModuleContext<'_>, why: &str) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(700);
        }
        let due = self
            .last_unknown_log
            .map_or(true, |r| self.round.saturating_sub(r) * POLL_MS as u64 >= UNKNOWN_LOG_MS);
        if due {
            self.last_unknown_log = Some(self.round);
            let digest: String = ctx
                .ocr
                .lines()
                .iter()
                .map(|l| l.text.replace(' ', ""))
                .collect::<Vec<_>>()
                .join(" | ");
            let digest: String = digest.chars().take(320).collect();
            self.log("Debug", format!("未知页面 OCR：{digest}"));
        }
        // 冷启动或转场空帧（无 OCR 文本）绝不盲按 B，
        // 避免用户在活动卡/子页面直接点「开始挂机」时被第一拍 B 踢回主页。
        if ctx.ocr.words.is_empty() {
            return self.wait(800);
        }
        // 任意页面切屏/加载过场常带 1~2 帧残留水印或过渡字：连续 ≥2 帧仍为未知页再按 B 逃生，
        // 避免在选完奖励/进入活动/开赛过场时第 1 帧就误按 B 被踢回上级菜单。
        if self.streak < 2 {
            return self.wait(600);
        }
        self.nav_unknown += 1;
        if self.nav_unknown > MAX_UNKNOWN_ESCAPES {
            let n = self.nav_unknown;
            self.nav_unknown = 0;
            self.error(format!(
                "连续 {n} 次落在无法识别的页面（{why}），暂停 8s 后重试（若反复出现请回报日志）"
            ));
            return self.wait(STUCK_PAUSE_MS);
        }
        let n = self.nav_unknown;
        self.warn(format!("页面无法识别（{why}）：B 返回上一页重走导航（第 {n} 次）"));
        self.begin_one(ActionKind::Back, BACK_WAIT_MS)
    }

    // ---- 挑战子流程 ----

    fn reset_challenge_state(&mut self) {
        self.challenge_mode = false;
        self.ch_local_done.clear();
        self.ch_blocked.clear();
        self.ch_current_card = 0;
        self.ch_cur_plays = 0;
        self.ch_stale_a = 0;
        self.ch_refreshes = 0;
        self.ch_retreat_reenter = false;
        self.ch_repeat_enters = 0;
        self.ch_match_since_enter = false;
        self.ch_edge_probes = 0;
        self.ch_last_visible.clear();
    }

    fn reset_reward_check_state(&mut self) {
        self.reward_stage = 0;
        self.reward_popup_gave_up = false;
        self.reward_continue_until_match = false;
    }

    fn enter_challenge_list_phase(&mut self) -> StepOutcome {
        if !self.challenge_mode {
            self.challenge_mode = true;
            self.success("检测到挑战清单：进入挑战子流程（默认光标即待挑战卡，评估后直接进入）");
        }
        self.set_phase(CwPhase::ChallengeList);
        self.wait(1200)
    }

    /// 挑战卡详情页：判本卡是否已通关。
    fn challenge_card_done_step(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        self.challenge_mode = true;
        if brain::challenge_reward_claimed(ctx.frame) {
            if self.ch_current_card > 0 {
                self.ch_local_done.insert(self.ch_current_card);
                self.ch_cur_plays = 0;
            }
            let n = self.ch_current_card;
            self.set_phase(CwPhase::ChallengeList);
            self.info(format!("卡 {n:02}：详情页右栏奖励带勾=本卡已完成，B 回清单换下一张"));
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        if ctx.ocr.joined_contains("首次以后")
            && self.ch_current_card > 0
            && !self.ch_local_done.contains(&self.ch_current_card)
        {
            let n = self.ch_current_card;
            self.ch_blocked.insert(n);
            self.set_phase(CwPhase::ChallengeList);
            self.warn(format!("卡 {n:02}：奖励为「首次以后的奖励」=已打过，拉黑后 B 回清单换下一张"));
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        let progress_done = crate::weekly_brain::challenge_progress_done(ctx.ocr);
        let behind = brain::challenge_score_behind(ctx.ocr);
        if behind && self.ch_cur_plays >= MIN_CHALLENGE_PLAYS_BEFORE_CLEAR {
            let n = self.ch_cur_plays;
            self.info(format!(
                "卡已打 {n} 局但积分/进度未达标，继续打（不按兜底判通关）"
            ));
            return None;
        }
        if !progress_done && self.ch_cur_plays < MIN_CHALLENGE_PLAYS_BEFORE_CLEAR {
            return None;
        }
        let repeat = self.ch_current_card > 0 && self.ch_local_done.contains(&self.ch_current_card);
        let card = self.ch_current_card;
        self.ch_cur_plays = 0;
        if repeat {
            return Some(self.refresh_challenge_list("已通关的卡再次进入（光标不在待挑战卡上）"));
        }
        self.set_phase(CwPhase::ChallengeList);
        let how = if progress_done {
            "右栏胜场读满"
        } else {
            "已打满 2 局按通关处理"
        };
        self.success(format!("卡 {card:02} 已通关（{how}），B 返回清单换下一张"));
        Some(self.begin_one(ActionKind::Back, 2200))
    }

    /// 重进挑战清单刷新状态（锁态/可挑战卡可能变）。
    fn refresh_challenge_list(&mut self, reason: &str) -> StepOutcome {
        let no_playable = reason.contains("没有可挑战");
        self.ch_refreshes += 1;
        self.ch_stale_a = 0;
        let n = self.ch_refreshes;
        if n > MAX_CHALLENGE_REFRESHES {
            self.reset_challenge_state();
            if no_playable {
                return self.finish_all_events("重进清单仍无可挑战的卡：全部挑战已完成");
            }
            let msg = "挑战清单多次刷新仍无法进卡".to_string();
            self.error(msg.clone());
            return StepOutcome::Error(msg);
        }
        self.ch_retreat_reenter = true;
        self.set_phase(CwPhase::ChallengeRetreat);
        self.info(format!("{reason}，B 重进清单刷新（第 {n} 次）"));
        self.begin_one(ActionKind::Back, 2200)
    }

    fn handle_challenge_list(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        match cw {
            CwScreen::EventHomeTour
            | CwScreen::PromotionRoadHome
            | CwScreen::EventHome
            | CwScreen::ChallengeCardHome => {
                self.ch_stale_a = 0;
                self.ch_refreshes = 0;
                self.set_phase(CwPhase::Flow);
                return self.wait(600);
            }
            CwScreen::EventSettings => {
                self.set_phase(CwPhase::Flow);
                return self.wait(700);
            }
            CwScreen::EventsList => {
                self.set_phase(CwPhase::Flow);
                return self.wait(800);
            }
            CwScreen::EventIntro => {
                self.attempts += 1;
                if self.attempts > 6 {
                    self.set_phase(CwPhase::Flow);
                    return self.wait(600);
                }
                self.info("清单已关闭，A 重进");
                return self.begin_one(ActionKind::Confirm, SQUAD_WAIT_MS);
            }
            _ => {}
        }
        if matches!(
            ctx.screen,
            Screen::InMatch | Screen::FullTime | Screen::Loading
        ) {
            self.set_phase(CwPhase::Flow);
            return StepOutcome::Wait;
        }
        if ctx.screen == Screen::HasConfirm && cw != CwScreen::ChallengeList {
            self.attempts += 1;
            if self.attempts > 6 {
                self.set_phase(CwPhase::Flow);
                return self.wait(600);
            }
            let dismissable = ctx.ocr.joined_contains("取消") || ctx.ocr.joined_contains("关闭");
            self.info("清单弹窗：A 确认");
            if dismissable {
                let mut seq = vec![ActionKind::Up, ActionKind::Confirm];
                seq.truncate(2);
                return self.begin(&seq, 2200);
            }
            return self.begin_one(ActionKind::Confirm, 2200);
        }
        if cw != CwScreen::ChallengeList {
            self.attempts += 1;
            if self.attempts > 10 {
                self.set_phase(CwPhase::Flow);
                return self.wait(600);
            }
            return self.wait(1200);
        }
        if self.streak < 1 {
            return self.wait(800);
        }
        // 「参加新的挑战」弹窗：默认焦点在「取消」，必须上移选「进入」。
        if ctx.ocr.joined_contains("参加新的挑战")
            || (ctx.ocr.joined_contains("进入") && ctx.ocr.joined_contains("取消"))
        {
            self.attempts += 1;
            if self.attempts > 6 {
                self.set_phase(CwPhase::Flow);
                return self.wait(600);
            }
            self.info("参加新挑战弹窗：上移选「进入」→ A");
            return self.begin(&[ActionKind::Up, ActionKind::Confirm], SQUAD_WAIT_MS);
        }

        let mut cards = brain::scan_challenge_cards(ctx.ocr, ctx.frame);
        // YOLO 绿勾只证明本卡完成，不能推断左侧所有卡均已完成。
        let mut detected_checks = Vec::new();
        if !ctx.dets.is_empty() {
            let lefts: Vec<_> = cards.iter().map(|card| {
                ctx.ocr.words.iter().find(|w| brain::challenge_card_number(w) == Some(card.index))
                    .map_or(0.122 + card.slot as f64 * 0.30, |w| w.x) - brain::CHALLENGE_NUMBER_INSET
            }).collect();
            for (i, card) in cards.iter_mut().enumerate() {
                let left = lefts[i];
                let right = lefts.get(i + 1).copied().unwrap_or(left + 0.30);
                match crate::weekly::card_mark(ctx, left, right) {
                    Some(bot_engine::DetClass::LockIcon) => card.locked = true,
                    Some(bot_engine::DetClass::CheckMark) => detected_checks.push(card.index),
                    _ => {}
                }
            }
        }
        let focused = brain::detect_focused_challenge_card(ctx.ocr, ctx.frame);
        let has_peek = brain::has_right_edge_peek_card(ctx.frame);
        let visible = format!("{:?} 焦点={focused:?} 右侧露卡={has_peek}",
            cards.iter().map(|c| (c.index, c.checked)).collect::<Vec<_>>());
        if visible != self.ch_last_visible {
            self.ch_last_visible = visible;
            self.ch_edge_probes = 0;
            // 移动后至少复核两次同一组卡号、焦点和勾选状态。
            return self.wait(450);
        }
        if cards.is_empty() || focused.is_none() {
            self.attempts += 1;
            if self.attempts >= 5 {
                return self.refresh_challenge_list("卡号或白色焦点不明确，拒绝盲按确认");
            }
            return self.wait(600);
        }
        self.attempts = 0;
        for c in &cards {
            if c.checked {
                self.ch_local_done.insert(c.index);
            }
        }
        let previously_done = |c: &brain::CwChallengeCard| -> bool {
            c.checked
                || self.ch_local_done.contains(&c.index)
                || self.ch_blocked.contains(&c.index)
        };
        // 选卡规则（用户 2026-12-06 定稿）：
        // 1. 若有右上角带绿勾的卡：只打「最后一个绿勾卡」的下一张无绿勾卡；
        // 2. 若本页所有卡均无绿勾：默认打第一张未锁卡；
        // 3. 若本页范围内全部有绿勾（或末张卡已有绿勾）：先向右翻页确认是否有屏外卡，
        //    无页面变化即确认全部完成，退回活动列表切下一个大活动。
        let last_checked_pos = cards.iter().rposition(&previously_done);
        let is_done = |c: &brain::CwChallengeCard| previously_done(c) || detected_checks.contains(&c.index);
        let target = match last_checked_pos {
            Some(pos) => cards[pos + 1..]
                .iter()
                .find(|c| !c.locked && !is_done(c)),
            None => cards.iter().find(|c| !c.locked && !is_done(c)),
        };
        let Some(target) = target else {
            let at_end = !has_peek && cards.last().is_some_and(|c| Some(c.index) == focused);
            if at_end && self.ch_edge_probes >= 2 && cards.iter().all(|c| is_done(c)) {
                self.event_done_slots.insert(self.slot_index);
                self.success("挑战清单末卡已选中，连续两次右移无变化，右侧无露卡，退出当前活动");
                self.reset_challenge_state();
                self.set_phase(CwPhase::Retreating);
                return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
            }
            if self.ch_edge_probes >= MAX_CHALLENGE_EDGE_PROBES {
                return self.refresh_challenge_list("右侧仍有卡片或焦点不在末卡，翻页没有进展");
            }
            self.ch_edge_probes += 1;
            self.info(format!("挑战清单：右移一格后复核（{}）", self.ch_last_visible));
            return self.begin_one(ActionKind::Right, 900);
        };
        if focused != Some(target.index) {
            if self.ch_edge_probes >= MAX_CHALLENGE_EDGE_PROBES {
                return self.refresh_challenge_list("未能移动到未完成的挑战卡");
            }
            self.ch_edge_probes += 1;
            let action = if focused < Some(target.index) { ActionKind::Right } else { ActionKind::Left };
            return self.begin_one(action, 800);
        }
        if self.ch_stale_a >= MAX_CHALLENGE_STALE_A {
            return self.refresh_challenge_list("连续按 A 未进入挑战卡");
        }
        self.ch_stale_a += 1;
        if self.ch_current_card == target.index && !self.ch_match_since_enter {
            self.ch_repeat_enters += 1;
            if self.ch_repeat_enters >= MAX_CHALLENGE_REPEATS {
                let n = target.index;
                self.ch_blocked.insert(n);
                self.ch_repeat_enters = 0;
                self.warn(format!(
                    "卡 {n:02} 反复进入却始终没有比赛开始（应已通关，完成态未读出），按通关跳过"
                ));
                return self.refresh_challenge_list(&format!("卡 {n:02} 反复进入未生效"));
            }
        } else {
            self.ch_repeat_enters = 0;
        }
        self.ch_match_since_enter = false;
        self.ch_current_card = target.index;
        self.ch_cur_plays = 0;
        self.reset_reward_check_state();
        self.info(format!("焦点已在未打勾的挑战卡 {:02}，确认进入", target.index));
        self.begin_one(ActionKind::Confirm, SQUAD_WAIT_MS)
    }

    fn handle_challenge_retreat(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        if cw == CwScreen::ChallengeList {
            self.attempts += 1;
            if self.attempts > 6 {
                self.set_phase(CwPhase::Flow);
                return self.wait(800);
            }
            return self.begin_one(ActionKind::Back, 2000);
        }
        if cw == CwScreen::EventIntro {
            if std::mem::take(&mut self.ch_retreat_reenter) {
                self.set_phase(CwPhase::ChallengeList);
                self.info("重进清单（光标复位到待挑战卡）");
                return self.begin_one(ActionKind::Confirm, SQUAD_WAIT_MS);
            }
            self.attempts += 1;
            if self.attempts <= 4 {
                return self.begin_one(ActionKind::Back, 2200);
            }
            self.set_phase(CwPhase::Flow);
            return self.wait(800);
        }
        if cw == CwScreen::EventsList {
            self.reset_challenge_state();
            let msg = "挑战活动异常退出".to_string();
            self.error("已退出挑战活动，停止挂机（若非预期请回报日志）");
            return StepOutcome::Error(msg);
        }
        if ctx.screen == Screen::HasConfirm {
            self.attempts += 1;
            if self.attempts <= 5 {
                let dismissable =
                    ctx.ocr.joined_contains("取消") || ctx.ocr.joined_contains("关闭");
                self.info("退出途中弹窗：A 确认");
                if dismissable {
                    return self.begin(&[ActionKind::Up, ActionKind::Confirm], 2000);
                }
                return self.begin_one(ActionKind::Confirm, 2000);
            }
            return self.begin_one(ActionKind::Back, 2000);
        }
        self.attempts += 1;
        if self.attempts > 8 {
            self.set_phase(CwPhase::Flow);
        }
        self.wait(1500)
    }

    // ---- 主要奖励核验（主页勾 → i 弹窗 x/x）----

    fn tour_reward_check_step(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        if self.reward_stage == 4 {
            self.reward_stage = 0;
            return Some(self.begin_one(ActionKind::Left, 1200));
        }
        if self.reward_stage == 3 {
            self.reward_stage = 0;
            let sig = brain::card_signature(ctx.ocr);
            if !sig.is_empty() && sig == self.last_full_card_sig {
                // 同一张卡又全满：右移已饱和，再退列表也只会回到这里。
                // 把槽位顶过卡位上限，照常退到活动列表 → 由卡位闸收尾 → 全部完成 → 接力。
                self.slot_index = MAX_EVENT_SLOTS + 1;
                self.set_phase(CwPhase::Retreating);
                self.success(format!(
                    "又回到刚刷满的同一张活动卡（{sig}）：活动列表已无未刷满的新活动卡，收尾"
                ));
                return Some(self.begin_one(ActionKind::Back, 2200));
            }
            if !sig.is_empty() {
                self.last_full_card_sig = sig;
            }
            self.set_phase(CwPhase::Retreating);
            self.success("主要奖励已拿满（i 弹窗 x/x 全满），退回活动列表换下一个活动");
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        // 挑战活动绝不进 i 查看奖励：i 弹窗的 x/x 是本周**全部活动卡**的合计进度，
        // 对单个活动卡永远读不满，拿它判满会无限空转。挑战完成判定只走清单扫描。
        if self.challenge_mode
            || self.reward_continue_until_match
            || self.reward_popup_gave_up
            || !brain::main_reward_has_check(ctx.frame)
        {
            return None;
        }
        if self.reward_stage == 0 {
            self.reward_stage = 1;
            self.attempts = 0;
            self.info("主页主要奖励带勾：右移进 i → A 打开信息弹窗核对 x/x");
            return Some(self.begin_one(ActionKind::Right, 1500));
        }
        if self.reward_stage == 1 {
            self.reward_stage = 2;
            self.info("打开信息弹窗（RT→A→鼠标）");
            return Some(self.cn_advance_here(ctx, "国服进入/确认", None, &[]));
        }
        self.attempts += 1;
        if self.attempts > 2 {
            self.reward_popup_gave_up = true;
            self.reward_stage = 0;
            self.attempts = 0;
            self.warn("信息弹窗多次未打开，放弃 x/x 核验，按未拿满继续刷");
            return Some(self.begin_one(ActionKind::Left, 1200));
        }
        self.info("信息弹窗未出现，重试打开（RT→A→鼠标）");
        Some(self.cn_advance_here(ctx, "国服进入/确认", None, &[]))
    }

    fn handle_reward_popup(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(800);
        }
        let (readable, all_done) = brain::parse_main_reward_progress(ctx.ocr);
        if !readable {
            self.attempts += 1;
            if self.attempts <= 2 {
                return self.wait(1200);
            }
        }
        self.reward_stage = 0;
        self.attempts = 0;
        let back = self.begin_one(ActionKind::Back, 2400);
        if all_done {
            self.reward_stage = 3;
            self.success("主要奖励全部拿满（x/x 全等），关闭弹窗后退回活动列表");
        } else {
            self.reward_continue_until_match = true;
            let how = if readable { "进度未全满" } else { "进度未读出" };
            self.info(format!(
                "主要奖励未拿满（{how}），左移回前往比赛继续刷；本场结束后再复核"
            ));
            // 弹窗关闭后由活动页重新定位，不能跨页续发 Left。
            self.reward_stage = 4;
        }
        back
    }

    // ---- 教练 / 难度 ----

    fn handle_coach_select(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(800);
        }
        self.attempts += 1;
        if self.attempts > 5 {
            self.warn("教练选择页多次点击未进入教练资料，B 返回重走流程");
            self.set_phase(CwPhase::Flow);
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        let Some((rating, x, y)) = brain::find_best_coach_card(ctx.ocr) else {
            self.warn("未读出评价数字，鼠标点屏幕中部兜底");
            self.effects.push(SideEffect::Click {
                x: 0.5,
                y: 0.35,
                hold_ms: 70,
                foreground: false,
            });
            return self.wait(ENTER_WAIT_MS);
        };
        if self.attempts >= 3 {
            let cards = brain::scan_coach_cards(ctx.ocr);
            let slot = cards.iter().position(|(_, r)| *r == rating).unwrap_or(0);
            self.warn(format!(
                "鼠标点两次未生效，转手柄：左归位 → 右×{slot} → A"
            ));
            let mut seq = vec![ActionKind::Left, ActionKind::Left, ActionKind::Left];
            for _ in 0..slot {
                seq.push(ActionKind::Right);
            }
            seq.push(ActionKind::Confirm);
            return self.begin(&seq, 3000);
        }
        let dy = if self.attempts <= 1 { 0.09 } else { 0.18 };
        self.info(format!(
            "读到教练评价 {rating}，鼠标点击评价字下方（{x:.3}, {:.3}）",
            y + dy
        ));
        self.effects.push(SideEffect::Click {
            x,
            y: y + dy,
            hold_ms: 70,
            foreground: false,
        });
        self.wait(3000)
    }

    fn handle_coach_detail(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(800);
        }
        self.attempts += 1;
        if self.attempts > 4 {
            self.warn("教练资料页多次未进入，B 返回重走流程");
            self.set_phase(CwPhase::Flow);
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        self.cn_advance_here(
            ctx,
            "教练资料页确认选择",
            Some((0.870, 0.930)),
            &["确认选择", "确定", "确认"],
        )
    }

    fn handle_sign_confirm(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(900);
        }
        self.coach_signs += 1;
        if self.coach_signs > 3 {
            let msg = "教练签下反复出现".to_string();
            self.error("签下教练后仍反复回到签下确认页，停止挂机");
            return StepOutcome::Error(msg);
        }
        self.attempts += 1;
        if self.attempts > 4 {
            self.warn("签下确认页多次未推进，B 返回重走流程");
            self.set_phase(CwPhase::Flow);
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        let out = self.cn_advance_here(
            ctx,
            "签下确认弹窗",
            Some((0.500, 0.590)),
            &["签下", "确定", "确认"],
        );
        self.success("教练签下完成，继续开赛流程");
        out
    }

    fn handle_difficulty(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.streak < 1 {
            return self.wait(800);
        }
        self.attempts += 1;
        if self.attempts > 4 {
            self.warn("难度页确认多次未生效，B 返回重走流程");
            self.set_phase(CwPhase::Flow);
            return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
        }
        let wanted = ctx.config.difficulty.as_str();
        let selected = brain::detect_selected_cn_difficulty(ctx.ocr, ctx.frame);
        let plan = selected.as_deref().and_then(|sel| {
            let from = brain::LEVELS.iter().position(|l| *l == sel)?;
            let to = brain::LEVELS.iter().position(|l| *l == wanted)?;
            Some((from as i64, to as i64))
        });
        if let Some((from, to)) = plan {
            if from != to {
                let steps = (to - from).unsigned_abs() as u32;
                let dir = if to > from {
                    ActionKind::Right
                } else {
                    ActionKind::Left
                };
                self.info(format!(
                    "难度核对：当前 {} → 目标 {wanted}，{}{steps} 后确认",
                    brain::LEVELS[from as usize],
                    if to > from { "右×" } else { "左×" }
                ));
                let mut seq = Vec::new();
                for _ in 0..steps {
                    seq.push(dir);
                }
                seq.push(ActionKind::Confirm);
                return self.begin(&seq, 3000);
            }
        }
        let why = match (selected.is_some(), brain::LEVELS.contains(&wanted)) {
            (false, _) => "未读出当前难度",
            (true, false) => "目标难度不在卡行",
            _ => "已是目标难度",
        };
        self.info(format!("难度核对：{why}，直接确认"));
        self.cn_advance_here(
            ctx,
            "难度页确认",
            Some((0.660, 0.940)),
            &["确定", "确认", "下一步"],
        )
    }

    // ---- 阶段分派 ----

    fn handle_cn(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        if cw != CwScreen::None {
            self.nav_unknown = 0;
        }
        // 「重新挑战」先于一切阶段：它盖在挑战卡页上，落到别处会被当 Bracket
        // 或 HasConfirm 走上移规则 → 上移到「取消」白耗重试。
        if cw == CwScreen::RechallengeConfirm {
            return self.confirm_rechallenge(ctx);
        }
        match self.phase {
            CwPhase::Flow => self.phase_flow(ctx, cw),
            CwPhase::SquadSetup => self.phase_squad_setup(ctx, cw),
            CwPhase::LaunchReady => self.phase_launch_ready(ctx, cw),
            CwPhase::Retreating => self.phase_retreating(ctx, cw),
            CwPhase::ChallengeList => self.handle_challenge_list(ctx, cw),
            CwPhase::ChallengeRetreat => self.handle_challenge_retreat(ctx, cw),
            CwPhase::Handoff => self.phase_handoff(ctx, cw),
        }
    }

    fn phase_flow(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        match cw {
            CwScreen::HomeRecommended | CwScreen::HomeMatch | CwScreen::HomeClub
            | CwScreen::HomeSigning | CwScreen::HomeShop => {
                if self.streak == 0 {
                    return StepOutcome::Wait;
                }
                self.attempts += 1;
                if self.attempts > MAX_HOME_ATTEMPTS {
                    self.attempts = 0;
                    self.error("主页导航多轮未进入比赛活动，暂停 8s 后重试（若反复出现请回报日志）");
                    return self.wait(STUCK_PAUSE_MS);
                }
                self.navigate_to_event_list(ctx, cw)
            }
            CwScreen::EventsList => {
                if self.nav_tries > 0 {
                    self.nav_tries = 0;
                    self.nav_unknown = 0;
                    self.success("已到比赛活动列表（目的地）");
                }
                self.enter_event(ctx)
            }
            CwScreen::EventIntro => {
                if self.streak < 1 {
                    return self.wait(800);
                }
                self.attempts += 1;
                if self.attempts > 4 {
                    self.warn("介绍页进入多次未生效，B 关闭退回活动列表重导航");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
                }
                self.cn_advance_here(
                    ctx,
                    "介绍页进入",
                    None,
                    &["进入", "下一步", "确定", "确认"],
                )
            }
            CwScreen::Bracket => {
                if self.streak < 2 {
                    return self.wait(900); // 过渡帧防抖：防连按两次跳过页面
                }
                self.attempts += 1;
                if self.attempts > 5 {
                    self.warn("对阵表下一步多次未生效，B 返回介绍页重导航");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
                }
                self.cn_advance_here(ctx, "对阵表下一步", Some((0.900, 0.920)), &[])
            }
            CwScreen::EventHome => {
                if self.streak < 1 {
                    return self.wait(800);
                }
                if self.challenge_mode
                    || crate::weekly_brain::is_challenge_card_home(ctx.ocr)
                    || brain::is_cn_challenge_card_home(ctx.ocr)
                {
                    if let Some(out) = self.challenge_card_done_step(ctx) {
                        return out;
                    }
                    self.set_phase(CwPhase::LaunchReady);
                    return self.wait(700);
                }
                if !self.squad_configured && self.squad_tries < MAX_SQUAD_TRIES {
                    self.squad_tries += 1;
                    self.set_phase(CwPhase::SquadSetup);
                    let n = self.squad_tries;
                    self.info(format!("活动主页：进球队阵容配置活动加成阵容（第 {n} 次）"));
                    return cn_advance::advance_at(
                        ctx,
                        self.squad_tries.max(1) as u32,
                        "进球队阵容",
                        None,
                        &["球队阵容", "进入", "下一步"],
                        &mut self.effects,
                    );
                }
                if !self.squad_configured {
                    self.squad_configured = true;
                    self.warn("球队阵容多次未进入，跳过阵容配置照常开赛（仅少活动加成，不影响比赛）");
                }
                self.set_phase(CwPhase::LaunchReady);
                self.wait(700)
            }
            CwScreen::PromotionRoadHome => {
                if self.streak < 1 {
                    return self.wait(600);
                }
                self.attempts += 1;
                if self.attempts > 6 {
                    self.warn("晋级之路主页前往比赛多次未生效，B 返回重导航");
                    self.match_transition_since = None;
                    self.transition_none_since = None;
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
                }
                self.match_transition_since = Some(std::time::Instant::now());
                self.transition_none_since = None;
                self.cn_advance_here(
                    ctx,
                    "晋级之路前往比赛",
                    Some((0.880, 0.930)),
                    &["前往比赛", "重新挑战", "下一步", "开始比赛"],
                )
            }
            CwScreen::EventHomeTour => {
                if self.streak < 1 {
                    return self.wait(800);
                }
                if self.challenge_mode
                    || crate::weekly_brain::is_challenge_card_home(ctx.ocr)
                    || brain::is_cn_challenge_card_home(ctx.ocr)
                {
                    if let Some(out) = self.challenge_card_done_step(ctx) {
                        return out;
                    }
                }
                if let Some(out) = self.tour_reward_check_step(ctx) {
                    return out;
                }
                if !self.challenge_mode {
                    if !self.tour_ready && self.tour_settings_tries < MAX_TOUR_SETTINGS_TRIES {
                        self.tour_settings_tries += 1;
                        let n = self.tour_settings_tries;
                        self.info(format!(
                            "X 打开活动设置核验 教练模式=开+完全托管（第 {n} 次）"
                        ));
                        return self.begin_one(ActionKind::X, SQUAD_WAIT_MS);
                    }
                    if !self.tour_ready {
                        self.tour_ready = true;
                        self.error(
                            "活动设置多次未能核验，照常开赛（可能少活动加成）；请手动开启 教练模式=开 + 完全托管",
                        );
                    }
                }
                self.attempts += 1;
                if self.attempts > 4 {
                    self.warn("巡回赛主页前往比赛多次未生效，B 返回重导航");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
                }
                // 焦点可能落在左列「建议」上（A 会打开建议面板），或落到「比赛历史」。
                if self.attempts >= 3 || self.tour_panel_reopens >= 2 {
                    self.info("上移焦点避开左列面板 → A 前往比赛");
                    return self.begin(&[ActionKind::Up, ActionKind::Confirm], LAUNCH_WAIT_MS);
                }
                self.cn_advance_here(ctx, "巡回赛前往比赛", None, &["前往比赛", "开始比赛", "下一步"])
            }
            CwScreen::ChallengeCardHome => {
                if self.streak < 1 {
                    return self.wait(800);
                }
                if let Some(out) = self.challenge_card_done_step(ctx) {
                    return out;
                }
                self.attempts += 1;
                if self.attempts > 4 {
                    self.warn("挑战卡主页前往比赛多次未生效，B 返回重导航");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, BACK_WAIT_MS);
                }
                self.cn_advance_here(ctx, "挑战卡前往比赛", None, &["前往比赛", "开始比赛", "下一步"])
            }
            CwScreen::EventSettings => {
                if self.streak < 1 {
                    return self.wait(800);
                }
                if self.challenge_mode {
                    return self.begin_one(ActionKind::Back, 2200);
                }
                if brain::tour_settings_ready(ctx.ocr) {
                    if self.tour_ready {
                        self.tour_panel_reopens += 1;
                    } else {
                        self.tour_ready = true;
                        self.success("活动设置核验通过：教练模式=开 + 完全托管，B 完成返回");
                    }
                    return self.begin_one(ActionKind::Back, 2200);
                }
                self.attempts += 1;
                if self.attempts > 2 {
                    self.tour_ready = true;
                    self.error(
                        "活动设置未确认（教练模式/完全托管读不到「开」）：B 返回照常开赛，请手动确认这两项",
                    );
                    return self.begin_one(ActionKind::Back, 2200);
                }
                self.warn("暂未读到 教练模式=开 + 完全托管，再核验一拍");
                self.wait(1500)
            }
            CwScreen::ChallengeList => self.enter_challenge_list_phase(),
            CwScreen::Difficulty => self.handle_difficulty(ctx),
            CwScreen::RewardPopup => self.handle_reward_popup(ctx),
            CwScreen::CoachSelect => self.handle_coach_select(ctx),
            CwScreen::CoachDetail => self.handle_coach_detail(ctx),
            CwScreen::SignConfirm => self.handle_sign_confirm(ctx),
            CwScreen::Squad | CwScreen::SquadMenu => {
                if self.squad_configured {
                    self.attempts += 1;
                    if self.attempts > 3 {
                        self.set_phase(CwPhase::LaunchReady);
                        return self.wait(600);
                    }
                    self.warn("异常落在球队阵容页，B 返回活动主页");
                    return self.begin_one(ActionKind::Back, 2200);
                }
                self.set_phase(CwPhase::SquadSetup);
                self.wait(800)
            }
            CwScreen::None => self.flow_unknown(ctx),
            // 这几页在本阶段不该出现：交给未知页逃生，别在这里硬造动作。
            CwScreen::SquadRewardPick
            | CwScreen::LevelRewardPick
            | CwScreen::CwRewardResultPopup
            | CwScreen::RechallengeConfirm => self.flow_unknown(ctx),
        }
    }

    /// `CwScreen::None` 时怎么办。
    ///
    /// **盖层弹窗也会判成 None**（判定层刻意返回 None 交共享流程按 A），
    /// 所以这里绝不能无条件按 B —— 那会把弹窗一直退到活动列表。
    /// 只有在「页面上连推进词都没有」时才算真的未知页，才走 B 逃生。
    fn flow_unknown(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if ctx.ocr.contains_any(&cn_advance::ADVANCE_WORDS)
            || ctx.ocr.contains_any(&cn_advance::ENTER_WORDS)
        {
            self.match_transition_since = None;
            self.transition_none_since = None;
            return self.cn_advance_here(
                ctx,
                "推进/确认弹窗",
                None,
                &["确定", "确认", "下一步", "OK", "进入"],
            );
        }
        if ctx.screen == Screen::HasConfirm || ctx.screen == Screen::FullTime {
            self.match_transition_since = None;
            self.transition_none_since = None;
            return advance(ctx);
        }
        // 晋级之路刚按「前往比赛」后的开赛过场：首次落入 None 后保护 4s（总超时 15s），
        // 期间只等待不发 B、不累计未知页计数，避免每次开赛都多按一次多余的 B。
        if let Some(started) = self.match_transition_since {
            if started.elapsed() < std::time::Duration::from_secs(15) {
                let first_none = *self
                    .transition_none_since
                    .get_or_insert_with(std::time::Instant::now);
                if first_none.elapsed() < std::time::Duration::from_secs(4) {
                    return self.wait(600);
                }
            }
            self.match_transition_since = None;
            self.transition_none_since = None;
        }
        self.escape_unknown(ctx, "国服周活动")
    }

    fn phase_squad_setup(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        if cw == CwScreen::SquadMenu {
            if self.streak < 1 && self.menu_applied {
                return self.wait(900);
            }
            if !self.menu_applied {
                self.menu_applied = true;
                self.info("RS 菜单：下×3 选「活动加成」→ A");
                let mut seq = Vec::new();
                for _ in 0..brain::EVENT_BONUS_OPTION_INDEX {
                    seq.push(ActionKind::Down);
                }
                seq.push(ActionKind::Confirm);
                return self.begin(&seq, 3000);
            }
            self.attempts += 1;
            if self.attempts > 2 {
                self.squad_configured = true;
                self.warn("RS 菜单多次未应用活动加成，B 收起照常开赛");
                self.set_phase(CwPhase::Flow);
                return self.begin_one(ActionKind::Back, 2200);
            }
            self.warn("RS 菜单仍在：重选「活动加成」");
            let mut seq = Vec::new();
            for _ in 0..brain::EVENT_BONUS_OPTION_INDEX {
                seq.push(ActionKind::Down);
            }
            seq.push(ActionKind::Confirm);
            return self.begin(&seq, ENTER_WAIT_MS);
        }
        if cw == CwScreen::Squad {
            if !self.menu_applied {
                self.attempts += 1;
                if self.attempts > 2 {
                    self.squad_configured = true;
                    self.warn("阵容菜单多次打不开，放弃活动加成照常开赛");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, 2200);
                }
                self.info("RS 呼出自动配置球员");
                return self.begin_one(ActionKind::R3, 2400);
            }
            if self.streak < 1 {
                return self.wait(800);
            }
            self.attempts += 1;
            if self.attempts > 3 {
                self.squad_configured = true;
                self.warn("阵容配置多次未完成，B 收起照常开赛");
                self.set_phase(CwPhase::Flow);
                return self.begin_one(ActionKind::Back, 2200);
            }
            self.info("阵容配置完成：B 完成");
            return self.begin_one(ActionKind::Back, SQUAD_WAIT_MS);
        }
        if cw == CwScreen::EventHome {
            if self.menu_applied {
                self.squad_configured = true;
                self.set_phase(CwPhase::LaunchReady);
                self.success("阵容配置完成，回到活动主页");
                return self.wait(700);
            }
            self.set_phase(CwPhase::Flow);
            return self.wait(600);
        }
        let is_popup = ctx.screen == Screen::HasConfirm
            || ctx.ocr.joined_contains("确认")
            || ctx.ocr.joined_contains("保存")
            || brain::find_ok_button(ctx.ocr).is_some();
        if is_popup {
            self.attempts += 1;
            if self.attempts > 4 {
                self.squad_configured = true;
                self.warn("阵容配置弹窗多次未清掉，放弃活动加成照常开赛");
                self.set_phase(CwPhase::Flow);
                return self.begin_one(ActionKind::Back, 2200);
            }
            let dismissable = ctx.ocr.joined_contains("取消") || ctx.ocr.joined_contains("关闭");
            self.info("阵容弹窗：A 确认");
            if dismissable {
                return self.begin(&[ActionKind::Up, ActionKind::Confirm], 2200);
            }
            return self.begin_one(ActionKind::Confirm, 2200);
        }
        self.attempts += 1;
        if self.attempts > 10 {
            self.set_phase(CwPhase::Flow);
            return self.wait(600);
        }
        self.wait(1500)
    }

    fn phase_launch_ready(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        match cw {
            CwScreen::EventHome => {
                if self.streak < 2 {
                    return self.wait(900);
                }
                self.attempts += 1;
                if self.attempts > 4 {
                    self.warn("RT 教练入场多次未生效，B 退回列表重新走流程");
                    self.set_phase(CwPhase::Flow);
                    return self.begin_one(ActionKind::Back, 2200);
                }
                self.info("RT 教练入场");
                self.begin_one(ActionKind::Next, LAUNCH_WAIT_MS)
            }
            CwScreen::Bracket => {
                if self.streak < 2 {
                    return self.wait(900);
                }
                cn_advance::advance(
                    ctx,
                    "对阵表下一步",
                    Some((0.900, 0.920)),
                    &[],
                    &mut self.effects,
                )
            }
            CwScreen::Squad | CwScreen::SquadMenu => {
                self.attempts += 1;
                if self.attempts > 3 {
                    self.set_phase(CwPhase::Flow);
                    return self.wait(600);
                }
                self.begin_one(ActionKind::Back, 2200)
            }
            CwScreen::EventsList
            | CwScreen::EventIntro
            | CwScreen::HomeRecommended
            | CwScreen::HomeMatch
            | CwScreen::HomeClub
            | CwScreen::HomeSigning
            | CwScreen::HomeShop
            | CwScreen::EventHomeTour
            | CwScreen::PromotionRoadHome
            | CwScreen::ChallengeCardHome
            | CwScreen::EventSettings
            | CwScreen::ChallengeList
            | CwScreen::Difficulty
            | CwScreen::RewardPopup
            | CwScreen::CoachSelect
            | CwScreen::CoachDetail
            | CwScreen::SignConfirm => {
                self.set_phase(CwPhase::Flow);
                self.wait(700)
            }
            _ => {
                self.set_phase(CwPhase::Flow);
                StepOutcome::Wait
            }
        }
    }

    fn phase_retreating(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        if cw == CwScreen::EventsList {
            self.slot_index += 1;
            // 换下一个活动：挑战/奖励核验/设置核验/阵容子状态全部复位 —— 都是活动级状态，
            // 带进下一个活动会乱套（周顺序 [挑战赛, 巡回赛] 时残留挑战态会在巡回赛主页乱按 B）。
            self.reset_challenge_state();
            self.reset_reward_check_state();
            self.tour_ready = false;
            self.tour_settings_tries = 0;
            self.tour_panel_reopens = 0;
            self.squad_configured = false;
            self.menu_applied = false;
            self.squad_tries = 0;
            self.coach_signs = 0;
            self.set_phase(CwPhase::Flow);
            let n = self.slot_index;
            self.success(format!("已退回活动列表，改刷槽位 {n}"));
            return self.wait(800);
        }
        if matches!(
            cw,
            CwScreen::EventHomeTour
                | CwScreen::PromotionRoadHome
                | CwScreen::ChallengeCardHome
                | CwScreen::ChallengeList
                | CwScreen::EventHome
                | CwScreen::EventIntro
                | CwScreen::EventSettings
                | CwScreen::RewardPopup
                | CwScreen::CoachSelect
                | CwScreen::CoachDetail
                | CwScreen::SignConfirm
        ) {
            self.attempts += 1;
            if self.attempts > 5 {
                self.set_phase(CwPhase::Flow);
                return self.wait(700);
            }
            if self.attempts >= 3 {
                return cn_advance::back_at(ctx, self.attempts, "退回活动列表", &mut self.effects);
            }
            return self.begin_one(ActionKind::Back, 2200);
        }
        if ctx.screen == Screen::HasConfirm {
            self.attempts += 1;
            if self.attempts > 6 {
                self.set_phase(CwPhase::Flow);
                return self.wait(700);
            }
            let dismissable = ctx.ocr.joined_contains("取消") || ctx.ocr.joined_contains("关闭");
            self.info("退场途中弹窗：A 确认（可能是奖励领取）");
            if dismissable {
                return self.begin(&[ActionKind::Up, ActionKind::Confirm], 2200);
            }
            return self.begin_one(ActionKind::Confirm, 2200);
        }
        self.attempts += 1;
        if self.attempts > 8 {
            self.set_phase(CwPhase::Flow);
        }
        self.wait(1500)
    }

    fn phase_handoff(&mut self, ctx: &ModuleContext<'_>, cw: CwScreen) -> StepOutcome {
        let neutral = cw.is_home() || ctx.screen == Screen::MainMenu;
        if neutral {
            self.attempts += 1;
            if self.attempts > 8 {
                let target = self.after_complete_module(ctx);
                self.success(format!("国服周活动挂机结束，接力给 {target}"));
                return StepOutcome::Done(format!("国服周活动：全部刷完，接力 {target}"));
            }
        }
        if cw == CwScreen::RewardPopup || ctx.screen == Screen::HasConfirm {
            self.attempts += 1;
            if self.attempts <= 4 {
                return self.begin_one(ActionKind::Back, 1800);
            }
            self.cn_advance_here(ctx, "退出途中弹窗确认", Some((0.830, 0.600)), &[])
        } else {
            let target = self.after_complete_module(ctx);
            self.success(format!("国服周活动挂机结束，接力给 {target}"));
            StepOutcome::Done(format!("国服周活动：全部刷完，接力 {target}"))
        }
    }
}

impl Scenario for CnWeekly {
    fn on_page_change(&mut self, page: Screen) {
        if !self.queue.permits(page) {
            self.invalidate_plan();
        }
    }

    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.cooldown = 0;
        self.pending_event_slot = None;
        self.event_move = None;
        self.queue_from_home_nav = false;
        self.reward.invalidate_plan();
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        if action == ActionKind::Right && receipt != bot_engine::ActionReceipt::Sent {
            self.event_move = None;
        }
        if (action == ActionKind::Confirm && receipt == bot_engine::ActionReceipt::Sent)
            || receipt == bot_engine::ActionReceipt::Invalidated
        {
            self.pending_event_slot = None;
        }
        self.queue.on_receipt(action, receipt);
    }

    fn id(&self) -> &'static str {
        bot_core::catalog::ids::CN_WEEKLY
    }

    fn in_match(&self) -> bool {
        self.in_match
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        self.round = self.round.saturating_add(1);

        if let Some(reason) = check_stop(ctx) {
            return StepOutcome::Done(reason);
        }

        // ---- 一场结束：复位「本场专用」状态 ----
        //
        // 正式版在 `tick.Ended && EndedTrusted` 之后做这件事。Rust 侧场次由会话层维护，
        // 模块只读 `ctx.matches_done`，所以这里用它的增量当「一场结束」的信号。
        if ctx.matches_done > self.last_matches_done {
            self.last_matches_done = ctx.matches_done;
            self.reward_continue_until_match = false;
            self.last_full_card_sig.clear();
            if self.challenge_mode && self.ch_current_card > 0 {
                self.ch_cur_plays += 1;
                self.ch_match_since_enter = true;
                let card = self.ch_current_card;
                let n = self.ch_cur_plays;
                self.info(format!("卡 {card:02} 第 {n} 局结束"));
            }
        }

        // ---- 比赛中 ----
        let cw = brain::classify_with_frame(ctx.ocr, ctx.frame);
        // 模块自有分类 `cw` 未变（例如仍稳定停在主页或活动列表）而仅共享分类器在
        // MainMenu / MatchHub / CnWeeklyPage 之间抖动时，不清空队列也不清零冷却，
        // 避免刚点完「比赛」或「比赛活动」就因分类抖动立刻重复点击/重跑归位序列。
        let cw_menu_flicker = cw != CwScreen::None
            && cw == self.last_screen
            && matches!(
                self.queue_screen,
                Screen::MainMenu | Screen::MatchHub | Screen::CnWeeklyPage | Screen::Unknown
            )
            && matches!(
                ctx.screen,
                Screen::MainMenu | Screen::MatchHub | Screen::CnWeeklyPage | Screen::Unknown
            );
        if (!cw_menu_flicker && self.queue_screen != ctx.screen)
            || cw != self.last_screen
            || ctx.screen.is_in_match_like()
            || ctx.screen == Screen::FullTime
            || crate::is_cn_skip_confirm_dialog(ctx.ocr)
            || ctx.ocr.contains("对局获胜")
        {
            self.queue.clear();
            self.queue_from_home_nav = false;
            self.pending_event_slot = None;
            self.event_move = None;
            self.cooldown = 0;
        }
        self.queue_screen = ctx.screen;
        if ctx.screen == Screen::InMatch {
            self.match_transition_since = None;
            self.transition_none_since = None;
            self.pending_event_slot = None;
            self.event_move = None;
            self.queue.clear();
            self.queue_from_home_nav = false;
            self.cooldown = 0;
            self.in_match = true;
            if crate::can_skip_cn_match(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Start);
            }
            if crate::is_in_match_cutscene_skip_for(ctx.ocr, ctx.frame, true) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Yield;
        }
        self.in_match = false;

        // 国服赛中暂停 / 跳过确认 / 「对局获胜」横幅
        if ctx.screen == Screen::CnMatchPause
            || crate::is_cn_skip_confirm_dialog(ctx.ocr)
            || ctx.ocr.contains("对局获胜")
        {
            if crate::is_cn_skip_confirm_dialog(ctx.ocr) {
                return crate::step_cn_skip_confirm_dialog(ctx, &mut self.effects);
            }
            if ctx.ocr.contains("对局获胜") {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Act(ActionKind::Back);
        }


        // 赛前球场「比赛起始页」（右下角「RT 前往比赛 >」）：直接按国服键序推进开球，
        // 避免落入前置菜单/控制方式核验/未知页逃生。
        if ctx.screen == Screen::MatchStartPage {
            self.match_transition_since = None;
            self.transition_none_since = None;
            self.queue.clear();
            self.queue_from_home_nav = false;
            self.cooldown = 0;
            return self.cn_advance_here(
                ctx,
                "起始页",
                Some((0.880, 0.920)),
                &["前往比赛", "开始比赛", "下一步"],
            );
        }


        if !self.check_event_queue(ctx, cw) { return StepOutcome::Wait; }
        // 主页已切到其他页签时丢弃旧操作，防止在商店、签约等页面误按。
        if cw.is_home() && !(cw == CwScreen::HomeRecommended && self.queue_from_home_nav) {
            self.queue.clear();
            self.queue_from_home_nav = false;
        }
        // 如果队列来自主页导航，而画面已经提前进了活动列表/活动页，必须立即清空队列，
        // 绝不能把主页导航残留的 `Right` 喷到「对阵电脑 | 对阵玩家」顶栏上误切 PVP！
        if !self.queue.is_empty() {
            if self.queue_from_home_nav {
                if matches!(
                    cw,
                    CwScreen::EventsList
                        | CwScreen::EventIntro
                        | CwScreen::Bracket
                        | CwScreen::EventHome
                        | CwScreen::EventHomeTour
                        | CwScreen::PromotionRoadHome
                        | CwScreen::ChallengeCardHome
                        | CwScreen::ChallengeList
                ) {
                    self.queue.clear();
                    self.queue_from_home_nav = false;
                    self.cooldown = 0;
                    self.info(format!(
                        "主页导航中途已到达「{}」，清空残留按键防止误切对阵玩家",
                        cw.label()
                    ));
                } else {
                    return self.next();
                }
            } else {
                return self.next();
            }
        }
        self.queue_from_home_nav = false;

        // 冷却期内若画面已经切实切换到新的已知业务页，立即提前解除冷却（不必死等页面超时）
        if self.cooldown > 0 {
            if cw != CwScreen::None && cw != self.last_screen {
                self.cooldown = 0;
            } else if let Some(out) = self.gate() {
                return out;
            }
        }

        // ---- 「重新挑战」消耗资金确认弹窗：**先于赛后奖励链** ----
        //
        // `cn_reward::classify` 也认「消耗资金」，但那个状态机只会按 A；国服这枚弹窗
        // 的按钮是「资金 5000 / 取消」，默认焦点在「资金」上，A 反而可能落到取消。
        // 正式版 `HandleCnAsync` 的派发顺序同样是 RechallengeConfirm 最前。
        if cw == CwScreen::RechallengeConfirm {
            return self.confirm_rechallenge(ctx);
        }

        // ---- 赛后奖励链（阵容奖励 / 特殊奖励 / 领取结果弹窗）----
        // 底栏只有「RT 下一步」，且领取结果弹窗的背景就是活动主页 ——
        // 交给阶段分派会被当普通确认页跳过、或按 A 前往比赛后弹窗永远关不掉。
        if let Some(out) = self.reward.step(ctx, &mut self.effects) {
            return out;
        }

        // ---- 界面记忆（同名屏累加，换屏清零）----
        if cw != CwScreen::None && cw != CwScreen::PromotionRoadHome {
            self.match_transition_since = None;
            self.transition_none_since = None;
        }
        if cw == self.last_screen {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 0;
            self.attempts = 0;
            self.last_screen = cw;
            let name = if cw == CwScreen::None {
                format!("{cw:?}")
            } else {
                cw.label().to_string()
            };
            self.log("Info", format!("界面：国服周活动.{name}"));
        }

        // ---- 控制方式核验（右上角「小人」）----
        if !matches!(cw, CwScreen::HomeClub | CwScreen::HomeSigning | CwScreen::HomeShop)
            && self.ensure_ai_control(ctx, cw) {
            return self.wait(1200);
        }

        // ---- 起始页：国服键序 RT → A → 鼠标 ----
        if !cw.is_home() && ctx.ocr.joined_contains("开始比赛") && self.streak >= 1 {
            return self.cn_advance_here(
                ctx,
                "起始页",
                Some((0.850, 0.920)),
                &["开始比赛", "前往比赛", "下一步"],
            );
        }

        self.handle_cn(ctx, cw)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn event_list_skips_marked_first_slot() {
        let o = ocr(&["对阵电脑", "加入", "返回", "奖励"]);
        for class in [bot_engine::DetClass::LockIcon, bot_engine::DetClass::CheckMark] {
            let mut c = ctx(&o, Screen::MainMenu);
            let dets = [bot_engine::DetBox {
                class, score: 0.55, x: 0.30, y: 0.18, w: 0.02, h: 0.02,
            }];
            c.dets = &dets;
            let mut m = CnWeekly::new();
            m.streak = 1;
            let out = m.enter_event(&c);
            assert_eq!(out, StepOutcome::Act(ActionKind::Down));
            assert_eq!(m.slot_index, 1);
        }
    }

    #[test]
    fn challenge_marks_only_skip_the_target_at_threshold() {
        use bot_engine::DetClass::{CheckMark, LockIcon};
        let o = ocr_words(vec![
            word("挑战清单", 0.50, 0.10),
            big_word("01", 0.122, 0.20), big_word("02", 0.422, 0.20),
            word("返回", 0.50, 0.93),
        ]);
        let mut frame = vec![30; 640 * 360 * 4];
        paint_focus(&mut frame, 70);
        for (class, score, x, expected) in [
            (LockIcon, 0.55, 0.29, ActionKind::Right),
            (CheckMark, 0.95, 0.29, ActionKind::Right),
            (LockIcon, 0.54, 0.29, ActionKind::Confirm),
            (CheckMark, 0.95, 0.58, ActionKind::Confirm),
        ] {
            let dets = [bot_engine::DetBox { class, score, x, y: 0.22, w: 0.02, h: 0.02 }];
            let mut c = ctx(&o, Screen::MainMenu);
            c.dets = &dets;
            c.frame = Some((&frame, 640, 360));
            let mut m = CnWeekly::new();
            let _ = m.step(&c);
            let out = run(&mut m, &c);
            assert_eq!(out, StepOutcome::Act(expected));
        }
    }

    use super::*;
    use crate::ModuleConfig;
    use bot_vision::{OcrResult, OcrWord};

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, 0.03)
    }

    /// 卡号是**大字号**：判定层要求 `h>=0.075`（小字是标题或说明）。
    fn big_word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.10, 0.09)
    }

    /// 教练评价数字要 `h>=0.035`（比正文略大），`word()` 的 0.03 刚好不够。
    fn rating_word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.05, 0.04)
    }

    fn ocr_words(items: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words: items,
            ..Default::default()
        }
    }

    fn ocr(texts: &[&str]) -> OcrResult {
        ocr_words(texts.iter().map(|t| word(t, 0.5, 0.5)).collect())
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

    /// 跑到真的发出一个动作（阶段切换那一拍只 `wait(...)`，断言动作必须跳过这些空拍）。
    fn run(m: &mut CnWeekly, c: &ModuleContext<'_>) -> StepOutcome {
        for _ in 0..400 {
            let out = m.step(c);
            if !matches!(out, StepOutcome::Wait) {
                return out;
            }
        }
        StepOutcome::Wait
    }

    fn home_match() -> OcrResult {
        ocr_words(vec![
            word("推荐", 0.10, 0.05),
            word("签约", 0.50, 0.05),
            word("商店", 0.85, 0.05),
            word("比赛活动", 0.30, 0.55),
        ])
    }

    #[test]
    fn id_matches_the_catalog() {
        assert_eq!(CnWeekly::new().id(), bot_core::catalog::ids::CN_WEEKLY);
    }

    #[test]
    fn missing_match_label_uses_verified_tab_then_clicks_event_only_after_switch() {
        let home = ocr_words(vec![
            word("推荐", 0.272, 0.078), word("俱乐部", 0.5, 0.078),
            word("签约", 0.614, 0.078), word("商店", 0.728, 0.078),
        ]);
        let event = home_match();
        for (index, expected) in [(2, CwScreen::HomeClub), (3, CwScreen::HomeSigning),
                                  (4, CwScreen::HomeShop)] {
            let mut pixels = vec![30u8; 640 * 360 * 4];
            let x = (bot_vision::region::cn_tab_x(index) * 640.0) as usize;
            for y in 17..39 {
                pixels[(y * 640 + x - 40) * 4..(y * 640 + x + 40) * 4].fill(130);
            }
            let mut c = ctx(&home, Screen::MainMenu);
            c.frame = Some((&pixels, 640, 360));
            assert_eq!(brain::classify_with_frame(&home, c.frame), expected);
            let mut m = CnWeekly::new();
            m.queue.replace_on(c.screen, [ActionKind::Confirm]);
            for page in [&c, &c, &ctx(&event, Screen::MatchHub), &ctx(&event, Screen::MatchHub)] {
                assert_eq!(m.step(page), StepOutcome::Wait);
            }
            let clicks: Vec<_> = m.take_effects().into_iter().filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((x, y)),
                _ => None,
            }).collect();
            assert_eq!(clicks, [brain::MATCH_TAB, (0.30, 0.55)]);
        }
    }

    #[test]
    fn weekly_cancels_tab_keys_and_targets_left_event_title() {
        let mut m = CnWeekly::new();
        let home = ocr_words(vec![
            word("推荐", 0.20, 0.06), word("签约", 0.45, 0.06),
            word("商店", 0.70, 0.06), word("活动中心", 0.30, 0.50),
        ]);
        assert_eq!(run(&mut m, &ctx(&home, Screen::MainMenu)), StepOutcome::Act(ActionKind::Up));
        assert!(!m.queue.is_empty());
        let mut o = home_match();
        o.words.push(word("天梯巅峰赛", 0.45, 0.70));
        let c = ctx(&o, Screen::MatchHub);
        for _ in 0..2 {
            assert_eq!(m.step(&c), StepOutcome::Wait);
        }
        assert!(m.queue.is_empty());
        let clicks: Vec<_> = m.take_effects().into_iter().filter_map(|e| match e {
            SideEffect::Click { x, y, .. } => Some((x, y)),
            _ => None,
        }).collect();
        assert_eq!(clicks, [(0.30, 0.55)]);
    }

    #[test]
    fn missing_or_misplaced_event_title_never_confirms_ladder() {
        for x in [0.0, 0.5, 0.85] {
            let mut o = home_match();
            if x == 0.0 {
                o.words.pop();
            } else {
                o.words[3].x = x;
            }
            o.words.push(word("天梯巅峰赛", 0.45, 0.70));
            let mut m = CnWeekly::new();
            for _ in 0..30 {
                assert_eq!(m.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Wait);
                assert!(!m.take_effects().iter().any(|e| matches!(e, SideEffect::Click { .. })));
            }
        }
    }

    #[test]
    fn split_weekly_title_clicks_left_card() {
        let mut o = home_match();
        o.words.pop();
        o.words.push(word("比赛", 0.10, 0.70));
        o.words.push(word("活动", 0.15, 0.71));
        o.words.push(word("天梯巅峰赛", 0.45, 0.70));
        let mut m = CnWeekly::new();
        for _ in 0..2 {
            assert_eq!(m.step(&ctx(&o, Screen::MainMenu)), StepOutcome::Wait);
        }
        assert!(m.take_effects().iter().any(|e| matches!(e,
            SideEffect::Click { x, y, .. } if *x == 0.10 && *y == 0.70)));
    }

    #[test]
    fn the_event_list_finishes_when_the_slot_budget_is_exhausted() {
        let o = ocr(&["对阵电脑", "加入", "返回", "奖励"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.slot_index = MAX_EVENT_SLOTS + 1;
        let out = run(&mut m, &c);
        assert!(matches!(out, StepOutcome::Done(_)), "槽位超限必须收尾，实际 {out:?}");
    }

    #[test]
    fn a_popup_over_a_business_page_is_left_to_the_shared_ladder() {
        // 判定层对盖层弹窗返回 None；这一帧绝不能按 B（会把弹窗退到活动列表）。
        let o = ocr_words(vec![
            word("球队阵容列表", 0.30, 0.40),
            word("确认", 0.50, 0.60),
        ]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnWeekly::new();
        let out = run(&mut m, &c);
        assert_ne!(out, StepOutcome::Act(ActionKind::Back), "盖层弹窗不许按 B");
    }

    #[test]
    fn the_rechallenge_confirm_clicks_the_fund_button_twice_before_rt() {
        let o = ocr_words(vec![
            word("重新挑战", 0.50, 0.30),
            word("消耗资金可重新挑战当前关卡", 0.50, 0.45),
        ]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let clicks: Vec<_> = m
            .take_effects()
            .into_iter()
            .filter(|e| matches!(e, SideEffect::Click { .. }))
            .collect();
        assert_eq!(clicks.len(), 1, "第一次必须点鼠标");
        match &clicks[0] {
            SideEffect::Click { x, y, .. } => {
                assert!((*x - 0.510).abs() < 1e-9 && (*y - 0.542).abs() < 1e-9);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn the_start_page_uses_the_cn_ladder() {
        let o = ocr(&["开始比赛", "下一步"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        let _ = m.step(&c); // 先记界面，streak 归 0
        let out = m.step(&c);
        assert!(matches!(out, StepOutcome::Act(_)), "起始页必须发键，实际 {out:?}");
    }

    #[test]
    fn the_in_match_skip_banner_is_confirmed() {
        let o = ocr(&["跳过比赛"]);
        let c = ctx(&o, Screen::InMatch);
        let mut m = CnWeekly::new();
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Start));
        assert!(m.in_match());
    }

    #[test]
    fn only_authorized_menu_transitions_keep_a_queued_action() {
        let mut m = CnWeekly::new();
        m.queue.replace(&[Screen::MainMenu, Screen::MatchHub], [ActionKind::Confirm]);
        m.on_page_change(Screen::MatchHub);
        assert_eq!(m.queue.len(), 1);
        m.on_page_change(Screen::HasConfirm);
        m.on_page_change(Screen::MainMenu);
        assert!(m.queue.is_empty());
    }

    #[test]
    fn event_navigation_revokes_a_stale_confirm() {
        let o = ocr(&["对阵电脑", "加入", "返回", "奖励"]);
        let mut c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.queue_screen = c.screen;
        for page in [CwScreen::ChallengeList, CwScreen::EventsList] {
            m.queue.replace_on(c.screen, [ActionKind::Confirm]);
            m.pending_event_slot = Some(0);
            assert!(!m.check_event_queue(&c, page));
            assert!(m.queue.is_empty());
        }
        let mut pixels = vec![55u8; 640*360*4];
        for y in 18..40 { for x in 320..450 {
            let i = (y * 640 + x) * 4;
            pixels[i..i+3].fill(255);
        }}
        c.frame = Some((&pixels,640,360));
        m.pending_event_slot = Some(0);
        m.queue.replace_on(c.screen, [ActionKind::Right]);
        assert!(!m.check_event_queue(&c, CwScreen::EventsList));
        assert!(m.queue.is_empty());
        let valid = vec![55u8; 640*360*4];
        c.frame = Some((&valid,640,360));
        m.pending_event_slot = Some(0);
        m.queue.replace_on(c.screen, [ActionKind::Confirm]);
        assert!(m.check_event_queue(&c, CwScreen::EventsList));
        assert_eq!(m.next(), StepOutcome::Act(ActionKind::Confirm));
        m.pending_event_slot = Some(0);
        m.event_done_slots.insert(0);
        m.queue.replace_on(c.screen, [ActionKind::Confirm]);
        assert!(!m.check_event_queue(&c, CwScreen::EventsList));
    }

    #[test]
    fn deferred_event_move_does_not_wait_for_animation() {
        let mut m = CnWeekly::new();
        let o = ocr(&["对阵电脑", "进入"]);
        let pixels = vec![55u8; 640 * 360 * 4];
        let mut c = ctx(&o, Screen::MainMenu);
        c.frame = Some((&pixels, 640, 360));
        m.queue_screen = c.screen;
        m.pending_event_slot = Some(1);
        m.queue.replace_on(c.screen, [ActionKind::Right, ActionKind::Confirm]);
        assert!(m.check_event_queue(&c, CwScreen::EventsList));
        assert_eq!(m.next(), StepOutcome::Act(ActionKind::Right));
        m.on_action_receipt(ActionKind::Right, bot_engine::ActionReceipt::Deferred);
        assert!(m.check_event_queue(&c, CwScreen::EventsList));
        assert_eq!(m.next(), StepOutcome::Act(ActionKind::Right));
        m.reset();
        assert!(m.queue.is_empty());
        assert!(m.pending_event_slot.is_none());
    }

    #[test]
    fn unchanged_event_row_never_consumes_the_queued_confirm() {
        let o = ocr(&["对阵电脑", "进入"]);
        let pixels = vec![55u8; 640*360*4];
        let mut c = ctx(&o, Screen::MainMenu);
        c.frame = Some((&pixels,640,360));
        let mut m = CnWeekly::new();
        m.queue_screen = c.screen;
        m.pending_event_slot = Some(1);
        m.queue.replace_on(c.screen, [ActionKind::Right, ActionKind::Confirm]);
        assert!(m.check_event_queue(&c, CwScreen::EventsList));
        assert_eq!(m.next(), StepOutcome::Act(ActionKind::Right));
        for _ in 0..4 { assert!(!m.check_event_queue(&c, CwScreen::EventsList)); }
        assert!(m.queue.is_empty());
        m.pending_event_slot = Some(4);
        m.queue.replace_on(c.screen, [ActionKind::Confirm]);
        m.event_move = Some((1 << 24, 0));
        assert!(m.check_event_queue(&c, CwScreen::EventsList));
        assert_eq!(m.next(), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn events_list_after_home_nav_clears_cooldown_and_enters_promptly() {
        // 复现 2026-12-05 实机截图：主页导航进入「对阵电脑 | 对阵玩家」列表页后，
        // 绝不能因冷却过长白等 26+ 秒直到 45 秒页面超时。
        let home = ocr_words(vec![
            word("推荐", 0.20, 0.06),
            word("签约", 0.45, 0.06),
            word("商店", 0.70, 0.06),
            word("活动中心", 0.30, 0.50),
        ]);
        let list = ocr_words(vec![
            word("对阵电脑", 0.40, 0.08),
            word("对阵玩家", 0.60, 0.08),
            word("赛季回顾 最佳前锋", 0.20, 0.30),
            word("进入", 0.20, 0.80),
            word("首次参加免费", 0.50, 0.80),
            word("返回", 0.10, 0.93),
        ]);
        let mut m = CnWeekly::new();
        // 推荐页漏读比赛页签，发完切换页签的方向键
        let _ = m.step(&ctx(&home, Screen::MainMenu));
        let _ = m.step(&ctx(&home, Screen::MainMenu));
        while !m.queue.is_empty() {
            let _ = m.step(&ctx(&home, Screen::MainMenu));
        }
        // 切到活动列表页后，冷却应立刻解除，最多 2 拍（首帧记界面 + 第二拍进活动）即发 Down
        let mut acted = false;
        for _ in 0..3 {
            if matches!(m.step(&ctx(&list, Screen::MainMenu)), StepOutcome::Act(ActionKind::Down))
            {
                acted = true;
                break;
            }
        }
        assert!(acted, "进入活动列表后必须在 3 拍内开始选卡，不能卡在冷却里等超时");
    }

    #[test]
    fn a_clean_bracket_advances_instead_of_backing_out() {
        let o = ocr_words(vec![
            word("冠军杯", 0.50, 0.10),
            word("下一步", 0.80, 0.93),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        // 过渡帧防抖：streak 不足 2 时先等。
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert_ne!(out, StepOutcome::Act(ActionKind::Back), "干净对阵表不许按 B");
    }

    #[test]
    fn the_reward_popup_marks_all_done_and_retreats() {
        let o = ocr_words(vec![
            word("主要奖励", 0.30, 0.30),
            word("2/2", 0.45, 0.45),
            word("活动时间", 0.30, 0.80),
        ]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
        assert_eq!(m.reward_stage, 3, "全满必须记下 stage=3 让主页核验步退场");
    }

    #[test]
    fn an_unfinished_reward_popup_lefts_back_to_the_match_card() {
        let o = ocr_words(vec![
            word("主要奖励", 0.30, 0.30),
            word("1/2", 0.45, 0.45),
            word("活动时间", 0.30, 0.80),
        ]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut m = CnWeekly::new();
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
        assert!(m.reward_continue_until_match);
        assert_eq!(m.step(&c), StepOutcome::Wait);
        let home = tour_home("冠军杯巡回赛", "1250");
        m.set_phase(CwPhase::Flow);
        assert_eq!(run(&mut m, &ctx(&home, Screen::MainMenu)), StepOutcome::Act(ActionKind::Left));
    }

    fn paint_focus(frame: &mut [u8], left: usize) {
        for y in 108..250 {
            for x in left..left + 116 {
                let i = (y * 640 + x) * 4;
                frame[i..i + 4].fill(255);
            }
        }
    }

    #[test]
    fn the_challenge_list_enters_the_first_playable_card() {
        let o = ocr_words(vec![
            word("挑战清单", 0.50, 0.10),
            big_word("01", 0.122, 0.20),
            big_word("02", 0.422, 0.20),
            word("返回", 0.50, 0.93),
        ]);
        let mut frame = vec![30; 640 * 360 * 4];
        paint_focus(&mut frame, 70);
        let mut c = ctx(&o, Screen::MainMenu);
        c.frame = Some((&frame, 640, 360));
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Confirm));
        assert!(m.is_challenge_mode());
        assert_eq!(m.ch_current_card, 1);
    }

    #[test]
    fn a_locked_card_is_skipped_for_the_next_one() {
        let (wf, hf) = (640u32, 360u32);
        let mut frame = vec![0u8; (wf as usize) * (hf as usize) * 4];
        for px in frame.chunks_mut(4) {
            px[0] = 30;
            px[1] = 30;
            px[2] = 30;
            px[3] = 255;
        }
        paint_focus(&mut frame, 290);
        // 第一张卡的锁区涂灰（right-0.12 .. right-0.01，y 0.70..0.85）
        let cards_x = [0.20_f64, 0.48, 0.76];
        let right = cards_x[1] - brain::CHALLENGE_NUMBER_INSET;
        let left = cards_x[0] - brain::CHALLENGE_NUMBER_INSET;
        let x0 = ((right - 0.12).max(left + 0.02) * wf as f64) as u32;
        let x1 = ((right - 0.01) * wf as f64) as u32;
        let y0 = (0.70 * hf as f64) as u32;
        let y1 = (0.85 * hf as f64) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                frame[i] = 128;
                frame[i + 1] = 128;
                frame[i + 2] = 128;
            }
        }
        let o = ocr_words(vec![
            word("挑战清单", 0.50, 0.10),
            big_word("01", 0.20, 0.20),
            big_word("02", 0.48, 0.20),
            big_word("03", 0.76, 0.20),
            word("返回", 0.50, 0.93),
        ]);
        let cards = brain::scan_challenge_cards(&o, Some((&frame, wf, hf)));
        assert_eq!(cards.len(), 3);
        assert!(cards[0].locked, "第一张卡必须读出锁定");
        assert!(!cards[1].locked);

        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&frame, wf, hf)),
            dets: &[], config: ModuleConfig::default(),
        };
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert!(matches!(out, StepOutcome::Act(_)));
        assert_eq!(m.ch_current_card, 2, "锁定的第一张要跳过");
    }

    #[test]
    fn the_event_bonus_menu_index_is_reached_with_three_downs() {
        let o = ocr(&["无变更", "活动加成"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.set_phase(CwPhase::SquadSetup);
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Down));
        assert!(m.menu_applied);
    }

    #[test]
    fn the_launch_ready_phase_presses_rt_for_the_coach_entry() {
        let o = ocr(&["教练入场", "比赛历史", "下场比赛"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.set_phase(CwPhase::LaunchReady);
        m.squad_configured = true;
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Next));
    }

    #[test]
    fn the_difficulty_page_moves_the_cursor_before_confirming() {
        let (wf, hf) = (640u32, 360u32);
        let mut frame = vec![0u8; (wf as usize) * (hf as usize) * 4];
        for px in frame.chunks_mut(4) {
            px[0] = 30;
            px[1] = 30;
            px[2] = 30;
            px[3] = 255;
        }
        // 卡体带放在「难度词下方 +0.16 ~ +0.26」：只有「新手」那一列提亮
        let cols = [0.20_f64, 0.50, 0.80];
        let x0 = ((cols[0] - 0.06) * wf as f64) as u32;
        let x1 = ((cols[0] + 0.06) * wf as f64) as u32;
        let y0 = ((0.30 + 0.16) * hf as f64) as u32;
        let y1 = ((0.30 + 0.26) * hf as f64) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                frame[i] = 235;
                frame[i + 1] = 235;
                frame[i + 2] = 235;
            }
        }
        let o = ocr_words(vec![
            word("选择比赛难度", 0.50, 0.10),
            word("新手", cols[0], 0.30),
            word("标准", cols[1], 0.30),
            word("传奇", cols[2], 0.30),
            word("确定", 0.50, 0.93),
        ]);
        let mut config = ModuleConfig::default();
        config.difficulty = "传奇".into();
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&frame, wf, hf)),
            dets: &[],
            config,
        };
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Right), "从「新手」往右挪");
    }

    #[test]
    fn the_coach_page_clicks_below_the_rating_word() {
        let o = ocr_words(vec![
            word("进攻风格", 0.06, 0.32),
            rating_word("78", 0.25, 0.40),
            rating_word("95", 0.55, 0.40),
            rating_word("88", 0.85, 0.40),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        // 首拍只记界面，教练点击在冷却走完之后才发生。
        let _ = run(&mut m, &c);
        let eff = m.take_effects();
        let click = eff.iter().find_map(|e| match e {
            SideEffect::Click { x, y, .. } => Some((*x, *y)),
            _ => None,
        });
        let (x, y) = click.expect("必须有一次鼠标点击");
        assert!((x - 0.55).abs() < 1e-9, "要选评价最高的那张卡");
        assert!((y - 0.49).abs() < 1e-9, "点评价字下方 0.09");
    }

    #[test]
    fn a_match_end_rearms_the_reward_check() {
        let o = home_match();
        let mut m = CnWeekly::new();
        m.reward_continue_until_match = true;
        m.last_full_card_sig = "冠军杯|1250".into();
        m.challenge_mode = true;
        m.ch_current_card = 3;
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 1,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        };
        let _ = m.step(&c);
        assert!(!m.reward_continue_until_match);
        assert!(m.last_full_card_sig.is_empty());
        assert_eq!(m.ch_cur_plays, 1, "挑战卡要多记一局");
        assert!(m.ch_match_since_enter);
    }

    /// 巡回赛主页：`前往比赛` + `活动设置` 是判定层的 `tour_home_body`。
    fn tour_home(card: &str, points: &str) -> OcrResult {
        ocr_words(vec![
            word(card, 0.30, 0.10),
            word("前往比赛", 0.50, 0.90),
            word("活动设置", 0.85, 0.93),
            word("总活动积分", 0.30, 0.30),
            word(points, 0.55, 0.33),
        ])
    }

    #[test]
    fn the_same_full_card_raises_the_slot_past_the_cap() {
        // 又回到刚刷满的同一张卡：必须把槽位顶过上限，否则会无限打转。
        let o = tour_home("冠军杯巡回赛", "1250");
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.set_phase(CwPhase::Flow);
        m.reward_stage = 3;
        m.last_full_card_sig = "冠军杯巡回赛|1250".into();
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
        assert_eq!(m.slot_index, MAX_EVENT_SLOTS + 1);
        assert_eq!(m.phase(), CwPhase::Retreating);
    }

    #[test]
    fn a_fresh_full_card_is_remembered() {
        let o = tour_home("冠军杯巡回赛", "1250");
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        m.reward_stage = 3;
        let _ = run(&mut m, &c);
        assert_eq!(m.last_full_card_sig, "冠军杯巡回赛|1250");
        assert_eq!(m.slot_index, 0, "第一张满卡不改槽位");
    }

    #[test]
    fn the_handoff_phase_ends_with_the_target_name() {
        let o = home_match();
        let mut config = ModuleConfig::default();
        config.after_complete_module = "intl".into();
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[],
            config,
        };
        let mut m = CnWeekly::new();
        m.set_phase(CwPhase::Handoff);
        let out = run(&mut m, &c);
        match out {
            StepOutcome::Done(msg) => assert!(msg.contains("intl"), "收尾消息要带接力目标：{msg}"),
            other => panic!("接力阶段应当 Done，实际 {other:?}"),
        }
    }

    #[test]
    fn the_ai_control_probe_clicks_the_agent_icon() {
        let (wf, hf) = (640u32, 360u32);
        let mut frame = vec![0u8; (wf as usize) * (hf as usize) * 4];
        for px in frame.chunks_mut(4) {
            px[0] = 30;
            px[1] = 30;
            px[2] = 30;
            px[3] = 255;
        }
        // 左半（手柄）亮 → 需要点右半的小人
        let x0 = (0.630 * wf as f64) as u32;
        let x1 = (0.700 * wf as f64) as u32;
        let y0 = (0.020 * hf as f64) as u32;
        let y1 = (0.075 * hf as f64) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                frame[i] = 245;
                frame[i + 1] = 245;
                frame[i + 2] = 245;
            }
        }
        let o = home_match();
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&frame, wf, hf)),
            dets: &[], config: ModuleConfig::default(),
        };
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let eff = m.take_effects();
        let click = eff.iter().find_map(|e| match e {
            SideEffect::Click { x, y, .. } => Some((*x, *y)),
            _ => None,
        });
        let (x, y) = click.expect("高光在手柄上时必须点小人");
        assert!((x - brain::AI_AGENT_ICON_X).abs() < 1e-9);
        assert!((y - brain::AI_AGENT_ICON_Y).abs() < 1e-9);
    }

    #[test]
    fn the_ai_control_probe_stays_quiet_when_the_agent_is_selected() {
        let (wf, hf) = (640u32, 360u32);
        let mut frame = vec![0u8; (wf as usize) * (hf as usize) * 4];
        for px in frame.chunks_mut(4) {
            px[0] = 30;
            px[1] = 30;
            px[2] = 30;
            px[3] = 255;
        }
        let x0 = (0.700 * wf as f64) as u32;
        let x1 = (0.780 * wf as f64) as u32;
        let y0 = (0.020 * hf as f64) as u32;
        let y1 = (0.075 * hf as f64) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * wf + x) * 4) as usize;
                frame[i] = 245;
                frame[i + 1] = 245;
                frame[i + 2] = 245;
            }
        }
        let o = home_match();
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&frame, wf, hf)),
            dets: &[], config: ModuleConfig::default(),
        };
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let clicks = m
            .take_effects()
            .into_iter()
            .filter(|e| matches!(e, SideEffect::Click { .. }))
            .count();
        assert_eq!(clicks, 0, "已经在小人上就不要乱点");
    }

    #[test]
    fn an_unknown_page_backs_out_instead_of_pressing_a() {
        let o = ocr(&["桌面壁纸"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        let _ = m.step(&c);
        let out = run(&mut m, &c);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn six_unknown_pages_pause_instead_of_spamming_b() {
        let o = ocr(&["桌面壁纸"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut m = CnWeekly::new();
        let mut pauses = 0;
        for _ in 0..60 {
            let out = m.step(&c);
            if matches!(out, StepOutcome::Wait) && m.nav_unknown == 0 {
                pauses += 1;
            }
            if pauses > 0 && m.nav_unknown == 0 && m.cooldown >= frames(STUCK_PAUSE_MS) {
                break;
            }
        }
        assert!(m.nav_unknown < MAX_UNKNOWN_ESCAPES + 1);
    }

    #[test]
    fn reset_clears_every_slot() {
        let mut m = CnWeekly::new();
        m.slot_index = 3;
        m.challenge_mode = true;
        m.set_phase(CwPhase::ChallengeList);
        m.reset();
        assert_eq!(m.slot_index, 0);
        assert!(!m.is_challenge_mode());
        assert_eq!(m.phase(), CwPhase::Flow);
    }

    #[test]
    fn promotion_rechallenge_clicks_ai_icon_and_blocks_advance_until_switched() {
        let (wf, hf) = (1024u32, 576u32);
        let make_capsule = |left_lit: bool, right_lit: bool| -> Vec<u8> {
            let mut frame = vec![0u8; (wf as usize) * (hf as usize) * 4];
            for px in frame.chunks_mut(4) {
                px[0] = 20;
                px[1] = 20;
                px[2] = 20;
                px[3] = 255;
            }
            let (cx0, cx1) = ((0.672 * wf as f64) as u32, (0.750 * wf as f64) as u32);
            let (cy0, cy1) = ((0.014 * hf as f64) as u32, (0.076 * hf as f64) as u32);
            for y in cy0..=cy1 {
                for x in cx0..=cx1 {
                    if x < cx0 + 2 || x + 2 > cx1 || y < cy0 + 2 || y + 2 > cy1 {
                        let i = ((y * wf + x) * 4) as usize;
                        frame[i] = 235;
                        frame[i + 1] = 235;
                        frame[i + 2] = 235;
                    }
                }
            }
            let fill = |f: &mut [u8], fx0: f64, fx1: f64, lum: u8| {
                for y in (0.030 * hf as f64) as u32..(0.060 * hf as f64) as u32 {
                    for x in (fx0 * wf as f64) as u32..(fx1 * wf as f64) as u32 {
                        let i = ((y * wf + x) * 4) as usize;
                        f[i] = lum;
                        f[i + 1] = lum;
                        f[i + 2] = lum;
                    }
                }
            };
            fill(&mut frame, 0.678, 0.703, if left_lit { 235 } else { 95 });
            fill(&mut frame, 0.722, 0.744, if right_lit { 235 } else { 95 });
            frame
        };

        let o = ocr_words(vec![
            word("晋级挑战", 0.51, 0.18),
            word("通关奖励", 0.87, 0.62),
            word("重试次数 1/3", 0.50, 0.77),
            word("重置", 0.30, 0.93),
            word("重新挑战", 0.92, 0.93),
        ]);
        let pad_frame = make_capsule(true, false);
        let ai_frame = make_capsule(false, true);

        let mut m = CnWeekly::new();
        m.streak = 2;
        m.last_screen = CwScreen::PromotionRoadHome;

        // 第 1 拍：手柄亮 → 点小人并拦住推进（Wait，不发 RT）
        let c_pad = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 2,
            matches_done: 0,
            key_matches: 0,
            frame: Some((&pad_frame, wf, hf)),
            dets: &[],
            config: ModuleConfig::default(),
        };
        let out1 = m.step(&c_pad);
        assert_eq!(out1, StepOutcome::Wait, "点小人同拍绝不能直接推进开赛");
        let eff1 = m.take_effects();
        assert!(
            eff1.iter().any(|e| matches!(
                e,
                SideEffect::Click { x, y, .. }
                    if (*x - brain::AI_AGENT_ICON_X).abs() < 1e-9
                    && (*y - brain::AI_AGENT_ICON_Y).abs() < 1e-9
            )),
            "必须发出点小人的点击事件"
        );

        // 切到小人亮后，放行推进（RT 重新挑战）
        m.cooldown = 0;
        let c_ai = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            frame: Some((&ai_frame, wf, hf)),
            ..c_pad
        };
        let out2 = m.step(&c_ai);
        assert_eq!(out2, StepOutcome::Act(ActionKind::Next), "切到小人后应正常 RT 重新挑战");
    }
}
