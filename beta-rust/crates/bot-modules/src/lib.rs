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

pub mod home_guide;
pub mod steplog;
pub mod myleague;
pub mod post_match;
pub mod purchase;
pub mod pages;
pub mod cn_ladder;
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

pub use registry::{create, names, scenario_for};

/// 一轮执行的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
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
    /// 模块自己的配置（不同模块字段不同，用统一快照）。
    pub config: ModuleConfig,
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
}

/// 一个挂机模块。
pub trait Scenario {
    /// 模块 id（必须等于 `catalog::ids::*`）。
    fn id(&self) -> &'static str;

    /// 当前是否在比赛中（引擎用它把诊断挡在比赛外）。
    fn in_match(&self) -> bool;

    /// 跑一轮。
    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome;

    /// 复位（游戏重启后由引擎调用）。
    fn reset(&mut self);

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

/// 通用的「下一步/确认」判定：弹窗 > 难度页 > 结算 > 菜单。
///
/// 这是七模块共用的菜单推进阶梯，顺序有硬约束（与 `bot_engine::decide` 一致）：
/// 弹窗盖在任何页面之上，必须最先处理。
pub fn advance(ctx: &ModuleContext<'_>) -> StepOutcome {
    // 按**证据强度**分级，不是一律保守。
    //
    // 上一版把这里收成「全 Wait」，结果 153 张真实截图的决策率
    // 从 99.3% 掉到 74.5% —— 掉下去的 38 张里很多是**该按的**
    // （暂停菜单、跳过横幅、赛事列表）。那说明「一刀切保守」也是错的。

    // 1) 结算页：连按推进（只关掉奖励展示，安全）
    if ctx.screen == Screen::FullTime {
        return StepOutcome::Act(ActionKind::AdvanceResult);
    }

    // 2) **明确的推进词**：这些词本身就是指令。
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
    if ctx.ocr.contains_any(&ADVANCE_WORDS) {
        return StepOutcome::Act(ActionKind::Confirm);
    }

    // 3) 弹窗 + 通用确认词（两个证据）
    if ctx.screen == Screen::HasConfirm
        && ctx.ocr.contains_any(&["确认", "確定", "下一步", "继续"])
    {
        return StepOutcome::Act(ActionKind::Confirm);
    }

    // 4) 其它一律 Wait —— **特别是 MatchMenu**。
    //
    // `MatchMenu` 是宽泛分类（探针把所有深色画面都归到这里：
    // 深色壁纸、深色菜单、任意列表）。据此按「开赛」等于盲按。
    // 实测第 25 轮 --smoke：桌面壁纸上连按 4 次 StartMatch。
    //
    // 需要开赛的模块必须自己显式处理（见 myleague 的 PAGE_MARKERS 闸门）。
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(ocr: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            screen,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            config: ModuleConfig::default(),
        }
    }

    #[test]
    fn popup_without_button_word_waits() {
        // Popup 分类但没有确认类词：可能是纯提示弹窗（「正在连接」），
        // 也可能是付款确认 —— 没读到按钮词就不按。
        let ocr = OcrResult::empty();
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
    fn explicit_advance_word_triggers_on_any_screen() {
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
}
