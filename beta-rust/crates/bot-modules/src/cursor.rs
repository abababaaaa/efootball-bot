//! 游标移动：把「目标在第 N 项」翻译成方向键序列。
//!
//! ## 为什么需要单独一层
//!
//! 上一轮给 `ActionKind` 加了方向键，让引擎能真的按 ↑↓←→。
//! 但从「目标索引 = 2」到「按两次 Down」之间还差一步转换——
//! 而且这一步有几个必须处理的边界：
//!
//! 1. **当前位置未知**：不知道光标现在在哪，只能靠「先归位到顶部」再往下数；
//! 2. **归位要按几次**：不能无限按（会浪费时间），按够列表长度即可；
//! 3. **横排 vs 竖列**：国服难度是横排（左右移），国际服是竖列（上下移）；
//! 4. **移动是否到位**：靠 OCR 重新读取确认，不靠计数。
//!
//! ## 设计：移动序列 + 到位校验
//!
//! ```text
//!   AnchorFirst  —— 归位（按 N 次「上一项」）
//!        ↓
//!   StepToTarget —— 逐步移动（按 M 次「下一项」）
//!        ↓
//!   Confirm      —— 确认
//!        ↓
//!   Verify       —— 用 OCR 确认选中项是否正确
//! ```
//!
//! 到位校验这一步是**关键**：如果只靠计数，一旦某次按键被吞（手柄丢帧），
//! 后面全错。用 OCR 读出当前选中项再决定要不要继续移，才能自愈。

use bot_engine::decide::ActionKind;
use bot_vision::OcrResult;

/// 列表的方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// 竖列：用 ↑↓ 移动（国际服难度页）。
    Vertical,
    /// 横排：用 ←→ 移动（国服难度页）。
    Horizontal,
}

impl Axis {
    /// 向「上一项」移动的动作。
    pub fn prev(self) -> ActionKind {
        match self {
            Self::Vertical => ActionKind::Up,
            Self::Horizontal => ActionKind::Left,
        }
    }

    /// 向「下一项」移动的动作。
    pub fn next(self) -> ActionKind {
        match self {
            Self::Vertical => ActionKind::Down,
            Self::Horizontal => ActionKind::Right,
        }
    }
}

/// 移动器：负责把光标移到目标项。
#[derive(Debug, Clone)]
pub struct CursorMover {
    axis: Axis,
    /// 列表总项数（用于确定归位需要按几次）。
    item_count: usize,
    /// 目标索引（0-based）。
    target: usize,
    /// 当前阶段。
    stage: Stage,
    /// 已按的归位次数。
    anchored: usize,
    /// 已按的步进次数。
    stepped: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// 还没开始。
    Idle,
    /// 正在归位到第一项。
    Anchoring,
    /// 正在步进到目标项。
    Stepping,
    /// 已到位，可以确认。
    Ready,
    /// 校验失败且重试次数用尽。
    Failed,
}

/// 单个动作的产出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveStep {
    /// 发一个方向键。
    Press(ActionKind),
    /// 已到位，可以确认。
    Ready,
    /// 移动失败（重试超限）。
    Failed(String),
}

impl CursorMover {
    /// 构造：`axis` 方向，`item_count` 列表项数，`target` 目标索引（0-based）。
    pub fn new(axis: Axis, item_count: usize, target: usize) -> Self {
        Self {
            axis,
            item_count: item_count.max(1),
            target: target.min(item_count.saturating_sub(1)),
            stage: Stage::Idle,
            anchored: 0,
            stepped: 0,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// 目标已经是第一项 → 不用移动，直接可确认。
    pub fn needs_no_move(&self) -> bool {
        self.target == 0
    }

    /// 跑一步。
    ///
    /// `current` = 从 OCR 读出的**当前选中项索引**（读不到传 `None`）。
    ///
    /// 为什么每次都要传当前位置：按键可能被吞，计数会漂。
    /// 用 OCR 的实际值校正，才能自愈。
    pub fn step(&mut self, current: Option<usize>) -> MoveStep {
        match self.stage {
            Stage::Idle => {
                self.stage = Stage::Anchoring;
                // 如果 OCR 已经确认在第一项，直接跳到步进（不必先按一次）
                if current == Some(0) {
                    if self.target == 0 {
                        self.stage = Stage::Ready;
                        return MoveStep::Ready;
                    }
                    self.stage = Stage::Stepping;
                    return MoveStep::Press(self.axis.next());
                }
                MoveStep::Press(self.axis.prev())
            }

            Stage::Anchoring => {
                // 归位：按够 item_count 次就一定到顶了
                self.anchored += 1;
                if self.anchored >= self.item_count {
                    self.stage = Stage::Stepping;
                    if self.target == 0 {
                        self.stage = Stage::Ready;
                        return MoveStep::Ready;
                    }
                    return MoveStep::Press(self.axis.next());
                }
                // 如果 OCR 能确认已经在第一项，可以提前结束归位
                if current == Some(0) {
                    self.stage = Stage::Stepping;
                    if self.target == 0 {
                        self.stage = Stage::Ready;
                        return MoveStep::Ready;
                    }
                    return MoveStep::Press(self.axis.next());
                }
                MoveStep::Press(self.axis.prev())
            }

            Stage::Stepping => {
                // 如果能读到当前位置，优先用它校正
                if let Some(cur) = current {
                    if cur == self.target {
                        self.stage = Stage::Ready;
                        return MoveStep::Ready;
                    }
                    if cur < self.target {
                        self.stepped += 1;
                        return MoveStep::Press(self.axis.next());
                    }
                    // 走过头了：回退
                    self.stepped += 1;
                    return MoveStep::Press(self.axis.prev());
                }

                // 读不到位置：靠计数
                self.stepped += 1;
                if self.stepped >= self.target {
                    self.stage = Stage::Ready;
                    return MoveStep::Ready;
                }
                // 上限保护：步进次数不该超过列表长度
                if self.stepped > self.item_count * 2 {
                    self.stage = Stage::Failed;
                    return MoveStep::Failed(format!(
                        "移动 {} 次仍未到位（目标 {}，列表 {} 项）",
                        self.stepped, self.target, self.item_count
                    ));
                }
                MoveStep::Press(self.axis.next())
            }

            Stage::Ready => MoveStep::Ready,

            Stage::Failed => MoveStep::Failed("移动已失败".into()),
        }
    }

    pub fn reset(&mut self) {
        self.stage = Stage::Idle;
        self.anchored = 0;
        self.stepped = 0;
    }
}

/// 从 OCR 里找出「当前选中项」的索引。
///
/// ## 怎么判断「选中」
///
/// 游戏用两种方式标记选中：
/// 1. **高亮框**（光标停在项上，项会有边框/底色变化）—— 纯图形，读不到；
/// 2. **选中标记**（勾选、箭头、`>` 等符号）—— 能读到。
///
/// 所以这个函数只能处理第 2 种。第 1 种需要像素探针（见 `probe_selected`）。
///
/// `items` 是各项的文字（按顺序），返回命中的索引。
pub fn find_selected_by_marker(ocr: &OcrResult, items: &[&str]) -> Option<usize> {
    // 常见选中标记
    const MARKERS: [&str; 4] = [">", "▶", "●", "✔"];

    // 找所有标记的位置
    let markers: Vec<(f64, f64)> = ocr
        .words
        .iter()
        .filter(|w| {
            let t = w.text.trim();
            MARKERS.iter().any(|m| t == *m || t.contains(m))
        })
        .map(|w| (w.x, w.y))
        .collect();

    if markers.is_empty() {
        return None;
    }

    // 对每个项，看是否有标记在它附近（同行、稍左或稍右）
    for (i, item) in items.iter().enumerate() {
        let key = bot_vision::OcrText::new(*item);
        for w in &ocr.words {
            if !w.norm().contains(key.norm()) {
                continue;
            }
            // 标记与该项的 y 差 < 0.03（同一行）
            if markers.iter().any(|(_, my)| (w.y - my).abs() < 0.03) {
                return Some(i);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::OcrWord;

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

    #[test]
    fn first_item_needs_no_move() {
        let m = CursorMover::new(Axis::Vertical, 6, 0);
        assert!(m.needs_no_move());
    }

    #[test]
    fn anchor_then_step_to_target() {
        // 竖列 6 项，目标索引 2
        let mut m = CursorMover::new(Axis::Vertical, 6, 2);
        let mut ups = 0;
        let mut downs = 0;
        for _ in 0..30 {
            match m.step(None) {
                MoveStep::Press(a) if a == ActionKind::Up => ups += 1,
                MoveStep::Press(a) if a == ActionKind::Down => downs += 1,
                MoveStep::Ready => break,
                MoveStep::Failed(e) => panic!("不该失败：{e}"),
                _ => {}
            }
        }
        assert_eq!(m.stage(), Stage::Ready, "应到达 Ready");
        assert_eq!(ups, 6, "归位应按 6 次 Up（列表长度）");
        assert_eq!(downs, 2, "步进应按 2 次 Down（目标索引）");
    }

    #[test]
    fn horizontal_uses_left_right() {
        let mut m = CursorMover::new(Axis::Horizontal, 5, 3);
        let mut rights = 0;
        let mut lefts = 0;
        for _ in 0..30 {
            match m.step(None) {
                MoveStep::Press(a) if a == ActionKind::Right => rights += 1,
                MoveStep::Press(a) if a == ActionKind::Left => lefts += 1,
                MoveStep::Ready => break,
                _ => {}
            }
        }
        assert_eq!(m.stage(), Stage::Ready);
        assert_eq!(lefts, 5, "横排归位用 Left");
        assert_eq!(rights, 3, "横排步进用 Right");
    }

    #[test]
    fn ocr_position_can_shorten_anchoring() {
        // 第一次读 OCR 说在顶部 → 归位可跳过；之后读到目标位 → 到位
        let mut m = CursorMover::new(Axis::Vertical, 6, 1);
        let mut steps = 0;
        let mut presses = 0;

        // 第 1 步：OCR 说在 0 → 应直接开始步进（Press Down）
        match m.step(Some(0)) {
            MoveStep::Press(ActionKind::Down) => presses += 1,
            other => panic!("期望直接 Down，得到 {other:?}"),
        }
        steps += 1;

        // 第 2 步：OCR 说已经在 1 → 应 Ready
        match m.step(Some(1)) {
            MoveStep::Ready => {}
            other => panic!("期望 Ready，得到 {other:?}"),
        }
        steps += 1;

        assert_eq!(presses, 1, "全程只按一次 Down");
        assert!(steps <= 3, "应很快完成，实际 {steps} 步");
    }

    #[test]
    fn overshoot_corrects_backwards() {
        // 目标 2，但 OCR 说当前在 4 → 应该回退（按 Up）
        let mut m = CursorMover::new(Axis::Vertical, 6, 2);
        // 先归位
        for _ in 0..10 {
            if matches!(m.step(None), MoveStep::Press(a) if a == ActionKind::Down) {
                break;
            }
        }
        // 现在谎报在 4（走过头）
        let r = m.step(Some(4));
        assert_eq!(r, MoveStep::Press(ActionKind::Up), "走过头应回退");
    }

    #[test]
    fn infinite_loop_guard() {
        // 永远读不到位置且目标很远：不能无限循环
        let mut m = CursorMover::new(Axis::Vertical, 3, 2);
        let mut presses = 0;
        for _ in 0..100 {
            match m.step(None) {
                MoveStep::Press(_) => presses += 1,
                MoveStep::Ready => break,
                MoveStep::Failed(_) => break,
            }
        }
        assert!(presses < 20, "应有上限保护，实际按了 {presses} 次");
    }

    #[test]
    fn reset_returns_to_idle() {
        let mut m = CursorMover::new(Axis::Vertical, 6, 2);
        let _ = m.step(None);
        m.reset();
        assert_eq!(m.stage(), Stage::Idle);
    }

    #[test]
    fn finds_selected_by_arrow_marker() {
        // 国际服难度页：光标用 ">" 标记（实测 wk_difficulty_list 有 [0.464,0.220] >）
        let o = ocr_layout(&[
            ("新手", 0.082, 0.218),
            (">", 0.464, 0.220),
            ("业余", 0.089, 0.329),
            ("标准", 0.088, 0.439),
        ]);
        let idx = find_selected_by_marker(&o, &["新手", "业余", "标准"]);
        assert_eq!(idx, Some(0), "「>」在「新手」那行，应识别为第 0 项");
    }

    #[test]
    fn no_marker_returns_none() {
        let o = ocr_layout(&[("新手", 0.082, 0.218), ("业余", 0.089, 0.329)]);
        assert_eq!(find_selected_by_marker(&o, &["新手", "业余"]), None);
    }

    #[test]
    fn axis_actions_are_correct() {
        assert_eq!(Axis::Vertical.prev(), ActionKind::Up);
        assert_eq!(Axis::Vertical.next(), ActionKind::Down);
        assert_eq!(Axis::Horizontal.prev(), ActionKind::Left);
        assert_eq!(Axis::Horizontal.next(), ActionKind::Right);
    }
}
