//! 种马（球员购买 + 技巧培训）完整状态机。
//! 对应正式版 C# `Stud/StudFlowController.cs`（1272 行）+ `Stud/StudTrainingBrain.cs`（275 行）。
//!
//! ## 双模块同构（`intlstudbuy` / `intlstudtrain`）
//!
//! - **购买档（`intlstudbuy`，`training = false`）**：
//!   主菜单 → 合约 → 普通球员 → `X` 排序（价格·升序，探针核验箭头朝上确保 0 GP 排首位）
//!   → 选第 1 张（门将）或第 2 张（外场）→ 签下 → 付款确认（`UpConfirm` 从「取消」移到确认，
//!   单次扣款门闩防连按）→ 获得弹窗 `A` → 签下后详情 `A` → 回列表循环直到设定数量归零。
//! - **培训档（`intlstudtrain`，`training = true`）**：
//!   主菜单 → 我的球队 → 球员 → `X` 动作 → 筛选（`Y` 重设 → 最佳位置勾选除 GK 外 12 类 →
//!   培育选「未完成培育」→ 球员评价选最低一档 1 星 → 完成应用）→ 逐名球员 → `X` 球员动作 →
//!   技巧训练（扫描 5 个附加技巧槽蓝色加号，全满自动换下一名）→ 选择随机技巧代币 →
//!   执行训练课（`UpConfirm`）→ 记录结果技巧名 → 退回列表循环直到设定数量完成。

use std::collections::BTreeMap;

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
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
        && (ocr.joined_contains_any(&["特殊球员名单", "可自定义物品"]))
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
        // 离开付款页即解除单次付款门闩，允许下一名球员正常确认付款
        if screen != StudScreen::PaymentConfirm && screen != StudScreen::Unknown {
            self.paid = false;
        }

        // 任何购买阶段撞见付款确认：统一走单次门闩保护
        if screen == StudScreen::PaymentConfirm {
            self.phase = StudPhase::Payment;
            self.flow = FlowStep::BuyPayment;
            if self.paid {
                return Some(StepOutcome::Wait);
            }
            self.paid = true;
            self.acquired_counted = false;
            // 实机弹窗带「取消」且默认焦点在下方取消，用 UpConfirm；纯局部单测无「取消」发 Confirm
            return Some(if ctx.ocr.contains("取消") {
                self.log("Info", "[种马购买] 付款确认：上移焦点（取消 → 0GP 确认）→ A");
                StepOutcome::Act(ActionKind::UpConfirm)
            } else {
                StepOutcome::Act(ActionKind::Confirm)
            });
        }

        match self.flow {
            FlowStep::BuyGoContract => match screen {
                StudScreen::ContractHome => {
                    self.flow = FlowStep::BuyGoNormal;
                    Some(self.step_buy_go_normal(screen, ctx.ocr))
                }
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuySortOpen;
                    Some(self.step_buy_sort_open(screen))
                }
                StudScreen::MainMenu => {
                    self.phase = StudPhase::Menu;
                    if !self.prepare_next_purchase() {
                        self.phase = StudPhase::Done;
                        return Some(StepOutcome::Done("种马购买数量设定为 0，已完成".into()));
                    }
                    self.log("Info", "[种马购买] 主菜单：下×2 → 左×6 → 右×2（合约）→ A");
                    let mut seq = vec![ActionKind::Down, ActionKind::Down];
                    seq.extend(std::iter::repeat_n(ActionKind::Left, 6));
                    seq.extend([ActionKind::Right, ActionKind::Right, ActionKind::Confirm]);
                    Some(self.emit_seq(&seq))
                }
                _ => None,
            },
            FlowStep::BuyGoNormal => Some(self.step_buy_go_normal(screen, ctx.ocr)),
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
                    self.flow = FlowStep::BuyPick;
                    Some(self.step_buy_pick(screen))
                }
                StudScreen::SortPopup => {
                    if is_sort_arrow_up(ctx.frame) == Some(false) && self.sort_flips < 2 {
                        self.sort_flips += 1;
                        self.log("Info", "[种马购买] 价格排序箭头朝下：按 Y 切为升序（0GP 优先）");
                        return Some(StepOutcome::Act(ActionKind::Y));
                    }
                    self.log("Info", "[种马购买] 已选「价格·升序」，A 应用");
                    self.flow = FlowStep::BuySortClose;
                    Some(StepOutcome::Act(ActionKind::Confirm))
                }
                _ => None,
            },
            FlowStep::BuySortClose => match screen {
                StudScreen::ContractPlayerList => {
                    self.flow = FlowStep::BuyPick;
                    Some(self.step_buy_pick(screen))
                }
                StudScreen::SortPopup => {
                    self.flow = FlowStep::BuyPick;
                    Some(StepOutcome::Act(ActionKind::Back))
                }
                _ => None,
            },
            FlowStep::BuyPick => Some(self.step_buy_pick(screen)),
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
                    Some(self.step_buy_after_list(screen))
                }
                _ => None,
            },
            FlowStep::BuyPayment => match screen {
                StudScreen::AcquiredPopup => {
                    self.flow = FlowStep::BuyAcquired;
                    Some(self.step_buy_acquired())
                }
                StudScreen::PostAcquireDetail => {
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
                    Some(self.step_buy_after_list(screen))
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
                    Some(self.step_buy_after_list(screen))
                }
                _ => None,
            },
            FlowStep::BuyAfterList => Some(self.step_buy_after_list(screen)),
            _ => None,
        }
    }

    fn step_buy_go_normal(&mut self, screen: StudScreen, ocr: &OcrResult) -> StepOutcome {
        match screen {
            StudScreen::ContractPlayerList => {
                self.flow = FlowStep::BuySortOpen;
                self.step_buy_sort_open(screen)
            }
            StudScreen::ContractHome => {
                self.phase = StudPhase::PlayerList;
                // 卡片顺序会随活动变动，仅点击明确的普通球员入口。
                if self.stall % 5 == 0 {
                    if let Some(w) = ocr.merged_words().into_iter().find(|w|
                        matches!(w.text.trim(), "普通球员" | "普通球员名单")
                        && (0.15..0.9).contains(&w.y)) {
                        self.log("Info", "[种马购买] 点击普通球员入口，等待列表核验");
                        self.effects.push(SideEffect::Click {
                            x: w.x, y: w.y, hold_ms: 70, foreground: false,
                        });
                    } else {
                        self.log("Warn", "[种马购买] 未找到普通球员入口，等待重新识别");
                    }
                }
                StepOutcome::Wait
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

    fn step_buy_pick(&mut self, screen: StudScreen) -> StepOutcome {
        if screen != StudScreen::ContractPlayerList {
            return StepOutcome::Wait;
        }
        self.phase = StudPhase::PlayerList;
        if !self.prepare_next_purchase() {
            self.phase = StudPhase::Done;
            self.log("Success", "[种马购买] 全部种马买入完成，自动停止挂机");
            return StepOutcome::Done("种马购买已完成".into());
        }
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
        if !self.acquired_counted {
            self.acquired_counted = true;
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

    fn step_buy_after_list(&mut self, screen: StudScreen) -> StepOutcome {
        if screen != StudScreen::ContractPlayerList {
            if screen == StudScreen::PostAcquireDetail {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            if screen == StudScreen::AcquiredPopup {
                return self.step_buy_acquired();
            }
            return StepOutcome::Wait;
        }
        if !self.prepare_next_purchase() {
            self.phase = StudPhase::Done;
            self.log("Success", "[种马购买] 全部种马买入完成，自动停止挂机");
            return StepOutcome::Done("种马购买已完成".into());
        }
        self.flow = FlowStep::BuyPick;
        self.step_buy_pick(screen)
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
                    Some(StepOutcome::Act(ActionKind::UpConfirm))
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
                    self.log("Info", "[种马培训] 执行训练课：上移焦点 → A 确认");
                    self.flow = FlowStep::TrainSkillResult;
                    Some(StepOutcome::Act(ActionKind::UpConfirm))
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
        if !self.skill_result_recorded {
            self.skill_result_recorded = true;
            self.skill_completed = true;
            let skill = read_skill_result_name(ocr).unwrap_or_else(|| "未知技巧".into());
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
    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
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
        self.queue.clear();
        self.effects.clear();
        self.last_stud_screen = StudScreen::Unknown;
        self.stall = 0;
        self.rounds = 0;
        self.acquired_counted = false;
        self.sort_flips = 0;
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
                if self.paid {
                    return StepOutcome::Wait;
                }
                self.paid = true;
                if ctx.ocr.contains("取消") {
                    StepOutcome::Act(ActionKind::UpConfirm)
                } else {
                    StepOutcome::Act(ActionKind::Confirm)
                }
            }
            Some("商品详情") => {
                self.phase = StudPhase::Product;
                StepOutcome::Act(ActionKind::Confirm)
            }
            Some("获得确认") => {
                self.paid = false;
                StepOutcome::Act(ActionKind::Confirm)
            }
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
                if ctx.ocr.contains("取消") {
                    StepOutcome::Act(ActionKind::UpConfirm)
                } else {
                    StepOutcome::Act(ActionKind::Confirm)
                }
            }
            Some("技巧结果") => StepOutcome::Act(ActionKind::AdvanceResult),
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
        let pack = ocr(&["组合包"]);
        assert_eq!(buy.step_buy_go_normal(StudScreen::ContractHome, &pack), StepOutcome::Wait);
        assert!(!buy.take_effects().iter().any(|x| matches!(x, SideEffect::Click { .. })));
        let normal = ocr(&["普通球员"]);
        buy.step_buy_go_normal(StudScreen::ContractHome, &normal);
        assert!(buy.take_effects().iter().any(|x| matches!(x, SideEffect::Click { .. })));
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
    fn payment_confirms_only_once() {
        let o = ocr(&["付款确认"]);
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
        let o_pay = ocr(&["付款确认", "使用GP签下这名球员", "取消"]);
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
        let o = ocr(&["付款确认"]);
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
        let o = ocr_layout(&[("付款确认", 0.3, 0.4), ("支付", 0.5, 0.6)]);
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
}
