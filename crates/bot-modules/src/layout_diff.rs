//! 版面标定（第三批）：难度/赛事等级选择页。
//!
//! ## 数据来源
//!
//! `tests/EfootballBot.Tests/TestData/weekly/wk_difficulty_list.png` 与
//! `wk_difficulty_popup.png`，用 `vision-svc --ocr-test` 跑出的归一化坐标。
//!
//! ## 实测坐标
//!
//! ```text
//! [0.070,0.067] 选择赛事等级      ← 标题
//! [0.082,0.218] 新手
//! [0.089,0.329] 业余
//! [0.088,0.439] 标准
//! [0.089,0.550] 职业
//! [0.089,0.661] 顶尖球员
//! [0.089,0.772] 超级球星
//! [0.079,0.905] 返回
//! ```
//!
//! 六档是**等距单列**：x≈0.085，y 从 0.218 起每档 +0.1105。
//!
//! ## 「传奇」档为什么不在表里
//!
//! 这个活动的可选难度上限是「超级球星」——游戏按活动内容限制档位。
//! 所以选「传奇」时会找不到行，调用方必须处理这种情况（报错而不是乱点）。

use crate::layout::Point;

/// 难度档位（按显示顺序）。
///
/// 注意：不同活动开放的上限不同，不能假设七档都能选。
pub const DIFFICULTY_LEVELS: [&str; 7] = [
    "新手",
    "业余",
    "标准",
    "职业",
    "顶尖球员",
    "超级球星",
    "传奇",
];

/// 第一档「新手」的坐标。
pub const ROW_FIRST: Point = Point::new(0.085, 0.218);
/// 档位行距（实测 0.1105）。
pub const ROW_PITCH: f64 = 0.1105;

/// 难度页底部的「返回」。
pub const BACK_BUTTON: Point = Point::new(0.079, 0.905);

/// 第 `i` 档（0-based）的坐标。
///
/// `i >= 7` 时钳到最后一行，避免点到空白。
pub fn level_row(i: usize) -> Point {
    let i = i.min(DIFFICULTY_LEVELS.len() - 1);
    Point::new(ROW_FIRST.x, ROW_FIRST.y + ROW_PITCH * i as f64)
}

/// 某个难度名对应第几行（0-based）。
///
/// 返回 `None` 表示不是合法难度名。
pub fn level_row_index(name: &str) -> Option<usize> {
    let key = bot_vision::OcrText::new(name);
    DIFFICULTY_LEVELS
        .iter()
        .position(|l| bot_vision::OcrText::new(*l).norm() == key.norm())
}

/// 从 OCR 里读出**当前页实际可选**的难度档位。
///
/// 返回 `(档位名, 该行的 y 坐标)`，按 y 升序。
///
/// 为什么要读而不是直接用常量表：游戏按活动内容限制上限
/// （实测某活动只到「超级球星」，「传奇」不在列表里）。
/// 直接按常量表点第 7 行会点到「返回」按钮上。
pub fn detect_available_levels(ocr: &bot_vision::OcrResult) -> Vec<(String, f64)> {
    const TOL_X: f64 = 0.06;

    let mut out: Vec<(String, f64)> = Vec::new();
    for word in &ocr.words {
        // 只认左列（x 接近 ROW_FIRST.x）
        if (word.x - ROW_FIRST.x).abs() > TOL_X {
            continue;
        }
        let norm = word.norm();
        for level in DIFFICULTY_LEVELS {
            let target = bot_vision::OcrText::new(level);
            if norm.contains(target.norm()) && !out.iter().any(|(n, _)| n == level) {
                out.push(((*level).to_string(), word.y));
                break;
            }
        }
    }
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

/// 在已发现的档位里找目标档的 y 坐标。
///
/// 返回 `None` 表示目标档**不在本活动的可选范围**（比如想要「传奇」但只开到超级球星）。
pub fn find_level_y(available: &[(String, f64)], want: &str) -> Option<f64> {
    let key = bot_vision::OcrText::new(want);
    available
        .iter()
        .find(|(name, _)| bot_vision::OcrText::new(name).norm() == key.norm())
        .map(|(_, y)| *y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr_at(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.05, 0.035))
                .collect(),
            ..Default::default()
        }
    }

    /// 复刻 `wk_difficulty_list.png` 的真实片段。
    fn real_difficulty_page() -> OcrResult {
        ocr_at(&[
            ("选择赛事等级", 0.070, 0.067),
            ("新手", 0.082, 0.218),
            ("业余", 0.089, 0.329),
            ("标准", 0.088, 0.439),
            ("职业", 0.089, 0.550),
            ("顶尖球员", 0.089, 0.661),
            ("超级球星", 0.089, 0.772),
            ("返回", 0.079, 0.905),
            // 右侧的奖励说明（不该被当难度）
            ("主要奖励", 0.576, 0.445),
            ("等级奖励", 0.577, 0.616),
        ])
    }

    #[test]
    fn detects_all_six_available_levels() {
        let levels = detect_available_levels(&real_difficulty_page());
        let names: Vec<&str> = levels.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["新手", "业余", "标准", "职业", "顶尖球员", "超级球星"],
            "应识别出六档，按 y 升序"
        );
    }

    #[test]
    fn ignores_right_column_text() {
        // 「主要奖励」「等级奖励」在右列，不能被当难度
        let levels = detect_available_levels(&real_difficulty_page());
        assert!(!levels.iter().any(|(n, _)| n == "主要奖励"));
        assert!(!levels.iter().any(|(n, _)| n == "等级奖励"));
    }

    #[test]
    fn legendary_not_available_on_this_page() {
        // 这个活动只开到超级球星，「传奇」不在列表里
        let levels = detect_available_levels(&real_difficulty_page());
        assert!(
            find_level_y(&levels, "传奇").is_none(),
            "本页没有「传奇」档，不能假装有"
        );
    }

    #[test]
    fn finds_target_level_y() {
        let levels = detect_available_levels(&real_difficulty_page());
        let y = find_level_y(&levels, "职业").expect("应能找到职业档");
        assert!((y - 0.550).abs() < 0.01, "职业档实际 y={y}");
    }

    #[test]
    fn rows_are_evenly_spaced() {
        let a = level_row(0).y;
        let b = level_row(1).y;
        let c = level_row(2).y;
        assert!((b - a - ROW_PITCH).abs() < 1e-9);
        assert!((c - b - ROW_PITCH).abs() < 1e-9);
    }

    #[test]
    fn row_index_for_known_names() {
        assert_eq!(level_row_index("新手"), Some(0));
        assert_eq!(level_row_index("超级球星"), Some(5));
        assert_eq!(level_row_index("传奇"), Some(6));
        assert_eq!(level_row_index("不存在的档"), None);
    }

    #[test]
    fn traditional_name_matches() {
        // 繁体「超級球星」也要能定位
        assert_eq!(level_row_index("超級球星"), Some(5));
    }

    #[test]
    fn row_clamps_out_of_range() {
        // 越界不该 panic
        assert_eq!(level_row(99), level_row(6));
    }

    #[test]
    fn all_points_within_screen() {
        for i in 0..DIFFICULTY_LEVELS.len() {
            let p = level_row(i);
            assert!(p.x > 0.0 && p.x < 1.0);
            assert!(p.y > 0.0 && p.y < 1.0);
        }
        assert!(BACK_BUTTON.y > 0.0 && BACK_BUTTON.y < 1.0);
    }
}
