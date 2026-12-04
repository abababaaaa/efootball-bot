//! 版面标定（第六批）：筛选页。
//!
//! ## 数据来源
//!
//! `tests/EfootballBot.Tests/TestData/swap/filter_cardtype_set.png`（1280×720），
//! 用 `vision-svc --ocr-test` 跑出的归一化坐标。
//!
//! ## 一个必须先说的修复
//!
//! 这一页之前 OCR **返回空**——不是读不到文字，而是 `vision-svc` 在
//! reading-order 排序时 panic 了：
//!
//! ```text
//! panicked at smallsort.rs:854:
//! user-provided comparison function does not correctly implement a total order
//! ```
//!
//! 根因是「y 差大就比 y、否则比 x」的随参数变化比较函数不满足全序。
//! 上一轮只修了 `ocr.rs`，漏了 `infer.rs` 里**同一段逻辑的复制**。
//! 两处都改成「先聚行、再按 (行号, x)」后，这一页正常读出 57 个词。
//!
//! ## 实测坐标
//!
//! ```text
//! [0.206,0.070] 筛选            ← 标题
//! [0.886,0.056] 取消            ← 右上
//! [0.740,0.056] Y 重设          ← 右上
//! [0.217,0.195] 俱乐部球队
//! [0.227,0.262] 类别
//! [0.227,0.330] 国家/地区
//! [0.227,0.397] 最佳位置
//! [0.227,0.460] 卡牌类型        ← 换人要选这一项
//! [0.502,0.463] 精选/高光/...   ← 该项当前值
//! ```
//!
//! 左列项目 x≈0.227，y 从 0.195 起每行 +0.067。

use crate::layout::Point;

/// 筛选页左侧的项目列（按显示顺序）。
pub const FILTER_ROWS: [&str; 5] = ["俱乐部球队", "类别", "国家/地区", "最佳位置", "卡牌类型"];

/// 第一行「俱乐部球队」的坐标。
pub const ROW_FIRST: Point = Point::new(0.217, 0.195);
/// 行距（实测 0.195 → 0.262 → 0.330 → 0.397 → 0.460，约 0.066）。
pub const ROW_PITCH: f64 = 0.066;

/// 「卡牌类型」那一行的坐标（换人流程的目标项）。
pub const ROW_CARD_TYPE: Point = Point::new(0.227, 0.460);

/// 右上「取消」。
pub const CANCEL: Point = Point::new(0.886, 0.056);
/// 右上「重设」。
pub const RESET: Point = Point::new(0.740, 0.056);

/// 第 `i` 行（0-based）的坐标。
pub fn row(i: usize) -> Point {
    let i = i.min(FILTER_ROWS.len() - 1);
    Point::new(ROW_FIRST.x, ROW_FIRST.y + ROW_PITCH * i as f64)
}

/// 「卡牌类型」在列表里的索引（0-based）——换人时要移到这行。
pub const CARD_TYPE_INDEX: usize = 4;

/// 从 OCR 读出**当前页实际显示**的筛选项（左列）。
///
/// 返回 `(项目名, y)`，按 y 升序。
///
/// 为什么读而不是用常量表：不同位置的筛选页项目略有差异
/// （前锋页可能没有「最佳位置」），写死会点到错行。
pub fn detect_filter_rows(ocr: &bot_vision::OcrResult) -> Vec<(String, f64)> {
    const TOL_X: f64 = 0.06;

    let mut out: Vec<(String, f64)> = Vec::new();
    for w in &ocr.words {
        if (w.x - ROW_FIRST.x).abs() > TOL_X {
            continue;
        }
        let norm = w.norm();
        for name in FILTER_ROWS {
            let target = bot_vision::OcrText::new(name);
            if norm.contains(target.norm()) && !out.iter().any(|(n, _)| n == name) {
                out.push(((*name).to_string(), w.y));
                break;
            }
        }
    }
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

/// 在已发现的行里找「卡牌类型」的索引。
///
/// 返回 `None` 表示这一页没有该项（比如筛选内容不同）。
pub fn find_card_type_index(rows: &[(String, f64)]) -> Option<usize> {
    rows.iter().position(|(n, _)| n == "卡牌类型")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr_layout(items: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: items
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.05, 0.04))
                .collect(),
            width: 1280,
            height: 720,
        }
    }

    /// 复刻 `filter_cardtype_set.png` 的真实片段。
    fn real_filter_page() -> OcrResult {
        ocr_layout(&[
            ("筛选", 0.206, 0.070),
            ("取消", 0.886, 0.056),
            ("俱乐部球队", 0.217, 0.195),
            ("类别", 0.227, 0.262),
            ("国家/地区", 0.227, 0.330),
            ("最佳位置", 0.227, 0.397),
            ("卡牌类型", 0.227, 0.460),
            // 右侧的值列（不该被当项目）
            ("无", 0.734, 0.262),
            ("无", 0.734, 0.328),
        ])
    }

    #[test]
    fn detects_all_five_rows() {
        let rows = detect_filter_rows(&real_filter_page());
        let names: Vec<&str> = rows.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec!["俱乐部球队", "类别", "国家/地区", "最佳位置", "卡牌类型"],
            "应识别五行，按 y 升序"
        );
    }

    #[test]
    fn ignores_right_value_column() {
        // 右列「无」不该被当项目
        let rows = detect_filter_rows(&real_filter_page());
        assert!(!rows.iter().any(|(n, _)| n == "无"));
    }

    #[test]
    fn finds_card_type_index() {
        let rows = detect_filter_rows(&real_filter_page());
        assert_eq!(find_card_type_index(&rows), Some(4), "卡牌类型是第 5 行");
    }

    #[test]
    fn rows_are_evenly_spaced() {
        let a = row(0).y;
        let b = row(1).y;
        assert!((b - a - ROW_PITCH).abs() < 1e-9);
    }

    #[test]
    fn card_type_row_matches_measured() {
        // 常量表里「卡牌类型」的位置应与实测一致
        assert!((ROW_CARD_TYPE.y - 0.460).abs() < 0.01);
        assert!((ROW_CARD_TYPE.x - 0.227).abs() < 0.02);
    }

    #[test]
    fn row_index_clamps() {
        assert_eq!(row(99), row(FILTER_ROWS.len() - 1));
    }

    #[test]
    fn missing_card_type_returns_none() {
        // 某些筛选页（比如按位置筛选）没有卡牌类型
        let rows = vec![
            ("类别".to_string(), 0.26),
            ("国家/地区".to_string(), 0.33),
        ];
        assert_eq!(find_card_type_index(&rows), None);
    }

    #[test]
    fn traditional_names_match() {
        let o = ocr_layout(&[
            ("俱樂部球隊", 0.217, 0.195),
            ("卡牌類型", 0.227, 0.460),
        ]);
        let rows = detect_filter_rows(&o);
        assert_eq!(rows.len(), 2, "繁体也应能识别");
        assert_eq!(find_card_type_index(&rows), Some(1));
    }
}
