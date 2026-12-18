//! OCR 结果模型与查询。对应 C# `Core/Vision/OcrRecognizer.cs` 的纯逻辑部分。
//!
//! 为什么这层单独拆出来：**识别引擎（onnx）会换、会关、会失败，但「拿到一堆词之后
//! 怎么判断界面」不应该跟着变**。C# 侧 795 行里有一半是这类查询逻辑（行合并、
//! 归一化匹配、去重、拼接），它们全部可单测，且与推理后端无关。
//!
//! 关键设计（与 C# 逐条对齐）：
//! - **归一化入口唯一**：所有查询都走 `OcrText::norm`，防止「一处繁简、一处不转」；
//! - **行合并**：OCR 常把一句话拆成多个词，判定「关键比赛」这类短语必须先合并；
//! - **坐标是归一化 0~1**：不同分辨率（1080p / 1440p / 窗口化）共用同一套词表。

use crate::ocr::{normalize, OcrText};

/// 一个识别出的词。
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWord {
    pub text: String,
    /// 归一化 0~1 的中心坐标。
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub confidence: f64,
}

impl OcrWord {
    pub fn new(text: impl Into<String>, x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            text: text.into(),
            x,
            y,
            w,
            h,
            confidence: 1.0,
        }
    }

    pub fn with_confidence(mut self, c: f64) -> Self {
        self.confidence = c;
        self
    }

    /// 归一化后的文本。
    pub fn norm(&self) -> OcrText {
        OcrText::new(&self.text)
    }

    /// 右边界 / 下边界（合并同行词用）。
    pub fn right(&self) -> f64 {
        self.x + self.w / 2.0
    }
    pub fn left(&self) -> f64 {
        self.x - self.w / 2.0
    }
    pub fn center_y(&self) -> f64 {
        self.y
    }
}

/// 合并后的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// 一帧的 OCR 结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrResult {
    pub words: Vec<OcrWord>,
    pub width: u32,
    pub height: u32,
}

impl OcrResult {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// 把 y 接近的词并成一行（OCR 会把一句话拆成多个词）。
    ///
    /// 阈值 0.012（归一化）：约等于 1080p 下 13 像素。
    /// 太小会把两行并成一行，太大会把一句话拆开——C# 侧实测取这个值。
    pub fn lines(&self) -> Vec<OcrLine> {
        const SAME_LINE_Y: f64 = 0.012;

        let mut sorted: Vec<_> = self.words.iter().collect();
        sorted.sort_by(|a, b| a.center_y().total_cmp(&b.center_y()));

        let mut lines: Vec<Vec<&OcrWord>> = Vec::new();
        for word in sorted {
            match lines.last_mut() {
                Some(cur) if (word.center_y() - cur[0].center_y()).abs() <= SAME_LINE_Y => {
                    cur.push(word);
                }
                _ => lines.push(vec![word]),
            }
        }

        lines
            .into_iter()
            .map(|mut group| {
                group.sort_by(|a, b| a.left().total_cmp(&b.left()));
                let x0 = group.iter().map(|w| w.left()).fold(f64::INFINITY, f64::min);
                let x1 = group.iter().map(|w| w.right()).fold(f64::NEG_INFINITY, f64::max);
                let y = group[0].center_y();
                let h = group.iter().map(|w| w.h).fold(0.0, f64::max);
                let text = group.iter().map(|w| w.text.as_str()).collect();
                OcrLine {
                    text,
                    x: (x0 + x1) / 2.0,
                    y,
                    w: x1 - x0,
                    h,
                }
            })
            .collect()
    }

    /// 找包含关键词的词（关键词与文本都先归一化）。
    pub fn find_all(&self, keyword: &str) -> Vec<&OcrWord> {
        let key = normalize(keyword);
        self.words.iter()
            .filter(|w| !key.is_empty() && normalize(&w.text).contains(&key))
            .collect()
    }

    pub fn contains(&self, keyword: &str) -> bool {
        let key = normalize(keyword);
        !key.is_empty() && self.words.iter().any(|w| normalize(&w.text).contains(&key))
    }

    pub fn contains_any(&self, keywords: &[&str]) -> bool {
        let keys: Vec<_> = keywords.iter().map(|k| normalize(k)).filter(|k| !k.is_empty()).collect();
        !keys.is_empty() && self.words.iter().any(|w| {
            let text = normalize(&w.text);
            keys.iter().any(|key| text.contains(key))
        })
    }

    /// 找包含关键词的行（跨词的短语必须用这个）。
    pub fn find_lines(&self, keyword: &str) -> Vec<OcrLine> {
        let key = normalize(keyword);
        if key.is_empty() {
            return Vec::new();
        }
        self.lines()
            .into_iter()
            .filter(|l| normalize(&l.text).contains(&key))
            .collect()
    }

    /// 所有行拼成一段（跨行短语匹配用）。
    pub fn joined_text(&self) -> String {
        self.lines().into_iter().map(|l| l.text).collect()
    }

    /// 拼接文本里是否包含关键词。
    pub fn joined_contains(&self, keyword: &str) -> bool {
        self.joined_contains_any(&[keyword])
    }

    /// 一批关键词共用一次分行、拼接和词典纠错。
    pub fn joined_contains_any(&self, keywords: &[&str]) -> bool {
        let text = normalize(&self.joined_text());
        keywords.iter().any(|k| {
            let key = normalize(k);
            !key.is_empty() && text.contains(&key)
        })
    }

    /// 取第一个整数（场次 / 组别 / 等级）。
    pub fn first_int(&self) -> Option<i64> {
        for w in &self.words {
            if let Some(v) = w.norm().first_int() {
                return Some(v);
            }
        }
        None
    }

    /// 在指定区域（归一化坐标）内找词。
    ///
    /// 用于「只看左上角组别」「只看右下角下一步按钮」这类定向读取。
    pub fn words_in(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<&OcrWord> {
        self.words
            .iter()
            .filter(|w| {
                w.x >= x0 && w.x <= x1 && w.y >= y0 && w.y <= y1
            })
            .collect()
    }

    /// 区域内的文本（按行拼）。
    pub fn text_in(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> String {
        self.words_in(x0, y0, x1, y1)
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join("")
    }

    /// 原始词 + 合并行（对应 C# `OcrRecognizer.MergedWords`）。
    ///
    /// # 为什么要单独一个入口
    ///
    /// 掉线弹窗的按钮词经常被 OCR 拆碎（「重」「试」两枚），`find_all` 只扫原始词，
    /// 查不到；而 `find_lines` 只扫合并行，会丢掉本来就是一个整词的单字按钮。
    /// C# 的 `MergedWords` 是**两者并集**（`result = Words` 再逐行 append），
    /// 所以弹窗判定里所有取词都走它，这里保持一致。
    ///
    /// 单行只有一个词时这里会得到一枚与原始词等价的副本 —— 与 C# 只 append
    /// `Count >= 2` 的行略有差异，但调用方都是 `Any`/`Max` 语义，重复项不影响结果。
    pub fn merged_words(&self) -> Vec<OcrWord> {
        let mut out = self.words.clone();
        for line in self.lines() {
            if line.text.chars().count() < 2 {
                continue;
            }
            out.push(OcrWord::new(line.text, line.x, line.y, line.w, line.h));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.1, 0.02)
    }

    #[test]
    fn lines_merge_same_row() {
        let r = OcrResult {
            words: vec![
                word("关键", 0.2, 0.5),
                word("比赛", 0.35, 0.5),
                word("下一行", 0.2, 0.7),
            ],
            ..Default::default()
        };
        let lines = r.lines();
        assert_eq!(lines.len(), 2, "同一 y 的两个词应并成一行");
        assert!(lines[0].text.contains("关键"));
        assert!(lines[0].text.contains("比赛"));
    }

    #[test]
    fn lines_sorted_left_to_right() {
        let r = OcrResult {
            words: vec![word("B", 0.6, 0.5), word("A", 0.2, 0.5)],
            ..Default::default()
        };
        let lines = r.lines();
        assert_eq!(lines[0].text, "AB", "同行词必须按 x 排序");
    }

    #[test]
    fn find_all_matches_normalized() {
        let r = OcrResult {
            words: vec![word("聯賽", 0.5, 0.5)],
            ..Default::default()
        };
        assert!(r.contains("联赛"), "繁体词必须能用简体查到");
        assert!(r.contains("聯賽"), "繁体查询也要命中");
    }

    #[test]
    fn find_lines_crosses_words() {
        // 「关键比赛」被拆成两个词，只有行匹配能查到
        let r = OcrResult {
            words: vec![word("关键", 0.2, 0.5), word("比赛", 0.35, 0.5)],
            ..Default::default()
        };
        assert!(!r.contains("关键比赛"), "单词匹配不该命中跨词短语");
        assert!(!r.find_lines("关键比赛").is_empty(), "行匹配必须命中");
    }

    #[test]
    fn joined_contains_works() {
        let r = OcrResult {
            words: vec![word("场次", 0.2, 0.3), word("3/10", 0.4, 0.3)],
            ..Default::default()
        };
        assert!(r.joined_contains("场次3/10"));
        assert!(r.joined_contains_any(&["取消", "場次３／１０"]));
    }

    #[test]
    fn first_int_extracted() {
        let r = OcrResult {
            words: vec![word("无数字", 0.2, 0.3), word("等级5", 0.4, 0.5)],
            ..Default::default()
        };
        assert_eq!(r.first_int(), Some(5));
    }

    #[test]
    fn words_in_region() {
        let r = OcrResult {
            words: vec![
                word("左上", 0.1, 0.1),
                word("中间", 0.5, 0.5),
                word("右下", 0.9, 0.9),
            ],
            ..Default::default()
        };
        let hit = r.words_in(0.0, 0.0, 0.3, 0.3);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].text, "左上");
    }

    #[test]
    fn empty_keyword_returns_nothing() {
        let r = OcrResult {
            words: vec![word("abc", 0.5, 0.5)],
            ..Default::default()
        };
        assert!(!r.joined_contains("！"));
        assert!(!r.contains_any(&["", "！"]));
        assert!(r.find_all("").is_empty(), "空关键词不能匹配所有词");
    }

    #[test]
    fn empty_result_is_safe() {
        let r = OcrResult::empty();
        assert!(r.is_empty());
        assert!(r.lines().is_empty());
        assert!(!r.contains("任何"));
        assert_eq!(r.first_int(), None);
    }

    #[test]
    fn contains_any_matches() {
        let r = OcrResult {
            words: vec![word("继续", 0.5, 0.5)],
            ..Default::default()
        };
        assert!(r.contains_any(&["下一步", "继续", "确认"]));
        assert!(!r.contains_any(&["取消", "返回"]));
    }
}
