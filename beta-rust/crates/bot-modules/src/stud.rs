//! 种马（球员培育）状态机。对应 C# `Stud/StudFlowController.cs`（1176 行）+ `StudTrainingBrain.cs`。
//!
//! ## 这个模块和其他六个不一样
//!
//! 其他模块是「打比赛」，这个是**买东西 + 训练**，流程完全不同：
//!
//! ```text
//!   主菜单 → 合约 → 特殊球员名单（筛选出要的球员）
//!       ↓
//!   商品详情 → 签下 → 付款确认（花金币）
//!       ↓
//!   我的球队 → 球员筛选（找到刚签的）
//!       ↓
//!   技巧训练 → 选择物品 → 执行训练课（可多次）
//!       ↓
//!   已完成培育 → 下一个
//! ```
//!
//! ## 为什么这个模块最需要「钱」的保护
//!
//! 签球员和用训练物品都**消耗游戏内货币/道具**。C# 侧为此专门做了
//! `StudFlowController` 的确认闸门。这里同样：付款确认页必须停下来核对，
//! 不能盲目连按确认——那是会把金币花光的。
//!
//! 本实现把「付款确认」映射到 `Screen::HasConfirm`，走通用弹窗路径（只按一次确认），
//! 而不是结算页那种连按路径。

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};

use crate::pages::{self, match_rule};
use crate::{check_stop, ModuleContext, Scenario, StepOutcome};

/// 种马流程阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudPhase {
    /// 主菜单。
    Menu,
    /// 球员筛选/名单。
    PlayerList,
    /// 商品详情。
    Product,
    /// 付款确认（花金币，必须谨慎）。
    Payment,
    /// 培育状态（未完成/已完成）。
    Training,
    /// 技巧训练。
    SkillTraining,
    /// 完成。
    Done,
}

pub struct Stud {
    /// 买 / 训两档（对应 C# `StudFlowController(…, bool training)`）。
    ///
    /// 两个模块 id 共用这一个状态机，但起始阶段完全不同：
    /// - `training=false`（`intlstudbuy`）：`BuyGoContract` —— 从合约进特殊球员名单挑人签下；
    /// - `training=true`（`intlstudtrain`）：`TrainGoMyTeam` —— 从我的球队筛出「非门将 /
    ///   未完成培育 / 最低评价」的球员去练技巧。
    ///
    /// 此前不加区分时，训练模块会从「合约」页开始找球员，而用户那时根本不在合约页，
    /// 表现为一路按 A 乱走。C# 侧这句日志也是分档的：
    /// `training ? "[种马培训] 开始：我的球队 → 球员 → 筛选…" : "[种马购买] 开始：门将 N 个、非门将 M 个"`。
    training: bool,
    phase: StudPhase,
    /// 已付款（避免重复签）。
    paid: bool,
    /// 本球员已执行训练次数。
    train_count: u32,
}

impl Default for Stud {
    fn default() -> Self {
        Self::new()
    }
}

impl Stud {
    /// 购买档（`intlstudbuy`）。
    pub fn new() -> Self {
        Self::for_mode(false)
    }

    /// 按档构造：`training = false` 买人，`true` 练人。
    pub fn for_mode(training: bool) -> Self {
        Self {
            training,
            phase: if training {
                StudPhase::Training
            } else {
                StudPhase::Menu
            },
            paid: false,
            train_count: 0,
        }
    }

    /// 训练档（`intlstudtrain`）。
    pub fn training() -> Self {
        Self::for_mode(true)
    }

    pub fn phase(&self) -> StudPhase {
        self.phase
    }

    /// 当前是买人档还是练人档。
    pub fn is_training(&self) -> bool {
        self.training
    }
}

impl Scenario for Stud {
    fn id(&self) -> &'static str {
        if self.training {
            ids::INTL_STUD_TRAIN
        } else {
            ids::INTL_STUD_BUY
        }
    }

    fn in_match(&self) -> bool {
        // 种马流程永远不在比赛内
        false
    }

    fn reset(&mut self) {
        self.phase = if self.training {
            StudPhase::Training
        } else {
            StudPhase::Menu
        };
        self.paid = false;
        self.train_count = 0;
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.phase == StudPhase::Done {
            return StepOutcome::Done("种马流程已完成".into());
        }

        if let Some(reason) = check_stop(ctx) {
            self.phase = StudPhase::Done;
            return StepOutcome::Done(reason);
        }

        // 优先用种马专用页面表（13 页，来自 34 张真实截图标定）
        let stud_page = crate::layout_stud::detect_page(ctx.ocr);
        let page = match stud_page {
            Some(p) => Some(p),
            // 专用表认不出时退回通用词表（兼容只截了局部的情况）
            None => match_rule(pages::STUD, ctx.ocr),
        };

        match page {
            // ---- 付款相关：最需要保护的两步 ----
            Some("付款确认") | Some("签下确认") => {
                self.phase = StudPhase::Payment;
                if self.paid {
                    // 已经确认过一次：绝不再按（重复确认会重复扣款）
                    return StepOutcome::Wait;
                }
                self.paid = true;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("商品详情") => {
                self.phase = StudPhase::Product;
                // 商品详情 → 签下
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("获得确认") => {
                // 「获得」弹窗：按 OK 关闭
                StepOutcome::Act(ActionKind::Confirm)
            }

            // ---- 导航页 ----
            Some("主菜单") => {
                self.phase = StudPhase::Menu;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("合约主页") => {
                self.phase = StudPhase::PlayerList;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("球员列表") => {
                self.phase = StudPhase::PlayerList;
                // 列表页：按配置选球员（TODO：需要「选第几张」的规则）
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("排序弹窗") => {
                // 排序：选「整体评价·升序」（坐标已标定）
                // 具体选项位置见 layout_swap::sort::ROW_OVERALL
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("我的球队") => {
                self.phase = StudPhase::PlayerList;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("球员动作") => {
                self.phase = StudPhase::Training;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("球员筛选") => {
                self.phase = StudPhase::PlayerList;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("培育状态") => {
                self.phase = StudPhase::Training;
                StepOutcome::Act(ActionKind::Confirm)
            }

            // ---- 技巧训练：唯一的「多次重复」环节 ----
            Some("技巧训练") => {
                self.phase = StudPhase::SkillTraining;
                if self.train_count >= 5 {
                    // 到 5 次收手，防过量消耗训练物品
                    return StepOutcome::Act(ActionKind::AdvanceResult);
                }
                self.train_count = self.train_count.saturating_add(1);
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("物品选择") => {
                self.phase = StudPhase::SkillTraining;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("技巧确认") => {
                self.phase = StudPhase::SkillTraining;
                StepOutcome::Act(ActionKind::Confirm)
            }

            Some("技巧结果") => {
                // 结果页：连按推进（可能有多条动画）
                StepOutcome::Act(ActionKind::AdvanceResult)
            }

            _ => {
                // 认不出页面：只做**安全的默认**，绝不走通用阶梯。
                //
                // 为什么不走 `advance(ctx)`：它在 MatchMenu 上返回 StartMatch
                // （种马流程不该开赛），在 Popup 上返回 Confirm
                // （如果那是付款确认页，就会重复扣款）。
                //
                // 种马是唯一花真实货币的模块，宁可停在原地等下一帧，
                // 也不要为了「显得在工作」而乱按。
                if ctx.screen == Screen::FullTime {
                    // 结果页连按是安全的（只是关掉奖励展示）
                    StepOutcome::Act(ActionKind::AdvanceResult)
                } else {
                    // 包括 Popup —— 弹窗可能是付款确认，不能盲按
                    StepOutcome::Wait
                }
            }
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

    fn ctx<'a>(o: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            config: ModuleConfig::default(),
        }
    }

    #[test]
    fn id_matches_catalog() {
        assert_eq!(Stud::new().id(), ids::INTL_STUD_BUY);
        assert_eq!(Stud::new().meta().name, "种马购买");
        assert_eq!(Stud::training().id(), ids::INTL_STUD_TRAIN);
        assert_eq!(Stud::training().meta().name, "种马培训");
    }

    #[test]
    fn buy_and_train_start_from_opposite_phases() {
        // 买人从「合约」进（Menu），练人从「我的球队」进（Training）。
        // 此前两个 id 都构造 Stud::new()，训练模块会跑到合约页找球员。
        let buy = Stud::for_mode(false);
        assert!(!buy.is_training());
        assert_eq!(buy.phase(), StudPhase::Menu);

        let train = Stud::for_mode(true);
        assert!(train.is_training());
        assert_eq!(train.phase(), StudPhase::Training);
    }

    #[test]
    fn reset_keeps_each_mode_on_its_own_starting_phase() {
        let mut train = Stud::training();
        train.step(&ctx(&ocr(&["完全无关"]), Screen::HasConfirm));
        train.reset();
        assert_eq!(train.phase(), StudPhase::Training, "训练档复位后仍在训练侧");

        let mut buy = Stud::new();
        buy.reset();
        assert_eq!(buy.phase(), StudPhase::Menu, "购买档复位后回到菜单侧");
    }

    #[test]
    fn never_in_match() {
        assert!(!Stud::new().in_match(), "种马流程不在比赛内");
    }

    #[test]
    fn payment_confirms_only_once() {
        let o = ocr(&["付款确认"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(s.paid);
        // 第二次必须停手，不能重复确认（会重复扣款）
        assert_eq!(s.step(&c), StepOutcome::Wait, "付款只能确认一次");
    }

    #[test]
    fn skill_training_limits_count() {
        let o = ocr(&["技巧训练", "执行训练课"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        // 前 5 次是确认
        for i in 0..5 {
            assert_eq!(
                s.step(&c),
                StepOutcome::Act(ActionKind::Confirm),
                "第 {} 次应确认",
                i + 1
            );
        }
        // 第 6 次改成推进（收手）
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::AdvanceResult));
    }

    #[test]
    fn menu_confirms() {
        let o = ocr(&["游戏主菜单"]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(Stud::new().step(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn training_status_confirms() {
        let o = ocr(&["未完成培育"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), StudPhase::Training);
    }

    #[test]
    fn unknown_popup_does_not_tap() {
        // 认不出页面 + 弹窗：绝不按。
        // 那个弹窗可能是「付款确认」，盲按会重复扣款。
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::HasConfirm);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Wait,
            "认不出页面时弹窗不能盲按（可能是付款确认）"
        );
    }

    #[test]
    fn unknown_menu_does_not_start_match() {
        // 认不出页面 + 菜单：不能开赛（种马流程不开赛）
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Wait,
            "种马认不出页面时不该开赛"
        );
    }

    #[test]
    fn unknown_result_page_still_advances() {
        // 结果页连按是安全的（只关奖励展示），允许
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::FullTime);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult),
            "结果页可以推进"
        );
    }

    #[test]
    fn reset_clears_paid_flag() {
        let o = ocr(&["付款确认"]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();
        s.step(&c);
        assert!(s.paid);
        s.reset();
        assert!(!s.paid, "复位后应允许下一次签约");
    }

    #[test]
    fn stop_condition_applies() {
        let o = OcrResult::empty();
        let mut cfg = ModuleConfig::default();
        cfg.stop_after_matches = 1;
        let c = ModuleContext {
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 1,
            key_matches: 0,
            frame: None,
            config: cfg,
        };
        let mut s = Stud::new();
        assert!(matches!(s.step(&c), StepOutcome::Done(_)));
    }

    // ---- 真实截图标定的页面识别 ----

    fn ocr_layout(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.06, 0.035))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    #[test]
    fn detects_real_player_list_page() {
        // 复刻 stud_16_action.png
        let o = ocr_layout(&[
            ("球员", 0.073, 0.067),
            ("动作", 0.535, 0.070),
            ("等级1/39", 0.190, 0.268),
            ("排序", 0.551, 0.263),
            ("筛选", 0.551, 0.329),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), StudPhase::PlayerList);
    }

    #[test]
    fn detects_real_skill_training_page() {
        let o = ocr_layout(&[
            ("技巧训练", 0.055, 0.070),
            ("球员技巧", 0.240, 0.184),
            ("附加技巧", 0.496, 0.183),
            ("关闭", 0.885, 0.058),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        s.step(&c);
        assert_eq!(s.phase(), StudPhase::SkillTraining);
    }

    #[test]
    fn payment_page_only_confirms_once() {
        // 这条守的是「不能重复扣款」——种马流程最危险的一步
        let o = ocr_layout(&[
            ("付款确认", 0.3, 0.4),
            ("支付", 0.5, 0.6),
        ]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();

        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(s.paid);
        for _ in 0..5 {
            assert_eq!(
                s.step(&c),
                StepOutcome::Wait,
                "付款确认只能按一次，重复按会重复扣款"
            );
        }
    }

    #[test]
    fn acquired_popup_confirms() {
        let o = ocr_layout(&[("获得", 0.4, 0.4), ("OK", 0.5, 0.6)]);
        let c = ctx(&o, Screen::HasConfirm);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::Confirm),
            "「获得」弹窗应按 OK 关闭"
        );
    }

    #[test]
    fn skill_result_advances() {
        let o = ocr_layout(&[("附加技巧", 0.5, 0.2), ("技巧槽", 0.5, 0.3)]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult),
            "技巧结果页应连按推进"
        );
    }
}
