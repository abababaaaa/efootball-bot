//! bot-modules —— 七模块状态机框架。对应 C# `Core/Bot/Scenarios`（13,141 行）。
//!
//! ## 分层（与 AGENTS.md 一致）
//!
//! ```text
//!   Modules/      注册表：谁存在、属于哪个服、能不能接力  → bot_core::catalog
//!   Match/        共享层：分类、决策、场次记账            → bot_engine::{decide, session}
//!   Scenarios/    模块层：每个模块自己的菜单流程          → 本 crate
//! ```
//!
//! ## 本 crate 的边界
//!
//! - **只做「菜单流程」**：认当前界面 → 决定下一步按什么 → 检查该模块的停止条件；
//! - **不做场次记账**（归 `bot_engine::Session`），**不做手柄**（归 `bot_input`），
//!   **不做界面分类的底层实现**（归 `bot_engine::decide` + `bot_vision`）；
//! - 模块之间**互不引用**：每个模块只依赖 `ModuleContext`，不 `use` 另一个模块。
//!
//! ## 为什么用 trait 而不是 match
//!
//! C# 侧每个模块是一个类（`MyLeagueScenario` 等），引擎只认 `IScenario`。
//! 这里照搬：引擎持有 `Box<dyn Scenario>`，加模块不改引擎。

use bot_core::catalog;
use bot_core::BotModule;
use bot_engine::decide::{ActionKind, Screen};
use bot_vision::{OcrResult, OcrText};

pub mod guarded_queue;
pub mod home_guide;
pub mod steplog;
pub mod myleague;
pub mod post_match;
pub mod purchase;
pub mod pages;
pub mod cn_ladder;
pub mod cn_giftcode;
pub mod cn_weekly_brain;
pub mod cn_myleague;
pub mod cn_advance;
pub mod cn_reward;
pub mod cursor;
pub mod hub_tile;
pub mod items;
pub mod ladder;
pub mod layout;
pub mod layout_cn;
pub mod layout_diff;
pub mod layout_filter;
pub mod layout_stud;
pub mod layout_swap;
pub mod stud;
pub mod swap;
pub mod trainframes;
pub mod weekly;
pub mod weekly_brain;
pub mod cn_weekly;
pub mod registry;

pub use guarded_queue::GuardedQueue;
pub use registry::{create, names, scenario_for};

/// 一轮执行的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
    /// 明确允许引擎处理推进提示，Wait 则保留控制权。
    Yield,
    /// 发一个手柄动作，然后继续。
    Act(ActionKind),
    /// 什么都不做，等下一帧。
    Wait,
    /// 本模块的活干完了，可以停止或接力。
    Done(String),
    /// 出错了（需要上层记录并决定是否停）。
    Error(String),
}

/// 模块运行时能看到的全部上下文。
///
/// 故意做成「只读快照」而不是让模块自己抓帧/发手柄：
/// 这样模块是纯函数式的，单测不需要任何设备。
pub struct ModuleContext<'a> {
    /// 本轮已验证的推进策略，静态截图与独立模块测试没有动作历史。
    pub advance: Option<bot_engine::feedback::Advice>,
    /// 引擎单帧融合并跨帧追踪后的结构化 UI 视图（含 `stable_frames`）；独立单测为 `None`。
    pub tracked_ui: Option<&'a bot_engine::ui_fusion::UiScene>,
    /// 会话资源账本中最近有效的「我的联赛积分」余额，供商店预检与对账使用。
    pub known_points: Option<u32>,
    /// 当前界面。
    pub screen: Screen,
    /// 本帧的 OCR 结果。
    pub ocr: &'a OcrResult,
    /// 连续看到同一界面的轮数。
    pub streak: u32,
    /// 本模块已完成的场次（由会话层维护，模块只读）。
    pub matches_done: u64,
    /// 本模块的关键场场次。
    pub key_matches: u64,
    /// 本帧的原始像素（BGRA，行优先）。没有真实抓帧时为 `None`。
    ///
    /// 为什么模块要能看到像素：国服赛后「球员评价」页那块白色大卡**没有任何独立
    /// 可 OCR 的按钮**——推进键就是卡本身，位置随版本在 x 0.03~0.24 / y 0.02~0.88
    /// 之间变，只能靠像素探针（[`bot_vision::locate_result_card`]）定位。缺这一档
    /// 时落点会退回右下 `(0.870,0.920)`，而那正好压着「RS ● ● ●」翻页指示，
    /// 实测 150+ 轮原地不动（2026-11-25 23:52）。
    ///
    /// 测试里给 `None` 即可：探针在无帧时会自然落到页面兜底档。
    pub frame: Option<(&'a [u8], u32, u32)>,
    /// 本帧 YOLO 检测出的具体元素框（按钮、弹窗框、焦点框、绿勾、锁图标、红点等）。
    pub dets: &'a [bot_engine::DetBox],
    /// 模块自己的配置（不同模块字段不同，用统一快照）。
    pub config: ModuleConfig,
}

impl<'a> ModuleContext<'a> {
    /// 遍历本帧指定类别的全部检测框。
    pub fn dets_of(&self, class: bot_engine::DetClass) -> impl Iterator<Item = &bot_engine::DetBox> {
        self.dets.iter().filter(move |d| d.class == class)
    }

    /// 返回本帧指定类别置信度最高的一个检测框。
    pub fn best_det(&self, class: bot_engine::DetClass) -> Option<&bot_engine::DetBox> {
        self.dets_of(class)
            .max_by(|a, b| a.score.total_cmp(&b.score))
    }

    /// 本帧是否存在指定类别的检测框。
    pub fn has_det(&self, class: bot_engine::DetClass) -> bool {
        self.dets.iter().any(|d| d.class == class)
    }

    /// 查找中心落在归一化矩形 `[x0..=x1, y0..=y1]` 内、置信度最高的指定类别检测框。
    pub fn det_in_region(
        &self,
        class: bot_engine::DetClass,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    ) -> Option<&bot_engine::DetBox> {
        self.dets_of(class)
            .filter(|d| {
                let cx = d.cx();
                let cy = d.cy();
                cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1
            })
            .max_by(|a, b| a.score.total_cmp(&b.score))
    }

    /// 融合本帧 OCR 词与 YOLO 检测框，产出带安全护栏的结构化界面元素视图。
    ///
    /// 优先零拷贝借用引擎跨帧追踪过的 `tracked_ui`（携带 `stable_frames`）；
    /// 独立模块单测或无预计算视图时按需构造，`self.dets` 为空时零开销返回空视图。
    pub fn ui_scene(&self) -> std::borrow::Cow<'_, bot_engine::ui_fusion::UiScene> {
        if let Some(scene) = self.tracked_ui {
            return std::borrow::Cow::Borrowed(scene);
        }
        if self.dets.is_empty() {
            return std::borrow::Cow::Owned(bot_engine::ui_fusion::UiScene::default());
        }
        let words: Vec<bot_engine::ui_fusion::UiWord<'_>> = self
            .ocr
            .words
            .iter()
            .map(|w| bot_engine::ui_fusion::UiWord {
                text: &w.text,
                x: w.x,
                y: w.y,
                w: w.w,
                h: w.h,
            })
            .collect();
        std::borrow::Cow::Owned(bot_engine::ui_fusion::UiScene::from_words(&words, self.dets))
    }
}

/// 模块配置快照。字段与 `AppConfig` 的模块段一一对应。
#[derive(Debug, Clone, Default)]
pub struct ModuleConfig {
    /// 完成 N 场后停（0 = 无限）。
    pub stop_after_matches: u64,
    /// 完成 N 场关键比赛后停（0 = 无限）。
    pub stop_after_key_matches: u64,
    /// 达到组别后停（0 = 不启用，仅 AI 天梯用）。
    pub stop_at_division: i32,
    /// 比赛难度（我的联赛/国服周活动）。
    pub difficulty: String,
    /// 赛事等级（周活动）。
    pub event_level: String,
    /// 满级换人间隔场次（0 = 关闭巡检）。
    pub auto_swap_every_matches: u64,
    /// 全部刷完后要接力过去的模块 id（空 = 直接结束会话）。
    ///
    /// 只有周活动用（正式版 `Weekly.AfterCompleteModule`）。做成通用字段而不是
    /// 「周活动专用」，是因为接力本身是模块层共用的能力：以后别的模块想接力，
    /// 不用再改一次 `ModuleConfig` 与 `brain_adapter` 两处。
    pub after_complete_module: String,
    /// 是否购买「经验值加成」道具（我的联赛）。
    pub buy_exp_boost: bool,
    /// 经验值加成的档位：`2x` / `3x` / `4x`。
    pub exp_boost_level: String,
    /// 是否购买「主教练强化」（我的联赛）。
    pub buy_coach_boost: bool,
    /// 是否购买「状态加成」道具（我的联赛）。
    pub buy_condition_boost: bool,
    /// 状态加成的档位：`普通+` / `好+` / `杰出`。
    pub condition_level: String,
    /// 赛后活动任务页（活动地图）是否自动推进（`PostMatchActivity.AutoAdvanceWeeklyTasks`）。
    ///
    /// 只有支持赛后活动地图的模块读它（正式版 `SupportsPostMatchActivity => true` 的
    /// 是 `intl` / `intlweekly` / `intlladder`；两个国服模块显式关掉）。开关在设置页，
    /// 默认关 —— 自动推进会消耗玩家的「地图前进步数」，那是玩家自己省下来的资源。
    pub auto_advance_post_match: bool,
    /// 只打关键比赛（普通比赛进场后重启游戏跳过，仅国际服「我的联赛」使用）。
    pub only_key_matches: bool,
    /// 只打关键比赛：开赛后延迟多少秒再重启跳过普通比赛（默认 15s）。
    pub skip_normal_match_delay_s: u64,
    /// 种马购买：门将购买数量（`StudTraining.BuyGoalkeeperCount`）。
    pub stud_buy_gk: u32,
    /// 种马购买：外场球员购买数量（`StudTraining.BuyOutfieldCount`）。
    pub stud_buy_outfield: u32,
    /// 种马培训：每名种马打几张技能卡（`StudTraining.SkillCardCount`）。
    pub stud_skill_cards: u32,
    /// 种马培训：打满全部 5 个追加技能槽（`StudTraining.SkillCardAll`）。
    pub stud_skill_all: bool,
    /// 种马培训：培训名单是否包含门将（`StudTraining.TrainGoalkeepers`）。
    pub stud_train_gk: bool,
    /// 国服礼包码：用户勾选待兑换的礼包码队列。
    pub gift_codes: Vec<String>,
}

/// 一个挂机模块。
pub trait Scenario {
    /// 物品购买期间由场景独占弹窗处理，避免普通确认抢先付款。
    fn handles_item_prompts(&self) -> bool {
        false
    }

    /// 模块 id（必须等于 `catalog::ids::*`）。
    fn id(&self) -> &'static str;

    /// 当前是否在比赛中（引擎用它把诊断挡在比赛外）。
    fn in_match(&self) -> bool;

    /// 跑一轮。
    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome;

    /// 复位（游戏重启后由引擎调用）。
    fn reset(&mut self);

    /// 引擎放弃整批导航动作。保留业务进度、重试预算及待核对交易。
    fn invalidate_plan(&mut self) {}

    /// 切页默认放弃待发键。跨页导航和选择后核验由对应模块检查通行条件。
    fn on_page_change(&mut self, _page: Screen) {
        self.invalidate_plan();
    }

    /// 引擎完成本拍动作执行后的回执通知（两阶段动作回执）。
    fn on_action_receipt(&mut self, _action: ActionKind, _receipt: bot_engine::ActionReceipt) {}

    /// 游戏进程重启后的回调（如「只打关键比赛」杀进程重启后）。默认退回 [`Scenario::reset`]。
    fn on_game_restarted(&mut self, _success: bool) {
        self.reset();
    }

    /// 注入会话启动时的模块配置（`registry::create` 无参构造，由适配层在启动时调用一次）。
    fn apply_config(&mut self, _cfg: &ModuleConfig) {}

    /// 本次会话累计检出的满级球员数（用于 GUI 统计上报）。
    fn players_maxed(&self) -> u64 {
        0
    }

    /// 本次会话「只打关键比赛」累计跳过的普通场次数（不计入完成场次）。
    fn skipped_matches(&self) -> u64 {
        0
    }

    /// 注册表里的元数据。
    fn meta(&self) -> &'static BotModule {
        catalog::find(self.id()).expect("模块 id 必须在注册表里")
    }

    /// 取走本拍积压的副作用（日志 / 存帧）。
    ///
    /// 模块是纯状态机：它不该持有 IO，也不该自己写盘。需要落盘时把请求攒起来，
    /// 由引擎在 `step` 之后取走并执行。默认没有副作用。
    fn take_effects(&mut self) -> Vec<bot_engine::SideEffect> {
        Vec::new()
    }
}

/// 判断停止条件。所有模块共用，避免各写一份。
pub fn check_stop(ctx: &ModuleContext<'_>) -> Option<String> {
    if ctx.config.stop_after_matches > 0 && ctx.matches_done >= ctx.config.stop_after_matches {
        return Some(format!("已完成 {} 场，达到设定值", ctx.matches_done));
    }
    if ctx.config.stop_after_key_matches > 0
        && ctx.key_matches >= ctx.config.stop_after_key_matches
    {
        return Some(format!(
            "已完成 {} 场关键比赛，达到设定值",
            ctx.key_matches
        ));
    }
    None
}

/// 国服比赛内右上角「跳过比赛」横幅的绿勾像素探针（对应正式版 `MatchBrain.SkipBannerHasCheck`）。
///
/// 窗口右上 `x: 0.930..0.990, y: 0.015..0.095` 内统计 `G > 90 && G - R > 30 && G - B > 30`
/// 的绿色勾号像素；达到 30 像素表示横幅已亮起可跳过。
/// 测试环境无真实像素帧（`frame == None`）时放行返回 `true`。
pub fn skip_banner_has_check(frame: Option<(&[u8], u32, u32)>) -> bool {
    let Some((bgra, w, h)) = frame else {
        return true;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return true;
    }
    let x0 = ((w as f64 * 0.945) as u32).min(w);
    let x1 = ((w as f64 * 0.990) as u32).min(w);
    let y0 = ((h as f64 * 0.025) as u32).min(h);
    let y1 = ((h as f64 * 0.090) as u32).min(h);
    let mut green = 0u32;
    for y in y0..y1 {
        let row = (y * w) as usize * 4;
        for x in x0..x1 {
            let idx = row + (x as usize) * 4;
            let b = bgra[idx] as i32;
            let g = bgra[idx + 1] as i32;
            let r = bgra[idx + 2] as i32;
            if g > 90 && g - r > 30 && g - b > 30 {
                green += 1;
                if green >= 30 {
                    return true;
                }
            }
        }
    }
    false
}

/// 国服赛中「跳过比赛」横幅是否已真正满足可跳过条件。
///
/// 2026-12-06 实机修复：横幅「跳过比赛 / 至少打进 1/3 球且领先」里的进度数字 `1`
/// 本身是绿色，仅靠绿像素计数会误判成绿勾。现在先解析文本里的 `a/b` 进度分数：
/// - 只要存在未达成进度 `a < b`（如 `0/3`、`1/3`、`2/3`），立即返回 `false`；
/// - 出现「至少打进 / 至少进 / 落后」但没有 `a >= b` 达标证据时，也返回 `false`；
/// - 通过文本门控后再复核右上角绿勾像素。
pub fn can_skip_cn_match(ocr: &bot_vision::OcrResult, frame: Option<(&[u8], u32, u32)>) -> bool {
    if !ocr.contains_any(&["跳过比赛", "跳過比賽"]) || ocr.contains("累计进球") {
        return false;
    }
    let joined = ocr.joined_text();
    let bytes = joined.as_bytes();
    let mut saw_completed_fraction = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            // 向前读分子数字
            let mut l = i;
            while l > 0 && bytes[l - 1].is_ascii_digit() {
                l -= 1;
            }
            // 向后读分母数字
            let mut r = i + 1;
            while r < bytes.len() && bytes[r].is_ascii_digit() {
                r += 1;
            }
            if l < i && r > i + 1 {
                if let (Ok(a), Ok(b)) = (
                    joined[l..i].parse::<u32>(),
                    joined[i + 1..r].parse::<u32>(),
                ) {
                    if b > 0 && b <= 20 {
                        if a < b {
                            return false;
                        }
                        saw_completed_fraction = true;
                    }
                }
            }
        }
        i += 1;
    }
    if (joined.contains("至少打进") || joined.contains("至少进") || joined.contains("落后"))
        && !saw_completed_fraction
    {
        return false;
    }
    skip_banner_has_check(frame)
}

/// 比赛中是否出现可立即按 A 跳过的过场/回放/庆祝/右下角下一步小框（任一命中即立刻按 A）：
/// 1. OCR 出现「比赛回放 / 比賽回放 / 今天的进球 / 今天的進球 / 本场进球」；
/// 2. 右下角出现「下一步 / Next / 继续」小框（`x >= 0.72 && y >= 0.80`）；
/// 3. 国际服（`cn == false`）右上角出现粉红描边黑色跳过胶囊 `[≡ ▶]`（`x ∈ [0.84, 0.975], y ∈ [0.035, 0.120]`）。
///    国服赛中 HUD 会误触该粉红胶囊探针导致纯踢球阶段每 3 秒发 A，因此 `cn == true` 时跳过像素胶囊检查。
pub fn is_in_match_cutscene_skip(
    ocr: &bot_vision::OcrResult,
    frame: Option<(&[u8], u32, u32)>,
) -> bool {
    is_in_match_cutscene_skip_for(ocr, frame, false)
}

pub fn is_in_match_cutscene_skip_for(
    ocr: &bot_vision::OcrResult,
    frame: Option<(&[u8], u32, u32)>,
    cn: bool,
) -> bool {
    // 顶部「精彩回放」横幅（国服赛后精彩回放过场）：无「跳过」文字、按 A 退不出，
    // 必须命中，交给赛中快通道按 RT 跳过（2027-01-02 实机卡 15 分钟）。
    if bot_vision::quick::is_highlights_replay_banner(ocr) {
        return true;
    }
    if ocr.contains_any(&[
        "比赛回放",
        "比賽回放",
        "今天的进球",
        "今天的進球",
        "本场进球",
        "本場進球",
    ]) {
        return true;
    }
    // 右下角「下一步」小框（过场/中场/赛中提示，带或不带 [A] 图标粘连）
    if !ocr.contains_any(&["取消", "关闭"]) {
        let has_br_next = ocr.words.iter().any(|w| {
            if w.x < 0.72 || w.y < 0.80 {
                return false;
            }
            let s = w.norm().norm().to_string();
            let lower = s.to_lowercase();
            s.contains("下一步")
                || s.contains("继续")
                || s.contains("繼續")
                || lower == "next"
                || lower.ends_with("next")
        });
        if has_br_next {
            return true;
        }
    }
    if cn {
        return false;
    }
    let Some((bgra, w, h)) = frame else {
        return false;
    };
    bot_vision::has_top_right_skip_capsule(bgra, w, h)
}

/// 通用的「下一步/确认」判定：弹窗 > 难度页 > 结算 > 菜单。
///
/// 这是七模块共用的菜单推进阶梯，顺序有硬约束（与 `bot_engine::decide` 一致）：
/// 弹窗盖在任何页面之上，必须最先处理。
pub fn advance(ctx: &ModuleContext<'_>) -> StepOutcome {
    // 1) 结算页：连按推进（只关掉奖励展示，安全）
    if ctx.screen == Screen::FullTime {
        return StepOutcome::Act(ActionKind::AdvanceResult);
    }

    // 2) 24 屏精确分类页（对齐正式版 `MatchBrain.Decide`）
    match ctx.screen {
        // 只有 ItemPurchase 可在核验后发出付款键。
        Screen::PurchaseDialog => return StepOutcome::Act(ActionKind::Back),
        Screen::KeyMatchDialog => {
            // 默认焦点在下方「取消」，先上移再确认
            return StepOutcome::Act(ActionKind::UpConfirm);
        }
        Screen::PaymentConfirmDialog | Screen::MatchStartPage | Screen::CampaignGridPage => {
            return StepOutcome::Act(ActionKind::Confirm);
        }
        Screen::CnMatchPause => {
            if is_cn_skip_confirm_dialog(ctx.ocr) {
                return StepOutcome::Act(decide_cn_skip_confirm_action(ctx.ocr, ctx.frame));
            }
            if ctx.ocr.contains("对局获胜") {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Act(ActionKind::Back);
        }
        Screen::GachaPage
        | Screen::AnnouncementPage
        | Screen::MatchHistory
        | Screen::LeagueSquadPage => {
            return StepOutcome::Act(ActionKind::Back);
        }
        Screen::LeagueInfoPage => {
            if ctx.streak < 1 {
                return StepOutcome::Wait;
            }
            return StepOutcome::Act(ActionKind::Back);
        }
        Screen::TitleScreen => {
            return StepOutcome::Act(ActionKind::X);
        }
        Screen::BootSplash | Screen::NotLoggedIn => {
            if ctx.streak < 3 {
                return StepOutcome::Act(ActionKind::LoginNav);
            }
            return StepOutcome::Act(ActionKind::Confirm);
        }
        _ => {}
    }

    // 3) **明确的推进词**：这些词本身就是指令。
    //
    // 与 MatchMenu 的区别：MatchMenu 是模糊的「形态分类」，
    // 而「跳过」「继续」「下一步」是**内容层面的明确指令**——
    // 页面上写着「跳过横幅」，那按确认就是对的。
    //
    // 排除掉「确认」二字：它太通用（付款确认、删除确认都用它），
    // 交给下面的 Popup 分支处理更稳。
    const ADVANCE_WORDS: [&str; 8] = [
        "跳过", "略過", "继续", "繼續", "下一步", "确定", "確定", "关闭",
    ];
    if ctx.screen != Screen::Unknown && ctx.ocr.contains_any(&ADVANCE_WORDS) {
        return StepOutcome::Act(ActionKind::Confirm);
    }

    // 4) 弹窗 + 通用确认词 / 赛中回放进球提示（兜底，避免落入 Wait 干等）
    if ctx.screen == Screen::HasConfirm
        && ctx.ocr.contains_any(&[
            "确认", "確定", "下一步", "继续", "比赛回放", "比賽回放", "今天的进球", "今天的進球",
            "本场进球", "本場進球",
        ])
    {
        return StepOutcome::Act(ActionKind::Confirm);
    }

    // 4b) 游戏外且无弹窗时：若命中右下角「下一步/继续」或强蓝推进键（quick_advance_for 已否决
    //     取消/设置/导航/消费词及弹窗按钮行），立刻按 A 推进（覆盖赛后「经验值」等 OCR 漏字页）。
    if ctx.screen != Screen::Unknown
        && !ctx.screen.is_menu_like()
        && bot_vision::quick::quick_advance_for(Some(ctx.ocr), ctx.frame, false).is_some()
    {
        return StepOutcome::Act(ActionKind::Confirm);
    }

    // 5) 其它一律 Wait —— **特别是 MatchMenu**。
    StepOutcome::Wait
}

/// 从 OCR 里读难度档位是否与配置一致（不一致时要改选）。
///
/// 返回 `Some(当前档位)`；读不到返回 `None`（此时按游戏默认直接确认，
/// 这是 C# 侧的既定策略，避免「读不到就永远卡在难度页」）。
pub fn read_difficulty(ocr: &OcrResult) -> Option<String> {
    const LEVELS: [&str; 7] = ["新手", "业余", "标准", "职业", "顶尖球员", "超级球星", "传奇"];
    for level in LEVELS {
        if ocr.contains(level) {
            return Some(level.to_string());
        }
    }
    None
}

/// 归一化后的整帧文本（排障/日志用）。
pub fn screen_text(ocr: &OcrResult) -> String {
    OcrText::new(&ocr.joined_text()).norm().to_string()
}

/// 跳过比赛确认弹窗（「确认跳过」+「关闭」）。
pub fn is_cn_skip_confirm_dialog(ocr: &OcrResult) -> bool {
    ocr.contains("确认跳过")
        || ocr.contains("确定跳过")
        || ocr.contains("以当前比分跳过")
        || ocr.contains("跳过比赛后")
        || (ocr.contains("关闭") && ocr.contains("跳过比赛"))
}

/// 跳过比赛确认弹窗的完整退阶处理（默认光标在下方「关闭」）：
/// - 第 1~2 轮：若青蓝焦点已在「确认跳过」则直接 A，否则 `UpConfirm`（先上移光标再 A）；
/// - 第 3 轮：退阶后台鼠标点击「确认跳过」（OCR 定位，兜底 `(0.500, 0.660)`）；
/// 国服「跳过比赛确认弹窗」推进：
/// - 命中高置信独立「确认跳过 / 确定跳过」OCR 按钮时：第 1 轮直接后台鼠标点击（实机 100% 一次生效，
///   省去前两轮手柄上+A 白耗）；第 2 轮手柄兜底；第 3 轮后台鼠标兜底；第 4 轮起前台鼠标兜底。
/// - 未命中独立 OCR 按钮时：保留原安全顺序（第 1~2 轮手柄上+A → 第 3 轮后台鼠标 → 第 4 轮起前台鼠标）。
pub fn step_cn_skip_confirm_dialog(
    ctx: &ModuleContext<'_>,
    effects: &mut Vec<bot_engine::SideEffect>,
) -> StepOutcome {
    let attempt = ctx.streak.max(1);
    let ocr_pt = ctx
        .ocr
        .words
        .iter()
        .filter(|w| w.y >= 0.55 && w.y <= 0.72)
        .find(|w| {
            let s = w.norm().norm().to_string();
            s.chars().count() <= 6 && (s.contains("确认跳过") || s.contains("确定跳过"))
        })
        .map(|w| (w.x, w.center_y(), "OCR确认跳过"));

    // 高置信 OCR 按钮命中时首轮直接后台鼠标点；第 2 轮改走手柄兜底。
    let prefer_gamepad = if ocr_pt.is_some() {
        attempt == 2
    } else {
        attempt <= 2
    };
    if prefer_gamepad {
        let act = decide_cn_skip_confirm_action(ctx.ocr, ctx.frame);
        effects.push(bot_engine::SideEffect::Log {
            level: "Info",
            text: format!(
                "跳过比赛确认弹窗（第{attempt}轮）：{}",
                if act == ActionKind::Confirm {
                    "蓝底已在「确认跳过」→ 直接 A"
                } else {
                    "向上移动光标到「确认跳过」→ A"
                }
            ),
        });
        return StepOutcome::Act(act);
    }
    let (x, y, where_) = ocr_pt.unwrap_or((0.500, 0.660, "确认跳过兜底坐标"));
    let foreground = attempt >= 4;
    effects.push(bot_engine::SideEffect::Log {
        level: if foreground { "Warn" } else { "Info" },
        text: format!(
            "跳过比赛确认弹窗（第{attempt}轮）：{}鼠标点击({where_} {x:.3},{y:.3})",
            if foreground { "前台" } else { "后台" }
        ),
    });
    effects.push(bot_engine::SideEffect::Click {
        x,
        y,
        hold_ms: 0,
        foreground,
    });
    StepOutcome::Wait
}

/// 跳过比赛确认弹窗的按键决策（无 effects 时使用）：
/// 默认光标在下方「关闭」（双按钮 → 上移+A）；若像素探针已确认蓝底焦点停在「确认跳过」上，则直接 A。
pub fn decide_cn_skip_confirm_action(
    ocr: &OcrResult,
    frame: Option<(&[u8], u32, u32)>,
) -> ActionKind {
    match bot_vision::popup::decide(Some(ocr), frame).0 {
        bot_vision::PopupAction::PressConfirm => ActionKind::Confirm,
        _ => ActionKind::UpConfirm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(ocr: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        }
    }

    #[test]
    fn popup_without_button_word_waits() {
        // Popup 分类但没有确认类词：可能是纯提示弹窗（「正在连接」），
        // 也可能是付款确认 —— 没读到按钮词就不按。
        let ocr = OcrResult::empty();
        assert_eq!(advance(&ctx(&ocr, Screen::Unknown)), StepOutcome::Wait);
        let c = ctx(&ocr, Screen::HasConfirm);
        assert_eq!(
            advance(&c),
            StepOutcome::Wait,
            "弹窗没读到确认词时不按"
        );
    }

    #[test]
    fn generic_confirm_word_on_menu_does_not_trigger() {
        // 「确认」太通用（付款确认/删除确认都用它），
        // 单看它出现在菜单页上不该触发按键。
        let mut ocr = OcrResult::default();
        ocr.words
            .push(bot_vision::OcrWord::new("确认", 0.5, 0.5, 0.1, 0.02));
        let c = ctx(&ocr, Screen::MainMenu);
        assert_eq!(
            advance(&c),
            StepOutcome::Wait,
            "通用确认词在菜单页不盲按"
        );
    }

    #[test]
    fn advance_word_requires_known_screen() {
        // 「跳过」是内容层面的明确指令 —— 页面上写着「跳过横幅」，
        // 那按确认就是对的，不需要额外的形态分类佐证。
        let mut ocr = OcrResult::default();
        ocr.words
            .push(bot_vision::OcrWord::new("跳过", 0.5, 0.5, 0.1, 0.02));
        let c = ctx(&ocr, Screen::MainMenu);
        assert_eq!(advance(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn confirm_word_with_popup_triggers() {
        // 两个条件都满足才按：Popup 分类 + 确认类词
        let mut ocr = OcrResult::default();
        ocr.words
            .push(bot_vision::OcrWord::new("下一步", 0.5, 0.5, 0.1, 0.02));
        let c = ctx(&ocr, Screen::HasConfirm);
        assert_eq!(advance(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn result_advances() {
        let ocr = OcrResult::empty();
        let c = ctx(&ocr, Screen::FullTime);
        assert_eq!(advance(&c), StepOutcome::Act(ActionKind::AdvanceResult));
    }

    #[test]
    fn menu_does_not_start_match_blindly() {
        // MatchMenu 是宽泛分类（任何深色画面都算），不能据此开赛。
        // 实测第 25 轮 --smoke：桌面壁纸上连按 4 次 StartMatch。
        // 需要开赛的模块自己加页面特征词闸门（见 myleague 的 PAGE_MARKERS）。
        let ocr = OcrResult::empty();
        let c = ctx(&ocr, Screen::MainMenu);
        assert_eq!(
            advance(&c),
            StepOutcome::Wait,
            "宽泛的 MatchMenu 不该盲按开赛"
        );
    }

    #[test]
    fn unknown_waits() {
        let ocr = OcrResult::empty();
        let c = ctx(&ocr, Screen::Unknown);
        assert_eq!(advance(&c), StepOutcome::Wait);
    }

    #[test]
    fn stop_condition_matches() {
        let ocr = OcrResult::empty();
        let mut c = ctx(&ocr, Screen::MainMenu);
        c.config.stop_after_matches = 3;
        c.matches_done = 3;
        assert!(check_stop(&c).is_some());

        c.matches_done = 2;
        assert!(check_stop(&c).is_none());
    }

    #[test]
    fn stop_condition_key_matches() {
        let ocr = OcrResult::empty();
        let mut c = ctx(&ocr, Screen::MainMenu);
        c.config.stop_after_key_matches = 2;
        c.key_matches = 2;
        assert!(check_stop(&c).is_some());
    }

    #[test]
    fn zero_limit_never_stops() {
        let ocr = OcrResult::empty();
        let mut c = ctx(&ocr, Screen::MainMenu);
        c.matches_done = 999;
        assert!(check_stop(&c).is_none(), "0 = 无限跑");
    }

    #[test]
    fn difficulty_read_from_ocr() {
        let mut ocr = OcrResult::default();
        ocr.words
            .push(bot_vision::OcrWord::new("传奇", 0.5, 0.5, 0.1, 0.02));
        assert_eq!(read_difficulty(&ocr), Some("传奇".into()));
    }

    #[test]
    fn difficulty_traditional_matches() {
        let mut ocr = OcrResult::default();
        ocr.words
            .push(bot_vision::OcrWord::new("傳奇", 0.5, 0.5, 0.1, 0.02));
        assert_eq!(read_difficulty(&ocr), Some("传奇".into()), "繁体也要认");
    }

    #[test]
    fn difficulty_missing_returns_none() {
        let ocr = OcrResult::empty();
        assert_eq!(read_difficulty(&ocr), None);
    }

    #[test]
    fn module_context_queries_yolo_det_boxes() {
        use bot_engine::{DetBox, DetClass};
        let ocr = OcrResult::empty();
        let dets = [
            DetBox {
                class: DetClass::DialogBox,
                score: 0.92,
                x: 0.20,
                y: 0.15,
                w: 0.60,
                h: 0.70,
            },
            DetBox {
                class: DetClass::BtnConfirm,
                score: 0.85,
                x: 0.40,
                y: 0.70,
                w: 0.20,
                h: 0.08,
            },
            DetBox {
                class: DetClass::BtnConfirm,
                score: 0.95,
                x: 0.80,
                y: 0.88,
                w: 0.15,
                h: 0.08,
            },
        ];
        let mut c = ctx(&ocr, Screen::HasConfirm);
        c.dets = &dets;
        assert!(c.has_det(DetClass::DialogBox));
        assert!(!c.has_det(DetClass::LockIcon));
        assert_eq!(c.best_det(DetClass::BtnConfirm).unwrap().score, 0.95);
        let center_btn = c
            .det_in_region(DetClass::BtnConfirm, 0.30, 0.60, 0.70, 0.85)
            .expect("居中确认按钮应命中");
        assert_eq!(center_btn.score, 0.85);
        assert!(c
            .best_det(DetClass::DialogBox)
            .unwrap()
            .contains_point(center_btn.cx(), center_btn.cy()));
    }

    #[test]
    fn highlights_replay_banner_triggers_cutscene_skip() {
        // 顶部左上「精彩回放」横幅：双服都要命中赛中过场跳过。
        let mut top = OcrResult::default();
        top.words
            .push(bot_vision::OcrWord::new("精彩回放", 0.16, 0.10, 0.1, 0.02));
        assert!(is_in_match_cutscene_skip_for(&top, None, true));
        assert!(is_in_match_cutscene_skip_for(&top, None, false));

        // 底栏「精彩回放」+「全场」（全场统计页）不得触发回放跳过。
        let mut bottom = OcrResult::default();
        bottom
            .words
            .push(bot_vision::OcrWord::new("精彩回放", 0.44, 0.925, 0.1, 0.02));
        bottom
            .words
            .push(bot_vision::OcrWord::new("全场", 0.50, 0.25, 0.1, 0.02));
        assert!(!is_in_match_cutscene_skip_for(&bottom, None, true));
    }
}
