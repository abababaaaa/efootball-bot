//! 版面标定（第二批）：满级换人的排序/筛选、球员详情等级。
//!
//! ## 数据来源
//!
//! 全部来自 `tests/EfootballBot.Tests/TestData/swap/` 里的**真实截图**，
//! 用 `vision-svc --ocr-test` 跑出的归一化坐标。
//!
//! ## 本批标定的三个关键位置
//!
//! ### 1. 球员详情页的等级/能力点
//!
//! 截图 `detail_salah_22of22.png`（1280×720）实测：
//! ```text
//! [0.496,0.406 0.034x0.045] 22     ← 等级分子
//! [0.530,0.420 0.020x0.029] /22    ← 等级分母（斜杠+上限）
//! [0.595,0.405 0.022x0.051] 2      ← 能力点
//! [0.497,0.359] 等级               ← 标签
//! [0.587,0.358] 能力点             ← 标签
//! ```
//!
//! ### 2. 排序弹窗的选项列
//!
//! 截图 `sort_overall_checked.png` 实测：
//! ```text
//! [0.552,0.198] 球员姓名
//! [0.553,0.264] 位置
//! [0.546,0.330] 整体评价     ← 目标
//! ```
//! 选项是**等距单列**，x≈0.55，间距 0.066。
//!
//! ### 3. 排序方向箭头
//!
//! 截图 `sort_arrow_down.png` / `sort_arrow_up.png` 是同一控件两个状态，
//! 位置在弹窗右上（x≈0.93, y≈0.07）。**靠形状差异判断方向**，不靠文字。

/// 球员详情页的数据栏位置。
pub mod detail {
    use crate::layout::Point;

    /// 「等级」标签。
    pub const LABEL_LEVEL: Point = Point::new(0.497, 0.359);
    /// 等级分子（如 `22`）。
    pub const VALUE_LEVEL: Point = Point::new(0.496, 0.406);
    /// 等级分母（如 `/22`，含斜杠）。
    pub const VALUE_LEVEL_MAX: Point = Point::new(0.530, 0.420);
    /// 「能力点」标签。
    pub const LABEL_POINTS: Point = Point::new(0.587, 0.358);
    /// 能力点数值。
    pub const VALUE_POINTS: Point = Point::new(0.595, 0.405);
    /// 「整体实力」标签（换人是否生效的判据）。
    pub const LABEL_OVERALL: Point = Point::new(0.864, 0.191);
    /// 整体实力数值（如 `2814`）。
    pub const VALUE_OVERALL: Point = Point::new(0.852, 0.233);

    /// 从详情页 OCR 结果的词列表里，取「等级分子 / 分母 / 能力点」三处。
    ///
    /// 返回 `(level, level_max, points)`，读不到的项为 `None`。
    ///
    /// 为什么按位置取而不是按文字找：`22` 和 `2` 这种纯数字在整帧里到处都是
    /// （身高、体重、年龄都是数字），只有**位置**能区分它们在哪个字段。
    pub fn read_status(
        words: &[bot_vision::OcrWord],
    ) -> (Option<u32>, Option<u32>, Option<u32>) {
        const TOL: f64 = 0.04;

        let near = |p: Point| {
            words
                .iter()
                .find(|w| (w.x - p.x).abs() <= TOL && (w.y - p.y).abs() <= TOL)
        };

        let level = near(VALUE_LEVEL).and_then(|w| first_number(&w.text));
        // 分母的文本可能是 `/22` 也可能是 `22`，统一抽数字
        let max = near(VALUE_LEVEL_MAX).and_then(|w| first_number(&w.text));
        let points = near(VALUE_POINTS).and_then(|w| first_number(&w.text));

        (level, max, points)
    }

    fn first_number(s: &str) -> Option<u32> {
        let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        // 只取前 3 位（等级上限实测 24~37，能力点最多两位）
        digits.chars().take(3).collect::<String>().parse().ok()
    }
}

/// 排序弹窗。
pub mod sort {
    use crate::layout::Point;

    /// 选项列的 x 坐标（三张截图实测都在 0.546~0.553）。
    pub const COLUMN_X: f64 = 0.550;
    /// 第一项「球员姓名」的 y。
    pub const ROW_PLAYER_NAME: Point = Point::new(COLUMN_X, 0.198);
    /// 第二项「位置」。
    pub const ROW_POSITION: Point = Point::new(COLUMN_X, 0.264);
    /// 第三项「整体评价」——**换人时要选这一项**。
    pub const ROW_OVERALL: Point = Point::new(COLUMN_X, 0.330);

    /// 行间距（实测 0.066）。
    pub const ROW_PITCH: f64 = 0.066;

    /// 第 `i` 项（0-based）的坐标。
    pub fn row(i: usize) -> Point {
        Point::new(COLUMN_X, ROW_PLAYER_NAME.y + ROW_PITCH * i as f64)
    }

    /// 方向箭头位置（右上角，两个状态同一位置）。
    pub const ARROW: Point = Point::new(0.934, 0.074);
}

/// 筛选页。
pub mod filter {
    use crate::layout::Point;

    /// 「完成」按钮（筛选页右上，实测 `detail_*` 同位置模式）。
    pub const DONE: Point = Point::new(0.887, 0.059);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;

    fn w(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.03, 0.03)
    }

    /// 复刻 `detail_salah_22of22.png` 的真实 OCR 片段。
    fn salah_words() -> Vec<OcrWord> {
        vec![
            w("身高", 0.036, 0.360),
            w("175", 0.033, 0.402),
            w("体重", 0.131, 0.359),
            w("71", 0.130, 0.404),
            w("年龄", 0.222, 0.359),
            w("32", 0.221, 0.403),
            w("等级", 0.497, 0.359),
            w("22", 0.496, 0.406),
            w("/22", 0.530, 0.420),
            w("能力点", 0.587, 0.358),
            w("2", 0.595, 0.405),
        ]
    }

    #[test]
    fn reads_level_from_real_layout() {
        let (level, max, _) = detail::read_status(&salah_words());
        assert_eq!(level, Some(22), "等级分子应从 x=0.496 读到 22");
        assert_eq!(max, Some(22), "等级分母应从 /22 读到 22");
    }

    #[test]
    fn reads_points_from_real_layout() {
        let (_, _, points) = detail::read_status(&salah_words());
        assert_eq!(points, Some(2), "能力点应从 x=0.595 读到 2");
    }

    #[test]
    fn does_not_confuse_height_with_level() {
        // 这条是关键：身高 175、年龄 32 都在同一行附近，
        // 但只有 (0.496, 0.406) 那才是等级
        let (level, _, _) = detail::read_status(&salah_words());
        assert_ne!(level, Some(175), "不能把身高当等级");
        assert_ne!(level, Some(32), "不能把年龄当等级");
    }

    #[test]
    fn missing_fields_return_none() {
        let words = vec![w("无关", 0.1, 0.1)];
        let (l, m, p) = detail::read_status(&words);
        assert!(l.is_none() && m.is_none() && p.is_none());
    }

    #[test]
    fn sort_rows_are_evenly_spaced() {
        assert!((sort::ROW_POSITION.y - sort::ROW_PLAYER_NAME.y - sort::ROW_PITCH).abs() < 1e-9);
        assert!((sort::ROW_OVERALL.y - sort::ROW_POSITION.y - sort::ROW_PITCH).abs() < 1e-9);
    }

    #[test]
    fn sort_row_indexing() {
        assert_eq!(sort::row(0), sort::ROW_PLAYER_NAME);
        assert_eq!(sort::row(1), sort::ROW_POSITION);
        assert_eq!(sort::row(2), sort::ROW_OVERALL);
    }

    #[test]
    fn all_points_within_screen() {
        let pts = [
            detail::VALUE_LEVEL,
            detail::VALUE_LEVEL_MAX,
            detail::VALUE_POINTS,
            sort::ROW_OVERALL,
            sort::ARROW,
            filter::DONE,
        ];
        for p in pts {
            assert!(p.x > 0.0 && p.x < 1.0, "x 越界: {}", p.x);
            assert!(p.y > 0.0 && p.y < 1.0, "y 越界: {}", p.y);
        }
    }
}
