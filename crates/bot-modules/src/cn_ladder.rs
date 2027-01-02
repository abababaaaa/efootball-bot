//! 国服「天梯巅峰赛（教练模式）」点击状态机。
//!
//! 教练主页和参赛模式弹窗用后台点击，避免键序跨页确认默认的「取消」。
//! 模式卡、比赛和结算页按各自页面规则使用手柄或鼠标。
//!
//! ## 实测页面链路（2026-12-01，逐页 OCR + 点击验证）
//!
//! ```text
//!   启动页        「开始游戏」                    (0.517, 0.808)
//!   主界面        底部五卡「天梯巅峰赛」           (0.122, 0.790)
//!   天梯选择页    四卡 2×2「天梯巅峰赛-教练」      (0.549, 0.605)
//!   教练主页      「前往比赛」                    (0.105, 0.247)
//!   模式弹窗      「单场比赛」                    (0.500, 0.512)
//!   场次弹窗      「下一步」                      (0.500, 0.570)
//!   黑屏 loading  ~45 秒（没有任何词，只能等）
//!   比赛内        「跳过比赛」→ 手柄 A
//!   结算页        手柄 A 连按
//! ```
//!
//! 括号里是 1280×760 窗口下的**归一化中心点**，只在 OCR 没读到锚点词时兜底；
//! 正常情况下优先点 OCR 读到的那个词的中心，这样换分辨率/换皮肤也能点准。
//!
//! ## 为什么状态机不是「按顺序点」
//!
//! 页面上写死的顺序会被任何一次弹窗、任何一次加载打断。这里改成**按当前画面
//! 认页**：每一拍重新看 OCR 有哪些词，只认「这一刻确实在该页」的锚点。
//! 认不出的画面一律 `Wait` —— 宁可不点，也不盲点（盲点最惨的后果是点进
//! 二级菜单然后在里面继续点，流程彻底跑飞）。

use crate::GuardedQueue;

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{check_stop, ModuleContext, Scenario, StepOutcome};

/// 点击的按住时长（毫秒）。
///
/// 70ms 是正式版 `BackgroundMouse.ClickNormalizedAsync` 的默认值 —— 后台
/// `PostMessage` 走消息队列，前端按序号处理，70ms 足够。
const CLICK_HOLD_MS: u32 = 70;

/// 第几轮起退回后台鼠标点击兜底（前 3 轮优先用手柄操作，给网络/系统卡顿留足响应窗口）。
const MOUSE_FALLBACK_ATTEMPT: u32 = 4;

/// 同一页面上第几轮起开始「落点微调」（后台鼠标兜底后连续点不动才微调）。
const NUDGE_FROM_ATTEMPT: u32 = MOUSE_FALLBACK_ATTEMPT + 2;

/// 国服五栏主页切到「比赛」页签的手柄序列（只切页签，**绝不盲按 Down+A**，避免焦点漂移误入我的联赛/学院）：
/// 上×2 归位顶栏 → 左×6 饱和回最左「推荐」（兼容从最右 ≡/🎁 图标起手）→ 右进「比赛」页签。
const HOME_TAB_MATCH_NAV: [ActionKind; 9] = [
    ActionKind::Up,
    ActionKind::Up,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Left,
    ActionKind::Right,
];

/// 判断当前画面是否明显属于**非天梯业务页面**（我的联赛 / 难度选择 / 周活动 / 学院训练）。
///
/// 只要不在五栏主页上，命中任一外模块强特征即判定为误入，必须立刻清空队列并按 B 退回，
/// 绝不允许在我的联赛或周活动里开赛。
pub fn is_foreign_mode_page(screen: Screen, ocr: &OcrResult) -> bool {
    if bot_vision::has_top_tabs(ocr) {
        return false;
    }
    if screen == Screen::DifficultyPage
        || ocr.contains("选择赛事等级")
        || ocr.contains("選擇賽事等級")
        || ocr.contains("选择比赛难度")
        || ocr.contains("選擇比賽難度")
    {
        return true;
    }
    if crate::cn_myleague::is_cn_myleague_home(ocr)
        || ocr.contains("我的联赛积分")
        || ocr.contains("我的聯賽積分")
        || ocr.contains("兑换积分")
        || ocr.contains("兌換積分")
        || ocr.contains("赛程表")
        || ocr.contains("賽程表")
        || ocr.contains("赛季纪录")
        || ocr.contains("賽季紀錄")
    {
        return true;
    }
    if ocr.contains("活动设置")
        || ocr.contains("晋级挑战")
        || ocr.contains("通关奖励")
        || ocr.contains("挑战清单")
        || ocr.contains("阵容奖励")
        || ocr.contains("特殊奖励")
    {
        return true;
    }
    ocr.contains("技巧训练") || ocr.contains("自由训练")
}

/// 教练天梯巅峰赛主页正特征（防止仅凭孤立「前往比赛」把其它模式误判成教练天梯）。
pub fn has_ladder_home_evidence(ocr: &OcrResult) -> bool {
    ocr.contains("天梯")
        || ocr.contains("巅峰赛")
        || ocr.contains("巔峰賽")
        || ocr.contains("可参赛场次")
        || ocr.contains("可參賽場次")
        || ocr.contains("本周剩余")
        || ocr.contains("剩余参赛")
        || ocr.contains("剩余场次")
        || parse_playable_count(ocr).is_some()
        || ocr.contains("全服排名")
        || ocr.contains("当前段位")
        || ocr.contains("當前段位")
        || ocr.contains("排行榜")
        || ocr.contains("晋级所需")
        || ocr.contains("连续自动比赛")
        || ocr.contains("历史最高")
}

/// 天梯模式选择页（2×2 卡片）手柄导航：右 → 下（落焦右下「天梯巅峰赛-教练」）→ A。
const MODE_SELECT_NAV: [ActionKind; 3] = [ActionKind::Right, ActionKind::Down, ActionKind::Confirm];

/// 启动页「开始游戏」按钮的兜底归一化坐标。
const FALLBACK_START: (f64, f64) = (0.517, 0.808);
/// 天梯选择页「天梯巅峰赛-教练」卡的兜底坐标。
const FALLBACK_COACH_CARD: (f64, f64) = (0.549, 0.605);
/// 教练主页「前往比赛」的兜底坐标。
const FALLBACK_GO_MATCH: (f64, f64) = (0.105, 0.247);
/// 「连续比赛」场次弹窗里「下一步」的兜底坐标。
const FALLBACK_NEXT_STEP: (f64, f64) = (0.500, 0.570);
/// 「上一场比赛被放弃」提示框里「确定」的兜底坐标。
///
/// 2026-12-01 实测（`D:\tmpdiag\snap1.png`，1258×704 客户区）：蓝底「确定」
/// 按钮中心在归一化 (0.706, 0.949)，贴着窗口底边。原来是 (0.499, 0.610)
/// —— 那是屏幕正中，点上去落在弹窗正文上，等于没点。
const FALLBACK_ABANDONED_OK: (f64, f64) = (0.706, 0.949);

/// 「连续比赛已完成」结算弹窗里「确认」的兜底坐标。
///
/// 2026-12-02 实测（`captures/20261202/020233_dump.png`，1251×704 客户区）：
/// 弹窗标题「连续比赛已完成」在 y≈0.442，蓝底「确认」按钮中心 (0.481, 0.691)。
const FALLBACK_CONTINUOUS_DONE_OK: (f64, f64) = (0.481, 0.691);

/// 限定到字段所在的卡片，再取紧跟标签的数字。整屏同行可能还有球员数据和段位奖励。
fn field_number(ocr: &OcrResult, labels: &[&str], bounds: [f64; 4]) -> Option<u32> {
    let [left, top, right, bottom] = bounds;
    let region = OcrResult {
        words: ocr.words.iter()
            .filter(|w| (left..=right).contains(&w.x) && (top..=bottom).contains(&w.y))
            .cloned().collect(),
        ..Default::default()
    };
    for line in region.lines() {
        // 规范化会丢掉小数点，保留数字分隔符，避免把 0.00 变成有效的 000。
        let text = bot_vision::ocr::normalize(&line.text.replace(['.', '。', '．'], "-"));
        for label in labels {
            if let Some((_, value)) = text.split_once(label) {
                let end = value.bytes().take_while(u8::is_ascii_digit).count();
                if value[end..].starts_with('-') {
                    continue;
                }
                if let Ok(n) = value[..end].parse() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn is_mode_dialog(ocr: &OcrResult) -> bool {
    bot_vision::popup::is_ladder_mode_dialog(ocr.words.iter().map(|w| w.text.as_str()))
}

/// 弹窗遮住了主页场次的末位，不能用底层数字补读。
pub fn parse_playable_count(ocr: &OcrResult) -> Option<u32> {
    if is_mode_dialog(ocr) || ocr.joined_contains("当前剩余参赛场次") {
        field_number(ocr, &["当前剩余参赛场次"], [0.35, 0.33, 0.65, 0.54])
    } else {
        field_number(ocr, &["本周可参赛场次"], [0.04, 0.20, 0.30, 0.33])
    }
}

fn last_number_in(s: &str) -> Option<u32> {
    let mut last: Option<u32> = None;
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(n) = cur.parse::<u32>() {
                last = Some(n);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(n) = cur.parse::<u32>() {
            last = Some(n);
        }
    }
    last
}

/// 解析教练天梯主页左下角「全服排名」（如 `第45名` / `第1019名` / `未上榜`）。
pub fn parse_global_rank(ocr: &OcrResult) -> Option<String> {
    // 1) 优先在左下角区域（x <= 0.50, y >= 0.52）找「第N名」或「未上榜」
    for w in &ocr.words {
        if w.x > 0.50 || w.y < 0.52 {
            continue;
        }
        let ot = w.norm();
        let s = ot.norm();
        if s.contains("未上榜") {
            return Some("未上榜".to_string());
        }
        if s.contains("第") && s.contains("名") {
            if let Some(n) = last_number_in(s) {
                return Some(format!("第{n}名"));
            }
        }
    }
    // 只取左下角排名卡上的数字，不能将同一行的天梯积分当作排名。
    if let Some(n) = field_number(ocr, &["全服排名第", "全服排名"], [0.04, 0.60, 0.25, 0.86]) {
        return Some(format!("第{n}名"));
    }
    // 3) 若「全服排名」下方紧跟纯数字词
    if let Some(anchor) = ocr
        .find_all("全服排名")
        .into_iter()
        .find(|w| w.x <= 0.45 && w.y >= 0.52)
    {
        if let Some(below) = ocr
            .words
            .iter()
            .filter(|w| {
                (w.x - anchor.x).abs() <= 0.12 && w.y > anchor.y && (w.y - anchor.y) <= 0.14
            })
            .find_map(|w| last_number_in(w.norm().norm()))
        {
            return Some(format!("第{below}名"));
        }
    }
    None
}

/// 解析教练天梯主页中央「天梯积分: 2500」。
pub fn parse_ladder_points(ocr: &OcrResult) -> Option<u32> {
    field_number(ocr, &["天梯积分", "天梯積分"], [0.35, 0.63, 0.64, 0.81])
}

/// 解析教练天梯主页「当前段位」（如 `宗师联赛`）。
pub fn parse_ladder_tier(ocr: &OcrResult) -> Option<String> {
    const TIER_HINTS: [&str; 8] = [
        "宗师", "传奇", "王者", "大师", "专家", "职业", "业余", "新秀",
    ];
    for w in &ocr.words {
        if w.y < 0.55 || w.y > 0.88 {
            continue;
        }
        let ot = w.norm();
        let s = ot.norm();
        if s.contains("教练天梯") || s.contains("段位奖励") || s.contains("当前段位") {
            continue;
        }
        if TIER_HINTS.iter().any(|h| s.contains(h)) && s.chars().count() <= 8 {
            return Some(s.to_string());
        }
    }
    None
}

/// 国服天梯的当前阶段（只用于诊断输出，决策以 OCR 为准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LadderPhase {
    /// 还没进游戏（启动页 / KONAMI 动画 / 黑屏 loading）。
    Boot,
    /// 主界面（底部五张大卡）。
    Home,
    /// 天梯模式选择页（四卡 2×2）。
    ModeSelect,
    /// 教练天梯主页。
    LadderHome,
    InMatch,
    Result,
    /// 段位积分页（网页层，推进键是键盘「C」）。
    RankProgress,
    Done,
}

pub struct CnLadder {
    phase: LadderPhase,
    /// 手柄组合键队列（带页面通行证与动作回执确认）。
    queue: GuardedQueue,
    /// 组合键发完后的页面过渡冷却拍数。
    cooldown: u32,
    /// 本拍要交给引擎的副作用。
    effects: Vec<SideEffect>,
    /// 已经尝试推进「开始游戏」几次（防死循环：启动页推不动时给出明确报错）。
    boot_clicks: u32,
    /// 上一轮疑似 0 场的页面。主页和弹窗分别复核，跨页不累计。
    zero_candidate: Option<bool>,
    /// 本拍「同一页已经停了几轮」，来自 `ModuleContext::streak`。
    attempt: u32,
    /// 本轮天梯赛战绩统计（胜 / 平 / 负，单场只计一次）。
    wins: u32,
    draws: u32,
    losses: u32,
    /// 当前刚结束的这场比赛是否已记录胜负（进新一场 `InMatch` 时清零）。
    match_result_recorded: bool,
    /// 已检测到剩余参赛场次为 0，正在先关闭弹窗以读取左下角全服排名并优雅停止。
    finishing_zero_left: bool,
    /// 剩余 0 场收尾阶段已尝试关闭弹窗的拍数（防死等）。
    zero_finish_ticks: u32,
    /// 连续检测到误入外模块（我的联赛/难度选择/周活动/学院）并按 B 退回的次数。
    foreign_escapes: u32,
}

impl CnLadder {
    pub fn new() -> Self {
        Self {
            phase: LadderPhase::Boot,
            queue: GuardedQueue::new(),
            cooldown: 0,
            effects: Vec::new(),
            boot_clicks: 0,
            zero_candidate: None,
            attempt: 0,
            wins: 0,
            draws: 0,
            losses: 0,
            match_result_recorded: false,
            finishing_zero_left: false,
            zero_finish_ticks: 0,
            foreign_escapes: 0,
        }
    }

    /// 尝试从当前结算/横幅画面提取本场胜平负（每场只计一次）。
    fn record_match_outcome_if_seen(&mut self, ocr: &OcrResult) {
        if self.match_result_recorded {
            return;
        }
        if ocr.contains("对局获胜")
            || ocr.contains("對局獲勝")
            || ocr.contains("胜利")
            || ocr.contains("勝利")
            || ocr.contains("获胜")
        {
            self.wins = self.wins.saturating_add(1);
            self.match_result_recorded = true;
        } else if ocr.contains("平局") || ocr.contains("战平") || ocr.contains("戰平") {
            self.draws = self.draws.saturating_add(1);
            self.match_result_recorded = true;
        } else if ocr.contains("败北")
            || ocr.contains("敗北")
            || ocr.contains("落败")
            || ocr.contains("比赛失败")
            || ocr.contains("对局失败")
        {
            self.losses = self.losses.saturating_add(1);
            self.match_result_recorded = true;
        }
    }

    /// 组装巅峰赛剩余 0 场时的最终结算摘要（包含胜场、平/负、胜率、总场数、全服排名、段位与积分）。
    fn build_zero_left_summary(&self, ctx: &ModuleContext<'_>) -> String {
        let recorded = (self.wins + self.draws + self.losses) as u64;
        let total = ctx.matches_done.max(recorded);
        let rate_base = if recorded > 0 { recorded } else { total };
        let win_rate = if rate_base > 0 {
            format!("{:.1}%", self.wins as f64 * 100.0 / rate_base as f64)
        } else {
            "—".to_string()
        };
        let rank = parse_global_rank(ctx.ocr).unwrap_or_else(|| "未识别".to_string());
        let mut parts = vec![
            "国服天梯巅峰赛本周可参赛场次已用尽（剩余 0 场），已自动停止".to_string(),
            format!("总场数：{total} 场"),
            format!("胜场：{} 场（平 {} / 负 {}）", self.wins, self.draws, self.losses),
            format!("胜率：{win_rate}"),
            format!("全服排名：{rank}"),
        ];
        if let Some(tier) = parse_ladder_tier(ctx.ocr) {
            parts.push(format!("当前段位：{tier}"));
        }
        if let Some(pts) = parse_ladder_points(ctx.ocr) {
            parts.push(format!("天梯积分：{pts}"));
        }
        parts.join("｜")
    }

    pub fn phase(&self) -> LadderPhase {
        self.phase
    }

    /// 压入一串手柄组合键（绑定当前来源页）并立即偷看第一枚，发完后留 `cooldown` 拍等待切页。
    fn begin_pad_seq(
        &mut self,
        origin: Screen,
        seq: &[ActionKind],
        cooldown: u32,
        log_msg: &str,
    ) -> StepOutcome {
        self.queue.replace_on(origin, seq.iter().copied());
        self.cooldown = cooldown;
        self.effects.push(SideEffect::Log {
            level: "Info",
            text: log_msg.to_string(),
        });
        match self.queue.peek_for(origin) {
            Some(first) => StepOutcome::Act(first),
            None => StepOutcome::Wait,
        }
    }

    /// 按「第几轮」给落点做小幅位移。
    fn nudge(&self, x: f64, y: f64) -> (f64, f64) {
        if self.attempt < NUDGE_FROM_ATTEMPT {
            return (x, y);
        }
        // 六档轮转：原样 → 上 → 下 → 左 → 右 → 下偏右（按钮常压下沿）。
        match (self.attempt - NUDGE_FROM_ATTEMPT) % 6 {
            0 => (x, y),
            1 => (x, y - 0.012),
            2 => (x, y + 0.012),
            3 => (x - 0.012, y),
            4 => (x + 0.012, y),
            _ => (x + 0.006, y + 0.024),
        }
    }

    /// 排一次**后台**鼠标兜底点击：优先点 OCR 读到的那个词，读不到用兜底坐标。
    /// 始终走后台消息（`foreground: false`），绝不抢前台窗口与物理鼠标。
    fn click_word(&mut self, word: Option<&bot_vision::OcrWord>, fallback: (f64, f64), what: &str) {
        let (bx, by) = match word {
            Some(w) => (w.x, w.y),
            None => fallback,
        };
        let (x, y) = self.nudge(bx, by);
        let how = if (x, y) != (bx, by) {
            "后台兜底·换落点"
        } else {
            "后台兜底"
        };
        let text = format!(
            "国服天梯：点「{what}」({x:.3},{y:.3})·第{}轮·{how}",
            self.attempt
        );
        crate::steplog::push(&mut self.effects, self.attempt, false, text);
        self.effects.push(SideEffect::Click {
            x,
            y,
            hold_ms: CLICK_HOLD_MS,
            foreground: false,
        });
    }

    /// 在 OCR 结果里找一个「文本包含 `needle`、且中心落在 y 区间内」的词。
    ///
    /// 为什么要限定 y：国服页面经常同时出现同一个词的两种形态
    /// （主界面底部卡「天梯巅峰赛」在 y≈0.79，教练主页标题「教练天梯巅峰赛」
    /// 在 y≈0.09），不限区域会在主页上把标题当卡片点。
    fn find_in_band<'a>(
        ocr: &'a OcrResult,
        needle: &str,
        y_min: f64,
        y_max: f64,
    ) -> Option<&'a bot_vision::OcrWord> {
        ocr.find_all(needle)
            .into_iter()
            .filter(|w| w.y >= y_min && w.y <= y_max)
            // 同区间里取最靠下的：卡行在页面下部，越往下越可能是主按钮
            .max_by(|a, b| a.y.total_cmp(&b.y))
    }
}

impl Default for CnLadder {
    fn default() -> Self {
        Self::new()
    }
}

impl Scenario for CnLadder {
    fn id(&self) -> &'static str {
        ids::CN_DAILY
    }

    fn in_match(&self) -> bool {
        self.phase == LadderPhase::InMatch
    }

    fn reset(&mut self) {
        self.phase = LadderPhase::Boot;
        self.queue.clear();
        self.cooldown = 0;
        self.effects.clear();
        self.boot_clicks = 0;
        self.zero_candidate = None;
        self.attempt = 0;
        self.wins = 0;
        self.draws = 0;
        self.losses = 0;
        self.match_result_recorded = false;
        self.finishing_zero_left = false;
        self.zero_finish_ticks = 0;
        self.foreign_escapes = 0;
    }

    fn invalidate_plan(&mut self) {
        self.queue.clear();
        self.cooldown = 0;
        self.zero_candidate = None;
    }

    fn on_action_receipt(&mut self, action: ActionKind, receipt: bot_engine::ActionReceipt) {
        self.queue.on_receipt(action, receipt);
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        // 先记下「这一页已经停了几轮」。引擎给的 streak 是 1 起，画面一变就重置
        // —— 正好当「本页第几轮」用（正式版 CnAdvance 的 attempt 语义一致）。
        self.attempt = ctx.streak.max(1);
        let previous_zero = self.zero_candidate.take();

        if self.phase == LadderPhase::Done {
            return StepOutcome::Done("国服天梯已完成".into());
        }

        if let Some(reason) = check_stop(ctx) {
            self.phase = LadderPhase::Done;
            return StepOutcome::Done(reason);
        }

        // ---- 加载中：绝对不许点 ----
        //
        // 为什么必须在这里拦一道：国服点「下一步」后是纯黑 + 白色 spinner，
        // 实测要 45 秒。这段时间 OCR 拿不到新帧，会**复用上一帧的词**
        // （引擎的静帧复用逻辑），于是页面看起来还是「连续比赛场次 / 下一步」——
        // 不拦的话会在这 45 秒里每 1.5 秒往黑屏上点一下，攒下几十个点击，
        // 进比赛后这些点击会一次性排队生效，流程直接跑飞。
        if ctx.screen == Screen::Loading {
            self.queue.clear();
            self.cooldown = 0;
            self.effects.clear();
            return StepOutcome::Wait;
        }

        // ---- 比赛内：切回手柄 ----
        //
        // 国服比赛内右上角「跳过比赛」横幅印的是菜单键（Start），必须等绿勾亮起且非进球庆祝
        // （不含「累计进球」）时按 `Start` 唤出跳过确认窗，绝不能按 `Confirm`（A 是传球）。
        if ctx.screen == Screen::InMatch {
            self.queue.clear();
            self.cooldown = 0;
            self.match_result_recorded = false;
            self.foreign_escapes = 0;
            self.phase = LadderPhase::InMatch;
            if crate::can_skip_cn_match(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Start);
            }
            if crate::is_in_match_cutscene_skip_for(ctx.ocr, ctx.frame, true) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Yield;
        }

        // ---- 国服赛中暂停 / 跳过确认 / 「对局获胜」横幅 ----
        if ctx.screen == Screen::CnMatchPause
            || crate::is_cn_skip_confirm_dialog(ctx.ocr)
            || ctx.ocr.contains("对局获胜")
        {
            self.queue.clear();
            self.cooldown = 0;
            if crate::is_cn_skip_confirm_dialog(ctx.ocr) {
                return crate::step_cn_skip_confirm_dialog(ctx, &mut self.effects);
            }
            if ctx.ocr.contains("对局获胜") {
                self.record_match_outcome_if_seen(ctx.ocr);
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Act(ActionKind::Back);
        }

        // ---- 结算页：连按 A 收奖励 ----
        //
        // 但国服天梯的「赛后小结」（段位分 + 最佳球员）不是原生结算页，它是
        // **网页层**：手柄 A/B 都不生效。实机 2026-11-07 12:15 在这页上 A 连按
        // 42 次画面一动不动（正式版 `PeakLadderScenario.cs:403` 记着这条）。
        // 正式版把这一页单列成 `PlScreen.MatchSummary`，走
        // `HandleWebLayerPageAsync(obs, {"确认","确定","下一步"}, null, "赛后小结", ct)`
        // —— 也就是国服键序阶梯（RT → A → 后台鼠标兜底）。
        let looks_match_summary = ctx.screen == Screen::FullTime
            && (ctx.ocr.contains("本次段位分")
                || (ctx.ocr.contains("最佳球员") && ctx.ocr.contains("连续比赛已完成")));
        if looks_match_summary {
            self.queue.clear();
            self.cooldown = 0;
            self.phase = LadderPhase::Result;
            self.record_match_outcome_if_seen(ctx.ocr);
            return crate::cn_advance::advance_web_layer(
                ctx,
                "赛后小结",
                None,
                &["确认", "确定", "下一步"],
                0, // 这一页没有印键盘提示，只走 RT/A/鼠标阶梯
                &mut self.effects,
            );
        }

        if ctx.screen == Screen::FullTime {
            self.queue.clear();
            self.cooldown = 0;
            self.phase = LadderPhase::Result;
            self.record_match_outcome_if_seen(ctx.ocr);
            return StepOutcome::Act(ActionKind::AdvanceResult);
        }

        // ---- 赛前球场「比赛起始页」（已匹配进场，右下角「RT 前往比赛 >」）----
        // 画面上不会出现「天梯」字样，不能被下方教练主页正特征校验拦住；直接按国服键序推进开球。
        if ctx.screen == Screen::MatchStartPage {
            self.queue.clear();
            self.cooldown = 0;
            self.foreign_escapes = 0;
            return crate::cn_advance::advance_at(
                ctx,
                self.attempt,
                "国服天梯·比赛起始页",
                Some((0.880, 0.920)),
                &["前往比赛", "开始比赛", "下一步"],
                &mut self.effects,
            );
        }

        // ---- 防误入外模块守卫（最高优先级，先于队列吐键与所有主页/推进分支）----
        // 若不慎进入「我的联赛 / 难度选择 / 周活动 / 学院」，立即清空残留队列并按 B 退回，
        // 绝不允许在非天梯模式里自动开赛。
        if is_foreign_mode_page(ctx.screen, ctx.ocr) {
            self.queue.clear();
            self.cooldown = 0;
            self.foreign_escapes = self.foreign_escapes.saturating_add(1);
            if self.foreign_escapes > 6 {
                return StepOutcome::Error(
                    "国服天梯：连续误入非天梯页面（我的联赛/难度选择/周活动/学院）且未能退回，已停止挂机防止打错模式".into(),
                );
            }
            self.effects.push(SideEffect::Log {
                level: "Warn",
                text: format!(
                    "国服天梯：检测到误入非天梯页面（我的联赛/难度选择/周活动/学院），按 B 退出回主页（第 {} 次）",
                    self.foreign_escapes
                ),
            });
            return StepOutcome::Act(ActionKind::Back);
        }

        let mode_dialog = is_mode_dialog(ctx.ocr);
        if mode_dialog || ctx.ocr.contains("前往比赛") {
            // 模式卡和教练主页可能共用同一个粗分类，不能把队尾的 A 带到下一层。
            self.queue.clear();
        }
        // 先吐完正在执行的手柄组合键队列（绑定来源页，切页或弹窗自动作废）。
        if let Some(action) = self.queue.peek_for(ctx.screen) {
            return StepOutcome::Act(action);
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return StepOutcome::Wait;
        }

        // ---- 0) 全屏海报页：右上角「关闭」= 手柄 B ----
        //
        // 国服会在进主界面前插一张全屏宣传页（2026-12-01 实测是「26-27 战队
        // 超级联赛夏季赛（S12）」的赛季 MVP 海报：红发球员 + 金杯 + 大字 MVP，
        // 右上角一个「B 关闭」）。这一页挡在所有页面之前，不退出它后面每一步
        // 都点不动。
        //
        // **这一页必须用手柄 B，不能用鼠标点右上角**。2026-12-01 实测：
        // 真鼠标点 (0.881,0.117)（OCR 读到的「关闭」词中心）连点 27 次、
        // 游戏窗口一直是同一帧；改发手柄 B（`XInputProxy` B=0x2000）一次就退出。
        // 那个按钮上画着 B 键图标不是装饰 —— 它是原生手柄 UI，不是触屏按钮。
        //
        // 也必须放在 `advance()` 之前拦：共享阶梯的 ADVANCE_WORDS 里有「关闭」，
        // 会把这一页当成普通弹窗返回 `Act(Confirm)`（按手柄 A）。而 A 在这页
        // 无效（只有 B 有效），实测就是这么每 1.5 秒按一次 A，28 次之后
        // 「页面超时：比赛菜单 停留超过 45 秒」整个会话被停掉。
        //
        // 判据只要「关闭」在右上角：这个词在任何页面都表示「关掉这一层」，
        // 位置限定 x≥0.70 / y≤0.25 就只命中真正的角落关闭钮，不会误点正文里的字。
        if ctx
            .ocr
            .find_all("关闭")
            .into_iter()
            .chain(ctx.ocr.find_all("關閉"))
            .any(|w| w.x >= 0.70 && w.y <= 0.25)
        {
            self.effects.push(SideEffect::Log {
                level: "Info",
                text: "国服天梯：海报页「关闭」→ 手柄 B".into(),
            });
            return StepOutcome::Act(ActionKind::Back);
        }

        // ---- 0b) 海报页的「关闭」没读出来时的兜底 ----
        //
        // 小字漏读在这台机器上是常态（PP-OCRv6 Tiny）。海报页背景是金色大字
        // + 人像，「关闭」两个小字很容易丢。丢了就会落到 `advance()` → 按 A →
        // 死等到页面超时。所以再给一次机会：只要认得出这是联赛宣传页
        // （「MVP」「超级联赛」「战队联赛」「历史首位」任一），且看不到主界面
        // 的任何一个标志词，就发手柄 B。后者是防止哪天主界面顶部也挂上
        // 「超级联赛」入口时，把主界面当成海报页按 B（B 在主界面会返回上一层，
        // 不会造成破坏，但也没必要抖一下）。
        const POSTER_MARKERS: [&str; 6] = [
            "MVP",
            "超级联赛",
            "超級聯賽",
            "战队联赛",
            "戰隊聯賽",
            "历史首位",
        ];
        const HOME_MARKERS: [&str; 7] = [
            "天梯巅峰赛",
            "天梯巅峰賽",
            "活动中心",
            "球隊陣容",
            "球队阵容",
            "我的球队",
            "开始游戏",
        ];
        if ctx.ocr.contains_any(&POSTER_MARKERS) && !ctx.ocr.contains_any(&HOME_MARKERS) {
            self.effects.push(SideEffect::Log {
                level: "Info",
                text: "国服天梯：海报页（未读到「关闭」）→ 手柄 B".into(),
            });
            return StepOutcome::Act(ActionKind::Back);
        }

        // ---- 0c) 「上一场比赛被放弃」提示 → 点「确定」 ----
        //
        // 上一次挂机被强制结束（或进程被杀）时，游戏下次进主界面前会弹这个：
        // 标题「上一场比赛被放弃」+ 正文「无法返回比赛。你败北了。」+ 蓝底「确定」。
        // 不点掉它，整个启动页都点不动 —— 实测连点「开始游戏」10 次毫无反应。
        //
        // **必须排在所有「认页面」分支之前**：这个弹窗盖在主界面之上，
        // OCR 同时读得到弹窗文字和主界面底部卡（「天梯巅峰赛」在 y≈0.79），
        // 排在后面就会被第 5 步抢先点主界面卡 —— 而卡被弹窗挡着，点了等于白点。
        //
        // y 上界必须到 1.0：1280×760 实测按钮中心在 y≈0.949，
        // 原来写 0.90 直接把它滤掉，只能靠兜底坐标。
        if ctx.ocr.contains("上一场比赛被放弃")
            || ctx.ocr.contains("上一场比赛被放棄")
            || ctx.ocr.contains("无法返回比赛")
            || ctx.ocr.contains("無法返回比賽")
        {
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                let act = if self.attempt == 1 {
                    ActionKind::Confirm
                } else {
                    ActionKind::Next
                };
                self.effects.push(SideEffect::Log {
                    level: "Info",
                    text: format!(
                        "国服天梯：上一场比赛被放弃 → 手柄 {}",
                        if self.attempt == 1 { "A" } else { "RT" }
                    ),
                });
                return StepOutcome::Act(act);
            }
            let w = Self::find_in_band(ctx.ocr, "确定", 0.35, 1.0)
                .or_else(|| Self::find_in_band(ctx.ocr, "確定", 0.35, 1.0))
                .or_else(|| Self::find_in_band(ctx.ocr, "确认", 0.35, 1.0));
            self.click_word(w, FALLBACK_ABANDONED_OK, "上一场比赛被放弃·确定");
            return StepOutcome::Wait;
        }

        // ---- 0d) 「连续比赛已完成」结算弹窗 → 优先手柄，后台鼠标兜底 ----
        if ctx.ocr.contains("连续比赛已完成")
            || ctx.ocr.contains("連續比賽已完成")
            || ctx.ocr.contains("已完成5场")
            || ctx.ocr.contains("本次段位分")
        {
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                let act = if self.attempt == 1 {
                    ActionKind::Confirm
                } else {
                    ActionKind::Next
                };
                self.effects.push(SideEffect::Log {
                    level: "Info",
                    text: format!(
                        "国服天梯：连续比赛已完成 → 手柄 {}",
                        if self.attempt == 1 { "A" } else { "RT" }
                    ),
                });
                return StepOutcome::Act(act);
            }
            let w = Self::find_in_band(ctx.ocr, "确认", 0.50, 0.95)
                .or_else(|| Self::find_in_band(ctx.ocr, "確認", 0.50, 0.95))
                .or_else(|| Self::find_in_band(ctx.ocr, "确定", 0.50, 0.95));
            self.click_word(w, FALLBACK_CONTINUOUS_DONE_OK, "连续比赛已完成·确认");
            return StepOutcome::Wait;
        }

        // ---- 以下全部按当前画面认页，顺序 = 从「最靠近开赛」到「最外层」 ----
        //
        // 关键约束：**越具体的页越先判**。天梯选择页的「天梯巅峰赛-教练」
        // 也包含「天梯巅峰赛」，主界面底部卡同理；顺序错了会点错层级。

        let left = parse_playable_count(ctx.ocr);
        if left.is_some_and(|n| n > 0) {
            self.finishing_zero_left = false;
            self.zero_finish_ticks = 0;
        }
        if !self.finishing_zero_left && left == Some(0) {
            if previous_zero != Some(mode_dialog) {
                self.zero_candidate = Some(mode_dialog);
                self.effects.push(SideEffect::RefreshNavigation);
                self.effects.push(SideEffect::Log {
                    level: "Info",
                    text: "国服天梯：首次读到剩余 0 场，暂停操作并复核".into(),
                });
                return StepOutcome::Wait;
            }
            self.finishing_zero_left = true;
        }

        // 0e) 本周可参赛场次用尽判定：
        // 若当前正盖着「请选择参赛模式」弹窗，先按 B（必要时后台点「取消」）关掉弹窗，
        // 露出教练天梯主页左下角的「全服排名 / 当前段位 / 天梯积分」后再输出完整战绩总结并自动停止。
        if self.finishing_zero_left {
            if mode_dialog && self.zero_finish_ticks < 4 {
                self.zero_finish_ticks = self.zero_finish_ticks.saturating_add(1);
                if self.zero_finish_ticks <= 2 {
                    self.effects.push(SideEffect::Log {
                        level: "Info",
                        text: "国服天梯：剩余参赛场次为 0，先取消弹窗以读取左下角全服排名（动作：🎮B）"
                            .into(),
                    });
                    return StepOutcome::Act(ActionKind::Back);
                }
                let w = Self::find_in_band(ctx.ocr, "取消", 0.60, 0.85);
                self.click_word(w, (0.500, 0.715), "取消");
                return StepOutcome::Wait;
            }
            let summary = self.build_zero_left_summary(ctx);
            self.phase = LadderPhase::Done;
            self.effects.push(SideEffect::Log {
                level: "Success",
                text: summary.clone(),
            });
            return StepOutcome::Done(summary);
        }

        // 首次弹窗默认选中取消。只点单场按钮，文字没读全时等待，避免误点底层主页。
        if mode_dialog {
            if let Some(w) = ctx.ocr.words.iter().find(|w| {
                (0.38..=0.62).contains(&w.x) && (0.46..=0.57).contains(&w.y)
                    && w.norm().norm() == "单场比赛"
            }) {
                self.click_word(Some(w), (w.x, w.y), "单场比赛");
                // 弹窗关掉后主页短暂露出，等待加载，避免重新打开弹窗。
                self.cooldown = 8;
            }
            return StepOutcome::Wait;
        }

        // 2) 场次弹窗 → 优先手柄（RT / A），后台鼠标兜底点「下一步」
        if ctx.ocr.contains("请选择连续自动比赛")
            || ctx.ocr.contains("連續比賽場次")
            || ctx.ocr.contains("连续比赛场次")
        {
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                let act = if self.attempt == 1 {
                    ActionKind::Next
                } else {
                    ActionKind::Confirm
                };
                self.effects.push(SideEffect::Log {
                    level: "Info",
                    text: format!(
                        "国服天梯：连续比赛场次弹窗 → 手柄 {}",
                        if self.attempt == 1 { "RT" } else { "A" }
                    ),
                });
                return StepOutcome::Act(act);
            }
            let w = Self::find_in_band(ctx.ocr, "下一步", 0.45, 0.75);
            self.click_word(w, FALLBACK_NEXT_STEP, "下一步");
            return StepOutcome::Wait;
        }

        // 3) 教练天梯主页 → 必须同时满足天梯正特征才允许推进（禁止仅凭孤立「前往比赛」盲开赛）
        if ctx.ocr.contains("前往比赛") || ctx.ocr.contains("前往比賽") {
            if !has_ladder_home_evidence(ctx.ocr) {
                self.effects.push(SideEffect::Log {
                    level: "Warn",
                    text: "国服天梯：读到「前往比赛」但缺少天梯特征，暂停操作等待复核（禁止盲开赛）".into(),
                });
                return StepOutcome::Wait;
            }
            self.foreign_escapes = 0;
            self.phase = LadderPhase::LadderHome;
            // 只发一次定点点击。主页切换有延迟，紧跟的 RT 可能落到新弹窗的取消上。
            let w = Self::find_in_band(ctx.ocr, "前往比赛", 0.10, 0.45);
            self.click_word(w, FALLBACK_GO_MATCH, "前往比赛");
            self.cooldown = 2;
            return StepOutcome::Wait;
        }

        // 4) 天梯选择页 → 优先手柄导航（右→下→A 落焦「天梯巅峰赛-教练」），后台鼠标兜底
        let coach_card = ctx
            .ocr
            .find_all("天梯巅峰赛")
            .into_iter()
            .chain(ctx.ocr.find_all("天梯巅峰賽"))
            .filter(|w| w.y >= 0.40 && w.y <= 0.90 && w.norm().contains("教练"))
            .max_by(|a, b| a.y.total_cmp(&b.y));
        if let Some(w) = coach_card {
            self.foreign_escapes = 0;
            self.phase = LadderPhase::ModeSelect;
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                return self.begin_pad_seq(
                    ctx.screen,
                    &MODE_SELECT_NAV,
                    2,
                    "检测到天梯模式选择页，动作：🎮→↓A（选天梯巅峰赛-教练）",
                );
            }
            let (x, y) = (w.x, w.y);
            self.click_word(Some(w), (x, y), "天梯巅峰赛-教练");
            return StepOutcome::Wait;
        }

        // 4b) 确认是选择页但没读全卡片文字 → 同样优先手柄，后台鼠标兜底
        if ctx.ocr.contains("手动") || ctx.ocr.contains("手動") {
            self.foreign_escapes = 0;
            self.phase = LadderPhase::ModeSelect;
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                return self.begin_pad_seq(
                    ctx.screen,
                    &MODE_SELECT_NAV,
                    2,
                    "检测到天梯模式选择页，动作：🎮→↓A（选天梯巅峰赛-教练）",
                );
            }
            self.click_word(None, FALLBACK_COACH_CARD, "天梯巅峰赛-教练（兜底坐标）");
            return StepOutcome::Wait;
        }

        // 5) 主界面：
        //    - 已在「比赛」页签看到「天梯巅峰赛」卡片（y ∈ [0.55, 0.95]）→ 直接后台鼠标点击卡片中心，
        //      彻底杜绝手柄盲按超调误进「我的联赛 / 学院」；
        //    - 在其它页签（推荐/俱乐部/签约/商店）→ 先点顶栏「比赛」页签或用无 Confirm 的切页序列
        //      切到「比赛」页签，下一拍再精准点击「天梯巅峰赛」卡片。
        let home_tile = Self::find_in_band(ctx.ocr, "天梯巅峰赛", 0.55, 0.95)
            .or_else(|| Self::find_in_band(ctx.ocr, "天梯巅峰賽", 0.55, 0.95));
        if let Some(w) = home_tile {
            self.phase = LadderPhase::Home;
            let target = if self.attempt % 2 == 1 {
                let target_y = if w.y > 0.62 {
                    (w.y - 0.12).clamp(0.45, 0.78)
                } else {
                    w.y
                };
                (w.x, target_y)
            } else {
                (w.x, w.y)
            };
            self.click_word(None, target, "天梯巅峰赛");
            return StepOutcome::Wait;
        }
        if bot_vision::has_top_tabs(ctx.ocr) {
            self.phase = LadderPhase::Home;
            if self.attempt == 1 {
                if let Some(tab) = Self::find_in_band(ctx.ocr, "比赛", 0.0, 0.16)
                    .or_else(|| Self::find_in_band(ctx.ocr, "比賽", 0.0, 0.16))
                {
                    let (x, y) = (tab.x, tab.y);
                    self.click_word(Some(tab), (x, y), "比赛页签");
                    return StepOutcome::Wait;
                }
            }
            return self.begin_pad_seq(
                ctx.screen,
                &HOME_TAB_MATCH_NAV,
                2,
                "国服天梯：主界面 → 切到「比赛」页签（不盲按 A）",
            );
        }

        // 6) 启动页 → 优先手柄（A / Start），后台鼠标兜底点「开始游戏」
        if let Some(w) = Self::find_in_band(ctx.ocr, "开始游戏", 0.55, 1.0)
            .or_else(|| Self::find_in_band(ctx.ocr, "開始遊戲", 0.55, 1.0))
        {
            self.phase = LadderPhase::Boot;
            self.boot_clicks = self.boot_clicks.saturating_add(1);
            if self.boot_clicks > 10 {
                return StepOutcome::Error(
                    "启动页「开始游戏」尝试 10 次仍未进入（游戏可能卡在登录/更新）".into(),
                );
            }
            if self.attempt < MOUSE_FALLBACK_ATTEMPT {
                let act = if self.attempt == 1 {
                    ActionKind::Confirm
                } else {
                    ActionKind::Start
                };
                self.effects.push(SideEffect::Log {
                    level: "Info",
                    text: format!(
                        "国服天梯：启动页「开始游戏」→ 手柄 {}",
                        if self.attempt == 1 { "A" } else { "Start" }
                    ),
                });
                return StepOutcome::Act(act);
            }
            self.click_word(Some(w), FALLBACK_START, "开始游戏");
            return StepOutcome::Wait;
        }

        // 7) 段位积分页（赛后「天梯积分」页）→ 网页层，按键盘 C
        //
        // 这一页是国服的「网页层」UI：右下按钮印的是「**C 下一步**」，不是手柄 A、
        // 也不是 RT。实机 2026-11-07 同一帧 A 连按 5 次、B 连按 6 次画面一动不动
        // （正式版 `PeakLadderScenario.cs:286` 的注释就是这么记的）。
        //
        // 判据照正式版 `PeakLadderBrain.Classify`：
        //   `天梯积分` && !`前往比赛` && !`比赛记录` && !`本周可参赛场次`
        //   && (`下一步` || `升级` || 底部确认按钮)
        // 后面三个否定词是把「教练主页」排除掉 —— 主页上也写着「天梯积分」，
        // 但那里该点的是「前往比赛」。
        let looks_rank_progress = ctx.ocr.contains("天梯积分")
            && !ctx.ocr.contains("前往比赛")
            && !ctx.ocr.contains("比赛记录")
            && !ctx.ocr.contains("本周可参赛场次")
            && (ctx.ocr.contains("下一步") || ctx.ocr.contains("升级"));
        if looks_rank_progress {
            self.phase = LadderPhase::RankProgress;
            return crate::cn_advance::advance_web_layer(
                ctx,
                "段位积分页",
                Some(crate::cn_advance::RANK_NEXT_FALLBACK),
                &["下一步"],
                crate::cn_advance::VK_C,
                &mut self.effects,
            );
        }

        // 认不出的画面：只有**画面上真的印着推进/进入词**时才交给国服键序阶梯，
        // 否则一律 Wait —— 绝不盲点。
        //
        // 为什么不能无条件走阶梯：阶梯第一轮发的是 RT，在完全认不出的画面上（桌面
        // 壁纸、别的游戏的菜单）盲发 RT 一样是乱按。正式版 `PlScreen.None` 分支也是
        // `return null` 交给共用决策，而不是自己按。
        //
        // 为什么走 `cn_advance` 而不是通用 `advance`：国服底栏印的是 RT，通用阶梯
        // 第一轮就按 A，而 A 在国服的网页层页面上完全无效（实机 2026-11-07：段位积分页
        // A×5 + B×6 画面一动不动）。`cn_advance` 的阶梯是 ① RT → ② A → ③ 后台鼠标
        // → ⑧ 轮起每 6 轮一次前台真点击。
        if ctx.ocr.contains_any(&crate::cn_advance::ADVANCE_WORDS)
            || ctx.ocr.contains_any(&crate::cn_advance::ENTER_WORDS)
        {
            return crate::cn_advance::advance(ctx, "国服天梯", None, &[], &mut self.effects);
        }
        StepOutcome::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_vision::{OcrResult, OcrWord};

    fn ocr(words: Vec<(&str, f64, f64)>) -> OcrResult {
        OcrResult {
            words: words
                .into_iter()
                .map(|(t, x, y)| OcrWord::new(t, x, y, 0.05, 0.03))
                .collect(),
            width: 1280,
            height: 760,
        }
    }

    fn ctx_with<'a>(
        screen: Screen,
        ocr: &'a OcrResult,
        cfg: crate::ModuleConfig,
    ) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak: 0,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        }
    }

    fn cfg() -> crate::ModuleConfig {
        crate::ModuleConfig {
            stop_after_matches: 0,
            stop_after_key_matches: 0,
            stop_at_division: 0,
            difficulty: String::new(),
            event_level: String::new(),
            auto_swap_every_matches: 0,
            after_complete_module: String::new(),
            ..Default::default()
        }
    }

    fn clicks(m: &mut CnLadder) -> Vec<(f64, f64)> {
        m.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                SideEffect::Click { x, y, .. } => Some((x, y)),
                _ => None,
            })
            .collect()
    }

    /// 只取「强制前台真点击」的那些落点。
    fn foreground_clicks(m: &mut CnLadder) -> Vec<(f64, f64)> {
        m.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                SideEffect::Click {
                    x,
                    y,
                    foreground: true,
                    ..
                } => Some((x, y)),
                _ => None,
            })
            .collect()
    }

    fn ctx_streak<'a>(
        screen: Screen,
        ocr: &'a OcrResult,
        cfg: crate::ModuleConfig,
        streak: u32,
    ) -> ModuleContext<'a> {
        ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen,
            ocr,
            streak,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            dets: &[], config: cfg,
        }
    }

    #[test]
    fn id_is_cndaily() {
        assert_eq!(CnLadder::new().id(), ids::CN_DAILY);
    }

    #[test]
    fn boot_page_uses_pad_first_then_background_click_fallback() {
        let o = ocr(vec![("开始游戏", 0.517, 0.808), ("菜单", 0.889, 0.109)]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), 1)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        assert!(clicks(&mut m).is_empty());
        assert_eq!(
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), 2)),
            StepOutcome::Act(ActionKind::Start)
        );
        assert!(clicks(&mut m).is_empty());
        let step = m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert!(matches!(step, StepOutcome::Wait));
        assert_eq!(clicks(&mut m), vec![(0.517, 0.808)]);
        assert!(foreground_clicks(&mut m).is_empty());
    }

    #[test]
    fn home_with_visible_ladder_tile_clicks_card_directly_without_blind_pad_confirm() {
        // 主界面「比赛」页签已看到「天梯巅峰赛」卡片（含新版 y=0.70 与我的联赛并排）→
        // 直接后台点击天梯卡片，绝不盲按手柄 Confirm 导致误入我的联赛。
        let o = ocr(vec![
            ("推荐", 0.25, 0.08),
            ("比赛", 0.38, 0.08),
            ("俱乐部", 0.50, 0.08),
            ("签约", 0.62, 0.08),
            ("商店", 0.74, 0.08),
            ("比赛活动", 0.14, 0.70),
            ("天梯巅峰赛", 0.44, 0.70),
            ("我的联赛", 0.74, 0.41),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::MatchHub, &o, cfg(), 1)),
            StepOutcome::Wait
        );
        let cs = clicks(&mut m);
        assert_eq!(cs.len(), 1);
        assert!((cs[0].0 - 0.44).abs() < 1e-6);
        assert!(cs[0].1 < 0.70 && cs[0].1 >= 0.45);
        assert!(foreground_clicks(&mut m).is_empty());

        // 若不在「比赛」页签（无天梯卡片）且无顶栏「比赛」词 → 走无 Confirm 的切页序列
        let other_tab = ocr(vec![
            ("推荐", 0.25, 0.08),
            ("签约", 0.62, 0.08),
            ("商店", 0.74, 0.08),
        ]);
        let mut m2 = CnLadder::new();
        let mut seq = Vec::new();
        for s in 1..=HOME_TAB_MATCH_NAV.len() as u32 {
            if let StepOutcome::Act(a) = m2.step(&ctx_streak(Screen::MainMenu, &other_tab, cfg(), s))
            {
                seq.push(a);
            }
        }
        assert_eq!(seq, HOME_TAB_MATCH_NAV.to_vec());
        assert!(!seq.contains(&ActionKind::Confirm), "切页序列绝不能盲按 Confirm");
    }

    #[test]
    fn mode_select_uses_pad_first_then_background_click_coach_card() {
        // 选择页四卡：优先手柄导航（右 → 下 → A），兜底后台点击「天梯巅峰赛-教练」
        let o = ocr(vec![
            ("天梯赛-手动", 0.118, 0.321),
            ("天梯巅峰赛-手动", 0.119, 0.605),
            ("天梯赛-教练", 0.550, 0.321),
            ("天梯巅峰赛-教练", 0.549, 0.605),
        ]);
        let mut m = CnLadder::new();
        let mut seq = Vec::new();
        for s in 1..=MODE_SELECT_NAV.len() as u32 {
            if let StepOutcome::Act(a) = m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), s)) {
                seq.push(a);
            }
        }
        assert_eq!(seq, MODE_SELECT_NAV.to_vec());

        let mut m2 = CnLadder::new();
        m2.step(&ctx_streak(Screen::MainMenu, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert_eq!(clicks(&mut m2), vec![(0.549, 0.605)]);
        assert!(foreground_clicks(&mut m2).is_empty());
    }

    #[test]
    fn first_entry_clicks_home_once_then_single_match_without_pad_confirmation() {
        let home = ocr(vec![
            ("教练天梯巅峰赛", 0.210, 0.075),
            ("前往比赛", 0.129, 0.228),
            ("本周可参赛场次：20", 0.162, 0.265),
        ]);
        let dialog = ocr(vec![
            ("前往比赛", 0.129, 0.228),
            ("本周可参赛场次：0", 0.151, 0.265),
            ("请选择参赛模式", 0.500, 0.281),
            ("当前剩余参赛场次：20", 0.500, 0.412),
            ("单场比赛", 0.500, 0.515),
            ("连续比赛", 0.500, 0.614),
            ("取消", 0.500, 0.715),
        ]);
        assert_eq!(parse_playable_count(&dialog), Some(20));
        let mut m = CnLadder::new();
        for (i, o) in [&home, &home, &dialog, &dialog, &dialog, &home].into_iter().enumerate() {
            let screen = if is_mode_dialog(o) { Screen::HasConfirm } else { Screen::MainMenu };
            assert_eq!(m.step(&ctx_with(screen, o, cfg())), StepOutcome::Wait);
            let expected = match i {
                0 => vec![(0.129, 0.228)],
                3 => vec![(0.500, 0.515)],
                _ => vec![],
            };
            assert_eq!(clicks(&mut m), expected);
        }
    }

    #[test]
    fn mode_dialog_rechecks_zero_and_never_clicks_cancel_or_background() {
        let mut m = CnLadder::new();
        let mut dialog = ocr(vec![
            ("请选择参赛模式", 0.5, 0.28),
            ("本周可参赛场次：0", 0.16, 0.26),
            ("前往比赛", 0.13, 0.23),
            ("连续比赛", 0.5, 0.61),
            ("取消", 0.5, 0.71),
        ]);
        assert_eq!(parse_playable_count(&dialog), None);
        assert_eq!(m.step(&ctx_with(Screen::HasConfirm, &dialog, cfg())), StepOutcome::Wait);
        assert!(clicks(&mut m).is_empty());
        dialog.words.push(OcrWord::new("单场比赛", 0.5, 0.51, 0.06, 0.03));
        dialog.words.push(OcrWord::new("当前剩余参赛场次：0", 0.5, 0.41, 0.14, 0.03));
        assert_eq!(m.step(&ctx_with(Screen::HasConfirm, &dialog, cfg())), StepOutcome::Wait);
        assert!(clicks(&mut m).is_empty());
        dialog.words.last_mut().unwrap().text = "当前剩余参赛场次：20".into();
        assert_eq!(m.step(&ctx_with(Screen::HasConfirm, &dialog, cfg())), StepOutcome::Wait);
        assert_eq!(clicks(&mut m), vec![(0.5, 0.51)]);
    }

    #[test]
    fn modal_count_rejects_scores_and_decimals() {
        for (value, expected) in [("20", Some(20)), ("0", Some(0)), ("0.00", None), ("2-0", None)] {
            let o = ocr(vec![
                ("2-0", 0.10, 0.52),
                ("当前剩余参赛场次：", 0.45, 0.52),
                (value, 0.54, 0.52),
                ("场均失球：0.00", 0.79, 0.52),
            ]);
            assert_eq!(parse_playable_count(&o), expected, "{value}");
        }
    }

    #[test]
    fn numeric_fields_do_not_consume_other_columns() {
        let mut o = ocr(vec![
            ("本周可参赛场次：", 0.15, 0.265),
            ("20", 0.215, 0.266),
            ("球员评分：0", 0.80, 0.266),
            ("全服排名", 0.167, 0.742),
            ("天梯积分：", 0.47, 0.741),
            ("２６４４", 0.54, 0.741),
            ("巅峰联赛2700分段位奖励", 0.736, 0.747),
            ("还差56分", 0.925, 0.749),
        ]);
        assert_eq!(parse_playable_count(&o), Some(20));
        assert_eq!(parse_ladder_points(&o), Some(2644));
        assert_eq!(parse_global_rank(&o), None);
        o.words.retain(|w| !matches!(w.text.as_str(), "20" | "２６４４"));
        assert_eq!(parse_playable_count(&o), None);
        assert_eq!(parse_ladder_points(&o), None);
    }

    #[test]
    fn count_dialog_uses_pad_first_then_background_click_next_step() {
        let o = ocr(vec![
            ("连续比赛", 0.500, 0.300),
            ("请选择连续自动比赛的场次", 0.500, 0.400),
            ("连续比赛场次", 0.400, 0.500),
            ("下一步", 0.500, 0.570),
            ("返回", 0.500, 0.658),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), 1)),
            StepOutcome::Act(ActionKind::Next)
        );
        assert_eq!(
            m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), 2)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert_eq!(clicks(&mut m), vec![(0.500, 0.570)]);
    }

    #[test]
    fn loading_page_never_clicks_even_with_stale_words() {
        // 真实场景：点「下一步」后画面全黑，OCR 复用上一帧的词。
        // 此时若继续点，45 秒加载期会攒下 30 个点击，进比赛后全砸出去。
        let o = ocr(vec![
            ("请选择连续自动比赛的场次", 0.500, 0.400),
            ("下一步", 0.500, 0.570),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::Loading, &o, cfg()));
        assert!(matches!(step, StepOutcome::Wait));
        assert!(clicks(&mut m).is_empty(), "加载页不许点");
    }

    #[test]
    fn unknown_page_never_clicks() {
        // 认不出的画面：一个点击都不许发（这是「绝不盲点」的护栏）
        let o = ocr(vec![("排名", 0.087, 0.649), ("大师联赛", 0.444, 0.636)]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert!(matches!(step, StepOutcome::Wait));
        assert!(clicks(&mut m).is_empty());
    }

    #[test]
    fn continuous_done_dialog_clicks_confirm_not_go_match() {
        // 2026-12-02 实机：连打 5 场后弹「连续比赛已完成」。
        // 优先手柄 A/RT，兜底点弹窗上的「确认」(y=0.691) 而不是背后的「前往比赛」。
        let o = ocr(vec![
            ("前往比赛", 0.093, 0.204),
            ("连续比赛已完成", 0.391, 0.442),
            ("已完成5场连续比赛", 0.423, 0.550),
            ("本次段位分+11", 0.440, 0.590),
            ("确认", 0.481, 0.691),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), 1)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        let step = m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert!(matches!(step, StepOutcome::Wait));
        assert_eq!(clicks(&mut m), vec![(0.481, 0.691)]);
    }

    #[test]
    fn continuous_done_without_confirm_word_uses_fallback() {
        // 小字漏读时的兜底：手柄未推进时点固定坐标。
        let o = ocr(vec![
            ("前往比赛", 0.093, 0.204),
            ("连续比赛已完成", 0.391, 0.442),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_streak(Screen::HasConfirm, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert_eq!(clicks(&mut m), vec![(0.481, 0.691)]);
    }

    #[test]
    fn ladder_home_still_clicks_go_match_without_done_dialog() {
        // 反向保护：没有结算弹窗时，「前往比赛」兜底坐标仍准确命中。
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
            ("本周可参赛场次:40", 0.106, 0.285),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert_eq!(clicks(&mut m), vec![(0.105, 0.247)]);
    }

    #[test]
    fn abandoned_match_dialog_clicked_before_start_button() {
        // 上一次挂机被强制结束时游戏会弹「上一场比赛被放弃」。
        // 这张图上「开始游戏」也在（y=0.808），必须优先处理「确定」（先手柄、再后台兜底点击）。
        let o = ocr(vec![
            ("上一场比赛被放弃", 0.388, 0.390),
            ("无法返回比赛。你败北了。", 0.423, 0.493),
            ("确定", 0.482, 0.589),
            ("开始游戏", 0.517, 0.808),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), 1)),
            StepOutcome::Act(ActionKind::Confirm)
        );
        let step = m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), MOUSE_FALLBACK_ATTEMPT));
        assert!(matches!(step, StepOutcome::Wait));
        assert_eq!(clicks(&mut m), vec![(0.482, 0.589)]);
    }

    #[test]
    fn poster_page_presses_b_instead_of_clicking() {
        // 联赛 MVP 全屏海报页：右上角「B 关闭」。实测鼠标点 (0.881,0.117) 27 次
        // 毫无反应，发手柄 B 一次退出 —— 所以这里必须返回 Act(Back) 而不是点击。
        // 也不能落到 advance()：ADVANCE_WORDS 里的「关闭」会返回 Act(Confirm)（按 A），
        // A 在这页无效，最后「页面超时：比赛菜单」把会话停掉。
        let o = ocr(vec![
            ("实况足球", 0.060, 0.097),
            ("超级联赛", 0.192, 0.096),
            ("26-27战队超级联赛夏季赛（S12）", 0.017, 0.541),
            ("生涯MVP", 0.019, 0.796),
            ("关闭", 0.881, 0.117),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert!(
            matches!(step, StepOutcome::Act(ActionKind::Back)),
            "海报页应发手柄 B（Act(Back)）"
        );
        assert!(clicks(&mut m).is_empty(), "海报页不该发鼠标点击");
    }

    #[test]
    fn poster_without_close_word_also_presses_b() {
        // 小字漏读：「关闭」没读出来，但「MVP」「超级联赛」在 —— 仍必须退出这一页。
        let o = ocr(vec![
            ("实况足球", 0.060, 0.097),
            ("超级联赛", 0.192, 0.096),
            ("老男孩电竞0BG粉粉1T", 0.065, 0.592),
            ("生涯MVP", 0.019, 0.796),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert!(matches!(step, StepOutcome::Act(ActionKind::Back)));
        assert!(clicks(&mut m).is_empty());
    }

    #[test]
    fn close_word_in_body_is_not_treated_as_poster_exit() {
        // 「关闭」只认右上角。正文里出现（比如说明文字里的「关闭」）不能当海报页。
        let o = ocr(vec![
            ("控制中心", 0.300, 0.550),
            ("关闭自动比赛", 0.300, 0.700),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert!(clicks(&mut m).is_empty());
        assert!(!matches!(step, StepOutcome::Act(ActionKind::Back)));
    }

    #[test]
    fn home_page_with_league_word_is_not_poster() {
        // 主界面顶部也有「超级联赛」入口时，不能把它当海报页按 B，而应直接点击「天梯巅峰赛」卡片。
        let o = ocr(vec![
            ("超级联赛", 0.150, 0.100),
            ("天梯巅峰赛", 0.115, 0.809),
            ("活动中心", 0.300, 0.791),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(step, StepOutcome::Wait);
        assert_eq!(clicks(&mut m).len(), 1);
    }

    #[test]
    fn in_match_uses_pad_not_click() {
        let o = ocr(vec![("跳过比赛", 0.900, 0.500)]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::InMatch, &o, cfg()));
        assert!(matches!(step, StepOutcome::Act(ActionKind::Start)));
        assert!(clicks(&mut m).is_empty());
        assert!(m.in_match());
    }

    #[test]
    fn zero_playable_count_stops_session_cleanly() {
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
            ("本周可参赛场次: 0", 0.106, 0.285),
        ]);
        assert_eq!(parse_playable_count(&o), Some(0));
        let mut m = CnLadder::new();
        assert_eq!(m.step(&ctx_with(Screen::MainMenu, &o, cfg())), StepOutcome::Wait);
        assert!(m.effects.contains(&SideEffect::RefreshNavigation));
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        match step {
            StepOutcome::Done(msg) => assert!(msg.contains("已用尽")),
            other => panic!("剩余场次 0 应自动停止，实际: {other:?}"),
        }
        assert!(clicks(&mut m).is_empty(), "剩余场次为 0 时不许再点前往比赛");
    }

    #[test]
    fn cn_match_pause_handles_confirm_skip_and_victory() {
        let mut m = CnLadder::new();
        let o_skip = ocr(vec![("确认跳过", 0.5, 0.52), ("关闭", 0.5, 0.62)]);
        assert_eq!(
            m.step(&ctx_with(Screen::CnMatchPause, &o_skip, cfg())),
            StepOutcome::Act(ActionKind::UpConfirm)
        );
        let o_win = ocr(vec![("对局获胜", 0.5, 0.50)]);
        assert_eq!(
            m.step(&ctx_with(Screen::CnMatchPause, &o_win, cfg())),
            StepOutcome::Act(ActionKind::Confirm)
        );
    }

    #[test]
    fn result_page_advances_with_pad() {
        let o = ocr(vec![("比赛结束", 0.500, 0.300)]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::FullTime, &o, cfg()));
        assert!(matches!(step, StepOutcome::Act(ActionKind::AdvanceResult)));
        assert!(clicks(&mut m).is_empty());
    }

    #[test]
    fn boot_clicks_are_capped() {
        let o = ocr(vec![("开始游戏", 0.517, 0.808)]);
        let mut m = CnLadder::new();
        let mut last = StepOutcome::Wait;
        for _ in 0..12 {
            last = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        }
        assert!(matches!(last, StepOutcome::Error(_)));
    }

    #[test]
    fn fallback_clicks_never_steal_foreground() {
        // 无论卡住多少轮，鼠标兜底点击一律走后台消息，绝不抢前台鼠标。
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
        ]);
        let mut m = CnLadder::new();
        let mut bg_clicks = 0;
        for streak in 1..=30 {
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), streak));
            let effects = m.take_effects();
            for e in effects {
                if let SideEffect::Click { foreground, .. } = e {
                    assert!(!foreground, "第 {streak} 轮不应发出前台点击");
                    bg_clicks += 1;
                }
            }
        }
        assert!(bg_clicks > 0, "第 3 轮起应触发后台鼠标兜底点击");
    }

    #[test]
    fn stuck_click_point_gets_nudged_within_the_widget() {
        // 同一点连续点不动就换邻近落点，但位移必须很小（不能跳到旁边按钮上）。
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
        ]);
        let mut m = CnLadder::new();
        let mut points = std::collections::BTreeSet::new();
        for streak in NUDGE_FROM_ATTEMPT..(NUDGE_FROM_ATTEMPT + 6) {
            m.cooldown = 0; // 独立检查每一档偏移。
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), streak));
            for (x, y) in clicks(&mut m) {
                assert!((x - 0.105).abs() <= 0.02, "x 偏移过大：{x}");
                assert!((y - 0.247).abs() <= 0.03, "y 偏移过大：{y}");
                points.insert((format!("{x:.3}"), format!("{y:.3}")));
            }
        }
        assert!(points.len() >= 3, "六档轮转至少应出现 3 个不同落点");
    }

    #[test]
    fn match_summary_uses_the_web_layer_ladder_not_plain_a() {
        // 赛后小结是网页层：手柄 A 在这页上连按 42 次画面不动
        // （正式版 `PeakLadderScenario.cs:403` 的实机记录）。
        // 必须走国服键序阶梯：第 1 轮 RT，不给 `AdvanceResult`（那是 A）。
        let o = ocr(vec![
            ("本次段位分", 0.300, 0.400),
            ("最佳球员", 0.300, 0.620),
            ("确认", 0.500, 0.860),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_streak(Screen::FullTime, &o, cfg(), 1));
        assert_eq!(
            step,
            StepOutcome::Act(ActionKind::Next),
            "赛后小结第 1 轮该发 RT（Next），实际 {step:?}"
        );
        assert!(clicks(&mut m).is_empty(), "第 1 轮不该点鼠标");
    }

    #[test]
    fn plain_result_page_still_advances_with_a() {
        // 反例：真正的原生结算页（没有段位分/最佳球员字样）还是走连按 A，
        // 别把整页 Prozess 都拖进网页层阶梯（那会多等好几轮）。
        let o = ocr(vec![("比赛结束", 0.500, 0.400), ("获得 100 GP", 0.500, 0.600)]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_streak(Screen::FullTime, &o, cfg(), 1));
        assert_eq!(step, StepOutcome::Act(ActionKind::AdvanceResult));
    }

    #[test]
    fn zero_left_in_mode_dialog_cancels_first_then_outputs_stats_and_rank() {
        let mut m = CnLadder::new();
        // 模拟打完 3 场：2 胜 1 负
        let win_ocr = ocr(vec![("对局获胜", 0.500, 0.450)]);
        let loss_ocr = ocr(vec![("比赛失败", 0.500, 0.450)]);
        let empty = ocr(vec![]);
        for res in [&win_ocr, &win_ocr, &loss_ocr] {
            let _ = m.step(&ctx_with(Screen::InMatch, &empty, cfg()));
            let _ = m.step(&ctx_with(Screen::FullTime, res, cfg()));
            let _ = m.take_effects();
        }

        // 在「请选择参赛模式」弹窗看到剩余场次 0 → 先按 B 取消弹窗
        let dialog_zero = ocr(vec![
            ("请选择参赛模式", 0.500, 0.300),
            ("当前剩余参赛场次: 0", 0.500, 0.410),
            ("单场比赛", 0.500, 0.510),
            ("连续比赛", 0.500, 0.610),
            ("取消", 0.500, 0.715),
        ]);
        assert_eq!(m.step(&ctx_with(Screen::HasConfirm, &dialog_zero, cfg())), StepOutcome::Wait);
        let step1 = m.step(&ctx_with(Screen::HasConfirm, &dialog_zero, cfg()));
        assert_eq!(step1, StepOutcome::Act(ActionKind::Back));

        // 弹窗关闭后露出教练主页左下角全服排名 + 段位 + 积分 → 自动停止并输出完整战绩
        let home_zero = ocr(vec![
            ("教练天梯巅峰赛", 0.200, 0.100),
            ("本周可参赛场次: 0", 0.160, 0.270),
            ("全服排名", 0.170, 0.740),
            ("第45名", 0.170, 0.790),
            ("宗师联赛", 0.500, 0.680),
            ("天梯积分: 2500", 0.500, 0.750),
        ]);
        let mut c = cfg();
        c.stop_after_matches = 0;
        let mut ctx = ctx_with(Screen::MainMenu, &home_zero, c);
        ctx.matches_done = 3;
        let step2 = m.step(&ctx);
        match step2 {
            StepOutcome::Done(summary) => {
                assert!(summary.contains("总场数：3 场"), "{summary}");
                assert!(summary.contains("胜场：2 场"), "{summary}");
                assert!(summary.contains("66.7%"), "{summary}");
                assert!(summary.contains("全服排名：第45名"), "{summary}");
                assert!(summary.contains("当前段位：宗师联赛"), "{summary}");
                assert!(summary.contains("天梯积分：2500"), "{summary}");
            }
            other => panic!("应输出战绩并停止，实际：{other:?}"),
        }
    }

    #[test]
    fn foreign_modes_with_go_match_are_rejected_and_backed_out_immediately() {
        // 1) 误入「我的联赛主页」（含「前往比赛 + 赛程表/兑换积分」）→ 必须按 B 退出，绝不按 A/RT
        let my_league = ocr(vec![
            ("前往比赛", 0.13, 0.24),
            ("赛程表", 0.30, 0.24),
            ("兑换积分", 0.50, 0.24),
            ("赛季纪录", 0.70, 0.24),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::LeaguePage, &my_league, cfg(), 1)),
            StepOutcome::Act(ActionKind::Back)
        );

        // 2) 误入「难度选择页」（Screen::DifficultyPage + 前往比赛）→ 必须按 B 退出
        let diff_page = ocr(vec![
            ("选择赛事等级", 0.50, 0.10),
            ("传奇", 0.20, 0.40),
            ("前往比赛", 0.85, 0.92),
        ]);
        let mut m2 = CnLadder::new();
        assert_eq!(
            m2.step(&ctx_streak(Screen::DifficultyPage, &diff_page, cfg(), 1)),
            StepOutcome::Act(ActionKind::Back)
        );

        // 3) 误入「周活动主页」（含前往比赛 + 活动设置）→ 必须按 B 退出
        let weekly = ocr(vec![
            ("前往比赛", 0.15, 0.24),
            ("活动设置", 0.15, 0.40),
        ]);
        let mut m3 = CnLadder::new();
        assert_eq!(
            m3.step(&ctx_streak(Screen::CnWeeklyPage, &weekly, cfg(), 1)),
            StepOutcome::Act(ActionKind::Back)
        );

        // 4) 仅有孤立「前往比赛」而无任何天梯正特征 → 只能 Wait，禁止盲按 A/RT 开赛
        let bare = ocr(vec![("前往比赛", 0.13, 0.24)]);
        let mut m4 = CnLadder::new();
        assert_eq!(
            m4.step(&ctx_streak(Screen::LeaguePage, &bare, cfg(), 1)),
            StepOutcome::Wait
        );

        // 5) 连续误入超过 6 次仍未退回 → 返回 Error 停止挂机防止死循环打错模式
        let mut m5 = CnLadder::new();
        for _ in 0..6 {
            assert_eq!(
                m5.step(&ctx_streak(Screen::LeaguePage, &my_league, cfg(), 1)),
                StepOutcome::Act(ActionKind::Back)
            );
        }
        assert!(matches!(
            m5.step(&ctx_streak(Screen::LeaguePage, &my_league, cfg(), 1)),
            StepOutcome::Error(_)
        ));
    }

    #[test]
    fn match_start_page_advances_immediately_without_ladder_home_evidence() {
        // 赛前球场「比赛起始页」右下角印「RT 前往比赛 >」，画面没有「天梯」字样，
        // 必须直接发 RT 开球，绝不能被教练主页正特征守卫拦住。
        let start_page = ocr(vec![
            ("巴黎圣日耳曼", 0.35, 0.20),
            ("球队阵容", 0.50, 0.93),
            ("前往比赛", 0.88, 0.93),
        ]);
        let mut m = CnLadder::new();
        assert_eq!(
            m.step(&ctx_streak(Screen::MatchStartPage, &start_page, cfg(), 1)),
            StepOutcome::Act(ActionKind::Next)
        );
    }
}
