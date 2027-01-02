//! 我的联赛子流程：道具购买。对应 C# `MyLeagueBrain.cs` 的道具部分。
//!
//! ## 配方（用户 2026-10-10 提供，C# 注释记录）
//!
//! 「我的联赛物品」页是**固定行序**，所以导航不靠 OCR 找，靠**固定行号**：
//!
//! ```text
//!   第 1~3 行 = 状态加成（普通+ / 好+ / 杰出）
//!   第 4~6 行 = 经验值加成（2x / 3x / 4x）
//!   第 13 行  = 主教练强化
//! ```
//!
//! 导航方式：**顶部锚定后下移**到目标行。OCR 只用来做「使用中」预检
//! （已购买的会显示「使用中」，不用再买）。
//!
//! ## 为什么用固定行号而不是 OCR 找文字
//!
//! 因为 OCR 会读错。而行的**相对位置**是稳定的——只要锚定到列表顶部，
//! 往下数固定行数就一定是对的。这也让逻辑可以完全单测（不需要真帧）。

use bot_engine::decide::ActionKind;

/// 道具类别（与游戏内「我的联赛物品」页一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// 状态加成。
    ConditionBoost,
    /// 经验值加成。
    ExpBoost,
    /// 主教练强化。
    CoachBoost,
}

/// 一个具体的目标道具（类别 + 档位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemTarget {
    pub kind: ItemKind,
    /// 档位文字：`普通+` / `好+` / `杰出` / `2x` / `3x` / `4x`。
    pub level: String,
}

impl ItemTarget {
    pub fn new(kind: ItemKind, level: impl Into<String>) -> Self {
        Self {
            kind,
            level: level.into(),
        }
    }

    /// 这个道具在物品页的**固定行号**（1-based，用户 2026-10-10 提供）。
    ///
    /// 返回 `None` 表示档位写错了（配置里的值与游戏内文案不符）。
    pub fn expected_row(&self) -> Option<u32> {
        match self.kind {
            ItemKind::ConditionBoost => match self.level.as_str() {
                "普通+" => Some(1),
                "好+" => Some(2),
                "杰出" => Some(3),
                _ => None,
            },
            ItemKind::ExpBoost => match self.level.as_str() {
                "2x" | "2X" => Some(4),
                "3x" | "3X" => Some(5),
                "4x" | "4X" => Some(6),
                _ => None,
            },
            ItemKind::CoachBoost => {
                // 主教练强化固定第 13 行（不分档位）
                Some(13)
            }
        }
    }
}

/// 从列表顶部移到目标行需要按几次「下」。
///
/// 锚定到第 1 行后，到第 N 行需要 N-1 次下移。
pub fn downs_from_top(target_row: u32) -> u32 {
    target_row.saturating_sub(1)
}

/// 道具购买阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemPhase {
    /// 未开始。
    Idle,
    /// 正在归位到列表顶部。
    AnchorTop,
    /// 正在下移到目标行。
    MoveToRow,
    /// 已到目标行，正在确认购买。
    Confirm,
    /// 购买完成。
    Done,
}

/// 道具购买流程。
pub struct ItemBuyer {
    targets: Vec<ItemTarget>,
    /// 当前处理第几个目标。
    idx: usize,
    /// 当前阶段。
    phase: ItemPhase,
    /// 还需要按几次下移。
    downs_left: u32,
    /// 已购买数量。
    bought: u32,
    /// 跳过的（已在使用中）。
    skipped: u32,
    /// 错误的目标（档位写错）。
    invalid: Vec<String>,
}

impl ItemBuyer {
    /// 从配置构造：要买哪几种道具。
    pub fn new(targets: Vec<ItemTarget>) -> Self {
        let mut invalid = Vec::new();
        for t in &targets {
            if t.expected_row().is_none() {
                invalid.push(format!("{:?}/{}", t.kind, t.level));
            }
        }
        Self {
            targets,
            idx: 0,
            phase: ItemPhase::Idle,
            downs_left: 0,
            bought: 0,
            skipped: 0,
            invalid,
        }
    }

    pub fn phase(&self) -> ItemPhase {
        self.phase
    }

    pub fn bought(&self) -> u32 {
        self.bought
    }

    pub fn skipped(&self) -> u32 {
        self.skipped
    }

    pub fn invalid_targets(&self) -> &[String] {
        &self.invalid
    }

    pub fn is_done(&self) -> bool {
        self.phase == ItemPhase::Done
    }

    /// 跑一步。
    ///
    /// `in_use` = 当前行是否已显示「使用中」（已购买）。
    pub fn step(&mut self, in_use: bool) -> ItemStep {
        // 档位写错的目标直接跳过（记录在 invalid 里）
        while self
            .targets
            .get(self.idx)
            .map(|t| t.expected_row().is_none())
            .unwrap_or(false)
        {
            self.idx += 1;
            self.skipped += 1;
        }

        let Some(target) = self.targets.get(self.idx).cloned() else {
            self.phase = ItemPhase::Done;
            return ItemStep::Done(format!(
                "道具处理完成：买 {} 个，跳过 {} 个",
                self.bought, self.skipped
            ));
        };

        match self.phase {
            ItemPhase::Idle => {
                // 先归位到列表顶部（按上若干次，够用就行）
                self.phase = ItemPhase::AnchorTop;
                ItemStep::Up(20)
            }

            ItemPhase::AnchorTop => {
                // 已到顶部：算下移次数
                let row = target.expected_row().unwrap_or(1);
                self.downs_left = downs_from_top(row);
                self.phase = ItemPhase::MoveToRow;
                if self.downs_left == 0 {
                    self.phase = ItemPhase::Confirm;
                    ItemStep::Confirm
                } else {
                    ItemStep::Down(1)
                }
            }

            ItemPhase::MoveToRow => {
                if in_use {
                    // 已在用：不重复买
                    self.skipped += 1;
                    self.idx += 1;
                    self.phase = ItemPhase::Idle;
                    return ItemStep::Next;
                }
                if self.downs_left > 0 {
                    self.downs_left -= 1;
                }
                if self.downs_left == 0 {
                    self.phase = ItemPhase::Confirm;
                    ItemStep::Confirm
                } else {
                    ItemStep::Down(1)
                }
            }

            ItemPhase::Confirm => {
                self.bought += 1;
                self.idx += 1;
                self.phase = ItemPhase::Idle;
                ItemStep::Next
            }

            ItemPhase::Done => ItemStep::Done("已完成".into()),
        }
    }

    pub fn reset(&mut self) {
        self.idx = 0;
        self.phase = ItemPhase::Idle;
        self.downs_left = 0;
        self.bought = 0;
        self.skipped = 0;
    }
}

/// 一步的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStep {
    /// 向上 N 次（归位）。
    Up(u32),
    /// 向下 N 次。
    Down(u32),
    /// 确认购买。
    Confirm,
    /// 处理下一个目标。
    Next,
    /// 全部完成。
    Done(String),
}

impl ItemStep {
    /// 转成引擎动作（给上层用）。
    ///
    /// `Up` / `Down` 曾经都映射成 `ActionKind::Next`（= RT）—— 那是错的：
    /// 固定行号方案里「往上归位 / 往下走」必须真的是十字键，按 RT 在物品页
    /// 只会被当成「下一步」翻页。此处按方向分别映射。
    pub fn to_action(&self) -> ActionKind {
        match self {
            Self::Up(_) => ActionKind::Up,
            Self::Down(_) => ActionKind::Down,
            Self::Confirm | Self::Next => ActionKind::Confirm,
            Self::Done(_) => ActionKind::None,
        }
    }
}

// ===========================================================================
// 逐行扫描（正式版 `MyLeagueBrain.cs` 的道具部分）
// ===========================================================================
//
// 上面那套固定行号方案是本仓库早期的自创实现：它假设物品页行序永远固定。
// 正式版不这么做 —— 它**逐行读 OCR**、用像素判焦点行、用「出现更大档位就回退」
// 的规律做二分式扫描。原因写在 `MyLeagueScenario.Buying` 的注释里：
// 列表可能很长（`MaxItemScan = 40`），而且购买的档位会随配置变，写死行号
// 一旦游戏调整顺序就整条链失效，且**失效时表现为「一直原地按 A」**。
//
// 下面这一组函数逐条照抄正式版，供 `myleague.rs` 的购买状态机使用。

/// 一帧像素（BGRA + 宽高）。与 `weekly_brain::Frame` 同形。
pub type Frame<'a> = Option<(&'a [u8], u32, u32)>;

/// 物品列表里的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct MlItemRow {
    /// 行在该次扫描里的序号（0-based）。
    pub index: usize,
    /// 行文字（OCR 合并后的整行）。
    pub text: String,
    /// 行中心 Y（归一化 0~1）。
    pub center_y: f64,
    /// 这一行（或紧邻的同一条目）是否带「使用中」标记。
    pub in_use: bool,
}

/// 物品页里「列表区」的 Y 范围：排除标题、顶部积分栏、底部按键提示。
pub const ITEM_LIST_TOP_Y: f64 = 0.22;
pub const ITEM_LIST_BOTTOM_Y: f64 = 0.90;
/// 焦点探针只取这一段（`DetectFocusedItemText` 用 0.20~0.88，比列表区略宽）。
const FOCUS_TOP_Y: f64 = 0.20;
const FOCUS_BOTTOM_Y: f64 = 0.88;
/// 白底判据：区域均值 ≥ 150 算白底（实机深灰 ≤56、白底 ≥239）。
const WHITE_FLOOR: f64 = 150.0;
/// 白底组必须比深灰组亮出这么多，否则认为焦点读不准。
const WHITE_GAP: f64 = 45.0;
/// 扫描上限：列表可能很长，但没必要走到底（正式版 `MaxItemScan = 40`）。
pub const MAX_ITEM_SCAN: u32 = 40;
/// 连续多少轮「列表文字完全不变」就认为到底了（正式版 `StallToBottom = 3`）。
pub const STALL_TO_BOTTOM: u32 = 3;

/// 这一屏是不是「我的联赛物品」面板。
pub fn shows_items_panel(ocr: &bot_vision::OcrResult) -> bool {
    ocr.joined_contains("使用的物品")
}

/// 这一屏右侧面板是不是「挑战」（默认状态，需要右拨切换）。
pub fn shows_challenge_panel(ocr: &bot_vision::OcrResult) -> bool {
    ocr.joined_contains("挑战")
}

/// 是不是「积分不足」提示弹窗。
pub fn is_insufficient_points_dialog(ocr: &bot_vision::OcrResult) -> bool {
    ocr.joined_contains_any(&["积分不足", "insufficient"])
}

/// 从一行文字里读「Nx」档位数字（`2x` / `3x` / `4x`）。
///
/// 正式版先做 `×`→`x`、`X`→`x` 归一，再用正则抓数字；这里等价实现：
/// 找 `x` 前一位数字，或 `x` 后一位数字。
pub fn level_digit(text: &str) -> Option<u32> {
    let norm: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '×' | '✕' | '╳' | 'X' | 'Ｘ' | 'ｘ' | '倍' => 'x',
            '０'..='９' => char::from_u32(c as u32 - 0xfee0).unwrap(),
            other => other,
        })
        .collect();
    let chars: Vec<char> = norm.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c != 'x' {
            continue;
        }
        if i > 0 {
            if let Some(d) = chars[i - 1].to_digit(10) {
                if i >= 2 && chars[i - 2].is_ascii_digit() {
                    continue;
                }
                return Some(d);
            }
        }
        if let Some(next) = chars.get(i + 1) {
            if let Some(d) = next.to_digit(10) {
                if !chars.get(i + 2).is_some_and(char::is_ascii_digit) {
                    return Some(d);
                }
            }
        }
    }
    None
}

/// 配置里的经验档位 → 数字（`"3x"` → 3、`"4x"` → 4、其它按 2 处理）。
///
/// 正式版原样：「其它按 2 处理」是为了让一个写错的配置至少还能买到 2x，
/// 而不是把整条购买链卡死。
pub fn exp_digit(level: &str) -> u32 {
    match level.trim() {
        "3x" | "3X" | "3×" => 3,
        "4x" | "4X" | "4×" => 4,
        _ => 2,
    }
}

/// 状态档位去掉尾部 `+`（`"好+"` → `"好"`）。
pub fn cond_word(level: &str) -> &str {
    level.trim().trim_end_matches('+')
}

/// 状态档位强弱排序：`杰出` 2 > `好` 1 > 其它 0。
pub fn cond_rank(word: &str) -> u32 {
    if word.contains("杰出") {
        2
    } else if word.contains("好") {
        1
    } else {
        0
    }
}

/// 把 OCR 词表合成物品行（按 Y 升序），并标出「使用中」。
///
/// 「使用中」可能是同一行的独立词，所以判据是「同一条目」：
/// 不向邻行传播，独立标记在 find_item_row 中按距离归属。
pub fn scan_item_rows(ocr: &bot_vision::OcrResult) -> Vec<MlItemRow> {
    let mut lines: Vec<_> = ocr
        .lines()
        .into_iter()
        .filter(|l| l.y > ITEM_LIST_TOP_Y && l.y < ITEM_LIST_BOTTOM_Y)
        .collect();
    lines.sort_by(|a, b| {
        a.y
            .total_cmp(&b.y)
    });
    lines
        .into_iter()
        .enumerate()
        .map(|(index, l)| {
            let own = l.text.contains("使用中");
            MlItemRow {
                index,
                text: l.text,
                center_y: l.y,
                in_use: own,
            }
        })
        .collect()
}

/// 在物品列表里找目标道具所在的行（正式版 `FindItemRow`）。
///
/// 命中优先级（逐条照抄，顺序就是语义）：
/// - 经验加成：①同类「使用中」且档位 ≥ 目标（高档满足低档）②同档位非使用中
///   ③同类别非使用中。
/// - 教练强化：①含「教练」且使用中 ②含「教练」非使用中。
/// - 状态加成：①含「状态」使用中且强度 ≥ 目标 ②含「状态」非使用中且含目标档位词
///   ③含「状态」非使用中。
pub fn find_item_row(
    ocr: &bot_vision::OcrResult,
    target: &ItemTarget,
) -> Option<MlItemRow> {
    let rows = scan_item_rows(ocr);
    if rows.is_empty() {
        return None;
    }
    // 延迟初始化：每个分支只赋值一次，避免「先给 None 再覆盖」的无用写入。
    let hit: Option<usize>;
    match target.kind {
        ItemKind::ExpBoost => {
            let want = exp_digit(&target.level);
            hit = rows
                .iter()
                .position(|r| r.text.contains("经验值") && r.in_use && exp_multiplier(&r.text).is_some_and(|d| d >= want))
                .or_else(|| {
                    rows.iter().position(|r| {
                        r.text.contains("经验值")
                            && !r.in_use
                            && level_digit(&r.text) == Some(want)
                    })
                })
                .or_else(|| rows.iter().position(|r| r.text.contains("经验值") && !r.in_use));
        }
        ItemKind::CoachBoost => {
            hit = rows
                .iter()
                .position(|r| r.text.contains("教练") && r.in_use)
                .or_else(|| rows.iter().position(|r| r.text.contains("教练")));
        }
        ItemKind::ConditionBoost => {
            let want = cond_rank(cond_word(&target.level));
            let word = cond_word(&target.level);
            hit = rows
                .iter()
                .position(|r| {
                    r.text.contains("状态")
                        && r.in_use
                        && cond_rank(&r.text) >= want
                })
                .or_else(|| {
                    rows.iter().position(|r| {
                        r.text.contains("状态") && !r.in_use && r.text.contains(word)
                    })
                })
                .or_else(|| rows.iter().position(|r| r.text.contains("状态") && !r.in_use));
        }
    }
    let idx = hit?;
    let center_y = rows[idx].center_y;
    // 只有独立的「使用中」可以归到最近的唯一物品行，不能借用相邻 3x 的状态。
    let in_use = rows[idx].in_use || rows.iter().any(|marker| {
        let gap = (marker.center_y - center_y).abs();
        marker.text.trim() == "使用中" && gap < 0.05 && rows.iter().all(|other| {
            other.index == idx || other.text.trim() == "使用中"
                || (other.center_y - marker.center_y).abs() > gap + 0.002
        })
    });
    Some(MlItemRow {
        in_use,
        ..rows[idx].clone()
    })
}

/// 区域亮度均值（2px 步进）。
fn region_avg(bgra: &[u8], w: u32, h: u32, x0: f64, x1: f64, y0: f64, y1: f64) -> f64 {
    let (xs, xe) = ((w as f64 * x0) as u32, (w as f64 * x1) as u32);
    let (ys, ye) = ((h as f64 * y0) as u32, (h as f64 * y1) as u32);
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut y = ys;
    while y < ye.min(h) {
        let mut x = xs;
        while x < xe.min(w) {
            let i = ((y * w + x) * 4) as usize;
            if i + 2 < bgra.len() {
                sum += (bgra[i] as u64 + bgra[i + 1] as u64 + bgra[i + 2] as u64) / 3;
                n += 1;
            }
            x += 2;
        }
        y += 2;
    }
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64
    }
}

/// 一行的背景亮度中位数（整行横向扫，2px 步进的小块均值取中位）。
///
/// 为什么是**整行**而不是「难度词右侧窄带」：正式版注释写明旧版只采右侧窄带
/// `x 0.86~0.94` 落在卡片外的黑区或边缘上，实机 14 格扫描全 miss。
fn row_median(bgra: &[u8], w: u32, h: u32, cy: f64, line_h: f64) -> f64 {
    let mut vals: Vec<f64> = Vec::new();
    let mut yy = cy - line_h * 0.5;
    while yy <= cy + line_h * 0.5 {
        let mut xx = 0.10;
        while xx <= 0.90 {
            vals.push(region_avg(bgra, w, h, xx, xx + 0.005, yy, yy + 0.004));
            xx += 0.006;
        }
        yy += 0.004;
    }
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    vals[vals.len() / 2]
}

/// 焦点行文字（正式版 `DetectFocusedItemText`）。
///
/// 判据是**组判据**而不是「第一名比第二名亮 ≥45」：一张焦点卡会被 OCR 拆成
/// 标题行 + 副标题行，两行落在同一条白底上（实机 med 都是 255），
/// 旧的「第一名 vs 第二名」在 255-255=0 时会把焦点判成读不准
/// —— 这正是 2026-11-23「14 格扫描全 miss」的根因。
pub fn detect_focused_item_text(
    frame: Frame<'_>,
    ocr: &bot_vision::OcrResult,
) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let mut lines: Vec<_> = ocr
        .lines()
        .into_iter()
        .filter(|l| l.y > FOCUS_TOP_Y && l.y < FOCUS_BOTTOM_Y)
        .collect();
    if lines.is_empty() {
        return None;
    }
    lines.sort_by(|a, b| {
        a.y
            .total_cmp(&b.y)
    });

    let scored: Vec<(f64, f64, String)> = lines
        .into_iter()
        .map(|l| (row_median(bgra, w, h, l.y, l.h), l.y, l.text))
        .collect();

    let bright: Vec<usize> = scored
        .iter()
        .enumerate()
        .filter(|(_, s)| s.0 >= WHITE_FLOOR)
        .map(|(i, _)| i)
        .collect();
    if bright.is_empty() {
        return None;
    }
    let darkest_rest = scored
        .iter()
        .filter(|s| s.0 < WHITE_FLOOR)
        .map(|s| s.0)
        .fold(0.0f64, f64::max);
    let brightest_min = bright
        .iter()
        .map(|i| scored[*i].0)
        .fold(f64::INFINITY, f64::min);
    if brightest_min - darkest_rest < WHITE_GAP {
        return None;
    }
    // 标题、副标题属于同一张卡。滚动时两张卡同时亮起不能用上方标题付款。
    let first = &scored[bright[0]];
    let last = &scored[*bright.last()?];
    if last.1 - first.1 > 0.085 || bright.iter().skip(1).any(|&i| {
        let text = &scored[i].2;
        text.contains("经验") || text.contains("状态") || text.contains("教练") || text.contains("99")
    }) {
        return None;
    }
    Some(first.2.clone())
}

/// 扫描方向（正式版 `ItemScanAction`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemScanAction {
    Down,
    Up,
    Stop,
}

/// 经验加成的扫描步（正式版 `ItemScanStepExpBoost`）。
///
/// 只有高亮行的倍率可用于确认，其他可见行仅用于判断方向。
pub fn item_scan_step_exp_boost(
    ocr: &bot_vision::OcrResult,
    target: &ItemTarget,
    focused: Option<&str>,
) -> Option<ItemScanAction> {
    if target.kind != ItemKind::ExpBoost {
        return None;
    }
    let want = exp_digit(&target.level);
    if let Some(actual) = focused.filter(|line| line.contains("经验")).and_then(exp_multiplier) {
        return Some(match actual.cmp(&want) {
            std::cmp::Ordering::Less => ItemScanAction::Down,
            std::cmp::Ordering::Equal => ItemScanAction::Stop,
            std::cmp::Ordering::Greater => ItemScanAction::Up,
        });
    }
    let seen: Vec<u32> = ocr
        .lines()
        .iter()
        .filter(|l| l.text.contains("经验值"))
        .filter_map(|l| level_digit(&l.text))
        .collect();
    if seen.contains(&want) {
        return None;
    }
    if seen.iter().any(|n| *n > want) {
        return Some(ItemScanAction::Up);
    }
    Some(ItemScanAction::Down)
}

pub(crate) fn exp_multiplier(text: &str) -> Option<u32> {
    level_digit(text).filter(|n| (2..=4).contains(n))
}

/// 主页同时显示赛果、积分和物品，倍率只能取自物品面板的经验行。
/// 保留原始乘号。OCR 有时将标签和倍率拆开，中心高度也会略有差异。
pub(crate) fn panel_exp_multiplier(ocr: &bot_vision::OcrResult) -> Option<u32> {
    let right_panel = ocr.find_all("使用的物品").iter().any(|w| w.x > 0.60);
    let in_panel = |w: &bot_vision::OcrWord| !right_panel || w.x >= 0.60;
    for anchor in &ocr.words {
        if !in_panel(anchor) || !anchor.norm().contains("经验") {
            continue;
        }
        let mut row = vec![anchor];
        row.extend(ocr.words.iter().filter(|w| {
            in_panel(w) && w.x > anchor.x && (w.y - anchor.y).abs() <= 0.021
                && w.left() - anchor.right() <= 0.12
        }));
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
        let text: String = row.iter().map(|w| w.text.as_str()).collect();
        let text = text.replace("經驗", "经验");
        let Some((_, suffix)) = text.split_once("经验") else { continue };
        let end = ["有效场数", "剩余", "状态", "教练"].iter()
            .filter_map(|word| suffix.find(word)).min().unwrap_or(suffix.len());
        let value = &suffix[..end];
        if let Some(n) = exp_multiplier(value) {
            return Some(n);
        }
    }
    None
}

/// 当前页是否**已经有**满足目标的道具（正式版 `IsOwned`）。
pub fn is_owned(ocr: &bot_vision::OcrResult, target: &ItemTarget) -> bool {
    match target.kind {
        ItemKind::ExpBoost => {
            let want = exp_digit(&target.level);
            panel_exp_multiplier(ocr).is_some_and(|d| d >= want)
        }
        ItemKind::CoachBoost => ocr.lines().iter().any(|l| l.text.contains("教练")),
        ItemKind::ConditionBoost => {
            let want = cond_rank(cond_word(&target.level));
            ocr.lines()
                .iter()
                .any(|l| l.text.contains("状态") && cond_rank(&l.text) >= want)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn condition_rows_match_recipe() {
        // 用户 2026-10-10 提供的固定行序
        assert_eq!(
            ItemTarget::new(ItemKind::ConditionBoost, "普通+").expected_row(),
            Some(1)
        );
        assert_eq!(
            ItemTarget::new(ItemKind::ConditionBoost, "好+").expected_row(),
            Some(2)
        );
        assert_eq!(
            ItemTarget::new(ItemKind::ConditionBoost, "杰出").expected_row(),
            Some(3)
        );
    }

    #[test]
    fn exp_rows_match_recipe() {
        assert_eq!(ItemTarget::new(ItemKind::ExpBoost, "2x").expected_row(), Some(4));
        assert_eq!(ItemTarget::new(ItemKind::ExpBoost, "3x").expected_row(), Some(5));
        assert_eq!(ItemTarget::new(ItemKind::ExpBoost, "4x").expected_row(), Some(6));
    }

    #[test]
    fn coach_row_is_13() {
        assert_eq!(
            ItemTarget::new(ItemKind::CoachBoost, "").expected_row(),
            Some(13)
        );
    }

    #[test]
    fn invalid_level_has_no_row() {
        assert_eq!(
            ItemTarget::new(ItemKind::ConditionBoost, "传奇").expected_row(),
            None,
            "不存在的档位不能给出行号"
        );
    }

    #[test]
    fn downs_from_top_counts() {
        assert_eq!(downs_from_top(1), 0, "第 1 行不用下移");
        assert_eq!(downs_from_top(3), 2);
        assert_eq!(downs_from_top(13), 12);
    }

    #[test]
    fn buyer_reaches_done() {
        let mut b = ItemBuyer::new(vec![ItemTarget::new(ItemKind::ConditionBoost, "杰出")]);
        let mut last = ItemStep::Next;
        // 足够多的步数走完（归位 + 下移 + 确认）
        for _ in 0..40 {
            last = b.step(false);
            if matches!(last, ItemStep::Done(_)) {
                break;
            }
        }
        assert!(matches!(last, ItemStep::Done(_)), "应能走到完成，得到 {last:?}");
        assert_eq!(b.bought(), 1);
    }

    #[test]
    fn in_use_item_skipped() {
        let mut b = ItemBuyer::new(vec![ItemTarget::new(ItemKind::ConditionBoost, "好+")]);
        // 一路走到「已在使用中」
        let mut steps = 0;
        loop {
            let r = b.step(true);
            steps += 1;
            if matches!(r, ItemStep::Done(_)) || steps > 40 {
                break;
            }
        }
        assert_eq!(b.bought(), 0, "已在用的不该重复买");
        assert!(b.skipped() >= 1, "应记为跳过");
    }

    #[test]
    fn invalid_target_skipped_without_crash() {
        let mut b = ItemBuyer::new(vec![
            ItemTarget::new(ItemKind::ConditionBoost, "不存在的档"),
            ItemTarget::new(ItemKind::ExpBoost, "4x"),
        ]);
        assert_eq!(b.invalid_targets().len(), 1, "应记录无效目标");
        let mut last = ItemStep::Next;
        for _ in 0..60 {
            last = b.step(false);
            if matches!(last, ItemStep::Done(_)) {
                break;
            }
        }
        assert!(matches!(last, ItemStep::Done(_)));
        assert_eq!(b.bought(), 1, "只有有效目标被买");
    }

    #[test]
    fn empty_targets_complete_immediately() {
        let mut b = ItemBuyer::new(vec![]);
        assert!(matches!(b.step(false), ItemStep::Done(_)));
    }

    #[test]
    fn reset_clears_counts() {
        let mut b = ItemBuyer::new(vec![ItemTarget::new(ItemKind::ExpBoost, "2x")]);
        for _ in 0..40 {
            if matches!(b.step(false), ItemStep::Done(_)) {
                break;
            }
        }
        assert!(b.bought() > 0);
        b.reset();
        assert_eq!(b.bought(), 0);
        assert_eq!(b.phase(), ItemPhase::Idle);
    }

    // -----------------------------------------------------------------
    // 逐行扫描（照抄正式版 `MyLeagueBrain.cs` 的那一组）
    // -----------------------------------------------------------------

    /// 造一屏 OCR：每个元素是（文字，中心 X，中心 Y，行高）。
    fn screen(rows: &[(&str, f64, f64, f64)]) -> bot_vision::OcrResult {
        let mut ocr = bot_vision::OcrResult::empty();
        for (text, x, y, h) in rows {
            ocr.words.push(bot_vision::OcrWord::new(*text, *x, *y, 0.20, *h));
        }
        ocr
    }

    /// 造一帧 BGRA：默认深灰（40），`white_rows` 给出的 Y 带涂成白。
    fn frame_with_white_rows(w: u32, h: u32, white_rows: &[(f64, f64)]) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                buf[i] = 40;
                buf[i + 1] = 40;
                buf[i + 2] = 40;
                buf[i + 3] = 255;
            }
        }
        for (y0, y1) in white_rows {
            let ys = (h as f64 * y0) as u32;
            let ye = (h as f64 * y1) as u32;
            for y in ys..ye.min(h) {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = 255;
                    buf[i + 1] = 255;
                    buf[i + 2] = 255;
                }
            }
        }
        buf
    }

    #[test]
    fn level_digit_normalises_the_multiplication_sign() {
        // 实机 OCR 会把「×」读成 × / ✕ / ╳ 三种之一，也会读成大写 X。
        assert_eq!(level_digit("经验值:4x 有效场数:5场"), Some(4));
        assert_eq!(level_digit("经验值:3×"), Some(3));
        assert_eq!(level_digit("经验值:2✕"), Some(2));
        assert_eq!(level_digit("经验值:3X"), Some(3));
        assert_eq!(level_digit("教练强化"), None);
    }

    #[test]
    fn exp_digit_maps_the_configured_levels() {
        assert_eq!(exp_digit("4x"), 4);
        assert_eq!(exp_digit("3x"), 3);
        // 写错的配置按最低档 2x 处理 —— 卡死整条链比买低一档更糟。
        assert_eq!(exp_digit("5x"), 2);
        assert_eq!(exp_digit(""), 2);
    }

    #[test]
    fn condition_rank_orders_the_three_levels() {
        assert_eq!(cond_rank("杰出"), 2);
        assert_eq!(cond_rank("好"), 1);
        assert_eq!(cond_rank("普通"), 0);
        // 配置里带尾部 `+`，比对前要去掉。
        assert_eq!(cond_word("好+"), "好");
        assert_eq!(cond_rank(cond_word("好+")), 1);
    }

    #[test]
    fn scan_item_rows_only_looks_at_the_list_band() {
        let ocr = screen(&[
            ("我的联赛物品", 0.5, 0.10, 0.03),   // 标题：在列表区之上
            ("状态加成 杰出", 0.5, 0.35, 0.03),  // 列表内
            ("经验值:4x 使用中", 0.5, 0.45, 0.03),
            ("按 B 返回", 0.5, 0.95, 0.03),      // 底栏：在列表区之下
        ]);
        let rows = scan_item_rows(&ocr);
        assert_eq!(rows.len(), 2, "只有列表区的两行");
        assert_eq!(rows[0].text, "状态加成 杰出");
        assert!(rows[1].in_use, "「使用中」要落到行上");
    }

    #[test]
    fn find_item_row_prefers_a_higher_tier_that_is_already_in_use() {
        // 高档满足低档：要 2x，但画面上只有使用中的 4x → 直接算已满足。
        let ocr = screen(&[("经验值:4x 使用中", 0.5, 0.40, 0.03)]);
        let hit = find_item_row(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "2x")).unwrap();
        assert!(hit.in_use);
    }

    #[test]
    fn find_item_row_falls_back_to_the_exact_tier() {
        let ocr = screen(&[
            ("经验值:2x", 0.5, 0.30, 0.03),
            ("经验值:4x", 0.5, 0.40, 0.03),
        ]);
        let hit = find_item_row(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x")).unwrap();
        assert!(hit.text.contains("4x"));
        assert!(!hit.in_use);
    }

    #[test]
    fn find_item_row_treats_a_separate_use_marker_as_in_use() {
        // 「使用中」可能是同一条目里另起一行的独立标记（正式版原注释）。
        let ocr = screen(&[
            ("经验值:4x", 0.4, 0.40, 0.03),
            ("使用中", 0.8, 0.405, 0.03),
        ]);
        let hit = find_item_row(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x")).unwrap();
        assert!(hit.in_use, "相邻行带「使用中」也算");
    }

    #[test]
    fn active_lower_tier_does_not_mark_the_adjacent_upgrade_in_use() {
        for rows in [
            vec![("经验值:3x使用中", 0.4, 0.36, 0.03), ("经验值:4x", 0.4, 0.40, 0.03)],
            vec![("经验值:3x", 0.4, 0.34, 0.03), ("使用中", 0.8, 0.36, 0.03),
                 ("经验值:4x", 0.4, 0.40, 0.03)],
        ] {
            let row = find_item_row(&screen(&rows), &ItemTarget::new(ItemKind::ExpBoost, "4x")).unwrap();
            assert!(row.text.contains("4x") && !row.in_use);
        }
    }

    #[test]
    fn find_item_row_ignores_unrelated_categories() {
        let ocr = screen(&[("租借球员", 0.5, 0.40, 0.03)]);
        assert!(find_item_row(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x")).is_none());
    }

    #[test]
    fn exp_scan_needs_focus_even_when_the_wanted_tier_is_visible() {
        let ocr = screen(&[("经验值:4x", 0.5, 0.40, 0.03)]);
        assert_eq!(
            item_scan_step_exp_boost(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x"), Some("盘球99")),
            None
        );
    }

    #[test]
    fn exp_scan_backs_up_when_a_higher_tier_scrolled_past() {
        // 要 3x 却看到 4x：说明滑过头了，往上回一格。
        let ocr = screen(&[("经验值:4x", 0.5, 0.40, 0.03)]);
        assert_eq!(
            item_scan_step_exp_boost(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "3x"), None),
            Some(ItemScanAction::Up)
        );
    }

    #[test]
    fn exp_scan_keeps_going_down_while_the_tier_is_absent() {
        let ocr = screen(&[("经验值:2x", 0.5, 0.40, 0.03)]);
        assert_eq!(
            item_scan_step_exp_boost(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x"), None),
            Some(ItemScanAction::Down)
        );
    }

    #[test]
    fn exp_scan_is_only_for_the_exp_category() {
        let ocr = screen(&[("经验值:4x", 0.5, 0.40, 0.03)]);
        assert_eq!(
            item_scan_step_exp_boost(
                &ocr,
                &ItemTarget::new(ItemKind::ConditionBoost, "杰出"),
                None
            ),
            None
        );
    }

    #[test]
    fn panel_exp_uses_its_own_label_and_nearby_multiplier() {
        let target = ItemTarget::new(ItemKind::ExpBoost, "4x");
        for value in ["４ ｘ", "4 ×", "×4", "4倍"] {
            let o = screen(&[("使用的物品", 0.8, 0.22, 0.03),
                ("3x", 0.2, 0.4, 0.03), ("经验值加成", 0.76, 0.40, 0.03),
                (value, 0.85, 0.417, 0.03)]);
            assert!(is_owned(&o, &target), "{value}");
        }
        for value in ["3x", "14x", "有效场数4", "x40", ""] {
            let o = screen(&[("使用的物品", 0.8, 0.22, 0.03),
                ("4x", 0.2, 0.4, 0.03), ("经验值加成", 0.76, 0.40, 0.03),
                (value, 0.85, 0.40, 0.03)]);
            assert!(!is_owned(&o, &target), "{value}");
        }
    }

    #[test]
    fn is_owned_accepts_a_higher_tier() {
        let ocr = screen(&[("经验值:4x", 0.5, 0.40, 0.03)]);
        assert!(is_owned(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "3x")));
        // 要 2x 时，画面上的 4x 同样满足（高档覆盖低档）。
        assert!(is_owned(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "2x")));
        // 兜底档 2x 不会因为「要 4x」而被判成已拥有：4x 比 2x 高，
        // `level_digit` 读到的是 4，`>= 4` 成立，所以这里其实也是 true。
        assert!(is_owned(&ocr, &ItemTarget::new(ItemKind::ExpBoost, "4x")));
    }

    #[test]
    fn is_owned_reads_each_category() {
        let ocr = screen(&[
            ("教练强化", 0.5, 0.30, 0.03),
            ("状态加成 好", 0.5, 0.40, 0.03),
        ]);
        assert!(is_owned(&ocr, &ItemTarget::new(ItemKind::CoachBoost, "")));
        assert!(is_owned(&ocr, &ItemTarget::new(ItemKind::ConditionBoost, "好+")));
        // 要「杰出」但只有「好」→ 没满足。
        assert!(!is_owned(
            &ocr,
            &ItemTarget::new(ItemKind::ConditionBoost, "杰出")
        ));
    }

    #[test]
    fn focused_row_is_the_white_band_among_dark_rows() {
        let ocr = screen(&[
            ("经验值:2x", 0.5, 0.30, 0.04),
            ("经验值:4x", 0.5, 0.50, 0.04),
        ]);
        let frame = frame_with_white_rows(320, 180, &[(0.47, 0.53)]);
        let hit = detect_focused_item_text(Some((&frame, 320, 180)), &ocr);
        assert_eq!(hit.as_deref(), Some("经验值:4x"));
    }

    #[test]
    fn two_white_rows_of_the_same_card_still_read_as_focused() {
        // ★2026-11-23「14 格扫描全 miss」：一张焦点卡被 OCR 拆成标题行 + 副标题行，
        // 两行落在同一条白底上（实机 med 都是 255）。旧判据「第一名比第二名亮 ≥45」
        // 在 255-255=0 时会把焦点判成读不准。组判据必须能读出来。
        let ocr = screen(&[
            ("主教练强化1000", 0.5, 0.48, 0.03),
            ("有效场数10场", 0.5, 0.52, 0.03),
        ]);
        let frame = frame_with_white_rows(320, 180, &[(0.45, 0.55)]);
        let hit = detect_focused_item_text(Some((&frame, 320, 180)), &ocr);
        assert_eq!(
            hit.as_deref(),
            Some("主教练强化1000"),
            "白底组里取最靠上那一行（标题在上）"
        );
    }

    #[test]
    fn rolling_between_exp_and_control_is_ambiguous() {
        let ocr = screen(&[("经验值:4x", 0.5, 0.58, 0.03), ("控球99", 0.5, 0.75, 0.03)]);
        let frame = frame_with_white_rows(320, 180, &[(0.54, 0.62), (0.71, 0.79)]);
        assert!(detect_focused_item_text(Some((&frame, 320, 180)), &ocr).is_none());
    }

    #[test]
    fn a_flat_screen_has_no_focused_row() {
        // 全深灰：没有白底组 → 读不准，返回 None（绝不能猜一行出来）。
        let ocr = screen(&[("经验值:4x", 0.5, 0.50, 0.03)]);
        let frame = frame_with_white_rows(320, 180, &[]);
        assert!(detect_focused_item_text(Some((&frame, 320, 180)), &ocr).is_none());
    }

    #[test]
    fn a_missing_frame_means_no_focus_reading() {
        let ocr = screen(&[("经验值:4x", 0.5, 0.50, 0.03)]);
        assert!(detect_focused_item_text(None, &ocr).is_none());
    }

    #[test]
    fn purchase_panels_are_recognised_by_their_fixed_words() {
        assert!(shows_items_panel(&screen(&[("使用的物品", 0.5, 0.5, 0.03)])));
        assert!(!shows_items_panel(&screen(&[("挑战", 0.5, 0.5, 0.03)])));
        assert!(shows_challenge_panel(&screen(&[("挑战", 0.5, 0.5, 0.03)])));
        assert!(is_insufficient_points_dialog(&screen(&[(
            "积分不足", 0.5, 0.5, 0.03
        )])));
        assert!(!is_insufficient_points_dialog(&screen(&[(
            "确认", 0.5, 0.5, 0.03
        )])));
    }

    #[test]
    fn item_steps_map_to_the_right_buttons() {
        // 这里曾经 Up/Down 都映射成 Next（= RT），在物品页等于「翻页」，
        // 整个扫描会原地打转。
        assert_eq!(ItemStep::Up(3).to_action(), ActionKind::Up);
        assert_eq!(ItemStep::Down(3).to_action(), ActionKind::Down);
        assert_eq!(ItemStep::Confirm.to_action(), ActionKind::Confirm);
    }
}
