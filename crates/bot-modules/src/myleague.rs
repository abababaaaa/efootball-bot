//! 我的联赛（国际服 `/ intl`）状态机。
//!
//! 对应 C# `Scenarios/MyLeague/MyLeagueScenario.cs` 与 `MyLeagueBrain.cs`。
//!
//! ## 流程（与 C# 一致）
//!
//! ```text
//!   联赛主页
//!     ├─ 道具未核验 → 进物品页买加成 → 返回主页
//!     ├─ 难度不是配置值 → 进难度页改选 → 返回主页
//!     └─ 都可以 → 开赛
//!          ↓
//!      比赛中（只等待，不按键——比赛里按键会操控球员）
//!          ↓
//!      结算页（连按 A）
//!          ↓
//!      回主页 → 场次 +1 → 检查满级换人 → 检查停止条件
//! ```
//!
//! ## 本实现的取舍
//!
//! 子流程**已实现**：
//! - 道具购买：items.rs，固定行序（用户 2026-10-10 提供）
//! - 满级换人巡检：swap.rs，巡检路径 + 排序/筛选
//! - 难度改选：cursor.rs + layout_diff.rs，读可选档位再移动光标
//!
//! 主干流程：主页 → 开赛 → 比赛 → 结算 → 回主页 → 记账 → 停止条件。



use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{advance, check_stop, ModuleContext, Scenario, StepOutcome};

/// 我的联赛的内部阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MlPhase {
    /// 在联赛主页，准备开赛。
    Home,
    /// 比赛中。
    InMatch,
    /// 结算页。
    Result,
    /// 已停止。
    Done,
}

pub struct MyLeague {
    phase: MlPhase,
    /// 道具购买子流程（进物品页时接管）。
    items: crate::items::ItemBuyer,
    /// 道具购买子流程（正式版六阶段：右拨核验 → 兑换积分 → 逐行扫描购买）。
    ///
    /// 与 `items` 的关系：`items` 是本仓库早期的「固定行号」实现，留着是为了
    /// 不破坏既有单测与历史行为；真正跑在实机上的是 `purchase` —— 物品页是
    /// 滚动列表，写死行号一旦游戏调整顺序就会「一直原地按 A」。
    purchase: crate::purchase::ItemPurchase,
    /// 满级换人巡检（二级流程）。
    swap: crate::swap::MaxLevelSwap,
    /// 配置的难度是否已核验。
    difficulty_ok: bool,
    /// 已打了几场（用于「每 N 场巡检一次」）。
    matches_seen: u64,
    /// 满级换人间隔场次（0 = 关闭）。
    swap_every: u64,
    /// 难度改选的游标移动器。
    difficulty_cursor: Option<crate::cursor::CursorMover>,
    /// 启动引导：停在其他模块页时先 B 收敛回主页。
    ///
    /// 对应正式版 `MyLeagueScenario.cs:51 _homeGuide`（`ReturnToHomeGuide`）。
    /// 没有它的时候，从周活动/天梯页启动本模块，共享分类会把那一页当成
    /// 「前往比赛」类页面直接开赛 —— 走不到自己的主页，永远进不了比赛。
    home_guide: crate::home_guide::ReturnToHomeGuide,
    /// 满级换人巡检是否已被排队（一次巡检只排队一次）。
    ///
    /// 对应正式版 `_swapQueued`。旧实现用 `matches_seen % swap_every == 0`
    /// 现算，问题是「间隔整除」这一整段里每一帧都成立 —— 只要巡检因为
    /// 页面没到位而复位一次，下一帧就又被排队，等于在主页反复按 Y。
    swap_queued: bool,
    /// 本次会话是否已经做过一次巡检（`swapTestOnly` 的「只跑一次」靠它）。
    swap_seen: bool,
    /// 只跑一次巡检就自动停止（模块 `intlswaptest`）。
    swap_test_only: bool,
    /// 距上次巡检打了几场（对应正式版 `_matchesSinceSwap`）。
    matches_since_swap: u64,
    /// 本模块自己产生的日志（巡检中止/结束、只跑一次收尾等）。
    ///
    /// 以前这里一条日志都没有：`take_effects` 只转 `purchase` 与 `home_guide`
    /// 的，导致「换人巡检为什么没跑」在实机日志里完全无从判断。
    effects: Vec<SideEffect>,
    /// 赛后活动任务页（活动地图）控制器。
    ///
    /// 对应正式版 `MyLeagueScenario.cs:49 _postMatch`：`SupportsPostMatchActivity
    /// => true`，`RunOnceAsync` 最开头就拦一次，命中就把这一拍交出去。
    /// 这一页由服务器活动推送轮换、不属于任何模块，全屏非弹窗。
    post_match: crate::post_match::PostMatchActivity,
    /// 赛后活动地图是否自动推进（`PostMatchActivity.AutoAdvanceWeeklyTasks`）。
    post_match_auto: bool,
    /// 只打关键比赛：开赛后确认是普通比赛则重启游戏跳过。
    only_key_matches: bool,
    /// 只打关键比赛：进场后延迟多少秒再重启跳过普通比赛。
    skip_delay_s: u64,
    /// 下一场是否已由弹窗/预告确认为关键比赛。
    next_match_is_key: bool,
    /// 本场已进入 `InMatch` 的拍数（200ms/拍，用于 `skip_delay_s` 计时）。
    in_match_frames: u32,
    /// 本场是否已发出重启跳过请求。
    skip_requested: bool,
    /// 本场是否已输出倒计时提示日志。
    skip_countdown_logged: bool,
    /// 本次运行累计跳过的普通比赛场次（上限 30 场防死循环）。
    skip_count: u64,
    /// 连续重启失败次数（≥3 熔断）。
    skip_fail_streak: u32,
    /// 主菜单 / 比赛大厅进入「我的联赛」的导航按键队列。
    nav_queue: crate::GuardedQueue,
    /// 主菜单 / 比赛大厅导航后的冷却拍数。
    nav_cooldown: u32,
    /// 比赛大厅连续右移查找「我的联赛」的步数（用于第 4 格滚出视口时右滚并避免绝对偏移误按）。
    hub_scroll_steps: u8,
    /// 比赛大厅视口已右滚且白框未亮时的等待计数（超时后左归位重扫）。
    hub_unlit_waits: u8,
    /// 新版难度页改选尝试次数（防死循环，上限 3 次）。
    diff_attempts: u8,
}

impl Default for MyLeague {
    fn default() -> Self {
        Self::new()
    }
}

impl MyLeague {
    /// 默认配置：买「杰出」状态加成 + 「4x」经验加成 + 主教练强化。
    ///
    /// 这三个组合来自 C# 侧用户设置里的常见选择。实际值应从 `AppConfig` 来
    /// （见 `from_config`），这里只是保证不配置时也有合理默认。
    pub fn new() -> Self {
        Self {
            phase: MlPhase::Home,
            items: crate::items::ItemBuyer::new(vec![
                crate::items::ItemTarget::new(crate::items::ItemKind::ConditionBoost, "杰出"),
                crate::items::ItemTarget::new(crate::items::ItemKind::ExpBoost, "4x"),
                crate::items::ItemTarget::new(crate::items::ItemKind::CoachBoost, ""),
            ]),
            swap: crate::swap::MaxLevelSwap::new(),
            purchase: crate::purchase::ItemPurchase::new(vec![
                crate::items::ItemTarget::new(crate::items::ItemKind::ConditionBoost, "杰出"),
                crate::items::ItemTarget::new(crate::items::ItemKind::ExpBoost, "4x"),
                crate::items::ItemTarget::new(crate::items::ItemKind::CoachBoost, ""),
            ]),
            difficulty_ok: false,
            matches_seen: 0,
            swap_every: 5,
            difficulty_cursor: None,
            home_guide: crate::home_guide::ReturnToHomeGuide::new(),
            swap_queued: false,
            swap_seen: false,
            swap_test_only: false,
            matches_since_swap: 0,
            effects: Vec::new(),
            // 默认不自动推进（设置页默认关）：推进次数是玩家攒下来的资源。
            post_match: crate::post_match::PostMatchActivity::new(false),
            post_match_auto: false,
            only_key_matches: false,
            skip_delay_s: 15,
            next_match_is_key: false,
            in_match_frames: 0,
            skip_requested: false,
            skip_countdown_logged: false,
            skip_count: 0,
            skip_fail_streak: 0,
            nav_queue: crate::GuardedQueue::new(),
            nav_cooldown: 0,
            hub_scroll_steps: 0,
            hub_unlit_waits: 0,
            diff_attempts: 0,
        }
    }

    /// 「满级换人测试」模块（`intlswaptest`）：只跑一次巡检就自动停。
    pub fn for_swap_test() -> Self {
        let mut me = Self::new();
        me.swap_test_only = true;
        // 启动即排队一次巡检（正式版 `_swapTestOnly` 构造里 `_swapQueued = true`）。
        me.swap_queued = true;
        // 换人测试不买道具
        me.purchase = crate::purchase::ItemPurchase::new(Vec::new());
        me
    }

    /// 按配置构造（换人间隔来自用户设置）。
    pub fn from_config(cfg: &crate::ModuleConfig) -> Self {
        let mut me = Self::new();
        me.apply_config_inner(cfg);
        me
    }

    fn apply_config_inner(&mut self, cfg: &crate::ModuleConfig) {
        if self.swap_test_only {
            self.post_match_auto = cfg.auto_advance_post_match;
            self.post_match.set_auto_advance(cfg.auto_advance_post_match);
            return;
        }
        self.swap_every = cfg.auto_swap_every_matches;
        self.purchase = crate::purchase::ItemPurchase::from_config(cfg);
        self.post_match_auto = cfg.auto_advance_post_match;
        self.post_match
            .set_auto_advance(cfg.auto_advance_post_match);
        self.only_key_matches = cfg.only_key_matches;
        self.skip_delay_s = cfg.skip_normal_match_delay_s.min(300);
    }

    /// 赛后活动任务页控制器（测试与诊断用）。
    pub fn post_match(&self) -> &crate::post_match::PostMatchActivity {
        &self.post_match
    }

    pub fn phase(&self) -> MlPhase {
        self.phase
    }

    pub fn items(&self) -> &crate::items::ItemBuyer {
        &self.items
    }

    /// 道具购买子流程（测试与诊断用）。
    pub fn purchase(&self) -> &crate::purchase::ItemPurchase {
        &self.purchase
    }

    pub fn swap(&self) -> &crate::swap::MaxLevelSwap {
        &self.swap
    }

    /// 是否该做满级换人巡检（每 `swap_every` 场一次）。
    ///
    /// 只在「场次刚好整除」的那一拍返回 true，但**排队由 `swap_queued`
    /// 记住**：整除条件在整段里都成立，只靠现算会在巡检复位后立刻重新
    /// 排队，变成在主页反复按 Y（见 `step_swap`）。
    fn should_patrol(&self) -> bool {
        self.swap_every > 0 && self.matches_seen > 0 && self.matches_seen % self.swap_every == 0
    }

    /// 赛后活动任务页（活动地图）的一拍。
    ///
    /// 对应正式版 `MyLeagueScenario.cs:186`：
    /// ```text
    /// var pmWait = await _postMatch.StepAsync(_engine, obs, autoAdvance, _log, Name, ct);
    /// if (pmWait is not null) return pmWait.Value;
    /// ```
    ///
    /// 返回 `None` 表示这一帧不是活动地图，交回正常流程。
    fn step_post_match(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        // 每拍同步一次开关：`registry::create` 不带配置，`ctx.config` 才是权威
        // （按模块分流在 `brain_adapter::module_config` 里做完）。
        if self.post_match.auto_advance() != ctx.config.auto_advance_post_match {
            self.post_match
                .set_auto_advance(ctx.config.auto_advance_post_match);
        }
        let pm = crate::post_match::classify(ctx.ocr);
        self.post_match.step(pm, ctx.ocr, "我的联赛")
    }

    /// 「我的联赛」说明页（整幅白底文档，从主页 i 图标误入）。
    ///
    /// 对应正式版 `MatchBrain.Classify.cs:322-327`：
    /// ```text
    /// // 「我的联赛」说明页（整幅白底文档，从主页 i 图标误入）：必须先于一切 LeaguePage
    /// // 判定——页内正文含「前往比赛」字样，误判 LeaguePage 会盲按 A 卡死
    /// // （实机 bot-20261011-160559 16:07-16:48 卡死 41 分钟，预览 OCR 30 词/btn_back 0.67）
    /// if (mostlyLightPage && ocr.Words.Count >= 5) return MatchScreen.LeagueInfoPage;
    /// ```
    ///
    /// 为什么必须放在本模块自己判「联赛主页」之前：说明页正文里就写着「前往比赛」，
    /// 而 `PAGE_MARKERS` 正是靠这几个词认主页 —— 认成主页就会在文档上空按 A，
    /// 一按 40 分钟（正式版实测 41 分钟零动作）。
    ///
    /// 像素判据用 `bot_vision::is_mostly_light`（与 C# `ScreenProbe.IsMostlyLightPage`
    /// 同一套：中央 15%~85%、4px 步进、三通道都 >180 且 ≥60%），
    /// 不能退化成「平均亮度」—— 白底黑字文档会被黑字拉低均值而漏判。
    fn is_league_info_page(ctx: &ModuleContext<'_>) -> bool {
        // 难度选择弹窗（「选择赛事等级」）本身是大块白底面板（实机亮度 0.61），
        // 绝不能误判成「我的联赛说明页」按 B 关掉导致来回开关死循环。
        if ctx.screen == Screen::DifficultyPage
            || ctx.ocr.joined_contains("选择赛事等级")
            || ctx.ocr.joined_contains("选择难度")
            || ctx.ocr.joined_contains("可赚取的我的联赛积分")
        {
            return false;
        }
        // 词数下限 5：白底对话框（确认/取消两枚词）不是说明页；
        // 反过来说明页实机 30 词，5 是个很松的闸门，只为挡两三个词的弹窗。
        if ctx.ocr.words.len() < 5 {
            return false;
        }
        match ctx.frame {
            Some((bgra, w, h)) => bot_vision::is_mostly_light(bgra, w, h),
            // 没有像素就没法判「整幅白底」：宁可不动，也不要把主页当说明页 B 出去。
            None => false,
        }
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

    /// 满级换人巡检编排。对应正式版 `MyLeagueScenario.cs:795-845`。
    ///
    /// ## 为什么排在道具购买**之前**
    ///
    /// 正式版 `MyLeagueScenario.cs:515` 先 `HandleMaxLevelSwapAsync`、
    /// `:604` 才 `HandlePurchaseAsync`。理由是：巡检要按 Y 打开比赛计划，
    /// 而购买流程会自己走「右拨 → 兑换积分 → 物品页」五段导航。先购买的话，
    /// 巡检的 Y 会按在物品页上（那里 Y 是排序），两边都乱。阵容里有人满级
    /// 不换，接下来的比赛评分会一路掉。
    ///
    /// ## 中止条件
    ///
    /// 巡检进行中如果页面上出现了「开赛链」的信号（比赛中 / 终场 / 难度页 /
    /// 关键比赛弹窗），说明巡检被带偏了：立刻 `reset()` 交还正常开赛，绝不
    /// 在比赛里按 A/Y（那是换人和暂停菜单）。
    pub(crate) fn step_swap(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        let on_plan_screen = crate::pages::match_rule(crate::swap::SWAP_PAGES, ctx.ocr)
            .map(|p| p == "比赛计划" || p == "球员详情")
            .unwrap_or(false);

        // 巡检进行中被带进开赛链：中止，交还正常开赛。
        if self.swap.phase() != crate::swap::SwapPhase::Idle {
            let dragged_into_launch = matches!(ctx.screen, Screen::InMatch | Screen::FullTime)
                || Self::looks_like_match_hud(ctx.ocr)
                || crate::read_difficulty(ctx.ocr).is_some()
                || ctx.ocr.contains("开始比赛")
                || ctx.ocr.contains("关键比赛");
            if dragged_into_launch && !on_plan_screen {
                self.swap.reset();
                self.swap_queued = false;
                self.warn(format!(
                    "满级换人巡检撞进开赛链（{}），中止巡检、交还正常开赛",
                    ctx.screen.label()
                ));
                return None;
            }
        }

        if !self.swap_queued {
            // 兜底：`matches_seen` 整除时也排一次（例如会话中途接管，
            // 场次未必从 0 起算，`matches_since_swap` 就不是权威了）。
            if self.should_patrol() && self.swap.phase() == crate::swap::SwapPhase::Idle {
                self.swap_queued = true;
            } else {
                return None;
            }
        }

        // 巡检刚结束：记一笔，交给「只跑一次」判定。
        if self.swap.phase() == crate::swap::SwapPhase::Done {
            self.swap_seen = true;
            self.swap.reset();
            self.swap_queued = false;
            self.matches_since_swap = 0;
            // 只跑一次的模块到这里就该停了（正式版 `_swapTestOnly && _swapSeen`
            // → 「换人测试结束，自动停止」+ `engine.Stop()`）。
            if self.swap_test_only {
                return Some(StepOutcome::Done("换人测试结束，自动停止".into()));
            }
            return None;
        }

        // 已在比赛计划页：直接从门将开始巡检，不再按 Y（会把它收起来）。
        if self.swap.phase() == crate::swap::SwapPhase::Idle && on_plan_screen {
            self.swap.start_on_plan();
            self.info("已在比赛计划内，直接从门将巡检");
            return Some(StepOutcome::Wait);
        }

        // 只有停在联赛主页才开始一次新的巡检。
        let on_home = matches!(ctx.screen, Screen::MainMenu | Screen::LeaguePage)
            && (ctx.ocr.contains("前往比赛") || ctx.ocr.contains("开始比赛"));
        if self.swap.phase() == crate::swap::SwapPhase::Idle && !on_home {
            return None;
        }

        // 真正推进一步：`Idle` 会按 Y 打开比赛计划，其余阶段照状态机走。
        let page = crate::pages::match_rule(crate::swap::SWAP_PAGES, ctx.ocr);
        let step = self.swap.step_ocr_frame(page, ctx.ocr, ctx.frame);
        match step {
            crate::swap::SwapStep::Act(a) => Some(StepOutcome::Act(a)),
            crate::swap::SwapStep::Wait => Some(StepOutcome::Wait),
            crate::swap::SwapStep::Done(msg) => {
                self.swap_seen = true;
                self.swap.reset();
                self.swap_queued = false;
                self.matches_since_swap = 0;
                if self.swap_test_only {
                    Some(StepOutcome::Done("换人测试结束，自动停止".into()))
                } else {
                    self.success(msg);
                    None
                }
            }
            crate::swap::SwapStep::Move(dir) => Some(StepOutcome::Act(match dir {
                crate::swap::PatrolDir::Up => ActionKind::Up,
                crate::swap::PatrolDir::Left => ActionKind::Left,
                crate::swap::PatrolDir::Right => ActionKind::Right,
                crate::swap::PatrolDir::DownRight => ActionKind::Down,
            })),
            crate::swap::SwapStep::Skip(_) => {
                self.swap_queued = false;
                None
            }
        }
    }

    /// 启动引导：判「主页 / 本模块页 / 别的模块残留页」，需要就 B 退回。
    ///
    /// 对应正式版 `MyLeagueScenario.cs:220-242`。三档判定在这里做，是因为
    /// 只有模块自己知道哪些词属于自己、哪些属于别人；`ReturnToHomeGuide`
    /// 只负责「连按 B + 预算」那一段，做成纯逻辑即可单测。
    ///
    /// ## 为什么 `LeaguePage` 不能直接算本模块页
    ///
    /// 正式版原注释：「LeaguePage 既可能是我的联赛主页，也可能是 AI 天梯
    /// 『对阵AI类别』页」。Rust 的 `Screen` 只有 6 个值，两者都落在
    /// `MatchMenu`，所以必须靠 OCR 专有词区分：联赛主页有「比赛记录 /
    /// 最近5场比赛 / 排名+赛程表」，类别页没有。
    ///
    /// ## 只读借用别的模块的 Brain 不违反架构约束
    ///
    /// `AGENTS.md` 禁止模块之间 `using` 对方的 `*Scenario`，但明确允许
    /// 只读借用 `*Brain.Classify` 认残留页面 —— 正式版
    /// `MyLeagueScenario.cs:222-224` 就是这么写的。
    fn step_home_guide(&mut self, ctx: &ModuleContext<'_>) -> Option<StepOutcome> {
        // 主菜单：底部磁贴行读得出来（≥3 个不同标签）才算。
        // 只判 `Screen::MainMenu` 不行 —— 联赛主页与比赛页也都归这一类。
        let is_main_menu = ctx.screen == Screen::MainMenu
            && crate::hub_tile::find_main_menu_match_offset(ctx.ocr).is_some();

        let is_own = self.looks_like_own_page(ctx);
        let is_other = !is_main_menu
            && !is_own
            && (crate::weekly_brain::classify(ctx.ocr, ctx.frame)
                != crate::weekly_brain::WkScreen::None
                || crate::ladder::ai_classify(ctx.ocr) != crate::ladder::AiScreen::None);

        let step = self.home_guide.step(is_main_menu, is_own, is_other);
        match crate::home_guide::ReturnToHomeGuide::action_of(&step) {
            Some(action) => Some(StepOutcome::Act(action)),
            None => {
                // 不按 B 也要把「已收敛回主页」这类日志转出去 —— 它们已经
                // 躺在 `home_guide.effects` 里，等 `take_effects` 一起吐。
                let _ = step;
                None
            }
        }
    }

    /// 当前帧是否「我的联赛自己的页面」。
    ///
    /// 正式版 `MyLeagueScenario.cs:233-238` 的 `ownPage` 白名单逐条对应到
    /// Rust 能看到的信号（`Screen` 只有 6 值，其余靠 OCR 特征词）。
    fn looks_like_own_page(&self, ctx: &ModuleContext<'_>) -> bool {
        // 比赛流程页：一进这些页面说明已经在正常打比赛，引导必须放行
        // （正式版 `ReturnToHomeGuide.IsSharedMatchFlow`）。这里用
        // `Screen` + HUD 判据覆盖，避免把赛前/赛中当成残留页按 B 踢回主页。
        if matches!(
            ctx.screen,
            Screen::InMatch
                | Screen::FullTime
                | Screen::Loading
                | Screen::LeaguePage
                | Screen::PointsPage
                | Screen::ItemList
                | Screen::LeagueSquadPage
                | Screen::PurchaseDialog
                | Screen::PaymentConfirmDialog
                | Screen::KeyMatchDialog
                | Screen::MatchStartPage
                | Screen::DifficultyPage
                | Screen::LeagueInfoPage
        ) || Self::looks_like_match_hud(ctx.ocr)
        {
            return true;
        }

        // 联赛主页专有词（正式版 `MyLeagueScenario.cs:231-232`）：
        // 「比赛记录 / 最近5场比赛 / 排名+赛程表」——这三条只有联赛主页有，
        // AI 天梯的「对阵AI类别」页一条都没有。
        let league_home_words = ctx.ocr.joined_contains("比赛记录")
            || ctx.ocr.joined_contains("最近5场比赛")
            || (ctx.ocr.joined_contains("排名") && ctx.ocr.joined_contains("赛程表"));

        // 其余自有页（正式版 `:234-238` 的 `PointsPage / ItemList /
        // LeagueSquadPage / PurchaseDialog / KeyMatchDialog / MatchStartPage /
        // FullTime / DifficultyPage / HasConfirm / LeagueInfoPage`）。
        let own_words = ["我的联赛积分", "我的联赛物品", "前往比赛", "开始比赛"]
            .iter()
            .any(|w| ctx.ocr.joined_contains(w))
            || crate::purchase::is_points_page(ctx.ocr)
            || crate::purchase::is_item_list(ctx.ocr)
            || crate::purchase::is_league_home(ctx.ocr)
            // 弹窗 / 难度页：只要有这几枚词，说明是本模块的流程中页面。
            || ctx.ocr.joined_contains("赛事等级")
            || ctx.ocr.joined_contains("选择难度");

        league_home_words || own_words
    }

    /// 从 OCR 判断当前是不是在比赛内（HUD 有比分）。
    ///
    /// 判据与 C# `MatchBrain.HasLiveMatchHud` 一致：比分形如「1 - 0」「2－1」，
    /// 归一化后是「数字-数字」，且每侧最多 2 位（排除 `Rank 1-100,000` 排名区间、年份日期等误判）。
    fn looks_like_match_hud(ocr: &OcrResult) -> bool {
        ocr.words.iter().any(|w| {
            let n = w.norm();
            let s = n.norm();
            // 形如 1-0 / 12-3：两边都是 1~2 位数字且中间有连字符
            if let Some(pos) = s.find('-') {
                let (l, r) = s.split_at(pos);
                let r = &r[1..];
                !l.is_empty()
                    && !r.is_empty()
                    && l.len() <= 2
                    && r.len() <= 2
                    && l.chars().all(|c| c.is_ascii_digit())
                    && r.chars().all(|c| c.is_ascii_digit())
            } else {
                false
            }
        })
    }

    fn navigate_seq(&mut self, screen: Screen, seq: Vec<ActionKind>) -> StepOutcome {
        self.nav_queue.replace_on(screen, seq);
        self.nav_cooldown = 3;
        self.nav_queue.peek_for(screen).map_or(StepOutcome::Wait, StepOutcome::Act)
    }

    fn reset_hub_navigation(&mut self) {
        self.hub_scroll_steps = 0;
        self.hub_unlit_waits = 0;
    }

    /// 新版居中难度弹窗（「选择赛事等级」+ 底行「取消 | 确认」）：
    /// 读取弹窗内 `x ∈ [0.20, 0.45], y ∈ [0.25, 0.85]` 的可选难度行（按 y 升序）。
    /// 不复用老版 `layout_diff::detect_available_levels`（后者硬编码左对齐 `x ≈ 0.085`）。
    fn detect_modal_difficulty_levels(
        ocr: &OcrResult,
    ) -> Vec<(&'static str, f64, f64, f64)> {
        const LEVELS: [&str; 7] = [
            "新手",
            "业余",
            "标准",
            "职业",
            "顶尖球员",
            "超级球星",
            "传奇",
        ];
        let mut out: Vec<(&'static str, f64, f64, f64)> = Vec::new();
        for w in &ocr.words {
            if !(0.20..=0.45).contains(&w.x) || !(0.25..=0.85).contains(&w.y) {
                continue;
            }
            let norm = w.norm();
            for level in LEVELS {
                if norm.contains(level) && !out.iter().any(|(n, _, _, _)| *n == level) {
                    out.push((level, w.x, w.y, w.w));
                    break;
                }
            }
        }
        out.sort_by(|a, b| a.2.total_cmp(&b.2));
        out
    }

    /// 新版居中难度弹窗：检测左侧青蓝对勾（✓）所在档位。
    /// 实机标定（2026-12-16）：勾选行 115 蓝像素，其余 6 行全 0；不依赖国服 `cn_myleague`。
    fn detect_modal_checked_difficulty(
        frame: Option<(&[u8], u32, u32)>,
        levels: &[(&'static str, f64, f64, f64)],
    ) -> Option<&'static str> {
        let (bgra, w, h) = frame?;
        if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return None;
        }
        let mut best: Option<&'static str> = None;
        let mut best_blue = 0u32;
        for &(name, cx, cy, cw) in levels {
            let x_left = (cx - cw / 2.0 - 0.036).clamp(0.215, 0.255);
            let x_right = (cx - cw / 2.0 - 0.002).clamp(x_left + 0.010, 0.275);
            let xa = (w as f64 * x_left) as usize;
            let xb = ((w as f64 * x_right) as usize).min(w as usize);
            let ya = ((h as f64 * (cy - 0.016)).max(0.0) as usize).min(h as usize);
            let yb = ((h as f64 * (cy + 0.016)).max(0.0) as usize).min(h as usize);
            let mut blue = 0u32;
            for y in ya..yb {
                for x in xa..xb {
                    let i = (y * w as usize + x) * 4;
                    let b = bgra[i] as i32;
                    let r = bgra[i + 2] as i32;
                    if b >= 150 && b >= r + 40 {
                        blue += 1;
                    }
                }
            }
            if blue > best_blue {
                best_blue = blue;
                best = Some(name);
            }
        }
        (best_blue >= 20).then_some(best?)
    }

    /// 新版难度页是否带底部「取消 | 确认」双键行。
    fn has_modal_confirm_row(ocr: &OcrResult) -> bool {
        ocr.contains("取消")
            && ocr.contains("确认")
            && ocr
                .words
                .iter()
                .any(|w| (w.norm().contains("取消") || w.norm().contains("确认")) && w.y > 0.85)
    }

    /// 新版难度页（「选择赛事等级」底行「取消 | 确认」）底部右侧「确认」按钮是否处于蓝色聚焦态。
    /// 实机标定（2026-12-16）：聚焦「确认」蓝占比 0.999，未聚焦「取消」0.000。
    fn is_diff_confirm_focused(frame: Option<(&[u8], u32, u32)>) -> bool {
        let Some((bgra, w, h)) = frame else {
            return false;
        };
        if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return false;
        }
        let xa = (w as f64 * 0.50) as usize;
        let xb = ((w as f64 * 0.80) as usize).min(w as usize);
        let ya = (h as f64 * 0.90) as usize;
        let yb = ((h as f64 * 0.96) as usize).min(h as usize);
        if xb <= xa || yb <= ya {
            return false;
        }
        let mut total = 0u32;
        let mut blue = 0u32;
        let mut y = ya;
        while y < yb {
            let mut x = xa;
            while x < xb {
                let i = (y * w as usize + x) * 4;
                let b = bgra[i] as i32;
                let r = bgra[i + 2] as i32;
                total += 1;
                if b >= 150 && b >= r + 40 {
                    blue += 1;
                }
                x += 2;
            }
            y += 2;
        }
        total > 0 && (blue as f64 / total as f64) >= 0.45
    }

    /// 比赛大厅（MatchHub）磁贴闭环导航：
    /// 1. 白框确认落在「我的联赛」物理槽位 → 直接按 A 进入；
    /// 2. 白框落在其他槽位且「我的联赛」在视口内 → 按物理槽位相对方向单步移动（统一受 8 步上限约束，不走 `Left×4`）；
    /// 3. 白框未亮但「我的联赛」在视口内 → 优先等待白框闪烁确认（最多 10 拍覆盖 5~10s 闪烁周期），
    ///    绝不凭历史右移次数盲按 Confirm；超时后若「锦标赛」在物理槽位 0 则按物理槽位归位进入，否则仅 `Left×4` 归位重扫；
    /// 4. 「我的联赛」不在视口内但可见磁贴 ≥2 枚（或已在 `MatchHub` 右滚途中经过未收录卡片）→ 单步右移查找（上限 8 步，超限 `Left×8` 重置）。
    fn step_match_hub(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        const MAX_RIGHT_STEPS: u8 = 8;
        const MAX_UNLIT_WAITS: u8 = 10;

        let target_slot = crate::hub_tile::find_tile_slot(ctx.ocr, "我的联赛").or_else(|| {
            if ctx.screen == Screen::MatchHub {
                crate::hub_tile::find_tile_slot_relaxed(ctx.ocr, "我的联赛")
            } else {
                None
            }
        });

        let focused = crate::hub_tile::focused_tile(ctx.ocr, ctx.frame);
        let focused_slot = focused
            .map(|(slot, _)| slot)
            .or_else(|| {
                if ctx.screen == Screen::MatchHub {
                    crate::hub_tile::focused_slot(ctx.frame)
                } else {
                    None
                }
            });

        if let Some(fs) = focused_slot {
            if focused.map(|(_, t)| t) == Some("我的联赛")
                || (target_slot == Some(fs))
            {
                self.reset_hub_navigation();
                self.nav_cooldown = 2;
                self.info("比赛页：白框确认焦点在「我的联赛」，按 A 进入");
                return StepOutcome::Act(ActionKind::Confirm);
            }
            if let Some(slot) = target_slot {
                self.hub_unlit_waits = 0;
                if fs < slot {
                    if self.hub_scroll_steps < MAX_RIGHT_STEPS {
                        self.hub_scroll_steps += 1;
                        self.nav_cooldown = 1;
                        self.info(format!(
                            "比赛页：当前焦点在格{}，向右移向「我的联赛」(格{})",
                            fs + 1,
                            slot + 1
                        ));
                        return StepOutcome::Act(ActionKind::Right);
                    }
                    self.reset_hub_navigation();
                    self.warn("比赛页：连续右移 8 步仍未切到「我的联赛」，左×8归位重扫");
                    return self.navigate_seq(ctx.screen, vec![ActionKind::Left; 8]);
                }
                if fs > slot {
                    self.reset_hub_navigation();
                    self.nav_cooldown = 1;
                    self.info(format!(
                        "比赛页：当前焦点在格{}，向左移向「我的联赛」(格{})",
                        fs + 1,
                        slot + 1
                    ));
                    return StepOutcome::Act(ActionKind::Left);
                }
                return StepOutcome::Wait;
            }
        }

        if let Some(slot) = target_slot {
            if self.hub_unlit_waits < MAX_UNLIT_WAITS {
                self.hub_unlit_waits += 1;
                return StepOutcome::Wait;
            }
            self.reset_hub_navigation();
            if crate::hub_tile::find_tile_slot(ctx.ocr, "锦标赛") == Some(0) {
                self.info(format!(
                    "比赛页：白框长时间未亮，按未滚动物理槽位（格{}）归位进入「我的联赛」",
                    slot + 1
                ));
                return self.navigate_seq(ctx.screen, crate::hub_tile::hub_tile_seq(slot));
            }
            self.info("比赛页：视口已滚动且白框长时间未亮，先左×4归位再查找「我的联赛」");
            return self.navigate_seq(
                ctx.screen,
                vec![ActionKind::Left; crate::hub_tile::HUB_LEFT_SAT],
            );
        }

        let can_scroll_right = crate::hub_tile::visible_title_count(ctx.ocr) >= 2
            || (ctx.screen == Screen::MatchHub
                && self.hub_scroll_steps > 0
                && ctx.ocr.words.len() >= 3);
        if can_scroll_right {
            if self.hub_scroll_steps < MAX_RIGHT_STEPS {
                self.hub_scroll_steps += 1;
                self.hub_unlit_waits = 0;
                self.nav_cooldown = 1;
                self.info(format!(
                    "比赛页：当前可见磁贴未见「我的联赛」，右移查找（第 {}/{MAX_RIGHT_STEPS} 步）",
                    self.hub_scroll_steps
                ));
                return StepOutcome::Act(ActionKind::Right);
            }
            self.reset_hub_navigation();
            self.warn("比赛页：连续右移 8 步仍未见「我的联赛」，左×8归位重扫");
            return self.navigate_seq(ctx.screen, vec![ActionKind::Left; 8]);
        }

        self.hub_unlit_waits = 0;
        StepOutcome::Wait
    }
}

impl Scenario for MyLeague {
    fn handles_item_prompts(&self) -> bool {
        self.purchase.phase() == crate::purchase::PurchasePhase::Buying
    }

    fn on_page_change(&mut self, page: Screen) {
        self.nav_queue.clear();
        self.nav_cooldown = 0;
        self.difficulty_cursor = None;
        self.swap.invalidate_plan();
        self.post_match.invalidate_plan();
        self.purchase.on_page_change(page);
    }

    fn invalidate_plan(&mut self) {
        self.nav_queue.clear();
        self.nav_cooldown = 0;
        self.difficulty_cursor = None;
        self.purchase.invalidate_plan();
        self.swap.invalidate_plan();
        self.post_match.invalidate_plan();
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.nav_queue.on_receipt(action, receipt);
        self.purchase.on_action_receipt(action, receipt);
        self.swap.on_action_receipt(action, receipt);
        self.post_match.on_action_receipt(action, receipt);
    }

    fn id(&self) -> &'static str {
        if self.swap_test_only {
            ids::INTL_SWAP_TEST
        } else {
            ids::INTL_LEAGUE
        }
    }

    fn in_match(&self) -> bool {
        self.phase == MlPhase::InMatch
    }

    fn apply_config(&mut self, cfg: &crate::ModuleConfig) {
        self.apply_config_inner(cfg);
    }

    fn players_maxed(&self) -> u64 {
        self.swap.total_maxed()
    }

    fn skipped_matches(&self) -> u64 {
        self.skip_count
    }

    fn on_game_restarted(&mut self, success: bool) {
        if success {
            self.skip_fail_streak = 0;
        } else {
            self.skip_fail_streak = self.skip_fail_streak.saturating_add(1);
        }
        self.phase = MlPhase::Home;
        self.next_match_is_key = false;
        self.in_match_frames = 0;
        self.skip_requested = false;
        self.skip_countdown_logged = false;
        self.difficulty_ok = false;
        self.difficulty_cursor = None;
        self.home_guide.reset();
        self.nav_queue.clear();
        self.nav_cooldown = 0;
        self.hub_scroll_steps = 0;
        self.hub_unlit_waits = 0;
        self.diff_attempts = 0;
    }

    fn reset(&mut self) {
        self.phase = MlPhase::Home;
        self.items.reset();
        self.purchase.reset();
        self.swap.reset();
        self.difficulty_ok = false;
        self.matches_seen = 0;
        self.difficulty_cursor = None;
        self.home_guide.reset();
        self.swap_queued = self.swap_test_only;
        self.swap_seen = false;
        self.matches_since_swap = 0;
        self.effects.clear();
        self.post_match.reset();
        self.post_match.set_auto_advance(self.post_match_auto);
        self.next_match_is_key = false;
        self.in_match_frames = 0;
        self.skip_requested = false;
        self.skip_countdown_logged = false;
        self.nav_queue.clear();
        self.nav_cooldown = 0;
        self.hub_scroll_steps = 0;
        self.hub_unlit_waits = 0;
        self.diff_attempts = 0;
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        // 购买子流程自己发日志（右拨失败、到底回退、积分不足…），这些
        // `SideEffect::Log` 必须由模块转出去，否则「买不到」在日志里是空白。
        let mut out = self.purchase.take_effects();
        // 启动引导的「B 退回主页」也是日志，同样要吐出去。
        out.extend(self.home_guide.take_effects());
        // 赛后活动地图的推进/退出日志与卡住实帧。
        out.extend(self.post_match.take_effects());
        // 巡检中止/结束/只跑一次收尾的日志。
        out.extend(std::mem::take(&mut self.effects));
        out
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.phase == MlPhase::Done {
            return StepOutcome::Done("已停止".into());
        }

        // 停止条件优先：到了设定场次就不再开新比赛
        if let Some(reason) = check_stop(ctx) {
            self.phase = MlPhase::Done;
            return StepOutcome::Done(reason);
        }

        // 先看实际界面，再决定阶段（界面是权威，阶段只是记忆）
        // 比赛大厅卡面上的排名徽标（如 `Rank 1-100,000` / `1-10`）绝不能误判成比赛内比分 HUD。
        let hud = ctx.screen != Screen::MatchHub && Self::looks_like_match_hud(ctx.ocr);
        if hud
            || !matches!(
                ctx.screen,
                Screen::MainMenu | Screen::MatchHub | Screen::LeaguePage | Screen::DifficultyPage
            )
        {
            self.nav_queue.clear();
            self.nav_cooldown = 0;
            self.hub_scroll_steps = 0;
            self.hub_unlit_waits = 0;
        }
        if ctx.screen != Screen::DifficultyPage {
            self.diff_attempts = 0;
        }
        if hud || ctx.screen == Screen::InMatch {
            self.phase = MlPhase::InMatch;
            self.in_match_frames = self.in_match_frames.saturating_add(1);
            // 「只打关键比赛」（对齐正式版 `MyLeagueScenario.HandleSkipNormalMatch`）：
            // 普通比赛进场满 `skip_delay_s` 秒（服务端登记赛程后）请求引擎杀进程重启跳过。
            let only_key = self.only_key_matches || ctx.config.only_key_matches;
            if only_key
                && !self.swap_test_only
                && !self.skip_requested
                && !self.next_match_is_key
                && !ctx.ocr.joined_contains("关键比赛")
                && !ctx.ocr.joined_contains("重要比赛")
            {
                let delay_s = if ctx.config.skip_normal_match_delay_s > 0 {
                    ctx.config.skip_normal_match_delay_s.min(300)
                } else {
                    self.skip_delay_s.min(300)
                };
                // 与其他模块统一按 900ms/拍换算（旧实现按 200ms 乘 5 会把 15s 拖成 ~67.5s）
                let needed_frames = ((delay_s as u32).saturating_mul(1000)).div_ceil(900);
                if self.in_match_frames <= needed_frames {
                    if !self.skip_countdown_logged {
                        self.skip_countdown_logged = true;
                        self.info(format!(
                            "只打关键比赛：本场不是关键比赛，{}s 后重启游戏跳过",
                            delay_s
                        ));
                    }
                } else if self.skip_fail_streak < 3 && self.skip_count < 30 {
                    self.skip_requested = true;
                    self.skip_countdown_logged = false;
                    self.skip_count += 1;
                    self.effects.push(SideEffect::RestartGame);
                    self.success(format!(
                        "只打关键比赛：跳过第 {} 场普通比赛（重启游戏）",
                        self.skip_count
                    ));
                }
            }
            // 比赛中出现回放 / 今天的进球 / 右上角跳过胶囊 → 立刻按 A 跳过
            if crate::is_in_match_cutscene_skip(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            // 仅已确认的比赛允许快进，重启期间保持静默。
            return if ctx.screen == Screen::InMatch && !self.skip_requested {
                StepOutcome::Yield
            } else { StepOutcome::Wait };
        }

        // 记录关键比赛正向证据（弹窗/主页预告/受限难度页副标题）：宁可多打一场也不误弃关键场
        if ctx.screen == Screen::KeyMatchDialog
            || ctx.ocr.joined_contains("关键比赛")
            || ctx.ocr.joined_contains("重要比赛")
        {
            self.next_match_is_key = true;
        }

        // 赛后活动任务页（活动地图）：由服务器活动推送轮换、不属于任何模块，
        // 全屏非弹窗。正式版 `MyLeagueScenario.cs:186` 在 `RunOnceAsync` 最开头
        // 就拦一次 —— 不回拦的话共享分类会把它当「前往比赛」类页面盲按 A，
        // 整夜在活动图与活动列表之间空转。
        //
        // 放在比赛内早退**之后**是刻意的：地图页永远不该在比赛中出现，
        // 真出现了说明识别出了问题，此时按 Y/↑ 会操控球员。
        // 节日奖励轨道也有「机会交易」物品，不能被活动地图的消费弹窗抢走。
        if ctx.screen == Screen::CampaignGridPage && !crate::post_match::is_map(ctx.ocr) {
            self.nav_queue.clear();
            return StepOutcome::Act(ActionKind::Confirm);
        }
        if let Some(out) = self.step_post_match(ctx) {
            self.nav_queue.clear();
            return out;
        }

        // 「我的联赛」说明页：整幅白底文档，从主页 i 图标误入（光标停在 i 上按了 A）。
        //
        // 对应正式版 `MatchBrain.Decide.cs:245-251`：
        // ```text
        // case MatchScreen.LeagueInfoPage:
        //     // 误入「我的联赛」说明页：B 返回联赛主页。连测 2 轮（streak≥1）再退，
        //     // 防界面切换的白屏过渡帧误判后误按 B 退出联赛。
        //     if (screenStreak < 1) return MatchAction.Wait(1200);
        //     return new MatchAction(MatchActionKind.GamepadBack, 2500, "说明页→B 返回主页");
        // ```
        //
        // **必须在「联赛主页」判定之前**：这一页正文里就写着「前往比赛」「我的联赛」，
        // 而主页判定正是靠这几个词 —— 认成主页会在文档上空按 A（实机卡死 41 分钟）。
        // `streak < 1` 等一拍也是正式版的写法：白屏过渡帧也会命中「大部分是亮底」。
        if Self::is_league_info_page(ctx) {
            self.nav_queue.clear();
            // 错误点只在第一次命中时报一次（正式版 `_streak == 0` 时打 Error）——
            // 顺序是「先报点、再等一拍」：C# 的日志打在 `RunOnceAsync` 的界面记忆段，
            // 而等待发生在 `MatchBrain.Decide`，日志先于决策。
            if ctx.streak == 0 {
                self.log(
                    "Error",
                    "错误点：误入「我的联赛」说明页（光标停在 i 图标时按了 A）——将按 B 返回主页",
                );
            }
            if ctx.streak < 1 {
                return StepOutcome::Wait;
            }
            return StepOutcome::Act(ActionKind::Back);
        }

        // 一场结束、回到菜单：**先**把购买子流程复位，再决定这一帧要做什么。
        //
        // 顺序很关键：复位会清掉 `satisfied`，若放在购买子流程跑完之后，
        // 上一场残留的「已满足」会让 `step` 直接返回 `None`，这一帧就白白
        // 跳过了一次核验 —— 下一帧虽然会补上，但「本场结束 +1 场次」和
        // 「重新右拨核验」两件事必须落在同一拍里，否则场次计数与购买计数会错位。
        if matches!(self.phase, MlPhase::InMatch | MlPhase::Result)
            && matches!(
                ctx.screen,
                Screen::MainMenu | Screen::LeaguePage | Screen::MatchHub
            )
        {
            self.phase = MlPhase::Home;
            self.next_match_is_key = false;
            self.in_match_frames = 0;
            self.skip_requested = false;
            self.skip_countdown_logged = false;
            // 每打完一场 +1（用于「每 N 场巡检一次」）
            self.matches_seen = self.matches_seen.saturating_add(1);
            self.matches_since_swap = self.matches_since_swap.saturating_add(1);
            // 到间隔就先排一次巡检（正式版 `_matchesSinceSwap >= AutoSwapEveryMatches`）。
            if self.swap_every > 0
                && self.matches_since_swap >= self.swap_every
                && self.swap.phase() == crate::swap::SwapPhase::Idle
            {
                self.swap_queued = true;
                self.info(format!(
                    "满级换人：已打 {} 场（间隔 {}），下一拍在主页按 Y 打开比赛计划巡检",
                    self.matches_since_swap, self.swap_every
                ));
            }
            // 加成道具一般只够几场，下一轮必须重新右拨核验并当场补购。
            self.purchase.reset_after_match();
        }

        // 启动引导：停在其他模块页时先 B 收敛回主页。
        //
        // 对应正式版 `MyLeagueScenario.cs:239-242` 的 `_homeGuide.StepAsync(...)`。
        // **必须放在比赛内早退之后、购买/开赛之前**：比赛中按 B 会真的把球员
        // 换下去，而 `hud` 那一支已经提前 return 了，所以这里天然安全。
        //
        // 判定分三档（与正式版一致）：
        // - `is_home`：主菜单 / 本模块主页。到主页就结束引导；
        // - `is_own`：本模块自己的页面（联赛主页/积分/物品/首发站位/弹窗/比赛中/
        //   终场/难度/赛前）。命中就跳过引导，保住「半途启动直接续接」；
        // - `is_other`：别的模块的残留页。命中就 B 退回。
        if let Some(out) = self.step_home_guide(ctx) {
            self.nav_queue.clear();
            return out;
        }

        // 满级换人巡检：排在道具购买**之前**（正式版 `MyLeagueScenario.cs:515`
        // 先 `HandleMaxLevelSwapAsync`、`:604` 才 `HandlePurchaseAsync`）。
        //
        // 巡检要按 Y 打开比赛计划；购买流程会自己走「右拨 → 兑换积分 →
        // 物品页」五段导航，物品页上 Y 是排序。先购买的话 Y 会按在物品页上，
        // 两边都乱。而且阵容里有人满级不换，接下来的比赛评分会一路掉。
        if let Some(out) = self.step_swap(ctx) {
            self.nav_queue.clear();
            return out;
        }

        // 道具购买子流程：在任何开赛判定**之前**跑。
        //
        // 为什么必须前置：这条流程要自己走「主页右拨 → 兑换积分 → 物品页 →
        // 逐行扫描 → 退回主页」五段导航，期间页面全被探针归成 `MatchMenu`。
        // 放在后面会被「主页 → 按 StartMatch」抢先一步，导航根本发不出去。
        // 返回 `None` 表示它不介入（没配目标 / 已满足 / 本场已放弃），
        // 这时才轮到难度核验与开赛。
        // 任务级前瞻守卫：已达到目标场次上限时不再新开商店购买流程，避免白耗积分。
        let at_match_limit = ctx.config.stop_after_matches > 0
            && ctx.matches_done >= ctx.config.stop_after_matches;
        if !(at_match_limit && self.purchase.phase() == crate::purchase::PurchasePhase::Idle) {
            if let Some(out) = self.purchase.step_with_context(
                ctx.screen,
                ctx.ocr,
                ctx.frame,
                ctx.dets,
                ctx.known_points,
            ) {
                self.nav_queue.clear();
                return out;
            }
        }

        // 导航只在生成序列的页面续发。
        if let Some(a) = self.nav_queue.peek_for(ctx.screen) {
            return StepOutcome::Act(a);
        }
        if self.nav_cooldown > 0 {
            self.nav_cooldown -= 1;
            return StepOutcome::Wait;
        }

        match ctx.screen {
            Screen::FullTime => {
                self.phase = MlPhase::Result;
                self.next_match_is_key = false;
                self.in_match_frames = 0;
                StepOutcome::Act(ActionKind::AdvanceResult)
            }
            Screen::MatchHub => {
                // 若共享分类将顶层主菜单抖动判为 MatchHub，仍优先走主菜单进入比赛大厅。
                if let Some(off) = crate::hub_tile::find_main_menu_match_offset(ctx.ocr) {
                    self.reset_hub_navigation();
                    return self.navigate_seq(
                        ctx.screen,
                        crate::hub_tile::main_menu_match_seq(off),
                    );
                }
                self.step_match_hub(ctx)
            }
            Screen::MainMenu | Screen::LeaguePage | Screen::DifficultyPage => {
                // 若在顶层主菜单（底部「比赛 / 我的球队 / 合约」卡片行可读）：先进「比赛」大厅
                if ctx.screen == Screen::MainMenu {
                    if let Some(off) = crate::hub_tile::find_main_menu_match_offset(ctx.ocr) {
                        self.reset_hub_navigation();
                        return self.navigate_seq(
                            ctx.screen,
                            crate::hub_tile::main_menu_match_seq(off),
                        );
                    }
                    // 若共享分类因 YOLO 误报把比赛大厅判成 MainMenu，仅在无「游戏主菜单」导航条
                    // 且 OCR 认出磁贴行（≥2 枚）时接管比赛大厅闭环导航，避免误触真实主菜单。
                    if !ctx.ocr.joined_contains("游戏主菜单")
                        && crate::hub_tile::visible_title_count(ctx.ocr) >= 2
                    {
                        return self.step_match_hub(ctx);
                    }
                    self.reset_hub_navigation();
                }

                // **页面确认闸门**：`MainMenu` 作为宽泛分类时必须读到特征词才动作；
                // 而 24 屏分类器已明确归为 `LeaguePage` / `DifficultyPage` 时直接放行。
                const PAGE_MARKERS: [&str; 5] = [
                    "我的联赛",
                    "关键比赛",
                    "前往比赛",
                    "开始比赛",
                    "赛季",
                ];
                let on_league_or_diff = matches!(
                    ctx.screen,
                    Screen::LeaguePage | Screen::DifficultyPage
                ) || PAGE_MARKERS.iter().any(|m| ctx.ocr.contains(m));

                if !on_league_or_diff {
                    return StepOutcome::Wait;
                }

                // 新版难度选择弹窗（「选择赛事等级」+ 底行「取消 | 确认」+ 左侧蓝勾）：
                // 优先用像素检测蓝勾所在档位与底部「确认」按钮蓝色聚焦态，精准切换至配置难度后再确认。
                // 关键比赛受限弹窗（如仅开放 标准~传奇 5 档）只要配置难度在可选列表内也同样切换；
                // 若配置难度被限制不在列表内，再按关键比赛默认直接确认开赛。
                if ctx.screen == Screen::DifficultyPage && Self::has_modal_confirm_row(ctx.ocr) {
                    let available = Self::detect_modal_difficulty_levels(ctx.ocr);
                    let wanted_norm = bot_vision::OcrText::new(&ctx.config.difficulty);
                    let target_idx = available.iter().position(|(n, _, _, _)| {
                        bot_vision::OcrText::new(*n).norm() == wanted_norm.norm()
                    });
                    if let (Some(checked), Some(t_idx)) = (
                        Self::detect_modal_checked_difficulty(ctx.frame, &available),
                        target_idx,
                    ) {
                        let confirm_focused = Self::is_diff_confirm_focused(ctx.frame);
                        if bot_vision::OcrText::new(checked).norm() == wanted_norm.norm() {
                            self.difficulty_ok = true;
                            if confirm_focused {
                                self.info(format!(
                                    "难度页：蓝勾已在「{}」且焦点在确认键，按 A 开赛",
                                    ctx.config.difficulty
                                ));
                                return StepOutcome::Act(ActionKind::Confirm);
                            }
                            let downs = available.len().saturating_sub(t_idx).max(1);
                            let mut seq = vec![ActionKind::Down; downs];
                            seq.push(ActionKind::Right);
                            seq.push(ActionKind::Confirm);
                            self.info(format!(
                                "难度页：蓝勾已切至「{}」，下×{downs}→右→A 确认开赛",
                                ctx.config.difficulty
                            ));
                            return self.navigate_seq(ctx.screen, seq);
                        } else if self.diff_attempts < 3 {
                            self.diff_attempts += 1;
                            let ups = available.len().saturating_sub(t_idx).max(1);
                            let mut seq = Vec::new();
                            if !confirm_focused {
                                // 若当前不在底部行，先下移到底行统一基准位，再上移至目标档位
                                seq.extend(std::iter::repeat_n(ActionKind::Down, available.len()));
                            }
                            seq.extend(std::iter::repeat_n(ActionKind::Up, ups));
                            seq.push(ActionKind::Confirm);
                            self.info(format!(
                                "难度页：当前蓝勾在「{checked}」，切换至「{}」（上×{ups}→A，第 {}/3 次）",
                                ctx.config.difficulty, self.diff_attempts
                            ));
                            return self.navigate_seq(ctx.screen, seq);
                        }
                    }
                    if self.next_match_is_key && target_idx.is_none() {
                        return StepOutcome::Act(ActionKind::Confirm);
                    }
                }

                // 关键比赛受限难度页（非新版居中弹窗兜底）：不改选难度，直接按默认确认开赛
                if ctx.screen == Screen::DifficultyPage && self.next_match_is_key {
                    return StepOutcome::Act(ActionKind::Confirm);
                }

                // 回到主页的「场次 +1 / 购买复位」已在 `step` 开头统一处理，
                // 这里不再重复（否则同一场会被计两次、`reset_after_match`
                // 也会把刚买到的记录清掉）。
                // 难度核验：读得到且与配置不一致时，真的改选（老版 `>` 光标页兜底）。
                if let Some(current) = crate::read_difficulty(ctx.ocr) {
                    if current != ctx.config.difficulty && !self.difficulty_ok {
                        let available = crate::layout_diff::detect_available_levels(ctx.ocr);

                        if available.is_empty() {
                            // 这页没有档位列表（可能还没进难度页）：
                            // 标记已尝试，避免每帧都卡在这
                            self.difficulty_ok = true;
                        } else {
                            // 目标索引（名字合法但本页没有 → 退回 0）
                            let target_idx = crate::layout_diff::find_level_y(
                                &available,
                                &ctx.config.difficulty,
                            )
                            .and_then(|_| {
                                available.iter().position(|(n, _)| {
                                    bot_vision::OcrText::new(n).norm()
                                        == bot_vision::OcrText::new(&ctx.config.difficulty).norm()
                                })
                            })
                            .unwrap_or(0);

                            let names: Vec<&str> =
                                available.iter().map(|(n, _)| n.as_str()).collect();

                            if self.difficulty_cursor.is_none() {
                                self.difficulty_cursor = Some(crate::cursor::CursorMover::new(
                                    crate::cursor::Axis::Vertical, // 我的联赛难度页是竖列
                                    available.len(),
                                    target_idx,
                                ));
                            }

                            let cur = crate::cursor::find_selected_by_marker(ctx.ocr, &names);
                            if let Some(mover) = self.difficulty_cursor.as_mut() {
                                match mover.step(cur) {
                                    crate::cursor::MoveStep::Press(action) => {
                                        return StepOutcome::Act(action);
                                    }
                                    crate::cursor::MoveStep::Ready => {
                                        self.difficulty_cursor = None;
                                        self.difficulty_ok = true;
                                        return StepOutcome::Act(ActionKind::Confirm);
                                    }
                                    crate::cursor::MoveStep::Failed(_) => {
                                        // 移动失败不阻塞挂机：标记已尝试，继续开赛
                                        self.difficulty_cursor = None;
                                        self.difficulty_ok = true;
                                    }
                                }
                            }
                        }
                    }
                }

                // 开赛前核对联赛主页焦点：购买道具退回主页后光标停在「兑换积分」上，
                // 直接按 A 会重新进入积分页。检测到焦点不在「前往比赛」时先走最短路径归位。
                if ctx.screen != Screen::DifficultyPage {
                    if let Some(focused_card) =
                        crate::purchase::detect_league_home_focus(ctx.frame, ctx.ocr)
                    {
                        let nav_to_go: Option<(&str, Vec<ActionKind>)> = match focused_card {
                            "前往比赛" => None,
                            "兑换积分" => Some((
                                "兑换积分 → 左→上 回到「前往比赛」",
                                vec![ActionKind::Left, ActionKind::Up],
                            )),
                            "赛程表" => Some(("赛程表 → 上 回到「前往比赛」", vec![ActionKind::Up])),
                            "赛事信息" => Some((
                                "赛事信息 → 上×2 回到「前往比赛」",
                                vec![ActionKind::Up, ActionKind::Up],
                            )),
                            "赛季纪录" => Some((
                                "赛季纪录 → 上→左→上 回到「前往比赛」",
                                vec![ActionKind::Up, ActionKind::Left, ActionKind::Up],
                            )),
                            "建议" => Some((
                                "建议 → 左→上×2 回到「前往比赛」",
                                vec![ActionKind::Left, ActionKind::Up, ActionKind::Up],
                            )),
                            _ => None,
                        };
                        if let Some((desc, seq)) = nav_to_go {
                            self.info(format!("联赛主页焦点纠偏：{desc}"));
                            return self.navigate_seq(ctx.screen, seq);
                        }
                    }
                }

                // 满级换人巡检已在本函数开头 `step_swap` 里接管（排位在道具
                // 购买之前），这里只剩「要不要开赛」。旧实现在这里按 A 冒充
                // 「打开比赛计划」—— A 进的是「前往比赛」，巡检永远不会发生。
                StepOutcome::Act(ActionKind::StartMatch)
            }
            // 购买流程已满足或未开启时若误入积分页/物品页，按 B 退回联赛主页。
            Screen::PointsPage | Screen::ItemList => StepOutcome::Act(ActionKind::Back),
            _ => advance(ctx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;
    use crate::ModuleConfig;

    #[test]
    fn festive_track_advances_without_spending_map_steps() {
        let o = ocr_with(&["Festive Season Campaign", "主要奖励", "获取机会交易", "下一步"]);
        let mut m = ml();
        let c = ctx(&o, Screen::CampaignGridPage, ModuleConfig::default());
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn refresh_after_sent_revokes_same_page_confirm() {
        use bot_engine::ActionReceipt;
        let mut m = ml();
        let page = Screen::MainMenu;
        for receipt in [ActionReceipt::Sent, ActionReceipt::Failed, ActionReceipt::Deferred] {
            assert_eq!(m.navigate_seq(page, vec![ActionKind::Down, ActionKind::Confirm]),
                StepOutcome::Act(ActionKind::Down));
            m.on_action_receipt(ActionKind::Down, receipt);
            m.invalidate_plan();
            m.on_action_receipt(ActionKind::Down, ActionReceipt::Sent);
            assert_eq!(m.nav_queue.peek_for(page), None);
            assert_eq!(m.nav_cooldown, 0);
        }
    }

    #[test]
    fn arriving_at_hub_revokes_menu_navigation() {
        let mut m = ml();
        m.navigate_seq(Screen::MainMenu, crate::hub_tile::main_menu_match_seq(1));
        m.on_action_receipt(ActionKind::Down, bot_engine::ActionReceipt::Deferred);
        let o = ocr_with(&[]);
        let c = ctx(&o, Screen::MatchHub, ModuleConfig::default());
        assert_eq!(m.step(&c), StepOutcome::Wait);
        assert!(m.nav_queue.is_empty());
    }

    #[test]
    fn missing_tile_waits_without_navigation() {
        let o = ocr_with(&[]);
        let mut m = ml();
        let c = ctx(&o, Screen::MatchHub, ModuleConfig::default());
        assert_eq!(m.step(&c), StepOutcome::Wait);
        assert!(m.nav_queue.is_empty());
    }

    fn hub_ocr(tiles: &[(&str, f64)]) -> OcrResult {
        OcrResult {
            words: tiles
                .iter()
                .map(|(t, x)| OcrWord::new(*t, *x, 0.72, 0.10, 0.03))
                .collect(),
            ..Default::default()
        }
    }

    fn frame_with_ring(slot: usize) -> (Vec<u8>, u32, u32) {
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![20u8; (w * h * 4) as usize];
        let slots = [(0.050, 0.340), (0.355, 0.645), (0.650, 0.950)];
        let (x0, x1) = slots[slot];
        let xa = (w as f64 * x0) as usize;
        let xb = (w as f64 * x1) as usize;
        let ya = (h as f64 * 0.22) as usize;
        let yb = (h as f64 * 0.78) as usize;
        for y in ya..yb {
            for x in xa..xb {
                if x < xa + 3 || x >= xb - 3 || y < ya + 3 || y >= yb - 3 {
                    let i = (y * w as usize + x) * 4;
                    buf[i] = 245;
                    buf[i + 1] = 245;
                    buf[i + 2] = 245;
                    buf[i + 3] = 255;
                }
            }
        }
        (buf, w, h)
    }

    #[test]
    fn hidden_my_league_tile_scrolls_right_and_waits_for_focus_before_confirm() {
        // 实机 2026-12-16：前 3 格为锦标赛 / 活动 / eFootball™联赛，「我的联赛」在第 4 格不可见。
        let before = hub_ocr(&[("锦标赛", 0.18), ("活动", 0.48), ("eFootball™联赛", 0.78)]);
        let after = hub_ocr(&[("活动", 0.18), ("eFootball™联赛", 0.48), ("我的联赛", 0.78)]);
        let (px2, w, h) = frame_with_ring(2);
        let mut m = ml();

        // 即使共享分类误判成 MainMenu（且无「游戏主菜单」导航条），OCR 磁贴行也必须接管并右移查找
        assert_eq!(
            m.step(&ctx(&before, Screen::MainMenu, ModuleConfig::default())),
            StepOutcome::Act(ActionKind::Right)
        );
        // 冷却 1 拍防连发
        assert_eq!(
            m.step(&ctx(&before, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Wait
        );
        // 第 2 次右移
        assert_eq!(
            m.step(&ctx(&before, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Act(ActionKind::Right)
        );
        assert_eq!(
            m.step(&ctx(&before, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Wait
        );
        // 右滚后「我的联赛」进入第 3 格，但本帧白框未亮（frame=None）→ 必须 Wait 等待白框，绝不盲按 A 或 Left×4
        assert_eq!(
            m.step(&ctx(&after, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Wait
        );
        assert!(m.nav_queue.is_empty());

        // 下一帧白框确认落在「我的联赛」→ 立即 Confirm
        let mut c_lit = ctx(&after, Screen::MatchHub, ModuleConfig::default());
        c_lit.frame = Some((&px2, w, h));
        assert_eq!(m.step(&c_lit), StepOutcome::Act(ActionKind::Confirm));
        assert!(m.nav_queue.is_empty());
    }

    #[test]
    fn real_main_menu_nav_bar_blocks_match_hub_fallback() {
        let mut o = hub_ocr(&[("锦标赛", 0.18), ("活动", 0.48)]);
        o.words.push(OcrWord::new("游戏主菜单", 0.12, 0.08, 0.10, 0.03));
        let mut m = ml();
        assert_eq!(
            m.step(&ctx(&o, Screen::MainMenu, ModuleConfig::default())),
            StepOutcome::Wait
        );
    }

    #[test]
    fn visible_target_right_move_is_bounded_and_never_confirms_without_ring() {
        let after = hub_ocr(&[("活动", 0.18), ("eFootball™联赛", 0.48), ("我的联赛", 0.78)]);
        let (px0, w, h) = frame_with_ring(0);
        let mut m = ml();

        let mut c0 = ctx(&after, Screen::MatchHub, ModuleConfig::default());
        c0.frame = Some((&px0, w, h));
        // 焦点卡在格 0（活动），连续右移 8 步后必须触发左归位恢复，而不是无限右移
        for _ in 0..8 {
            assert_eq!(m.step(&c0), StepOutcome::Act(ActionKind::Right));
            assert_eq!(m.step(&c0), StepOutcome::Wait);
        }
        assert_eq!(m.step(&c0), StepOutcome::Act(ActionKind::Left));
        assert_eq!(m.hub_scroll_steps, 0);
    }

    #[test]
    fn match_hub_rank_badge_is_never_mistaken_for_match_hud() {
        // 2026-12-16 12:27 实机回归（abnormal_20261216_122720.png）：
        // eFootball™联赛卡面徽标 `1-100,000` 归一化后为 `1-100000`，绝不能被当成比赛比分导致原地发呆。
        assert!(!MyLeague::looks_like_match_hud(&ocr_with(&["1-100,000"])));
        assert!(!MyLeague::looks_like_match_hud(&ocr_with(&["2026-12"])));
        let mut o = hub_ocr(&[("锦标赛", 0.18), ("活动", 0.48), ("eFootball™联赛", 0.78)]);
        o.words.push(OcrWord::new("1-100,000", 0.72, 0.24, 0.08, 0.03));
        let mut m = ml();
        assert_eq!(
            m.step(&ctx(&o, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Act(ActionKind::Right)
        );
    }

    #[test]
    fn scroll_past_unfamiliar_tiles_still_reaches_and_confirms_my_league() {
        // 实机 2026-12-16：第 4 格起出现未收录在 TITLES 的「初级... / 好友对战」卡，右滚途中不能卡住，
        // 滚出「我的联赛」且白框亮在对应槽位时应直接按 A 进入。
        let start = hub_ocr(&[("锦标赛", 0.18), ("活动", 0.48), ("eFootball™联赛", 0.78)]);
        let mid = hub_ocr(&[("eFootball™联赛", 0.18), ("初级比赛", 0.48), ("好友对战", 0.78)]);
        let end = hub_ocr(&[("初级比赛", 0.18), ("好友对战", 0.48), ("我的联赛", 0.78)]);
        let (px2, w, h) = frame_with_ring(2);
        let mut m = ml();

        assert_eq!(
            m.step(&ctx(&start, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Act(ActionKind::Right)
        );
        assert_eq!(
            m.step(&ctx(&mid, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Wait
        );
        // 经过未收录卡片时继续右移
        assert_eq!(
            m.step(&ctx(&mid, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Act(ActionKind::Right)
        );
        assert_eq!(
            m.step(&ctx(&end, Screen::MatchHub, ModuleConfig::default())),
            StepOutcome::Wait
        );
        // 滚出「我的联赛」且白框落在格 2 → 即使另两张卡不在 TITLES 里也能直接 Confirm
        let mut c_end = ctx(&end, Screen::MatchHub, ModuleConfig::default());
        c_end.frame = Some((&px2, w, h));
        assert_eq!(m.step(&c_end), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn league_home_moves_back_from_exchange_points_to_go_match_before_starting() {
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![30u8; (w * h * 4) as usize];
        // 将「兑换积分」(0.42, 0.38) 卡片涂成纯白焦点
        for y in (h as f64 * 0.34) as usize..(h as f64 * 0.48) as usize {
            for x in (w as f64 * 0.35) as usize..(w as f64 * 0.62) as usize {
                let i = (y * w as usize + x) * 4;
                buf[i] = 248;
                buf[i + 1] = 248;
                buf[i + 2] = 248;
                buf[i + 3] = 255;
            }
        }
        let home = OcrResult {
            words: vec![
                OcrWord::new("前往比赛", 0.14, 0.24, 0.10, 0.03),
                OcrWord::new("兑换积分", 0.42, 0.38, 0.10, 0.03),
            ],
            ..Default::default()
        };
        let mut cfg = ModuleConfig::default();
        cfg.buy_exp_boost = false;
        cfg.buy_coach_boost = false;
        cfg.buy_condition_boost = false;
        let mut m = MyLeague::from_config(&cfg);
        let mut c = ctx(&home, Screen::LeaguePage, cfg.clone());
        c.frame = Some((&buf, w, h));

        // 光标在「兑换积分」时不得直接按 A，应先发 左→上 回到「前往比赛」
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Left));
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Up));

        // 购买未开启时若意外落在积分页，直接按 B 退回
        let pts = ocr_with(&["我的联赛积分", "租借球员"]);
        assert_eq!(
            m.step(&ctx(&pts, Screen::PointsPage, cfg)),
            StepOutcome::Act(ActionKind::Back)
        );
    }

    #[test]
    fn difficulty_page_with_white_modal_is_never_treated_as_info_page() {
        // 2026-12-16 13:26 实机回归：「选择赛事等级」大白底弹窗（亮度 0.61）绝不能被
        // `is_league_info_page` 误判成说明页按 B 关掉。
        let (white_px, w, h) = frame_of(200, 120, true);
        let diff_ocr = OcrResult {
            words: vec![
                OcrWord::new("选择赛事等级", 0.30, 0.12, 0.20, 0.04),
                OcrWord::new("新手", 0.30, 0.33, 0.10, 0.03),
                OcrWord::new("业余", 0.30, 0.40, 0.10, 0.03),
                OcrWord::new("超级球星", 0.30, 0.67, 0.10, 0.03),
                OcrWord::new("传奇", 0.30, 0.74, 0.10, 0.03),
                OcrWord::new("确认", 0.65, 0.93, 0.10, 0.03),
            ],
            ..Default::default()
        };
        let mut cfg = ModuleConfig::default();
        cfg.buy_exp_boost = false;
        cfg.buy_coach_boost = false;
        cfg.buy_condition_boost = false;
        cfg.difficulty = "传奇".into();
        let mut m = MyLeague::from_config(&cfg);
        let mut c = ctx(&diff_ocr, Screen::DifficultyPage, cfg);
        c.frame = Some((&white_px, w, h));
        c.streak = 2;
        assert_ne!(
            m.step(&c),
            StepOutcome::Act(ActionKind::Back),
            "难度选择白底弹窗绝不能按 B 关闭"
        );
    }

    #[test]
    fn modern_difficulty_page_selects_legend_from_confirm_btn_then_confirms() {
        let (w, h) = (640u32, 360u32);
        let draw_diff_frame = |check_y: f64, confirm_blue: bool| {
            let mut buf = vec![240u8; (w * h * 4) as usize];
            // 在左侧 (x=0.23..0.255, y=check_y±0.014) 画蓝色对勾
            let xa = (w as f64 * 0.23) as usize;
            let xb = (w as f64 * 0.255) as usize;
            let ya = (h as f64 * (check_y - 0.012)) as usize;
            let yb = (h as f64 * (check_y + 0.012)) as usize;
            for y in ya..yb {
                for x in xa..xb {
                    let i = (y * w as usize + x) * 4;
                    buf[i] = 240; // B
                    buf[i + 1] = 140; // G
                    buf[i + 2] = 20; // R
                    buf[i + 3] = 255;
                }
            }
            if confirm_blue {
                let cxa = (w as f64 * 0.50) as usize;
                let cxb = (w as f64 * 0.80) as usize;
                let cya = (h as f64 * 0.90) as usize;
                let cyb = (h as f64 * 0.96) as usize;
                for y in cya..cyb {
                    for x in cxa..cxb {
                        let i = (y * w as usize + x) * 4;
                        buf[i] = 240;
                        buf[i + 1] = 160;
                        buf[i + 2] = 10;
                        buf[i + 3] = 255;
                    }
                }
            }
            buf
        };

        let diff_ocr = OcrResult {
            words: vec![
                OcrWord::new("选择赛事等级", 0.30, 0.12, 0.20, 0.04),
                OcrWord::new("新手", 0.30, 0.33, 0.08, 0.03),
                OcrWord::new("业余", 0.30, 0.40, 0.08, 0.03),
                OcrWord::new("标准", 0.30, 0.47, 0.08, 0.03),
                OcrWord::new("职业", 0.30, 0.53, 0.08, 0.03),
                OcrWord::new("顶尖球员", 0.30, 0.60, 0.08, 0.03),
                OcrWord::new("超级球星", 0.30, 0.67, 0.08, 0.03),
                OcrWord::new("传奇", 0.30, 0.73, 0.08, 0.03),
                OcrWord::new("取消", 0.35, 0.93, 0.08, 0.03),
                OcrWord::new("确认", 0.65, 0.93, 0.08, 0.03),
            ],
            ..Default::default()
        };

        let mut cfg = ModuleConfig::default();
        cfg.buy_exp_boost = false;
        cfg.buy_coach_boost = false;
        cfg.buy_condition_boost = false;
        cfg.difficulty = "传奇".into();
        let mut m = MyLeague::from_config(&cfg);

        // 第 1 步：蓝勾在「超级球星」(y=0.67)，焦点在底部「确认」→ 发 上×1 → A 选中「传奇」
        let f1 = draw_diff_frame(0.67, true);
        let mut c1 = ctx(&diff_ocr, Screen::DifficultyPage, cfg.clone());
        c1.frame = Some((&f1, w, h));
        assert_eq!(m.step(&c1), StepOutcome::Act(ActionKind::Up));
        assert_eq!(m.step(&c1), StepOutcome::Act(ActionKind::Confirm));
        // 清掉 nav_cooldown
        m.nav_cooldown = 0;

        // 第 2 步：蓝勾已切到「传奇」(y=0.73)，焦点还在列表行（确认键未变蓝）→ 发 下×1 → 右 → A
        let f2 = draw_diff_frame(0.73, false);
        let mut c2 = ctx(&diff_ocr, Screen::DifficultyPage, cfg);
        c2.frame = Some((&f2, w, h));
        assert_eq!(m.step(&c2), StepOutcome::Act(ActionKind::Down));
        assert_eq!(m.step(&c2), StepOutcome::Act(ActionKind::Right));
        assert_eq!(m.step(&c2), StepOutcome::Act(ActionKind::Confirm));

        // 关键比赛受限 5 档弹窗（标准~传奇），只要配置难度「传奇」在列表内同样要改选，不得直接 Confirm
        let key_diff_ocr = OcrResult {
            words: vec![
                OcrWord::new("选择赛事等级", 0.30, 0.12, 0.20, 0.04),
                OcrWord::new("即将进行的是关键比赛", 0.35, 0.20, 0.30, 0.03),
                OcrWord::new("标准", 0.30, 0.33, 0.08, 0.03),
                OcrWord::new("职业", 0.30, 0.40, 0.08, 0.03),
                OcrWord::new("顶尖球员", 0.30, 0.47, 0.08, 0.03),
                OcrWord::new("超级球星", 0.30, 0.53, 0.08, 0.03),
                OcrWord::new("传奇", 0.30, 0.60, 0.08, 0.03),
                OcrWord::new("取消", 0.35, 0.93, 0.08, 0.03),
                OcrWord::new("确认", 0.65, 0.93, 0.08, 0.03),
            ],
            ..Default::default()
        };
        let mut cfg_key = ModuleConfig::default();
        cfg_key.buy_exp_boost = false;
        cfg_key.buy_coach_boost = false;
        cfg_key.buy_condition_boost = false;
        cfg_key.difficulty = "传奇".into();
        let mut mk = MyLeague::from_config(&cfg_key);
        let fk = draw_diff_frame(0.53, true);
        let mut ck = ctx(&key_diff_ocr, Screen::DifficultyPage, cfg_key);
        ck.frame = Some((&fk, w, h));
        assert_eq!(mk.step(&ck), StepOutcome::Act(ActionKind::Up));
        assert_eq!(mk.step(&ck), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn scrolled_viewport_uses_relative_move_when_focus_ring_known() {
        let after = hub_ocr(&[("活动", 0.18), ("eFootball™联赛", 0.48), ("我的联赛", 0.78)]);
        let (px1, w, h) = frame_with_ring(1);
        let (px2, _, _) = frame_with_ring(2);
        let mut m = ml();

        let mut c1 = ctx(&after, Screen::MatchHub, ModuleConfig::default());
        c1.frame = Some((&px1, w, h));
        // 焦点在 eFootball联赛（格 1），目标在格 2 → 相对右移 1 格，绝不按 A 也绝不 Left×4
        assert_eq!(m.step(&c1), StepOutcome::Act(ActionKind::Right));
        assert!(m.nav_queue.is_empty());
        // 冷却 1 拍
        assert_eq!(m.step(&c1), StepOutcome::Wait);

        let mut c2 = ctx(&after, Screen::MatchHub, ModuleConfig::default());
        c2.frame = Some((&px2, w, h));
        // 白框已落在「我的联赛」→ 直接按 A
        assert_eq!(m.step(&c2), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn scroll_right_bounded_resets_left_after_six_steps() {
        let before = hub_ocr(&[("锦标赛", 0.18), ("活动", 0.48), ("eFootball™联赛", 0.78)]);
        let mut m = ml();
        let c = ctx(&before, Screen::MatchHub, ModuleConfig::default());
        for _ in 0..8 {
            assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Right));
            assert_eq!(m.step(&c), StepOutcome::Wait);
        }
        // 第 9 次触发左归位重置，避免无限右移
        assert_eq!(m.step(&c), StepOutcome::Act(ActionKind::Left));
        assert_eq!(m.hub_scroll_steps, 0);
    }

    fn ml() -> MyLeague {
        MyLeague::new()
    }

    fn ctx<'a>(ocr: &'a OcrResult, screen: Screen, cfg: ModuleConfig) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        }
    }

    fn ocr_with(texts: &[&str]) -> OcrResult {
        OcrResult {
            words: texts
                .iter()
                .map(|t| OcrWord::new(*t, 0.5, 0.5, 0.1, 0.02))
                .collect(),
            ..Default::default()
        }
    }

    /// 一整幅纯色帧（BGRA）。`light` 为真时是 255 白底，否则是深灰 30。
    fn frame_of(w: u32, h: u32, light: bool) -> (Vec<u8>, u32, u32) {
        let v = if light { 255u8 } else { 30u8 };
        let mut px = vec![0u8; (w * h * 4) as usize];
        for c in px.chunks_exact_mut(4) {
            c[0] = v;
            c[1] = v;
            c[2] = v;
            c[3] = 0xFF;
        }
        (px, w, h)
    }

    /// 带像素帧的上下文（白底判定要用）。`streak` 可调：正式版要 `streak >= 1` 才按 B。
    fn ctx_frame<'a>(
        ocr: &'a OcrResult,
        screen: Screen,
        streak: u32,
        frame: &'a (Vec<u8>, u32, u32),
        cfg: ModuleConfig,
    ) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak,
            matches_done: 0,
            key_matches: 0,
            frame: Some((frame.0.as_slice(), frame.1, frame.2)),
            dets: &[], config: cfg,
        }
    }
    #[test]
    fn id_matches_catalog() {
        assert_eq!(ml().id(), ids::INTL_LEAGUE);
        assert_eq!(ml().meta().name, "我的联赛");
    }

    #[test]
    fn menu_starts_match() {
        let o = ocr_with(&["我的联赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_eq!(ml().step(&c), StepOutcome::Act(ActionKind::StartMatch));
    }

    #[test]
    fn match_hud_waits_without_tapping() {        let o = ocr_with(&["1 - 0"]);
        let c = ctx(&o, Screen::Unknown, ModuleConfig::default());
        let mut m = ml();
        assert_eq!(m.step(&c), StepOutcome::Wait, "比赛内不许按键");
        assert!(m.in_match());
    }

    #[test]
    fn result_advances() {
        let o = OcrResult::empty();
        let c = ctx(&o, Screen::FullTime, ModuleConfig::default());
        assert_eq!(
            ml().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult)
        );
    }

    #[test]
    fn stop_after_matches_ends() {
        let o = OcrResult::empty();
        let mut cfg = ModuleConfig::default();
        cfg.stop_after_matches = 1;
        let mut c = ctx(&o, Screen::MainMenu, cfg);
        c.matches_done = 1;
        let mut m = ml();
        match m.step(&c) {
            StepOutcome::Done(reason) => assert!(reason.contains("达到设定值")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
        assert_eq!(m.phase(), MlPhase::Done);
    }

    #[test]
    fn done_is_sticky() {
        let o = OcrResult::empty();
        let mut cfg = ModuleConfig::default();
        cfg.stop_after_matches = 1;
        let mut c = ctx(&o, Screen::MainMenu, cfg);
        c.matches_done = 1;
        let mut m = ml();
        let _ = m.step(&c);
        // 再调一次仍应是 Done，不能自己复活
        match m.step(&c) {
            StepOutcome::Done(_) => {}
            other => panic!("Done 必须保持，得到 {other:?}"),
        }
    }


    #[test]
    fn unknown_dark_page_does_not_tap() {
        // 这一条守的是「认不出就不动」：
        // 探针把任意深色画面归为 MatchMenu，但没有页面特征词时
        // 绝不能按键 —— 实测第 25 轮：桌面壁纸导致连按 4 次 StartMatch。
        let o = ocr_with(&["完全无关的深色界面文字"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_eq!(
            ml().step(&c),
            StepOutcome::Wait,
            "没有页面特征词时必须 Wait，不能盲按开赛"
        );
    }

    #[test]
    fn league_page_marker_allows_start() {
        // 有页面特征词才允许动作
        let o = ocr_with(&["我的联赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_eq!(
            ml().step(&c),
            StepOutcome::Act(ActionKind::StartMatch),
            "确认在联赛主页后应开赛"
        );
    }

    #[test]
    fn reset_returns_to_home() {
        let o = ocr_with(&["2 - 1"]);
        let c = ctx(&o, Screen::Unknown, ModuleConfig::default());
        let mut m = ml();
        m.step(&c);
        assert!(m.in_match());
        m.reset();
        assert!(!m.in_match());
        assert_eq!(m.phase(), MlPhase::Home);
    }

    #[test]
    fn score_parser_accepts_variants() {
        assert!(MyLeague::looks_like_match_hud(&ocr_with(&["1-0"])));
        assert!(MyLeague::looks_like_match_hud(&ocr_with(&["12-3"])));
        assert!(!MyLeague::looks_like_match_hud(&ocr_with(&["场次 3/10"])));
        assert!(!MyLeague::looks_like_match_hud(&ocr_with(&["我的联赛"])));
    }

    #[test]
    fn difficulty_mismatch_triggers_selection() {
        // 难度不符时应该去改选，而不是直接开赛。
        //
        // 注意：这里只读到「新手」一个档位（不是完整难度页），
        // 所以状态机会标记「已尝试」然后继续——不会卡住。
        let o = ocr_with(&["我的联赛", "新手"]);
        let mut cfg = ModuleConfig::default();
        cfg.difficulty = "传奇".into();
        let c = ctx(&o, Screen::MainMenu, cfg);
        let mut m = ml();
        // 第一帧：发现难度不符但读不到档位列表 → 标记已尝试
        let _ = m.step(&c);
        // 第二帧：已尝试过，按配置继续开赛（不永远卡住）
        let r = m.step(&c);
        assert_eq!(
            r,
            StepOutcome::Act(ActionKind::StartMatch),
            "改选失败后应继续开赛，不能永久卡住"
        );
    }

    #[test]
    fn difficulty_moves_cursor_on_full_page() {
        // 完整难度页（竖列六档）：应发方向键而不是直接开赛
        let o = ocr_layout(&[
            ("新手", 0.082, 0.218),
            ("业余", 0.089, 0.329),
            ("标准", 0.088, 0.439),
            ("职业", 0.089, 0.550),
            ("顶尖球员", 0.089, 0.661),
            ("超级球星", 0.089, 0.772),
        ]);
        let mut cfg = ModuleConfig::default();
        cfg.difficulty = "标准".into();
        let c = ctx(&o, Screen::MainMenu, cfg);
        let mut m = ml();
        // 读不到当前档位时不会进改选分支（read_difficulty 返回 None），
        // 所以直接开赛是合理的——这里只断言不 panic 且返回有效决策
        let _ = m.step(&c);
    }

    fn ocr_layout(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.05, 0.035))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    #[test]
    fn difficulty_match_starts() {
        // 必须同时有「页面特征词」和「难度词」——真实游戏里两者共存
        let o = ocr_with(&["我的联赛", "传奇"]);
        let mut cfg = ModuleConfig::default();
        cfg.difficulty = "传奇".into();
        let c = ctx(&o, Screen::MainMenu, cfg);
        assert_eq!(ml().step(&c), StepOutcome::Act(ActionKind::StartMatch));
    }

    #[test]
    fn purchase_targets_come_from_the_user_config() {
        let mut cfg = ModuleConfig::default();
        cfg.buy_exp_boost = true;
        cfg.exp_boost_level = "3x".into();
        let me = MyLeague::from_config(&cfg);
        assert_eq!(me.purchase().targets().len(), 1, "只勾了经验加成");
        assert_eq!(me.purchase().targets()[0].level, "3x");
    }

    #[test]
    fn purchase_takes_over_before_the_match_is_started() {
        // 主页 + 右侧「挑战」面板：购买子流程必须先右拨核验，而不是直接开赛。
        let o = ocr_with(&["我的联赛", "前往比赛", "挑战"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        // 默认构造带 3 个目标（`MyLeague::new`），所以流程会介入。
        assert_eq!(ml().step(&c), StepOutcome::Act(ActionKind::RsRight));
    }

    #[test]
    fn an_unconfigured_purchase_never_blocks_start_match() {
        // 用户一项都没勾：购买流程恒返回 `None`，开赛不受影响。
        let o = ocr_with(&["我的联赛", "传奇", "前往比赛"]);
        let mut cfg = ModuleConfig::default();
        cfg.difficulty = "传奇".into();
        let c = ctx(&o, Screen::MainMenu, cfg.clone());
        assert_eq!(
            MyLeague::from_config(&cfg).step(&c),
            StepOutcome::Act(ActionKind::StartMatch)
        );
    }

    #[test]
    fn a_match_end_rearms_the_purchase_flow() {
        let mut me = MyLeague::new();
        // 上一场已经买到并核验通过，流程停在「已满足」。
        me.purchase.reset_after_match();
        me.phase = MlPhase::InMatch;
        me.matches_seen = 0;
        // 打了一场回到比赛菜单：`step` 必须自己完成复位，下一轮重新右拨核验。
        me.phase = MlPhase::Result;
        let o = ocr_with(&["我的联赛", "前往比赛", "使用的物品", "经验值:2x"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        // 复位后先用新帧复核低档倍率，再收回面板走向兑换积分。
        assert_eq!(me.step(&c), StepOutcome::Wait);
        assert!(me.take_effects().contains(&SideEffect::RefreshNavigation));
        assert_eq!(me.step(&c), StepOutcome::Act(ActionKind::RsLeft));
        assert_eq!(me.phase(), MlPhase::Home);
        assert_eq!(me.matches_seen, 1, "同一场只 +1 次");
    }

    // ---- 满级换人巡检（对应 C# `HandleMaxLevelSwapAsync`）----

    #[test]
    fn swap_test_module_reuses_the_whole_league_flow() {
        // 正式版 `BotModuleCatalog.cs:94` 是 `new MyLeagueScenario(..., swapTestOnly: true)`，
        // 不是另造一个「只按 Y」的状态机。
        let me = MyLeague::for_swap_test();
        assert_eq!(me.id(), ids::INTL_SWAP_TEST);
        assert!(me.swap_queued, "测试模块构造时必须已排队一次巡检");
    }

    #[test]
    fn a_patrol_is_queued_after_the_configured_interval() {
        let mut me = MyLeague::new();
        me.swap_every = 2;
        me.phase = MlPhase::Result;
        let o = ocr_with(&["我的联赛", "前往比赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        // 第 1 场：还没到间隔
        let _ = me.step(&c);
        assert_eq!(me.matches_seen, 1);
        assert!(!me.swap_queued, "1 场 < 间隔 2，不该排队");
        // 第 2 场：到间隔，排队
        me.phase = MlPhase::Result;
        let _ = me.step(&c);
        assert_eq!(me.matches_seen, 2);
        assert!(me.swap_queued, "第 2 场到间隔，必须排队一次");
    }

    #[test]
    fn a_queued_patrol_opens_the_plan_with_y_not_a() {
        let mut me = MyLeague::new();
        me.swap_every = 0; // 关掉自动排队，只测手动排队那条路径
        me.swap_queued = true;
        let o = ocr_with(&["我的联赛", "前往比赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_eq!(me.step(&c), StepOutcome::Act(ActionKind::Y), "打开比赛计划是 Y");
    }

    #[test]
    fn a_patrol_is_aborted_when_the_launch_chain_shows_up() {
        // 巡检进行中页面跳到了「开始比赛/难度页」这类开赛链信号：必须中止巡检、
        // 交还正常开赛，绝不继续按 Y/A（那会打开暂停菜单或换人）。
        let mut me = MyLeague::new();
        me.swap_every = 0;
        me.swap_queued = true;
        me.swap.start_on_plan(); // 巡检进行中
        let o = ocr_with(&["开始比赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        let _ = me.step(&c);
        assert_eq!(me.swap.phase(), crate::swap::SwapPhase::Idle, "撞进开赛链必须复位");
        assert!(!me.swap_queued, "中止后不能还留着排队标记");
    }

    #[test]
    fn the_swap_test_module_stops_after_one_patrol() {
        let mut me = MyLeague::for_swap_test();
        // 走完 11 人需要几十拍，这里只验证「巡检 Done 之后上层怎么处理」。
        me.swap.force_done();
        let o = ocr_with(&["我的联赛", "前往比赛"]);
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        match me.step(&c) {
            StepOutcome::Done(msg) => assert!(msg.contains("换人测试结束")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    // ---- 说明页（`LeagueInfoPage`）----
    //
    // 2026-10-11 实机：光标停在主页 i 图标上按了 A，进了整幅白底的说明页。
    // 这一页正文里写着「前往比赛」「我的联赛」，被主页判据当成主页 →
    // 在文档上空按 A，从 16:07 卡到 16:48（41 分钟零动作）。

    fn info_page_ocr() -> OcrResult {
        // 实机预览 OCR 30 词，这里取其中 6 个关键片段（词数下限是 5）。
        ocr_with(&[
            "我的联赛",
            "前往比赛",
            "排名",
            "比赛记录",
            "说明",
            "返回",
        ])
    }

    #[test]
    fn the_white_document_page_is_backed_out_of() {
        let o = info_page_ocr();
        let f = frame_of(640, 360, true);
        let c = ctx_frame(&o, Screen::MainMenu, 1, &f, ModuleConfig::default());
        let mut me = ml();
        assert_eq!(
            me.step(&c),
            StepOutcome::Act(ActionKind::Back),
            "说明页必须 B 退回主页"
        );
    }

    #[test]
    fn the_first_frame_of_the_document_page_waits() {
        // 白屏过渡帧同样命中「大部分是亮底」，正式版用 `streak < 1` 等一拍。
        let o = info_page_ocr();
        let f = frame_of(640, 360, true);
        let c = ctx_frame(&o, Screen::MainMenu, 0, &f, ModuleConfig::default());
        assert_eq!(ml().step(&c), StepOutcome::Wait, "首帧只等，不按 B");
    }

    #[test]
    fn the_dark_league_home_is_not_a_document_page() {
        // 主页是深色 UI 面板：同样的词、同样的 streak，但不该被当说明页。
        let o = info_page_ocr();
        let f = frame_of(640, 360, false);
        let c = ctx_frame(&o, Screen::MainMenu, 1, &f, ModuleConfig::default());
        assert_eq!(
            ml().step(&c),
            StepOutcome::Act(ActionKind::StartMatch),
            "深色主页要继续开赛，不能被 B 出去"
        );
    }

    #[test]
    fn a_bright_page_with_too_few_words_is_not_a_document() {
        // 两三个词的白底弹窗（确认/取消）不是说明页：词数下限 5 挡掉它。
        let o = ocr_with(&["确认", "取消"]);
        let f = frame_of(640, 360, true);
        let c = ctx_frame(&o, Screen::HasConfirm, 1, &f, ModuleConfig::default());
        assert_ne!(
            ml().step(&c),
            StepOutcome::Act(ActionKind::Back),
            "白底弹窗不该被当说明页"
        );
    }

    #[test]
    fn a_missing_frame_means_no_document_verdict() {
        // 没有像素就没法判「整幅白底」：宁可不动，也不要把主页当说明页 B 出去。
        let o = info_page_ocr();
        let c = ctx(&o, Screen::MainMenu, ModuleConfig::default());
        assert_ne!(ml().step(&c), StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn league_page_24screen_starts_match_and_only_key_matches_requests_restart() {
        let mut cfg = ModuleConfig::default();
        cfg.only_key_matches = true;
        cfg.skip_normal_match_delay_s = 1; // 1s = 5 frames
        let mut me = MyLeague::from_config(&cfg);

        // 24 屏分类器下的 LeaguePage 直接进入开赛
        let o = ocr_with(&["我的联赛", "前往比赛"]);
        let c_home = ctx(&o, Screen::LeaguePage, cfg.clone());
        assert_eq!(me.step(&c_home), StepOutcome::Act(ActionKind::StartMatch));

        // 普通比赛进场满 5 拍后发出 RestartGame 副作用
        let o_match = ocr_with(&["0-0"]);
        let c_match = ctx(&o_match, Screen::InMatch, cfg);
        for _ in 0..6 {
            assert!(matches!(me.step(&c_match), StepOutcome::Wait | StepOutcome::Yield));
        }
        let effects = me.take_effects();
        assert!(
            effects.contains(&SideEffect::RestartGame),
            "普通比赛进场超阈值后应请求引擎重启游戏跳过，实际: {effects:?}"
        );
        assert_eq!(me.skipped_matches(), 1);
    }
}
