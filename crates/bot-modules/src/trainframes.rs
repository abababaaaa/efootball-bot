//! 训练帧采集（开发者选项）。
//!
//! 对应 C# `Scenarios/MyLeague/TrainingFrameCollectScenario.cs`。
//!
//! ## 它干什么
//!
//! 自动在游戏里走一遍「主菜单 → 比赛选择页 → 我的联赛/锦标赛/活动」，
//! 每到一个目标页就把当前画面存成训练样本。产出的图用来补 YOLO 训练集里
//! 最缺的那几类页面（真主菜单导航条、周活动卡片页、锦标赛卡片页）。
//!
//! ## 为什么不能顺手把所有页面都抓
//!
//! 训练集里「凑数的图」比「缺图」更糟：它会教模型把错误的东西当特征。
//! 所以本模块**只在认出来的页面上抓**（判据全部复用分类器同一份词表），
//! 认不出就 B 退重来，绝不把「当前不知道是哪」的画面当正样本写进去。
//!
//! ## 双集合
//!
//! - `captured`：**已处理**（含「找不到磁贴，跳过」）。
//! - `collected`：**真抓到图**。
//!
//! 两个集合分开是为了结束日志不说谎：跳过两页时不能报「5/5 全部采集完成」。
//! 这个区别来自 C# 侧原实现的注释，是踩过的坑。

use std::collections::VecDeque;
use std::time::Instant;

use bot_core::catalog::ids;
use bot_engine::decide::ActionKind;
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{ModuleContext, Scenario, StepOutcome};

/// 一个采集目标。
pub struct Target {
    /// 落盘用的标签（文件名的后半段）。
    pub tag: &'static str,
    /// 比赛选择页里要点的磁贴标题；`None` = 这个页面不用点磁贴就能到。
    pub tile: Option<&'static str>,
    /// 日志里给人看的名字。
    pub label: &'static str,
}

/// 采集目标表。顺序即执行顺序（主菜单和比赛页必须先抓，否则进门就看不到了）。
pub const TARGETS: &[Target] = &[
    Target {
        tag: "train_main_menu",
        tile: None,
        label: "主菜单",
    },
    Target {
        tag: "train_match_hub",
        tile: None,
        label: "比赛选择页",
    },
    Target {
        tag: "train_league_home",
        tile: Some("我的联赛"),
        label: "我的联赛主页",
    },
    Target {
        tag: "train_tournament_cards",
        tile: Some("锦标赛"),
        label: "锦标赛卡片页",
    },
    Target {
        tag: "train_weekly_cards",
        tile: Some("活动"),
        label: "周活动卡片页",
    },
];

/// 总时限。超过就收工 —— 这是安全网，不是正常出口。
///
/// 没有它的话，一旦某个页面永远认不出来，模块会无限 B 退，
/// 用户看到的就是「程序在动但什么都不产出」。
const TOTAL_MS: u128 = 8 * 60 * 1000;

/// 回主菜单的 B 退预算。超过就重置预算继续退（**不能改成抓图**）。
const BACK_BUDGET: u32 = 8;

/// 等比赛选择页的轮数上限。
const HUB_WAIT_ROUNDS: u32 = 10;

/// 磁贴扫描的右移格数上限。
const TILE_SCAN_MAX: u32 = 6;

/// 子页停留的轮数上限。
const SUBPAGE_ROUNDS: u32 = 12;

// 磁贴定位（`find_tile_offset` / `find_main_menu_match_offset`）已下沉到共享层
// `crate::hub_tile` —— 周活动 / AI 天梯 / 我的联赛都要用，留在开发者的训练帧
// 模块里别的模块就用不上，只能各抄一份（正是正式版 `HubTileLocator` 抽出来的原因）。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// 一路 B 退直到回主菜单。
    ToHome,
    /// 在主菜单，抓图后进比赛选择页。
    AtHome,
    /// 已经按了进门，等比赛选择页出现。
    ToHub,
    /// 在比赛选择页，挑一个磁贴进去。
    InHub,
    /// 在子页里，等它被认出来。
    InSubPage,
}

pub struct TrainFrames {
    phase: Phase,
    /// 只在构造/reset 时取一次。用 `Instant` 而不是外部时钟，
    /// 是为了不改 `ModuleContext` 的签名（那会牵动 13 处构造点）。
    started: Instant,
    /// 测试用：覆盖「已经跑了多久」，不碰真实时钟。
    elapsed_override: Option<u128>,
    /// 已处理的目标（含跳过）。
    captured: Vec<&'static str>,
    /// 真抓到图的目标。
    collected: Vec<&'static str>,
    /// 待发动作队列。一个 step 只发一个动作，所以「下×5」这类序列要排队。
    queue: VecDeque<ActionKind>,
    /// 当前正在处理的磁贴目标。
    pending: Option<&'static Target>,
    back_attempts: u32,
    rounds: u32,
    tile_scan_moves: u32,
    /// 待交给引擎的副作用（落盘请求 / 日志）。
    effects: Vec<SideEffect>,
    done: Option<String>,
}

impl Default for TrainFrames {
    fn default() -> Self {
        Self::new()
    }
}

impl TrainFrames {
    pub fn new() -> Self {
        Self {
            phase: Phase::ToHome,
            started: Instant::now(),
            elapsed_override: None,
            captured: Vec::new(),
            collected: Vec::new(),
            queue: VecDeque::new(),
            pending: None,
            back_attempts: 0,
            rounds: 0,
            tile_scan_moves: 0,
            effects: Vec::new(),
            done: None,
        }
    }

    fn elapsed_ms(&self) -> u128 {
        self.elapsed_override
            .unwrap_or_else(|| self.started.elapsed().as_millis())
    }

    fn info(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Info",
            text: text.into(),
        });
    }

    fn success(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Success",
            text: text.into(),
        });
    }

    fn warn(&mut self, text: impl Into<String>) {
        self.effects.push(SideEffect::Log {
            level: "Warn",
            text: text.into(),
        });
    }

    fn dump(&mut self, tag: &str, reason: impl Into<String>) {
        self.effects.push(SideEffect::Capture {
            tag: tag.to_string(),
            reason: reason.into(),
        });
    }

    /// 收工。返回 `Done` 让引擎把会话停掉（对应 C# 的 `_engine.Stop()`）。
    fn finish(&mut self, reason: &str) -> StepOutcome {
        let got: Vec<&str> = TARGETS
            .iter()
            .filter(|t| self.collected.contains(&t.tag))
            .map(|t| t.label)
            .collect();
        let skipped: Vec<&str> = TARGETS
            .iter()
            .filter(|t| self.captured.contains(&t.tag) && !self.collected.contains(&t.tag))
            .map(|t| t.label)
            .collect();
        let got_text = if got.is_empty() {
            "无".to_string()
        } else {
            got.join("、")
        };
        let mut text = format!("采集结束（{reason}）：抓到 [{got_text}]");
        if !skipped.is_empty() {
            text.push_str(&format!("；跳过 [{}]", skipped.join("、")));
        }
        self.success(text);
        self.done = Some(reason.to_string());
        StepOutcome::Done(reason.to_string())
    }

    fn queue_back(&mut self) {
        self.queue.push_back(ActionKind::Back);
    }

    fn queue_repeats(&mut self, action: ActionKind, times: u32) {
        for _ in 0..times {
            self.queue.push_back(action);
        }
    }

    /// 抓一个目标页（已抓过就忽略）。
    fn capture(&mut self, tag: &'static str, label: &'static str) {
        if self.captured.contains(&tag) {
            return;
        }
        self.captured.push(tag);
        self.collected.push(tag);
        self.dump(tag, format!("主动采集：{label}（{tag}）"));
        let n = self.collected.len();
        let total = TARGETS.len();
        self.success(format!("已采集：{label} [{tag}]  进度 {n}/{total}"));
    }
}

impl Scenario for TrainFrames {
    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.phase = Phase::ToHome;
    }

    fn id(&self) -> &'static str {
        ids::INTL_TRAIN_FRAMES
    }

    fn in_match(&self) -> bool {
        // 采集流程永远不进比赛，引擎的诊断可以全程放开。
        false
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        if let Some(reason) = self.done.clone() {
            return StepOutcome::Done(reason);
        }
        // 队列优先：一个 step 只发得出一个动作，序列必须逐拍挤出去。
        if let Some(action) = self.queue.pop_front() {
            return StepOutcome::Act(action);
        }
        if self.elapsed_ms() > TOTAL_MS {
            return self.finish("达到 8 分钟总时限");
        }

        let ocr = ctx.ocr;
        let is_main = is_main_menu(ocr);
        let is_hub = is_match_hub(ocr);

        if self.captured.len() >= TARGETS.len() {
            return self.finish("全部目标页已采集");
        }

        match self.phase {
            Phase::ToHome => {
                if is_main {
                    self.success("[训练帧] 已回主菜单，开始采集");
                    self.phase = Phase::AtHome;
                    self.back_attempts = 0;
                    return StepOutcome::Wait;
                }
                self.back_attempts += 1;
                if self.back_attempts > BACK_BUDGET {
                    // 退不出来就重置预算继续退 —— **绝不把这一帧当成主菜单存盘**。
                    self.warn(format!(
                        "[训练帧] 连续 B 退 {BACK_BUDGET} 次仍未回主菜单，重置预算继续尝试（不会抓非主菜单帧）"
                    ));
                    self.dump(
                        "train_home_stuck",
                        format!("B 退 {BACK_BUDGET} 次仍未回主菜单（当前 {:?}），继续尝试", ctx.screen),
                    );
                    self.back_attempts = 0;
                    return StepOutcome::Wait;
                }
                self.info(format!(
                    "[训练帧] 不在主菜单（{:?}），B 退收敛（{}/{BACK_BUDGET}）",
                    ctx.screen, self.back_attempts
                ));
                self.queue_back();
                StepOutcome::Wait
            }
            Phase::AtHome => {
                if !is_main {
                    self.phase = Phase::ToHome;
                    return StepOutcome::Wait;
                }
                self.capture("train_main_menu", "主菜单");
                // 回合里的「进入比赛」：下×5 到底 → 归位最左 → 右移 → A。
                let offset = crate::hub_tile::find_main_menu_match_offset(ocr);
                self.queue_repeats(ActionKind::Down, 5);
                self.queue_repeats(ActionKind::Left, 6);
                match offset {
                    Some(n) => {
                        self.info(format!(
                            "[训练帧] 主菜单导航：下×5→归位最左→右×{n}→A（比赛在第 {} 格）",
                            n + 1
                        ));
                        self.queue_repeats(ActionKind::Right, n as u32);
                    }
                    None => {
                        self.info("[训练帧] 主菜单导航：下×5→左×6→A（底部磁贴读不全，回退饱和归位）");
                        self.dump(
                            "menu_tile_ocr_incomplete",
                            "主菜单底部磁贴 OCR 读不全，回退固定左×6 导航",
                        );
                    }
                }
                self.queue.push_back(ActionKind::Confirm);
                self.phase = Phase::ToHub;
                self.rounds = 0;
                StepOutcome::Wait
            }
            Phase::ToHub => {
                if is_hub {
                    self.capture("train_match_hub", "比赛选择页");
                    self.phase = Phase::InHub;
                    self.tile_scan_moves = 0;
                    return StepOutcome::Wait;
                }
                self.rounds += 1;
                if self.rounds > HUB_WAIT_ROUNDS {
                    self.warn(format!(
                        "[训练帧] 等待比赛页超时（当前 {:?}），B 退回重新回主页",
                        ctx.screen
                    ));
                    // 卡片页/详情页一层退不干净时，流量要退回最外层重来。
                    self.queue_back();
                    self.phase = Phase::ToHome;
                    self.back_attempts = 0;
                    self.rounds = 0;
                    return StepOutcome::Wait;
                }
                StepOutcome::Wait
            }
            Phase::InHub => {
                if !is_hub {
                    self.queue_back();
                    self.phase = Phase::ToHub;
                    self.rounds = 0;
                    return StepOutcome::Wait;
                }
                if self.pending.is_none() {
                    // 挑下一个还没处理的磁贴目标。
                    let next = TARGETS
                        .iter()
                        .find(|t| t.tile.is_some() && !self.captured.contains(&t.tag));
                    match next {
                        Some(t) => {
                            self.pending = Some(t);
                            self.tile_scan_moves = 0;
                        }
                        None => return self.finish("磁贴目标已处理完"),
                    }
                }
                let target = self.pending.expect("上面刚填过");
                let tile = target.tile.expect("磁贴目标必有 tile");

                if let Some(offset) = crate::hub_tile::find_tile_offset(ocr, tile) {
                    self.info(format!(
                        "[训练帧] 比赛页 → {}（「{tile}」第 {} 磁贴）",
                        target.label,
                        offset + 1
                    ));
                    self.queue_repeats(ActionKind::Left, 6);
                    self.queue_repeats(ActionKind::Right, offset as u32);
                    self.queue.push_back(ActionKind::Confirm);
                    self.phase = Phase::InSubPage;
                    self.rounds = 0;
                    return StepOutcome::Wait;
                }

                // 读不到标题：先归位，再逐格右移扫描。
                if self.tile_scan_moves == 0 {
                    self.queue_repeats(ActionKind::Left, 6);
                    self.tile_scan_moves = 1;
                    self.info(format!("[训练帧] 磁贴行读不到「{tile}」，归位后逐格扫描"));
                    return StepOutcome::Wait;
                }
                if self.tile_scan_moves <= TILE_SCAN_MAX {
                    self.tile_scan_moves += 1;
                    self.queue.push_back(ActionKind::Right);
                    return StepOutcome::Wait;
                }

                // 扫完一遍还是没有：跳过这一页，绝不猜。
                self.warn(format!(
                    "[训练帧] 比赛页未找到「{tile}」磁贴，跳过 {}",
                    target.label
                ));
                self.dump(
                    "train_tile_not_found",
                    format!("比赛页未找到「{tile}」磁贴（扫了 {TILE_SCAN_MAX} 格）"),
                );
                self.captured.push(target.tag);
                self.pending = None;
                self.tile_scan_moves = 0;
                StepOutcome::Wait
            }
            Phase::InSubPage => {
                let target = match self.pending {
                    Some(t) => t,
                    None => {
                        self.phase = Phase::InHub;
                        return StepOutcome::Wait;
                    }
                };
                if let Some(tag) = collect_training_frame(ocr) {
                    if tag == target.tag {
                        self.capture(target.tag, target.label);
                    }
                }
                if self.captured.contains(&target.tag) {
                    self.info(format!("[训练帧] {} 处理完成，B 回比赛页", target.label));
                    self.queue_back();
                    self.phase = Phase::ToHub;
                    self.pending = None;
                    self.rounds = 0;
                    return StepOutcome::Wait;
                }
                self.rounds += 1;
                if self.rounds > SUBPAGE_ROUNDS {
                    self.warn(format!(
                        "[训练帧] 等待 {} 超时（当前 {:?}），B 退回重选",
                        target.label, ctx.screen
                    ));
                    self.dump(
                        "train_subpage_timeout",
                        format!("等待 {} 超时，B 退回重选", target.label),
                    );
                    self.queue_back();
                    self.captured.push(target.tag);
                    self.pending = None;
                    self.phase = Phase::ToHub;
                    self.rounds = 0;
                    return StepOutcome::Wait;
                }
                StepOutcome::Wait
            }
        }
    }

    fn reset(&mut self) {
        let elapsed = self.elapsed_override;
        *self = Self::new();
        self.elapsed_override = elapsed;
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }
}

// MARK: 页面判据（全部移植自 C# MatchBrain / HubTileLocator）

/// 主菜单导航条：左上角「游戏主菜单」+ 商店 + 学院 三词同屏。
pub fn is_main_menu(ocr: &OcrResult) -> bool {
    let has_title = ocr
        .lines()
        .iter()
        .any(|l| l.y < 0.20 && l.text.contains("游戏主菜单"));
    has_title && ocr.contains("商店") && ocr.contains("学院")
}

/// 比赛选择页（磁贴行）。
pub fn is_match_hub(ocr: &OcrResult) -> bool {
    let has_tile_words = ocr.contains("锦标赛")
        || ocr.contains("自定义")
        || ocr.contains("活动")
        || ocr.contains("我的联赛")
        || ocr.contains("友谊")
        || ocr.contains("联赛");
    if !has_tile_words {
        return false;
    }
    if ocr.contains("锦标赛") && ocr.contains("争取升级至更高组别") {
        return true;
    }
    ocr.lines().iter().any(|l| {
        l.y < 0.25
            && l.text.replace(' ', "").contains("比赛")
            && !l.text.contains("前往")
            && !l.text.contains("排名")
            && !l.text.contains("记录")
    })
}

/// 判当前帧属于哪一类「模型优化想要的页面」，返回标签。
///
/// 顺序即优先级：弹窗盖主菜单 > 真主菜单 > 周活动卡片 > 锦标赛卡片 > 比赛页 > 联赛主页。
/// 「联赛主页」放最后，否则周活动页上的「前往比赛」会把它抢走。
pub fn collect_training_frame(ocr: &OcrResult) -> Option<&'static str> {
    let nav_bar = is_main_menu(ocr);

    // ① 弹窗盖住主菜单：导航条可见 + 弹窗词同屏。
    let popup_word = ocr.contains("覆盖目前的物品")
        || ocr.contains("关键比赛")
        || ocr.contains("确认")
        || ocr.contains("使用物品");
    if nav_bar && popup_word {
        return Some("train_popup_over_menu");
    }

    // ② 干净的主菜单导航条。
    if nav_bar {
        return Some("train_main_menu");
    }

    // ③ 周活动卡片页。
    if has_weekly_evidence(ocr) {
        return Some("train_weekly_cards");
    }

    // ④ 锦标赛卡片页：标题 + 卡片上的「查看」/Ranking。
    let tournament_title = ocr.contains("锦标赛") || ocr.contains("Championship");
    let tournament_card =
        ocr.contains("查看") && (ocr.contains("Ranking") || ocr.contains("已结束"));
    if tournament_title && tournament_card {
        return Some("train_tournament_cards");
    }

    // ⑤ 比赛选择页。
    if is_match_hub(ocr) {
        return Some("train_match_hub");
    }

    // ⑥ 联赛主页。
    if ocr.contains("前往比赛") || ocr.contains("下个赛季") {
        return Some("train_league_home");
    }

    None
}

/// 周活动证据词表（与联赛门控共用同一份，别的地方也按这个来）。
fn has_weekly_evidence(ocr: &OcrResult) -> bool {
    (ocr.contains("对阵AI") && !ocr.contains("对阵AI类别"))
        || (ocr.contains("对阵玩家") && !ocr.contains("对阵玩家类别"))
        || ocr.contains("赛事等级")
        || ocr.contains("Team Effort")
        || ocr.contains("巡回活动")
        || ocr.contains("结束倒数")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_engine::decide::Screen;
    use bot_vision::OcrWord;

    fn ocr(words: &[(&str, f64, f64)]) -> OcrResult {
        OcrResult {
            words: words
                .iter()
                .map(|(t, x, y)| OcrWord::new(*t, *x, *y, 0.1, 0.02))
                .collect(),
            ..Default::default()
        }
    }

    fn ctx<'a>(ocr: &'a OcrResult, screen: Screen) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak: 1,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: crate::ModuleConfig::default(),
        }
    }

    fn main_menu() -> OcrResult {
        ocr(&[
            ("游戏主菜单", 0.10, 0.05),
            ("商店", 0.20, 0.09),
            ("学院", 0.30, 0.09),
        ])
    }

    #[test]
    fn main_menu_needs_navbar_plus_two_tiles() {
        assert!(is_main_menu(&main_menu()));
        // 缺「学院」就不算：只有「游戏主菜单」一个词时可能是别的页面。
        assert!(!is_main_menu(&ocr(&[
            ("游戏主菜单", 0.10, 0.05),
            ("商店", 0.20, 0.09),
        ])));
    }

    #[test]
    fn match_hub_needs_tile_words_and_title_row() {
        let hub = ocr(&[
            ("比赛", 0.50, 0.18),
            ("锦标赛", 0.20, 0.55),
            ("活动", 0.50, 0.55),
            ("我的联赛", 0.80, 0.55),
        ]);
        assert!(is_match_hub(&hub));
        // 「前往比赛」那一行是联赛主页，不能当比赛页。
        let league = ocr(&[("前往比赛", 0.50, 0.18), ("我的联赛", 0.80, 0.55)]);
        assert!(!is_match_hub(&league));
    }

    #[test]
    fn collect_training_frame_priority() {
        // 导航条 + 弹窗词 → 弹窗盖主菜单，而不是纯主菜单。
        let mut popup = main_menu();
        popup
            .words
            .push(OcrWord::new("确认", 0.50, 0.50, 0.1, 0.02));
        assert_eq!(
            collect_training_frame(&popup),
            Some("train_popup_over_menu")
        );
        assert_eq!(collect_training_frame(&main_menu()), Some("train_main_menu"));
        // 「前往比赛」= 联赛主页。
        let league = ocr(&[("前往比赛", 0.50, 0.80)]);
        assert_eq!(collect_training_frame(&league), Some("train_league_home"));
        // 什么都不像 → None，绝不硬塞一个标签。
        assert_eq!(collect_training_frame(&ocr(&[("你好", 0.5, 0.5)])), None);
    }

    #[test]
    fn first_step_backs_out_until_main_menu() {
        let mut m = TrainFrames::new();
        let unknown = ocr(&[("某个不知道哪一页", 0.5, 0.5)]);
        let out = m.step(&ctx(&unknown, Screen::Unknown));
        // 队列里的 B 排在后面：这一拍先只登记「不在主菜单」。
        assert_eq!(out, StepOutcome::Wait);
        let out = m.step(&ctx(&unknown, Screen::Unknown));
        assert_eq!(out, StepOutcome::Act(ActionKind::Back));
    }

    #[test]
    fn main_menu_captures_then_navigates() {
        let mut m = TrainFrames::new();
        let menu = main_menu();
        // 第一拍：认回主菜单。
        assert_eq!(m.step(&ctx(&menu, Screen::MainMenu)), StepOutcome::Wait);
        // 第二拍：抓图 + 排入导航序列。
        assert_eq!(m.step(&ctx(&menu, Screen::MainMenu)), StepOutcome::Wait);
        assert!(m.collected.contains(&"train_main_menu"));
        // 导航序列：下×5。
        for _ in 0..5 {
            assert_eq!(
                m.step(&ctx(&menu, Screen::MainMenu)),
                StepOutcome::Act(ActionKind::Down)
            );
        }
        for _ in 0..6 {
            assert_eq!(
                m.step(&ctx(&menu, Screen::MainMenu)),
                StepOutcome::Act(ActionKind::Left)
            );
        }
        // 最后一定是 A。
        let mut last = StepOutcome::Wait;
        while let StepOutcome::Act(a) = m.step(&ctx(&menu, Screen::MainMenu)) {
            last = StepOutcome::Act(a);
        }
        assert_eq!(last, StepOutcome::Act(ActionKind::Confirm));
    }

    #[test]
    fn effects_carry_capture_requests() {
        let mut m = TrainFrames::new();
        let menu = main_menu();
        m.step(&ctx(&menu, Screen::MainMenu));
        m.step(&ctx(&menu, Screen::MainMenu));
        let effects = m.take_effects();
        assert!(effects.iter().any(|e| matches!(
            e,
            SideEffect::Capture { tag, .. } if tag == "train_main_menu"
        )));
        // 取走即清空。
        assert!(m.take_effects().is_empty());
    }

    #[test]
    fn deadline_finishes_instead_of_looping_forever() {
        let mut m = TrainFrames::new();
        m.elapsed_override = Some(TOTAL_MS + 1);
        let unknown = ocr(&[("x", 0.5, 0.5)]);
        match m.step(&ctx(&unknown, Screen::Unknown)) {
            StepOutcome::Done(reason) => assert!(reason.contains("8 分钟")),
            other => panic!("应到时收工，实际 {other:?}"),
        }
    }

    #[test]
    fn reset_clears_progress() {
        let mut m = TrainFrames::new();
        let menu = main_menu();
        m.step(&ctx(&menu, Screen::MainMenu));
        m.step(&ctx(&menu, Screen::MainMenu));
        assert!(!m.collected.is_empty());
        m.reset();
        assert!(m.collected.is_empty());
        assert!(m.captured.is_empty());
        assert!(m.queue.is_empty());
    }
}
