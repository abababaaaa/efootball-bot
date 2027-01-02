//! 种马（球员购买 + 技巧培训）完整状态机。
//! 对应正式版 C# `Stud/StudFlowController.cs`（1272 行）+ `Stud/StudTrainingBrain.cs`（275 行）。
//!
//! ## 双模块同构（`intlstudbuy` / `intlstudtrain`）
//!
//! - **购买档（`intlstudbuy`，`training = false`）**：
//!   主菜单 → 合约（手柄逐格右移滚动直至露出「普通球员」卡片并核验焦点后 `A`）→ 普通球员列表
//!   （若顶部已是 0 GP 升序则直接跳过排序，否则 `X` 排序切为价格·升序）→ 像素探针识别当前白底高亮行
//!   （门将选第 1 行、外场选第 2 行；买完返回列表若焦点已在目标行直接 `A`，否则单步上下对齐）
//!   → 商品详情 `A` 签下 → 付款确认（核验非 0 GP 拒付保护 + 焦点复核 + 交易落盘）
//!   → 获得弹窗 `A` → 签下后详情 `A` → 回列表循环直到设定数量归零。
//! - **培训档（`intlstudtrain`，`training = true`）**：
//!   主菜单 → 我的球队 → 球员 → `X` 动作 → 筛选（`Y` 重设 → 最佳位置勾选除 GK 外 12 类 →
//!   培育选「未完成培育」→ 球员评价选最低一档 1 星 → 完成应用）→ 逐名球员 → `X` 球员动作 →
//!   技巧训练（扫描 5 个附加技巧槽蓝色加号，全满自动换下一名）→ 选择随机技巧代币 →
//!   执行训练课（`UpConfirm`）→ 记录结果技巧名 → 退回列表循环直到设定数量完成。

pub mod ledger;

pub use ledger::{
    ReconcileOutcome, SteamUserProvider, StudLedger, StudLedgerSnapshot, StudTxKind, StudTxReceipt,
    StudTxRecord, StudTxStatus,
};

use std::collections::BTreeMap;

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::{ActionReceipt, SideEffect};
use bot_vision::OcrResult;

use crate::pages::{self, match_rule};
use crate::{check_stop, ModuleConfig, ModuleContext, Scenario, StepOutcome};

const MAX_ROUNDS: u32 = 1500;
const MAX_STALL: u32 = 45;

/// 种马流程阶段（对外暴露粗粒度阶段，兼容既有测试与状态展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudPhase {
    /// 主菜单。
    Menu,
    /// 球员筛选/名单。
    PlayerList,
    /// 商品详情。
    Product,
    /// 付款确认（花游戏币，单次确认门闩）。
    Payment,
    /// 培育状态（未完成/已完成）。
    Training,
    /// 技巧训练。
    SkillTraining,
    /// 完成。
    Done,
}

/// 对应正式版 `StudTrainingBrain.StudScreen` 的 21 种精确界面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudScreen {
    Unknown,
    MainMenu,
    ContractHome,
    ContractPlayerList,
    SortPopup,
    ContractDetail,
    PaymentConfirm,
    AcquiredPopup,
    PostAcquireDetail,
    MyTeamHome,
    SquadList,
    ActionMenu,
    Filter,
    PositionFilter,
    TrainingFilter,
    RatingFilter,
    TrainingPlayerDetail,
    PlayerActions,
    SkillTraining,
    SkillItemSelect,
    SkillConfirm,
    SkillResult,
}

impl StudScreen {
    pub fn label(self) -> &'static str {
        match self {
            Self::MainMenu => "游戏主菜单",
            Self::ContractHome => "合约首页",
            Self::ContractPlayerList => "普通球员列表",
            Self::SortPopup => "排序弹窗",
            Self::ContractDetail => "普通球员详情",
            Self::PaymentConfirm => "付款确认",
            Self::AcquiredPopup => "获得球员弹窗",
            Self::PostAcquireDetail => "签下后详情",
            Self::MyTeamHome => "我的球队",
            Self::SquadList => "全部球员列表",
            Self::ActionMenu => "动作侧栏",
            Self::Filter => "筛选页",
            Self::PositionFilter => "最佳位置子页",
            Self::TrainingFilter => "培育子页",
            Self::RatingFilter => "球员评价子页",
            Self::TrainingPlayerDetail => "培训球员详情",
            Self::PlayerActions => "球员动作侧栏",
            Self::SkillTraining => "技巧训练页",
            Self::SkillItemSelect => "选择要使用的物品",
            Self::SkillConfirm => "执行训练课弹窗",
            Self::SkillResult => "训练结果弹窗",
            Self::Unknown => "未知界面",
        }
    }
}

/// 内部细粒度状态机阶段（逐项对齐 `StudFlowController.Phase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowStep {
    // 购买流
    BuyGoContract,
    BuyGoNormal,
    BuySortOpen,
    BuySortNavigate,
    BuySortConfirm,
    BuySortClose,
    BuyPick,
    BuyDetail,
    BuyPayment,
    BuyAcquired,
    BuyPostAcquire,
    BuyAfterList,
    // 培训流
    TrainGoMyTeam,
    TrainGoPlayers,
    TrainOpenAction,
    TrainOpenFilter,
    TrainFilterReset,
    TrainFilterPosition,
    TrainPositionSelect,
    TrainFilterTraining,
    TrainTrainingSelect,
    TrainTrainingConfirm,
    TrainFilterRating,
    TrainRatingSelect,
    TrainFilterComplete,
    TrainApplied,
    TrainPickPlayer,
    TrainPlayerDetail,
    TrainPlayerActions,
    TrainSkillPage,
    TrainSkillItem,
    TrainSkillConfirm,
    TrainSkillResult,
    TrainSkillBackPage,
    TrainSkillBackDetail,
    TrainSkillBackList,
}

/// 对齐 `StudTrainingBrain.Classify`：盖层弹窗优先于底层背景词。
pub fn classify_stud_screen(ocr: &OcrResult) -> StudScreen {
    if ocr.joined_contains("付款确认") {
        return StudScreen::PaymentConfirm;
    }
    if ocr.joined_contains("获得") && ocr.joined_contains("OK") {
        return StudScreen::AcquiredPopup;
    }
    if ocr.joined_contains("OK")
        && !ocr.joined_contains("获得")
        && (ocr.joined_contains_any(&["技巧列表", "技巧训练", "使"]))
        && !ocr.joined_contains("选择要使用的物品")
        && !ocr.joined_contains("执行训练课")
        && !ocr.joined_contains("付款确认")
    {
        return StudScreen::SkillResult;
    }
    if ocr.joined_contains("选择要使用的物品") {
        return StudScreen::SkillItemSelect;
    }
    if ocr.joined_contains("执行训练课") && !ocr.joined_contains("技巧训练") {
        return StudScreen::SkillConfirm;
    }
    if ocr.joined_contains("技巧训练")
        && ocr.joined_contains("附加技巧")
        && (ocr.joined_contains_any(&["技巧列表", "关闭"]))
    {
        return StudScreen::SkillTraining;
    }
    if ocr.joined_contains("球员动作")
        && ocr.joined_contains("技巧训练")
        && ocr.joined_contains("取消")
    {
        return StudScreen::PlayerActions;
    }
    if ocr.joined_contains("球员动作")
        && ocr.joined_contains("切换显示")
        && !ocr.joined_contains("下一步")
        && !ocr.joined_contains("商品详情")
        && !ocr.joined_contains("技巧训练")
        && !ocr.joined_contains("取消")
    {
        return StudScreen::TrainingPlayerDetail;
    }
    if ocr.joined_contains("排序")
        && ocr.joined_contains("价格")
        && ocr.joined_contains("取消")
    {
        return StudScreen::SortPopup;
    }
    if !has_filter_done_button(ocr)
        && (ocr.joined_contains_any(&["未完成培育", "已完成培育"]))
    {
        return StudScreen::TrainingFilter;
    }
    if ocr.joined_contains("球员评价")
        && !has_filter_done_button(ocr)
        && !ocr.joined_contains("价格")
    {
        return StudScreen::RatingFilter;
    }
    if ocr.joined_contains("最佳位置")
        && ocr.joined_contains("搜索将基于任一选定的筛选条件")
    {
        return StudScreen::PositionFilter;
    }
    if ocr.joined_contains("选择视图")
        && ocr.joined_contains("筛选")
        && ocr.joined_contains("取消")
    {
        return StudScreen::ActionMenu;
    }
    if ocr.joined_contains("下一步")
        && ocr.joined_contains("球员动作")
        && ocr.joined_contains("切换显示")
        && !ocr.joined_contains("商品详情")
    {
        return StudScreen::PostAcquireDetail;
    }
    if ocr.joined_contains("商品详情") && ocr.joined_contains("签下") {
        return StudScreen::ContractDetail;
    }
    if ocr.joined_contains("储备球员") && ocr.joined_contains("数量") {
        return StudScreen::SquadList;
    }
    if has_filter_done_button(ocr)
        && (ocr.joined_contains_any(&["球员筛选", "俱乐部球队"]))
    {
        return StudScreen::Filter;
    }
    if ocr.joined_contains("普通球员")
        && ocr.joined_contains("排序")
        && ocr.joined_contains("筛选")
    {
        return StudScreen::ContractPlayerList;
    }
    if ocr.joined_contains("我的球队") && ocr.joined_contains("比赛计划") {
        return StudScreen::MyTeamHome;
    }
    if ocr.joined_contains("合约")
        && (ocr.joined_contains_any(&["特殊球员名单", "可自定义物品", "组合包", "普通主教练"]))
    {
        return StudScreen::ContractHome;
    }
    if ocr.joined_contains("游戏主菜单")
        && ocr.joined_contains("合约")
        && ocr.joined_contains("我的球队")
    {
        return StudScreen::MainMenu;
    }
    StudScreen::Unknown
}

/// 筛选页底部「完成」按钮判定（排除「未完成培育」里的「完成」二字）。
pub fn has_filter_done_button(ocr: &OcrResult) -> bool {
    ocr.words
        .iter()
        .any(|w| w.y > 0.85 && w.norm().norm().ends_with("完成"))
}

/// 扫描 5 个附加技巧槽中心区域是否存在蓝色加号（空槽）。
pub fn skill_slot_blue_counts(frame: Option<(&[u8], u32, u32)>) -> [u32; 5] {
    const SLOTS: [(f64, f64); 5] = [
        (0.574, 0.300),
        (0.790, 0.300),
        (0.574, 0.535),
        (0.790, 0.535),
        (0.574, 0.765),
    ];
    let Some((bgra, w, h)) = frame else {
        return [30; 5];
    };
    if w < 200 || h < 120 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return [30; 5];
    }
    let mut out = [0u32; 5];
    for (idx, (cx, cy)) in SLOTS.iter().enumerate() {
        let x0 = (((cx - 0.056) * w as f64).max(0.0) as u32).min(w);
        let x1 = (((cx + 0.056) * w as f64).max(0.0) as u32).min(w);
        let y0 = (((cy - 0.065) * h as f64).max(0.0) as u32).min(h);
        let y1 = (((cy + 0.065) * h as f64).max(0.0) as u32).min(h);
        let mut blue = 0u32;
        for y in y0..y1 {
            let row = (y * w) as usize * 4;
            for x in x0..x1 {
                let p = row + (x as usize) * 4;
                let b = bgra[p] as i32;
                let g = bgra[p + 1] as i32;
                let r = bgra[p + 2] as i32;
                if b > 170 && g > 110 && r < 125 && b - r > 80 {
                    blue += 1;
                }
            }
        }
        out[idx] = blue;
    }
    out
}

pub fn has_empty_skill_slot(frame: Option<(&[u8], u32, u32)>) -> bool {
    skill_slot_blue_counts(frame).iter().any(|&c| c >= 25)
}

/// 排序弹窗右上角方向箭头探针（对齐 `MaxLevelSwapBrain.IsSortArrowUp`）：
/// `Some(true)` = 升序（↑，0 GP 排最前），`Some(false)` = 降序（↓），`None` = 无法判别。
pub fn is_sort_arrow_up(frame: Option<(&[u8], u32, u32)>) -> Option<bool> {
    let (bgra, w, h) = frame?;
    if w < 200 || h < 120 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let x0 = ((w as f64 * 0.92) as u32).min(w);
    let x1 = ((w as f64 * 0.98) as u32).min(w);
    let y0 = ((h as f64 * 0.04) as u32).min(h);
    let y1 = ((h as f64 * 0.20) as u32).min(h);
    if y1 <= y0 {
        return None;
    }
    let mut row_lit = vec![0u32; (y1 - y0) as usize];
    let mut first_row: Option<u32> = None;
    let mut last_row: u32 = 0;
    for y in y0..y1 {
        let mut lit = 0u32;
        let row = (y * w) as usize * 4;
        for x in x0..x1 {
            let p = row + (x as usize) * 4;
            if bgra[p] >= 120 || bgra[p + 1] >= 120 || bgra[p + 2] >= 120 {
                lit += 1;
            }
        }
        row_lit[(y - y0) as usize] = lit;
        if lit >= 2 {
            if first_row.is_none() {
                first_row = Some(y);
            }
            last_row = y;
        }
    }
    let total: u32 = row_lit.iter().sum();
    let Some(first) = first_row else {
        return None;
    };
    if total < 40 || last_row.saturating_sub(first) < 12 {
        return None;
    }
    let mid = (first + last_row) / 2;
    let mut top = 0u32;
    let mut bottom = 0u32;
    for y in first..=last_row {
        let v = row_lit[(y - y0) as usize];
        if y <= mid {
            top += v;
        } else {
            bottom += v;
        }
    }
    if top >= bottom * 3 / 2 + 3 {
        Some(true)
    } else if bottom >= top * 3 / 2 + 3 {
        Some(false)
    } else {
        None
    }
}

/// 解析价格文本中的纯整数 GP（如 `"0"`、`"G 0"`、`"45,000"`）；不含数字返回 `None`。
fn parse_gp_value(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains(':') {
        return None;
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 9 {
        return None;
    }
    // 排除球员等级/评分类字符（只允许纯数字或带 G/GP/逗号/空格前缀）
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',' && !c.is_ascii_digit())
        .collect();
    if !cleaned.is_empty() && !matches!(cleaned.to_ascii_uppercase().as_str(), "G" | "GP") {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// 判断普通球员列表顶部是否已按 0 GP 升序排列（实机记住排序时无需每次按 X 重排）。
///
/// 规则：检查右侧价格列 `x ∈ [0.64, 0.90]`、`y ∈ [0.18, 0.86]`：
/// - 若前两行（`y < 0.54`）出现任意非 0 价格 → 明确返回 `false`；
/// - 若至少读到 2 处 0 GP（且前两行中至少 1 处为 0）→ 返回 `true`；
/// - 否则保守返回 `false`（走排序兜底）。
pub fn is_contract_list_zero_gp_top(ocr: &OcrResult) -> bool {
    let mut top_zero = false;
    let mut zero_count = 0usize;
    for w in ocr.merged_words() {
        if !(0.64..=0.90).contains(&w.x) || !(0.18..=0.86).contains(&w.y) {
            continue;
        }
        let Some(gp) = parse_gp_value(&w.text) else {
            continue;
        };
        if gp > 0 {
            if w.y < 0.54 {
                return false;
            }
            continue;
        }
        zero_count += 1;
        if w.y < 0.54 {
            top_zero = true;
        }
    }
    top_zero && zero_count >= 2
}

/// 检测普通球员列表前两行是否明确出现非 0 GP 价格（用于买前防误买付费球员）。
pub fn has_nonzero_top_gp(ocr: &OcrResult) -> bool {
    ocr.merged_words().into_iter().any(|w| {
        (0.64..=0.90).contains(&w.x)
            && (0.18..=0.54).contains(&w.y)
            && parse_gp_value(&w.text).is_some_and(|gp| gp > 0)
    })
}

/// 只读弹窗按钮带，排除顶部钱包。多条读数中非零金额优先，没读到数字不能当作免费。
fn payment_dialog_gp(ocr: &OcrResult) -> Option<u64> {
    ocr.merged_words().iter()
        .filter(|w| (0.34..=0.68).contains(&w.x) && (0.46..=0.62).contains(&w.y))
        .filter_map(|w| parse_gp_value(&w.text))
        .max()
}

pub fn payment_dialog_nonzero_gp(ocr: &OcrResult) -> Option<u64> {
    payment_dialog_gp(ocr).filter(|&gp| gp > 0)
}

/// 识别「普通球员」列表当前白底高亮行（0..=3 对应屏幕可见的 4 行）。
///
/// 实机选中行为整条纯白底（RGB≈255），未选中行为深灰底（RGB≈20~35），对比极其鲜明。
pub fn detect_contract_list_focused_row(frame: Option<(&[u8], u32, u32)>) -> Option<usize> {
    const ROW_BANDS: [(f64, f64); 4] = [
        (0.21, 0.32),
        (0.38, 0.49),
        (0.55, 0.66),
        (0.72, 0.83),
    ];
    let (bgra, w, h) = frame?;
    if w < 200 || h < 120 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let x0 = ((w as f64 * 0.36) as u32).min(w);
    let x1 = ((w as f64 * 0.70) as u32).min(w);
    if x1 <= x0 {
        return None;
    }
    let step_x = ((x1 - x0) / 32).max(1);
    let mut shares = [0.0f64; 4];
    for (idx, (fy0, fy1)) in ROW_BANDS.iter().enumerate() {
        let y0 = ((h as f64 * fy0) as u32).min(h);
        let y1 = ((h as f64 * fy1) as u32).min(h);
        let step_y = ((y1.saturating_sub(y0)) / 10).max(1);
        let mut bright = 0u32;
        let mut total = 0u32;
        let mut y = y0;
        while y < y1 {
            let row = (y * w) as usize * 4;
            let mut x = x0;
            while x < x1 {
                let p = row + (x as usize) * 4;
                let lum = ((bgra[p] as u32) * 29
                    + (bgra[p + 1] as u32) * 150
                    + (bgra[p + 2] as u32) * 77)
                    >> 8;
                if lum >= 200 {
                    bright += 1;
                }
                total += 1;
                x += step_x;
            }
            y += step_y;
        }
        if total > 0 {
            shares[idx] = bright as f64 / total as f64;
        }
    }
    let mut best_idx = 0usize;
    let mut best = shares[0];
    let mut second = 0.0f64;
    for (i, &s) in shares.iter().enumerate().skip(1) {
        if s > best {
            second = best;
            best = s;
            best_idx = i;
        } else if s > second {
            second = s;
        }
    }
    if best >= 0.55 && second < 0.25 {
        Some(best_idx)
    } else {
        None
    }
}

/// 合约首页「普通球员」半高卡片的白框焦点方向判断：
/// - `Some(ActionKind::Confirm)`：白框明确落在「普通球员」卡片上；
/// - `Some(ActionKind::Up)`：白框落在下方「普通主教练」卡片上；
/// - `Some(ActionKind::Right)`：白框落在左侧相邻大卡上；
/// - `None`：无帧或无法明确区分边框亮度（调用方按保守默认处理）。
fn detect_contract_normal_focus(
    frame: Option<(&[u8], u32, u32)>,
    normal_x: f64,
) -> Option<ActionKind> {
    let (bgra, w, h) = frame?;
    if w < 200 || h < 120 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let border_white_ratio = |rx0: f64, rx1: f64, ry0: f64, ry1: f64| -> f64 {
        let x0 = ((rx0.clamp(0.01, 0.99) * w as f64) as u32).min(w.saturating_sub(1));
        let x1 = ((rx1.clamp(0.01, 0.99) * w as f64) as u32).min(w.saturating_sub(1));
        let y0 = ((ry0.clamp(0.01, 0.99) * h as f64) as u32).min(h.saturating_sub(1));
        let y1 = ((ry1.clamp(0.01, 0.99) * h as f64) as u32).min(h.saturating_sub(1));
        if x1 <= x0 + 6 || y1 <= y0 + 6 {
            return 0.0;
        }
        let mut white = 0u32;
        let mut total = 0u32;
        let is_white_near = |px: u32, py: u32| -> bool {
            let y_lo = py.saturating_sub(3);
            let y_hi = (py + 3).min(h - 1);
            let x_lo = px.saturating_sub(3);
            let x_hi = (px + 3).min(w - 1);
            for yy in y_lo..=y_hi {
                let row = (yy * w) as usize * 4;
                for xx in x_lo..=x_hi {
                    let p = row + (xx as usize) * 4;
                    if bgra[p] >= 205 && bgra[p + 1] >= 205 && bgra[p + 2] >= 205 {
                        return true;
                    }
                }
            }
            false
        };
        let sx = ((x1 - x0) / 24).max(1);
        let mut x = x0;
        while x <= x1 {
            for &y in &[y0, y1] {
                if is_white_near(x, y) {
                    white += 1;
                }
                total += 1;
            }
            x += sx;
        }
        let sy = ((y1 - y0) / 16).max(1);
        let mut y = y0;
        while y <= y1 {
            for &x in &[x0, x1] {
                if is_white_near(x, y) {
                    white += 1;
                }
                total += 1;
            }
            y += sy;
        }
        if total == 0 {
            0.0
        } else {
            white as f64 / total as f64
        }
    };

    // 「普通球员」卡片约宽 0.30（半宽 0.145），上卡 y 0.175..0.515，下卡「普通主教练」y 0.545..0.880。
    let nx0 = (normal_x - 0.145).max(0.02);
    let nx1 = (normal_x + 0.145).min(0.98);
    let normal_score = border_white_ratio(nx0, nx1, 0.175, 0.515);
    let coach_score = border_white_ratio(nx0, nx1, 0.545, 0.880);
    let left_score = if nx0 >= 0.32 {
        border_white_ratio(nx0 - 0.30, nx0 - 0.02, 0.185, 0.875)
    } else {
        0.0
    };

    if normal_score >= 0.55 && normal_score >= coach_score + 0.15 && normal_score >= left_score + 0.15 {
        Some(ActionKind::Confirm)
    } else if coach_score >= 0.55 && coach_score >= normal_score + 0.15 {
        Some(ActionKind::Up)
    } else if left_score >= 0.55 && left_score >= normal_score + 0.15 {
        Some(ActionKind::Right)
    } else {
        None
    }
}

/// 读取右侧筛选子页当前白底高亮行文字（对齐 `StudTrainingBrain.SelectedRightRowText`）。
pub fn selected_right_row_text(
    ocr: &OcrResult,
    frame: Option<(&[u8], u32, u32)>,
) -> Option<String> {
    let (bgra, w, h) = frame?;
    if w < 200 || h < 120 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    for line in ocr.lines() {
        if !(line.y > 0.12 && line.y < 0.90) {
            continue;
        }
        if !is_bright_band(bgra, w, h, line.y, line.h) {
            continue;
        }
        let mut ws: Vec<_> = ocr
            .words
            .iter()
            .filter(|wd| wd.x > 0.30 && (wd.y - line.y).abs() < 0.025)
            .collect();
        ws.sort_by(|a, b| a.x.total_cmp(&b.x));
        let text: String = ws.into_iter().map(|wd| wd.norm().norm().to_string()).collect();
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

fn is_bright_band(bgra: &[u8], w: u32, h: u32, cy: f64, lh: f64) -> bool {
    let half = (lh * 0.45).max(0.012);
    let y0 = (((cy - half) * h as f64).clamp(0.0, (h - 1) as f64)) as u32;
    let y1 = (((cy + half) * h as f64).clamp((y0 + 1) as f64, h as f64)) as u32;
    let mut lit = 0u32;
    let mut total = 0u32;
    for fx in [0.52f64, 0.66, 0.80] {
        let x = ((fx * w as f64).clamp(0.0, (w - 1) as f64)) as u32;
        for y in y0..y1 {
            let p = ((y * w + x) * 4) as usize;
            let lum =
                ((bgra[p] as u32) * 29 + (bgra[p + 1] as u32) * 150 + (bgra[p + 2] as u32) * 77)
                    >> 8;
            if lum >= 170 {
                lit += 1;
            }
            total += 1;
        }
    }
    total > 0 && lit * 100 / total >= 55
}

/// 解析全部球员列表右上「数量:9/900」（末 3 位为容量 900，前缀为当前筛选人数）。
pub fn read_visible_player_count(ocr: &OcrResult) -> Option<u32> {
    let head = ocr
        .words
        .iter()
        .find(|w| w.norm().contains("数量"))
        .or_else(|| ocr.words.iter().find(|w| w.norm().contains("储备球员")))?;
    let digits: String = head.text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let prefix = &digits[..digits.len() - 3];
    prefix.parse::<u32>().ok().map(|n| n.min(900))
}

/// 读取技巧训练结果弹窗中央大字技巧名。
pub fn read_skill_result_name(ocr: &OcrResult) -> Option<String> {
    ocr.lines()
        .into_iter()
        .filter(|l| l.y > 0.46 && l.y < 0.70 && l.h >= 0.030)
        .filter(|l| !l.text.to_ascii_uppercase().contains("OK") && !l.text.contains("技巧列表"))
        .max_by(|a, b| {
            a.h.total_cmp(&b.h)
                .then_with(|| a.w.total_cmp(&b.w))
        })
        .map(|l| l.text.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub struct Stud {
    training: bool,
    phase: StudPhase,
    flow: FlowStep,
    /// 当前付款弹窗是否已确认过一次（防同一弹窗连按扣款；离开付款页后复位以支持连续购买）。
    paid: bool,
    /// 局部页面兜底测试计数（无完整界面上下文时最多 5 次技巧训练确认）。
    train_count: u32,
    /// 是否已从 `ModuleConfig` 注入过真实配额。
    configured: bool,
    /// 待串行下发的方向键/确认键队列。
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    /// 本拍积压日志副作用。
    effects: Vec<SideEffect>,
    last_stud_screen: StudScreen,
    stall: u32,
    rounds: u32,

    // 购买状态
    gk_left: u32,
    outfield_left: u32,
    buying_gk: bool,
    acquired_counted: bool,
    sort_flips: u32,
    contract_right_steps: u32,
    contract_left_steps: u32,
    list_sorted: bool,

    // 持久化交易保护（可选注入；单测默认 None 不触碰真实磁盘）
    ledger: Option<StudLedger>,
    live_tx: Option<(String, StudTxKind, ActionKind)>,
    live_tx_deferred: bool,
    skill_confirm_submitted: bool,

    // 培训状态
    train_gk: bool,
    train_all: bool,
    train_remaining: u32,
    trained_runs: u32,
    filter_reset: bool,
    position_started: bool,
    position_index: u32,
    training_seek_started: bool,
    training_seek_steps: u32,
    rating_step: u8,
    player_index: u32,
    skill_completed: bool,
    skill_result_recorded: bool,
    skill_slot_empty: bool,
    slot_probe_tries: u32,
    skill_results: BTreeMap<String, u32>,
}

impl Default for Stud {
    fn default() -> Self {
        Self::new()
    }
}

impl Stud {
    /// 购买档（`intlstudbuy`）。
    pub fn new() -> Self {
        Self::for_mode(false)
    }

    /// 按档构造：`training = false` 买人，`true` 练人。
    pub fn for_mode(training: bool) -> Self {
        Self {
            training,
            phase: if training {
                StudPhase::Training
            } else {
                StudPhase::Menu
            },
            flow: if training {
                FlowStep::TrainGoMyTeam
            } else {
                FlowStep::BuyGoContract
            },
            paid: false,
            train_count: 0,
            configured: false,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            effects: Vec::new(),
            last_stud_screen: StudScreen::Unknown,
            stall: 0,
            rounds: 0,
            gk_left: 5,
            outfield_left: 20,
            buying_gk: true,
            acquired_counted: false,
            sort_flips: 0,
            contract_right_steps: 0,
            contract_left_steps: 0,
            list_sorted: false,
            ledger: None,
            live_tx: None,
            live_tx_deferred: false,
            skill_confirm_submitted: false,
            train_gk: false,
            train_all: false,
            train_remaining: 5,
            trained_runs: 0,
            filter_reset: false,
            position_started: false,
            position_index: 0,
            training_seek_started: false,
            training_seek_steps: 0,
            rating_step: 0,
            player_index: 0,
            skill_completed: false,
            skill_result_recorded: false,
            skill_slot_empty: false,
            slot_probe_tries: 0,
            skill_results: BTreeMap::new(),
        }
    }

    /// 训练档（`intlstudtrain`）。
    pub fn training() -> Self {
        Self::for_mode(true)
    }

    /// 绑定本地持久交易账本（生产环境由宿主注入，单测可指向临时目录）。
    pub fn with_ledger(mut self, ledger: StudLedger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// 检查账本中是否存在阻塞当前运行的未核对交易或损坏文件。
    fn check_ledger_guard(&mut self) -> Result<(), String> {
        let Some(ledger) = self.ledger.as_ref() else {
            return Ok(());
        };
        let active_id = self.live_tx.as_ref().map(|(id, _, _)| id.as_str());
        match ledger.blocking_pending_excluding(active_id) {
            Ok(None) => Ok(()),
            Ok(Some(rec)) => {
                let msg = format!(
                    "存在未核对交易（{} / {} / {} / {}），已停机防止重复扣费或耗卡；请核对游戏内结果并在界面确认解除",
                    rec.kind.label(),
                    rec.detail,
                    rec.receipt.label(),
                    rec.id
                );
                self.log("Error", format!("[种马交易保护] {msg}"));
                Err(msg)
            }
            Err(e) => {
                self.log("Error", format!("[种马交易保护] {e}"));
                Err(e)
            }
        }
    }

    fn check_buy_payment(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if self.training || (self.gk_left == 0 && self.outfield_left == 0) {
            return StepOutcome::Error("当前没有种马购买任务，已停止付款".into());
        }
        match payment_dialog_gp(ctx.ocr) {
            Some(0) => {}
            Some(gp) => {
                let msg = format!("付款确认金额为 {gp} GP（非 0GP 种马），已拒绝扣费并停机保护");
                self.log("Error", format!("[种马购买] {msg}"));
                return StepOutcome::Error(msg);
            }
            None => {
                // 淡入期间金额可能晚于标题出现。只重读，不提前建账或发键。
                self.effects.push(SideEffect::RefreshNavigation);
                return StepOutcome::Wait;
            }
        }
        if self.paid && !self.live_tx_deferred {
            return StepOutcome::Wait;
        }
        if let Some((pixels, w, h)) = ctx.frame {
            // 实机先验证焦点再提交交易。上移失败时不创建 Pending，也不在取消键上按 A。
            if !ctx.ocr.joined_contains("GP") || !ctx.ocr.joined_contains("签下") {
                self.effects.push(SideEffect::RefreshNavigation);
                return StepOutcome::Wait;
            }
            let blue = |y| bot_vision::accent_share(pixels, w, h, (0.5, y, 0.06, 0.024)) > 0.35;
            let price_focused = ctx.ocr.words.iter().any(|word| {
                (0.34..=0.68).contains(&word.x) && (0.46..=0.62).contains(&word.y)
                    && parse_gp_value(&word.text) == Some(0) && blue(word.y)
            });
            let cancel_focused = ctx.ocr.find_all("取消").iter().any(|word| {
                (0.34..=0.68).contains(&word.x) && (0.58..=0.82).contains(&word.y) && blue(word.y)
            });
            if price_focused && !cancel_focused {
                return self.submit_buy_confirm(ActionKind::Confirm);
            }
            self.effects.push(SideEffect::RefreshNavigation);
            if cancel_focused && !price_focused {
                self.log("Info", "[种马购买] 焦点在取消，向上移动后复核 0 GP 按钮");
                return StepOutcome::Act(ActionKind::Up);
            }
            return StepOutcome::Wait;
        }
        let action = if ctx.ocr.joined_contains("取消") {
            if !self.paid && self.live_tx.is_none() {
                self.log("Info", "[种马购买] 已核实 0 GP：从取消上移后确认");
            }
            ActionKind::UpConfirm
        } else {
            ActionKind::Confirm
        };
        self.submit_buy_confirm(action)
    }

    fn submit_buy_confirm(&mut self, action: ActionKind) -> StepOutcome {
        if let Some((ref id, kind, prev_action)) = self.live_tx {
            if kind == StudTxKind::Buy && self.live_tx_deferred {
                self.live_tx_deferred = false;
                let tx_id = id.clone();
                self.log("Info", format!("[种马购买] 重试暂缓的付款确认（{tx_id}）"));
                return StepOutcome::Act(prev_action);
            }
            return StepOutcome::Wait;
        }
        if self.paid {
            return StepOutcome::Wait;
        }
        if let Some(ledger) = self.ledger.as_ref() {
            let detail = if self.buying_gk {
                format!("门将种马 0GP 购买（待买 {} 名）", self.gk_left)
            } else {
                format!("外场种马 0GP 购买（待买 {} 名）", self.outfield_left)
            };
            match ledger.begin_pending(StudTxKind::Buy, detail) {
                Ok(rec) => {
                    self.live_tx = Some((rec.id.clone(), StudTxKind::Buy, action));
                    self.live_tx_deferred = false;
                    self.log("Info", format!("[种马交易] 已落盘购买记录 {}", rec.id));
                }
                Err(e) => {
                    self.log("Error", format!("[种马交易保护] {e}"));
                    return StepOutcome::Error(e);
                }
            }
        }
        self.paid = true;
        self.acquired_counted = false;
        StepOutcome::Act(action)
    }

    fn submit_train_confirm(&mut self, action: ActionKind) -> StepOutcome {
        if let Some((ref id, kind, prev_action)) = self.live_tx {
            if kind == StudTxKind::Train && self.live_tx_deferred {
                self.live_tx_deferred = false;
                let tx_id = id.clone();
                self.log("Info", format!("[种马培训] 重试暂缓的训练确认（{tx_id}）"));
                return StepOutcome::Act(prev_action);
            }
            return StepOutcome::Wait;
        }
        if self.skill_confirm_submitted {
            return StepOutcome::Wait;
        }
        if let Some(ledger) = self.ledger.as_ref() {
            let detail = format!("第 {} 名候选球员随机技巧培训", self.player_index + 1);
            match ledger.begin_pending(StudTxKind::Train, detail) {
                Ok(rec) => {
                    self.live_tx = Some((rec.id.clone(), StudTxKind::Train, action));
                    self.live_tx_deferred = false;
                    self.log("Info", format!("[种马交易] 已落盘培训记录 {}", rec.id));
                }
                Err(e) => {
                    self.log("Error", format!("[种马交易保护] {e}"));
                    return StepOutcome::Error(e);
                }
            }
        }
        self.skill_confirm_submitted = true;
        StepOutcome::Act(action)
    }

    fn confirm_live_tx(
        &mut self,
        expected_kind: StudTxKind,
        outcome: Option<&str>,
    ) -> Result<(), String> {
        let Some((tx_id, kind, _)) = self.live_tx.as_ref().cloned() else {
            return Ok(());
        };
        if kind != expected_kind {
            return Ok(());
        }
        if let Some(ledger) = self.ledger.as_ref() {
            ledger.confirm(&tx_id, outcome)?;
        }
        self.live_tx = None;
        self.live_tx_deferred = false;
        self.log("Info", format!("[种马交易] 已自动确认交易 {tx_id}"));
        Ok(())
    }

    pub fn phase(&self) -> StudPhase {
        self.phase
    }

    /// 当前是买人档还是练人档。
    pub fn is_training(&self) -> bool {
        self.training
    }

    fn log(&mut self, level: &'static str, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level,
            text: text.into(),
        });
    }

    fn emit_seq(&mut self, seq: &[ActionKind]) -> StepOutcome {
        self.queue.replace_on(self.queue_screen, seq.iter().copied());
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    fn sync_config(&mut self, cfg: &ModuleConfig) {
        if self.configured {
            return;
        }
        if cfg.stud_buy_gk > 0
            || cfg.stud_buy_outfield > 0
            || cfg.stud_skill_cards > 0
            || cfg.stud_skill_all
        {
            self.apply_config(cfg);
        }
    }

    fn prepare_next_purchase(&mut self) -> bool {
        if self.gk_left > 0 {
            self.buying_gk = true;
            true
        } else if self.outfield_left > 0 {
            self.buying_gk = false;
            true
        } else {
            false
        }
    }

    fn step_buy(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> Option<StepOutcome> {
        // 暂时回到商品详情不能解除付款门闩。获得或签下后详情才是成功凭据。
        if self.paid && screen == StudScreen::PostAcquireDetail {
            return Some(self.step_buy_acquired());
        }

        // 任何购买阶段撞见付款确认：统一走 0GP 价格守卫 + 单次门闩 + 交易落盘保护
        if screen == StudScreen::PaymentConfirm {
            self.phase = StudPhase::Payment;
            self.flow = FlowStep::BuyPayment;
            return Some(self.check_buy_payment(ctx));
        }

        match self.flow {
            FlowStep::BuyGoContract => match screen {
                StudScreen::ContractHome => {
                    self.flow = FlowStep::BuyGoNormal;
                    Some(self.step_buy_go_normal(screen, ctx))
                }
                StudScreen::ContractPlayerList => Some(self.enter_contract_player_list(screen, ctx)),
                StudScreen::MainMenu => {
                    self.phase = StudPhase::Menu;
                    if !self.prepare_next_purchase() {
                        self.phase = StudPhase::Done;
                        return Some(StepOutcome::Done("种马购买数量设定为 0，已完成".into()));
                    }
                    self.contract_right_steps = 0;
                    self.contract_left_steps = 0;
                    self.log("Info", "[种马购买] 主菜单：下×2 → 左×6 → 右×2（合约）→ A");
                    let mut seq = vec![ActionKind::Down, ActionKind::Down];
                    seq.extend(std::iter::repeat_n(ActionKind::Left, 6));
                    seq.extend([ActionKind::Right, ActionKind::Right, ActionKind::Confirm]);
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::BuyGoNormal => Some(self.step_buy_go_normal(screen, ctx)),
            FlowStep::BuySortOpen => Some(self.step_buy_sort_open(screen)),
            FlowStep::BuySortNavigate => match screen {
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuySortOpen;
                    Some(StepOutcome::Act(ActionKind::X))
                }
                StudScreen::SortPopup => {
                    self.sort_flips = 0;
                    self.log("Info", "[种马购买] 排序：上×9 归位 → 下×3 选「价格」");
                    let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
                    seq.extend(std::iter::repeat_n(ActionKind::Down, 3));
                    self.flow = FlowStep::BuySortConfirm;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::BuySortConfirm => match screen {
                StudScreen::ContractPlayerList => {
                    self.list_sorted = true;
                    self.flow = FlowStep::BuyPick;
                    Some(self.step_buy_pick(screen, ctx))
                }
                StudScreen::SortPopup => {
                    if is_sort_arrow_up(ctx.frame) == Some(false) && self.sort_flips < 2 {
                        self.sort_flips += 1;
                        self.log("Info", "[种马购买] 价格排序箭头朝下：按 Y 切为升序（0GP 优先）");
                        return Some(StepOutcome::Act(ActionKind::Y));
                    }
                    self.log("Info", "[种马购买] 已选「价格·升序」，A 应用");
                    self.list_sorted = true;
                    self.flow = FlowStep::BuySortClose;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                _ => None,
            },
            FlowStep::BuySortClose => match screen {
                StudScreen::ContractPlayerList => {
                    self.list_sorted = true;
                    self.flow = FlowStep::BuyPick;
                    Some(self.step_buy_pick(screen, ctx))
                }
                StudScreen::SortPopup => {
                    self.list_sorted = true;
                    self.flow = FlowStep::BuyPick;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::BuyPick => Some(self.step_buy_pick(screen, ctx)),
            FlowStep::BuyDetail => match screen {
                StudScreen::ContractDetail => {
                    self.phase = StudPhase::Product;
                    self.log("Info", "[种马购买] 商品详情：A 签下");
                    self.flow = FlowStep::BuyPayment;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                StudScreen::AcquiredPopup => {
                    self.flow = FlowStep::BuyAcquired;
                    Some(self.step_buy_acquired())
                }
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuyAfterList;
                    Some(self.step_buy_after_list(screen, ctx))
                }
                _ => None,
            },
            FlowStep::BuyPayment => match screen {
                StudScreen::AcquiredPopup => {
                    self.flow = FlowStep::BuyAcquired;
                    Some(self.step_buy_acquired())
                }
                StudScreen::PostAcquireDetail => {
                    if let Err(e) = self.confirm_live_tx(StudTxKind::Buy, Some("已签下（详情页确认）")) {
                        return Some(StepOutcome::Error(e));
                    }
                    self.flow = FlowStep::BuyPostAcquire;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                StudScreen::ContractDetail => {
                    self.flow = FlowStep::BuyDetail;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                _ => None,
            },
            FlowStep::BuyAcquired => match screen {
                StudScreen::AcquiredPopup => Some(self.step_buy_acquired()),
                StudScreen::PostAcquireDetail => {
                    self.flow = FlowStep::BuyAfterList;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuyAfterList;
                    Some(self.step_buy_after_list(screen, ctx))
                }
                _ => None,
            },
            FlowStep::BuyPostAcquire => match screen {
                StudScreen::PostAcquireDetail => {
                    self.log("Info", "[种马购买] 签下后详情：A 下一步返回列表");
                    self.flow = FlowStep::BuyAfterList;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                StudScreen::AcquiredPopup => Some(self.step_buy_acquired()),
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuyAfterList;
                    Some(self.step_buy_after_list(screen, ctx))
                }
                _ => None,
            },
            FlowStep::BuyAfterList => Some(self.step_buy_after_list(screen, ctx)),
            _ => None,
        }
    }

    fn enter_contract_player_list(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        if self.list_sorted || is_contract_list_zero_gp_top(ctx.ocr) {
            if !self.list_sorted {
                self.list_sorted = true;
                self.log("Info", "[种马购买] 普通球员列表已为 0GP 升序，跳过排序直接选人");
            }
            self.flow = FlowStep::BuyPick;
            self.step_buy_pick(screen, ctx)
        } else {
            self.flow = FlowStep::BuySortOpen;
            self.step_buy_sort_open(screen)
        }
    }

    fn step_buy_go_normal(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        match screen {
            StudScreen::ContractPlayerList => self.enter_contract_player_list(screen, ctx),
            StudScreen::ContractHome => {
                self.phase = StudPhase::PlayerList;
                let normal_word = ctx.ocr.merged_words().into_iter().find(|w| {
                    matches!(w.text.trim(), "普通球员" | "普通球员名单")
                        && (0.08..=0.92).contains(&w.x)
                        && (0.15..=0.65).contains(&w.y)
                });
                if let Some(w) = normal_word {
                    match detect_contract_normal_focus(ctx.frame, w.x) {
                        Some(ActionKind::Up) => {
                            self.log("Info", "[种马购买] 合约页焦点在「普通主教练」，上移到「普通球员」");
                            self.effects.push(SideEffect::RefreshNavigation);
                            StepOutcome::Act(ActionKind::Up)
                        }
                        Some(ActionKind::Right) => {
                            self.log("Info", "[种马购买] 合约页焦点仍在左侧卡片，右移到「普通球员」");
                            self.effects.push(SideEffect::RefreshNavigation);
                            StepOutcome::Act(ActionKind::Right)
                        }
                        _ => {
                            self.log("Info", "[种马购买] 合约页已定位「普通球员」，按 A 进入");
                            self.effects.push(SideEffect::RefreshNavigation);
                            StepOutcome::Act(ActionKind::Confirm)
                        }
                    }
                } else if self.contract_right_steps < 8 {
                    self.contract_right_steps += 1;
                    self.log(
                        "Info",
                        format!(
                            "[种马购买] 合约页未见「普通球员」，右移查找（第 {} 步）",
                            self.contract_right_steps
                        ),
                    );
                    self.effects.push(SideEffect::RefreshNavigation);
                    StepOutcome::Act(ActionKind::Right)
                } else if self.contract_left_steps < 8 {
                    self.contract_left_steps += 1;
                    self.log(
                        "Info",
                        format!(
                            "[种马购买] 合约页右移未见「普通球员」，左移回找（第 {} 步）",
                            self.contract_left_steps
                        ),
                    );
                    self.effects.push(SideEffect::RefreshNavigation);
                    StepOutcome::Act(ActionKind::Left)
                } else {
                    StepOutcome::Error("合约页往返查找未找到「普通球员」入口，已安全停机".into())
                }
            }
            StudScreen::MainMenu => {
                self.flow = FlowStep::BuyGoContract;
                StepOutcome::Wait
            }
            _ => StepOutcome::Wait,
        }
    }

    fn step_buy_sort_open(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::SortPopup {
            self.flow = FlowStep::BuySortNavigate;
            return StepOutcome::Wait;
        }
        if screen != StudScreen::ContractPlayerList {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        self.log("Info", "[种马购买] 普通球员列表：X 打开排序");
        self.flow = FlowStep::BuySortNavigate;
        StepOutcome::Act(ActionKind::X)
    }

    fn step_buy_pick(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        if screen != StudScreen::ContractPlayerList {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        if !self.prepare_next_purchase() {
            self.phase = StudPhase::Done;
            self.log("Success", "[种马购买] 全部种马买入完成，自动停止挂机");
            return StepOutcome::Done("种马购买已完成".into());
        }
        // 安全兜底：如果前两行明确出现非 0GP 价格，先去排序，绝不买付费球员
        if has_nonzero_top_gp(ctx.ocr) {
            self.list_sorted = false;
            self.log("Warn", "[种马购买] 列表前两行出现非 0GP 价格，重新按价格升序排序");
            self.flow = FlowStep::BuySortOpen;
            return self.step_buy_sort_open(screen);
        }
        let target_row = if self.buying_gk { 0usize } else { 1usize };
        let role_label = if self.buying_gk {
            format!("门将种马，剩余 {} 名", self.gk_left)
        } else {
            format!("外场种马，剩余 {} 名", self.outfield_left)
        };
        if let Some(focused) = detect_contract_list_focused_row(ctx.frame) {
            if focused == target_row {
                self.log(
                    "Info",
                    format!(
                        "[种马购买] 已聚焦第 {} 行（{role_label}），直接按 A 进入详情",
                        target_row + 1
                    ),
                );
                self.acquired_counted = false;
                self.flow = FlowStep::BuyDetail;
                return StepOutcome::Act(ActionKind::Confirm);
            }
            self.effects.push(SideEffect::RefreshNavigation);
            if focused < target_row {
                self.log(
                    "Info",
                    format!(
                        "[种马购买] 当前聚焦第 {} 行，下移对齐第 {} 行（{role_label}）",
                        focused + 1,
                        target_row + 1
                    ),
                );
                return StepOutcome::Act(ActionKind::Down);
            }
            self.log(
                "Info",
                format!(
                    "[种马购买] 当前聚焦第 {} 行，上移对齐第 {} 行（{role_label}）",
                    focused + 1,
                    target_row + 1
                ),
            );
            return StepOutcome::Act(ActionKind::Up);
        }

        // 无像素帧或列表已滚出前 4 行时的兜底：归顶再定位目标行
        let msg = if self.buying_gk {
            format!(
                "[种马购买] 买入门将种马（剩余 {} 名）：归顶 → 第 1 张 → A",
                self.gk_left
            )
        } else {
            format!(
                "[种马购买] 买入外场种马（剩余 {} 名）：归顶 → 下 1 格 → 第 2 张 → A",
                self.outfield_left
            )
        };
        self.log("Info", msg);
        let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
        if !self.buying_gk {
            seq.push(ActionKind::Down);
        }
        seq.push(ActionKind::Confirm);
        self.acquired_counted = false;
        self.flow = FlowStep::BuyDetail;
        self.emit_seq(&seq)
    }

    fn step_buy_acquired(&mut self) -> StepOutcome {
        let outcome_label = if self.buying_gk { "获得门将种马" } else { "获得外场种马" };
        if let Err(e) = self.confirm_live_tx(StudTxKind::Buy, Some(outcome_label)) {
            return StepOutcome::Error(e);
        }
        if self.paid && !self.acquired_counted {
            self.acquired_counted = true;
            self.effects.push(SideEffect::BatchItemCompleted);
            if self.buying_gk {
                self.gk_left = self.gk_left.saturating_sub(1);
                let left = self.gk_left;
                self.log("Success", format!("[种马购买] 门将种马 +1（剩余 {left} 名）"));
            } else {
                self.outfield_left = self.outfield_left.saturating_sub(1);
                let left = self.outfield_left;
                self.log("Success", format!("[种马购买] 外场种马 +1（剩余 {left} 名）"));
            }
        }
        self.paid = false;
        self.flow = FlowStep::BuyPostAcquire;
        StepOutcome::Act(ActionKind::Confirm)
    }

    fn step_buy_after_list(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        if screen != StudScreen::ContractPlayerList {
            if screen == StudScreen::PostAcquireDetail {
                if let Err(e) = self.confirm_live_tx(StudTxKind::Buy, Some("已签下（详情页确认）")) {
                    return StepOutcome::Error(e);
                }
                return StepOutcome::Act(ActionKind::Confirm);
            }
            if screen == StudScreen::AcquiredPopup {
                return self.step_buy_acquired();
            }
            return StepOutcome::Wait;
        }
        if self.live_tx.is_some() {
            return StepOutcome::Error(
                "存在未核对交易（返回列表时未观察到获得结果），已停机防止重复扣费".into(),
            );
        }
        if !self.prepare_next_purchase() {
            self.phase = StudPhase::Done;
            self.log("Success", "[种马购买] 全部种马买入完成，自动停止挂机");
            return StepOutcome::Done("种马购买已完成".into());
        }
        self.flow = FlowStep::BuyPick;
        self.step_buy_pick(screen, ctx)
    }

    // ---------------- 培训流 ----------------

    fn step_train(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> Option<StepOutcome> {
        match self.flow {
            FlowStep::TrainGoMyTeam => match screen {
                StudScreen::MyTeamHome => {
                    self.flow = FlowStep::TrainGoPlayers;
                    Some(self.step_train_go_players(screen))
                }
                StudScreen::SquadList => {
                    self.flow = FlowStep::TrainOpenAction;
                    Some(self.step_train_open_action(screen))
                }
                StudScreen::ActionMenu => {
                    self.flow = FlowStep::TrainOpenFilter;
                    Some(self.step_train_open_filter(screen))
                }
                StudScreen::Filter => {
                    self.flow = FlowStep::TrainFilterReset;
                    Some(self.step_train_filter_reset(screen))
                }
                StudScreen::MainMenu => {
                    self.phase = StudPhase::Menu;
                    self.log("Info", "[种马培训] 主菜单：下×2 → 左×6 → 右×1（我的球队）→ A");
                    let mut seq = vec![ActionKind::Down, ActionKind::Down];
                    seq.extend(std::iter::repeat_n(ActionKind::Left, 6));
                    seq.extend([ActionKind::Right, ActionKind::Confirm]);
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainGoPlayers => Some(self.step_train_go_players(screen)),
            FlowStep::TrainOpenAction => Some(self.step_train_open_action(screen)),
            FlowStep::TrainOpenFilter => Some(self.step_train_open_filter(screen)),
            FlowStep::TrainFilterReset => Some(self.step_train_filter_reset(screen)),
            FlowStep::TrainFilterPosition => match screen {
                StudScreen::PositionFilter => {
                    self.flow = FlowStep::TrainPositionSelect;
                    Some(self.step_train_position_select(screen))
                }
                StudScreen::Filter => {
                    self.log("Info", "[种马培训] 筛选：上×9 归位 → 下×3（最佳位置）→ A");
                    let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
                    seq.extend(std::iter::repeat_n(ActionKind::Down, 3));
                    seq.push(ActionKind::Confirm);
                    self.flow = FlowStep::TrainPositionSelect;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainPositionSelect => Some(self.step_train_position_select(screen)),
            FlowStep::TrainFilterTraining => match screen {
                StudScreen::TrainingFilter => {
                    self.flow = FlowStep::TrainTrainingSelect;
                    Some(self.step_train_training_select(screen, ctx))
                }
                StudScreen::Filter => {
                    self.log("Info", "[种马培训] 筛选：上×9 归位 → 下×9（培育）→ A");
                    let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
                    seq.extend(std::iter::repeat_n(ActionKind::Down, 9));
                    seq.push(ActionKind::Confirm);
                    self.flow = FlowStep::TrainTrainingSelect;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainTrainingSelect => Some(self.step_train_training_select(screen, ctx)),
            FlowStep::TrainTrainingConfirm => match screen {
                StudScreen::Filter => {
                    self.training_seek_started = false;
                    self.flow = FlowStep::TrainFilterRating;
                    Some(StepOutcome::Wait)
                }
                StudScreen::TrainingFilter => {
                    self.training_seek_started = false;
                    self.flow = FlowStep::TrainFilterRating;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::TrainFilterRating => match screen {
                StudScreen::RatingFilter => {
                    self.flow = FlowStep::TrainRatingSelect;
                    Some(self.step_train_rating_select(screen))
                }
                StudScreen::Filter => {
                    self.log("Info", "[种马培训] 筛选：上×9 归位 → 下×10（球员评价）→ A");
                    let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
                    seq.extend(std::iter::repeat_n(ActionKind::Down, 10));
                    seq.push(ActionKind::Confirm);
                    self.rating_step = 0;
                    self.flow = FlowStep::TrainRatingSelect;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainRatingSelect => Some(self.step_train_rating_select(screen)),
            FlowStep::TrainFilterComplete => match screen {
                StudScreen::SquadList => {
                    self.flow = FlowStep::TrainApplied;
                    Some(self.step_train_applied(screen, ctx))
                }
                StudScreen::Filter => {
                    self.log("Info", "[种马培训] 筛选完成：下×20 直达「完成」→ A 应用");
                    let mut seq: Vec<ActionKind> =
                        std::iter::repeat_n(ActionKind::Down, 20).collect();
                    seq.push(ActionKind::Confirm);
                    self.flow = FlowStep::TrainApplied;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainApplied => Some(self.step_train_applied(screen, ctx)),
            FlowStep::TrainPickPlayer => match screen {
                StudScreen::TrainingPlayerDetail => {
                    self.flow = FlowStep::TrainPlayerDetail;
                    Some(StepOutcome::Act(ActionKind::X))
                }
                StudScreen::SquadList => {
                    self.phase = StudPhase::PlayerList;
                    self.skill_result_recorded = false;
                    self.skill_slot_empty = false;
                    self.skill_completed = false;
                    self.slot_probe_tries = 0;
                    let idx = self.player_index;
                    self.log(
                        "Info",
                        format!("[种马培训] 打开第 {} 名候选种马球员", idx + 1),
                    );
                    let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
                    seq.extend(std::iter::repeat_n(ActionKind::Down, idx as usize));
                    seq.push(ActionKind::Confirm);
                    self.flow = FlowStep::TrainPlayerDetail;
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::TrainPlayerDetail => match screen {
                StudScreen::PlayerActions => {
                    self.flow = FlowStep::TrainPlayerActions;
                    Some(self.step_train_player_actions())
                }
                StudScreen::TrainingPlayerDetail => {
                    self.phase = StudPhase::Training;
                    self.log("Info", "[种马培训] 球员详情：X 打开球员动作");
                    self.flow = FlowStep::TrainPlayerActions;
                    Some(StepOutcome::Act(ActionKind::X))
                }
                StudScreen::SquadList => {
                    self.flow = FlowStep::TrainPickPlayer;
                    Some(StepOutcome::Wait)
                }
                _ => None,
            },
            FlowStep::TrainPlayerActions => match screen {
                StudScreen::SkillTraining => {
                    self.flow = FlowStep::TrainSkillPage;
                    Some(self.step_train_skill_page(ctx))
                }
                StudScreen::PlayerActions => Some(self.step_train_player_actions()),
                StudScreen::TrainingPlayerDetail => Some(StepOutcome::Act(ActionKind::X)),
                _ => None,
            },
            FlowStep::TrainSkillPage => match screen {
                StudScreen::SkillItemSelect => {
                    self.flow = FlowStep::TrainSkillItem;
                    Some(self.step_train_skill_item())
                }
                StudScreen::SkillTraining => Some(self.step_train_skill_page(ctx)),
                _ => None,
            },
            FlowStep::TrainSkillItem => match screen {
                StudScreen::SkillConfirm => {
                    self.flow = FlowStep::TrainSkillConfirm;
                    self.phase = StudPhase::SkillTraining;
                    Some(self.submit_train_confirm(ActionKind::UpConfirm))
                }
                StudScreen::SkillItemSelect => Some(self.step_train_skill_item()),
                _ => None,
            },
            FlowStep::TrainSkillConfirm => match screen {
                StudScreen::SkillResult => {
                    self.flow = FlowStep::TrainSkillResult;
                    Some(self.step_train_skill_result(ctx.ocr))
                }
                StudScreen::SkillConfirm => {
                    self.phase = StudPhase::SkillTraining;
                    if !self.skill_confirm_submitted && self.live_tx.is_none() {
                        self.log("Info", "[种马培训] 执行训练课：上移焦点 → A 确认");
                    }
                    let out = self.submit_train_confirm(ActionKind::UpConfirm);
                    if matches!(out, StepOutcome::Act(_)) {
                        self.flow = FlowStep::TrainSkillResult;
                    }
                    Some(out)
                }
                _ => None,
            },
            FlowStep::TrainSkillResult => match screen {
                StudScreen::SkillResult => Some(self.step_train_skill_result(ctx.ocr)),
                StudScreen::SkillTraining => {
                    self.flow = FlowStep::TrainSkillBackDetail;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::TrainSkillBackPage => match screen {
                StudScreen::TrainingPlayerDetail => {
                    self.flow = FlowStep::TrainSkillBackList;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                StudScreen::SkillResult => Some(self.step_train_skill_result(ctx.ocr)),
                StudScreen::SkillTraining | StudScreen::PlayerActions => {
                    self.flow = FlowStep::TrainSkillBackDetail;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::TrainSkillBackDetail => match screen {
                StudScreen::SquadList => {
                    self.flow = FlowStep::TrainSkillBackList;
                    Some(self.step_train_back_list())
                }
                StudScreen::TrainingPlayerDetail
                | StudScreen::SkillTraining
                | StudScreen::PlayerActions => {
                    self.flow = FlowStep::TrainSkillBackList;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::TrainSkillBackList => match screen {
                StudScreen::SquadList => Some(self.step_train_back_list()),
                StudScreen::TrainingPlayerDetail | StudScreen::SkillTraining => {
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn step_train_go_players(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::SquadList {
            self.flow = FlowStep::TrainOpenAction;
            return self.step_train_open_action(screen);
        }
        if screen != StudScreen::MyTeamHome {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        self.log("Info", "[种马培训] 我的球队：左×9 归位 → 右×1（球员）→ A");
        let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Left, 9).collect();
        seq.extend([ActionKind::Right, ActionKind::Confirm]);
        self.flow = FlowStep::TrainOpenAction;
        self.emit_seq(&seq)
    }

    fn step_train_open_action(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::ActionMenu {
            self.flow = FlowStep::TrainOpenFilter;
            return self.step_train_open_filter(screen);
        }
        if screen != StudScreen::SquadList {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        self.log("Info", "[种马培训] 全部球员：X 打开动作侧栏");
        self.flow = FlowStep::TrainOpenFilter;
        StepOutcome::Act(ActionKind::X)
    }

    fn step_train_open_filter(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::Filter {
            self.flow = FlowStep::TrainFilterReset;
            return self.step_train_filter_reset(screen);
        }
        if screen != StudScreen::ActionMenu {
            return StepOutcome::Wait;
        }
        self.log("Info", "[种马培训] 动作侧栏：下×2（筛选）→ A");
        self.flow = FlowStep::TrainFilterReset;
        self.emit_seq(&[ActionKind::Down, ActionKind::Down, ActionKind::Confirm])
    }

    fn step_train_filter_reset(&mut self, screen: StudScreen) -> StepOutcome {
        if screen != StudScreen::Filter {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        if !self.filter_reset {
            self.filter_reset = true;
            self.log("Info", "[种马培训] 筛选页：Y 重设筛选条件");
            return StepOutcome::Act(ActionKind::Y);
        }
        self.flow = if self.train_gk {
            FlowStep::TrainFilterTraining
        } else {
            FlowStep::TrainFilterPosition
        };
        StepOutcome::Wait
    }

    fn step_train_position_select(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::Filter {
            self.position_started = false;
            self.flow = FlowStep::TrainFilterTraining;
            return StepOutcome::Wait;
        }
        if screen != StudScreen::PositionFilter {
            return StepOutcome::Wait;
        }
        if !self.position_started {
            self.position_started = true;
            self.position_index = 0;
            self.log("Info", "[种马培训] 最佳位置：归顶跳过 GK，勾选其余 12 类外场位置");
            let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
            for _ in 0..12 {
                seq.push(ActionKind::Down);
                seq.push(ActionKind::Confirm);
            }
            seq.push(ActionKind::Back);
            self.position_index = 12;
            self.flow = FlowStep::TrainFilterTraining;
            return self.emit_seq(&seq);
        }
        self.position_started = false;
        self.flow = FlowStep::TrainFilterTraining;
        StepOutcome::Act(ActionKind::Back)
    }

    fn step_train_training_select(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        if screen == StudScreen::Filter {
            self.training_seek_started = false;
            self.flow = FlowStep::TrainFilterRating;
            return StepOutcome::Wait;
        }
        if screen != StudScreen::TrainingFilter {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::Training;
        // 无像素帧（单测环境）保持原单步 Confirm 语义
        if ctx.frame.is_none() {
            self.flow = FlowStep::TrainTrainingConfirm;
            return StepOutcome::Act(ActionKind::Confirm);
        }
        if !self.training_seek_started {
            self.training_seek_started = true;
            self.training_seek_steps = 0;
            let seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
            return self.emit_seq(&seq);
        }
        if let Some(row) = selected_right_row_text(ctx.ocr, ctx.frame) {
            if row.contains("未完成培育") {
                self.log("Info", "[种马培训] 培育：已选中「未完成培育」→ A");
                self.flow = FlowStep::TrainTrainingConfirm;
                return StepOutcome::Act(ActionKind::Confirm);
            }
        }
        self.training_seek_steps += 1;
        if self.training_seek_steps > 15 {
            self.log("Warn", "[种马培训] 未定位到「未完成培育」高亮行，B 返回继续");
            self.training_seek_started = false;
            self.flow = FlowStep::TrainFilterRating;
            return StepOutcome::Act(ActionKind::Back);
        }
        StepOutcome::Act(ActionKind::Down)
    }

    fn step_train_rating_select(&mut self, screen: StudScreen) -> StepOutcome {
        if screen == StudScreen::Filter {
            self.rating_step = 0;
            self.flow = FlowStep::TrainFilterComplete;
            return StepOutcome::Wait;
        }
        if screen != StudScreen::RatingFilter {
            return StepOutcome::Wait;
        }
        if self.rating_step == 0 {
            self.rating_step = 1;
            self.log("Info", "[种马培训] 球员评价：归顶 → 下×4（1 星最低评价）→ A → B");
            let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
            seq.extend(std::iter::repeat_n(ActionKind::Down, 4));
            seq.push(ActionKind::Confirm);
            seq.push(ActionKind::Back);
            self.flow = FlowStep::TrainFilterComplete;
            return self.emit_seq(&seq);
        }
        self.rating_step = 0;
        self.flow = FlowStep::TrainFilterComplete;
        StepOutcome::Act(ActionKind::Back)
    }

    fn step_train_applied(
        &mut self,
        screen: StudScreen,
        ctx: &ModuleContext<'_>,
    ) -> StepOutcome {
        if screen == StudScreen::Filter {
            let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Down, 8).collect();
            seq.push(ActionKind::Confirm);
            return self.emit_seq(&seq);
        }
        if screen != StudScreen::SquadList {
            return StepOutcome::Wait;
        }
        if self.train_all {
            let visible = read_visible_player_count(ctx.ocr).unwrap_or(50).min(50);
            self.train_remaining = visible;
        } else if let Some(visible) = read_visible_player_count(ctx.ocr) {
            if visible < self.train_remaining {
                self.train_remaining = visible;
            }
        }
        if self.train_remaining == 0 {
            self.phase = StudPhase::Done;
            self.log("Warn", "[种马培训] 筛选后没有可培训的种马球员，本次运行结束");
            return StepOutcome::Done("筛选后无可培训种马".into());
        }
        let rem = self.train_remaining;
        self.log("Info", format!("[种马培训] 筛选已就绪，开始培训（目标 {rem} 名）"));
        self.flow = FlowStep::TrainPickPlayer;
        self.step_train(screen, ctx).unwrap_or(StepOutcome::Wait)
    }

    fn step_train_player_actions(&mut self) -> StepOutcome {
        self.phase = StudPhase::Training;
        self.log("Info", "[种马培训] 球员动作：上×9 归位 → 下×2（技巧训练）→ A");
        let mut seq: Vec<ActionKind> = std::iter::repeat_n(ActionKind::Up, 9).collect();
        seq.extend([ActionKind::Down, ActionKind::Down, ActionKind::Confirm]);
        self.flow = FlowStep::TrainSkillPage;
        self.emit_seq(&seq)
    }

    fn step_train_skill_page(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        self.phase = StudPhase::SkillTraining;
        if !self.skill_slot_empty {
            self.skill_slot_empty = has_empty_skill_slot(ctx.frame);
            if !self.skill_slot_empty {
                self.slot_probe_tries += 1;
                if self.slot_probe_tries <= 3 {
                    return StepOutcome::Wait;
                }
                let counts = skill_slot_blue_counts(ctx.frame);
                self.log(
                    "Warn",
                    format!(
                        "[种马培训] 5 个附加技巧槽均已满（蓝像素={counts:?}）：B 退出换下一名"
                    ),
                );
                self.flow = FlowStep::TrainSkillBackDetail;
                return StepOutcome::Act(ActionKind::Back);
            }
        }
        self.log("Info", "[种马培训] 检测到空技巧槽（蓝色加号），A 选择训练物品");
        self.flow = FlowStep::TrainSkillItem;
        StepOutcome::Act(ActionKind::Confirm)
    }

    fn step_train_skill_item(&mut self) -> StepOutcome {
        self.phase = StudPhase::SkillTraining;
        self.log("Info", "[种马培训] 选择物品：上 → 右（随机技巧代币）→ A");
        self.flow = FlowStep::TrainSkillConfirm;
        self.emit_seq(&[ActionKind::Up, ActionKind::Right, ActionKind::Confirm])
    }

    fn step_train_skill_result(&mut self, ocr: &OcrResult) -> StepOutcome {
        self.phase = StudPhase::SkillTraining;
        let skill = read_skill_result_name(ocr).unwrap_or_else(|| "未知技巧".into());
        if let Err(e) = self.confirm_live_tx(StudTxKind::Train, Some(&skill)) {
            return StepOutcome::Error(e);
        }
        self.skill_confirm_submitted = false;
        if !self.skill_result_recorded {
            self.skill_result_recorded = true;
            self.skill_completed = true;
            *self.skill_results.entry(skill.clone()).or_insert(0) += 1;
            let runs = self.trained_runs + 1;
            self.log(
                "Success",
                format!("[种马培训] 获得技巧：{skill}（累计消耗随机道具 {runs} 个）"),
            );
        }
        self.flow = FlowStep::TrainSkillBackPage;
        StepOutcome::Act(ActionKind::Confirm)
    }

    fn step_train_back_list(&mut self) -> StepOutcome {
        if self.live_tx.is_some() {
            return StepOutcome::Error(
                "存在未核对交易（返回球员列表时未观察到训练结果），已停机防止重复耗卡".into(),
            );
        }
        self.skill_confirm_submitted = false;
        self.player_index = self.player_index.saturating_add(1);
        if self.skill_completed {
            self.trained_runs = self.trained_runs.saturating_add(1);
            self.train_remaining = self.train_remaining.saturating_sub(1);
        }
        self.skill_completed = false;
        if self.train_remaining == 0 {
            self.phase = StudPhase::Done;
            let summary = if self.skill_results.is_empty() {
                "未识别到技巧名".to_string()
            } else {
                self.skill_results
                    .iter()
                    .map(|(k, v)| format!("{k}×{v}"))
                    .collect::<Vec<_>>()
                    .join("；")
            };
            let runs = self.trained_runs;
            self.log(
                "Success",
                format!("[种马培训] 培训全部完成：共消耗随机道具 {runs} 个；{summary}"),
            );
            return StepOutcome::Done(format!("种马培训完成（消耗 {runs} 张技能卡）"));
        }
        self.flow = FlowStep::TrainPickPlayer;
        StepOutcome::Wait
    }
}

impl Scenario for Stud {
    fn invalidate_plan(&mut self) {
        self.queue.clear();
        // 不再重发暂缓的确认，盘上的未核对记录仍阻止重复交易。
        if self.live_tx_deferred {
            self.live_tx_deferred = false;
            self.live_tx = None;
        }
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: ActionReceipt) {
        self.queue.on_receipt(action, receipt);
        if let Some((tx_id, _, expected_action)) = self.live_tx.as_ref().cloned() {
            if action == expected_action {
                let mapped = match receipt {
                    ActionReceipt::Sent => {
                        self.live_tx_deferred = false;
                        StudTxReceipt::Sent
                    }
                    ActionReceipt::Deferred => {
                        self.live_tx_deferred = true;
                        StudTxReceipt::Deferred
                    }
                    ActionReceipt::Failed => {
                        self.live_tx_deferred = false;
                        StudTxReceipt::Failed
                    }
                    ActionReceipt::Invalidated => {
                        self.live_tx_deferred = false;
                        StudTxReceipt::Invalidated
                    }
                };
                if let Some(ledger) = self.ledger.as_ref() {
                    if let Err(e) = ledger.update_receipt(&tx_id, mapped) {
                        self.log("Warn", format!("[种马交易] 回执写盘失败：{e}"));
                    }
                }
            }
        }
    }

    fn on_game_restarted(&mut self, _success: bool) {
        // 游戏重启后清空当前会话内 in-flight 句柄：若盘上仍有 Pending 交易，下一拍立即 fail-closed 停机。
        self.live_tx = None;
        self.live_tx_deferred = false;
        self.skill_confirm_submitted = false;
    }

    fn id(&self) -> &'static str {
        if self.training {
            ids::INTL_STUD_TRAIN
        } else {
            ids::INTL_STUD_BUY
        }
    }

    fn in_match(&self) -> bool {
        false
    }

    fn apply_config(&mut self, cfg: &ModuleConfig) {
        self.configured = true;
        self.gk_left = cfg.stud_buy_gk.min(999);
        self.outfield_left = cfg.stud_buy_outfield.min(999);
        self.buying_gk = self.gk_left > 0;
        self.train_gk = cfg.stud_train_gk;
        self.train_all = cfg.stud_skill_all;
        self.train_remaining = if cfg.stud_skill_all {
            50
        } else {
            cfg.stud_skill_cards.min(999)
        };
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    fn reset(&mut self) {
        self.phase = if self.training {
            StudPhase::Training
        } else {
            StudPhase::Menu
        };
        self.flow = if self.training {
            FlowStep::TrainGoMyTeam
        } else {
            FlowStep::BuyGoContract
        };
        self.paid = false;
        self.train_count = 0;
        self.live_tx = None;
        self.live_tx_deferred = false;
        self.skill_confirm_submitted = false;
        self.queue.clear();
        self.effects.clear();
        self.last_stud_screen = StudScreen::Unknown;
        self.stall = 0;
        self.rounds = 0;
        self.acquired_counted = false;
        self.sort_flips = 0;
        self.contract_right_steps = 0;
        self.contract_left_steps = 0;
        self.list_sorted = false;
        self.filter_reset = false;
        self.position_started = false;
        self.position_index = 0;
        self.training_seek_started = false;
        self.training_seek_steps = 0;
        self.rating_step = 0;
        self.player_index = 0;
        self.skill_completed = false;
        self.skill_result_recorded = false;
        self.skill_slot_empty = false;
        self.slot_probe_tries = 0;
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if let Err(e) = self.check_ledger_guard() {
            return StepOutcome::Error(e);
        }

        if self.phase == StudPhase::Done {
            return StepOutcome::Done("种马流程已完成".into());
        }

        if let Some(reason) = check_stop(ctx) {
            self.phase = StudPhase::Done;
            return StepOutcome::Done(reason);
        }

        self.queue_screen = ctx.screen;
        self.sync_config(&ctx.config);

        if let Some(a) = self.queue.peek_for(self.queue_screen) {
            return StepOutcome::Act(a);
        }

        self.rounds = self.rounds.saturating_add(1);
        if self.rounds > MAX_ROUNDS {
            return StepOutcome::Error("种马流程总轮数超限，已安全中止".into());
        }

        let stud_screen = classify_stud_screen(ctx.ocr);
        if stud_screen != StudScreen::Unknown {
            if stud_screen != self.last_stud_screen {
                self.last_stud_screen = stud_screen;
                self.stall = 0;
            } else {
                self.stall = self.stall.saturating_add(1);
                if self.stall > MAX_STALL {
                    return StepOutcome::Error(format!(
                        "种马流程在「{}」停留超限，已安全中止",
                        stud_screen.label()
                    ));
                }
            }

            let routed = if self.training {
                self.step_train(stud_screen, ctx)
            } else {
                self.step_buy(stud_screen, ctx)
            };
            if let Some(out) = routed {
                return out;
            }
        }

        // 局部截图 / 单词特征兜底（兼容 `layout_stud` 13 页表与通用词表）
        let page = crate::layout_stud::detect_page(ctx.ocr)
            .or_else(|| match_rule(pages::STUD, ctx.ocr));

        match page {
            Some("付款确认") | Some("签下确认") => {
                self.phase = StudPhase::Payment;
                self.check_buy_payment(ctx)
            }
            Some("商品详情") => {
                self.phase = StudPhase::Product;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("获得确认") if !self.training => self.step_buy_acquired(),
            Some("获得确认") => StepOutcome::Act(ActionKind::Confirm),
            Some("主菜单") => {
                self.phase = StudPhase::Menu;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("合约主页") | Some("球员列表") | Some("我的球队") | Some("球员筛选") => {
                self.phase = StudPhase::PlayerList;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("排序弹窗") => StepOutcome::Act(ActionKind::Confirm),
            Some("球员动作") | Some("培育状态") => {
                self.phase = StudPhase::Training;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("技巧训练") => {
                self.phase = StudPhase::SkillTraining;
                if self.train_count >= 5 {
                    return StepOutcome::Act(ActionKind::AdvanceResult);
                }
                self.train_count = self.train_count.saturating_add(1);
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("物品选择") => {
                self.phase = StudPhase::SkillTraining;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("技巧确认") => {
                self.phase = StudPhase::SkillTraining;
                let action = if ctx.ocr.contains("取消") {
                    ActionKind::UpConfirm
                } else {
                    ActionKind::Confirm
                };
                self.submit_train_confirm(action)
            }
            Some("技巧结果") => {
                if let Err(e) = self.confirm_live_tx(StudTxKind::Train, Some("技巧训练结果")) {
                    return StepOutcome::Error(e);
                }
                self.skill_confirm_submitted = false;
                StepOutcome::Act(ActionKind::AdvanceResult)
            }
            _ => {
                if ctx.screen == Screen::FullTime {
                    StepOutcome::Act(ActionKind::AdvanceResult)
                } else {
                    StepOutcome::Wait
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deferred_retries_head_and_page_change_drops_plan() {
        let mut m = Stud::new();
        assert_eq!(m.emit_seq(&[ActionKind::Up, ActionKind::Confirm]), StepOutcome::Act(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Deferred);
        assert_eq!(m.queue.peek_for(m.queue_screen), Some(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        let _ = m.step(&ctx(&ocr(&[]), Screen::HasConfirm));
        assert!(m.queue.is_empty());
    }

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

    fn ctx<'a>(o: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr: o,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: ModuleConfig::default(),
        }
    }

    #[test]
    fn id_matches_catalog() {
        assert_eq!(Stud::new().id(), ids::INTL_STUD_BUY);
        assert_eq!(Stud::new().meta().name, "种马购买");
        assert_eq!(Stud::training().id(), ids::INTL_STUD_TRAIN);
        assert_eq!(Stud::training().meta().name, "种马培训");
    }

    #[test]
    fn contract_targets_normal_players_and_never_the_pack() {
        let mut buy = Stud::new();
        let pack = ocr_layout(&[
            ("合约", 0.09, 0.11),
            ("特殊球员名单", 0.18, 0.72),
            ("组合包", 0.48, 0.72),
            ("可自定义物品", 0.78, 0.72),
        ]);
        // 初始未露出「普通球员」时必须右移滚动，绝不误按确认进组合包或特殊球员名单
        assert_eq!(
            buy.step_buy_go_normal(StudScreen::ContractHome, &ctx(&pack, Screen::MainMenu)),
            StepOutcome::Act(ActionKind::Right)
        );
        let normal = ocr_layout(&[
            ("合约", 0.09, 0.11),
            ("组合包", 0.18, 0.72),
            ("可自定义物品", 0.48, 0.72),
            ("普通球员", 0.78, 0.36),
            ("普通主教练", 0.78, 0.72),
        ]);
        assert_eq!(
            buy.step_buy_go_normal(StudScreen::ContractHome, &ctx(&normal, Screen::MainMenu)),
            StepOutcome::Act(ActionKind::Confirm)
        );
    }

    fn make_frame(w: u32, h: u32, fill: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..(w as usize * h as usize) {
            buf.extend_from_slice(&fill);
        }
        buf
    }

    fn fill_rect(buf: &mut [u8], w: u32, h: u32, rx0: f64, rx1: f64, ry0: f64, ry1: f64, bgra: [u8; 4]) {
        let x0 = ((rx0 * w as f64) as u32).min(w);
        let x1 = ((rx1 * w as f64) as u32).min(w);
        let y0 = ((ry0 * h as f64) as u32).min(h);
        let y1 = ((ry1 * h as f64) as u32).min(h);
        for y in y0..y1 {
            let row = (y * w) as usize * 4;
            for x in x0..x1 {
                let p = row + (x as usize) * 4;
                buf[p..p + 4].copy_from_slice(&bgra);
            }
        }
    }

    fn draw_border(buf: &mut [u8], w: u32, h: u32, rx0: f64, rx1: f64, ry0: f64, ry1: f64, bgra: [u8; 4]) {
        fill_rect(buf, w, h, rx0, rx1, ry0, (ry0 + 0.01).min(1.0), bgra);
        fill_rect(buf, w, h, rx0, rx1, (ry1 - 0.01).max(0.0), ry1, bgra);
        fill_rect(buf, w, h, rx0, (rx0 + 0.008).min(1.0), ry0, ry1, bgra);
        fill_rect(buf, w, h, (rx1 - 0.008).max(0.0), rx1, ry0, ry1, bgra);
    }

    #[test]
    fn contract_home_focus_probe_aligns_from_coach_or_left_card_to_normal_players() {
        let (w, h) = (640u32, 360u32);
        let o = ocr_layout(&[
            ("合约", 0.09, 0.11),
            ("可自定义物品", 0.48, 0.72),
            ("普通球员", 0.80, 0.36),
            ("普通主教练", 0.80, 0.72),
        ]);
        // 焦点落在下方「普通主教练」→ 应先 Up
        let mut frame_coach = make_frame(w, h, [20, 20, 20, 255]);
        draw_border(&mut frame_coach, w, h, 0.655, 0.945, 0.545, 0.880, [245, 245, 245, 255]);
        let c_coach = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            frame: Some((&frame_coach, w, h)),
            ..ctx(&o, Screen::MainMenu)
        };
        let mut buy = Stud::new();
        assert_eq!(buy.step_buy_go_normal(StudScreen::ContractHome, &c_coach), StepOutcome::Act(ActionKind::Up));

        // 焦点落在「普通球员」上卡 → 直接 Confirm
        let mut frame_normal = make_frame(w, h, [20, 20, 20, 255]);
        draw_border(&mut frame_normal, w, h, 0.655, 0.945, 0.175, 0.515, [245, 245, 245, 255]);
        let c_normal = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            frame: Some((&frame_normal, w, h)),
            ..ctx(&o, Screen::MainMenu)
        };
        assert_eq!(buy.step_buy_go_normal(StudScreen::ContractHome, &c_normal), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn zero_gp_sorted_list_skips_sort_and_uses_white_row_focus_for_repeat_buy() {
        let (w, h) = (640u32, 360u32);
        let list_zero = ocr_layout(&[
            ("普通球员", 0.20, 0.10),
            ("Gedeon Verlaine", 0.30, 0.24),
            ("0", 0.77, 0.26),
            ("Raquel Lombardi", 0.30, 0.41),
            ("0", 0.77, 0.43),
            ("排序", 0.30, 0.93),
            ("筛选", 0.56, 0.93),
        ]);
        // 实机 00:09：进入时第 1 行（GK）白底高亮，用户只要买 2 名外场种马（目标第 2 行）
        let mut frame_row0 = make_frame(w, h, [24, 24, 24, 255]);
        fill_rect(&mut frame_row0, w, h, 0.14, 0.87, 0.19, 0.34, [248, 248, 248, 255]);

        let mut buy = Stud::new();
        let mut mc = ModuleConfig::default();
        mc.stud_buy_gk = 0;
        mc.stud_buy_outfield = 2;
        buy.apply_config(&mc);

        // 直接跳过 X 排序，检测到第 1 行高亮而目标为第 2 行 → 单步 Down
        let c0 = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            frame: Some((&frame_row0, w, h)),
            ..ctx(&list_zero, Screen::MainMenu)
        };
        assert_eq!(buy.step(&c0), StepOutcome::Act(ActionKind::Down));

        // 实机 00:12：白底高亮移至第 2 行（Raquel Lombardi）→ 直接 Confirm 进详情（无需 Up×9）
        let mut frame_row1 = make_frame(w, h, [24, 24, 24, 255]);
        fill_rect(&mut frame_row1, w, h, 0.14, 0.87, 0.36, 0.51, [248, 248, 248, 255]);
        let c1 = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            frame: Some((&frame_row1, w, h)),
            ..ctx(&list_zero, Screen::MainMenu)
        };
        assert_eq!(buy.step(&c1), StepOutcome::Act(ActionKind::Confirm));

        // 完成第 1 次购买（详情 → 付款 → 获得 → 签下后详情）
        let detail = ocr_layout(&[("商品详情", 0.30, 0.93), ("签下", 0.90, 0.93)]);
        assert_eq!(buy.step(&ctx(&detail, Screen::MainMenu)), StepOutcome::Act(ActionKind::Confirm));
        let pay = ocr_layout(&[
            ("付款确认", 0.50, 0.36),
            ("0", 0.51, 0.54),
            ("取消", 0.50, 0.64),
        ]);
        assert_eq!(buy.step(&ctx(&pay, Screen::HasConfirm)), StepOutcome::Act(ActionKind::UpConfirm));
        let acq = ocr_layout(&[("获得: Raquel Lombardi", 0.50, 0.39), ("OK", 0.50, 0.56)]);
        assert_eq!(buy.step(&ctx(&acq, Screen::HasConfirm)), StepOutcome::Act(ActionKind::Confirm));
        let post = ocr_layout(&[
            ("球员动作", 0.30, 0.93),
            ("切换显示", 0.56, 0.93),
            ("下一步", 0.90, 0.93),
        ]);
        assert_eq!(buy.step(&ctx(&post, Screen::MainMenu)), StepOutcome::Act(ActionKind::Confirm));

        // 实机 00:24：返回列表后焦点仍在第 2 行 → 直接 1 键 Confirm 买第 2 名外场种马
        assert_eq!(buy.step(&c1), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn nonzero_gp_list_still_triggers_sort_and_payment_guard_rejects_paid_player() {
        // 列表顶部为 450,000 GP → 不跳过排序，按 X 排序
        let list_paid = ocr_layout(&[
            ("普通球员", 0.20, 0.10),
            ("450,000", 0.77, 0.26),
            ("300,000", 0.77, 0.43),
            ("排序", 0.30, 0.93),
            ("筛选", 0.56, 0.93),
        ]);
        let mut buy = Stud::new();
        assert_eq!(
            buy.step(&ctx(&list_paid, Screen::MainMenu)),
            StepOutcome::Act(ActionKind::X)
        );

        // 付款弹窗若出现非 0 GP 金额（例如 45,000），必须拒付并报错停机
        let pay_nonzero = ocr_layout(&[
            ("10,190,561", 0.86, 0.08), // 顶部钱包余额应被忽略
            ("付款确认", 0.50, 0.36),
            ("45,000", 0.51, 0.54),
            ("取消", 0.50, 0.64),
        ]);
        let out = buy.step(&ctx(&pay_nonzero, Screen::HasConfirm));
        assert!(
            matches!(out, StepOutcome::Error(ref m) if m.contains("45000") && m.contains("拒绝扣费")),
            "非 0GP 付款确认必须拒付停机，实际：{out:?}"
        );
    }

    #[test]
    fn buy_and_train_start_from_opposite_phases() {
        let buy = Stud::for_mode(false);
        assert!(!buy.is_training());
        assert_eq!(buy.phase(), StudPhase::Menu);

        let train = Stud::for_mode(true);
        assert!(train.is_training());
        assert_eq!(train.phase(), StudPhase::Training);
    }

    #[test]
    fn reset_keeps_each_mode_on_its_own_starting_phase() {
        let mut train = Stud::training();
        train.step(&ctx(&ocr(&["完全无关"]), Screen::HasConfirm));
        train.reset();
        assert_eq!(train.phase(), StudPhase::Training, "训练档复位后仍在训练侧");

        let mut buy = Stud::new();
        buy.reset();
        assert_eq!(buy.phase(), StudPhase::Menu, "购买档复位后回到菜单侧");
    }

    #[test]
    fn never_in_match() {
        assert!(!Stud::new().in_match(), "种马流程不在比赛内");
    }

    #[test]
    fn payment_moves_first_then_confirms_blue_zero_and_counts_direct_detail_once() {
        let mut buyer = Stud::new();
        buyer.apply_config(&ModuleConfig { stud_buy_outfield: 3, ..Default::default() });
        let pay = ocr_layout(&[("付款确认", 0.5, 0.35), ("使用GP签下这名球员", 0.5, 0.44),
            ("0", 0.51, 0.55), ("取消", 0.50, 0.65)]);
        let (w, h) = (640, 360);
        for (y, expected) in [(0.65, ActionKind::Up), (0.55, ActionKind::Confirm)] {
            let mut pixels = make_frame(w, h, [255; 4]);
            fill_rect(&mut pixels, w, h, 0.33, 0.67, y - 0.04, y + 0.04, [242, 151, 0, 255]);
            let c = ModuleContext { frame: Some((&pixels, w, h)), ..ctx(&pay, Screen::PaymentConfirmDialog) };
            assert_eq!(buyer.step(&c), StepOutcome::Act(expected));
            assert_eq!(buyer.paid, expected == ActionKind::Confirm);
        }
        let detail = ocr(&["下一步", "球员动作", "切换显示"]);
        for _ in 0..2 {
            assert_eq!(buyer.step(&ctx(&detail, Screen::HasConfirm)), StepOutcome::Act(ActionKind::Confirm));
            assert_eq!(buyer.outfield_left, 2);
        }
        assert_eq!(buyer.effects.iter().filter(|e| matches!(e, SideEffect::BatchItemCompleted)).count(), 1);
    }

    #[test]
    fn payment_needs_a_readable_zero_and_a_purchase_quota() {
        let mut buyer = Stud::new();
        let mut pay = ocr_layout(&[("付款确认", 0.5, 0.35), ("取消", 0.5, 0.65), ("0", 0.9, 0.07)]);
        assert_eq!(buyer.step(&ctx(&pay, Screen::PaymentConfirmDialog)), StepOutcome::Wait);
        assert!(!buyer.paid && buyer.live_tx.is_none());
        pay.words.push(OcrWord::new("0", 0.51, 0.55, 0.02, 0.03));
        buyer.apply_config(&ModuleConfig::default());
        assert!(matches!(buyer.step(&ctx(&pay, Screen::PaymentConfirmDialog)), StepOutcome::Error(_)));
        assert!(!buyer.paid);
    }

    #[test]
    fn payment_confirms_only_once() {
        let o = ocr_layout(&[("付款确认", 0.5, 0.35), ("0", 0.5, 0.55)]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(s.paid);
        assert_eq!(s.step(&c), StepOutcome::Wait, "付款只能确认一次");
    }

    #[test]
    fn payment_with_cancel_uses_up_confirm_and_resets_after_acquire() {
        let mut s = Stud::new();
        let mut cfg = ModuleConfig::default();
        cfg.stud_buy_gk = 1;
        cfg.stud_buy_outfield = 0;
        s.apply_config(&cfg);

        // 真实付款弹窗带「取消」→ 必须发 UpConfirm 从取消移到 0GP 确认
        let o_pay = ocr_layout(&[("付款确认", 0.5, 0.35), ("使用GP签下这名球员", 0.5, 0.45),
            ("0", 0.51, 0.55), ("取消", 0.5, 0.65)]);
        assert_eq!(
            s.step(&ctx(&o_pay, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        assert_eq!(s.step(&ctx(&o_pay, Screen::HasConfirm)), StepOutcome::Wait);

        // 进入「获得」弹窗：扣减剩余配额并解锁下一次付款门闩
        let o_acq = ocr(&["获得", "OK"]);
        assert_eq!(
            s.step(&ctx(&o_acq, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert!(!s.paid);

        // 回到普通球员列表：配额已归零，自动 Done 收尾
        let o_list = ocr(&["普通球员", "排序", "筛选"]);
        match s.step(&ctx(&o_list, Screen::MainMenu)) {
            StepOutcome::Done(msg) => assert!(msg.contains("已完成")),
            other => panic!("配额买完后应自动停止，实际: {other:?}"),
        }
    }

    #[test]
    fn buy_main_menu_navigates_to_contract_while_train_navigates_to_my_team() {
        let o_menu = ocr(&["游戏主菜单", "我的球队", "合约"]);
        let c = ctx(&o_menu, Screen::MainMenu);

        let mut buy = Stud::new();
        let mut buy_seq = vec![buy.step(&c)];
        while let Some(a) = buy.queue.peek_for(buy.queue_screen) {
            buy_seq.push(StepOutcome::Act(a));
        }
        // 购买：Down×2 + Left×6 + Right×2 + Confirm = 11 步
        assert_eq!(buy_seq.len(), 11);

        let mut train = Stud::training();
        let mut train_seq = vec![train.step(&c)];
        while let Some(a) = train.queue.peek_for(train.queue_screen) {
            train_seq.push(StepOutcome::Act(a));
        }
        // 培训：Down×2 + Left×6 + Right×1 + Confirm = 10 步
        assert_eq!(train_seq.len(), 10);
    }

    #[test]
    fn skill_training_limits_count() {
        let o = ocr(&["技巧训练", "执行训练课"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        for i in 0..5 {
            assert_eq!(
                s.step(&c),
                StepOutcome::Act(ActionKind::Confirm),
                "第 {} 次应确认",
                i + 1
            );
        }
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::AdvanceResult));
    }

    #[test]
    fn menu_confirms() {
        let o = ocr(&["游戏主菜单"]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(Stud::new().step(&c), StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn training_status_confirms() {
        let o = ocr(&["未完成培育"]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), StudPhase::Training);
    }

    #[test]
    fn unknown_popup_does_not_tap() {
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::HasConfirm);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Wait,
            "认不出页面时弹窗不能盲按（可能是付款确认）"
        );
    }

    #[test]
    fn unknown_menu_does_not_start_match() {
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Wait,
            "种马认不出页面时不该开赛"
        );
    }

    #[test]
    fn unknown_result_page_still_advances() {
        let o = ocr(&["完全无关的文字"]);
        let c = ctx(&o, Screen::FullTime);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult),
            "结果页可以推进"
        );
    }

    #[test]
    fn reset_clears_paid_flag() {
        let o = ocr_layout(&[("付款确认", 0.5, 0.35), ("0", 0.5, 0.55)]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();
        s.step(&c);
        assert!(s.paid);
        s.reset();
        assert!(!s.paid, "复位后应允许下一次签约");
    }

    #[test]
    fn stop_condition_applies() {
        let o = OcrResult::empty();
        let mut cfg = ModuleConfig::default();
        cfg.stop_after_matches = 1;
        let c = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen: Screen::MainMenu,
            ocr: &o,
            streak: 1,
            matches_done: 1,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        };
        let mut s = Stud::new();
        assert!(matches!(s.step(&c), StepOutcome::Done(_)));
    }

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

    #[test]
    fn detects_real_player_list_page() {
        let o = ocr_layout(&[
            ("球员", 0.073, 0.067),
            ("动作", 0.535, 0.070),
            ("等级1/39", 0.190, 0.268),
            ("排序", 0.551, 0.263),
            ("筛选", 0.551, 0.329),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), StudPhase::PlayerList);
    }

    #[test]
    fn detects_real_skill_training_page() {
        let o = ocr_layout(&[
            ("技巧训练", 0.055, 0.070),
            ("球员技巧", 0.240, 0.184),
            ("附加技巧", 0.496, 0.183),
            ("关闭", 0.885, 0.058),
        ]);
        let c = ctx(&o, Screen::MainMenu);
        let mut s = Stud::new();
        s.step(&c);
        assert_eq!(s.phase(), StudPhase::SkillTraining);
    }

    #[test]
    fn payment_page_only_confirms_once() {
        let o = ocr_layout(&[("付款确认", 0.3, 0.4), ("0", 0.5, 0.52), ("支付", 0.5, 0.6)]);
        let c = ctx(&o, Screen::HasConfirm);
        let mut s = Stud::new();

        assert_eq!(s.step(&c), StepOutcome::Act(ActionKind::Confirm));
        assert!(s.paid);
        for _ in 0..5 {
            assert_eq!(
                s.step(&c),
                StepOutcome::Wait,
                "付款确认只能按一次，重复按会重复扣款"
            );
        }
    }

    #[test]
    fn acquired_popup_confirms() {
        let o = ocr_layout(&[("获得", 0.4, 0.4), ("OK", 0.5, 0.6)]);
        let c = ctx(&o, Screen::HasConfirm);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::Confirm),
            "「获得」弹窗应按 OK 关闭"
        );
    }

    #[test]
    fn skill_result_advances() {
        let o = ocr_layout(&[("附加技巧", 0.5, 0.2), ("技巧槽", 0.5, 0.3)]);
        let c = ctx(&o, Screen::MainMenu);
        assert_eq!(
            Stud::new().step(&c),
            StepOutcome::Act(ActionKind::AdvanceResult),
            "技巧结果页应连按推进"
        );
    }

    fn temp_ledger_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "ebot-stud-scenario-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn buy_pending_blocks_restart_until_reconciled_and_confirms_on_acquired() {
        let dir = temp_ledger_dir("buy-crash");
        let ledger_path = dir.join(ledger::FILE_NAME);

        // 1. 正常提交付款前写盘 Pending，观察到「获得」后自动确认
        let mut s1 = Stud::new().with_ledger(StudLedger::open(ledger_path.clone(), Some(42)));
        let pay_ocr = ocr_layout(&[("付款确认", 0.4, 0.3), ("0", 0.51, 0.55), ("取消", 0.5, 0.7)]);
        assert_eq!(
            s1.step(&ctx(&pay_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        s1.on_action_receipt(ActionKind::UpConfirm, ActionReceipt::Sent);
        s1.invalidate_plan();
        assert_eq!(s1.ledger.as_ref().unwrap().blocking_pending().unwrap().unwrap().receipt,
            StudTxReceipt::Sent);
        assert!(StudLedger::open(ledger_path.clone(), Some(42))
            .blocking_pending()
            .unwrap()
            .is_some());

        let acq_ocr = ocr_layout(&[("获得", 0.4, 0.4), ("OK", 0.5, 0.6)]);
        assert_eq!(
            s1.step(&ctx(&acq_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert!(StudLedger::open(ledger_path.clone(), Some(42))
            .blocking_pending()
            .unwrap()
            .is_none());

        // 2. 再次提交付款后模拟异常退出（未到获得页），新实例必须返回 Error 停机，绝不返回 Act 或 Done
        assert_eq!(
            s1.step(&ctx(&pay_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        drop(s1);

        let mut s2 = Stud::new().with_ledger(StudLedger::open(ledger_path.clone(), Some(42)));
        let err = s2.step(&ctx(&pay_ocr, Screen::HasConfirm));
        assert!(
            matches!(err, StepOutcome::Error(ref m) if m.contains("未核对交易")),
            "异常退出后存在未核对交易必须 Error 停机，实际：{err:?}"
        );

        // 3. 人工核对解除后恢复正常
        let ledger = StudLedger::open(ledger_path.clone(), Some(42));
        let snap = ledger.snapshot(10).unwrap();
        assert_eq!(snap.pending.len(), 1);
        ledger
            .reconcile(
                &snap.pending[0].id,
                Some(snap.revision),
                ReconcileOutcome::ConfirmedInGame,
                None,
            )
            .unwrap();
        assert_eq!(
            s2.step(&ctx(&pay_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn train_pending_blocks_after_reset_and_deferred_does_not_duplicate() {
        let dir = temp_ledger_dir("train-crash");
        let ledger_path = dir.join(ledger::FILE_NAME);
        let ledger = StudLedger::open(ledger_path.clone(), Some(77));

        let mut s = Stud::training().with_ledger(ledger.clone());
        s.flow = FlowStep::TrainSkillConfirm;
        let confirm_ocr = ocr_layout(&[("执行训练课", 0.5, 0.4), ("取消", 0.5, 0.7)]);
        assert_eq!(
            s.step(&ctx(&confirm_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        // 引擎节流暂缓：重发同一动作但不写第二条 Pending
        s.on_action_receipt(ActionKind::UpConfirm, ActionReceipt::Deferred);
        s.flow = FlowStep::TrainSkillConfirm;
        assert_eq!(
            s.step(&ctx(&confirm_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        assert_eq!(ledger.snapshot(10).unwrap().pending.len(), 1);

        // 游戏重启 / reset 复位：盘上仍有 Pending → 下一拍立即 Error 停机
        s.on_game_restarted(true);
        let res = s.step(&ctx(&confirm_ocr, Screen::HasConfirm));
        assert!(matches!(res, StepOutcome::Error(ref m) if m.contains("未核对交易")));

        // 人工核对解除后再进入结果页确认正常推进
        let snap = ledger.snapshot(10).unwrap();
        ledger
            .reconcile_all_blocking(
                Some(snap.revision),
                ReconcileOutcome::NotExecutedInGame,
                None,
            )
            .unwrap();
        s.flow = FlowStep::TrainSkillConfirm;
        assert_eq!(
            s.step(&ctx(&confirm_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        let result_ocr = ocr_layout(&[("技巧列表", 0.3, 0.2), ("超级替补", 0.5, 0.5), ("OK", 0.5, 0.8)]);
        assert_eq!(
            s.step(&ctx(&result_ocr, Screen::HasConfirm)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert!(ledger.blocking_pending().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
