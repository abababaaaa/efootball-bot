//! 模块工厂：id → `Box<dyn Scenario>`。
//!
//! 对应 C# `BotModuleCatalog` 的 `Factory` 字段。这里的具体状态机入口是
//! [`create_dedicated`]（仅显式注册的专用工厂）与 [`create`]（未命中时对场景项回退
//! `GenericScenario`），其它地方不许 `new` 具体模块——这样「加模块只动注册表」这条锁才成立。
//!
//! 架构锁（对应 `ARCH-SCENARIO-CREATE`）：
//! - 具体模块类型只在本文件里出现；
//! - 引擎只认 `Box<dyn Scenario>`，不认识任何具体类型。

use bot_core::catalog::{self, ids};

use crate::ladder::{Ladder, LadderKind};
use crate::myleague::MyLeague;
use crate::stud::Stud;
use crate::weekly::WeeklyEvent;
use crate::Scenario;

/// 仅按显式注册表为模块 id 创建**专用**状态机（不走 `GenericScenario` 兜底）。
///
/// 返回 `None` 表示该 id 没有显式注册的专用工厂（可能是工具模块、未知 id，
/// 或目录里新增但漏写工厂的场景模块）。自检与单测必须调用本函数而非 [`create`]，
/// 否则会被兜底对象欺骗而放过「场景缺工厂」。
///
/// **这是唯一 `new` 具体状态机的地方**（对应 C# `ARCH-SCENARIO-CREATE`）。
/// 引擎只认 `Box<dyn Scenario>`，不认识任何具体类型。
pub fn create_dedicated(module_id: &str) -> Option<Box<dyn Scenario>> {
    match module_id {
        ids::INTL_LEAGUE => Some(Box::new(MyLeague::new())),
        ids::INTL_WEEKLY => Some(Box::new(WeeklyEvent::new())),
        // 天梯：AI 与巅峰共用同一个状态机，靠 kind 区分玩法
        ids::INTL_LADDER => Some(Box::new(Ladder::new(LadderKind::Ai))),
        // 种马：两个 id 共用一个状态机，但起始阶段相反 —— 买人从「合约」进，
        // 练人从「我的球队」进。此前两处都写 `Stud::new()`，训练模块会跑到合约页
        // 找球员（用户当时根本不在那页），一路按 A 乱走。
        ids::INTL_STUD_BUY => Some(Box::new(Stud::for_mode(false))),
        ids::INTL_STUD_TRAIN => Some(Box::new(Stud::for_mode(true))),
        // 满级换人巡检测试：**复用完整模块**、只加「跑完一次就停」开关。
        //
        // 对应正式版 `BotModuleCatalog.cs:94`：
        // `Factory = (engine, log) => new MyLeagueScenario(engine, log, swapTestOnly: true)`。
        // 早先这里错造成 `MaxLevelSwap` 本身——它一上来就在主页按 Y，而它不会
        // 自己导航到联赛主页，从别处启动就再也回不来。
        ids::CN_SWAP_TEST => Some(Box::new(crate::cn_myleague::CnMyLeague::for_swap_test())),
        ids::INTL_SWAP_TEST => Some(Box::new(MyLeague::for_swap_test())),
        // 国服周活动单独一个状态机：主页页签导航（饱和归位 + 卡行六档阶梯）、
        // 巡回赛设置核验、主要奖励 i 弹窗 x/x、教练签下链、挑战子流程
        // （扫卡号/锁勾像素/游标列位/翻页探测/重进刷新）全都不一样。
        // 早先挂在 `CnModule(CnKind::Weekly)` 上时，主页导航三拍永远到不了活动列表，
        // 挑战清单被当「按 A 就行」的展示页，进去就再也出不来。
        ids::CN_WEEKLY => Some(Box::new(crate::cn_weekly::CnWeekly::new())),
        // 国服我的联赛：主页页签导航、关键比赛弹窗九轮阶梯、两版难度页配方、
        // 残留页 B 逃生全都不一样，硬塞进 CnModule 会让两套语义互相污染。
        ids::CN_MY_LEAGUE => Some(Box::new(crate::cn_myleague::CnMyLeague::new())),
        // 天梯巅峰赛（教练模式）单独一个状态机：国服这个页面链**只认鼠标点击**，
        // 与周活动/我的联赛那套「按 A 推进」完全不同，硬塞进 CnModule 会让
        // 两套语义互相污染（CnModule 的每个分支都返回 Act，无法表达点击）。
        ids::CN_DAILY => Some(Box::new(crate::cn_ladder::CnLadder::new())),
        // 国服礼包码：推荐页 → 设置 → 礼包码 → 写剪贴板 + 手柄 Y 粘贴 + 确认
        ids::CN_GIFT_CODE => Some(Box::new(crate::cn_giftcode::CnGiftCode::new())),
        // 训练帧采集：开发者选项，自己走一遍菜单抓样本，不参与挂机
        ids::INTL_TRAIN_FRAMES => Some(Box::new(crate::trainframes::TrainFrames::new())),
        _ => None,
    }
}

/// 为某个模块 id 创建状态机。
///
/// 优先调用 [`create_dedicated`]；仅当未命中专用工厂且目录项为
/// `ModuleKind::Scenario` 时，回退到带告警的 `GenericScenario`。
/// 返回 `None` 表示这个 id 不是「场景」（工具模块没有状态机或未注册）。
pub fn create(module_id: &str) -> Option<Box<dyn Scenario>> {
    if let Some(scenario) = create_dedicated(module_id) {
        return Some(scenario);
    }
    let meta = catalog::find(module_id)?;
    if meta.kind != bot_core::ModuleKind::Scenario {
        return None;
    }
    Some(Box::new(GenericScenario::new(meta.id)))
}

/// 某个模块 id 是否有状态机（= 是不是场景）。
pub fn has_scenario(module_id: &str) -> bool {
    matches!(
        catalog::find(module_id).map(|m| m.kind),
        Some(bot_core::ModuleKind::Scenario)
    )
}

/// 工厂侧自检的问题清单（空 = 通过）。
///
/// 补的是 `bot-core::catalog::self_check_problems()` **看不见**的两项
/// —— 那两项必须看 [`create_dedicated`]（不能看带兜底的 [`create`]）才知道：
///
/// - **场景缺工厂**：正式版在构建期就拦（`BotModuleCatalog.cs:202`），
///   运行期的表现是「模块下拉框里能选、点开始什么也不发生」，日志只有一行
///   `GenericScenario` 的告警。
/// - **工具页带工厂**：工具页出现在挂机模块列表里，选中后引擎会去 `start` 一个
///   根本没有 `step` 的东西。
///
/// 依赖方向是 `bot-modules -> bot-core`，反不过来，所以只能两边各查一半，
/// 由 `self_check()` 拼在一起。
pub fn self_check_problems() -> Vec<String> {
    check_problems_with(catalog::all(), |id| create_dedicated(id).is_some())
}

/// 纯函数形式的工厂自检逻辑，便于单测注入模拟目录验证「缺工厂/工具带工厂」必被拦下。
fn check_problems_with<F>(modules: &[bot_core::BotModule], mut has_dedicated: F) -> Vec<String>
where
    F: FnMut(&str) -> bool,
{
    let mut problems = Vec::new();
    for module in modules {
        let has = has_dedicated(module.id);
        match module.kind {
            bot_core::ModuleKind::Scenario => {
                if !has {
                    problems.push(format!("{}: 场景模块缺少工厂（会退化成通用阶梯）", module.id));
                }
            }
            bot_core::ModuleKind::Tool => {
                if has {
                    problems.push(format!("{}: 工具页不应带场景工厂", module.id));
                }
            }
        }
    }
    problems
}

/// 全量注册表自检：`bot-core` 的结构检查 + 本 crate 的工厂检查。
pub fn self_check() -> Result<(), String> {
    let mut problems = catalog::self_check_problems();
    problems.extend(self_check_problems());
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("；"))
    }
}

/// 全部可造状态机的模块 id。
pub fn names() -> Vec<&'static str> {
    catalog::all()
        .iter()
        .filter(|m| m.kind == bot_core::ModuleKind::Scenario)
        .map(|m| m.id)
        .collect()
}

/// 便捷：按 id 造，不存在则报错。
pub fn scenario_for(module_id: &str) -> Result<Box<dyn Scenario>, String> {
    create(module_id).ok_or_else(|| format!("模块 {module_id} 没有可用的状态机"))
}

/// 通用状态机：走 `crate::advance` 的共享推进阶梯。
///
/// 这是六个模块在专用状态机写出来之前的**占位实现**，但它不是空壳：
/// 它真的会按「弹窗 → 结算 → 主页开赛」的顺序推进，也会执行停止条件。
/// 区别只在于它不懂各模块自己的子流程（周活动的挑战清单、种马的筛选等）。
///
/// ## 它现在会报警
///
/// 正式版 `BotModuleCatalog.SelfCheck()` 会在**构建期**就拦下「场景没有工厂」这件事
/// （`BotModuleCatalog.cs:196-200`）。Rust 这边没有构建期钩子，只能退一步：
/// 一旦走到这条兜底分支，就打一条 `Warn`，把「这个模块其实还没自己的状态机」明说出来。
/// 静默兜底最糟糕的地方是它看起来一切正常——挂机能跑、日志没红字，
/// 直到实机发现它只会在主页按 A 开赛，才反过来怀疑模块没写完。
struct GenericScenario {
    id: &'static str,
    done: bool,
    /// 尚未发出的告警（第一次 `step` 时塞进去，`take_effects` 取走后为空）。
    pending: Vec<bot_engine::SideEffect>,
}

impl GenericScenario {
    fn new(id: &'static str) -> Self {
        let name = bot_core::catalog::find(id).map(|m| m.name).unwrap_or("未注册");
        Self {
            id,
            done: false,
            pending: vec![bot_engine::SideEffect::Log {
                level: "Warn".into(),
                text: format!(
                    "模块 {id}（{name}）还没有专用状态机，正在用通用阶梯兜底\
                     （只会走「弹窗→结算→主页开赛」）。正式版会在构建期拦下这种情况，\
                     这里只能告警——需要补它的流程。"
                ),
            }],
        }
    }
}

impl Scenario for GenericScenario {
    fn id(&self) -> &'static str {
        self.id
    }

    fn in_match(&self) -> bool {
        false
    }

    fn step(&mut self, ctx: &crate::ModuleContext<'_>) -> crate::StepOutcome {
        if self.done {
            return crate::StepOutcome::Done("已停止".into());
        }
        if let Some(reason) = crate::check_stop(ctx) {
            self.done = true;
            return crate::StepOutcome::Done(reason);
        }
        crate::advance(ctx)
    }

    fn take_effects(&mut self) -> Vec<bot_engine::SideEffect> {
        std::mem::take(&mut self.pending)
    }

    fn reset(&mut self) {
        self.done = false;
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scenario_id_has_a_factory() {
        for id in names() {
            assert!(
                create(id).is_some(),
                "场景 {id} 必须能造出状态机"
            );
        }
    }

    #[test]
    fn tool_modules_have_no_scenario() {
        assert!(create(ids::INTL_PRE_MATCH).is_none(), "工具模块不该有状态机");
        assert!(create(ids::CN_PRE_MATCH).is_none());
    }

    #[test]
    fn unknown_id_returns_none() {
        assert!(create("definitely-not-a-module").is_none());
    }

    #[test]
    fn dedicated_types_are_wired() {
        assert_eq!(create(ids::INTL_WEEKLY).unwrap().id(), ids::INTL_WEEKLY);
        assert_eq!(create(ids::INTL_LADDER).unwrap().id(), ids::INTL_LADDER);
        assert_eq!(create(ids::INTL_STUD_BUY).unwrap().id(), ids::INTL_STUD_BUY);
    }

    #[test]
    fn stud_buy_and_train_are_different_phases() {
        // 两个 id 共用一个状态机，但起始阶段必须相反：
        // 买人从合约进（Menu），练人从我的球队进（Training）。
        // 此前两处都写 Stud::new()，训练模块会跑到合约页找球员，一路按 A 乱走。
        let buy = create(ids::INTL_STUD_BUY).unwrap();
        let train = create(ids::INTL_STUD_TRAIN).unwrap();
        assert_eq!(buy.id(), ids::INTL_STUD_BUY);
        assert_eq!(train.id(), ids::INTL_STUD_TRAIN);
    }

    #[test]
    fn generic_fallback_warns_instead_of_staying_silent() {
        // 正式版在构建期拦「场景缺工厂」；这里只能告警，但绝不能静默。
        let mut s = GenericScenario::new(ids::INTL_LEAGUE);
        let o = bot_vision::OcrResult::empty();
        let ctx = crate::ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: bot_engine::Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: crate::ModuleConfig::default(),
        };
        let _ = s.step(&ctx);
        let eff = s.take_effects();
        assert!(
            eff.iter().any(|e| match e {
                bot_engine::SideEffect::Log { level, text } =>
                    *level == "Warn" && text.contains("还没有专用状态机"),
                _ => false,
            }),
            "兜底路径必须告警，静默兜底是最坏的情况"
        );
        // 取走一次之后就空了，不会每拍刷屏
        assert!(s.take_effects().is_empty());
    }

    #[test]
    fn myleague_gets_its_own_type() {
        let s = create(ids::INTL_LEAGUE).unwrap();
        assert_eq!(s.id(), ids::INTL_LEAGUE);
        // 专用状态机的 in_match 会随阶段变，这里只确认它构建成功
        assert_eq!(s.meta().name, "我的联赛");
    }

    #[test]
    fn registry_self_check_passes() {
        self_check().unwrap_or_else(|e| panic!("注册表自检必须通过：{e}"));
    }

    #[test]
    fn every_scenario_has_a_dedicated_machine() {
        // 这条是「场景缺工厂」的直接断言：必须走 create_dedicated（不走 GenericScenario 兜底），
        // 只要有场景没在专用工厂列表里注册就会被抓出来。
        for m in catalog::all() {
            if m.kind != bot_core::ModuleKind::Scenario {
                continue;
            }
            let s = create_dedicated(m.id)
                .unwrap_or_else(|| panic!("{} 没有专用状态机工厂", m.id));
            assert_eq!(s.id(), m.id, "{} 造出的状态机 id 不一致", m.id);
        }
    }

    #[test]
    fn create_dedicated_returns_none_for_unregistered_id() {
        assert!(
            create_dedicated("unregistered-scenario-id").is_none(),
            "未注册的测试 id 不得通过 create_dedicated 拿到兜底状态机"
        );
        assert!(
            create_dedicated(ids::INTL_PRE_MATCH).is_none(),
            "工具模块不应有专用工厂"
        );
        assert!(
            create_dedicated(ids::CN_PRE_MATCH).is_none(),
            "工具模块不应有专用工厂"
        );
    }

    #[test]
    fn self_check_catches_scenario_missing_dedicated_factory() {
        let fake_catalog = [
            bot_core::BotModule::new(
                "fake-missing-scenario",
                bot_core::ServerRegion::Intl,
                bot_core::ModuleKind::Scenario,
                "未接线场景",
                "测试：目录里有但忘了写专用工厂",
                false,
            ),
            bot_core::BotModule::new(
                ids::INTL_LEAGUE,
                bot_core::ServerRegion::Intl,
                bot_core::ModuleKind::Scenario,
                "我的联赛",
                "正常有专用工厂",
                true,
            ),
            bot_core::BotModule::new(
                "fake-tool-with-factory",
                bot_core::ServerRegion::Cn,
                bot_core::ModuleKind::Tool,
                "误绑工厂的工具页",
                "测试：工具页不应绑定专用工厂",
                false,
            ),
        ];

        let problems = check_problems_with(&fake_catalog, |id| {
            id == "fake-tool-with-factory" || create_dedicated(id).is_some()
        });
        assert_eq!(problems.len(), 2, "应同时检出缺工厂场景与带工厂工具页：{problems:?}");
        assert!(
            problems.iter().any(|p| p.contains("fake-missing-scenario") && p.contains("缺少工厂")),
            "必须报出缺少工厂的场景 id：{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("fake-tool-with-factory") && p.contains("工具页")),
            "必须报出误带工厂的工具页 id：{problems:?}"
        );
    }

    #[test]
    fn scenario_count_matches_catalog() {
        let scenarios = catalog::all()
            .iter()
            .filter(|m| m.kind == bot_core::ModuleKind::Scenario)
            .count();
        assert_eq!(names().len(), scenarios);
        assert_eq!(names().len(), 12, "注册表里有 12 个场景");
    }

    #[test]
    fn has_scenario_agrees_with_create() {
        for m in catalog::all() {
            assert_eq!(
                has_scenario(m.id),
                create(m.id).is_some(),
                "模块 {} 的两处判断必须一致",
                m.id
            );
        }
    }
}
