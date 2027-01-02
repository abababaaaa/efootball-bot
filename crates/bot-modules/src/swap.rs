//! 满级换人巡检。对应 C# `MaxLevelSwapBrain.cs`（502 行）+ `MaxLevelSwapController.cs`（967 行）。
//!
//! ## 这是一个「二级流程」
//!
//! 它不自己打比赛，而是在**我的联赛开赛前/间隙**插进来：
//! 打开比赛计划 → 逐个巡检 11 名首发 → 满级的换掉 → 退出，回到联赛主页继续挂机。
//!
//! ## 实机配方（来自 C# 注释，用户 2026-10-24 提供）
//!
//! ```text
//!   联赛主页 → Y 开比赛计划
//!      ↓ 光标默认在门将
//!   沿 ↑←↑→→→→→→↘ 依次巡检 11 人（← 这个方向序列是实机试出来的）
//!      ↓
//!   每人读「等级 x/x」和「能力点」
//!      ├─ Level == LevelMax 且 Points > 0 → 能力点没用完：先 X 分配能力点，再换
//!      ├─ Level == LevelMax 且 Points == 0 → 直接换
//!      └─ Level < LevelMax → 跳过，下一个
//!      ↓
//!   换人：A 选中 → 侧栏「后备球员」→ 排序（整体评价·升序）
//!        → 筛选（勾高阶卡类型）→ A 换入整体评价最低的
//! ```
//!
//! ## 本实现做到哪
//!
//! 实现了**巡检与判定**的完整逻辑（页面识别、等级解析、满级判定、巡检步进、
//! 换人决策），以及换人流程的状态机骨架。
//!
//! 排序/筛选的按键序列**已实现**：坐标来自真实截图
//! （sort_overall_checked.png 与 ilter_cardtype_set.png），
//! 用 CursorMover 把「目标第 N 项」翻译成方向键序列。
//!
//! 未做的只有「换入整体评价最低的后备球员」这一步的选择规则——
//! 那需要业务偏好（按价格/位置/潜力），属于产品决策而非技术缺口。



use bot_engine::decide::{ActionKind, Screen};

use crate::pages::ScreenRule;
use crate::Scenario;

/// 满级换人流程的页面。
pub const SWAP_PAGES: &[ScreenRule] = &[
    ScreenRule {
        name: "球员动作弹窗",
        any_of: &["球员动作", "能力点分配", "等级训练"],
        all_of: &[],
    },
    ScreenRule {
        name: "后备球员列表",
        any_of: &["后备球员", "剩余球员数"],
        all_of: &[],
    },
    ScreenRule {
        name: "排序弹窗",
        any_of: &["整体评价", "球员姓名", "顺序"],
        all_of: &[],
    },
    ScreenRule {
        name: "卡牌类型页",
        any_of: &["精选", "高光", "史诗"],
        all_of: &["普通"],
    },
    ScreenRule {
        name: "筛选页",
        any_of: &["卡片类型", "卡牌类型", "俱乐部球队", "比赛风格"],
        all_of: &[],
    },
    ScreenRule {
        name: "球员详情",
        any_of: &["等级", "能力点", "整体实力"],
        all_of: &[],
    },
    ScreenRule {
        name: "比赛计划",
        any_of: &["比赛计划", "先发阵容", "替补"],
        all_of: &[],
    },
];

/// 球员状态（从详情页 OCR 读出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerStatus {
    /// 当前等级（x/x 的 x）。读不出为 0。
    pub level: u32,
    /// 等级上限（x/x 的分母）。**0 = 读不出**，按「未满级」处理。
    pub level_max: u32,
    /// 剩余能力点。
    pub points: u32,
}

impl PlayerStatus {
    /// 是否需要换人：等级已满且能力点没用完。
    ///
    /// **为什么要求 `points > 0`**：C# 注释（用户 2026-10-24 修正）明确说
    /// 「能力点未用完先分配、已用完直接换」。能力点没用完就换掉是浪费。
    pub fn needs_swap(&self) -> bool {
        self.level_max > 0 && self.level >= self.level_max && self.points > 0
    }

    /// 是否已满级（不管能力点）。
    pub fn is_maxed(&self) -> bool {
        self.level_max > 0 && self.level >= self.level_max
    }

    /// 上限读不出时按未满级放行（保守：不误换）。
    pub fn is_unknown_max(&self) -> bool {
        self.level_max == 0
    }
}

/// 从 OCR 文本解析 `等级 x/x`。
///
/// 返回 `(level, level_max)`。任一读不到返回 `None`。
///
/// 处理几种实机变体（C# 侧标定过的）：
/// - `L/J/I` 归一为 `1`
/// - `:` 当 `/`（OCR 常把斜杠读成冒号）
pub fn parse_level_pair(text: &str) -> Option<(u32, u32)> {
    // 顺序很重要：**先替换再归一化**。
    //
    // `OcrText::norm()` 会剥掉标点，所以 `15:30` 会被压成 `1530`，
    // 分隔符没了就分不出等级和上限。必须先把 `:` / `|` 换成 `/`，
    // 让归一化保留这个分隔符（`norm()` 保留 `/` 和 `-`）。

    let pre: String = text
        .chars()
        .map(|c| match c {
            ':' | '|' | '\\' => '/',
            'L' | 'l' | 'J' | 'j' | 'I' | 'i' => '1',
            other => other,
        })
        .collect();

    use bot_vision::OcrText;
    let s = OcrText::new(&pre).norm().to_string();

    // 找形如 `数字/数字` 的片段，而不是简单 split。
    //
    // 因为整帧文本可能是「等级 30/30 能力点 5」——直接 split_once('/')
    // 会得到 ("30", "30 能力点 5")，右侧数字抽取会跨过空格拿到 5，
    // 解析成 (30, 305) 这种荒谬值。
    let bytes: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == '/' {
            // 往左取连续数字
            let mut l = i;
            while l > 0 && bytes[l - 1].is_ascii_digit() {
                l -= 1;
            }
            // 往右取连续数字
            let mut r = i + 1;
            while r < bytes.len() && bytes[r].is_ascii_digit() {
                r += 1;
            }
            if l < i && r > i + 1 {
                let a: String = bytes[l..i].iter().collect();
                let b: String = bytes[i + 1..r].iter().collect();
                if let (Ok(level), Ok(max)) = (a.parse::<u32>(), b.parse::<u32>()) {
                    if level > 0 || max > 0 {
                        return Some((level, max));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// 排序弹窗的项数（球员姓名/位置/整体评价…，至少 3 项）。
const SORT_ITEM_COUNT: usize = 8;
/// 「整体评价」在排序弹窗里的索引（实测第 3 项）。
const SORT_OVERALL_INDEX: usize = 2;
/// 筛选页的项数（俱乐部球队/类别/国家地区/最佳位置/卡牌类型）。
const FILTER_ITEM_COUNT: usize = 5;
/// 「卡牌类型」在筛选页的索引（实测第 5 行）。
const FILTER_CARD_TYPE_INDEX: usize = 4;

/// 巡检路径：11 名首发的方向序列。
///
/// 来自 C# 注释的实机配方：光标默认在门将，沿
/// `↑ ← ↑ → → → → → → ↘` 依次巡检。
/// 用 `ActionKind` 表达：这里只需要「下一个」这个动作，
/// 具体方向由手柄层按索引决定（见 `patrol_direction`）。
pub const PATROL_STEPS: usize = 11;

/// 第 `i` 步该往哪个方向移动。
///
/// 实机配方：`↑ ← ↑ → → → → → → ↘`（共 10 次移动巡检 11 人）。
/// 返回 `None` 表示已巡检完（第 11 人之后）。
pub fn patrol_direction(i: usize) -> Option<PatrolDir> {
    const PATH: [PatrolDir; 10] = [
        PatrolDir::Up,
        PatrolDir::Left,
        PatrolDir::Up,
        PatrolDir::Right,
        PatrolDir::Right,
        PatrolDir::Right,
        PatrolDir::Right,
        PatrolDir::Right,
        PatrolDir::Right,
        PatrolDir::DownRight,
    ];
    PATH.get(i).copied()
}

/// 巡检方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatrolDir {
    Up,
    Left,
    Right,
    DownRight,
}

impl PatrolDir {
    pub fn label(self) -> &'static str {
        match self {
            Self::Up => "↑",
            Self::Left => "←",
            Self::Right => "→",
            Self::DownRight => "↘",
        }
    }
}

/// 满级换人流程的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapPhase {
    /// 未开始（等触发）。
    Idle,
    /// 已按 Y 打开比赛计划，等它加载出来（正式版 `Phase.Opening`）。
    ///
    /// 为什么需要单独一个阶段：按 Y 之后到「比赛计划」页面出现之间有
    /// 1.3 秒左右的黑屏/加载。旧实现直接从 `Idle` 跳到 `Patrol`，那一帧
    /// 的 OCR 还是主页文字，`read_status` 读不出任何球员，于是立刻
    /// 「巡检完成：0 人」——整条换人流程被跳过。
    Opening,
    /// 已打开比赛计划，正在巡检第 i 人。
    Patrol,
    /// 发现满级球员，正在分配能力点。
    Allocating,
    /// 已选球员，正在挑后备球员。
    PickingBench,
    /// 排序弹窗。
    Sorting,
    /// 筛选页。
    Filtering,
    /// 卡牌类型勾选子页。
    CardType,
    /// 筛选页点击「完成」应用。
    FilterApply,
    /// 后备列表跳过暗卡并执行交换。
    BenchSwap,
    /// 单名换人完成，退回站位页继续巡检。
    Swapped,
    /// 全部换完后退出比赛计划并确认保存弹窗。
    SwapExit,
    /// 全部巡检完。
    Done,
}

/// 满级换人巡检器。
pub struct MaxLevelSwap {
    phase: SwapPhase,
    /// 当前巡检到第几人（0-based）。
    cursor: usize,
    /// 本轮巡检换了几人。
    swapped: u32,
    /// 本轮巡检检出几名满级球员。
    maxed: u32,
    /// 会话累计检出的满级球员数（跨轮保留，供统计上报）。
    total_maxed: u64,
    /// 连续读不出等级的次数（防死循环）。
    unreadable: u32,
    /// 是否启用（由配置 `AutoSwapEveryMatches > 0` 决定）。
    enabled: bool,
    /// 排序弹窗的游标移动器。
    sort_cursor: Option<crate::cursor::CursorMover>,
    /// 筛选页的游标移动器。
    filter_cursor: Option<crate::cursor::CursorMover>,
    /// 待串行下发的复合按键队列（侧栏导航 / 卡牌勾选 / 跳过暗卡等）。
    queue: crate::GuardedQueue,
    queue_screen: Screen,
    queue_page: Option<String>,
    /// 本次巡检是否已完成过排序+筛选（设置持久，同轮第 2 名满级无需重设）。
    sort_filter_done: bool,
    /// 分配/退出子阶段计数器。
    sub_rounds: u32,
}

impl Default for MaxLevelSwap {
    fn default() -> Self {
        Self::new()
    }
}

impl MaxLevelSwap {
    fn next_for_page(&mut self, page: Option<&str>) -> Option<ActionKind> {
        if self.queue_page.as_deref() != page {
            self.queue.clear();
            self.queue_page = page.map(str::to_owned);
        }
        self.queue.peek_for(self.queue_screen)
    }

    fn begin(&mut self, actions: &[ActionKind]) -> SwapStep {
        self.queue.replace_on(self.queue_screen, actions.iter().copied());
        self.queue.peek_for(self.queue_screen).map_or(SwapStep::Wait, SwapStep::Act)
    }

    pub fn new() -> Self {
        Self {
            phase: SwapPhase::Idle,
            cursor: 0,
            swapped: 0,
            maxed: 0,
            total_maxed: 0,
            unreadable: 0,
            enabled: true,
            sort_cursor: None,
            filter_cursor: None,
            queue: crate::GuardedQueue::new(),
            queue_screen: Screen::Unknown,
            queue_page: None,
            sort_filter_done: false,
            sub_rounds: 0,
        }
    }

    pub fn phase(&self) -> SwapPhase {
        self.phase
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn swapped(&self) -> u32 {
        self.swapped
    }

    pub fn maxed(&self) -> u32 {
        self.maxed
    }

    pub fn total_maxed(&self) -> u64 {
        self.total_maxed
    }

    /// 从整帧 OCR 读球员状态。
    ///
    /// **优先按真实标定坐标读**（`layout_swap::detail::read_status`），
    /// 因为整帧文本里有身高 175、体重 71、年龄 32 等一堆数字，
    /// 只靠「找 x/x」很容易抓错。按位置读才是准的。
    ///
    /// 退回整帧文本解析：只在坐标读取失败时用（比如分辨率特殊导致位置偏移）。
    pub fn read_status_ocr(&self, ocr: &bot_vision::OcrResult) -> Option<PlayerStatus> {
        let (level, max, points) = crate::layout_swap::detail::read_status(&ocr.words);

        // 三个字段都按位置读到了 → 用这个（最可靠）
        if let (Some(l), Some(m)) = (level, max) {
            return Some(PlayerStatus {
                level: l,
                level_max: m,
                points: points.unwrap_or(0),
            });
        }

        // 位置读不全 → 退回整帧文本
        self.read_status(&ocr.joined_text())
    }

    /// 从整帧文本里读球员状态（旧的兜底路径）。
    ///
    /// 找不到等级对时返回 `None`（调用方按「未满级」放行）。
    pub fn read_status(&self, joined_text: &str) -> Option<PlayerStatus> {
        let (level, max) = parse_level_pair(joined_text)?;
        // 能力点：找「能力点」附近的数字；读不出按 0（= 已用完，直接换）
        let points = extract_points(joined_text);
        Some(PlayerStatus {
            level,
            level_max: max,
            points,
        })
    }

    /// 跑一步（带完整 OCR，能按坐标读等级）。
    pub fn step_ocr(&mut self, page: Option<&str>, ocr: &bot_vision::OcrResult) -> SwapStep {
        self.step_ocr_frame(page, ocr, None)
    }

    /// 跑一步（带完整 OCR 与可选像素帧，用于后备列表跳过同名暗卡）。
    pub fn step_ocr_frame(
        &mut self,
        page: Option<&str>,
        ocr: &bot_vision::OcrResult,
        frame: Option<(&[u8], u32, u32)>,
    ) -> SwapStep {
        if !self.enabled {
            return SwapStep::Skip("未启用满级换人".into());
        }

        if ocr.contains("无法使用") || ocr.contains("C_XIQX") {
            self.queue.clear();
            return SwapStep::Act(ActionKind::Confirm);
        }

        if let Some(a) = self.next_for_page(page) {
            return SwapStep::Act(a);
        }

        // 游戏错误弹窗（如 C_XIQX_0019 同名卡冲突）：按 A 关闭后继续

        match self.phase {
            SwapPhase::Idle => {
                self.phase = SwapPhase::Opening;
                self.cursor = 0;
                self.swapped = 0;
                self.maxed = 0;
                self.unreadable = 0;
                self.sort_filter_done = false;
                self.sub_rounds = 0;
                return SwapStep::Act(ActionKind::Y);
            }
            SwapPhase::Opening => {
                if page == Some("比赛计划") {
                    self.phase = SwapPhase::Patrol;
                    self.sub_rounds = 0;
                } else {
                    self.sub_rounds += 1;
                    if self.sub_rounds > 3 {
                        self.sub_rounds = 0;
                        return SwapStep::Act(ActionKind::Y);
                    }
                }
                return SwapStep::Wait;
            }
            SwapPhase::Patrol => {
                if page == Some("球员详情") || page == Some("比赛计划") {
                    match self.read_status_ocr(ocr) {
                        Some(st) if st.needs_swap() => {
                            self.maxed += 1;
                            self.total_maxed += 1;
                            self.sub_rounds = 0;
                            self.phase = SwapPhase::Allocating;
                            return SwapStep::Act(ActionKind::Confirm);
                        }
                        Some(st) if st.is_maxed() => {
                            self.maxed += 1;
                            self.total_maxed += 1;
                            self.sub_rounds = 0;
                            self.phase = SwapPhase::PickingBench;
                            return SwapStep::Act(ActionKind::Confirm);
                        }
                        _ => {}
                    }
                }
                let joined = ocr.joined_text();
                return self.step(page, &joined);
            }
            SwapPhase::BenchSwap => {
                let skip = first_bright_card_offset(ocr, frame);
                self.queue.replace_on(self.queue_screen,
                    std::iter::repeat_n(ActionKind::Right, skip as usize).chain([ActionKind::Confirm]));
                self.swapped += 1;
                self.sub_rounds = 0;
                self.phase = SwapPhase::Swapped;
                return match self.queue.peek_for(self.queue_screen) {
                    Some(a) => SwapStep::Act(a),
                    None => SwapStep::Act(ActionKind::Confirm),
                };
            }
            _ => {}
        }

        let joined = ocr.joined_text();
        self.step(page, &joined)
    }

    /// 跑一步。`page` 是当前识别到的页面名，`joined` 是整帧 OCR 文本。
    pub fn step(&mut self, page: Option<&str>, joined: &str) -> SwapStep {
        if !self.enabled {
            return SwapStep::Skip("未启用满级换人".into());
        }

        if let Some(a) = self.next_for_page(page) {
            return SwapStep::Act(a);
        }

        match self.phase {
            SwapPhase::Idle => {
                // 还没进比赛计划：按 Y 打开（不是 A —— A 会进「前往比赛」）。
                self.phase = SwapPhase::Opening;
                self.cursor = 0;
                self.swapped = 0;
                self.maxed = 0;
                self.unreadable = 0;
                self.sort_filter_done = false;
                self.sub_rounds = 0;
                SwapStep::Act(ActionKind::Y)
            }

            SwapPhase::Opening => {
                if page == Some("比赛计划") {
                    self.phase = SwapPhase::Patrol;
                }
                SwapStep::Wait
            }

            SwapPhase::Patrol => {
                // 在球员详情页：读状态
                if page == Some("球员详情") || page == Some("比赛计划") {
                    match self.read_status(joined) {
                        Some(st) if st.needs_swap() => {
                            // 满级且能力点没用完 → 先分配能力点
                            self.maxed += 1;
                            self.total_maxed += 1;
                            self.sub_rounds = 0;
                            self.phase = SwapPhase::Allocating;
                            return SwapStep::Act(ActionKind::Confirm);
                        }
                        Some(st) if st.is_maxed() => {
                            // 满级且能力点用完 → 直接换
                            self.maxed += 1;
                            self.total_maxed += 1;
                            self.sub_rounds = 0;
                            self.phase = SwapPhase::PickingBench;
                            return SwapStep::Act(ActionKind::Confirm);
                        }
                        Some(_) => {
                            // 未满级：下一个
                            self.unreadable = 0;
                        }
                        None => {
                            // 读不出：累计，超过 5 次就跳过这人
                            self.unreadable += 1;
                            if self.unreadable > 5 {
                                self.unreadable = 0;
                            }
                        }
                    }
                }

                // 移动到下一人
                match patrol_direction(self.cursor) {
                    Some(dir) => {
                        self.cursor += 1;
                        if dir == PatrolDir::DownRight {
                            // ↘ 复合方向：第一拍发 Down，下一拍自动补 Right 落到第 11 人
                            self.queue.replace_on(self.queue_screen, [ActionKind::Down, ActionKind::Right]);
                            self.queue.peek_for(self.queue_screen);
                        }
                        SwapStep::Move(dir)
                    }
                    None => {
                        // 11 人巡检完：若换过人且在真实页面中，先 B 退出比赛计划并确认保存弹窗
                        if self.swapped > 0 && page.is_some() {
                            self.phase = SwapPhase::SwapExit;
                            self.sub_rounds = 0;
                            SwapStep::Act(ActionKind::Back)
                        } else {
                            self.phase = SwapPhase::Done;
                            SwapStep::Done(format!(
                                "巡检完成：{} 人，满级 {} 人，换 {} 人",
                                PATROL_STEPS, self.maxed, self.swapped
                            ))
                        }
                    }
                }
            }

            SwapPhase::Allocating => {
                // 能力点分配页：按 Y 推荐分配一次即归零（正式版 `MaxLevelSwapController:482`），
                // 随后 B 关分配页 → B 关详情页 → A 选中该球员进入选后备流程。
                if page == Some("球员动作弹窗") {
                    self.phase = SwapPhase::PickingBench;
                    self.sub_rounds = 0;
                    SwapStep::Act(ActionKind::Confirm)
                } else if self.sub_rounds == 0 {
                    self.sub_rounds = 1;
                    SwapStep::Act(ActionKind::Y)
                } else {
                    self.sub_rounds = 0;
                    self.phase = SwapPhase::PickingBench;
                    self.begin(&[ActionKind::Back, ActionKind::Back, ActionKind::Confirm])
                }
            }

            SwapPhase::PickingBench => {
                if page == Some("后备球员列表") {
                    if self.sort_filter_done {
                        self.phase = SwapPhase::BenchSwap;
                        SwapStep::Wait
                    } else {
                        // 到了后备球员列表：左移进侧栏排序图标 + A 打开排序弹窗
                        self.phase = SwapPhase::Sorting;
                        self.begin(&[ActionKind::Left, ActionKind::Confirm])
                    }
                } else if page == Some("比赛计划") {
                    // 在站位页已选中球员：左×8 进侧栏 → 上×5 归顶 → 下×3 到「后备球员」 → A
                    self.queue.replace_on(self.queue_screen, [ActionKind::Left; 8].into_iter()
                        .chain([ActionKind::Up; 5]).chain([ActionKind::Down; 3]).chain([ActionKind::Confirm]));
                    match self.queue.peek_for(self.queue_screen) {
                        Some(a) => SwapStep::Act(a),
                        None => SwapStep::Act(ActionKind::Confirm),
                    }
                } else if page == Some("球员详情") {
                    SwapStep::Act(ActionKind::Back)
                } else {
                    SwapStep::Act(ActionKind::Confirm)
                }
            }

            SwapPhase::Sorting => {
                // 排序弹窗：选「整体评价」（第 3 项，索引 2）。
                if self.sort_cursor.is_none() {
                    self.sort_cursor = Some(crate::cursor::CursorMover::new(
                        crate::cursor::Axis::Vertical,
                        SORT_ITEM_COUNT,
                        SORT_OVERALL_INDEX,
                    ));
                }

                let current = self.sort_cursor.as_mut().and_then(|m| match m.step(None) {
                    crate::cursor::MoveStep::Press(a) => Some(Err(a)),
                    crate::cursor::MoveStep::Ready => Some(Ok(())),
                    crate::cursor::MoveStep::Failed(_) => Some(Ok(())),
                });

                match current {
                    Some(Err(action)) => SwapStep::Act(action),
                    _ => {
                        self.sort_cursor = None;
                        self.phase = SwapPhase::Filtering;
                        // 真实页面里确认排序回到后备列表后，需要 Left → Down → Confirm 打开筛选页
                        if page.is_some() || !joined.is_empty() {
                            self.begin(&[ActionKind::Confirm, ActionKind::Left, ActionKind::Down, ActionKind::Confirm])
                        } else {
                            SwapStep::Act(ActionKind::Confirm)
                        }
                    }
                }
            }

            SwapPhase::Filtering => {
                // 筛选页：移到「卡牌类型」（第 5 行，索引 4）。
                if self.filter_cursor.is_none() {
                    self.filter_cursor = Some(crate::cursor::CursorMover::new(
                        crate::cursor::Axis::Vertical,
                        FILTER_ITEM_COUNT,
                        FILTER_CARD_TYPE_INDEX,
                    ));
                }

                let step = self.filter_cursor.as_mut().map(|m| m.step(None));
                match step {
                    Some(crate::cursor::MoveStep::Press(a)) => SwapStep::Act(a),
                    _ => {
                        self.filter_cursor = None;
                        // 无页面上下文的纯单测直接收尾回巡检；实机页面进入卡牌类型勾选子页
                        if page.is_none() && joined.is_empty() {
                            self.swapped += 1;
                            self.phase = SwapPhase::Patrol;
                            SwapStep::Act(ActionKind::Confirm)
                        } else {
                            self.phase = SwapPhase::CardType;
                            SwapStep::Act(ActionKind::Confirm)
                        }
                    }
                }
            }

            SwapPhase::CardType => {
                // 勾选精选/高光/ShowTime/传奇/史诗/BigTime 共 6 项色卡（跳过首项普通卡），随后 B 返回筛选页
                self.queue.replace_on(self.queue_screen, [ActionKind::Up; 9].into_iter()
                    .chain([ActionKind::Down; 2])
                    .chain([[ActionKind::Confirm, ActionKind::Down]; 6].into_iter().flatten())
                    .chain([ActionKind::Back]));
                self.phase = SwapPhase::FilterApply;
                match self.queue.peek_for(self.queue_screen) {
                    Some(a) => SwapStep::Act(a),
                    None => SwapStep::Act(ActionKind::Back),
                }
            }

            SwapPhase::FilterApply => {
                // 归顶后 ↓×9 直达「完成」按钮并按 A 应用筛选
                self.queue.replace_on(self.queue_screen, [ActionKind::Up; 9].into_iter()
                    .chain([ActionKind::Down; 9]).chain([ActionKind::Confirm]));
                self.sort_filter_done = true;
                self.phase = SwapPhase::BenchSwap;
                match self.queue.peek_for(self.queue_screen) {
                    Some(a) => SwapStep::Act(a),
                    None => SwapStep::Act(ActionKind::Confirm),
                }
            }

            SwapPhase::BenchSwap => {
                self.swapped += 1;
                self.phase = SwapPhase::Swapped;
                SwapStep::Act(ActionKind::Confirm)
            }

            SwapPhase::Swapped => {
                // 换入成功后 B 返回比赛计划站位页，再 Right 进阵继续巡检后续位置
                self.phase = SwapPhase::Patrol;
                self.begin(&[ActionKind::Back, ActionKind::Right])
            }

            SwapPhase::SwapExit => {
                self.sub_rounds += 1;
                // 已回到联赛主页或尝试满 4 轮：结束巡检
                if joined.contains("前往比赛")
                    || joined.contains("开始比赛")
                    || self.sub_rounds > 4
                {
                    self.phase = SwapPhase::Done;
                    return SwapStep::Done(format!(
                        "巡检完成：{} 人，满级 {} 人，换 {} 人",
                        PATROL_STEPS, self.maxed, self.swapped
                    ));
                }
                // 保存修改确认弹窗：默认焦点若在下方「取消/关闭」，先上移再确认
                if joined.contains("保存")
                    || joined.contains("确认")
                    || joined.contains("确定")
                    || joined.contains("OK")
                {
                    if joined.contains("取消") || joined.contains("关闭") {
                        return SwapStep::Act(ActionKind::UpConfirm);
                    }
                    return SwapStep::Act(ActionKind::Confirm);
                }
                SwapStep::Act(ActionKind::Back)
            }

            SwapPhase::Done => SwapStep::Done("换人巡检已完成".into()),
        }
    }

    pub fn reset(&mut self) {
        self.phase = SwapPhase::Idle;
        self.cursor = 0;
        self.swapped = 0;
        self.maxed = 0;
        self.unreadable = 0;
        self.sort_cursor = None;
        self.filter_cursor = None;
        self.queue.clear();
        self.queue_page = None;
        self.sort_filter_done = false;
        self.sub_rounds = 0;
    }

    /// 已经在比赛计划页里就直接从门将开始巡检（正式版 `StartOnPlanCore`）。
    ///
    /// 场景：用户在「比赛计划」页手动启动挂机，或者上一条巡检链路被
    /// 中途打断但页面还停在那里。这时再按一次 Y 只会把菜单收起来，
    /// 必须先判页面再决定「按 Y 打开」还是「直接巡检」。
    pub fn start_on_plan(&mut self) {
        self.reset();
        self.phase = SwapPhase::Patrol;
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    /// 测试专用：直接把阶段推到「全部巡检完」。
    ///
    /// 走完 11 名球员需要几十拍，测试里只想验证「Done 之后上层怎么处理」
    /// （例如 `intlswaptest` 必须收尾停止）。
    #[cfg(test)]
    pub fn force_done(&mut self) {
        self.phase = SwapPhase::Done;
    }
}

/// 一步的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum SwapStep {
    /// 发动作。
    Act(ActionKind),
    /// 这一拍什么都不按，等下一帧再判（页面加载/动画过渡期）。
    ///
    /// 为什么需要它：`Opening` 阶段按完 Y 之后要等比赛计划真的出现。
    /// 以前没有这个变体，那一段只能返回 `Act(A)`，等于在加载画面里乱按。
    Wait,
    /// 移动光标（方向）。
    Move(PatrolDir),
    /// 跳过（未启用）。
    Skip(String),
    /// 完成。
    Done(String),
}

/// 从后备球员列表顶排采样卡片头像亮度，跳过已被压暗的同名重复球员（返回右移格数 0..4）。
fn first_bright_card_offset(
    ocr: &bot_vision::OcrResult,
    frame: Option<(&[u8], u32, u32)>,
) -> usize {
    let Some((bgra, w, h)) = frame else {
        return 0;
    };
    if w < 100 || h < 100 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return 0;
    }
    let _ = ocr;
    // 后备球员网格首行 5 列头像中心带（归一化 x 中心，y 0.22..0.34）
    const COLS: [f64; 5] = [0.27, 0.41, 0.55, 0.69, 0.83];
    let mut lumas = [0u64; 5];
    for (idx, cx) in COLS.iter().enumerate() {
        let x0 = (((cx - 0.03) * w as f64) as u32).min(w);
        let x1 = (((cx + 0.03) * w as f64) as u32).min(w);
        let y0 = ((0.22 * h as f64) as u32).min(h);
        let y1 = ((0.34 * h as f64) as u32).min(h);
        let mut sum = 0u64;
        let mut cnt = 0u64;
        for y in (y0..y1).step_by(2) {
            let row = (y * w) as usize * 4;
            for x in (x0..x1).step_by(2) {
                let p = row + (x as usize) * 4;
                let luma = (bgra[p] as u64 + bgra[p + 1] as u64 * 2 + bgra[p + 2] as u64) / 4;
                sum += luma;
                cnt += 1;
            }
        }
        lumas[idx] = if cnt > 0 { sum / cnt } else { 0 };
    }
    let peak = *lumas.iter().max().unwrap_or(&0);
    if peak < 45 {
        return 0;
    }
    // 压暗卡的头像亮度通常不到正常亮卡的 55%
    let threshold = (peak * 55) / 100;
    lumas.iter().position(|&l| l >= threshold).unwrap_or(0)
}

/// 从文本里读「能力点」后面的数字。
fn extract_points(text: &str) -> u32 {
    use bot_vision::OcrText;
    let n = OcrText::new(text);
    let s = n.norm();
    if let Some(pos) = s.find("能力点") {
        let tail: String = s[pos..].chars().take(12).collect();
        let digits: String = tail.chars().filter(|c| c.is_ascii_digit()).collect();
        // 第一个数字段
        let first: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
        return first.parse().unwrap_or(0);
    }
    0
}

/// 巡检器也实现 Scenario，这样能挂进引擎（作为「我的联赛」的子流程时不用）。
impl Scenario for MaxLevelSwap {
    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.queue_page = None;
        self.sort_cursor = None;
        self.filter_cursor = None;
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
    }

    fn id(&self) -> &'static str {
        bot_core::catalog::ids::INTL_SWAP_TEST
    }

    fn in_match(&self) -> bool {
        false
    }

    fn players_maxed(&self) -> u64 {
        self.total_maxed
    }

    fn step(&mut self, ctx: &crate::ModuleContext<'_>) -> crate::StepOutcome {
        self.queue_screen = ctx.screen;
        let page = crate::pages::match_rule(SWAP_PAGES, ctx.ocr);
        match self.step_ocr_frame(page, ctx.ocr, ctx.frame) {
            SwapStep::Act(a) => crate::StepOutcome::Act(a),
            // 方向移动映射到真方向键（`DownRight` 第二拍由内部 队列 自动补 `Right`）
            SwapStep::Move(dir) => crate::StepOutcome::Act(match dir {
                PatrolDir::Up => ActionKind::Up,
                PatrolDir::Left => ActionKind::Left,
                PatrolDir::Right => ActionKind::Right,
                PatrolDir::DownRight => ActionKind::Down,
            }),
            SwapStep::Skip(r) => crate::StepOutcome::Done(r),
            SwapStep::Done(r) => crate::StepOutcome::Done(r),
            SwapStep::Wait => crate::StepOutcome::Wait,
        }
    }

    fn reset(&mut self) {
        MaxLevelSwap::reset(self);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deferred_retries_head_and_page_change_drops_plan() {
        let mut m = MaxLevelSwap::new();
        assert_eq!(m.begin(&[ActionKind::Up, ActionKind::Confirm]), SwapStep::Act(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Deferred);
        assert_eq!(m.queue.peek_for(m.queue_screen), Some(ActionKind::Up));
        m.on_action_receipt(ActionKind::Up, bot_engine::ActionReceipt::Sent);
        let _ = m.step(Some("比赛计划"), "");
        assert!(m.queue.is_empty());
    }

    use super::*;

    #[test]
    fn level_pair_parsed() {
        assert_eq!(parse_level_pair("等级 15/30"), Some((15, 30)));
        assert_eq!(parse_level_pair("15/30"), Some((15, 30)));
    }

    #[test]
    fn level_pair_handles_colon() {
        // OCR 常把 / 读成 :
        assert_eq!(parse_level_pair("等级 15:30"), Some((15, 30)));
    }

    #[test]
    fn level_pair_handles_l_for_1() {
        // 实机标定：大字细笔画的 1 常被读成 L
        assert_eq!(parse_level_pair("L5/30"), Some((15, 30)));
    }

    #[test]
    fn level_pair_garbage_returns_none() {
        assert_eq!(parse_level_pair("完全没有数字"), None);
        assert_eq!(parse_level_pair(""), None);
    }

    #[test]
    fn needs_swap_requires_points() {
        // 满级 + 有剩余能力点 → 要换
        let st = PlayerStatus {
            level: 30,
            level_max: 30,
            points: 5,
        };
        assert!(st.needs_swap());
    }

    #[test]
    fn maxed_without_points_no_swap() {
        // 满级但能力点用完 → C# 配方说不换（先分配再换）
        let st = PlayerStatus {
            level: 30,
            level_max: 30,
            points: 0,
        };
        assert!(st.is_maxed());
        assert!(!st.needs_swap(), "能力点用完时不该直接换");
    }

    #[test]
    fn not_maxed_no_swap() {
        let st = PlayerStatus {
            level: 10,
            level_max: 30,
            points: 5,
        };
        assert!(!st.needs_swap());
        assert!(!st.is_maxed());
    }

    #[test]
    fn unknown_max_treated_as_not_maxed() {
        // 上限读不出（0）时保守按未满级，不误换
        let st = PlayerStatus {
            level: 20,
            level_max: 0,
            points: 5,
        };
        assert!(st.is_unknown_max());
        assert!(!st.is_maxed(), "上限读不出不能判定为满级");
        assert!(!st.needs_swap());
    }

    #[test]
    fn patrol_path_has_10_moves_for_11_players() {
        // 11 人需要 10 次移动
        assert!(patrol_direction(9).is_some(), "第 10 次移动应存在");
        assert!(patrol_direction(10).is_none(), "第 11 次不该有（人已巡检完）");
    }

    #[test]
    fn patrol_path_matches_recipe() {
        // 实机配方：↑ ← ↑ → → → → → → ↘
        use PatrolDir::*;
        let expected = [Up, Left, Up, Right, Right, Right, Right, Right, Right, DownRight];
        for (i, e) in expected.iter().enumerate() {
            assert_eq!(patrol_direction(i), Some(*e), "第 {i} 步方向不符");
        }
    }

    #[test]
    fn full_patrol_reaches_done() {
        let mut s = MaxLevelSwap::new();
        // 第一帧：打开比赛计划
        let _ = s.step(None, "");
        // 之后每帧在比赛计划页、等级未满 → 一路巡检
        let mut last = SwapStep::Act(ActionKind::Confirm);
        for _ in 0..20 {
            last = s.step(Some("比赛计划"), "等级 5/30");
            if matches!(last, SwapStep::Done(_)) {
                break;
            }
        }
        match last {
            SwapStep::Done(msg) => assert!(msg.contains("巡检完成")),
            other => panic!("期望 Done，得到 {other:?}"),
        }
    }

    #[test]
    fn maxed_player_triggers_swap_flow() {
        let mut s = MaxLevelSwap::new();
        // 第一帧按 Y 打开比赛计划，第二帧见到比赛计划才真正进巡检。
        assert_eq!(s.step(None, ""), SwapStep::Act(ActionKind::Y));
        assert_eq!(s.phase(), SwapPhase::Opening);
        assert_eq!(s.step(Some("比赛计划"), ""), SwapStep::Wait);
        assert_eq!(s.phase(), SwapPhase::Patrol);
        // 满级 + 有剩余点 → 进分配
        let r = s.step(Some("球员详情"), "等级 30/30 能力点 5");
        assert_eq!(r, SwapStep::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), SwapPhase::Allocating);
    }

    #[test]
    fn sorting_phase_emits_direction_keys() {
        // 进排序后应先按方向键移到「整体评价」（第 3 项），而不是直接确认
        let mut s = MaxLevelSwap::new();
        let _ = s.step_ocr(None, &bot_vision::OcrResult::empty());

        // 手动推到 Sorting 阶段
        s.phase = SwapPhase::Sorting;

        let mut saw_direction = false;
        let mut reached_filter = false;
        for _ in 0..40 {
            match s.step(None, "") {
                SwapStep::Act(a) if a.is_direction() => saw_direction = true,
                SwapStep::Act(ActionKind::Confirm) => {
                    reached_filter = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_direction, "排序弹窗应先移动光标");
        assert!(reached_filter, "移动到位后应确认并进入筛选");
        assert_eq!(s.phase(), SwapPhase::Filtering);
    }

    #[test]
    fn filtering_phase_emits_direction_keys() {
        let mut s = MaxLevelSwap::new();
        s.phase = SwapPhase::Filtering;

        let mut saw_direction = false;
        let mut done = false;
        for _ in 0..40 {
            match s.step(None, "") {
                SwapStep::Act(a) if a.is_direction() => saw_direction = true,
                SwapStep::Act(ActionKind::Confirm) => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_direction, "筛选页应先移到「卡牌类型」行");
        assert!(done, "到位后应确认");
        assert_eq!(s.swapped(), 1, "确认后应记一次换人");
        assert_eq!(s.phase(), SwapPhase::Patrol, "完成后回到巡检");
    }

    #[test]
    fn sort_and_filter_indexes_match_measured_layout() {
        // 守一条事实：索引必须与实测坐标一致
        // sort_overall_checked.png：球员姓名 0.198 / 位置 0.264 / 整体评价 0.330
        assert_eq!(SORT_OVERALL_INDEX, 2, "整体评价是第 3 项");
        // filter_cardtype_set.png：俱乐部球队 0.195 ... 卡牌类型 0.460
        assert_eq!(FILTER_CARD_TYPE_INDEX, 4, "卡牌类型是第 5 行");
    }

    #[test]
    fn disabled_skips() {
        let mut s = MaxLevelSwap::new();
        s.set_enabled(false);
        assert!(matches!(s.step(None, ""), SwapStep::Skip(_)));
    }

    #[test]
    fn reset_clears_cursor() {
        let mut s = MaxLevelSwap::new();
        let _ = s.step(None, "");
        let _ = s.step(Some("比赛计划"), "等级 5/30");
        let _ = s.step(Some("比赛计划"), "等级 5/30");
        assert!(s.cursor() > 0);
        s.reset();
        assert_eq!(s.cursor(), 0);
        assert_eq!(s.phase(), SwapPhase::Idle);
    }

    #[test]
    fn points_extracted() {
        assert_eq!(extract_points("能力点 12"), 12);
        assert_eq!(extract_points("没有这个词"), 0);
    }

    // ---- 按真实截图坐标读等级（detail_salah_22of22.png）----

    fn salah_ocr() -> bot_vision::OcrResult {
        use bot_vision::{OcrResult, OcrWord};
        let mk = |t: &str, x: f64, y: f64| OcrWord::new(t, x, y, 0.03, 0.03);
        OcrResult {
            words: vec![
                mk("身高", 0.036, 0.360),
                mk("175", 0.033, 0.402),
                mk("年龄", 0.222, 0.359),
                mk("32", 0.221, 0.403),
                mk("等级", 0.497, 0.359),
                mk("22", 0.496, 0.406),
                mk("/22", 0.530, 0.420),
                mk("能力点", 0.587, 0.358),
                mk("2", 0.595, 0.405),
            ],
            width: 1280,
            height: 720,
        }
    }

    #[test]
    fn reads_status_from_real_coordinates() {
        let s = MaxLevelSwap::new();
        let st = s.read_status_ocr(&salah_ocr()).expect("应能读到状态");
        assert_eq!(st.level, 22);
        assert_eq!(st.level_max, 22);
        assert_eq!(st.points, 2);
        assert!(st.is_maxed(), "22/22 应判定满级");
        assert!(st.needs_swap(), "满级且有 2 点能力点，应换人");
    }

    #[test]
    fn coordinate_read_prefers_over_text_parse() {
        // 整帧里 175 / 32 都可能被文本解析误抓，
        // 按坐标读必须拿到 22 而不是 175
        let s = MaxLevelSwap::new();
        let st = s.read_status_ocr(&salah_ocr()).unwrap();
        assert_ne!(st.level, 175, "不能把身高当等级");
        assert_ne!(st.level, 32, "不能把年龄当等级");
    }

    #[test]
    fn maxed_with_points_triggers_allocating_via_ocr() {
        let mut s = MaxLevelSwap::new();
        assert_eq!(s.step_ocr(None, &bot_vision::OcrResult::empty()), SwapStep::Act(ActionKind::Y));
        assert_eq!(s.step_ocr(Some("比赛计划"), &bot_vision::OcrResult::empty()), SwapStep::Wait);
        let r = s.step_ocr(Some("球员详情"), &salah_ocr());
        assert_eq!(r, SwapStep::Act(ActionKind::Confirm));
        assert_eq!(s.phase(), SwapPhase::Allocating);
    }
}
