use crate::{BotModule, ModuleKind, ServerRegion};

/// 模块 id 唯一常量表。其它层禁止写模块 id 字面量。
pub mod ids {
    pub const INTL_LEAGUE: &str = "intl";
    pub const INTL_WEEKLY: &str = "intlweekly";
    pub const INTL_LADDER: &str = "intlladder";
    pub const INTL_STUD_BUY: &str = "intlstudbuy";
    pub const INTL_STUD_TRAIN: &str = "intlstudtrain";
    pub const CN_SWAP_TEST: &str = "cnswaptest";
    pub const INTL_SWAP_TEST: &str = "intlswaptest";
    pub const INTL_TRAIN_FRAMES: &str = "intltrainframes";
    pub const INTL_PRE_MATCH: &str = "intlprematch";
    pub const CN_DAILY: &str = "cndaily";
    pub const CN_WEEKLY: &str = "cnweekly";
    pub const CN_MY_LEAGUE: &str = "cnmyleague";
    pub const CN_GIFT_CODE: &str = "cngiftcode";
    pub const CN_PRE_MATCH: &str = "cnprematch";
}

const REGISTRY: &[BotModule] = &[
    BotModule::new(
        ids::INTL_LEAGUE,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "我的联赛",
        "道具核验、难度选择、开赛、满级换人巡检",
        true,
    ),
    BotModule::new(
        ids::INTL_WEEKLY,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "周活动",
        "活动列表、介绍页、挑战清单、阵容挑战与赛后活动地图",
        false,
    ),
    BotModule::new(
        ids::INTL_LADDER,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "AI 天梯联赛",
        "组别主页到比赛循环",
        true,
    ),
    BotModule::new(
        ids::INTL_STUD_BUY,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "种马购买",
        "合同页筛选、购买、到手确认",
        false,
    ),
    BotModule::new(
        ids::INTL_STUD_TRAIN,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "种马培训",
        "筛选与技巧训练",
        false,
    ),
    BotModule::new(
        ids::CN_SWAP_TEST,
        ServerRegion::Cn,
        ModuleKind::Scenario,
        "满级换人测试",
        "只跑一次巡检即自动停（排障）",
        false,
    ),
    BotModule::new(
        ids::INTL_SWAP_TEST,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "满级换人测试",
        "只跑一次巡检即自动停（排障）",
        false,
    ),
    BotModule::new(
        ids::INTL_TRAIN_FRAMES,
        ServerRegion::Intl,
        ModuleKind::Scenario,
        "训练帧采集",
        "自动导航并采集每页样本（开发者选项）",
        false,
    ),
    BotModule::new(
        ids::INTL_PRE_MATCH,
        ServerRegion::Intl,
        ModuleKind::Tool,
        "赛前快捷设置",
        "启动本体、打开设置工具、打开游戏目录",
        false,
    ),
    BotModule::new(
        ids::CN_DAILY,
        ServerRegion::Cn,
        ModuleKind::Scenario,
        "天梯巅峰赛",
        "主页、模式选择、参赛弹窗、单场循环",
        true,
    )
    // 国服天梯全流程靠真实鼠标点击（手柄 A 在这套触屏 UI 上无效），
    // 所以它必须跳过后台停靠 —— 窗口移出屏幕后 SetCursorPos 够不到。
    .with_mouse(),
    BotModule::new(
        ids::CN_WEEKLY,
        ServerRegion::Cn,
        ModuleKind::Scenario,
        "周活动",
        "杯赛、巡回、挑战、教练签下链",
        false,
    ),
    BotModule::new(
        ids::CN_MY_LEAGUE,
        ServerRegion::Cn,
        ModuleKind::Scenario,
        "我的联赛",
        "难度页、开赛、跳过比赛与满级换人",
        true,
    ),
    BotModule::new(
        ids::CN_GIFT_CODE,
        ServerRegion::Cn,
        ModuleKind::Scenario,
        "礼包码",
        "从礼包码库按日期可视化勾选并自动兑换",
        false,
    )
    .with_mouse(),
    BotModule::new(
        ids::CN_PRE_MATCH,
        ServerRegion::Cn,
        ModuleKind::Tool,
        "赛前快捷设置",
        "启动本体、打开设置工具、打开游戏目录",
        false,
    ),
];

pub fn all() -> &'static [BotModule] {
    REGISTRY
}

pub fn by_region(region: ServerRegion) -> impl Iterator<Item = &'static BotModule> {
    REGISTRY.iter().filter(move |m| m.server == region)
}

pub fn scenarios(region: ServerRegion) -> impl Iterator<Item = &'static BotModule> {
    by_region(region).filter(|m| m.kind == ModuleKind::Scenario)
}

pub fn find(id: &str) -> Option<&'static BotModule> {
    REGISTRY.iter().find(|m| m.id == id)
}

pub fn handoff_candidates(from_id: &str) -> Vec<&'static BotModule> {
    let Some(from) = find(from_id) else {
        return Vec::new();
    };
    REGISTRY
        .iter()
        .filter(|m| {
            m.server == from.server
                && m.kind == ModuleKind::Scenario
                && m.handoff_eligible
                && m.id != from.id
        })
        .collect()
}

/// 注册表自检的问题清单（空 = 通过）。
///
/// 对应 C# `BotModuleCatalog.SelfCheck()`（`BotModuleCatalog.cs:186-208`，
/// 注释原文：「校验的是『结构性错误』——重复 id、场景缺工厂、工具页带工厂、
/// 接力目标跨服/非场景、空名字。这些错误在运行期表现为『点了没反应』或
/// 『接力到别的服』，很难从日志看出来」）。
///
/// 这里只做 **`bot-core` 看得见的结构**：id、名字、服务器、接力目标。
/// 「场景缺工厂 / 工具页带工厂」要看 `bot_modules::registry::create`，
/// 由 `bot-modules` 的 `self_check()` 接在后面一起查 —— 两个 crate 的依赖方向
/// 是 `bot-modules -> bot-core`，反过来查不了。
pub fn self_check_problems() -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for module in REGISTRY {
        if module.id.trim().is_empty() {
            problems.push("存在空 id 的模块".to_string());
        } else if !seen.insert(module.id) {
            problems.push(format!("模块 id 重复：{}", module.id));
        }
        if module.name.trim().is_empty() {
            problems.push(format!("{}: 显示名为空", module.id));
        }
        if module.summary.trim().is_empty() {
            problems.push(format!("{}: 说明为空", module.id));
        }
        if module.handoff_eligible && module.kind != ModuleKind::Scenario {
            problems.push(format!("{}: 接力目标必须是挂机场景", module.id));
        }
        if module.id.chars().any(|c| c.is_ascii_uppercase()) {
            // 管道协议与配置文件都按小写 id 约定（`ev::MODULE` 之类），
            // 大写会让「设置页里存的模块」和「注册表里的模块」对不上。
            problems.push(format!("{}: id 必须小写（管道/配置契约）", module.id));
        }
        if module.handoff_eligible {
            for target in handoff_candidates(module.id) {
                if target.server != module.server {
                    problems.push(format!("跨服接力：{} -> {}", module.id, target.id));
                }
            }
        }
    }
    problems
}

pub fn self_check() -> Result<(), String> {
    let problems = self_check_problems();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("；"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_self_check() {
        self_check().expect("注册表自检必须成立");
    }

    #[test]
    fn handoff_stays_in_region() {
        for module in all() {
            for target in handoff_candidates(module.id) {
                assert_eq!(target.server, module.server);
            }
        }
    }

    #[test]
    fn module_ids_are_constants() {
        assert_eq!(find(ids::INTL_LEAGUE).map(|m| m.name), Some("我的联赛"));
        assert_eq!(find(ids::CN_DAILY).map(|m| m.name), Some("天梯巅峰赛"));
    }
}
