//! 各模块的界面判定词表与推进阶梯。
//!
//! ## 这些词从哪来
//!
//! 全部从 C# 侧 `Scenarios/*Brain.cs` 里 `ocr.ContainsJoined("...")` 提取，
//! 不是猜的。提取脚本：`_vision-fix/extract_keywords.py`。
//!
//! ## 为什么单独一个文件
//!
//! 关键词是**唯一需要跟游戏版本同步更新**的东西（游戏改文案就得改词表）。
//! 把它和状态机逻辑分开，改文案时不用碰逻辑，逻辑测试也不受文案影响。
//!
//! ## 判定原则
//!
//! 一个页面可能同时命中多个词表（比如「前往比赛」在周活动主页和天梯主页都有）。
//! 所以判定要**按特异性排序**：先看最特征的（「挑战清单」只在周活动出现），
//! 再看通用的（「前往比赛」哪个主页都有）。

use bot_engine::decide::Screen;
use bot_vision::OcrResult;

/// 一个页面的判定规则。
pub struct ScreenRule {
    /// 页面标识（用于日志）。
    pub name: &'static str,
    /// 命中任意一个即算这个页面。
    pub any_of: &'static [&'static str],
    /// 全部命中才算（可选，为空表示不限）。
    pub all_of: &'static [&'static str],
}

/// 周活动（国际服）的页面规则。按特异性从高到低。
pub const WEEKLY: &[ScreenRule] = &[
    ScreenRule {
        // 难度选择页：wk_difficulty_popup 实测读出「选择赛事等级」+「请选择赛事等级」
        // 原来规则表里没有这条，13 词全被浪费，落到 fallback → Wait
        name: "选择赛事等级",
        any_of: &["选择赛事等级", "请选择赛事等级", "查看提供的奖励"],
        all_of: &[],
    },
    ScreenRule {
        name: "挑战清单",
        any_of: &["挑战清单"],
        all_of: &[],
    },
    ScreenRule {
        name: "活动设置",
        any_of: &["活动设置"],
        all_of: &[],
    },
    ScreenRule {
        name: "专用比赛计划",
        any_of: &["专用比赛计划"],
        all_of: &[],
    },
    ScreenRule {
        name: "活动主页",
        any_of: &["总活动积分", "胜场积分", "球员加分", "主要奖励"],
        all_of: &[],
    },
    ScreenRule {
        name: "赛事详情",
        any_of: &["获得的主要奖励", "离获得主要奖励"],
        all_of: &[],
    },
    // ---- 以下三条由「153 张真实截图回放」暴露的缺口补上 ----
    // 之前这三类页面在 WEEKLY 规则里全都不命中，只能 Wait。
    ScreenRule {
        name: "挑战活动介绍",
        any_of: &["挑战活动", "结束倒数"],
        all_of: &[],
    },
    ScreenRule {
        name: "赛事大厅",
        any_of: &["Ranking Event", "Top Ranked Users", "对阵AI", "对阵玩家"],
        all_of: &[],
    },
    ScreenRule {
        name: "主菜单",
        any_of: &["游戏主菜单"],
        all_of: &[],
    },
    // ---- 第二轮差集（第 29 轮回放剩余 16 张）----
    ScreenRule {
        name: "选择球队",
        any_of: &["选择球队", "以下球员可以租借", "选择球队。"],
        all_of: &[],
    },
    ScreenRule {
        // 「完成」太通用 —— 实测 153 张里有 37 张含它
        // （完整页/筛选页/结算页都有），单靠它会大面积误判。
        //
        // 用 ll_of 要求**同时**满足：阵型位（CF/CM/CB/LW/RW）**且**有「完成」按钮。
        // 风格编辑页每行都标阵型位，别处很少同时出现这两个。
        name: "球队风格编辑",
        any_of: &["CF", "CM", "CB", "LW", "RW", "ST", "CDM", "CAM"],
        all_of: &["完成"],
    },
    ScreenRule {
        name: "选择地区",
        any_of: &["选择地区", "选择地区。"],
        all_of: &[],
    },
    ScreenRule {
        name: "比赛历史",
        any_of: &["比赛历史", "對賽記錄"],
        all_of: &[],
    },
    ScreenRule {
        name: "自动配置",
        any_of: &["自动设置", "自動設置", "自动配置"],
        all_of: &[],
    },
];

/// 天梯（AI 天梯 / 巅峰天梯）的页面规则。
pub const LADDER: &[ScreenRule] = &[
    ScreenRule {
        name: "选择参赛模式",
        any_of: &["请选择参赛模式"],
        all_of: &[],
    },
    ScreenRule {
        name: "连续比赛完成",
        any_of: &["连续比赛已完成"],
        all_of: &[],
    },
    ScreenRule {
        name: "组别分布",
        any_of: &["组别分布", "当前积分", "当前段位分"],
        all_of: &[],
    },
    ScreenRule {
        name: "参赛场次",
        any_of: &["本周可参赛场次", "当前剩余参赛场次"],
        all_of: &[],
    },
    ScreenRule {
        name: "比赛记录",
        any_of: &["比赛记录", "比赛场次"],
        all_of: &[],
    },
];

/// 我的联赛的页面规则。
pub const MY_LEAGUE: &[ScreenRule] = &[
    ScreenRule {
        name: "关键比赛",
        any_of: &["关键比赛", "重要比赛"],
        all_of: &[],
    },
    ScreenRule {
        name: "经验值",
        any_of: &["查看经验值", "经验值"],
        all_of: &[],
    },
    ScreenRule {
        name: "物品加成",
        any_of: &["使用的物品", "加成"],
        all_of: &[],
    },
];

/// 种马（球员培育）的页面规则。
pub const STUD: &[ScreenRule] = &[
    ScreenRule {
        name: "技巧训练",
        any_of: &["技巧训练", "执行训练课", "技巧列表"],
        all_of: &[],
    },
    ScreenRule {
        name: "培育状态",
        any_of: &["未完成培育", "已完成培育", "最佳位置"],
        all_of: &[],
    },
    ScreenRule {
        name: "球员筛选",
        any_of: &["球员筛选", "特殊球员名单", "可自定义物品"],
        all_of: &[],
    },
    ScreenRule {
        name: "签下确认",
        any_of: &["签下", "付款确认", "商品详情"],
        all_of: &[],
    },
    ScreenRule {
        name: "主菜单",
        any_of: &["游戏主菜单"],
        all_of: &[],
    },
];

/// 国服周活动的页面规则。
///
/// **只给离线回放工具用**（`apps/bot-console/src/replay.rs` 把截图分到「赛中 /
/// 结算 / 菜单」三档）。生产路径不再按名字分派：`cn_weekly` 的判定层是
/// `cn_weekly_brain::classify`（22 个界面、带像素探针），这里的词表粗得多。
pub const CN_WEEKLY: &[ScreenRule] = &[
    ScreenRule {
        name: "选择比赛难度",
        any_of: &["选择比赛难度"],
        all_of: &[],
    },
    ScreenRule {
        name: "选择教练",
        any_of: &["请选择您的教练", "确认选择", "教练入场", "教练"],
        all_of: &[],
    },
    ScreenRule {
        name: "挑战清单",
        any_of: &["挑战清单", "完成挑战"],
        all_of: &[],
    },
    ScreenRule {
        name: "活动设置",
        any_of: &["活动设置", "完全托管"],
        all_of: &[],
    },
    ScreenRule {
        name: "球队阵容",
        any_of: &["球队阵容列表", "自动配置球员", "球队风格熟练度"],
        all_of: &[],
    },
    ScreenRule {
        name: "活动主页",
        any_of: &["主要奖励", "活动说明", "活动时间"],
        all_of: &[],
    },
    ScreenRule {
        name: "晋级挑战确认",
        any_of: &["晋级挑战", "重新挑战", "重新挑戰"],
        all_of: &[],
    },
    ScreenRule {
        name: "比赛历史",
        any_of: &["比赛历史", "對賽記錄"],
        all_of: &[],
    },
    ScreenRule {
        name: "首页标签栏",
        any_of: &["推荐", "簽約", "签约"],
        all_of: &[],
    },
    ScreenRule {
        name: "自动设置",
        any_of: &["自动设置", "自動設置", "自动配置"],
        all_of: &[],
    },
];

/// 国服我的联赛的页面规则（同样只给离线回放工具用）。
pub const CN_MY_LEAGUE: &[ScreenRule] = &[
    ScreenRule {
        name: "关键比赛提示",
        any_of: &["即将进行的是关键比赛", "下场比赛有固定的赛事等级"],
        all_of: &[],
    },
    ScreenRule {
        name: "关键比赛",
        any_of: &["关键比赛", "重要比赛"],
        all_of: &[],
    },
    ScreenRule {
        name: "参赛场次",
        any_of: &["本周可参赛场次"],
        all_of: &[],
    },
];

/// 通用界面：跨模块共用。
pub const COMMON: &[ScreenRule] = &[
    ScreenRule {
        name: "确认弹窗",
        any_of: &["确认", "签下确认", "付款确认", "确认选择"],
        all_of: &[],
    },
];

/// 在一个页面规则集里判定当前页。
///
/// 返回第一个命中的规则名。规则数组必须**按特异性从高到低排**——
/// 这是调用方的责任，不是这个函数的猜测。
pub fn match_rule(rules: &[ScreenRule], ocr: &OcrResult) -> Option<&'static str> {
    for rule in rules {
        let all_ok = rule.all_of.iter().all(|k| ocr.contains(k));
        if !all_ok {
            continue;
        }
        if rule.all_of.is_empty() && rule.any_of.is_empty() {
            continue;
        }
        if rule.any_of.iter().any(|k| ocr.contains(k)) {
            return Some(rule.name);
        }
    }
    None
}

/// 把页面判定结果映射到引擎的 `Screen`。
///
/// 引擎的 `Screen` 是通用的（弹窗/结算/比赛/菜单），
/// 而模块关心的是具体页名。所以映射只在「这类页面该做什么」这一层。
pub fn to_screen(page: Option<&str>) -> Screen {
    match page {
        Some("确认弹窗") | Some("签下确认") | Some("选择教练") => Screen::HasConfirm,
        Some("赛事详情") | Some("连续比赛完成") | Some("培育状态") => Screen::FullTime,
        // 新补的三类页面也属于「菜单态」，要能开赛/确认
        Some("挑战活动介绍") | Some("赛事大厅") | Some("主菜单") => Screen::MainMenu,
        Some(_) => Screen::MainMenu,
        None => Screen::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;

    fn ocr(texts: &[&str]) -> OcrResult {
        OcrResult {
            words: texts
                .iter()
                .map(|t| OcrWord::new(*t, 0.5, 0.5, 0.1, 0.02))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn weekly_challenge_detected() {
        let o = ocr(&["挑战清单"]);
        assert_eq!(match_rule(WEEKLY, &o), Some("挑战清单"));
    }

    #[test]
    fn weekly_home_detected() {
        let o = ocr(&["总活动积分", "胜场积分"]);
        assert_eq!(match_rule(WEEKLY, &o), Some("活动主页"));
    }

    #[test]
    fn specificity_wins_over_generic() {
        // 同时有「挑战清单」和「主要奖励」时，必须判定为更特征的「挑战清单」
        let o = ocr(&["挑战清单", "主要奖励"]);
        assert_eq!(
            match_rule(WEEKLY, &o),
            Some("挑战清单"),
            "特异性高的规则必须排前面"
        );
    }

    #[test]
    fn ladder_mode_select() {
        let o = ocr(&["请选择参赛模式", "单场比赛"]);
        assert_eq!(match_rule(LADDER, &o), Some("选择参赛模式"));
    }

    #[test]
    fn ladder_quota() {
        let o = ocr(&["本周可参赛场次"]);
        assert_eq!(match_rule(LADDER, &o), Some("参赛场次"));
    }

    #[test]
    fn my_league_key_match() {
        let o = ocr(&["关键比赛"]);
        assert_eq!(match_rule(MY_LEAGUE, &o), Some("关键比赛"));
    }

    #[test]
    fn stud_training() {
        let o = ocr(&["技巧训练", "执行训练课"]);
        assert_eq!(match_rule(STUD, &o), Some("技巧训练"));
    }

    #[test]
    fn traditional_chinese_matches() {
        // 繁体界面也要能判：归一化会处理
        let o = ocr(&["挑戰清單"]);
        assert_eq!(match_rule(WEEKLY, &o), Some("挑战清单"));
    }

    #[test]
    fn no_match_returns_none() {
        let o = ocr(&["完全无关的文字"]);
        assert_eq!(match_rule(WEEKLY, &o), None);
    }

    #[test]
    fn empty_ocr_returns_none() {
        let o = OcrResult::empty();
        assert_eq!(match_rule(WEEKLY, &o), None);
    }

    #[test]
    fn popup_maps_to_popup() {
        assert_eq!(to_screen(Some("签下确认")), Screen::HasConfirm);
        assert_eq!(to_screen(Some("确认弹窗")), Screen::HasConfirm);
    }

    #[test]
    fn result_pages_map_to_result() {
        assert_eq!(to_screen(Some("赛事详情")), Screen::FullTime);
        assert_eq!(to_screen(Some("连续比赛完成")), Screen::FullTime);
    }

    #[test]
    fn unknown_maps_to_unknown() {
        assert_eq!(to_screen(None), Screen::Unknown);
    }

    #[test]
    fn rules_are_ordered_by_specificity() {
        // 这条测试守的是「规则数组的顺序」这个隐含契约：
        // 如果以后有人加规则插错位置，这里的断言会失败。
        let names: Vec<&str> = WEEKLY.iter().map(|r| r.name).collect();
        let challenge = names.iter().position(|n| *n == "挑战清单").unwrap();
        let home = names.iter().position(|n| *n == "活动主页").unwrap();
        assert!(
            challenge < home,
            "「挑战清单」必须排在「活动主页」之前"
        );
    }
}
