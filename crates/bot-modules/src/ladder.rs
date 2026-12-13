//! 天梯类模块状态机（AI 天梯 / 巅峰天梯）。
//!
//! 对应 C#：
//! - `AiLadder/AiLadderScenario.cs`（405 行）+ `AiLadderBrain.cs`（60 行）
//! - `PeakLadder/PeakLadderScenario.cs`（538 行）+ `PeakLadderBrain.cs`（181 行）
//!
//! ## 为什么把两个合成一个
//!
//! 两个模块的**结构完全相同**：选模式 → 看剩余场次 → 开赛 → 打完 → 回主页 → 判断是否升段/用完。
//! 差异只在文案（「组别分布」vs「天梯积分」）和停止条件（AI 天梯看组别，巅峰天梯看场次）。
//! 所以用一个状态机 + 两个配置档（`LadderKind`），而不是复制两份代码——
//! 这与 AGENTS.md「共享能力下沉到共享层」的原则一致。
//!
//! ## 停止条件
//!
//! - **AI 天梯**：到达设定组别即停（`stop_at_division`）
//! - **巅峰天梯**：本周场次用完即停（OCR 读出「当前剩余参赛场次 0」）

use crate::GuardedQueue;

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};

use crate::hub_tile;
use crate::pages::{self, match_rule};
use crate::{advance, check_stop, ModuleContext, Scenario, StepOutcome};

/// AI 天梯自己的界面分类（对应 C# `AlScreen`）。
///
/// 只有这三个值，**不掺共享层那 24 个界面**：本模块只关心「这是我自己的哪一页」，
/// 其余（比赛中/终场/弹窗/未知）一律返回 `None` 交给共用决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiScreen {
    /// 非本模块界面。
    None,
    /// 类别选择页（对阵 AI 类别 / 对阵玩家类别）。
    CategorySelect,
    /// 组别主页（组别X + 前往比赛 + 比赛场次 + 组别分布）。
    DivisionHome,
}

/// AI 天梯界面分类（照 `AiLadderBrain.Classify`）。
///
/// 判定顺序 **组别主页 → 类别选择页**：组别主页左上角的 logo 与奖励行都可能出现
/// 「eFootball™联赛」字样，类别选择页的兜底（顶部标题行）必须排除主页词透出误判。
pub fn ai_classify(ocr: &bot_vision::OcrResult) -> AiScreen {
    // 组别主页：「前往比赛」+ 组别特征词组任一。
    // 我的联赛主页有「前往比赛」但没有这组词，以此区分；比赛页卡片描述
    // 「争取升级至更高组别!」没有「前往比赛」，不会命中。
    if ocr.joined_contains("前往比赛")
        && (ocr.joined_contains("组别分布")
            || ocr.joined_contains("比赛场次")
            || ocr.joined_contains("当前积分")
            || parse_division(ocr).is_some())
    {
        return AiScreen::DivisionHome;
    }
    // 类别选择页：两卡标题带「类别」后缀。周活动列表页的「对阵AI / 对阵玩家」是页签、
    // 没有「类别」后缀，以此互斥 —— 裸词绝不能作判定点（2026-10-21 误判事故）。
    if ocr.joined_contains("对阵AI类别")
        || ocr.joined_contains("对阵玩家类别")
        || ocr.joined_contains("AI类别")
        || ocr.joined_contains("玩家类别")
    {
        return AiScreen::CategorySelect;
    }
    // 兜底：顶部（y<0.2）同时有中文「联赛」与英文品牌。比赛页那行同名词是卡片标签
    // （y≈0.7）不会命中；组别主页顶部没有中文「联赛」（logo 是英文 EFOOTBALL LEAGUE）。
    let top_title = ocr
        .lines()
        .iter()
        .any(|l| l.y < 0.2 && l.text.contains("联赛"));
    let top_brand = ocr.words.iter().any(|w| {
        w.y < 0.2 && w.norm().norm().to_lowercase().contains("efootball")
    });
    if top_title && top_brand {
        return AiScreen::CategorySelect;
    }
    AiScreen::None
}

/// 解析组别主页左上角的当前组别（「组别8」→ 8；10 最低、1 最高）。
///
/// 只认「组别 + 数字」且位置在左上（`y < 0.22` 且 `x < 0.45`）的词：右栏
/// 「升级至组别7」（y≈0.29、x≈0.83）与组别分布列表里的徽章（y>0.3）都被位置过滤掉。
/// 找不到 / 越界返回 `None` —— **绝不猜**：组别是停止判据，误读会误停。
pub fn parse_division(ocr: &bot_vision::OcrResult) -> Option<i64> {
    for w in ocr.merged_words() {
        if w.center_y() >= 0.22 || w.x >= 0.45 {
            continue;
        }
        let text = w.norm().norm().to_string();
        let Some(rest) = ["组别", "組别", "組別"]
            .iter()
            .find_map(|key| text.find(key).map(|i| &text[i + key.len()..]))
        else {
            continue;
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            continue;
        }
        if let Ok(d) = digits.parse::<i64>() {
            if (1..=10).contains(&d) {
                return Some(d);
            }
        }
    }
    None
}

/// 天梯类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderKind {
    /// AI 天梯：打 AI，按组别分布推进。
    Ai,
    /// 巅峰天梯（玩家）：按周场次限制。
    Peak,
}

impl LadderKind {
    /// 日志里的中文名（正式版两个场景的 `Name`）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Ai => "AI 天梯",
            Self::Peak => "巅峰天梯",
        }
    }

    pub fn module_id(self) -> &'static str {
        // 注册表里只有一个天梯模块（`intlladder`），
        // 「AI / 巅峰」是同一模块内的两种玩法，不是两个模块 id。
        // 所以两种 kind 都返回同一个 id——这也是为什么合成一个状态机。
        ids::INTL_LADDER
    }
}

/// 天梯阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderPhase {
    /// 天梯主页。
    Home,
    /// 选择参赛模式。
    ModeSelect,
    /// 组别/积分页。
    Stats,
    /// 比赛中。
    InMatch,
    /// 结算。
    Result,
    /// 停止。
    Done,
}

pub struct Ladder {
    kind: LadderKind,
    phase: LadderPhase,
    /// 已确认过一次模式选择（避免反复进选择页）。
    mode_chosen: bool,
    /// AI 天梯自己的两阶段（Flow = 找门进联赛，Home = 组别主页开赛）。
    al_phase: AlPhase,
    /// 比赛页磁贴扫描已试过的格数（0~3，第 4 次未中即整轮失败）。
    hub_try: u32,
    /// 比赛页整轮扫描失败后 B 退主菜单重进的次数（>2 暂停 30 秒）。
    hub_round: u32,
    /// 组别主页盲试开赛失败后由类别页重进的次数（>3 暂停 30 秒）。
    home_round: u32,
    /// 当前阶段内的尝试次数（换屏清零）。
    attempts: u32,
    /// 上次播报过的组别（变化才记日志，防每轮刷屏；0 = 尚未读到）。
    division_logged: i64,
    /// 待发的键序列（带页面通行证与动作回执确认）。
    queue: GuardedQueue,
    /// 本拍积压的日志副作用。
    effects: Vec<bot_engine::SideEffect>,
    /// 距上一次「整段导航」还剩几拍才能再发。
    ///
    /// 为什么必须有这个闸门：模块是**每帧**被调用的，而一段导航
    /// （下×5→左×6→A）发完之后页面要 1~3 秒才变；没有闸门就会在页面变之前
    /// 再发一遍 —— 主菜单上变成「每 1.5 秒按一次 A」，正是正式版
    /// 2026-11-25 那种「连按 A 45 秒被页面超时杀掉」的翻版。
    /// 正式版用「本轮返回 3000ms」表达这个等待；`StepOutcome` 没有延时字段，
    /// 所以这里按「拍」倒计时（每拍 = 一次 `step` 调用，`poll_ms` 默认 130ms）。
    ///
    /// 注意**不能用 `ctx.streak` 当闸门**：换屏时 `streak` 归 1，差值会算成 0，
    /// 于是「画面刚变」反而被判成「刚发过」—— 真正需要的是「发完之后固定等多久」。
    nav_cooldown: u32,

    /// 赛后活动任务页（活动地图）控制器。
    ///
    /// 对应正式版 `AiLadderScenario.cs:54/104` 的 `_postMatch.StepAsync(...)`：
    /// AI 天梯同样 `SupportsPostMatchActivity => true`。天梯一局结束后弹出的
    /// 赛后活动地图不带任何天梯特征词，不接管就会被 `step_ai` 当成
    /// 「组别主页/主菜单」反复导航。
    post_match: crate::post_match::PostMatchActivity,
}

/// 一段导航发完之后，至少隔多少拍才允许再发一次。
///
/// `poll_ms` 默认 130ms → 23 拍 ≈ 3 秒，与正式版
/// `MatchActionExecutor.EnterMatchFromMainMenuAsync` 之后 `return 3000` 同一档。
pub const RETRY_NAV_FRAMES: u32 = 3;

/// AI 天梯的两阶段（对应 C# `AlPhase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlPhase {
    /// 找门：主菜单 → 比赛页 → 磁贴扫格 → 类别页。
    Flow,
    /// 组别主页：读组别 → 盲归位开赛。
    Home,
}

/// 比赛页磁贴行的固定扫描起点（实机 2026-10-14：eFootball™联赛 在第 3 卡）。
///
/// OCR 能定位时**优先用实时定位**：磁贴行随活动增减会左右漂移
/// （2026-11-22 实机活动卡消失后联赛从第 3 卡移到第 2 卡，写死右×2 每次都按进「我的联赛」）。
pub const HUB_START_SLOT: u32 = 2;

/// 磁贴行固定的四个格位（扫格时按 `(HUB_START_SLOT + hub_try) % 4` 轮转）。
pub const HUB_SLOTS: u32 = 4;

impl Ladder {
    pub fn new(kind: LadderKind) -> Self {
        Self {
            kind,
            phase: LadderPhase::Home,
            mode_chosen: false,
            al_phase: AlPhase::Flow,
            hub_try: 0,
            hub_round: 0,
            home_round: 0,
            attempts: 0,
            division_logged: 0,
            queue: GuardedQueue::new(),
            effects: Vec::new(),
            nav_cooldown: 0,
            post_match: crate::post_match::PostMatchActivity::new(false),
        }
    }

    pub fn phase(&self) -> LadderPhase {
        self.phase
    }

    pub fn kind(&self) -> LadderKind {
        self.kind
    }

    /// AI 天梯当前阶段（Flow / Home）。
    pub fn al_phase(&self) -> AlPhase {
        self.al_phase
    }

    fn log_info(&mut self, text: impl Into<String>) {
        self.effects.push(bot_engine::SideEffect::Log {
            level: "Info",
            text: text.into(),
        });
    }

    fn log_warn(&mut self, text: impl Into<String>) {
        self.effects.push(bot_engine::SideEffect::Log {
            level: "Warn",
            text: text.into(),
        });
    }

    fn log_error(&mut self, text: impl Into<String>) {
        self.effects.push(bot_engine::SideEffect::Log {
            level: "Error",
            text: text.into(),
        });
    }

    fn set_al_phase(&mut self, phase: AlPhase) {
        self.al_phase = phase;
        self.attempts = 0;
    }

    /// 赛后活动任务页（活动地图）的一拍。
    ///
    /// 对应正式版 `AiLadderScenario.cs:104`：
    /// ```text
    /// var pmWait = await _postMatch.StepAsync(_engine, obs, autoAdvance, _log, Name, ct);
    /// if (pmWait is not null) return pmWait.Value;
    /// ```
    fn step_post_match(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        // 开关以 `ctx.config` 为准（`registry::create` 不带配置）。
        if self.post_match.auto_advance() != ctx.config.auto_advance_post_match {
            self.post_match
                .set_auto_advance(ctx.config.auto_advance_post_match);
        }
        let pm = crate::post_match::classify(ctx.ocr);
        self.post_match.step(pm, ctx.ocr, self.kind.label())
    }

    fn begin_queue(&mut self, origin: Screen, actions: Vec<ActionKind>) -> StepOutcome {
        self.queue.replace_on(origin, actions);
        match self.queue.peek_for(origin) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    /// 上一段导航发出去之后，画面是否已经等了足够久（可以再发一段）。
    fn nav_ready(&mut self) -> bool {
        self.nav_cooldown == 0
    }

    /// 记下「这一拍刚发完一段导航」，并开始倒计时。
    fn mark_nav_fired(&mut self) {
        self.nav_cooldown = RETRY_NAV_FRAMES;
    }

    /// 每拍把倒计时减一（在 `step` 最开头调，队列发键期间也在走）。
    fn tick_nav_cooldown(&mut self) {
        self.nav_cooldown = self.nav_cooldown.saturating_sub(1);
    }

    // ================= AI 天梯：找门 → 开赛（对应 C# `HandleAlAsync`） =================

    /// AI 天梯的两阶段状态机。返回 `None` = 本拍没接管（交给共用规则）。
    ///
    /// ## 为什么主菜单与比赛页要靠 OCR 分辨
    ///
    /// Rust 的共享 `Screen` 只有 6 个值，主菜单和比赛页都归 `MatchMenu`。
    /// 而两页的导航完全不同（主菜单要「下×5 进卡行再左右定位」、比赛页是在
    /// 磁贴行里扫格），拿同一个 `Screen` 硬猜只会两边都错，所以直接看 OCR：
    /// 底部卡行有 ≥3 个固定标签 → 主菜单；磁贴行能认出 ≥2 枚标题 → 比赛页。
    fn step_ai(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        let al = ai_classify(ctx.ocr);

        match self.al_phase {
            AlPhase::Flow => {
                // 扫格途中按 A 打开了别的板块页：不是类别页就 B 退回比赛页，
                // 下一轮换一格（不落共享决策乱按）。
                if self.hub_try > 0 && al == AiScreen::None && self.looks_like_other_board(ctx) {
                    self.log_info("打开的是其他板块页面，B 退回比赛页继续找 eFootball™联赛");
                    self.hub_try = self.hub_try.saturating_add(1);
                    return Some(StepOutcome::Act(ActionKind::Back));
                }

                match al {
                    AiScreen::CategorySelect => return Some(self.handle_category(ctx)),
                    AiScreen::DivisionHome => {
                        self.hub_try = 0;
                        self.hub_round = 0;
                        self.home_round = 0;
                        self.set_al_phase(AlPhase::Home);
                        return Some(StepOutcome::Wait);
                    }
                    AiScreen::None => {}
                }

                // 主菜单：底部卡行能认出 ≥3 个固定标签。
                if hub_tile::find_main_menu_match_offset(ctx.ocr).is_some() {
                    if self.nav_escape_due(ctx.streak) {
                        self.log_warn("主菜单导航多轮无效，B 清盖层/回上级重试");
                        return Some(StepOutcome::Act(ActionKind::Back));
                    }
                    if !self.nav_ready() {
                        return Some(StepOutcome::Wait); // 上一段导航还没跑完
                    }
                    self.mark_nav_fired();
                    return Some(self.enter_match_from_main_menu(ctx));
                }

                // 比赛页：磁贴行能认出 ≥2 枚标题。
                if hub_tile::visible_title_count(ctx.ocr) >= 2 {
                    if self.nav_escape_due(ctx.streak) {
                        self.log_warn("比赛页多轮无进展，B 退回主菜单重导航");
                        return Some(StepOutcome::Act(ActionKind::Back));
                    }
                    if self.hub_try >= HUB_SLOTS {
                        self.hub_round += 1;
                        if self.hub_round > 2 {
                            self.log_error(
                                "比赛页多轮未进入 eFootball™联赛，暂停后重扫（若反复出现请回报日志）",
                            );
                            self.hub_try = 0;
                            self.hub_round = 0;
                            return Some(StepOutcome::Wait);
                        }
                        self.log_warn("一轮扫描未中，B 退出由主菜单重进（重进后光标回默认位）");
                        self.hub_try = 0;
                        return Some(StepOutcome::Act(ActionKind::Back));
                    }
                    if !self.nav_ready() {
                        return Some(StepOutcome::Wait);
                    }
                    self.mark_nav_fired();
                    return Some(self.scan_hub_tiles(ctx));
                }

                None
            }

            AlPhase::Home => Some(self.step_division_home(ctx)),
        }
    }

    /// `NavEscapeStreak` 周期逃生（正式版 20 轮后每 5 轮一次 B）。
    fn nav_escape_due(&self, streak: u32) -> bool {
        const NAV_ESCAPE_STREAK: u32 = 20;
        streak >= NAV_ESCAPE_STREAK && (streak - NAV_ESCAPE_STREAK) % 5 == 0
    }

    /// 扫格途中按 A 进了别的板块页（我的联赛 / 锦标赛 / 活动列表…）。
    fn looks_like_other_board(&self, ctx: &ModuleContext<'_>) -> bool {
        let ocr = ctx.ocr;
        // 我的联赛主页 / 积分页 / 道具列表 / 确认页的特征词
        ocr.contains_any(&[
            "比赛记录", "本赛季", "积分奖励", "道具列表", "关键比赛", "赛季奖励",
        ]) || ocr.contains_any(&["挑战清单", "完成挑战", "活动说明", "主要奖励"])
    }

    /// 主菜单进「比赛」磁贴：下×5 → 归位最左 → 按需右移 → A。
    ///
    /// 队列里一次压完，逐拍由 `step` 顶端挤出 —— 一个 `step` 只能返回一个动作。
    fn enter_match_from_main_menu(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        let mut seq = vec![ActionKind::Down; 5];
        match hub_tile::find_main_menu_match_offset(ctx.ocr) {
            Some(off) => {
                self.log_info(format!(
                    "主菜单导航：下×5→归位最左{}→A（OCR 定位比赛在第 {} 格）",
                    if off > 0 { format!("→右×{off}") } else { String::new() },
                    off + 1
                ));
                seq.extend(std::iter::repeat(ActionKind::Left).take(6));
                if off > 0 {
                    seq.extend(std::iter::repeat(ActionKind::Right).take(off));
                }
            }
            None => {
                self.log_info("主菜单导航：下×5→左×6→A（OCR 未读全底部磁贴，回退饱和归位）");
                seq.extend(std::iter::repeat(ActionKind::Left).take(6));
            }
        }
        seq.push(ActionKind::Confirm);
        self.begin_queue(ctx.screen, seq)
    }

    /// 比赛页磁贴行扫一格：左×6 归位 → 右×slot → A。
    ///
    /// OCR 能定位就优先用实时定位（磁贴行随活动增减会左右漂移，
    /// 2026-11-22 实机联赛从第 3 卡移到第 2 卡，写死右×2 每次都按进「我的联赛」）；
    /// 读不全才回退固定扫描。
    fn scan_hub_tiles(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        let slot = match hub_tile::find_tile_offset(ctx.ocr, "eFootball联赛") {
            Some(os) => {
                self.log_info(format!(
                    "比赛页：OCR 定位「eFootball™联赛」在第 {} 卡 → 右×{} → A",
                    os + 1,
                    os
                ));
                os as u32
            }
            None => {
                let slot = (HUB_START_SLOT + self.hub_try) % HUB_SLOTS;
                self.log_info(format!(
                    "比赛页：磁贴行读不全，回退固定扫描 右×{slot} → A（试第 {} 卡）",
                    slot + 1
                ));
                slot
            }
        };
        self.hub_try = self.hub_try.saturating_add(1);
        let mut seq = vec![ActionKind::Left; 6];
        if slot > 0 {
            seq.extend(std::iter::repeat(ActionKind::Right).take(slot as usize));
        }
        seq.push(ActionKind::Confirm);
        self.begin_queue(ctx.screen, seq)
    }

    /// 类别页：左×2 归位「对阵AI类别」→ A 进组别主页。
    ///
    /// **乐观进入 Home 阶段**：A 之后的组别主页在捕获退化的机器上识别不出
    /// （2026-10-21 反馈包：GDI 兜底 + 新 UI 美术字，`前往比赛/组别分布` 全不可读），
    /// 若留在 Flow 会被共用决策按「联赛页无关键词」B 逃生成死循环 ——
    /// Home 阶段对无特征页按盲归位配方开赛，不再依赖分类先认出 DivisionHome。
    fn handle_category(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if ctx.streak < 1 {
            return StepOutcome::Wait; // 进页过渡帧 OCR 常缺词
        }
        self.attempts += 1;
        if self.attempts > 5 {
            self.log_warn("类别页多次未进入组别主页，B 返回比赛页重新进入");
            self.set_al_phase(AlPhase::Flow);
            return StepOutcome::Act(ActionKind::Back);
        }
        self.log_info("类别页：左×2 归位「对阵AI类别」→ A 进入");
        if !self.nav_ready() {
            return StepOutcome::Wait; // 上一段导航还在等画面
        }
        self.mark_nav_fired();
        self.hub_try = 0;
        self.hub_round = 0;
        self.set_al_phase(AlPhase::Home);
        self.begin_queue(
            ctx.screen,
            vec![ActionKind::Left, ActionKind::Left, ActionKind::Confirm],
        )
    }

    /// 组别主页：读组别 → 盲归位开赛。
    ///
    /// 识别退化兜底（2026-10-21 反馈包实机）：只要页面没被正判离开本模块，
    /// 一律继续按主页流程处理 —— 盲归位配方本就 OCR 无关，识别成功只用于额外验证。
    fn step_division_home(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        let al = ai_classify(ctx.ocr);
        let on_home = al == AiScreen::DivisionHome;
        if !on_home && al != AiScreen::None {
            // 已经进了类别页/别的模块页：交回 Flow 重新走。
            self.set_al_phase(AlPhase::Flow);
            return StepOutcome::Wait;
        }
        if on_home {
            self.home_round = 0;
        }

        // 盖层弹窗（赛后奖励/组别变动，主页词透出仍可读）：先 A 清掉。
        // **绝不在弹窗上盲归位** —— 多按钮弹窗上按方向键会改选（如 是/否）。
        if ctx.ocr.joined_contains("下一步")
            || ctx.ocr.joined_contains("确认")
            || ctx.ocr.contains("OK")
        {
            self.attempts += 1;
            if self.attempts > 10 {
                self.log_warn("主页弹窗长时间未清完，B 退出联赛重进");
                self.set_al_phase(AlPhase::Flow);
                self.hub_try = 0;
                return StepOutcome::Act(ActionKind::Back);
            }
            self.log_info("组别主页上有弹窗：A 推进");
            return StepOutcome::Act(ActionKind::Confirm);
        }

        if ctx.streak < 1 {
            return StepOutcome::Wait; // 过渡帧防抖
        }

        // 组别检测（可选停止条件）：变化才播报，防刷屏。
        if let Some(current) = parse_division(ctx.ocr) {
            if current != self.division_logged {
                self.division_logged = current;
                self.log_info(format!("当前组别 {current}"));
            }
            let stop_at = ctx.config.stop_at_division;
            if (1..=10).contains(&stop_at) && current <= stop_at as i64 {
                self.phase = LadderPhase::Done;
                return StepOutcome::Done(format!(
                    "已达到设定组别 {stop_at}（当前 {current}）"
                ));
            }
        }

        self.attempts += 1;
        if self.attempts > 5 {
            // 整轮盲试失败：识别退化机器上主页永远不被认出，B 退出后由类别页重进
            // 会再次走到这里 —— `home_round` 预算防「类别页 ↔ 主页」无限循环。
            self.home_round += 1;
            if self.home_round > 3 {
                self.log_error("组别主页多轮盲试开赛未生效（反复出现请回报日志），暂停后重试");
                self.home_round = 0;
                self.hub_try = 0;
                self.set_al_phase(AlPhase::Flow);
                return StepOutcome::Wait;
            }
            self.log_warn(format!(
                "前往比赛多次未生效，B 退出联赛由类别页重进（第 {} 轮）",
                self.home_round
            ));
            self.set_al_phase(AlPhase::Flow);
            self.hub_try = 0;
            return StepOutcome::Act(ActionKind::Back);
        }

        // 盲归位到「前往比赛」（主页左上卡）：左×4 + 上×6 位置无关、到头多按无害
        // （同我的联赛主页左列链：前往比赛 --下--> 比赛历史，反向同链）。
        if !self.nav_ready() {
            return StepOutcome::Wait; // 上一段导航还在等画面
        }
        self.mark_nav_fired();
        self.log_info(format!(
            "盲归位到前往比赛（左×4+上×6）后开赛（第 {} 次）",
            self.attempts
        ));
        let mut seq = vec![ActionKind::Left; 4];
        seq.extend(std::iter::repeat(ActionKind::Up).take(6));
        seq.push(ActionKind::Confirm);
        self.begin_queue(ctx.screen, seq)
    }

    /// 从 OCR 读「剩余参赛场次」的数字。
    ///
    /// 读不到返回 `None`（此时不因「没场次」而停，避免误停）。
    fn remaining_matches(&self, ctx: &ModuleContext<'_>) -> Option<i64> {
        // 先找含「剩余」「参赛场次」的词，再找它附近第一个整数
        let key_ys: Vec<f64> = ctx
            .ocr
            .words
            .iter()
            .filter(|w| {
                let n = w.norm();
                n.contains("剩余") || n.contains("参赛场次") || n.contains("可参赛")
            })
            .map(|w| w.y)
            .collect();

        if key_ys.is_empty() {
            return None;
        }

        // 取与关键词同一行（y 差 < 0.03）的第一个整数
        for w in &ctx.ocr.words {
            if let Some(v) = w.norm().first_int() {
                if key_ys.iter().any(|y| (w.y - y).abs() < 0.03) {
                    return Some(v);
                }
            }
        }
        None
    }

    /// 从 OCR 读当前组别/积分。
    ///
    /// 「当前积分」这个标签本身可能不含数字，数字是它**右边**的另一个词。
    /// 所以先找标签的 y，再找同一行（y 差 < 0.03）里的第一个整数。
    ///
    /// **AI 天梯的组别停止条件不用它**：那套判据读的是「组别N」整数、比的是
    /// 「越小越强」（`step_division_home` 里的 `parse_division`）。这里保留给
    /// 巅峰天梯的积分展示与旧测试，别把它当成组别判据。
    ///
    /// `#[allow(dead_code)]` 是因为当前两个天梯模块都不靠它做判定：AI 天梯用
    /// `parse_division`，巅峰天梯的段位分由 `PeakBrain` 那侧的页面分类负责。
    /// 留着是因为「同一行取第一个整数」这套读法在正式版里被三处复用
    /// （积分 / 剩余场次 / 段位分），删掉下次要接着写一遍。
    #[allow(dead_code)]
    fn current_division(&self, ctx: &ModuleContext<'_>) -> Option<i64> {
        let label_ys: Vec<f64> = ctx
            .ocr
            .words
            .iter()
            .filter(|w| {
                let n = w.norm();
                n.contains("积分") || n.contains("段位分") || n.contains("组别")
            })
            .map(|w| w.y)
            .collect();

        if label_ys.is_empty() {
            return None;
        }

        for w in &ctx.ocr.words {
            if let Some(v) = w.norm().first_int() {
                if label_ys.iter().any(|y| (w.y - y).abs() < 0.03) {
                    return Some(v);
                }
            }
        }
        None
    }
}

impl Scenario for Ladder {
    fn id(&self) -> &'static str {
        self.kind.module_id()
    }

    fn in_match(&self) -> bool {
        self.phase == LadderPhase::InMatch
    }

    fn reset(&mut self) {
        self.phase = LadderPhase::Home;
        self.mode_chosen = false;
        self.al_phase = AlPhase::Flow;
        self.hub_try = 0;
        self.hub_round = 0;
        self.home_round = 0;
        self.attempts = 0;
        self.division_logged = 0;
        self.queue.clear();
        self.effects.clear();
        self.post_match.reset();
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
        self.post_match.on_action_receipt(action, receipt);
    }

    fn take_effects(&mut self) -> Vec<bot_engine::SideEffect> {
        let mut out = self.post_match.take_effects();
        out.extend(std::mem::take(&mut self.effects));
        out
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.phase == LadderPhase::Done {
            return StepOutcome::Done("天梯已停止".into());
        }

        // 倒计时只在「队列已经清空」的拍上走：队列里还剩几个键就说明序列还没发完，
        // 此时开始计时会让最后那枚 A 之后的等待缩水成 3 秒减掉序列长度。
        if self.queue.is_empty() {
            self.tick_nav_cooldown();
        }

        if let Some(reason) = check_stop(ctx) {
            self.phase = LadderPhase::Done;
            return StepOutcome::Done(reason);
        }

        // 天梯专属停止条件：本周场次用完
        if self.kind == LadderKind::Peak {
            if let Some(remaining) = self.remaining_matches(ctx) {
                if remaining <= 0 {
                    self.phase = LadderPhase::Done;
                    return StepOutcome::Done("本周参赛场次已用完".into());
                }
            }
        }

        // AI 天梯的组别停止条件**不在这里判**：正式版是「组别越小越强」，
        // 判据是 `current <= stopAt` 且组别只认主页左上角（`y<0.22 && x<0.45`）
        // 的「组别N」，见 `step_division_home`。此处若再按「积分 ≥ 目标」判一遍，
        // 语义正好相反 —— 会在积分涨上去时把会话停掉，而真正的升级还差好几个组别。

        if ctx.screen == Screen::InMatch {
            self.queue.clear();
            self.phase = LadderPhase::InMatch;
            if crate::is_in_match_cutscene_skip(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Yield;
        }

        // 突发弹窗或终场页出现时，立即作废未发完的导航队列。
        if matches!(
            ctx.screen,
            Screen::HasConfirm
                | Screen::PurchaseDialog
                | Screen::PaymentConfirmDialog
                | Screen::KeyMatchDialog
                | Screen::FullTime
        ) {
            self.queue.clear();
        }

        // 赛后活动任务页（活动地图）：命中就交出去（正式版 `AiLadderScenario.cs:104`）。
        // 放在队列之前：活动图上一段天梯导航序列（左×6→右×N→A）毫无意义，
        // 发出去只会把光标推到不可控处。
        if let Some(out) = self.step_post_match(ctx) {
            self.queue.clear();
            return out;
        }

        // 多键序列带页面通行证：只有在来源页未变时才继续吐出；切页或弹窗自动作废。
        if let Some(action) = self.queue.peek_for(ctx.screen) {
            return StepOutcome::Act(action);
        }

        // AI 天梯先走自己的两阶段（Flow 找门 / Home 开赛），不命中才交给下面的共用规则。
        if self.kind == LadderKind::Ai {
            if let Some(outcome) = self.step_ai(ctx) {
                return outcome;
            }
        }

        let page = match_rule(pages::LADDER, ctx.ocr);

        match page {
            Some("选择参赛模式") => {
                self.phase = LadderPhase::ModeSelect;
                // 选「连续比赛」（一次连打多场，比单场省时间）。
                //
                // 注意：这里**只确认当前光标项**，没有移动到「连续比赛」。
                // 原因是现有 153 张测试截图里没有「单场/连续」这个模式列表页
                // （唯一相近的 cn_ladder_mode_select 是国服教练天梯，页面结构不同）。
                // 没有真实坐标就不该编造方向键序列——盲点可能选错模式或退出页面。
                // 等有该页截图后再补：标记在 docs/RUST_MIGRATION_ROUND20.md。
                self.mode_chosen = true;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("连续比赛完成") => {
                // 连打结束：回主页重新选择
                self.phase = LadderPhase::Home;
                self.mode_chosen = false;
                StepOutcome::Act(ActionKind::AdvanceResult)
            }

            Some("组别分布") | Some("参赛场次") | Some("比赛记录") => {
                self.phase = LadderPhase::Stats;
                // 这些页都是「看完就开赛」
                StepOutcome::Act(ActionKind::StartMatch)
            }

            _ => advance(ctx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModuleConfig;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr(texts: &[&str]) -> OcrResult {
        OcrResult {
            words: texts
                .iter()
                .map(|t| OcrWord::new(*t, 0.5, 0.5, 0.1, 0.02))
                .collect(),
            ..Default::default()
        }
    }

    /// 构造带位置的 OCR（测「关键词旁边的数字」）。
    fn ocr_at(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.08, 0.02))
                .collect(),
            ..Default::default()
        }
    }

    fn ctx<'a>(o: &'a OcrResult, screen: Screen, cfg: ModuleConfig) -> ModuleContext<'a> {
        ModuleContext {
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        }
    }

    #[test]
    fn ai_ladder_has_correct_id() {
        assert_eq!(Ladder::new(LadderKind::Ai).id(), ids::INTL_LADDER);
        // 注册表只有一个天梯 id，AI/巅峰共用
        assert_eq!(Ladder::new(LadderKind::Peak).id(), ids::INTL_LADDER);
    }

    #[test]
    fn mode_select_confirms() {
        let o = ocr(&["请选择参赛模式", "单场比赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        assert_eq!(l.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(l.mode_chosen);
    }

    #[test]
    fn stats_page_starts_match() {
        let o = ocr(&["组别分布"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_eq!(
            Ladder::new(LadderKind::Ai).step(&c),
            StepOutcome::Act(ActionKind::StartMatch)
        );
    }

    #[test]
    fn match_waits() {
        let o = OcrResult::empty();
        let c = ctx(&o, Screen::InMatch, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        assert_eq!(l.step(&c), StepOutcome::Yield);
        assert!(l.in_match());
    }

    #[test]
    fn peak_stops_when_quota_exhausted() {
        // 「当前剩余参赛场次 0」→ 必须停
        let o = ocr_at(&[("当前剩余参赛场次", 0.4, 0.5), ("0", 0.6, 0.5)]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        match l.step(&c) {
            StepOutcome::Done(r) => assert!(r.contains("场次已用完")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    #[test]
    fn peak_continues_when_quota_remains() {
        let o = ocr_at(&[("当前剩余参赛场次", 0.4, 0.5), ("3", 0.6, 0.5)]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        assert!(
            !matches!(l.step(&c), StepOutcome::Done(_)),
            "还有场次时不该停"
        );
    }

    #[test]
    fn ai_stops_at_target_division() {
        // 组别主页：「组别8」在左上（y<0.22 / x<0.45），目标设 8 → 8<=8 立即停。
        let o = ocr_at(&[
            ("组别8", 0.12, 0.08),
            ("前往比赛", 0.10, 0.25),
            ("组别分布", 0.40, 0.55),
        ]);
        let mut cfg = ModuleConfig::default();
        cfg.stop_at_division = 8;
        let c = ctx(&o, Screen::MainMenu, cfg);
        let mut l = Ladder::new(LadderKind::Ai);
        // 必须先走到 Home 阶段：Flow 阶段第一次见组别主页只是切阶段。
        let _ = l.step(&c);
        match l.step(&c) {
            StepOutcome::Done(r) => assert!(r.contains("已达到设定组别")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    #[test]
    fn ai_continues_below_target() {
        // 当前组别 9，目标 8：还没升上去 → 不能停
        let o = ocr_at(&[
            ("组别9", 0.12, 0.08),
            ("前往比赛", 0.10, 0.25),
            ("组别分布", 0.40, 0.55),
        ]);
        let mut cfg = ModuleConfig::default();
        cfg.stop_at_division = 8;
        let c = ctx(&o, Screen::MainMenu, cfg);
        let mut l = Ladder::new(LadderKind::Ai);
        let _ = l.step(&c);
        assert!(!matches!(l.step(&c), StepOutcome::Done(_)));
    }

    #[test]
    fn unreadable_quota_does_not_stop() {
        // 读不到场次数字时不能误停
        let o = ocr(&["组别分布"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        assert!(!matches!(l.step(&c), StepOutcome::Done(_)));
    }

    #[test]
    fn reset_clears() {
        let o = ocr(&["请选择参赛模式"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Peak);
        l.step(&c);
        assert!(l.mode_chosen);
        l.reset();
        assert!(!l.mode_chosen);
        assert_eq!(l.phase(), LadderPhase::Home);
    }

    // ================= AI 天梯：分类 / 组别 / 导航 =================

    #[test]
    fn division_home_is_recognised() {
        let o = ocr(&["前往比赛", "组别分布", "比赛场次"]);
        assert_eq!(ai_classify(&o), AiScreen::DivisionHome);
    }

    #[test]
    fn division_home_with_only_a_division_badge_counts() {
        // 识别退化的机器上「组别分布 / 比赛场次」都读不出来，只剩左上角「组别9」
        let o = ocr_at(&[("组别9", 0.12, 0.08), ("前往比赛", 0.10, 0.25)]);
        assert_eq!(ai_classify(&o), AiScreen::DivisionHome);
    }

    #[test]
    fn category_select_needs_the_suffix() {
        // 「对阵AI」裸词是周活动页签，绝不能当类别页
        assert_eq!(ai_classify(&ocr(&["对阵AI", "对阵玩家"])), AiScreen::None);
        assert_eq!(
            ai_classify(&ocr(&["对阵AI类别", "对阵玩家类别"])),
            AiScreen::CategorySelect
        );
    }

    #[test]
    fn category_select_by_top_title_and_brand() {
        let o = ocr_at(&[("联赛", 0.30, 0.08), ("eFootball", 0.10, 0.05)]);
        assert_eq!(ai_classify(&o), AiScreen::CategorySelect);
    }

    #[test]
    fn division_is_read_only_from_the_top_left() {
        // 左上角读得到
        assert_eq!(parse_division(&ocr_at(&[("组别8", 0.12, 0.10)])), Some(8));
        // 右栏「升级至组别7」(y≈0.29 / x≈0.83) 必须被位置过滤掉
        assert_eq!(parse_division(&ocr_at(&[("升级至组别7", 0.83, 0.29)])), None);
        // 组别分布列表里的徽章（y>0.3）同样不算
        assert_eq!(parse_division(&ocr_at(&[("组别3", 0.20, 0.45)])), None);
        // 越界（11）不猜
        assert_eq!(parse_division(&ocr_at(&[("组别11", 0.12, 0.10)])), None);
    }

    #[test]
    fn division_read_handles_traditional_chars() {
        // OCR 偶发繁体「組別」
        assert_eq!(parse_division(&ocr_at(&[("組別5", 0.12, 0.10)])), Some(5));
    }

    #[test]
    fn main_menu_navigation_queues_down_then_left_then_confirm() {
        let o = ocr_at(&[
            ("比赛", 0.20, 0.80),
            ("我的球队", 0.40, 0.80),
            ("合约", 0.60, 0.80),
        ]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        // 第一拍吐出第一个键（下），队列里还剩 下×4 + 左×6 + A
        assert_eq!(l.step(&c), StepOutcome::Act(ActionKind::Down));
        let mut downs = 1;
        let mut lefts = 0;
        let mut confirm = 0;
        for _ in 0..40 {
            match l.step(&c) {
                StepOutcome::Act(ActionKind::Down) => downs += 1,
                StepOutcome::Act(ActionKind::Left) => lefts += 1,
                StepOutcome::Act(ActionKind::Confirm) => {
                    confirm += 1;
                    break;
                }
                other => panic!("导航序列里出现了意料外的动作：{other:?}"),
            }
        }
        assert_eq!(downs, 5, "下×5 进底部卡行");
        assert_eq!(lefts, 6, "归位最左");
        assert_eq!(confirm, 1, "最后按 A");
    }

    #[test]
    fn hub_scan_prefers_the_ocr_slot() {
        // 磁贴行：活动 / eFootball联赛 / 我的联赛 —— 联赛在第 2 卡（offset 1）
        let o = ocr_at(&[
            ("活动", 0.20, 0.55),
            ("eFootball联赛", 0.50, 0.55),
            ("我的联赛", 0.80, 0.55),
        ]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        // 左×6 归位，然后右×1，最后 A
        let mut lefts = 0;
        let mut rights = 0;
        loop {
            match l.step(&c) {
                StepOutcome::Act(ActionKind::Left) => lefts += 1,
                StepOutcome::Act(ActionKind::Right) => rights += 1,
                StepOutcome::Act(ActionKind::Confirm) => break,
                other => panic!("扫格序列里出现了意料外的动作：{other:?}"),
            }
            assert!(lefts + rights < 20, "序列不该无限长");
        }
        assert_eq!(lefts, 6);
        assert_eq!(rights, 1, "OCR 定位在第 2 卡 → 右×1");
    }

    #[test]
    fn hub_scan_falls_back_to_the_fixed_start_slot() {
        // 磁贴行认得出两枚标题（≥2 枚 → 确实在比赛页），但都不是联赛目标
        // → OCR 定位失败，回退固定扫描起点 HUB_START_SLOT=2（右×2）
        let o = ocr_at(&[("活动", 0.20, 0.55), ("锦标赛", 0.50, 0.55)]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        let mut lefts = 0;
        let mut rights = 0;
        loop {
            match l.step(&c) {
                StepOutcome::Act(ActionKind::Left) => lefts += 1,
                StepOutcome::Act(ActionKind::Right) => rights += 1,
                StepOutcome::Act(ActionKind::Confirm) => break,
                other => panic!("扫格序列里出现了意料外的动作：{other:?}"),
            }
            assert!(lefts + rights < 20, "序列不该无限长");
        }
        assert_eq!(lefts, 6);
        assert_eq!(rights, HUB_START_SLOT, "读不全时回退固定起点");
    }

    #[test]
    fn other_board_pages_back_out_during_a_scan() {
        // 扫格途中按 A 进了「我的联赛」主页：它有「前往比赛」，但没有
        // 组别分布 / 比赛场次 / 当前积分 / 左上角「组别N」→ 不是本模块界面。
        let o = ocr(&["比赛记录", "本赛季", "前往比赛"]);
        assert_eq!(ai_classify(&o), AiScreen::None);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        l.hub_try = 1; // 正处于扫格状态
        assert_eq!(l.step(&c), StepOutcome::Act(ActionKind::Back));
        assert_eq!(l.hub_try, 2, "退回后下一轮换一格，不重复按同一格");
    }

    #[test]
    fn home_phase_clears_a_covering_popup_first() {
        // 组别主页上有「下一步」弹窗：先 A，绝不在弹窗上盲归位
        let o = ocr(&["组别分布", "前往比赛", "下一步"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        let _ = l.step(&c); // Flow → Home
        assert_eq!(l.step(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn home_phase_moves_back_to_the_go_match_card_blindly() {
        // 识别退化：这一页什么都认不出（al=None），仍要按盲归位配方开赛
        let o = ocr(&["組別9", "階段3"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let mut l = Ladder::new(LadderKind::Ai);
        l.set_al_phase(AlPhase::Home);
        // 左×4 + 上×6 + A
        let mut lefts = 0;
        let mut ups = 0;
        loop {
            match l.step(&c) {
                StepOutcome::Act(ActionKind::Left) => lefts += 1,
                StepOutcome::Act(ActionKind::Up) => ups += 1,
                StepOutcome::Act(ActionKind::Confirm) => break,
                other => panic!("盲归位里出现了意料外的动作：{other:?}"),
            }
            assert!(lefts + ups < 20, "序列不该无限长");
        }
        assert_eq!(lefts, 4);
        assert_eq!(ups, 6);
    }
}
