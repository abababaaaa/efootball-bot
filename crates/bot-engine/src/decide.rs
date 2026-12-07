//! 共享决策层：界面 → 动作。对应正式版 `MatchBrain.Classify` + `MatchBrain.Decide`。
//!
//! 这里是**纯函数**，不碰 IO，全部可单测。判定顺序有硬约束（与正式版一致）：
//! 弹窗 > 菜单/开赛 > 比赛中 > 赛后结算 > 未知。

/// 界面分类。对应正式版 `MatchScreen`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    /// 无特征界面（过场/加载等）。
    #[default]
    Unknown,
    /// 游戏主菜单（顶部导航条可见）。
    MainMenu,
    /// 比赛页（磁贴行 + 「比赛」标题行）。
    MatchHub,
    /// 物品列表页（多行 item_row + 返回按钮）。
    ItemList,
    /// 存在确定/下一步按钮的页面（弹窗、比赛日结果等）。
    HasConfirm,
    /// 我的联赛内部页面（仅返回按钮可见）。
    LeaguePage,
    /// 比赛进行中（记分牌时钟可见）。**绝不按 B** —— B 在比赛中是铲球键。
    InMatch,
    /// 全场结束（比分 + 球员评价页，含「下一步」）。立即按 A。
    FullTime,
    /// 我的联赛积分页（租借球员 / 我的联赛物品两个选项）。
    PointsPage,
    /// 物品使用（购买）确认弹窗：焦点默认在「取消」。
    PurchaseDialog,
    /// 选择赛事等级页（难度选择，覆盖在联赛主页之上）。
    DifficultyPage,
    /// 我的联赛·首发站位页（侧栏 战术/球队/替补球员 + 右侧「整体实力」）。
    LeagueSquadPage,
    /// 关键比赛弹窗（预告 / 固定难度，含「OK」按钮）：上移光标点 OK。
    KeyMatchDialog,
    /// 比赛起始页（队名/球场确认，底部「设置|球场|下一步」）。
    MatchStartPage,
    /// 游戏启动标题画面（eFootball 标志 + 「按 X」提示）：进入键是手柄 X。
    TitleScreen,
    /// 「我的联赛」说明页（整幅白底文档）：按 B 返回联赛主页。
    LeagueInfoPage,
    /// 国服比赛暂停菜单（Start 键打开）：左列 跳过比赛/比赛回放/重新开始/放弃。
    CnMatchPause,
    /// eFootball 2027 启动标题页（掉线/重启后回落）：下→右→A（登录）。
    BootSplash,
    /// 抽取界面（Special Player List 抽卡页）：按 B 退出，**绝不消费**。
    GachaPage,
    /// 付款确认弹窗：绝不能落入 HasConfirm 的「有取消先上移」规则（上方是付款键）。
    PaymentConfirmDialog,
    /// 未登录页（掉线后仅会话失效）：默认焦点在顶部页签，需 下→右→A。
    NotLoggedIn,
    /// 登录后公告白页：必须 B 关闭（没有 A 推进键，盲按 A 会把光标送进主菜单）。
    AnnouncementPage,
    /// 「比赛历史」页：B 退回主页。
    MatchHistory,
    /// New Playing Style 活动奖励网格页：按 A 直接推进。
    CampaignGridPage,
    /// 加载 / 联网中（Rust 侧独有：C# 归 `Unknown` 靠页面超时兜底；
    /// 单列出来是因为「加载」的合理等待上限远大于普通页面，超时消息也不同）。
    Loading,
}

impl Screen {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::MainMenu => "主菜单",
            Self::MatchHub => "比赛页",
            Self::ItemList => "物品列表",
            Self::HasConfirm => "确认/弹窗",
            Self::LeaguePage => "联赛主页",
            Self::InMatch => "比赛中",
            Self::FullTime => "全场结束",
            Self::PointsPage => "联赛积分页",
            Self::PurchaseDialog => "购买弹窗",
            Self::DifficultyPage => "难度选择",
            Self::LeagueSquadPage => "首发站位页",
            Self::KeyMatchDialog => "关键比赛弹窗",
            Self::MatchStartPage => "比赛起始页",
            Self::TitleScreen => "标题画面",
            Self::LeagueInfoPage => "联赛说明页",
            Self::CnMatchPause => "国服暂停菜单",
            Self::BootSplash => "启动标题页",
            Self::GachaPage => "抽卡页",
            Self::PaymentConfirmDialog => "付款确认",
            Self::NotLoggedIn => "未登录页",
            Self::AnnouncementPage => "公告白页",
            Self::MatchHistory => "比赛历史",
            Self::CampaignGridPage => "活动网格页",
            Self::Loading => "加载中",
        }
    }

    /// 「在某个菜单 / 主页上」的粗分类。
    ///
    /// 模块层过去用 `screen == Screen::MatchMenu` 表达这个概念。细分成 24 个值之后
    /// 那个等式只在「确切的某一个页面」成立，所以统一换成这个谓词 —— 语义没变，
    /// 但不再需要模块逐个枚举自己关心的那 9 个主页。
    ///
    /// 归类依据（与正式版 `MatchBrain.Decide` 的处置分组一致）：
    /// 这些页面的共同点是「焦点可移动、有一个推进键」，都不该按 B 逃生。
    pub fn is_menu_like(self) -> bool {
        matches!(
            self,
            Self::MainMenu
                | Self::MatchHub
                | Self::LeaguePage
                | Self::ItemList
                | Self::PointsPage
                | Self::DifficultyPage
                | Self::LeagueSquadPage
                | Self::MatchHistory
                | Self::LeagueInfoPage
                | Self::CampaignGridPage
        )
    }

    /// 「是弹窗」的粗分类：盖在别的页面之上、需要先关掉才能继续。
    ///
    /// `AnnouncementPage` 刻意**不算**弹窗：它盖在主菜单上但只能 B 关，
    /// 按 A 会把光标送进底下主菜单的导航（正式版为此单列一类）。
    pub fn is_popup_like(self) -> bool {
        matches!(
            self,
            Self::HasConfirm
                | Self::KeyMatchDialog
                | Self::PurchaseDialog
                | Self::PaymentConfirmDialog
        )
    }

    /// 「比赛已结束 / 正在结算」的粗分类。
    ///
    /// 只含 `FullTime`：正式版把 `CampaignGridPage` 也归在这里（它出现在登录奖励链、
    /// 按 A 直接推进），但我们的模块有各自的奖励链状态机，掺进结算语义会让
    /// `MatchTracker` 误关场，所以按 A 推进这件事由 `decide_with` 单独给。
    pub fn is_result_like(self) -> bool {
        matches!(self, Self::FullTime)
    }

    /// 「在比赛/联赛的枢纽页上」—— 【场次跟踪器专用的三种页面】。
    ///
    /// 严格对应 C# `MatchSessionTracker.Observe` 的
    /// `MatchHub | MainMenu | (LeaguePage && isHome)`：
    /// 只有这三处才算「回到菜单」。**不能**换成 [`Self::is_menu_like`] ——
    /// 那个集合包含说明页/比赛历史/积分页/物品列表，判进去会让
    /// 「从主页点进说明页」被算成「比赛结束回到菜单」，凭空关场。
    pub fn is_hub_screen(self) -> bool {
        matches!(self, Self::MainMenu | Self::MatchHub | Self::LeaguePage)
    }

    /// 「正在比赛场内」的粗分类。
    ///
    /// `CnMatchPause` 算在内：它虽是菜单，但背景就是比赛，按 B 是铲球、
    /// 按方向键是战术调整，任何「按 A/B 乱试」的兜底都必须先排除它。
    pub fn is_in_match_like(self) -> bool {
        matches!(self, Self::InMatch | Self::CnMatchPause)
    }

    /// 需要「下 → 右 → A」登录序列的掉线重登入口。
    pub fn is_login_entry(self) -> bool {
        matches!(self, Self::BootSplash | Self::NotLoggedIn)
    }
}

/// 动作意图。对应正式版 `MatchActionKind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActionKind {
    #[default]
    None,
    /// 确认键（A）。
    Confirm,
    /// 国服「下一步」阶梯的第一档（RT）。
    Next,
    /// 取消/返回（B）。
    Back,
    /// 开始比赛。
    StartMatch,
    /// 比分页连按确认。
    AdvanceResult,
    /// 方向：上。用于在选项列表里移动光标。
    ///
    /// 为什么方向键要成为一等公民：选难度/选赛事等级/选排序方式
    /// 都需要「移到目标项再确认」。只有 `Confirm` 的话，
    /// 状态机能算出该选哪一项，却无法真的移过去。
    Up,
    /// 方向：下。
    Down,
    /// 方向：左。
    Left,
    /// 方向：右。
    Right,
    /// X 键（正式版模块配方在用：换人页排序、`MaxLevelSwapController` 的两次 X）。
    X,
    /// Y 键（正式版 `pad.Y()` 15 处：推荐分配、比赛计划）。
    Y,
    /// LB 左肩（翻页/上一个页签）。
    LB,
    /// RB 右肩（翻页/下一个页签）。
    RB,
    /// L3 左摇杆按下。
    L3,
    /// R3 右摇杆按下（部分列表按它排序）。
    R3,
    /// Start（打开菜单）。
    Start,
    /// 弹窗上移再 A（正式版 `PadUpConfirm`）。
    ///
    /// 为什么必须是一个动作而不是两个：中间那 250ms 是语义的一部分 ——
    /// 正式版原注释「上移后留时给游戏刷新焦点，否则 A 落在旧焦点(取消)上」。
    /// 拆成两拍发的话，间隔由 `poll_ms`（菜单态 900ms）决定，游戏那边
    /// 焦点早就稳定了反而不受影响，但**同一拍里模块可能已经改主意**。
    UpConfirm,
    /// 弹窗下移再 A（正式版 `PadDownConfirm`）。
    DownConfirm,
    /// 登录序列：下 → 右 → A（正式版 `PadLoginNav`，标题页/未登录页共用）。
    LoginNav,
    /// 上 → A → B（正式版 `GamepadBackAfterConfirm`，B 多次无效时的换招）。
    BackAfterConfirm,
    /// 右摇杆右拨（正式版 `Pad.RsFlick(PadDir.Right)`）。
    ///
    /// 国服我的联赛主页右侧有「租借球员 / 我的联赛物品 / 我的挑战」三块面板，
    /// 切换它们**只能**靠右摇杆拨动 —— D-pad 和面键在这页完全无效。
    /// 正式版 `MyLeagueScenario.HandlePurchaseAsync` 的 `Idle`/`PanelChecking`
    /// 两阶段就是「右拨一次 → 看是不是物品面板 → 不是再拨」。
    RsRight,
    /// 右摇杆左拨（正式版 `Pad.RsFlick(PadDir.Left)`，把右侧面板收回去）。
    RsLeft,
    /// 右摇杆上拨（保留给后续模块，正式版 `PadDir.Up` 有但当前无消费点）。
    RsUp,
    /// 右摇杆下拨。
    RsDown,
}

impl ActionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "（无）",
            Self::Confirm => "A 确认",
            Self::Next => "下一步",
            Self::Back => "B 返回",
            Self::StartMatch => "开赛",
            Self::AdvanceResult => "结算连按",
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Left => "←",
            Self::Right => "→",
            Self::X => "X",
            Self::Y => "Y",
            Self::LB => "LB",
            Self::RB => "RB",
            Self::L3 => "L3",
            Self::R3 => "R3",
            Self::Start => "Start",
            Self::UpConfirm => "↑→A",
            Self::DownConfirm => "↓→A",
            Self::LoginNav => "↓→→A",
            Self::BackAfterConfirm => "↑→A→B",
            Self::RsRight => "右摇杆→",
            Self::RsLeft => "右摇杆←",
            Self::RsUp => "右摇杆↑",
            Self::RsDown => "右摇杆↓",
        }
    }

    /// 这一动作是不是「一次按键」，还是由上层展开成多枚键的复合序列。
    ///
    /// 复合序列必须在发键那一层展开：`ActionKind` 一次只能表达一枚键，
    /// 而 `EngineIo::tap` 的签名只收一枚 —— 展开点放这里会造成
    /// 「引擎以为按了一次、实际按了三次」，重发抑制也就全乱了。
    pub fn is_compound(self) -> bool {
        matches!(
            self,
            Self::UpConfirm | Self::DownConfirm | Self::LoginNav | Self::BackAfterConfirm
        )
    }

    /// 是不是方向动作（方向动作不参与「重复按键抑制」）。
    ///
    /// 为什么单独标出来：方向键的语义就是「连续按多次移动多格」，
    /// 如果用「同界面同动作只发一次」的抑制规则，光标只动一格就停了。
    pub fn is_direction(self) -> bool {
        matches!(self, Self::Up | Self::Down | Self::Left | Self::Right)
    }

    /// 这一动作是不是「右摇杆拨动」。
    ///
    /// 单独标出来的原因和方向键不同：拨动**不需要**「连续 due」语义
    /// （拨一次就换一块面板，连拨会连续切换），按普通重发窗口即可；
    /// 但发键层必须认得出它，不能落到 `button` 映射里当成别的键。
    pub fn is_flick(self) -> bool {
        matches!(self, Self::RsUp | Self::RsDown | Self::RsLeft | Self::RsRight)
    }

    /// 拨动时该写进 `(rx, ry)` 的值（不是拨动 → `None`）。
    ///
    /// 为什么要从 `ActionKind` 反推出坐标而不是直接引用 `bot_input` 的枚举：
    /// `bot-engine` 的依赖里没有 `bot-input`（引擎不认识物理设备，这是
    /// `ARCH-TOOL-DEP` 的另一面——发键层才认识）。坐标口径与
    /// `bot_input::RightStickDir::xy()` 逐值相同（都照抄正式版 `const short v = 26000`）。
    pub fn flick_xy(self) -> Option<(i16, i16)> {
        const V: i16 = 26000;
        match self {
            Self::RsUp => Some((0, V)),
            Self::RsDown => Some((0, -V)),
            Self::RsLeft => Some((-V, 0)),
            Self::RsRight => Some((V, 0)),
            _ => None,
        }
    }
}

/// 一轮决策的输出。
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub action: ActionKind,
    /// 这一轮是否结束了一场比赛（触发场次 +1）。
    pub match_finished: bool,
    /// 结束的是不是关键比赛。
    pub key_match: bool,
    /// 决策理由（写日志/排障用）。
    pub reason: String,
}

impl Decision {
    fn none(reason: impl Into<String>) -> Self {
        Self {
            action: ActionKind::None,
            match_finished: false,
            key_match: false,
            reason: reason.into(),
        }
    }
}

/// 弹窗里该怎么按（对应 C# `PopupBrain.PopupAction`）。
///
/// 拆分理由与掉线重连相同：识别（读白底高光、认按钮词）在 `bot_vision::popup`
/// 里做，引擎只吃结论 —— `bot-engine` 不依赖 `bot-vision`。
///
/// 实机背景（用户 2026-10-18 定的统一规则）：国服确认弹窗的默认焦点**不一定**在
/// 推进键上。关键比赛提示（P3）`OK` 在上、`取消` 在下且默认焦点在 `取消`；
/// 购买道具替换弹窗（2026-11-23）默认焦点在下方蓝色 `取消`；跳过比赛确认窗默认
/// 焦点在 `关闭`。盲按 A 正好把弹窗关掉，但**该做的事没做** —— 奖励没领、比赛没进。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    /// 认不出，交给外层兜底（等价于「直接 A」）。
    None,
    /// 直接 A。
    PressConfirm,
    /// 上×1 → A（推进键在上方）。
    UpThenConfirm,
    /// 下×1 → A（推进键在下方）。
    DownThenConfirm,
}

impl PopupAction {
    /// `Some(true)` = 先上移，`Some(false)` = 先下移，`None` = 不挪。
    pub fn direction(self) -> Option<bool> {
        match self {
            PopupAction::UpThenConfirm => Some(true),
            PopupAction::DownThenConfirm => Some(false),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PopupAction::None => "不动",
            PopupAction::PressConfirm => "直接 A",
            PopupAction::UpThenConfirm => "上×1 → A",
            PopupAction::DownThenConfirm => "下×1 → A",
        }
    }
}

/// 弹窗焦点识别结论（由上层 IO 填，引擎只读）。
#[derive(Debug, Clone, PartialEq)]
pub struct PopupProbe {
    pub action: PopupAction,
    /// 理由（进日志）。
    pub note: String,
}

/// 「右下角下一步」快通道的识别结论（由上层 IO 填，引擎只读）。
///
/// 对应 C# `MatchBrain.Decide.cs:34-61` 的 `quickAdvance`：右下角印着一枚推进键时
/// 立刻按 A，不必等 1~4 秒的挂机节奏（一次过渡白等几秒，整场就是几十次）。
///
/// 判定顺序（用户 2026-11-25 定的优先级）**弹窗 > 设置/难度面板 > 右下角下一步**，
/// 三条否决全部由识别层（`bot_vision::quick`）做完，引擎只吃结论 ——
/// 引擎看不到 OCR 也看不到像素，在这里重做判定必然分叉。
#[derive(Debug, Clone, PartialEq)]
pub struct QuickHint {
    /// 决策理由（进日志，对应 C# `MatchAction.Reason`）。
    pub reason: &'static str,
    /// 依据说明（进日志第二段）。
    pub note: String,
    /// 下一拍允许再按的最短间隔（毫秒）。
    ///
    /// 对应 C# `MatchAction.DelayMs`：纯推进覆盖层 200、像素兜底 350、比赛中 400。
    /// 引擎默认的 `retap_after_ms`（1500）是给「普通重试」用的，快通道必须更快，
    /// 否则右下角那枚键一闪就过、整段过渡白等。
    pub hold_ms: u32,
    /// 这一枚键按 **RT** 而不是 A：只有过场「RT 跳过」提示为真。
    ///
    /// 国服比赛内 A 不推进任何东西（用户 2026-11-25 的要求，见 `Session::idle_tap`），
    /// 2026-12-05 实机就是因为按 A「跳过」导致整场录像照播、比赛空跑 5~6 分钟。
    pub use_trigger: bool,
}

/// 弹窗按键规则轮数（对应 `MatchBrain.Types.cs`）。
///
/// `STUCK_STREAK = 8`：连续 8 轮同屏仍不动就把等待拉长。
/// `CONFIRM_ESCAPE_STREAK = 30`：A 永不生效的 RT 型页，30 轮后每 5 轮按一次 B 逃生。
/// `CONFIRM_REPOSITION_ROUNDS = 2`：挪格两次画面还不变就退回「直接 A」——
/// 有些页面的高光框是动画，挪格反而离目标更远。
pub const STUCK_STREAK: u32 = 8;
pub const CONFIRM_ESCAPE_STREAK: u32 = 30;
pub const CONFIRM_REPOSITION_ROUNDS: u32 = 2;

/// 按 screen streak 给出「久按无效 → B 逃生」的节奏（`Some(streak)` 表示该按 B）。
///
/// 对应 `Decide.cs`：`screenStreak >= ConfirmEscapeStreak && (screenStreak - ConfirmEscapeStreak) % 5 == 0`。
pub fn popup_escape_due(streak: u32) -> bool {
    streak >= CONFIRM_ESCAPE_STREAK && (streak - CONFIRM_ESCAPE_STREAK) % 5 == 0
}

/// 结算页连按确认的**兜底**阈值（配置没给值时用）。
///
/// 正式版用 `Timing.ResultAKeyCount = 24`：它在结算页连按 A 直到页面变化，
/// 24 只是「按这么多次还不走就认为已经结算完」的安全上限。Rust 侧这里统计的是
/// 「连续看到结算页的轮数」，所以真正用的时候要把配置值换算成轮数上限
/// （见 `decide_with`），并保证不会小到「第 2 帧就宣布结束」。
const RESULT_STREAK_TO_FINISH: u32 = 3;

/// 主决策函数（配置缺省版）。`streak` 是连续看到同一界面的轮数。
pub fn decide(screen: Screen, evidence: &str, streak: u32, in_match: bool) -> Decision {
    decide_with(screen, evidence, streak, in_match, 0)
}

/// 带 `Timing.ResultAKeyCount` 的版本。
///
/// `result_a_key_count` 传 0 表示「配置没给，用兜底 3」。给了值时按
/// 「至少 3 轮、最多 count 轮」取：太小会把一次误判当结算完，太大会白按很久
/// （正式版 24 次 × 900ms ≈ 21 秒，实机上结算动画早就播完了）。
pub fn decide_with(
    screen: Screen,
    evidence: &str,
    streak: u32,
    in_match: bool,
    result_a_key_count: u32,
) -> Decision {
    let finish_at = if result_a_key_count == 0 {
        RESULT_STREAK_TO_FINISH
    } else {
        result_a_key_count.clamp(RESULT_STREAK_TO_FINISH, 24)
    };
    // 判定顺序硬约束：弹窗最先（弹窗可能盖在任何页面之上）。
    //
    // 这里把「弹窗类」整组短路，与正式版 `MatchBrain.Decide` 的 `case HasConfirm /`
    // `KeyMatchDialog / PurchaseDialog / PaymentConfirmDialog` 一一对应：
    // 它们的具体处置由 `Refine`（`bot_vision::popup` / `cn_advance`）细化成
    // 「上移+A / 直接 A / 挪一格+A」，这里只给「必须按 A 推进」这个下限。
    if screen == Screen::HasConfirm {
        return Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            reason: "弹窗：确认".into(),
        };
    }

    match screen {
        // ---- 主菜单 / 比赛页：复合导航进入比赛 ----
        Screen::MainMenu => Decision {
            action: ActionKind::StartMatch,
            match_finished: false,
            key_match: is_key_match(evidence),
            reason: "主菜单：进入比赛卡片".into(),
        },
        Screen::MatchHub => Decision {
            action: ActionKind::StartMatch,
            match_finished: false,
            key_match: is_key_match(evidence),
            // 模块（周活动 / AI 天梯 / 我的联赛）在比赛页都有自己的展位扫描，
        // 走模块优先时本行根本不会被执行，所以文案只描述兜底语义，
        // 别再写「选我的联赛」把人往错方向引（2026-12-05 排障被这句误导过）。
        reason: "比赛页：确认当前卡片（模块未接管时的兜底）".into(),
        },
        // ---- 联赛主页 / 各类子页：按推进键 ----
        Screen::LeaguePage => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: is_key_match(evidence),
            reason: "联赛主页：前往比赛".into(),
        },
        Screen::PointsPage => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            reason: "积分页：进入我的联赛物品".into(),
        },
        Screen::MatchStartPage => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: is_key_match(evidence),
            reason: "起始页：下一步开赛".into(),
        },
        Screen::DifficultyPage => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            reason: "难度选择：按 A 确认当前难度".into(),
        },
        // ---- 需要「上移再 A」的页：默认焦点在取消/关闭上，直接 A 会按到取消 ----
        Screen::KeyMatchDialog => Decision {
            action: ActionKind::UpConfirm,
            match_finished: false,
            key_match: true,
            reason: "关键比赛弹窗：上移点 OK".into(),
        },
        Screen::PurchaseDialog => Decision {
            action: ActionKind::UpConfirm,
            match_finished: false,
            key_match: false,
            reason: "购买确认：上移到价格按钮".into(),
        },
        Screen::PaymentConfirmDialog => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            // 光标默认在「取消」，直接 A 即取消。**绝不能**走上移规则：
            // 上方就是付款键，上移+A 会花掉金币（正式版为此单列一类）。
            reason: "付款确认：直接按 A 取消".into(),
        },
        Screen::HasConfirm => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: is_key_match(evidence),
            reason: "确认页：按 A 推进".into(),
        },
        // ---- 只有 B 能离开的页 ----
        Screen::LeagueSquadPage => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            reason: "首发站位页：B 返回联赛主页".into(),
        },
        Screen::LeagueInfoPage => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            reason: "说明页：B 返回主页".into(),
        },
        Screen::MatchHistory => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            reason: "比赛历史页：B 返回主页".into(),
        },
        Screen::AnnouncementPage => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            // 白页没有 A 推进键；按 A 会把光标送进底下主菜单的导航（正式版注释原话）。
            reason: "公告白页：B 关闭".into(),
        },
        Screen::GachaPage => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            // 抽卡页：绝不消费。按 B 退出。
            reason: "抽卡页：B 退出（绝不消费）".into(),
        },
        // ---- 掉线重登链 ----
        Screen::TitleScreen => Decision {
            action: ActionKind::X,
            match_finished: false,
            key_match: false,
            // 标题画面的进入键是 X，A 无效。
            reason: "标题画面：按 X 进入".into(),
        },
        Screen::BootSplash | Screen::NotLoggedIn => Decision {
            action: ActionKind::LoginNav,
            match_finished: false,
            key_match: false,
            // 下 → 右 → A：默认焦点在顶部页签，直接 A 点不到「登录」。
            reason: "掉线重登：下→右→A".into(),
        },
        // ---- 只有 A 能推进的奖励/公告页 ----
        Screen::CampaignGridPage => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            reason: "活动网格页：按 A 继续".into(),
        },
        Screen::ItemList => Decision {
            action: ActionKind::Confirm,
            match_finished: false,
            key_match: false,
            reason: "物品列表：选中当前焦点行".into(),
        },
        // ---- 比赛场内 ----
        Screen::InMatch => Decision::none("比赛中：等待"),
        Screen::CnMatchPause => Decision {
            action: ActionKind::Back,
            match_finished: false,
            key_match: false,
            // 暂停菜单：没有「对局获胜」小字就不跳，B 回比赛。
            // 跳过判定由国服模块自己的 `allow_match_skip` 分支先行接管，
            // 走到这里说明不该跳 —— 按 B 回比赛是最安全的出口。
            reason: "国服暂停菜单：B 回比赛".into(),
        },
        Screen::FullTime => {
            let finished = streak >= finish_at;
            Decision {
                action: ActionKind::AdvanceResult,
                match_finished: finished,
                key_match: is_key_match(evidence),
                reason: if finished {
                    format!("全场结束连续 {streak} 轮（上限 {finish_at}）：判定完成一场")
                } else {
                    format!("全场结束第 {streak} 轮：继续连按")
                },
            }
        }
        Screen::Loading => Decision::none("加载中：等待"),
        Screen::Unknown => {
            // 未知界面（对齐正式版 `v7.3.2` `MatchBrain.Decide` default 分支）：
            // 1) 比赛内：按确认尝试推进覆盖层；
            // 2) 赛外 0 词（无文字证据 / 过渡帧）：绝不盲按，等下一帧；
            // 3) 水印加载页（仅 logo/版本号）：前 20 轮静候加载走完，不按 A/B 打断开赛；
            // 4) 赛外有字但未命中的未知页：满 3 轮按 A 试探推进，满 6 轮按 B 逃生脱困。
            if in_match {
                return Decision {
                    action: ActionKind::Confirm,
                    match_finished: false,
                    key_match: false,
                    reason: "比赛内未知界面：按确认尝试恢复".into(),
                };
            }
            let has_words = !evidence.is_empty() && !evidence.contains(" 0 词") && !evidence.starts_with("0 词");
            if !has_words {
                return Decision::none("未知界面：不动，等下一帧");
            }
            if evidence.contains("水印页") && streak <= 20 {
                return Decision::none("水印加载页：静候过场完成");
            }
            if streak >= 6 {
                Decision {
                    action: ActionKind::Back,
                    match_finished: false,
                    key_match: false,
                    reason: format!("未知界面连续 {streak} 轮：按 B 逃生"),
                }
            } else if streak >= 3 {
                Decision {
                    action: ActionKind::Confirm,
                    match_finished: false,
                    key_match: false,
                    reason: format!("未知界面连续 {streak} 轮：按 A 试探"),
                }
            } else {
                Decision::none("未知界面：不动，等下一帧")
            }
        }
    }
}

/// 证据里出现「关键」即视为关键比赛（正式版从比分页标题读）。
fn is_key_match(evidence: &str) -> bool {
    evidence.contains("关键") || evidence.to_lowercase().contains("key match")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_wins_over_everything() {
        for screen in [
            Screen::MatchHub,
            Screen::InMatch,
            Screen::FullTime,
            Screen::Loading,
            Screen::Unknown,
        ] {
            let d = decide(Screen::HasConfirm, "", 0, screen == Screen::InMatch);
            assert_eq!(d.action, ActionKind::Confirm);
            assert!(!d.match_finished);
        }
    }

    #[test]
    fn menu_starts_match() {
        let d = decide(Screen::MatchHub, "", 0, false);
        assert_eq!(d.action, ActionKind::StartMatch);
        assert!(!d.match_finished);
    }

    #[test]
    fn in_match_waits() {
        let d = decide(Screen::InMatch, "", 5, true);
        assert_eq!(d.action, ActionKind::None);
        assert!(!d.match_finished);
    }

    #[test]
    fn result_finishes_only_after_streak() {
        let early = decide(Screen::FullTime, "", 1, false);
        assert_eq!(early.action, ActionKind::AdvanceResult);
        assert!(!early.match_finished, "第 1 轮不能算完成一场");

        let done = decide(Screen::FullTime, "", RESULT_STREAK_TO_FINISH, false);
        assert!(done.match_finished);
    }

    #[test]
    fn result_a_key_count_drives_the_finish_threshold() {
        // 配置给 24（正式版默认）：前 23 轮都只是「继续连按」
        assert!(!decide_with(Screen::FullTime, "", 23, true, 24).match_finished);
        assert!(decide_with(Screen::FullTime, "", 24, true, 24).match_finished);
        // 配置给 0 = 用兜底 3，不会因为缺配置就永远不结束
        assert!(decide_with(Screen::FullTime, "", 3, true, 0).match_finished);
        // 配置给 1 = 被夹到兜底下限 3（一次误判不算结算完）
        assert!(!decide_with(Screen::FullTime, "", 2, true, 1).match_finished);
        assert!(decide_with(Screen::FullTime, "", 3, true, 1).match_finished);
    }

    #[test]
    fn loading_never_acts() {
        let d = decide(Screen::Loading, "", 0, true);
        assert_eq!(d.action, ActionKind::None);
    }

    #[test]
    fn unknown_acts_only_inside_match() {
        assert_eq!(decide(Screen::Unknown, "", 0, false).action, ActionKind::None);
        assert_eq!(decide(Screen::Unknown, "", 0, true).action, ActionKind::Confirm);
    }

    #[test]
    fn unknown_with_words_probes_a_then_escapes_b_while_watermark_waits() {
        assert_eq!(
            decide(Screen::Unknown, "无特征界面 · 5 词", 2, false).action,
            ActionKind::None
        );
        assert_eq!(
            decide(Screen::Unknown, "无特征界面 · 5 词", 3, false).action,
            ActionKind::Confirm
        );
        assert_eq!(
            decide(Screen::Unknown, "无特征界面 · 5 词", 6, false).action,
            ActionKind::Back
        );
        assert_eq!(
            decide(Screen::Unknown, "无特征界面（水印页） · 3 词", 10, false).action,
            ActionKind::None,
            "水印加载页在 20 轮宽限期内不能乱按 A/B"
        );
        assert_eq!(
            decide(Screen::Unknown, "无特征界面（水印页） · 3 词", 21, false).action,
            ActionKind::Back,
            "水印页超过 20 轮宽限仍卡死时交回 B 逃生"
        );
    }

    #[test]
    fn key_match_detected_from_evidence() {
        let d = decide(Screen::FullTime, "关键比赛 2-0", RESULT_STREAK_TO_FINISH, false);
        assert!(d.key_match);
    }

    #[test]
    fn normal_match_not_key() {
        let d = decide(Screen::FullTime, "普通比赛 2-0", RESULT_STREAK_TO_FINISH, false);
        assert!(!d.key_match);
    }
}
