//! 我的联赛「道具购买」子流程。对应正式版 `MyLeagueScenario.HandlePurchaseAsync`
//! （`src/EfootballBot/Core/Bot/Scenarios/MyLeague/MyLeagueScenario.cs:890-1160`）。
//!
//! # 为什么要有这一份，而不是继续用 `items.rs` 的固定行号
//!
//! `items.rs` 上半部分是本仓库早期的自创实现：它假设「我的联赛物品」页行序永远
//! 固定（第 1~3 行状态、第 4~6 行经验、第 13 行教练），靠 `Up×16` 归位再按固定
//! 次数下移。正式版不是这么做的，原因写在 2026-11-23 的实机记录里：
//!
//! > 物品页是**滚动列表**，4x 在中间需下滑才显示，写死行号 + Up 归位首次会买错。
//! > 每下移一格读一次焦点行（白底高亮）文字，认出目标再按 A；读不准 / 扫描超限
//! > 则回退，**绝不空按**。
//!
//! 也就是说：写死行号一旦游戏调整顺序，失效表现是「一直原地按 A」——既买不到，
//! 又会把「积分不足」的弹窗按成一串空确认。所以这里照抄正式版的六阶段状态机。
//!
//! # 六阶段（与正式版逐字对应）
//!
//! ```text
//!   Idle ──主页右拨──▶ PanelChecking ──核验缺项──▶ GoingPoints
//!     ▲                    │                          │
//!     │                    └──左拨收回──┐             ▼
//!     ├──── EvaluatePanel ◀─────────────┴─────── GoingItems
//!     │         │ 缺项                              │
//!     │         ▼                                   ▼
//!     └──── Returning ◀────────────────────────── Buying
//! ```
//!
//! # 三条硬规则（不许简化）
//!
//! 1. **绝不空按 A**：只有「扫描命中」才按 A 购买；到底 / 超限 / 读不准一律
//!    `Back` 回主页重新核验，且**不记入已购**（记了就等于骗自己已经买到）。
//! 2. **到底判据是「画面不变」而不是「行号走满」**：连续 3 轮列表文字完全一样
//!    说明光标已经走不动了，列表到底。
//! 3. **重验有次数上限**：`verify_retries > 2` 就本场放弃（`satisfied = true`），
//!    下一场比赛结束后自动重试 —— 否则一个持续失效的前置条件会让整夜挂在
//!    主页反复右拨。



use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::items::{
    self, detect_focused_item_text, find_item_row, is_owned, shows_challenge_panel,
    shows_items_panel, ItemScanAction, ItemTarget, MAX_ITEM_SCAN, STALL_TO_BOTTOM, ITEM_LIST_BOTTOM_Y,
    ITEM_LIST_TOP_Y,
};
use crate::{ModuleConfig, StepOutcome};

/// 轮询间隔（与 `EngineConfig::poll_ms` 的默认值一致）。
///
/// 为什么这里要自己算「几拍」而不是直接用毫秒：模块每拍只返回一个 `StepOutcome`，
/// 「按完这一串等 2.5 秒」必须换算成「接下来这几拍都别动」，否则下一拍就把序列
/// 的下一枚键补上了，间隔全乱。
const POLL_MS: u32 = 900;
const fn frames(ms: u32) -> u32 {
    ms.div_ceil(POLL_MS)
}

/// 只核验购买框正文。通用积分确认框可能不重复列出已在高亮行核实的倍率。
fn check_exp_dialog(ocr: &OcrResult, want: u32) -> Result<Option<u32>, String> {
    let body = OcrResult {
        words: ocr.words.iter()
            .filter(|w| (0.25..=0.75).contains(&w.x) && (0.15..=0.85).contains(&w.y))
            .cloned()
            .collect(),
        ..Default::default()
    };
    let lines = body.lines();
    let title = lines.iter().position(|l| l.text.contains("使用物品") || l.text.contains("消耗我的联赛积分"));
    let cancel = lines.iter().position(|l| l.text.contains("取消"));
    let mut found = None;
    for line in lines.iter().take(cancel.unwrap_or(lines.len())).skip(title.unwrap_or(0)) {
        let text = line.text.replace("經驗", "经验");
        for suffix in text.split("经验").skip(1) {
            let Some(n) = items::exp_multiplier(suffix) else {
                return Err("购买弹窗有经验字样但倍率不清".into());
            };
            if n != want {
                return Err(format!("购买弹窗倍率 {n}x 与目标 {want}x 不符"));
            }
            found = Some(n);
        }
    }
    if found.is_none() && !matches!((title, cancel), (Some(t), Some(c)) if t < c) {
        return Err("购买弹窗未读到经验倍率或完整确认提示".into());
    }
    Ok(found)
}

/// 在我的联赛主页定位「兑换积分」按钮（含行合并词，限定在页面主卡片区域，避免顶栏/底栏误点）。
fn find_exchange_points_word(ocr: &OcrResult) -> Option<(f64, f64)> {
    let mut best: Option<bot_vision::OcrWord> = None;
    for w in ocr.merged_words() {
        let cx = w.x;
        let cy = w.y;
        if !(0.12..=0.88).contains(&cx) || !(0.15..=0.88).contains(&cy) {
            continue;
        }
        let norm = w.norm();
        if !(norm.contains("兑换积分") || norm.contains("兌換積分")) {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|b| w.text.chars().count() < b.text.chars().count())
        {
            best = Some(w);
        }
    }
    best.map(|w| (w.x, w.y))
}

/// 在「我的联赛积分」页定位「我的联赛物品」卡片（优先原始词，绝不点击合并了「租借球员」的长行）。
fn find_my_league_items_word(ocr: &OcrResult) -> Option<(f64, f64)> {
    let mut raw_best: Option<&bot_vision::OcrWord> = None;
    for w in &ocr.words {
        if !(0.20..=0.92).contains(&w.x) || !(0.20..=0.85).contains(&w.y) {
            continue;
        }
        let norm = w.norm();
        if norm.contains("我的联赛物品") && !norm.contains("租借球员") {
            if raw_best.is_none_or(|b| w.text.chars().count() < b.text.chars().count()) {
                raw_best = Some(w);
            }
        }
    }
    if let Some(w) = raw_best {
        return Some((w.x, w.y));
    }
    let mut merged_best: Option<bot_vision::OcrWord> = None;
    for w in ocr.merged_words() {
        if !(0.20..=0.92).contains(&w.x) || !(0.20..=0.85).contains(&w.y) {
            continue;
        }
        let norm = w.norm();
        if norm.contains("我的联赛物品")
            && !norm.contains("租借球员")
            && w.text.chars().count() <= 10
        {
            if merged_best
                .as_ref()
                .is_none_or(|b| w.text.chars().count() < b.text.chars().count())
            {
                merged_best = Some(w);
            }
        }
    }
    merged_best.map(|w| (w.x, w.y))
}

/// YOLO 焦点框交叉复核的最低置信度门槛与允许纵坐标误差。
const FOCUS_RING_MIN_SCORE: f32 = 0.55;
const FOCUS_RING_MAX_DY: f64 = 0.085;

/// 按项目现有价格口径估算确定已知的道具参考价；未知/未标定项返回 `None`（绝不瞎猜）。
fn estimated_item_cost(target: &ItemTarget) -> Option<u32> {
    if target.expected_row().is_none() {
        return None;
    }
    match target.kind {
        items::ItemKind::ExpBoost => Some((items::exp_digit(&target.level) - 1) * 3000),
        items::ItemKind::ConditionBoost => Some(1000 + 2000 * items::cond_rank(&target.level)),
        items::ItemKind::CoachBoost => None,
    }
}

/// 从 OCR 行中读取「我的联赛积分」余额（过滤付款弹窗的消耗/购买行，复用账本解析口径）。
fn read_ocr_points(ocr: &OcrResult) -> Option<u32> {
    let mut ledger = bot_engine::ledger::ResourceLedger::default();
    let snap = bot_engine::OcrSnapshot {
        words: ocr
            .lines()
            .into_iter()
            .filter(|l| {
                !l.text.contains("消耗")
                    && !l.text.contains("使用物品")
                    && !l.text.contains("购买")
                    && !l.text.contains("消费")
            })
            .map(|l| bot_engine::OcrSnapshotWord {
                text: l.text,
                x: l.x,
                y: l.y,
                w: l.w,
                h: l.h,
            })
            .collect(),
        width: ocr.width,
        height: ocr.height,
    };
    ledger.observe_ocr(&snap, 0);
    ledger.fresh_points(0, 0)
}

/// 国服商店点击拟人安全落点：若 `dets` 中存在包围目标文字且安全无歧义的
/// `BtnConfirm` / `KeyPrompt`，优先使用其拟人内缩落点；否则维持原坐标。
fn safe_click_point(
    ocr: &OcrResult,
    dets: &[bot_engine::DetBox],
    fallback: (f64, f64),
    seed: u64,
) -> (f64, f64) {
    if dets.is_empty() {
        return fallback;
    }
    let words: Vec<bot_engine::ui_fusion::UiWord<'_>> = ocr
        .words
        .iter()
        .map(|w| bot_engine::ui_fusion::UiWord {
            text: &w.text,
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
        })
        .collect();
    let scene = bot_engine::ui_fusion::UiScene::from_words(&words, dets);
    let (fx, fy) = (fallback.0 as f32, fallback.1 as f32);
    scene
        .buttons
        .iter()
        .filter(|b| {
            matches!(
                b.box_.class,
                bot_engine::DetClass::BtnConfirm | bot_engine::DetClass::KeyPrompt
            ) && !b.ambiguous
                && !b.inside_dialog
                && !b.overlaps_back
                && b.box_.contains_point(fx, fy)
        })
        .max_by(|a, b| a.box_.score.total_cmp(&b.box_.score))
        .map(|btn| btn.human_click_point(seed))
        .unwrap_or(fallback)
}

/// 经验加成核验失败时阻止开赛，其他道具沿用原有重试上限。
const MAX_VERIFY_RETRIES: u32 = 3;
/// 面板切换最多试几次（正式版 `++_navAttempts > 3`）。
const MAX_PANEL_ATTEMPTS: u32 = 3;
/// 兑换积分导航最多试几次。
const MAX_POINTS_NAV_ATTEMPTS: u32 = 4;
/// 进物品页最多试几次。
const MAX_ITEMS_NAV_ATTEMPTS: u32 = 3;
/// 回主页最多试几次。
const MAX_RETURN_ATTEMPTS: u32 = 5;

/// 购买子流程的阶段（对应正式版 `enum PurchasePhase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurchasePhase {
    /// 未介入（正常开赛）。
    Idle,
    /// 已右拨，等面板切到「使用的物品」。
    PanelChecking,
    /// 正在前往兑換积分页。
    GoingPoints,
    /// 已在积分页，正在进「我的联赛物品」。
    GoingItems,
    /// 已在物品页，逐行扫描购买。
    Buying,
    /// 正在退回联赛主页。
    Returning,
}

impl PurchasePhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "未介入",
            Self::PanelChecking => "等面板切换",
            Self::GoingPoints => "前往兑换积分",
            Self::GoingItems => "进入物品页",
            Self::Buying => "逐行扫描购买",
            Self::Returning => "退回主页",
        }
    }
}

/// 同一目标、同一行位置、同一标题，连续两次核验通过才能打开购买框。
#[derive(Debug, Clone)]
struct Selection {
    idx: usize,
    text: String,
    y: f64,
    price: Option<u32>,
}

fn points(text: &str) -> Option<u32> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= 4).then(|| digits.parse().ok()).flatten()
}


/// 3,000 同时对应经验 2x、状态好+ 和多种能力 99。付款框遮住标题后，
/// 复核未被遮住的右侧高亮底色与左侧图标。坐标按 1280×720 的联赛卡片缩放。
fn same_price_icon(frame: items::Frame<'_>, title_y: f64, kind: items::ItemKind) -> bool {
    let Some((pixels, w, h)) = frame else { return false };
    if w < 320 || h < 180 || pixels.len() / 4 < w as usize * h as usize {
        return false;
    }
    let cy = (title_y * 720.0).round() as i32 + 14;
    if !(48..672).contains(&cy) {
        return false;
    }
    let sample = |x: usize, dy: i32| {
        let y = (cy + dy) as usize * h as usize / 720;
        let i = (y * w as usize + x * w as usize / 1280) * 4;
        (pixels[i + 2], pixels[i + 1], pixels[i])
    };
    // 弹窗蒙层下，选中卡片约为灰度 115，其他卡片约为 18。
    if ![-12, 0, 12].iter().all(|&dy| {
        let (r, g, b) = sample(1060, dy);
        r.min(g).min(b) >= 75
    }) {
        return false;
    }
    let green = |x: usize, dy: i32, radius: usize| {
        let mut n = 0;
        for i in x - radius..=x + radius {
            for j in dy - 4..=dy + 4 {
                let (r, g, _) = sample(i, j);
                if g > 40 && g.saturating_sub(r) > g / 4 {
                    n += 1;
                }
            }
        }
        n as f64 / ((radius * 2 + 1) * 9) as f64
    };
    match kind {
        // Exp. 文字上下是整片绿色，控球的白色圆环穿过这两条带。
        items::ItemKind::ExpBoost => green(239, -24, 17) > 0.85
            && green(239, 24, 17) > 0.85 && green(239, 0, 17) < 0.85,
        // 状态箭头的白色尖端和弯折处，左上角保留绿色。
        items::ItemKind::ConditionBoost => green(246, -12, 5) < 0.2
            && green(234, 15, 8) < 0.2 && green(220, -12, 5) > 0.8,
        items::ItemKind::CoachBoost => false,
    }
}

impl Selection {
    fn read(idx: usize, target: &ItemTarget, text: &str, ocr: &OcrResult) -> Option<Self> {
        if !item_line_matches(text, target) || text.contains("使用中") {
            return None;
        }
        let lines = ocr.lines();
        let mut hits = lines.iter().filter(|l| l.text == text);
        let y = hits.next()?.y;
        if hits.next().is_some() {
            return None;
        }
        let listed = ocr.words.iter()
            .filter(|w| (0.68..=0.86).contains(&w.x) && (w.y - y).abs() < 0.055)
            .find_map(|w| points(&w.text));
        let expected = match target.kind {
            items::ItemKind::ExpBoost => Some((items::exp_digit(&target.level) - 1) * 3000),
            items::ItemKind::ConditionBoost => Some(1000 + 2000 * items::cond_rank(&target.level)),
            items::ItemKind::CoachBoost => None,
        };
        if matches!((listed, expected), (Some(a), Some(b)) if a != b) {
            return None;
        }
        Some(Self { idx, text: text.into(), y, price: expected.or(listed) })
    }

    fn matches(&self, other: &Self) -> bool {
        self.idx == other.idx && self.text == other.text && self.price == other.price
            && (self.y - other.y).abs() < 0.015
    }

    fn check_dialog(&self, target: &ItemTarget, ocr: &OcrResult, frame: items::Frame<'_>) -> Result<(), String> {
        let exp = target.kind == items::ItemKind::ExpBoost;
        let want = items::exp_digit(&target.level);
        if ocr.words.iter().any(|w| (0.25..=0.75).contains(&w.x)
            && (0.30..=0.62).contains(&w.y) && (w.text.contains("控球") || w.text.contains("99"))) {
            return Err("付款框包含非目标能力物品".into());
        }
        if bot_vision::popup::is_replace_dialog(ocr) && !ocr.joined_contains("消耗我的联赛积分") {
            for line in ocr.lines() {
                for key in ["替换为", "覆盖为", "购买"] {
                    if let Some((_, new)) = line.text.split_once(key) {
                        if exp && items::exp_multiplier(new).is_some_and(|n| n != want) {
                            return Err("覆盖提示的经验倍率与目标不符".into());
                        }
                    }
                }
            }
            return Ok(());
        }
        let explicit = exp && check_exp_dialog(ocr, want)?.is_some();
        if !explicit && !(ocr.joined_contains("取消")
            && ocr.joined_contains_any(&["使用物品", "消耗我的联赛积分"])) {
            return Err("未读到完整物品付款提示".into());
        }
        // 只取中间付款按钮，排除右上余额和背景列表的同价商品。
        let mut prices = ocr.words.iter()
            .filter(|w| (0.35..=0.65).contains(&w.x) && (0.46..=0.63).contains(&w.y))
            .filter_map(|w| points(&w.text));
        match prices.next() {
            Some(3000) if !same_price_icon(frame, self.y, target.kind) => {
                Err("3,000 积分同价物品，未核实原高亮行及图标".into())
            }
            Some(n) if Some(n) == self.price && prices.next().is_none() => Ok(()),
            None if explicit => Ok(()),
            _ => Err(format!("付款积分不清或与目标不符（预期 {:?}）", self.price)),
        }
    }
}

/// 道具购买子流程。
pub struct ItemPurchase {
    phase: PurchasePhase,
    /// 待发按键序列。
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    /// 冷却（拍）。队列非空时不计。
    cooldown: u32,
    effects: Vec<SideEffect>,

    targets: Vec<ItemTarget>,
    /// 已处理完的目标下标（买到的 + 本来就在使用中的）。
    bought: Vec<usize>,
    candidate: Option<Selection>,
    pending: Option<Selection>,
    selection_sent: bool,
    /// 仅记录本轮物品列表明确显示「使用中」的倍率，按过购买键不算。
    active_exp: Option<u32>,
    panel_recheck: bool,
    focus_recheck: bool,
    verify_retries: u32,
    satisfied: bool,
    insufficient_points: bool,
    nav_attempts: u32,
    /// 光标当前在第几行（0 = 未知，需要先归位到顶部）。
    item_row: u32,
    item_scan_steps: u32,
    item_stall_rounds: u32,
    item_last_rows: Option<String>,
    /// 国服模式：进入「兑换积分」与「我的联赛物品」优先 OCR 定位后台点击，找不到或失败时回退手柄导航。
    cn_click_nav: bool,
    /// 进入物品页阶段是否已经消费过一次额外 OCR 点击重试（仅实际点击时消耗，不影响手柄重试次数）。
    items_click_retry_used: bool,
    /// 最近一次购买流程退出的精确原因（避免导航失败被误报成「经验加成核验失败」）。
    last_exit_reason: Option<String>,
    /// 发送最终付款确认前记录的已知联赛积分余额（用于返回列表/积分页/主页后对账）。
    points_before_confirm: Option<u32>,
    /// 与 `points_before_confirm` 配对的预期扣费金额。
    expected_cost_before_confirm: Option<u32>,
}

impl ItemPurchase {
    pub(crate) fn on_page_change(&mut self, page: Screen) {
        // 只把已送达的选择带入预期确认框，仍须通过 check_dialog 核实商品。
        // 其他切页立即撤销许可，保留已经提交、尚待对账的交易。
        if self.phase == PurchasePhase::Buying && self.selection_sent
            && matches!(page, Screen::PurchaseDialog | Screen::HasConfirm)
        {
            self.candidate = None;
            self.queue.clear();
        } else {
            self.invalidate_plan();
        }
    }

    pub(crate) fn invalidate_plan(&mut self) {
        // 未发出的选择直接取消。已发出的选择只用于回列表核对“使用中”，不再授权付款。
        if !self.queue.is_empty() && !self.selection_sent {
            self.pending = None;
        }
        // 尚无待对账交易时一并清理付款前积分快照，避免陈旧余额误对账。
        if self.pending.is_none() {
            self.points_before_confirm = None;
            self.expected_cost_before_confirm = None;
        }
        self.queue.clear();
        self.cooldown = 0;
        self.candidate = None;
        self.selection_sent = false;
        self.panel_recheck = false;
        self.focus_recheck = false;
        self.item_last_rows = None;
    }

    pub fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        if action == ActionKind::Confirm && self.queue.awaiting(action) && self.pending.is_some() && !self.selection_sent {
            self.selection_sent = receipt == bot_engine::ActionReceipt::Sent;
            if receipt == bot_engine::ActionReceipt::Invalidated {
                self.pending = None;
            }
        }
        self.queue.on_receipt(action, receipt);
    }

    pub fn new(targets: Vec<ItemTarget>) -> Self {
        // 按物品页行序升序：增量下移购买，不会来回跳。
        let mut targets = targets;
        targets.sort_by_key(|t| t.expected_row().unwrap_or(u32::MAX));
        Self {
            phase: PurchasePhase::Idle,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            cooldown: 0,
            effects: Vec::new(),
            targets,
            bought: Vec::new(),
            candidate: None,
            pending: None,
            selection_sent: false,
            active_exp: None,
            panel_recheck: false,
            focus_recheck: false,
            verify_retries: 0,
            satisfied: false,
            insufficient_points: false,
            nav_attempts: 0,
            item_row: 0,
            item_scan_steps: 0,
            item_stall_rounds: 0,
            item_last_rows: None,
            cn_click_nav: false,
            items_click_retry_used: false,
            last_exit_reason: None,
            points_before_confirm: None,
            expected_cost_before_confirm: None,
        }
    }

    /// 启用/关闭国服后台点击导航（仅 `CnMyLeague` 开启，国际服保持纯手柄导航）。
    pub fn with_cn_click_nav(mut self, enabled: bool) -> Self {
        self.cn_click_nav = enabled;
        self
    }

    /// 按配置构造。全部开关都关时返回一个「不介入」的实例。
    pub fn from_config(cfg: &ModuleConfig) -> Self {
        let mut targets = Vec::new();
        if cfg.buy_condition_boost {
            targets.push(ItemTarget::new(
                crate::items::ItemKind::ConditionBoost,
                cfg.condition_level.clone(),
            ));
        }
        if cfg.buy_exp_boost {
            targets.push(ItemTarget::new(
                crate::items::ItemKind::ExpBoost,
                cfg.exp_boost_level.clone(),
            ));
        }
        if cfg.buy_coach_boost {
            targets.push(ItemTarget::new(crate::items::ItemKind::CoachBoost, ""));
        }
        Self::new(targets)
    }

    pub fn phase(&self) -> PurchasePhase {
        self.phase
    }

    /// 本场是否已经「不用再管」（核验通过 / 放弃 / 积分不足跳过）。
    pub fn satisfied(&self) -> bool {
        self.satisfied
    }

    pub fn targets(&self) -> &[ItemTarget] {
        &self.targets
    }

    pub fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    /// 一场比赛结束后的复位（正式版 `tick.Ended && EndedTrusted` 分支）。
    ///
    /// 用户要求：下一轮回主页**必定**重新右拨核验，加成道具一般只够 3 场，
    /// 耗尽要当场补购。`verify_retries` 也一起清零 —— 那是「同一场内最多试 3 次」
    /// 的守卫，跨场不该累计。
    pub fn reset_after_match(&mut self) {
        self.bought.clear();
        self.pending = None;
        self.candidate = None;
        self.selection_sent = false;
        self.active_exp = None;
        self.panel_recheck = false;
        self.focus_recheck = false;
        self.verify_retries = 0;
        self.satisfied = false;
        self.insufficient_points = false;
        self.phase = PurchasePhase::Idle;
        self.nav_attempts = 0;
        self.items_click_retry_used = false;
        self.queue.clear();
        self.cooldown = 0;
        self.item_row = 0;
        self.item_scan_steps = 0;
        self.item_stall_rounds = 0;
        self.item_last_rows = None;
        self.last_exit_reason = None;
        self.points_before_confirm = None;
        self.expected_cost_before_confirm = None;
    }

    pub fn reset(&mut self) {
        let targets = std::mem::take(&mut self.targets);
        let cn_click_nav = self.cn_click_nav;
        *self = Self::new(targets).with_cn_click_nav(cn_click_nav);
    }

    // ---------------- 内部工具 ----------------

    fn info(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Info",
            text: format!("[我的联赛] {}", text.into()),
        });
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Warn",
            text: format!("[我的联赛] {}", text.into()),
        });
    }

    fn success(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Success",
            text: format!("[我的联赛] {}", text.into()),
        });
    }

    /// 压入一串键、等 `wait_ms`，返回第一枚。
    ///
    /// 冷却里加上序列长度：剩下几枚要在后续拍里逐拍吐出去，那段占用的时间
    /// 不该算进「等页面变化」的窗口。
    fn begin(&mut self, seq: &[ActionKind], wait_ms: u32) -> StepOutcome {
        self.queue.replace_on(self.queue_screen, seq.iter().copied());
        self.cooldown = frames(wait_ms);
        match self.queue.peek_for(self.queue_screen) {
            Some(a) => StepOutcome::Act(a),
            None => StepOutcome::Wait,
        }
    }

    fn begin_one(&mut self, action: ActionKind, wait_ms: u32) -> StepOutcome {
        self.begin(&[action], wait_ms)
    }

    fn rep(action: ActionKind, n: u32) -> Vec<ActionKind> {
        std::iter::repeat_n(action, n as usize).collect()
    }

    /// 占一拍不按键。
    ///
    /// 参数只作语义标注（「这里本该等 ms 毫秒」）—— 真正的节流由引擎的
    /// `poll_ms` 与各阶段的 `begin(..., wait_ms)` 负责，单拍里不睡。
    fn wait(_ms: u32) -> StepOutcome {
        StepOutcome::Wait
    }

    /// 放弃本阶段（正式版 `ResetPhase`）。
    fn reset_phase(&mut self, reason: &str) {
        self.verify_retries = self.verify_retries.saturating_add(1);
        self.last_exit_reason = Some(match reason {
            "进入物品页失败" => "无法进入我的联赛物品页，请检查控制器或界面响应".to_string(),
            "兑换积分导航失败" | "兑换积分导航失败（意外界面）" => {
                "无法进入联赛积分页，请检查游戏界面".to_string()
            }
            _ => "经验加成核验失败，已暂停开赛，请检查物品和积分".to_string(),
        });
        self.warn(format!("购买流程退出：{reason}"));
        self.pending = None;
        self.candidate = None;
        self.selection_sent = false;
        self.active_exp = None;
        self.focus_recheck = false;
        self.panel_recheck = false;
        self.phase = PurchasePhase::Idle;
        self.insufficient_points = false;
        self.nav_attempts = 0;
        self.items_click_retry_used = false;
        self.item_scan_steps = 0;
        self.item_stall_rounds = 0;
        self.item_last_rows = None;
        self.points_before_confirm = None;
        self.expected_cost_before_confirm = None;
        if self.verify_retries >= MAX_VERIFY_RETRIES
            && !self.targets.iter().any(|t| t.kind == items::ItemKind::ExpBoost)
        {
            self.satisfied = true;
            self.warn(format!(
                "购买流程连续 {MAX_VERIFY_RETRIES} 次失败，本场放弃道具核验，直接开赛（下场比赛结束后自动重试）"
            ));
        }
    }

    fn describe(&self, t: &ItemTarget) -> String {
        match t.kind {
            crate::items::ItemKind::ExpBoost => format!("经验值加成 {}", t.level),
            crate::items::ItemKind::CoachBoost => "教练强化".to_string(),
            crate::items::ItemKind::ConditionBoost => format!("状态加成 {}", t.level),
        }
    }

    fn next_target(&self) -> Option<(usize, &ItemTarget)> {
        self.targets
            .iter()
            .enumerate()
            .find(|(i, _)| !self.bought.contains(i))
    }

    /// 本轮该不该动（队列 + 冷却）。
    fn gate(&mut self, queued: Option<ActionKind>) -> Option<StepOutcome> {
        if let Some(a) = queued {
            return Some(StepOutcome::Act(a));
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return Some(StepOutcome::Wait);
        }
        None
    }

    // ---------------- 主入口 ----------------

    /// 跑一拍。返回 `None` 表示「不介入」——交回上层正常开赛流程。
    pub fn step(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        frame: Option<(&[u8], u32, u32)>,
    ) -> Option<StepOutcome> {
        self.step_with_context(screen, ocr, frame, &[], None)
    }

    /// 携带 YOLO 检测框与账本已知积分跑一拍。
    pub fn step_with_context(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        frame: Option<(&[u8], u32, u32)>,
        dets: &[bot_engine::DetBox],
        known_points: Option<u32>,
    ) -> Option<StepOutcome> {
        if self.queue_screen != screen {
            self.candidate = None;
            self.queue.clear();
            self.queue_screen = screen;
        }
        if !self.satisfied && self.verify_retries >= MAX_VERIFY_RETRIES
            && self.targets.iter().any(|t| t.kind == items::ItemKind::ExpBoost) {
            let msg = self
                .last_exit_reason
                .as_deref()
                .unwrap_or("经验加成核验失败，已暂停开赛，请检查物品和积分");
            return Some(StepOutcome::Error(msg.to_string()));
        }
        if matches!(screen, Screen::InMatch | Screen::FullTime | Screen::Loading) {
            self.pending = None;
            self.selection_sent = false;
            return None;
        }
        let insufficient = items::is_insufficient_points_dialog(ocr);
        let cancel = ocr.joined_contains("取消");
        let result = !cancel && ocr.joined_contains("OK");
        if result && self.phase == PurchasePhase::Buying && ocr.joined_contains("使用物品") {
            // 保留待核验记录，但撤销付款许可，避免结果页消失后重复购买。
            self.selection_sent = false;
            return Some(StepOutcome::Act(ActionKind::Confirm));
        }
        let prompt = !insufficient && !result && (matches!(screen, Screen::PurchaseDialog | Screen::PaymentConfirmDialog)
            || ocr.joined_contains_any(&["使用物品", "消耗我的联赛积分"])
            || (cancel && (self.phase == PurchasePhase::Buying
                || ocr.joined_contains("我的联赛物品")
                || bot_vision::popup::is_replace_dialog(ocr)))
            || (self.phase == PurchasePhase::Buying && screen == Screen::HasConfirm && !is_item_list(ocr)));
        if prompt {
            self.queue.clear();
            self.candidate = None;
            if self.cooldown > 0 && self.selection_sent {
                self.cooldown -= 1;
                return Some(StepOutcome::Wait);
            }
            let checked = self.pending.as_ref()
                .filter(|_| self.phase == PurchasePhase::Buying && self.selection_sent
                    && screen != Screen::PaymentConfirmDialog)
                .ok_or_else(|| "没有核实过的待购物品".to_string())
                .and_then(|p| p.check_dialog(&self.targets[p.idx], ocr, frame));
            if let Err(reason) = checked {
                self.pending = None;
                self.selection_sent = false;
                self.points_before_confirm = None;
                self.expected_cost_before_confirm = None;
                self.warn(format!("{reason}，取消购买"));
                self.effects.push(SideEffect::Capture { tag: "exp-dialog-back".into(), reason });
                if self.phase == PurchasePhase::Buying {
                    self.phase = PurchasePhase::Returning;
                    self.nav_attempts = 0;
                }
                return Some(self.begin_one(ActionKind::Back, 900));
            }
            if self.points_before_confirm.is_none() {
                let before_pts = read_ocr_points(ocr).or(known_points);
                let expected_cost = self
                    .pending
                    .as_ref()
                    .and_then(|p| p.price.or_else(|| estimated_item_cost(&self.targets[p.idx])));
                if let (Some(before), Some(cost)) = (before_pts, expected_cost) {
                    self.points_before_confirm = Some(before);
                    self.expected_cost_before_confirm = Some(cost);
                }
            }
            return Some(StepOutcome::Act(ActionKind::UpConfirm));
        }
        self.audit_pending_deduction(screen, ocr, known_points);
        if self.targets.is_empty() || self.satisfied {
            return None;
        }
        // peek_for 会标记在途，每拍只读取一次。延迟发送时仍需验证当前物品。
        let mut queued = self.queue.peek_for(screen);
        if self.phase == PurchasePhase::Buying && queued == Some(ActionKind::Confirm) {
            let valid = !insufficient && is_item_list(ocr) && self.pending.as_ref().is_some_and(|p| {
                detect_focused_item_text(frame, ocr)
                    .and_then(|f| Selection::read(p.idx, &self.targets[p.idx], &f, ocr))
                    .is_some_and(|now| p.matches(&now))
            });
            if !valid {
                self.pending = None;
                self.queue.clear();
                self.cooldown = 0;
                queued = None;
            }
        }
        if let Some(out) = self.gate(queued) {
            return Some(out);
        }

        let points_page = is_points_page(ocr);
        let item_list = is_item_list(ocr);
        let league_home = is_league_home(ocr);

        match self.phase {
            PurchasePhase::Idle => {
                self.step_idle(screen, ocr, points_page, item_list, league_home, known_points)
            }
            PurchasePhase::PanelChecking => {
                self.step_panel_checking(ocr, points_page, item_list, league_home, known_points)
            }
            PurchasePhase::GoingPoints => {
                self.step_going_points(screen, ocr, frame, dets, points_page, item_list, league_home)
            }
            PurchasePhase::GoingItems => {
                self.step_going_items(screen, ocr, dets, points_page, item_list)
            }
            PurchasePhase::Buying => {
                self.step_buying(screen, ocr, frame, dets, points_page, item_list)
            }
            PurchasePhase::Returning => {
                self.step_returning(screen, points_page, item_list, league_home)
            }
        }
    }

    fn click_seed(&self) -> u64 {
        (self.nav_attempts as u64)
            ^ ((self.verify_retries as u64) << 16)
            ^ ((self.bought.len() as u64) << 32)
    }

    fn audit_pending_deduction(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        known_points: Option<u32>,
    ) {
        let (Some(before), Some(expected_cost)) =
            (self.points_before_confirm, self.expected_cost_before_confirm)
        else {
            return;
        };
        let on_balance_screen = matches!(
            screen,
            Screen::ItemList | Screen::PointsPage | Screen::LeaguePage
        ) || is_item_list(ocr)
            || is_points_page(ocr)
            || is_league_home(ocr);
        if !on_balance_screen {
            return;
        }
        let Some(after) = read_ocr_points(ocr).or(known_points) else {
            return;
        };
        let mut ledger = bot_engine::ledger::ResourceLedger::default();
        match ledger.audit_deduction(Some(before), Some(after), expected_cost) {
            bot_engine::ledger::DeductionAudit::Matched { spent } => {
                self.info(format!(
                    "扣费对账一致：实扣 {spent} 积分（预期 {expected_cost}）"
                ));
                self.points_before_confirm = None;
                self.expected_cost_before_confirm = None;
            }
            bot_engine::ledger::DeductionAudit::Mismatch { expected, actual } => {
                self.warn(format!(
                    "扣费异常告警：预期扣减 {expected} 积分，实际扣减 {actual} 积分，请核查是否误购"
                ));
                self.points_before_confirm = None;
                self.expected_cost_before_confirm = None;
            }
            bot_engine::ledger::DeductionAudit::Unchanged
            | bot_engine::ledger::DeductionAudit::InsufficientEvidence => {}
        }
    }

    fn step_idle(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        points_page: bool,
        item_list: bool,
        league_home: bool,
        known_points: Option<u32>,
    ) -> Option<StepOutcome> {
        // 智能接管：上次运行中断在积分页 / 物品页，直接续接。
        if points_page {
            self.phase = PurchasePhase::GoingItems;
            self.nav_attempts = 0;
            self.info("智能接管：已在积分页，进入我的联赛物品");
            return Some(Self::wait(800));
        }
        if item_list && ocr.joined_contains("我的联赛物品") {
            self.phase = PurchasePhase::Buying;
            self.nav_attempts = 0;
            self.item_row = 0;
            self.item_scan_steps = 0;
            self.info("智能接管：已在物品页，继续购买");
            return Some(Self::wait(800));
        }
        if !league_home {
            return None;
        }
        if shows_items_panel(ocr) {
            return self.evaluate_panel(ocr, known_points);
        }
        if shows_challenge_panel(ocr) {
            self.info("主页右拨：查看「使用的物品」面板");
            self.phase = PurchasePhase::PanelChecking;
            return Some(self.begin_one(ActionKind::RsRight, 1800));
        }
        // 面板状态读不出（OCR 缺词）：不介入，避免误操作。
        let _ = screen;
        None
    }

    fn step_panel_checking(
        &mut self,
        ocr: &OcrResult,
        _points_page: bool,
        _item_list: bool,
        league_home: bool,
        known_points: Option<u32>,
    ) -> Option<StepOutcome> {
        if league_home && shows_items_panel(ocr) {
            return self.evaluate_panel(ocr, known_points);
        }
        self.nav_attempts = self.nav_attempts.saturating_add(1);
        if league_home && shows_challenge_panel(ocr) && self.nav_attempts <= 2 {
            return Some(self.begin_one(ActionKind::RsRight, 1800));
        }
        if self.nav_attempts > MAX_PANEL_ATTEMPTS {
            let verdict = if shows_items_panel(ocr) {
                "物品面板（判定词已见，疑似假阴性）"
            } else if shows_challenge_panel(ocr) {
                "仍在挑战面板（右拨未生效）"
            } else {
                "面板词均未读出"
            };
            self.warn(format!("面板切换失败（{verdict}）"));
            // 防御性左拨收回：面板若停在物品档，D-pad 全部无效，后续归位/开赛全废。
            let reset = self.begin_one(ActionKind::RsLeft, 0);
            self.reset_phase("面板切换失败");
            return Some(reset);
        }
        Some(Self::wait(1500))
    }

    /// 面板核验（正式版 `EvaluatePanelAsync`）。
    fn evaluate_panel(&mut self, ocr: &OcrResult, known_points: Option<u32>) -> Option<StepOutcome> {
        let target_exp = self.targets.iter().find(|t| t.kind == items::ItemKind::ExpBoost)
            .map(|t| items::exp_digit(&t.level));
        let panel_exp = target_exp.and_then(|_| items::panel_exp_multiplier(ocr));
        if let Some(want) = target_exp {
            if !self.panel_recheck && panel_exp.is_none_or(|n| n < want) {
                // 下一帧即使丢了面板标题也留在核验阶段，避免退回主页直接开赛。
                self.phase = PurchasePhase::PanelChecking;
                self.nav_attempts = 0;
                self.panel_recheck = true;
                if panel_exp.is_some() {
                    self.active_exp = None;
                }
                self.effects.push(SideEffect::RefreshNavigation);
                self.info(format!("未确认 {want}x 经验加成，重新读取使用中的物品"));
                return Some(StepOutcome::Wait);
            }
        }
        self.panel_recheck = false;
        let active_exp = self.active_exp.take();
        // 重新取帧后面板仍缺字时，只接受本次列表中已核实的使用中行。
        // 面板明确显示较低档时，以最新读数为准。
        let exp = panel_exp.or(active_exp);
        self.bought.clear();
        let mut missing = Vec::new();
        let mut missing_targets = Vec::new();
        for (i, t) in self.targets.iter().enumerate() {
            let owned = if t.kind == items::ItemKind::ExpBoost {
                exp.is_some_and(|n| n >= items::exp_digit(&t.level))
            } else {
                is_owned(ocr, t)
            };
            if owned {
                self.bought.push(i);
            } else {
                missing.push(self.describe(t));
                missing_targets.push(t.clone());
            }
        }
        if missing.is_empty() {
            self.satisfied = true;
            self.phase = PurchasePhase::Idle;
            self.nav_attempts = 0;
            self.success("已有物品满足设置，正常前往比赛");
            // 先把面板拨回去再开赛。
            return Some(self.begin_one(ActionKind::RsLeft, 300));
        }
        if let Some(pts) = known_points {
            let mut min_cost: Option<u32> = Some(u32::MAX);
            for t in &missing_targets {
                match estimated_item_cost(t) {
                    Some(c) => min_cost = min_cost.map(|m| m.min(c)),
                    None => {
                        min_cost = None;
                        break;
                    }
                }
            }
            if let Some(cheapest) = min_cost.filter(|&c| c < u32::MAX && pts < c) {
                self.warn(format!(
                    "已知积分 {pts} 低于最便宜缺项参考价 {cheapest}，本场跳过进店直接开赛"
                ));
                self.insufficient_points = true;
                self.satisfied = true;
                self.phase = PurchasePhase::Idle;
                self.nav_attempts = 0;
                return None;
            }
        }
        self.verify_retries = self.verify_retries.saturating_add(1);
        if self.verify_retries >= MAX_VERIFY_RETRIES {
            self.phase = PurchasePhase::Idle;
            if let Some((_, target)) = self.targets.iter().enumerate()
                .find(|(i, t)| t.kind == items::ItemKind::ExpBoost && !self.bought.contains(i))
            {
                let actual = panel_exp.map(|n| format!("{n}x")).unwrap_or_else(|| "未读到倍率".into());
                let want = items::exp_digit(&target.level);
                let reason = format!("经验加成核验未通过（目标 {want}x，物品面板：{actual}），已停止开赛，请检查使用中的物品和积分");
                self.effects.push(SideEffect::Capture { tag: "exp-check".into(), reason: reason.clone() });
                return Some(StepOutcome::Error(reason));
            }
            self.satisfied = true;
            let n = missing.len();
            self.warn(format!(
                "购买后重验仍缺 {n} 项，本场放弃（下一场比赛结束后自动重试）"
            ));
            return Some(self.begin_one(ActionKind::RsLeft, 300));
        }
        let n = missing.len();
        let list = missing.join("、");
        self.info(format!("缺 {n} 项道具（{list}），智能导航至兑换积分"));
        self.phase = PurchasePhase::GoingPoints;
        self.nav_attempts = 0;
        // 右拨展开的逆操作，再开始 D-pad 导航。
        Some(self.begin_one(ActionKind::RsLeft, 1200))
    }

    fn enter_items_from_points(
        &mut self,
        ocr: &OcrResult,
        dets: &[bot_engine::DetBox],
        log_msg: &str,
    ) -> StepOutcome {
        if self.cn_click_nav {
            if let Some((nx, ny)) = find_my_league_items_word(ocr) {
                let (nx, ny) = safe_click_point(ocr, dets, (nx, ny), self.click_seed());
                self.info(format!("{log_msg}（后台点击 {nx:.3},{ny:.3}）"));
                self.effects.push(SideEffect::Click {
                    x: nx,
                    y: ny,
                    hold_ms: 70,
                    foreground: false,
                });
                self.cooldown = frames(2500);
                return StepOutcome::Wait;
            }
        }
        self.info(log_msg);
        // 两个选项：租借球员（左）| 我的联赛物品（右）。
        self.begin(&[ActionKind::Right, ActionKind::Confirm], 2500)
    }

    fn step_going_points(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        frame: Option<(&[u8], u32, u32)>,
        dets: &[bot_engine::DetBox],
        points_page: bool,
        item_list: bool,
        league_home: bool,
    ) -> Option<StepOutcome> {
        let _ = (screen, item_list);
        if points_page {
            self.phase = PurchasePhase::GoingItems;
            self.nav_attempts = 0;
            self.items_click_retry_used = false;
            return Some(self.enter_items_from_points(ocr, dets, "积分页：进入「我的联赛物品」"));
        }
        if league_home || ocr.contains("下个赛季") {
            self.nav_attempts = self.nav_attempts.saturating_add(1);
            if self.nav_attempts > MAX_POINTS_NAV_ATTEMPTS {
                self.reset_phase("兑换积分导航失败");
                return Some(StepOutcome::Wait);
            }
            let focused = detect_league_home_focus(frame, ocr);
            if (self.cn_click_nav && self.nav_attempts <= 2)
                || (!self.cn_click_nav && focused.is_none() && self.nav_attempts == 1)
            {
                if let Some((nx, ny)) = find_exchange_points_word(ocr) {
                    let (nx, ny) = if self.cn_click_nav {
                        safe_click_point(ocr, dets, (nx, ny), self.click_seed())
                    } else {
                        (nx, ny)
                    };
                    let n = self.nav_attempts;
                    self.info(format!(
                        "兑换积分：后台点击「兑换积分」（第 {n} 次，{nx:.3},{ny:.3}）"
                    ));
                    self.effects.push(SideEffect::Click {
                        x: nx,
                        y: ny,
                        hold_ms: 70,
                        foreground: false,
                    });
                    self.cooldown = frames(2500);
                    return Some(StepOutcome::Wait);
                }
            }
            // 像素焦点直达：联赛主页焦点卡为整块纯白底（实测 0.87 vs 非焦点 0.02~0.06），
            // 直接按当前焦点走最短路径进「兑换积分」，避免无谓的 16 键盲归位与误走。
            if let Some(focused_card) = focused {
                let (desc, seq): (&str, Vec<ActionKind>) = match focused_card {
                    "兑换积分" => ("已在「兑换积分」，直接按 A", vec![ActionKind::Confirm]),
                    "赛季纪录" => (
                        "当前在「赛季纪录」，上→A",
                        vec![ActionKind::Up, ActionKind::Confirm],
                    ),
                    "建议" => (
                        "当前在「建议」，上×2→A",
                        vec![ActionKind::Up, ActionKind::Up, ActionKind::Confirm],
                    ),
                    "赛事信息" => (
                        "当前在「赛事信息」，右→上×2→A",
                        vec![
                            ActionKind::Right,
                            ActionKind::Up,
                            ActionKind::Up,
                            ActionKind::Confirm,
                        ],
                    ),
                    "赛程表" => (
                        "当前在「赛程表」，下→右→上×2→A",
                        vec![
                            ActionKind::Down,
                            ActionKind::Right,
                            ActionKind::Up,
                            ActionKind::Up,
                            ActionKind::Confirm,
                        ],
                    ),
                    "前往比赛" => (
                        "当前在「前往比赛」，下×2→右→上×2→A",
                        vec![
                            ActionKind::Down,
                            ActionKind::Down,
                            ActionKind::Right,
                            ActionKind::Up,
                            ActionKind::Up,
                            ActionKind::Confirm,
                        ],
                    ),
                    _ => unreachable!(),
                };
                let n = self.nav_attempts;
                self.info(format!("焦点直达兑换积分（第 {n} 次，{desc}）"));
                return Some(self.begin(&seq, 2500));
            }
            // 全程只走用户确认的确定边：
            // 归位前往比赛（左×4 + 上×6）→ 下(赛程表) → 下(赛事信息) → 右(建议)
            // → 上(赛季纪录) → 上(兑换积分) → A。
            //
            // 不走「赛程表 --右-->」：该边不确定（大概率赛季纪录 / 小概率兑换积分），
            // 任何固定后续按键都必错一个分支 —— 接 A 误开赛季纪录页（22:40 实机），
            // 接 Up 在 Right 直接落兑换积分时会回卷第一行（2026-10-11 深夜实测）。
            let mut seq = Self::rep(ActionKind::Left, 4);
            seq.extend(Self::rep(ActionKind::Up, 6));
            seq.extend([
                ActionKind::Down,
                ActionKind::Down,
                ActionKind::Right,
                ActionKind::Up,
                ActionKind::Up,
                ActionKind::Confirm,
            ]);
            let n = self.nav_attempts;
            self.info(format!(
                "盲归位导航至兑换积分（第 {n} 次，下×2→右→上×2）后按 A"
            ));
            return Some(self.begin(&seq, 2500));
        }
        // 意外界面（误开赛季纪录 / 赛事信息子页）：B 退回主页再试。
        self.nav_attempts = self.nav_attempts.saturating_add(1);
        if self.nav_attempts > MAX_POINTS_NAV_ATTEMPTS {
            self.reset_phase("兑换积分导航失败（意外界面）");
            return Some(StepOutcome::Wait);
        }
        let n = self.nav_attempts;
        self.warn(format!("导航途中进入意外界面，B 退回（第 {n} 次）"));
        Some(self.begin_one(ActionKind::Back, 2200))
    }

    fn step_going_items(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        dets: &[bot_engine::DetBox],
        points_page: bool,
        item_list: bool,
    ) -> Option<StepOutcome> {
        let _ = screen;
        if item_list {
            self.phase = PurchasePhase::Buying;
            self.nav_attempts = 0;
            self.last_exit_reason = None;
            // 同步标定 `item_row = 1`，避免进入 `step_buying` 后再重复发一轮上移归位。
            self.item_row = 1;
            self.item_scan_steps = 0;
            self.item_stall_rounds = 0;
            self.item_last_rows = None;
            self.info("进入物品页：锚定列表顶部后逐行扫描");
            // 刚进物品页光标就在顶部附近，上×6 足以锚定且不会像上×16 那样长时间连按。
            return Some(self.begin(&Self::rep(ActionKind::Up, 6), 1200));
        }
        if points_page {
            if self.cn_click_nav && self.nav_attempts == 0 && !self.items_click_retry_used {
                if let Some((nx, ny)) = find_my_league_items_word(ocr) {
                    self.items_click_retry_used = true;
                    let (nx, ny) = safe_click_point(ocr, dets, (nx, ny), self.click_seed());
                    self.warn(format!(
                        "重试进入我的联赛物品（后台点击 {nx:.3},{ny:.3}）"
                    ));
                    self.effects.push(SideEffect::Click {
                        x: nx,
                        y: ny,
                        hold_ms: 70,
                        foreground: false,
                    });
                    self.cooldown = frames(2500);
                    return Some(StepOutcome::Wait);
                }
            }
            self.nav_attempts = self.nav_attempts.saturating_add(1);
            if self.nav_attempts <= MAX_ITEMS_NAV_ATTEMPTS {
                let n = self.nav_attempts;
                self.warn(format!("重试进入我的联赛物品（第 {n} 次）"));
                let seq: Vec<ActionKind> = match n {
                    1 => vec![ActionKind::Right, ActionKind::Confirm],
                    2 => vec![ActionKind::Right, ActionKind::Right, ActionKind::Confirm],
                    _ => vec![ActionKind::Confirm],
                };
                return Some(self.begin(&seq, 2500));
            }
            self.reset_phase("进入物品页失败");
            return Some(StepOutcome::Wait);
        }
        Some(Self::wait(1500))
    }

    fn step_buying(
        &mut self,
        screen: Screen,
        ocr: &OcrResult,
        frame: Option<(&[u8], u32, u32)>,
        dets: &[bot_engine::DetBox],
        points_page: bool,
        item_list: bool,
    ) -> Option<StepOutcome> {
        // 扣款弹窗已在 step 核验，此处只处理普通提示。
        if matches!(
            screen,
            Screen::HasConfirm
                | Screen::PurchaseDialog
                | Screen::PaymentConfirmDialog
                | Screen::MainMenu
                | Screen::ItemList
        ) {
            if items::is_insufficient_points_dialog(ocr) && !self.insufficient_points {
                self.insufficient_points = true;
                self.warn("检测到「积分不足」提示，关弹窗后将跳过本场道具购买直接开赛");
            }
            // 只有真有弹窗按钮词时才让路，否则 MatchMenu 是宽泛分类，
            // 主页也会落到这里 —— 让路就成了「永远不进 Buying」。
            if ocr.joined_contains_any(&["确认", "取消", "確定", "确定", "下一步"]) {
                self.candidate = None;
                if self.insufficient_points {
                    self.pending = None;
                    self.selection_sent = false;
                    self.phase = PurchasePhase::Returning;
                    return None;
                }
                return Some(self.begin_one(ActionKind::Back, 900));
            }
        }
        if !item_list {
            self.candidate = None;
            if points_page || is_league_home(ocr) {
                self.pending = None;
                self.selection_sent = false;
            }
            if is_league_home(ocr) {
                self.phase = PurchasePhase::Idle;
                return Some(StepOutcome::Wait);
            }
            // 购买途中意外退回「我的联赛积分」页：不能返回 None 导致上层发呆，
            // 还有待购项就重新进物品页，已买完/积分不足则切 Returning 按 B 回主页。
            if points_page {
                if self.next_target().is_some() && !self.insufficient_points {
                    self.phase = PurchasePhase::GoingItems;
                    self.nav_attempts = 0;
                    self.items_click_retry_used = false;
                    return Some(self.enter_items_from_points(ocr, dets, "购买途中回到积分页，重新进入「我的联赛物品」"));
                }
                self.phase = PurchasePhase::Returning;
                self.nav_attempts = 0;
                return Some(self.begin_one(ActionKind::Back, 2200));
            }
            self.effects.push(SideEffect::RefreshNavigation);
            return Some(StepOutcome::Wait);
        }
        if let Some(p) = self.pending.take() {
            self.selection_sent = false;
            // 返回列表后仅凭使用中标记记账。未读到则退回主页核验，避免重复扣款。
            if !find_item_row(ocr, &self.targets[p.idx]).is_some_and(|row| row.in_use) {
                self.phase = PurchasePhase::Returning;
                self.nav_attempts = 0;
                return Some(self.begin_one(ActionKind::Back, 900));
            }
        }
        let Some((idx, target)) = self.next_target() else {
            if self.insufficient_points {
                self.warn("积分不足跳过购买，返回主页前往比赛");
            } else {
                self.success("购买完毕，返回主页重新核验");
            }
            self.phase = PurchasePhase::Returning;
            self.nav_attempts = 0;
            return Some(self.begin_one(ActionKind::Back, 2200));
        };
        let target = target.clone();
        let label = self.describe(&target);

        // 「使用中」预检：已购、变灰 → 跳过（不移动，光标行不变）。
        if let Some(row) = find_item_row(ocr, &target) {
            if row.in_use {
                if target.kind == items::ItemKind::ExpBoost {
                    self.active_exp = items::exp_multiplier(&row.text);
                }
                self.info(format!("「{label}」已在使用中，跳过购买"));
                self.bought.push(idx);
                return Some(Self::wait(1500));
            }
        }

        if self.item_row < 1 {
            self.item_row = 1;
            self.item_scan_steps = 0;
            self.item_stall_rounds = 0;
            self.item_last_rows = None;
            return Some(self.begin(&Self::rep(ActionKind::Up, 6), 1200));
        }

        let previous = self.candidate.take();
        let focus = detect_focused_item_text(frame, ocr);
        let step = if target.kind == crate::items::ItemKind::ExpBoost {
            let scan = items::item_scan_step_exp_boost(ocr, &target, focus.as_deref());
            if scan.is_none() && !self.focus_recheck {
                self.focus_recheck = true;
                self.effects.push(SideEffect::RefreshNavigation);
                return Some(StepOutcome::Wait);
            }
            self.focus_recheck = false;
            match scan {
                Some(action) => action,
                None if focus.as_deref().is_some_and(|f| f.contains("状态")) => ItemScanAction::Down,
                None => {
                    self.phase = PurchasePhase::Returning;
                    self.warn("目标可见但无法确定高亮行，返回主页重新核验");
                    return Some(self.begin_one(ActionKind::Back, 900));
                }
            }
        } else if focus
            .as_deref()
            .map(|f| item_line_matches(f, &target))
            .unwrap_or(false)
        {
            ItemScanAction::Stop
        } else {
            ItemScanAction::Down
        };

        if step == ItemScanAction::Stop {
            let Some(current) = focus.as_deref().and_then(|f| Selection::read(idx, &target, f, ocr)) else {
                self.phase = PurchasePhase::Returning;
                self.warn("物品标题或价格与目标不符，返回主页重新核验");
                return Some(self.begin_one(ActionKind::Back, 900));
            };
            if !previous.is_some_and(|p| p.matches(&current)) {
                self.candidate = Some(current);
                self.effects.push(SideEffect::RefreshNavigation);
                return Some(StepOutcome::Wait);
            }
            if let Some(ring) = dets
                .iter()
                .filter(|d| d.class == bot_engine::DetClass::FocusRing && d.score >= FOCUS_RING_MIN_SCORE)
                .max_by(|a, b| a.score.total_cmp(&b.score))
            {
                if (ring.cy() as f64 - current.y).abs() > FOCUS_RING_MAX_DY {
                    self.warn("YOLO 焦点框与像素高亮行不一致，等待复核");
                    self.focus_recheck = true;
                    return Some(StepOutcome::Wait);
                }
            }
            self.info(format!("复核命中「{label}」（高亮行：{}），打开购买框", current.text));
            self.pending = Some(current);
            self.selection_sent = false;
            self.points_before_confirm = None;
            self.expected_cost_before_confirm = None;
            self.item_scan_steps = 0;
            self.item_stall_rounds = 0;
            self.item_last_rows = None;
            return Some(self.begin_one(ActionKind::Confirm, 2500));
        }

        let rows_now = format!("{}|{}", rows_fingerprint(ocr), focus.as_deref().unwrap_or_default());
        if self.item_last_rows.as_deref() == Some(rows_now.as_str()) {
            self.item_stall_rounds = self.item_stall_rounds.saturating_add(1);
        } else {
            self.item_stall_rounds = 0;
        }
        self.item_last_rows = Some(rows_now);
        let at_bottom = self.item_stall_rounds >= STALL_TO_BOTTOM;
        let over_budget = self.item_scan_steps >= MAX_ITEM_SCAN;
        if at_bottom || over_budget {
            let why = if at_bottom {
                format!("列表已到底（连续 {STALL_TO_BOTTOM} 轮画面不变）")
            } else {
                format!("扫满 {MAX_ITEM_SCAN} 格")
            };
            let f = focus.clone().unwrap_or_else(|| "读不准".into());
            self.warn(format!(
                "逐行扫描未命中目标「{label}」：{why}（焦点：{f}），不购买、回主页重新核验"
            ));
            self.item_scan_steps = 0;
            self.item_stall_rounds = 0;
            self.item_last_rows = None;
            // 未买到：不碰道具行，B 退回主页让上层重新核验 —— **绝不记入已购**。
            self.phase = PurchasePhase::Returning;
            self.nav_attempts = 0;
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        self.item_scan_steps = self.item_scan_steps.saturating_add(1);
        if step == ItemScanAction::Up {
            let f = focus.clone().unwrap_or_else(|| "画面档位".into());
            self.info(format!(
                "逐行扫描：焦点档位越过目标「{label}」（焦点行：{f}），上移一格逼近"
            ));
            Some(self.begin_one(ActionKind::Up, 900))
        } else {
            Some(self.begin_one(ActionKind::Down, 900))
        }
    }

    fn step_returning(
        &mut self,
        _screen: Screen,
        points_page: bool,
        item_list: bool,
        league_home: bool,
    ) -> Option<StepOutcome> {
        if league_home {
            if self.insufficient_points {
                self.satisfied = true;
                self.insufficient_points = false;
                self.phase = PurchasePhase::Idle;
                self.nav_attempts = 0;
                self.info("积分不足，本场跳过道具核验并直接前往比赛");
                return Some(Self::wait(600));
            }
            // 回到主页：重新走面板核验（满足则回 Idle 让上层开赛）。
            self.phase = PurchasePhase::Idle;
            self.nav_attempts = 0;
            return Some(Self::wait(800));
        }
        if item_list || points_page {
            self.nav_attempts = self.nav_attempts.saturating_add(1);
            if self.nav_attempts > MAX_RETURN_ATTEMPTS {
                self.reset_phase("返回主页失败");
                return Some(StepOutcome::Wait);
            }
            return Some(self.begin_one(ActionKind::Back, 2200));
        }
        None
    }
}

/// 购买必须命中配置档位。仅判断已有物品时才允许更高档位。
fn item_line_matches(focus: &str, target: &ItemTarget) -> bool {
    match target.kind {
        crate::items::ItemKind::CoachBoost => focus.contains("教练"),
        crate::items::ItemKind::ConditionBoost => {
            target.expected_row().is_some() && focus.contains("状态")
                && focus.contains(items::cond_word(&target.level))
        }
        crate::items::ItemKind::ExpBoost => target.expected_row().is_some()
            && focus.split_once("经验").is_some_and(|(_, tier)| {
                !tier.contains("经验") && items::exp_multiplier(tier) == Some(items::exp_digit(&target.level))
            }),
    }
}

/// 列表区文字指纹（判断「画面有没有变」）。
fn rows_fingerprint(ocr: &OcrResult) -> String {
    ocr.lines()
        .into_iter()
        .filter(|l| l.y > ITEM_LIST_TOP_Y && l.y < ITEM_LIST_BOTTOM_Y)
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join("|")
}

/// 是不是「我的联赛积分」页：标题在顶部 + 「租借球员」选项。
///
/// 为什么必须两者都读：联赛主页里也有「我的联赛积分」字样，但都在 y>0.4；
/// 用 `y < 0.2` 的标题带 + 独有选项词就够区分。
pub fn is_points_page(ocr: &OcrResult) -> bool {
    let title = ocr
        .lines()
        .iter()
        .any(|l| l.y < 0.2 && l.text.contains("我的联赛积分"));
    title && ocr.joined_contains("租借球员")
}

/// 是不是「我的联赛物品」列表页。
///
/// 判据用固定 UI 词 +「至少有 2 行道具」，不用 YOLO 的 `item_row >= 2`：
/// 正式版在这里还要 `btn_back`，Rust 侧的探针没有目标检测，靠底栏「返回」词代替。
pub fn is_item_list(ocr: &OcrResult) -> bool {
    if !ocr.joined_contains("我的联赛物品") || !ocr.joined_contains("返回") {
        return false;
    }
    if ocr.joined_contains("商品详情") {
        return true;
    }
    let rows = ocr
        .lines()
        .iter()
        .filter(|l| l.y > ITEM_LIST_TOP_Y && l.y < ITEM_LIST_BOTTOM_Y)
        .filter(|l| {
            l.text.contains("经验值")
                || l.text.contains("状态")
                || l.text.contains("教练")
                || l.text.contains("使用中")
                || l.text.contains("有效场数")
                || l.text.contains("能力值")
        })
        .count();
    rows >= 2
}

/// 联赛主页焦点卡片白底检测（2026-12-16 国际服实机标定：焦点卡白底 0.87 vs 非焦点 0.02~0.06）。
///
/// 定位 5 张固定卡片的 OCR 词并在卡片区域采样纯白像素占比；仅在最高卡 `>= 0.45`
/// 且显著领先次高卡（`>= 2.5×`）时返回焦点卡名，否则返回 `None` 交由原盲归位兜底。
pub fn detect_league_home_focus(
    frame: Option<(&[u8], u32, u32)>,
    ocr: &OcrResult,
) -> Option<&'static str> {
    let (bgra, w, h) = frame?;
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    const CARDS: [&str; 5] = ["兑换积分", "前往比赛", "赛季纪录", "建议", "赛事信息"];
    let mut scores: Vec<(&'static str, f64)> = Vec::new();
    for &card in &CARDS {
        let Some(pos) = ocr
            .words
            .iter()
            .find(|word| word.x < 0.65 && word.y > 0.16 && word.y < 0.88 && word.norm().contains(card))
            .map(|word| (word.x, word.y))
        else {
            continue;
        };
        let xa = ((w as f64 * (pos.0 - 0.03)).max(0.0) as usize).min(w as usize - 1);
        let xb = ((w as f64 * (pos.0 + 0.10)).max(0.0) as usize).min(w as usize - 1);
        let ya = ((h as f64 * (pos.1 - 0.02)).max(0.0) as usize).min(h as usize - 1);
        let yb = ((h as f64 * (pos.1 + 0.06)).max(0.0) as usize).min(h as usize - 1);
        if xb <= xa || yb <= ya {
            continue;
        }
        let mut total = 0u32;
        let mut white = 0u32;
        let mut y = ya;
        while y <= yb {
            let mut x = xa;
            while x <= xb {
                let i = (y * w as usize + x) * 4;
                let b = bgra[i];
                let g = bgra[i + 1];
                let r = bgra[i + 2];
                total += 1;
                if r >= 210 && g >= 210 && b >= 210 {
                    white += 1;
                }
                x += 2;
            }
            y += 2;
        }
        if total > 0 {
            scores.push((card, white as f64 / total as f64));
        }
    }
    if scores.is_empty() {
        return None;
    }
    let best = scores
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let second = scores
        .iter()
        .filter(|(name, _)| *name != best.0)
        .map(|(_, r)| *r)
        .fold(0.0f64, f64::max);
    if best.1 >= 0.45 && best.1 >= second * 2.5 {
        return Some(best.0);
    }
    // 「赛程表」为大图卡片，聚焦时不是整块白底，而是向外放大并在底部纯黑边距
    // `y ∈ [0.672, 0.692], x ∈ [0.06, 0.31]` 绘制亮灰/白外框（实测 1.000 vs 非聚焦 0.000）。
    let xa = (w as f64 * 0.06) as usize;
    let xb = ((w as f64 * 0.31) as usize).min(w as usize);
    let ya = ((h as f64 * 0.672) as usize).min(h as usize - 1);
    let yb = ((h as f64 * 0.692) as usize).min(h as usize - 1);
    if xb > xa && yb >= ya {
        let span = (xb - xa) as f64;
        let mut best_row = 0usize;
        for y in ya..=yb {
            let mut cnt = 0usize;
            for x in xa..xb {
                let i = (y * w as usize + x) * 4;
                let b = bgra[i] as i32;
                let g = bgra[i + 1] as i32;
                let r = bgra[i + 2] as i32;
                let mx = r.max(g).max(b);
                let mn = r.min(g).min(b);
                if mx >= 90 && mx - mn <= 40 {
                    cnt += 1;
                }
            }
            if cnt > best_row {
                best_row = cnt;
            }
        }
        if best_row as f64 / span >= 0.50 {
            return Some("赛程表");
        }
    }
    None
}

/// 是不是联赛主页（有「前往比赛」= 上层没有弹窗盖着）。
pub fn is_league_home(ocr: &OcrResult) -> bool {
    ocr.joined_contains("前往比赛")
}

#[cfg(test)]
mod tests {
    #[test]
    fn deferred_retries_head_and_page_change_drops_plan() {
        let mut m = ItemPurchase::new(vec![]);
        assert_eq!(m.begin(&[ActionKind::Up, ActionKind::Confirm], 0), StepOutcome::Act(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Deferred);
        assert_eq!(m.queue.peek_for(m.queue_screen), Some(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        let _ = m.step(Screen::Loading, &ocr(vec![]), None);
        assert!(m.queue.is_empty());
    }

    use super::*;
    use bot_vision::OcrWord;

    fn word(text: &str, x: f64, y: f64) -> OcrWord {
        OcrWord::new(text, x, y, 0.20, 0.03)
    }

    fn ocr(words: Vec<OcrWord>) -> OcrResult {
        OcrResult {
            words,
            ..Default::default()
        }
    }

    /// 联赛主页：有「前往比赛」，右侧面板是「挑战」（默认态）。
    fn home_challenge() -> OcrResult {
        ocr(vec![
            word("我的联赛", 0.1, 0.06),
            word("前往比赛", 0.1, 0.25),
            word("挑战", 0.8, 0.40),
        ])
    }

    /// 联赛主页：右侧面板已切到「使用的物品」，缺 4x 经验加成。
    fn home_items_missing() -> OcrResult {
        ocr(vec![
            word("前往比赛", 0.1, 0.25),
            word("使用的物品", 0.8, 0.20),
            word("经验值:2x", 0.8, 0.40),
        ])
    }

    /// 联赛主页：面板已有使用中的 4x（满足配置）。
    fn home_items_satisfied() -> OcrResult {
        ocr(vec![
            word("前往比赛", 0.1, 0.25),
            word("使用的物品", 0.8, 0.20),
            word("经验值:4x 使用中", 0.8, 0.40),
        ])
    }

    fn items_page(rows: &[(&str, f64)]) -> OcrResult {
        let mut words = vec![
            word("我的联赛物品", 0.5, 0.10),
            word("返回", 0.5, 0.95),
        ];
        for (t, y) in rows {
            words.push(word(t, 0.45, *y));
        }
        ocr(words)
    }

    fn buyer_exp4x() -> ItemPurchase {
        ItemPurchase::new(vec![ItemTarget::new(crate::items::ItemKind::ExpBoost, "4x")])
    }

    /// 跑到「发出一个真正的按键」。
    fn run(b: &mut ItemPurchase, screen: Screen, o: &OcrResult) -> StepOutcome {
        for _ in 0..40 {
            match b.step(screen, o, None) {
                Some(StepOutcome::Wait) => continue,
                Some(other) => return other,
                None => return StepOutcome::Wait,
            }
        }
        StepOutcome::Wait
    }

    #[test]
    fn home_with_challenge_panel_flicks_right_first() {
        let mut b = buyer_exp4x();
        let out = run(&mut b, Screen::MainMenu, &home_challenge());
        assert_eq!(out, StepOutcome::Act(ActionKind::RsRight), "先右拨换面板");
        assert_eq!(b.phase(), PurchasePhase::PanelChecking);
    }

    #[test]
    fn items_panel_with_everything_owned_goes_straight_to_play() {
        let mut b = buyer_exp4x();
        let out = run(&mut b, Screen::MainMenu, &home_items_satisfied());
        // 满足后先把面板拨回去（右拨的逆操作），再交回上层开赛。
        assert_eq!(out, StepOutcome::Act(ActionKind::RsLeft));
        assert!(b.satisfied());
        assert_eq!(b.phase(), PurchasePhase::Idle);
    }

    #[test]
    fn missing_item_navigates_to_the_points_page() {
        let mut b = buyer_exp4x();
        let out = run(&mut b, Screen::MainMenu, &home_items_missing());
        assert_eq!(out, StepOutcome::Act(ActionKind::RsLeft), "先收回面板");
        assert_eq!(b.phase(), PurchasePhase::GoingPoints);
    }

    #[test]
    fn going_points_walks_only_the_certain_edges() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        // 主页：左×4 + 上×6 + 下 下 右 上 上 + A。
        let mut acts = Vec::new();
        for _ in 0..40 {
            match b.step(Screen::MainMenu, &home_items_missing(), None) {
                Some(StepOutcome::Act(a)) => {
                    acts.push(a);
                    if acts.len() >= 16 {
                        break;
                    }
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert_eq!(acts.first(), Some(&ActionKind::Left));
        assert_eq!(acts[4], ActionKind::Up, "左×4 之后开始上移");
        let tail = &acts[acts.len() - 6..];
        assert_eq!(
            tail,
            &[
                ActionKind::Down,
                ActionKind::Down,
                ActionKind::Right,
                ActionKind::Up,
                ActionKind::Up,
                ActionKind::Confirm
            ],
            "从前往比赛出发：下(赛程表) 下(赛事信息) 右(建议) 上(赛季纪录) 上(兑换积分) A"
        );
    }

    #[test]
    fn points_page_takes_the_right_hand_option() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        let o = ocr(vec![
            word("我的联赛积分", 0.5, 0.10),
            word("租借球员", 0.4, 0.50),
            word("我的联赛物品", 0.6, 0.50),
        ]);
        let out = run(&mut b, Screen::MainMenu, &o);
        assert_eq!(out, StepOutcome::Act(ActionKind::Right), "两个选项里选右边那个");
        assert_eq!(b.phase(), PurchasePhase::GoingItems);
    }

    #[test]
    fn entering_the_item_page_anchors_to_the_top() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingItems;
        let o = items_page(&[("经验值:2x", 0.40), ("经验值:4x", 0.50)]);
        let out = run(&mut b, Screen::MainMenu, &o);
        assert_eq!(out, StepOutcome::Act(ActionKind::Up), "先上移归位到列表顶部");
        assert_eq!(b.phase(), PurchasePhase::Buying);
    }

    #[test]
    fn buying_scrolls_down_until_the_tier_shows_up() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        // 列表页判据要求「至少 2 行道具」，只有一行会被当成「不是物品页」。
        let o = items_page(&[("状态:普通+", 0.30), ("经验值:2x", 0.40)]);
        let out = run(&mut b, Screen::MainMenu, &o);
        assert_eq!(out, StepOutcome::Act(ActionKind::Down), "没看到 4x 就继续往下扫");
    }

    #[test]
    fn visible_tier_without_focus_never_confirms() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let o = items_page(&[("经验值:2x", 0.40), ("经验值:4x", 0.55)]);
        let out = run(&mut b, Screen::MainMenu, &o);
        assert_ne!(out, StepOutcome::Act(ActionKind::Confirm));
        assert!(b.bought.is_empty());
    }

    fn sent_exp4(b: &mut ItemPurchase) {
        b.pending = Some(Selection { idx: 0, text: "经验值:4x".into(), y: 0.75, price: Some(9000) });
        b.selection_sent = true;
    }

    #[test]
    fn three_thousand_requires_the_right_icon_on_the_highlighted_card() {
        let mut pixels = vec![0u8; 1280 * 720 * 4];
        let y = 538.0 / 720.0;
        for row in 510..595 {
            for col in 203..270 {
                let i = (row * 1280 + col) * 4;
                pixels[i + 1] = 90;
                if (546..558).contains(&row) && col < 243 {
                    pixels[i + 2] = 90;
                }
            }
        }
        assert!(!same_price_icon(Some((&pixels, 1280, 720)), y, items::ItemKind::ExpBoost));
        for row in 510..595 {
            let i = (row * 1280 + 1060) * 4;
            pixels[i..i + 3].fill(115);
        }
        let frame = Some((pixels.as_slice(), 1280, 720));
        assert!(same_price_icon(frame, y, items::ItemKind::ExpBoost));
        assert!(!same_price_icon(frame, y, items::ItemKind::ConditionBoost));
        assert!(!same_price_icon(frame, y - 0.16, items::ItemKind::ExpBoost));
    }

    #[test]
    fn sent_two_x_selection_still_rejects_unverified_control_dialog() {
        let mut b = ItemPurchase::new(vec![ItemTarget::new(items::ItemKind::ExpBoost, "2x")]);
        b.phase = PurchasePhase::Buying;
        b.pending = Some(Selection { idx: 0, text: "经验值:2x".into(), y: 0.75, price: Some(3000) });
        b.selection_sent = true;
        let dialog = ocr(vec![word("使用物品", 0.5, 0.34), word("3,000", 0.51, 0.55),
            word("取消", 0.5, 0.65)]);
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::Back)));
    }

    #[test]
    fn refreshed_purchase_checks_the_list_before_any_retry() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        sent_exp4(&mut b);
        b.invalidate_plan();
        b.invalidate_plan();
        let page = items_page(&[("经验值:3x", 0.4), ("经验值:4x", 0.55)]);
        assert_eq!(b.step(Screen::ItemList, &page, None), Some(StepOutcome::Act(ActionKind::Back)));
        assert_eq!(b.phase(), PurchasePhase::Returning);
    }

    #[test]
    fn page_change_keeps_only_the_expected_purchase_confirmation() {
        for (next, allowed) in [
            (Screen::PurchaseDialog, true),
            (Screen::HasConfirm, true),
            (Screen::PaymentConfirmDialog, false),
            (Screen::MainMenu, false),
            (Screen::Loading, false),
        ] {
            let mut b = buyer_exp4x();
            b.phase = PurchasePhase::Buying;
            sent_exp4(&mut b);
            b.on_page_change(next);
            let dialog = ocr(vec![word("使用物品", 0.5, 0.3), word("9,000", 0.5, 0.5),
                word("取消", 0.5, 0.7)]);
            let expected = if allowed { ActionKind::UpConfirm } else { ActionKind::Back };
            assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(expected)));
        }
    }

    #[test]
    fn plan_invalidation_revokes_even_matching_payment() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.pending = Some(Selection { idx: 0, text: "经验值:4x".into(), y: 0.75, price: Some(9000) });
        b.selection_sent = true;
        b.verify_retries = 1;
        b.invalidate_plan();
        assert_eq!(b.phase(), PurchasePhase::Buying);
        assert_eq!(b.verify_retries, 1);
        assert!(b.pending.is_some() && b.candidate.is_none() && !b.selection_sent);
        let dialog = ocr(vec![word("使用物品", 0.5, 0.34), word("9,000", 0.51, 0.55),
            word("取消", 0.5, 0.65)]);
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::Back)));
    }

    #[test]
    fn only_a_verified_selection_can_pay_the_matching_amount() {
        for (price, allowed) in [("3,000", false), ("?", false), ("9,000", true)] {
            let dialog = ocr(vec![word("使用物品", 0.5, 0.34), word(price, 0.51, 0.55),
                word("9,000", 0.78, 0.55), word("取消", 0.5, 0.65)]);
            for sent in [false, true] {
                let mut b = buyer_exp4x();
                b.phase = PurchasePhase::Buying;
                sent_exp4(&mut b);
                b.selection_sent = sent;
                let action = if allowed && sent { ActionKind::UpConfirm } else { ActionKind::Back };
                assert_eq!(b.step(Screen::HasConfirm, &dialog, None), Some(StepOutcome::Act(action)));
            }
            let mut disabled = ItemPurchase::new(vec![]);
            assert_eq!(disabled.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::Back)));
        }
    }

    #[test]
    fn scrolling_from_exp_to_same_price_control_never_authorizes_payment() {
        let mut b = ItemPurchase::new(vec![ItemTarget::new(items::ItemKind::ExpBoost, "2x")]);
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let mut pixels = vec![0u8; 300 * 300 * 4];
        pixels[71 * 3600..79 * 3600].fill(255);
        let frame = Some((pixels.as_slice(), 300, 300));
        let exp = items_page(&[("状态杰出", 0.58), ("经验值2x", 0.75)]);
        assert_eq!(b.step(Screen::ItemList, &exp, frame), Some(StepOutcome::Wait));
        assert!(b.effects.iter().any(|e| matches!(e, SideEffect::RefreshNavigation)));
        let other = items_page(&[("经验值2x", 0.25), ("经验值4x", 0.58), ("控球99", 0.75)]);
        assert_eq!(b.step(Screen::ItemList, &other, frame), Some(StepOutcome::Wait));
        let dialog = ocr(vec![word("使用物品", 0.5, 0.34), word("3,000", 0.51, 0.55),
            word("取消", 0.5, 0.65)]);
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::Back)));
        assert!(b.bought.is_empty());
    }

    #[test]
    fn exp_purchase_checks_highlight_even_when_both_tiers_are_visible() {
        let o = items_page(&[("经验值加成 3×", 0.40), ("经验值加成 4x", 0.55)]);
        for (y, action) in [(40, ActionKind::Down), (55, ActionKind::Confirm)] {
            let mut b = buyer_exp4x();
            b.phase = PurchasePhase::Buying;
            b.item_row = 1;
            let mut pixels = vec![0u8; 300 * 300 * 4];
            pixels[(y - 4) * 3600..(y + 4) * 3600].fill(255);
            if action == ActionKind::Confirm {
                assert_eq!(b.step(Screen::MainMenu, &o, Some((&pixels, 300, 300))), Some(StepOutcome::Wait));
            }
            assert_eq!(
                b.step(Screen::MainMenu, &o, Some((&pixels, 300, 300))),
                Some(StepOutcome::Act(action))
            );
            assert!(b.bought.is_empty());
        }
    }

    #[test]
    fn deferred_exp_confirm_is_revalidated_and_sent_once() {
        let o = items_page(&[("经验值:3x 使用中", 0.40), ("经验值:4x", 0.55)]);
        let mut pixels = vec![0u8; 300 * 300 * 4];
        pixels[51 * 3600..59 * 3600].fill(255);
        let frame = Some((pixels.as_slice(), 300, 300));
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        assert_eq!(b.step(Screen::ItemList, &o, frame), Some(StepOutcome::Wait));
        for receipt in [bot_engine::ActionReceipt::Deferred, bot_engine::ActionReceipt::Failed,
            bot_engine::ActionReceipt::Sent] {
            assert_eq!(b.step(Screen::ItemList, &o, frame), Some(StepOutcome::Act(ActionKind::Confirm)));
            b.on_action_receipt(ActionKind::Confirm, receipt);
        }
        assert_eq!(b.step(Screen::ItemList, &o, frame), Some(StepOutcome::Wait));
        let dialog = ocr(vec![word("是否覆盖目前的物品？", 0.5, 0.35),
            word("经验值:3x 使用中", 0.5, 0.4), word("取消", 0.5, 0.7)]);
        b.cooldown = 0;
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::UpConfirm)));
        assert!(b.pending.is_some());
        let wrong = ocr(vec![word("是否覆盖目前的物品？", 0.5, 0.35),
            word("替换为经验值:2x", 0.5, 0.4), word("取消", 0.5, 0.7)]);
        assert_eq!(b.step(Screen::PurchaseDialog, &wrong, None), Some(StepOutcome::Act(ActionKind::Back)));
    }

    #[test]
    fn deferred_confirm_never_buys_a_non_exp_row_with_the_same_multiplier() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let mut pixels = vec![0u8; 300 * 300 * 4];
        pixels[51 * 3600..59 * 3600].fill(255);
        let frame = Some((pixels.as_slice(), 300, 300));
        let target = items_page(&[("经验值:3x", 0.4), ("经验值:4x", 0.55)]);
        assert_eq!(b.step(Screen::ItemList, &target, frame), Some(StepOutcome::Wait));
        assert_eq!(b.step(Screen::ItemList, &target, frame), Some(StepOutcome::Act(ActionKind::Confirm)));
        b.on_action_receipt(ActionKind::Confirm, bot_engine::ActionReceipt::Deferred);
        let other = items_page(&[("盘球 4x", 0.55), ("经验值:3x", 0.4)]);
        assert_ne!(b.step(Screen::ItemList, &other, frame), Some(StepOutcome::Act(ActionKind::Confirm)));
        assert!(b.bought.is_empty());
    }

    #[test]
    fn exp_dialog_waits_for_animation_and_ignores_background_tiers() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        sent_exp4(&mut b);
        b.cooldown = frames(2500);
        let early = ocr(vec![word("经验值:3x", 0.5, 0.4), word("取消", 0.5, 0.7)]);
        for _ in 0..frames(2500) {
            assert_eq!(b.step(Screen::PurchaseDialog, &early, None), Some(StepOutcome::Wait));
        }
        let dialog = ocr(vec![
            word("使用物品", 0.5, 0.3),
            word("经验值:3x", 0.45, 0.22),
            word("经验值:3x", 0.12, 0.4),
            word("按X 3", 0.32, 0.4),
            word("经验值:", 0.46, 0.4),
            word("4x", 0.57, 0.4),
            word("取消", 0.5, 0.7),
        ]);
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::UpConfirm)));
        assert!(b.pending.is_some());
        assert!(b.bought.is_empty());
    }

    #[test]
    fn purchase_prompt_misclassified_as_confirm_still_checks_the_body() {
        for screen in [Screen::HasConfirm, Screen::ItemList] {
            let mut b = buyer_exp4x();
            b.phase = PurchasePhase::Buying;
            sent_exp4(&mut b);
            let mut prompt = ocr(vec![
                word("使用物品", 0.5, 0.3),
                word("9,000", 0.5, 0.5),
                word("取消", 0.5, 0.7),
            ]);
            assert_eq!(b.step(screen, &prompt, None), Some(StepOutcome::Act(ActionKind::UpConfirm)));
            prompt.words[1].text = "按X 4 经验值:3x".into();
            assert_eq!(b.step(screen, &prompt, None), Some(StepOutcome::Act(ActionKind::Back)));
            assert!(b.pending.is_none() && b.bought.is_empty());
            assert!(b.effects.iter().any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "exp-dialog-back")));
        }
    }

    #[test]
    fn exp_dialog_requires_readable_tier_or_complete_generic_prompt() {
        let generic = ocr(vec![word("使用物品", 0.5, 0.3), word("取消", 0.5, 0.7)]);
        assert_eq!(check_exp_dialog(&generic, 4), Ok(None));
        assert!(check_exp_dialog(&OcrResult::default(), 4).is_err());
        for text in ["经验值:?", "按X 4 经验值:3x", "经验值:4x 经验值:2x"] {
            let mut dialog = generic.clone();
            dialog.words.push(word(text, 0.5, 0.45));
            assert!(check_exp_dialog(&dialog, 4).is_err(), "{text}");
        }
    }

    #[test]
    fn wrong_exp_dialog_cancels_the_pending_purchase() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        sent_exp4(&mut b);
        let dialog = ocr(vec![word("经验值加成 3 ×", 0.5, 0.4), word("确认", 0.5, 0.7)]);
        assert_eq!(b.step(Screen::PurchaseDialog, &dialog, None), Some(StepOutcome::Act(ActionKind::Back)));
        assert!(b.bought.is_empty());
    }

    #[test]
    fn an_item_already_in_use_is_skipped_without_pressing_anything() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let o = items_page(&[("状态:普通+", 0.30), ("经验值:4x 使用中", 0.40)]);
        let out = b.step(Screen::MainMenu, &o, None);
        assert_eq!(out, Some(StepOutcome::Wait), "已在使用中：不按键");
        assert_eq!(b.bought.len(), 1, "记入已处理，不再反复查它");
    }

    #[test]
    fn hitting_the_bottom_backs_out_without_buying() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        // 真实列表到底：光标动不了，行集合连续两轮不变。
        // 列表页判据要「至少 2 行道具」，所以这里放两行、且都不是目标档位。
        let o = items_page(&[("状态:普通+", 0.30), ("经验值:2x", 0.40)]);
        let mut out = StepOutcome::Wait;
        for _ in 0..40 {
            out = run(&mut b, Screen::MainMenu, &o);
            if out == StepOutcome::Act(ActionKind::Back) {
                break;
            }
        }
        assert_eq!(out, StepOutcome::Act(ActionKind::Back), "到底就退回主页");
        assert!(b.bought.is_empty(), "没买到就不能记入已购");
        assert_eq!(b.phase(), PurchasePhase::Returning);
    }

    #[test]
    fn scan_budget_stops_a_list_that_never_settles() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        b.item_scan_steps = MAX_ITEM_SCAN;
        let o = items_page(&[("状态:普通+", 0.30), ("经验值:2x", 0.40)]);
        let out = run(&mut b, Screen::MainMenu, &o);
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
        assert!(b.bought.is_empty());
    }

    #[test]
    fn an_insufficient_points_dialog_is_remembered_and_let_through() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let o = ocr(vec![word("积分不足", 0.5, 0.45), word("确认", 0.5, 0.60)]);
        let out = b.step(Screen::HasConfirm, &o, None);
        assert_eq!(out, None, "弹窗交给上层决定按什么");
        assert!(b.insufficient_points);
    }

    #[test]
    fn after_returning_to_the_home_page_the_flow_starts_over() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Returning;
        b.insufficient_points = true;
        let out = b.step(Screen::MainMenu, &home_items_missing(), None);
        assert_eq!(out, Some(StepOutcome::Wait));
        assert!(b.satisfied(), "积分不足：本场放弃核验，直接开赛");
        assert_eq!(b.phase(), PurchasePhase::Idle);
    }

    #[test]
    fn failed_exchange_navigation_cannot_fall_through_to_kickoff() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        b.verify_retries = MAX_VERIFY_RETRIES - 1;
        b.nav_attempts = MAX_POINTS_NAV_ATTEMPTS;
        let home = home_items_missing();
        assert_eq!(b.step(Screen::LeaguePage, &home, None), Some(StepOutcome::Wait));
        assert!(matches!(b.step(Screen::LeaguePage, &home, None), Some(StepOutcome::Error(_))));
        assert!(!b.satisfied());
    }

    #[test]
    fn exp_missing_rechecks_a_fresh_panel_before_using_a_retry() {
        let mut b = buyer_exp4x();
        let o = home_items_missing();
        assert_eq!(b.step(Screen::LeaguePage, &o, None), Some(StepOutcome::Wait));
        assert!(b.take_effects().contains(&SideEffect::RefreshNavigation));
        assert_eq!(b.verify_retries, 0);
        assert_eq!(b.step(Screen::LeaguePage, &home_items_satisfied(), None),
            Some(StepOutcome::Act(ActionKind::RsLeft)));
        assert!(b.satisfied());
    }

    #[test]
    fn a_lower_tier_then_missing_text_cannot_reuse_the_old_list_or_start_a_match() {
        let mut b = buyer_exp4x();
        b.active_exp = Some(4);
        assert_eq!(b.step(Screen::LeaguePage, &home_items_missing(), None), Some(StepOutcome::Wait));
        let lost_panel = ocr(vec![word("前往比赛", 0.1, 0.25)]);
        assert_eq!(b.step(Screen::LeaguePage, &lost_panel, None), Some(StepOutcome::Wait));
        let unreadable = ocr(vec![word("前往比赛", 0.1, 0.25), word("使用的物品", 0.8, 0.2)]);
        assert_eq!(b.step(Screen::LeaguePage, &unreadable, None), Some(StepOutcome::Act(ActionKind::RsLeft)));
        assert!(!b.satisfied());
        assert_eq!(b.phase(), PurchasePhase::GoingPoints);
    }

    #[test]
    fn only_verified_in_use_row_can_cover_an_unreadable_panel_for_this_match() {
        let home = ocr(vec![word("前往比赛", 0.1, 0.25), word("使用的物品", 0.8, 0.2)]);
        let list = items_page(&[("状态:普通+", 0.30), ("经验值:４ × 使用中", 0.40)]);
        for (panel, expected) in [(&home, true), (&home_items_missing(), false)] {
            let mut b = buyer_exp4x();
            b.phase = PurchasePhase::Buying;
            assert_eq!(b.step(Screen::ItemList, &list, None), Some(StepOutcome::Wait));
            assert_eq!(b.active_exp, Some(4));
            b.phase = PurchasePhase::Idle;
            run(&mut b, Screen::LeaguePage, panel);
            assert_eq!(b.satisfied(), expected);
            b.reset_after_match();
            assert_eq!(b.active_exp, None);
            run(&mut b, Screen::LeaguePage, &home);
            assert!(!b.satisfied());
        }
    }

    #[test]
    fn missing_exp_after_retries_blocks_kickoff() {
        let mut b = buyer_exp4x();
        b.verify_retries = MAX_VERIFY_RETRIES - 1;
        let out = run(&mut b, Screen::MainMenu, &home_items_missing());
        assert!(matches!(out, StepOutcome::Error(_)));
        assert!(!b.satisfied());
    }

    #[test]
    fn a_match_end_resets_everything_for_the_next_round() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.bought.push(0);
        b.satisfied = true;
        b.verify_retries = 2;
        b.item_row = 5;
        b.reset_after_match();
        assert_eq!(b.phase(), PurchasePhase::Idle);
        assert!(b.bought.is_empty());
        assert!(!b.satisfied(), "下一轮必须重新核验（加成道具只够几场）");
        assert_eq!(b.verify_retries, 0);
        assert_eq!(b.item_row, 0);
    }

    #[test]
    fn nothing_to_buy_never_intervenes() {
        let mut b = ItemPurchase::new(vec![]);
        assert_eq!(b.step(Screen::MainMenu, &home_challenge(), None), None);
    }

    #[test]
    fn an_in_match_screen_is_never_touched() {
        let mut b = buyer_exp4x();
        assert_eq!(b.step(Screen::InMatch, &home_challenge(), None), None);
        assert_eq!(b.phase(), PurchasePhase::Idle);
    }

    #[test]
    fn the_item_list_guard_needs_rows_and_a_back_button() {
        let mut words = vec![word("我的联赛物品", 0.5, 0.10)];
        words.push(word("经验值:2x", 0.45, 0.40));
        words.push(word("经验值:4x", 0.45, 0.50));
        assert!(!is_item_list(&ocr(words.clone())), "缺「返回」就不认");
        words.push(word("返回", 0.5, 0.95));
        assert!(is_item_list(&ocr(words)));
    }

    #[test]
    fn league_home_needs_the_go_match_button() {
        assert!(is_league_home(&home_challenge()));
        assert!(!is_league_home(&ocr(vec![word("挑战", 0.8, 0.4)])));
    }

    #[test]
    fn cn_going_points_clicks_exchange_word_first_then_falls_back() {
        let home_with_exchange = ocr(vec![
            word("前往比赛", 0.14, 0.24),
            word("挑战", 0.80, 0.40),
            word("兑换积分", 0.46, 0.48),
        ]);

        // 国服模式：前 2 次优先后台点击 OCR 识别到的「兑换积分」，第 3 次回退 16 键手柄盲归位
        let mut cn_buyer = buyer_exp4x().with_cn_click_nav(true);
        cn_buyer.phase = PurchasePhase::GoingPoints;
        assert_eq!(
            cn_buyer.step(Screen::LeaguePage, &home_with_exchange, None),
            Some(StepOutcome::Wait)
        );
        let fx = cn_buyer.take_effects();
        assert!(fx.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: false, .. }
            if (*x - 0.46).abs() < 1e-6 && (*y - 0.48).abs() < 1e-6
        )));

        cn_buyer.cooldown = 0;
        assert_eq!(
            cn_buyer.step(Screen::LeaguePage, &home_with_exchange, None),
            Some(StepOutcome::Wait)
        );
        cn_buyer.cooldown = 0;
        assert_eq!(
            cn_buyer.step(Screen::LeaguePage, &home_with_exchange, None),
            Some(StepOutcome::Act(ActionKind::Left)),
            "前两次点击未切页后必须回退原手柄盲归位"
        );

        // 国际服先点击一次，避免误入相邻卡片
        let mut intl_buyer = buyer_exp4x();
        intl_buyer.phase = PurchasePhase::GoingPoints;
        assert_eq!(
            intl_buyer.step(Screen::LeaguePage, &home_with_exchange, None),
            Some(StepOutcome::Wait)
        );
    }

    #[test]
    fn buying_falling_back_to_points_page_reenters_items_instead_of_stalling() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let pts = ocr(vec![
            word("我的联赛积分", 0.14, 0.10),
            word("租借球员", 0.20, 0.45),
            word("我的联赛物品", 0.48, 0.45),
        ]);
        // 还有待购项时回到积分页，必须重新进入物品页，绝不返回 None 导致卡死
        assert_eq!(
            b.step(Screen::PointsPage, &pts, None),
            Some(StepOutcome::Act(ActionKind::Right))
        );
        assert_eq!(b.phase(), PurchasePhase::GoingItems);
    }

    #[test]
    fn item_list_classified_as_has_confirm_never_backs_out_on_wrong_exp_row() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let page = items_page(&[("经验值 2x", 0.32), ("状态 普通+", 0.44)]);
        // 即使 YOLO 误把物品列表页判为 HasConfirm，只要页面本身是物品列表且无弹窗按钮词，
        // 绝不能按 Back 退出物品页，应正常向下扫描。
        assert_eq!(
            b.step(Screen::HasConfirm, &page, None),
            Some(StepOutcome::Act(ActionKind::Down))
        );
    }

    #[test]
    fn entering_item_page_sets_item_row_so_it_does_not_repeat_top_anchor() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingItems;
        let page = items_page(&[("经验值 2x", 0.32), ("状态 普通+", 0.44)]);
        assert_eq!(
            b.step(Screen::ItemList, &page, None),
            Some(StepOutcome::Act(ActionKind::Up))
        );
        assert_eq!(b.phase(), PurchasePhase::Buying);
        assert_eq!(b.item_row, 1, "进物品页已发过上移锚定，不得在 Buying 里再重复发第二轮");
    }

    #[test]
    fn middle_item_list_with_attribute_boosts_keeps_scrolling_down() {
        // 2026-12-16 13:15 实机回归：滚到「控球 99 / 积极性 99 / 速度 99 / FW球员能力值+」时，
        // 屏内无 经验值/状态/教练 字样，但有「有效场数」与底栏「商品详情」，必须继续下移扫描。
        let mut b = ItemPurchase::new(vec![ItemTarget::new(
            crate::items::ItemKind::CoachBoost,
            "",
        )]);
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        let mid_page = ocr(vec![
            word("我的联赛物品", 0.14, 0.10),
            word("控球 99", 0.25, 0.25),
            word("有效场数:1 场", 0.25, 0.29),
            word("积极性 99", 0.25, 0.42),
            word("有效场数:1 场", 0.25, 0.46),
            word("速度 99", 0.25, 0.58),
            word("FW球员能力值+", 0.25, 0.74),
            word("返回", 0.10, 0.92),
            word("商品详情", 0.56, 0.92),
        ]);
        assert!(is_item_list(&mid_page));
        assert_eq!(
            b.step(Screen::ItemList, &mid_page, None),
            Some(StepOutcome::Act(ActionKind::Down))
        );
    }

    fn league_home_frame_with_white_card(x: f64, y: f64) -> (Vec<u8>, u32, u32) {
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![30u8; (w * h * 4) as usize];
        let xa = ((w as f64 * (x - 0.04)).max(0.0) as usize).min(w as usize - 1);
        let xb = ((w as f64 * (x + 0.12)).max(0.0) as usize).min(w as usize - 1);
        let ya = ((h as f64 * (y - 0.03)).max(0.0) as usize).min(h as usize - 1);
        let yb = ((h as f64 * (y + 0.07)).max(0.0) as usize).min(h as usize - 1);
        for yy in ya..=yb {
            for xx in xa..=xb {
                let i = (yy * w as usize + xx) * 4;
                buf[i] = 248;
                buf[i + 1] = 248;
                buf[i + 2] = 248;
                buf[i + 3] = 255;
            }
        }
        (buf, w, h)
    }

    #[test]
    fn going_points_confirms_directly_when_already_focused_on_exchange_points() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        let home = ocr(vec![
            word("前往比赛", 0.14, 0.24),
            word("兑换积分", 0.42, 0.38),
            word("赛季纪录", 0.42, 0.57),
            word("建议", 0.42, 0.76),
            word("赛事信息", 0.14, 0.76),
        ]);
        let (px, w, h) = league_home_frame_with_white_card(0.42, 0.38);
        assert_eq!(
            b.step(Screen::LeaguePage, &home, Some((&px, w, h))),
            Some(StepOutcome::Act(ActionKind::Confirm))
        );
    }

    #[test]
    fn going_points_takes_shortest_path_from_season_record() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        let home = ocr(vec![
            word("前往比赛", 0.14, 0.24),
            word("兑换积分", 0.42, 0.38),
            word("赛季纪录", 0.42, 0.57),
        ]);
        let (px, w, h) = league_home_frame_with_white_card(0.42, 0.57);
        assert_eq!(
            b.step(Screen::LeaguePage, &home, Some((&px, w, h))),
            Some(StepOutcome::Act(ActionKind::Up))
        );
        assert_eq!(
            b.step(Screen::LeaguePage, &home, Some((&px, w, h))),
            Some(StepOutcome::Act(ActionKind::Confirm))
        );
    }

    #[test]
    fn going_points_detects_schedule_card_bottom_border_and_takes_5_key_path() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::GoingPoints;
        let home = ocr(vec![
            word("前往比赛", 0.14, 0.24),
            word("赛程表", 0.10, 0.38),
            word("兑换积分", 0.42, 0.38),
        ]);
        let (w, h) = (640u32, 360u32);
        let mut buf = vec![20u8; (w * h * 4) as usize];
        let y = (h as f64 * 0.678) as usize;
        for x in (w as f64 * 0.05) as usize..(w as f64 * 0.32) as usize {
            let i = (y * w as usize + x) * 4;
            buf[i] = 240;
            buf[i + 1] = 240;
            buf[i + 2] = 240;
            buf[i + 3] = 255;
        }
        // 赛程表 → 下 → 右 → 上 → 上 → A（绕开不确定的「赛程表→右」边）
        for expected in [
            ActionKind::Down,
            ActionKind::Right,
            ActionKind::Up,
            ActionKind::Up,
            ActionKind::Confirm,
        ] {
            assert_eq!(
                b.step(Screen::LeaguePage, &home, Some((&buf, w, h))),
                Some(StepOutcome::Act(expected))
            );
        }
    }

    #[test]
    fn find_my_league_items_word_rejects_merged_rent_player_row() {
        let separate = ocr(vec![
            word("我的联赛积分", 0.14, 0.10),
            word("租借球员", 0.20, 0.45),
            word("我的联赛物品", 0.56, 0.45),
        ]);
        assert_eq!(find_my_league_items_word(&separate), Some((0.56, 0.45)));

        let merged_only = ocr(vec![word("租借球员我的联赛物品", 0.38, 0.45)]);
        assert_eq!(find_my_league_items_word(&merged_only), None);

        let split = ocr(vec![
            word("我的联赛", 0.52, 0.45),
            word("物品", 0.60, 0.45),
        ]);
        let hit = find_my_league_items_word(&split);
        assert!(hit.is_some(), "拆词的「我的联赛」+「物品」应可定位");
    }

    #[test]
    fn cn_points_page_clicks_my_league_items_before_gamepad_fallback() {
        let pts = ocr(vec![
            word("我的联赛积分", 0.14, 0.10),
            word("租借球员", 0.20, 0.45),
            word("我的联赛物品", 0.56, 0.45),
        ]);
        let mut b = buyer_exp4x().with_cn_click_nav(true);
        b.phase = PurchasePhase::GoingPoints;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Wait));
        let fx1 = b.take_effects();
        assert!(fx1.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: false, .. }
            if (*x - 0.56).abs() < 1e-6 && (*y - 0.45).abs() < 1e-6
        )));

        // 第 1 次重试再次后台点击，之后依次回退 Right / Right+Right / Confirm
        b.cooldown = 0;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Wait));
        b.cooldown = 0;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Act(ActionKind::Right)));
        b.queue.clear();
        b.cooldown = 0;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Act(ActionKind::Right)));
        b.queue.clear();
        b.cooldown = 0;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Act(ActionKind::Confirm)));
        b.queue.clear();
        b.cooldown = 0;
        // 超过重试上限后记录精确导航失败原因
        b.verify_retries = MAX_VERIFY_RETRIES - 1;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Wait));
        let err = b.step(Screen::PointsPage, &pts, None);
        assert!(
            matches!(err, Some(StepOutcome::Error(ref s)) if s.contains("无法进入我的联赛物品页")),
            "err={err:?}"
        );
    }

    #[test]
    fn cn_buying_falling_back_to_points_page_clicks_items_word() {
        let pts = ocr(vec![
            word("我的联赛积分", 0.14, 0.10),
            word("租借球员", 0.20, 0.45),
            word("我的联赛物品", 0.56, 0.45),
        ]);
        let mut b = buyer_exp4x().with_cn_click_nav(true);
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        assert_eq!(b.step(Screen::PointsPage, &pts, None), Some(StepOutcome::Wait));
        assert_eq!(b.phase(), PurchasePhase::GoingItems);
        let fx = b.take_effects();
        assert!(fx.iter().any(|e| matches!(
            e,
            SideEffect::Click { x, y, foreground: false, .. }
            if (*x - 0.56).abs() < 1e-6 && (*y - 0.45).abs() < 1e-6
        )));
    }

    #[test]
    fn known_points_below_cheapest_missing_item_skips_shop() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::PanelChecking;
        b.panel_recheck = true;
        let out = b.step_with_context(
            Screen::LeaguePage,
            &home_items_missing(),
            None,
            &[],
            Some(5_000),
        );
        assert_eq!(out, None, "已知积分 5000 < 9000 时应跳过进店");
        assert!(b.satisfied());
        assert!(b.insufficient_points);
        assert_eq!(b.phase(), PurchasePhase::Idle);

        // 恰好等于参考价时不得跳过
        let mut eq_buyer = buyer_exp4x();
        eq_buyer.phase = PurchasePhase::PanelChecking;
        eq_buyer.panel_recheck = true;
        let eq_out = eq_buyer.step_with_context(
            Screen::LeaguePage,
            &home_items_missing(),
            None,
            &[],
            Some(9_000),
        );
        assert_eq!(eq_out, Some(StepOutcome::Act(ActionKind::RsLeft)));
        assert_eq!(eq_buyer.phase(), PurchasePhase::GoingPoints);
        assert!(!eq_buyer.satisfied());

        // 含未知参考价道具（如教练强化）时绝不瞎猜跳过
        let mut coach_buyer =
            ItemPurchase::new(vec![ItemTarget::new(items::ItemKind::CoachBoost, "")]);
        coach_buyer.phase = PurchasePhase::PanelChecking;
        let coach_out = coach_buyer.step_with_context(
            Screen::LeaguePage,
            &home_items_missing(),
            None,
            &[],
            Some(100),
        );
        assert_eq!(coach_out, Some(StepOutcome::Act(ActionKind::RsLeft)));
        assert_eq!(coach_buyer.phase(), PurchasePhase::GoingPoints);
        assert!(!coach_buyer.satisfied());
    }

    #[test]
    fn focus_ring_conflict_vetoes_confirm_and_waits() {
        let o = items_page(&[("经验值:3x", 0.40), ("经验值:4x", 0.55)]);
        let mut pixels = vec![0u8; 300 * 300 * 4];
        pixels[51 * 3600..59 * 3600].fill(255);
        let frame = Some((pixels.as_slice(), 300, 300));

        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        b.item_row = 1;
        // 第 1 拍建立 candidate
        assert_eq!(
            b.step_with_context(Screen::ItemList, &o, frame, &[], None),
            Some(StepOutcome::Wait)
        );
        // 第 2 拍高置信 FocusRing 指向另一行 (cy = 0.40 vs target_y = 0.55)
        let conflict_ring = [bot_engine::DetBox {
            class: bot_engine::DetClass::FocusRing,
            score: 0.90,
            x: 0.15,
            y: 0.36,
            w: 0.70,
            h: 0.08,
        }];
        assert_eq!(
            b.step_with_context(Screen::ItemList, &o, frame, &conflict_ring, None),
            Some(StepOutcome::Wait)
        );
        assert!(b.focus_recheck);
        assert!(b.pending.is_none());
        let fx = b.take_effects();
        assert!(
            fx.iter().any(|e| matches!(
                e,
                SideEffect::Log { level: "Warn", text }
                if text.contains("YOLO 焦点框与像素高亮行不一致，等待复核")
            )),
            "effects={fx:?}"
        );
    }

    #[test]
    fn deduction_mismatch_after_confirm_emits_warn_log() {
        let mut b = buyer_exp4x();
        b.phase = PurchasePhase::Buying;
        sent_exp4(&mut b);
        let dialog = ocr(vec![
            word("使用物品", 0.5, 0.30),
            word("9,000", 0.5, 0.50),
            word("取消", 0.5, 0.70),
        ]);
        assert_eq!(
            b.step_with_context(Screen::PurchaseDialog, &dialog, None, &[], Some(12_000)),
            Some(StepOutcome::Act(ActionKind::UpConfirm))
        );
        assert_eq!(b.points_before_confirm, Some(12_000));
        assert_eq!(b.expected_cost_before_confirm, Some(9_000));

        // 切回物品列表：待对账快照应保留
        b.on_page_change(Screen::ItemList);
        assert_eq!(b.points_before_confirm, Some(12_000));

        // 返回列表后仅扣了 3,000（余额 9,000），应产出扣费异常 Warn 并清空快照
        let mut after_list = items_page(&[("经验值:3x", 0.40), ("经验值:4x 使用中", 0.55)]);
        after_list.words.push(word("我的联赛积分 9,000", 0.82, 0.08));
        let _ = b.step_with_context(Screen::ItemList, &after_list, None, &[], None);
        assert_eq!(b.points_before_confirm, None);
        let fx = b.take_effects();
        assert!(
            fx.iter().any(|e| matches!(
                e,
                SideEffect::Log { level: "Warn", text }
                if text.contains("扣费异常") && text.contains("9000") && text.contains("3000")
            )),
            "effects={fx:?}"
        );
    }
}
