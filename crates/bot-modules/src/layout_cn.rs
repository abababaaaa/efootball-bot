//! 版面标定（第五批）：国服周活动的比赛难度页。
//!
//! ## 数据来源
//!
//! `tests/EfootballBot.Tests/TestData/cnweekly/cn_tour_difficulty.png`，
//! 用 `vision-svc --ocr-test` 跑出的归一化坐标。
//!
//! ## 与国际服的根本差异：**横排 vs 竖列**
//!
//! | | 国际服（`wk_difficulty_list`） | 国服（`cn_tour_difficulty`） |
//! |---|---|---|
//! | 布局 | 竖列单列 | **横排五列** |
//! | x | 固定 0.085 | 0.077 / 0.297 / 0.518 / 0.738 / 0.944 |
//! | y | 逐行递增 0.11 | 固定 0.28 |
//!
//! 所以**不能复用国际服的 `level_row()`**——按那套坐标点国服页面会点到空白。
//!
//! ## 实测坐标
//!
//! ```text
//! [0.074,0.072] 选择比赛难度      ← 标题
//! [0.077,0.283] 新手
//! [0.297,0.280] 业余
//! [0.518,0.272] 标准
//! [0.738,0.281] 职业
//! [0.944,0.283] 顶尖球(员)
//! ```

use crate::layout::Point;

/// 国服难度页的档位（横排，左到右）。
///
/// 实测这一页只显示五档（顶尖球员的「员」被截断，OCR 读到「顶尖球」）。
pub const CN_DIFFICULTY_LEVELS: [&str; 5] = ["新手", "业余", "标准", "职业", "顶尖球员"];

/// 五档的横排坐标（实测）。
pub const CN_DIFFICULTY_POINTS: [Point; 5] = [
    Point::new(0.077, 0.283),
    Point::new(0.297, 0.280),
    Point::new(0.518, 0.272),
    Point::new(0.738, 0.281),
    Point::new(0.944, 0.283),
];

/// 国服难度页的 y（五档几乎同高，取平均）。
pub const CN_ROW_Y: f64 = 0.280;

/// 第 `i` 档（0-based）的坐标。越界钳到最后一档。
pub fn cn_level_point(i: usize) -> Point {
    CN_DIFFICULTY_POINTS[i.min(CN_DIFFICULTY_POINTS.len() - 1)]
}

/// 按名字找档位索引。
pub fn cn_level_index(name: &str) -> Option<usize> {
    let key = bot_vision::OcrText::new(name);
    CN_DIFFICULTY_LEVELS
        .iter()
        .position(|l| bot_vision::OcrText::new(*l).norm() == key.norm())
}

/// 从 OCR 读出**当前页实际显示**的档位（横排）。
///
/// 返回 `(档位名, x, y)`，按 x 升序。
///
/// 为什么要读而不是直接用常量：国服这一页只显示五档，
/// 而国际服那页有六档。写死档数会在另一个服上点错。
pub fn detect_cn_levels(ocr: &bot_vision::OcrResult) -> Vec<(String, f64, f64)> {
    // 只在难度行的 y 附近找（±0.06），排除标题和说明文字
    const TOL_Y: f64 = 0.06;

    let mut out: Vec<(String, f64, f64)> = Vec::new();
    for w in &ocr.words {
        if (w.y - CN_ROW_Y).abs() > TOL_Y {
            continue;
        }
        let norm = w.norm();
        for level in CN_DIFFICULTY_LEVELS {
            let target = bot_vision::OcrText::new(level);
            // 注意：国服「顶尖球员」可能被识别成「顶尖球」（末字截断），
            // 所以用「包含」而不是「相等」
            let hit = norm.contains(target.norm())
                || (level == "顶尖球员" && norm.contains(bot_vision::OcrText::new("顶尖").norm()));
            if hit && !out.iter().any(|(n, _, _)| n == level) {
                out.push(((*level).to_string(), w.x, w.y));
                break;
            }
        }
    }
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr_layout(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.05, 0.05))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    /// 复刻 `cn_tour_difficulty.png` 的真实片段。
    fn real_cn_difficulty() -> OcrResult {
        ocr_layout(&[
            ("选择比赛难度", 0.074, 0.072),
            ("新手", 0.077, 0.283),
            ("业余", 0.297, 0.280),
            ("标准", 0.518, 0.272),
            ("职业", 0.738, 0.281),
            ("顶尖球", 0.944, 0.283),
            // 下方说明文字（不该被当档位）
            ("适合刚接触实况或不熟悉游", 0.022, 0.463),
            ("对游戏有一定了解，有较低", 0.242, 0.462),
        ])
    }

    #[test]
    fn detects_five_horizontal_levels() {
        let levels = detect_cn_levels(&real_cn_difficulty());
        let names: Vec<&str> = levels.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["新手", "业余", "标准", "职业", "顶尖球员"],
            "应识别出五档横排，按 x 升序"
        );
    }

    #[test]
    fn truncated_top_level_still_matches() {
        // 「顶尖球员」被 OCR 读成「顶尖球」，仍应认出
        let levels = detect_cn_levels(&real_cn_difficulty());
        assert!(
            levels.iter().any(|(n, _, _)| n == "顶尖球员"),
            "末字截断也要能识别"
        );
    }

    #[test]
    fn ignores_description_text() {
        let levels = detect_cn_levels(&real_cn_difficulty());
        assert_eq!(levels.len(), 5, "说明文字不该被当档位");
    }

    #[test]
    fn points_are_horizontal_not_vertical() {
        // 这是与国际服最关键的区别：y 几乎相同，x 递增
        let ys: Vec<f64> = CN_DIFFICULTY_POINTS.iter().map(|p| p.y).collect();
        let spread = ys.iter().cloned().fold(f64::MIN, f64::max)
            - ys.iter().cloned().fold(f64::MAX, f64::min);
        assert!(spread < 0.02, "五档应几乎同一行，实际 y 跨 {spread}");
    }

    #[test]
    fn x_increases_left_to_right() {
        for i in 1..CN_DIFFICULTY_POINTS.len() {
            assert!(
                CN_DIFFICULTY_POINTS[i].x > CN_DIFFICULTY_POINTS[i - 1].x,
                "第 {i} 档应在第 {} 档右边",
                i - 1
            );
        }
    }

    #[test]
    fn different_from_international_layout() {
        // 守一条架构事实：国服横排不能拿去套国际服的竖列函数
        let cn_x = CN_DIFFICULTY_POINTS[0].x;
        let cn_y = CN_DIFFICULTY_POINTS[0].y;
        let intl = crate::layout_diff::level_row(0);
        assert!(
            (cn_x - intl.x).abs() > 0.005 || (cn_y - intl.y).abs() > 0.02,
            "国服首档坐标不应与国际服重合（说明两套布局确实不同）"
        );
    }

    #[test]
    fn index_lookup() {
        assert_eq!(cn_level_index("新手"), Some(0));
        assert_eq!(cn_level_index("顶尖球员"), Some(4));
        assert_eq!(cn_level_index("传奇"), None, "国服这页没有传奇档");
    }

    #[test]
    fn traditional_matches() {
        assert_eq!(cn_level_index("頂尖球員"), Some(4));
    }

    #[test]
    fn point_clamps() {
        assert_eq!(cn_level_point(99), CN_DIFFICULTY_POINTS[4]);
    }
}
