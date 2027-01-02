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
        if key.is_empty() {
            return Vec::new();
        }
        self.words.iter()
            .filter(|w| normalize(&w.text).contains(&key))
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
        let lines = self.lines();
        // 预分配容量，避免 `push` 触发多次扩容（合并行数量通常与词数量级相当）。
        let mut out = Vec::with_capacity(self.words.len() + lines.len());
        out.extend(self.words.iter().cloned());
        for line in lines {
            if line.text.chars().count() < 2 {
                continue;
            }
            out.push(OcrWord::new(line.text, line.x, line.y, line.w, line.h));
        }
        out
    }

    /// 构建只读单帧索引。
    ///
    /// 一帧的 OCR 结果在同一帧内通常会被反复查询（菜单判定、弹窗判定、取词……），
    /// 每次都重新分行、拼接、归一化会浪费大量 CPU。`OcrIndex` 在构造时一次性完成：
    /// 分行（`lines`）、拼接（`joined`）、拼接归一化（`joined_norm`）、每词/每行归一化缓存，
    /// 之后任意多次 `contains` / `contains_any` / `joined_contains` / `find_lines` /
    /// `merged_words` 都零重复排序、零重复词典调用。
    ///
    /// 索引借用 `&self`，索引存活期间 `words` 不可变（借用检查器兜底），因此不存在
    /// 「外部改掉 `words` 后缓存变脏」的脏读风险；这正是刻意不把缓存放进 `OcrResult`
    /// 内部的原因——`words` 是公开可变字段，任何内嵌缓存都可能被悄悄改脏。
    pub fn index(&self) -> OcrIndex<'_> {
        OcrIndex::new(self)
    }
}

/// 一帧 OCR 结果的只读索引：一次构建、反复查询，避免每帧重复分行/拼接/归一化。
///
/// 参见 [`OcrResult::index`]。构造时预计算 `lines`、`joined`、`joined_norm`，
/// 以及每词、每行的归一化文本缓存；所有查询方法返回结果与 [`OcrResult`] 上同名
/// 方法**逐字节一致**。
pub struct OcrIndex<'a> {
    words: &'a [OcrWord],
    /// 每词归一化文本（与 `words` 一一对应）。
    word_norms: Vec<String>,
    /// 一次分行结果。
    lines: Vec<OcrLine>,
    /// 每行归一化文本（与 `lines` 一一对应）。
    line_norms: Vec<String>,
    /// 一次拼接结果（所有行文本按序相接）。
    joined: String,
    /// 一次归一化拼接结果。
    joined_norm: String,
}

impl<'a> OcrIndex<'a> {
    /// 由 [`OcrResult`] 构造索引：一次性完成分行、拼接与所有归一化。
    pub fn new(result: &'a OcrResult) -> Self {
        let lines = result.lines();
        let joined: String = lines.iter().map(|l| l.text.as_str()).collect();
        let joined_norm = normalize(&joined);
        let line_norms: Vec<String> = lines.iter().map(|l| normalize(&l.text)).collect();
        let word_norms: Vec<String> = result.words.iter().map(|w| normalize(&w.text)).collect();
        Self {
            words: &result.words,
            word_norms,
            lines,
            line_norms,
            joined,
            joined_norm,
        }
    }

    /// 预计算的分行结果（等价于 [`OcrResult::lines`] 的返回值，零拷贝只读）。
    pub fn lines(&self) -> &[OcrLine] {
        &self.lines
    }

    /// 预计算的全部行拼接文本。
    pub fn joined(&self) -> &str {
        &self.joined
    }

    /// 预计算的归一化拼接文本。
    pub fn joined_norm(&self) -> &str {
        &self.joined_norm
    }

    /// 与 [`OcrResult::contains`] 语义一致。
    pub fn contains(&self, keyword: &str) -> bool {
        let key = normalize(keyword);
        !key.is_empty() && self.word_norms.iter().any(|n| n.contains(&key))
    }

    /// 与 [`OcrResult::contains_any`] 语义一致。
    pub fn contains_any(&self, keywords: &[&str]) -> bool {
        let keys: Vec<String> = keywords
            .iter()
            .map(|k| normalize(k))
            .filter(|k| !k.is_empty())
            .collect();
        !keys.is_empty() && self.word_norms.iter().any(|n| keys.iter().any(|key| n.contains(key)))
    }

    /// 与 [`OcrResult::joined_contains`] 语义一致。
    pub fn joined_contains(&self, keyword: &str) -> bool {
        self.joined_contains_any(&[keyword])
    }

    /// 与 [`OcrResult::joined_contains_any`] 语义一致。
    pub fn joined_contains_any(&self, keywords: &[&str]) -> bool {
        keywords.iter().any(|k| {
            let key = normalize(k);
            !key.is_empty() && self.joined_norm.contains(&key)
        })
    }

    /// 与 [`OcrResult::find_lines`] 语义一致（返回拥有所有权的行）。
    pub fn find_lines(&self, keyword: &str) -> Vec<OcrLine> {
        let key = normalize(keyword);
        if key.is_empty() {
            return Vec::new();
        }
        self.lines
            .iter()
            .zip(self.line_norms.iter())
            .filter(|(_, norm)| norm.contains(&key))
            .map(|(line, _)| line.clone())
            .collect()
    }

    /// 与 [`OcrResult::merged_words`] 语义一致。
    pub fn merged_words(&self) -> Vec<OcrWord> {
        let mut out = Vec::with_capacity(self.words.len() + self.lines.len());
        out.extend(self.words.iter().cloned());
        for line in &self.lines {
            if line.text.chars().count() < 2 {
                continue;
            }
            out.push(OcrWord::new(line.text.clone(), line.x, line.y, line.w, line.h));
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

    #[test]
    fn index_matches_result_on_mixed_input() {
        // 覆盖繁简、全角标点、英文大小写、跨词合并、单字词、空关键词的混合样本。
        let r = OcrResult {
            words: vec![
                word("聯賽", 0.2, 0.3),    // 繁体词
                word("３／１０", 0.4, 0.3), // 全角数字/斜杠
                word("Next", 0.6, 0.3),    // 英文（大小写）
                word("关键", 0.2, 0.6),    // 跨词短语前半
                word("比赛", 0.35, 0.6),   // 跨词短语后半
                word("重", 0.2, 0.8),      // 单字（merged_words 不并成行）
            ],
            ..Default::default()
        };
        let idx = r.index();

        // contains / contains_any
        for kw in ["联赛", "聯賽", "３／１０", "3/10", "next", "NEXT", "比赛", "找不到", ""] {
            assert_eq!(idx.contains(kw), r.contains(kw), "contains({kw:?})");
        }
        assert_eq!(
            idx.contains_any(&["联赛", "next", "关键比赛", "找不到"]),
            r.contains_any(&["联赛", "next", "关键比赛", "找不到"])
        );
        assert_eq!(
            idx.contains_any(&["", "！", "不存在"]),
            r.contains_any(&["", "！", "不存在"])
        );

        // joined_contains / joined_contains_any（跨行/跨词短语）
        for kw in ["联赛", "关键比赛", "场次3/10", "next", "联赛３／１０", "找不到", ""] {
            assert_eq!(
                idx.joined_contains(kw),
                r.joined_contains(kw),
                "joined_contains({kw:?})"
            );
        }
        assert_eq!(
            idx.joined_contains_any(&["关键比赛", "next", "找不到"]),
            r.joined_contains_any(&["关键比赛", "next", "找不到"])
        );

        // find_lines
        for kw in ["联赛", "关键比赛", "next", "比赛", "", "不存在"] {
            assert_eq!(idx.find_lines(kw), r.find_lines(kw), "find_lines({kw:?})");
        }

        // merged_words
        assert_eq!(idx.merged_words(), r.merged_words());

        // 预计算结果与一次性方法逐字节一致
        assert_eq!(idx.lines(), &r.lines()[..]);
        assert_eq!(idx.joined(), r.joined_text().as_str());
        assert_eq!(idx.joined_norm(), crate::ocr::normalize(idx.joined()).as_str());
    }

    #[test]
    fn index_empty_result_matches() {
        let r = OcrResult::empty();
        let idx = r.index();
        assert!(idx.lines().is_empty());
        assert_eq!(idx.joined(), "");
        assert_eq!(idx.joined_norm(), "");
        assert!(!idx.contains("任何"));
        assert!(!idx.contains_any(&["任何", ""]));
        assert!(!idx.joined_contains("任何"));
        assert!(!idx.joined_contains_any(&["任何", ""]));
        assert!(idx.find_lines("任何").is_empty());
        assert!(idx.merged_words().is_empty());
    }
}
