//! 版面标定（第四批）：种马（球员培育）流程。
//!
//! ## 数据来源
//!
//! `tests/EfootballBot.Tests/TestData/stud/` 的 **34 张完整流程截图**
//! （`stud_01_main_menu` → `stud_34_skill_training_after`），
//! 用 `vision-svc --ocr-test` 跑出的归一化坐标。
//!
//! ## 这个流程和其他模块的根本差异
//!
//! 其他模块是「打比赛」，页面少、循环快。
//! 种马是**购物 + 养成**，34 个步骤、页面各异，而且**每一步都可能花游戏内货币**。
//!
//! 所以标定的重点不是「坐标精确」，而是**每一步的识别特征**——
//! 认错页面的后果是花错钱。

/// 种马流程的页面标识与关键坐标。
///
/// 每个条目是 `(页面名, 识别关键词, 主操作按钮坐标)`。
///
/// 坐标为空表示「这页只需识别，不需要点固定位置」（比如列表页靠选择列表项）。
pub struct StudPage {
    /// 页面名（日志/状态机用）。
    pub name: &'static str,
    /// 识别这页的关键词（命中即认为在这页）。
    pub markers: &'static [&'static str],
    /// 主操作按钮的坐标（可选）。
    pub primary: Option<crate::layout::Point>,
}

/// 种马流程的页面表，按流程顺序排列。
///
/// 坐标仅标定**位置稳定**的按钮；列表项（球员卡、物品）位置随内容变，
/// 不硬编码，改由「按 OCR 找到目标文字后再算位置」处理。
pub const STUD_PAGES: &[StudPage] = &[
    StudPage {
        name: "主菜单",
        markers: &["游戏主菜单"],
        primary: None,
    },
    StudPage {
        name: "合约主页",
        markers: &["合约", "特殊球员名单"],
        primary: None,
    },
    StudPage {
        name: "球员列表",
        markers: &["等级", "选择视图"],
        primary: None,
    },
    StudPage {
        name: "排序弹窗",
        markers: &["排序", "球员姓名"],
        primary: None,
    },
    StudPage {
        name: "商品详情",
        markers: &["商品详情", "签下"],
        primary: None,
    },
    StudPage {
        name: "付款确认",
        markers: &["付款确认", "支付"],
        primary: None,
    },
    StudPage {
        name: "获得确认",
        markers: &["获得", "OK"],
        primary: None,
    },
    StudPage {
        name: "我的球队",
        markers: &["我的球队", "球员筛选"],
        primary: None,
    },
    StudPage {
        name: "球员动作",
        markers: &["球员动作"],
        primary: None,
    },
    StudPage {
        name: "技巧训练",
        markers: &["技巧训练", "球员技巧"],
        primary: None,
    },
    StudPage {
        name: "物品选择",
        markers: &["选择要使用的物品"],
        primary: None,
    },
    StudPage {
        name: "技巧确认",
        markers: &["执行训练课"],
        primary: None,
    },
    StudPage {
        name: "技巧结果",
        markers: &["附加技巧", "技巧槽"],
        primary: None,
    },
];

/// 球员列表页的固定坐标。
pub mod player_list {
    use crate::layout::Point;

    /// 「等级 x/y」文本的 x 位置（`stud_16_action.png` 实测 0.190~0.194）。
    pub const LEVEL_TEXT_X: f64 = 0.192;
    /// 第一张卡片的等级行 y（实测 0.268）。
    pub const FIRST_CARD_LEVEL_Y: f64 = 0.268;
    /// 卡片行距（实测第二张在 0.430，间距 0.162）。
    pub const CARD_PITCH: f64 = 0.162;

    /// 第 `i` 张卡（0-based）的等级文本位置。
    pub fn card_level(i: usize) -> Point {
        Point::new(LEVEL_TEXT_X, FIRST_CARD_LEVEL_Y + CARD_PITCH * i as f64)
    }

    /// 右侧操作列的 x（排序/筛选都在 x≈0.551）。
    pub const SIDE_COLUMN_X: f64 = 0.551;
    /// 「排序」按钮。
    pub const SORT: Point = Point::new(SIDE_COLUMN_X, 0.263);
    /// 「筛选」按钮。
    pub const FILTER: Point = Point::new(SIDE_COLUMN_X, 0.329);
}

/// 技巧训练页的固定坐标。
pub mod skill {
    use crate::layout::Point;

    /// 右上「关闭」（`stud_29_skill_training.png` 实测 0.885,0.058）。
    pub const CLOSE: Point = Point::new(0.885, 0.058);
    /// 「球员技巧」页签（实测 0.240,0.184）。
    pub const TAB_PLAYER: Point = Point::new(0.240, 0.184);
    /// 「附加技巧」页签（实测 0.496,0.183）。
    pub const TAB_EXTRA: Point = Point::new(0.496, 0.183);
    /// 技巧槽区域起始 y（实测第一个槽 0.239）。
    pub const SLOT_FIRST_Y: f64 = 0.239;
    /// 技巧槽行距（实测第二个槽 0.455，间距 0.216）。
    pub const SLOT_PITCH: f64 = 0.216;
    /// 技巧槽的 x（实测 0.492~0.496）。
    pub const SLOT_X: f64 = 0.494;

    /// 第 `i` 个技巧槽（0-based）。
    pub fn slot(i: usize) -> Point {
        Point::new(SLOT_X, SLOT_FIRST_Y + SLOT_PITCH * i as f64)
    }
}

/// 识别当前在种马流程的哪一页。
///
/// 按 `STUD_PAGES` 顺序匹配**第一个命中的**——顺序即特异性从高到低。
pub fn detect_page(ocr: &bot_vision::OcrResult) -> Option<&'static str> {
    for page in STUD_PAGES {
        for marker in page.markers {
            if ocr.contains(marker) {
                return Some(page.name);
            }
        }
    }
    None
}

/// 从球员列表页读出所有「等级 x/y」，返回 `(卡片索引, level, max)`。
///
/// 按 x 过滤到等级文本列，再按 y 排序——这样即使 OCR 顺序乱也能对上卡片。
pub fn read_card_levels(ocr: &bot_vision::OcrResult) -> Vec<(usize, u32, u32)> {
    const TOL_X: f64 = 0.05;

    let mut hits: Vec<(f64, u32, u32)> = Vec::new();
    for w in &ocr.words {
        if (w.x - player_list::LEVEL_TEXT_X).abs() > TOL_X {
            continue;
        }
        if let Some((lv, mx)) = crate::swap::parse_level_pair(&w.text) {
            hits.push((w.y, lv, mx));
        }
    }
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    hits.into_iter()
        .enumerate()
        .map(|(i, (_, lv, mx))| (i, lv, mx))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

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

    /// 复刻 `stud_16_action.png` 的真实片段。
    fn real_player_list() -> OcrResult {
        ocr_layout(&[
            ("球员", 0.073, 0.067),
            ("动作", 0.535, 0.070),
            ("55", 0.090, 0.210),
            ("GK", 0.095, 0.240),
            ("Gedeon Verlaine", 0.190, 0.226),
            ("等级1/39", 0.190, 0.268),
            ("排序", 0.551, 0.263),
            ("筛选", 0.551, 0.329),
            ("55", 0.096, 0.380),
            ("GK", 0.100, 0.406),
            ("等级1/39", 0.192, 0.430),
            ("56", 0.095, 0.542),
            ("SS", 0.099, 0.573),
        ])
    }

    #[test]
    fn detects_player_list_page() {
        let p = detect_page(&real_player_list());
        assert_eq!(p, Some("球员列表"), "应识别为球员列表页");
    }

    #[test]
    fn reads_two_card_levels_from_real_layout() {
        let levels = read_card_levels(&real_player_list());
        assert_eq!(levels.len(), 2, "应读到两张卡的等级");
        assert_eq!(levels[0], (0, 1, 39), "第一张：1/39");
        assert_eq!(levels[1], (1, 1, 39), "第二张：1/39");
    }

    #[test]
    fn ignores_overall_rating_column() {
        // 左边界 0.090 的 "55" 是总评，不是等级 —— 不能被当等级
        let levels = read_card_levels(&real_player_list());
        assert!(
            levels.iter().all(|(_, lv, _)| *lv == 1),
            "不该把总评 55 当等级"
        );
    }

    #[test]
    fn card_positions_are_evenly_spaced() {
        let a = player_list::card_level(0).y;
        let b = player_list::card_level(1).y;
        assert!((b - a - player_list::CARD_PITCH).abs() < 1e-9);
    }

    #[test]
    fn skill_slots_evenly_spaced() {
        let a = skill::slot(0).y;
        let b = skill::slot(1).y;
        assert!((b - a - skill::SLOT_PITCH).abs() < 1e-9);
    }

    #[test]
    fn detects_skill_training_page() {
        let o = ocr_layout(&[
            ("技巧训练", 0.055, 0.070),
            ("球员技巧", 0.240, 0.184),
            ("附加技巧", 0.496, 0.183),
            ("关闭", 0.885, 0.058),
        ]);
        assert_eq!(detect_page(&o), Some("技巧训练"));
    }

    #[test]
    fn page_order_is_specific_first() {
        // 主菜单在列表最后但必须先匹配——因为它最特征。
        // 这里断言：同时有「游戏主菜单」和「等级」时，应判为主菜单
        let o = ocr_layout(&[
            ("游戏主菜单", 0.2, 0.05),
            ("等级1/39", 0.190, 0.268),
        ]);
        assert_eq!(
            detect_page(&o),
            Some("主菜单"),
            "主菜单关键词应优先（STUD_PAGES 顺序即特异性）"
        );
    }

    #[test]
    fn unknown_page_returns_none() {
        let o = ocr_layout(&[("完全无关", 0.5, 0.5)]);
        assert_eq!(detect_page(&o), None);
    }

    #[test]
    fn empty_ocr_returns_none() {
        assert_eq!(detect_page(&OcrResult::empty()), None);
    }

    #[test]
    fn all_coordinates_within_screen() {
        let pts = [
            player_list::SORT,
            player_list::FILTER,
            skill::CLOSE,
            skill::TAB_PLAYER,
            skill::TAB_EXTRA,
            skill::slot(0),
            player_list::card_level(0),
        ];
        for p in pts {
            assert!(p.x > 0.0 && p.x < 1.0, "x 越界 {}", p.x);
            assert!(p.y > 0.0 && p.y < 1.0, "y 越界 {}", p.y);
        }
    }
}
