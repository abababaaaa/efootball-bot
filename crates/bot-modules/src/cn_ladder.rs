//! 国服「天梯巅峰赛（教练模式）」点击状态机。
//!
//! ## 为什么这个模块用鼠标而不是手柄
//!
//! 国服（网易「实况足球在线」）的前端是**手游移植的触屏 UI**：启动页的
//! 「开始游戏」、主界面底部五张大卡、赛前的「前往比赛」，**手柄 A 完全无效**
//! （实测：发 A 前后截图 sha256 逐字节一致）。整条进赛链路只有真鼠标点击能推进。
//!
//! 所以本模块不返回 `Act(Confirm)`，而是 push [`SideEffect::Click`] —— 由引擎
//! 调 `EngineIo::click_norm` 走后台 `PostMessage`（不动全局光标、不抢前台焦点）。
//! 只有**比赛内**（跳过横幅）和**结算页**才回到手柄动作，因为那两处游戏确实收手柄。
//!
//! ## 实测页面链路（2026-12-01，逐页 OCR + 点击验证）
//!
//! ```text
//!   启动页        「开始游戏」                    (0.517, 0.808)
//!   主界面        底部五卡「天梯巅峰赛」           (0.122, 0.790)
//!   天梯选择页    四卡 2×2「天梯巅峰赛-教练」      (0.549, 0.605)
//!   教练主页      「前往比赛」                    (0.105, 0.247)
//!   模式弹窗      「连续比赛」                    (0.500, 0.630)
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

use bot_core::catalog::ids;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::SideEffect;
use bot_vision::OcrResult;

use crate::{check_stop, ModuleContext, Scenario, StepOutcome};

/// 点击的按住时长（毫秒）。
///
/// 70ms 是正式版 `BackgroundMouse.ClickNormalizedAsync` 的默认值 —— 后台
/// `PostMessage` 走消息队列，前端按序号处理，70ms 足够。只有升级到前台真鼠标时
/// 才需要更长（前端要等一帧 + UE 输入采样窗口），那个由 IO 层按模式决定。
const CLICK_HOLD_MS: u32 = 70;

/// 同一页面上第几轮起把点击升级成「前台真鼠标」。
///
/// 照正式版 `CnAdvance.ForegroundClickFromAttempt = 8` 定的：后台消息在绝大多数页面
/// 都能推进，只有极少数（启动页的「开始游戏」实测后台点 10 次毫无反应）后台打不动。
/// 耐心等 8 轮再升级，避免每次点击都抢用户的光标与前台。
const FOREGROUND_FROM_ATTEMPT: u32 = 8;
/// 升级之后每隔几轮再做一次前台点击（其余轮仍走后台）。
///
/// 与正式版 `ForegroundClickEvery = 6` 一致：前台点击会短暂把游戏窗口拉到最前，
/// 每轮都做等于持续抢屏；隔几轮做一次既能把卡住的页面推过去，又不至于让用户
/// 完全没法用电脑。
const FOREGROUND_EVERY: u32 = 6;

/// 同一页面上第几轮起开始「落点微调」。
///
/// 正式版用的是弹窗六档轮转（`PopupVariantOf`：换按钮、换行、双击、按 RT、按 B）。
/// 这里先只做最安全的一档 —— **同一个点上点 N 次推不动，就证明这个点不是真按钮**，
/// 换几个邻近落点试探。幅度限制在 ±0.012 / ±0.024（1280 宽下约 15~30px），
/// 保证即使判断错了也只是点在同一个控件内部，不会跳到旁边按钮上。
const NUDGE_FROM_ATTEMPT: u32 = 3;

/// 启动页「开始游戏」按钮的兜底归一化坐标。
const FALLBACK_START: (f64, f64) = (0.517, 0.808);
/// 主界面底部「天梯巅峰赛」大卡的兜底坐标。
const FALLBACK_LADDER_TILE: (f64, f64) = (0.122, 0.790);
/// 天梯选择页「天梯巅峰赛-教练」卡的兜底坐标。
const FALLBACK_COACH_CARD: (f64, f64) = (0.549, 0.605);
/// 教练主页「前往比赛」的兜底坐标。
const FALLBACK_GO_MATCH: (f64, f64) = (0.105, 0.247);
/// 「请选择参赛模式」弹窗里「连续比赛」的兜底坐标。
const FALLBACK_CONTINUOUS: (f64, f64) = (0.500, 0.630);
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

/// 解析本周可参赛场次（对应正式版 `PeakLadderBrain.ParsePlayableCount`）：
/// 活动主页「本周可参赛场次: 40」行或弹窗「当前剩余参赛场次: 40」行，取该行最后一串数字；
/// 无对应行或无数字时返回 `None`（绝不盲猜）。
pub fn parse_playable_count(ocr: &OcrResult) -> Option<u32> {
    // 先在每个词里找（单行合成词如 `"本周可参赛场次:0"`）
    for line in ocr.lines() {
        if !line.text.contains("本周可参赛场次") && !line.text.contains("当前剩余参赛场次") {
            continue;
        }
        if let Some(n) = last_number_in(&line.text) {
            return Some(n);
        }
    }
    for w in &ocr.words {
        let t = w.norm();
        if !t.contains("本周可参赛场次") && !t.contains("当前剩余参赛场次") {
            continue;
        }
        if let Some(n) = last_number_in(t.norm()) {
            return Some(n);
        }
    }
    None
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
    /// 本拍要交给引擎的副作用。
    effects: Vec<SideEffect>,
    /// 已经点了「开始游戏」几次（防死循环：启动页点不动时给出明确报错）。
    boot_clicks: u32,
    /// 本拍「同一页已经停了几轮」，来自 `ModuleContext::streak`。
    ///
    /// 这是「手段升级」的依据：正式版 `CnAdvance` 用同一个值决定
    /// 「继续后台点 / 换前台真点击 / 换落点」。引擎在画面不变时把 streak 累加、
    /// 一变就重置成 1，所以它天然就是「这个页面卡住多久了」的计时器。
    attempt: u32,
}

impl CnLadder {
    pub fn new() -> Self {
        Self {
            phase: LadderPhase::Boot,
            effects: Vec::new(),
            boot_clicks: 0,
            attempt: 0,
        }
    }

    pub fn phase(&self) -> LadderPhase {
        self.phase
    }

    /// 本拍是否该用前台真鼠标。
    ///
    /// 照正式版 `CnAdvance.UseForegroundClick` 的阶梯：
    /// 卡住 `FOREGROUND_FROM_ATTEMPT` 轮以上才开始升级，之后每 `FOREGROUND_EVERY`
    /// 轮做一次。其余轮仍走后台 —— 后台不动光标，用户能正常用电脑。
    fn use_foreground(&self) -> bool {
        let a = self.attempt;
        a >= FOREGROUND_FROM_ATTEMPT && (a - FOREGROUND_FROM_ATTEMPT) % FOREGROUND_EVERY == 0
    }

    /// 按「第几轮」给落点做小幅位移。
    ///
    /// 同一个坐标点 `NUDGE_FROM_ATTEMPT` 次仍推不动，最可能的原因是那个点压根
    /// 不是按钮（OCR 把正文当按钮、或者按钮在这一版 UI 里挪了位置）。换几个
    /// 邻近落点试探比死磕一个点划算 —— 2026-12-02 那次「连续比赛已完成」点
    /// 45 秒无用，就是因为永远点同一个坐标。
    ///
    /// 位移量刻意压得很小（±0.012 / ±0.024），保证即使判断错了也只是在同一个
    /// 控件内部移动，不会跳到旁边的按钮上去（跳错按钮的后果比点不动严重得多）。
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

    /// 排一次点击：优先点 OCR 读到的那个词，读不到用兜底坐标。
    fn click_word(&mut self, word: Option<&bot_vision::OcrWord>, fallback: (f64, f64), what: &str) {
        let (bx, by) = match word {
            Some(w) => (w.x, w.y),
            None => fallback,
        };
        let (x, y) = self.nudge(bx, by);
        let foreground = self.use_foreground();
        let how = if foreground {
            "前台真点击"
        } else if (x, y) != (bx, by) {
            "后台·换落点"
        } else {
            "后台"
        };
        // 正常推进时一页只有一行（`self.attempt` 为 1，因为画面变了 streak 就重置），
        // 与正式版「手柄 A：右下角下一步：立刻点」同密度。
        // 卡住时 attempt 一直涨，同一条点击每 2 秒一条会把界面刷满 —— 交给
        // `steplog` 节流：前 3 轮可见，之后每 12 轮一条心跳，其余只落盘。
        let text = format!(
            "国服天梯：点「{what}」({x:.3},{y:.3})·第{}轮·{how}",
            self.attempt
        );
        if foreground {
            // 抢前台会短暂切窗口，发生一次就要看见一次。
            crate::steplog::push_with(&mut self.effects, "Warn", text);
        } else {
            crate::steplog::push(&mut self.effects, self.attempt, false, text);
        }
        self.effects.push(SideEffect::Click {
            x,
            y,
            hold_ms: CLICK_HOLD_MS,
            foreground,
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
            .max_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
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
        self.effects.clear();
        self.boot_clicks = 0;
        self.attempt = 0;
    }

    fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    fn step(&mut self, ctx: &ModuleContext<'_>) -> StepOutcome {
        // 先记下「这一页已经停了几轮」。引擎给的 streak 是 1 起，画面一变就重置
        // —— 正好当「本页第几轮」用（正式版 CnAdvance 的 attempt 语义一致）。
        self.attempt = ctx.streak.max(1);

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
            self.effects.clear();
            return StepOutcome::Wait;
        }

        // ---- 比赛内：切回手柄 ----
        //
        // 国服比赛内右上角「跳过比赛」横幅印的是菜单键（Start），必须等绿勾亮起且非进球庆祝
        // （不含「累计进球」）时按 `Start` 唤出跳过确认窗，绝不能按 `Confirm`（A 是传球）。
        if ctx.screen == Screen::InMatch {
            self.phase = LadderPhase::InMatch;
            if crate::can_skip_cn_match(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Start);
            }
            if crate::is_in_match_cutscene_skip(ctx.ocr, ctx.frame) {
                return StepOutcome::Act(ActionKind::Confirm);
            }
            return StepOutcome::Wait;
        }

        // ---- 国服赛中暂停 / 跳过确认 / 「对局获胜」横幅 ----
        if ctx.screen == Screen::CnMatchPause
            || crate::is_cn_skip_confirm_dialog(ctx.ocr)
            || ctx.ocr.contains("对局获胜")
        {
            if crate::is_cn_skip_confirm_dialog(ctx.ocr) {
                return crate::step_cn_skip_confirm_dialog(ctx, &mut self.effects);
            }
            if ctx.ocr.contains("对局获胜") {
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
        // —— 也就是国服键序阶梯（RT → A → 后台鼠标 → 前台真点击）。
        //
        // 判据取正式版 `PeakLadderBrain.Classify`：`本次段位分` 或
        // （`最佳球员` && `连续比赛已完成`）。段位分数字、球员名每场都变，
        // 所以只用这两个固定词组，不碰可变内容。
        let looks_match_summary = ctx.screen == Screen::FullTime
            && (ctx.ocr.contains("本次段位分")
                || (ctx.ocr.contains("最佳球员") && ctx.ocr.contains("连续比赛已完成")));
        if looks_match_summary {
            self.phase = LadderPhase::Result;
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
            self.phase = LadderPhase::Result;
            return StepOutcome::Act(ActionKind::AdvanceResult);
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
            let w = Self::find_in_band(ctx.ocr, "确定", 0.35, 1.0)
                .or_else(|| Self::find_in_band(ctx.ocr, "確定", 0.35, 1.0))
                .or_else(|| Self::find_in_band(ctx.ocr, "确认", 0.35, 1.0));
            self.click_word(w, FALLBACK_ABANDONED_OK, "上一场比赛被放弃·确定");
            return StepOutcome::Wait;
        }

        // ---- 0d) 「连续比赛已完成」结算弹窗 → 点「确认」 ----
        //
        // 2026-12-02 实机（`captures/20261202/020233_dump.png`）：连打 5 场后
        // 游戏弹「连续比赛已完成 / 已完成5场连续比赛 / 本次段位分+11」，
        // 蓝底按钮写的是「**确认**」——不是 `advance()` 认识的「确定」，
        // 也不是「关闭」。而弹窗半透明，背后的「前往比赛」照样读得到，
        // 于是第 3 步抢先命中、对着被遮住的按钮点了 45 秒，
        // 最后「页面超时：弹窗」。5 场已经打完了，就卡在这最后一下。
        //
        // **必须排在「前往比赛」之前**：弹窗盖在教练主页上，两层文字同时在
        // OCR 里，先判弹窗才不会点穿。
        if ctx.ocr.contains("连续比赛已完成")
            || ctx.ocr.contains("連續比賽已完成")
            || ctx.ocr.contains("已完成5场")
            || ctx.ocr.contains("本次段位分")
        {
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

        // 0e) 本周可参赛场次用尽判定（对齐正式版 `PeakLadderScenario`）：
        // 必须在「前往比赛 / 连续比赛 / 下一步」之前拦下，但在「连续比赛已完成」结算窗之后
        // （让最后一轮结算弹窗先关掉再优雅收尾）。
        if parse_playable_count(ctx.ocr) == Some(0) {
            self.phase = LadderPhase::Done;
            self.effects.push(SideEffect::Log {
                level: "Info",
                text: "国服天梯：本周可参赛场次为 0，自动停止挂机".into(),
            });
            return StepOutcome::Done("本周可参赛场次已用尽".into());
        }

        // 1) 模式弹窗：「请选择参赛模式」→ 点「连续比赛」
        //
        // 为什么选连续比赛而不是单场：连续比赛一次能打完「本周可参赛场次」
        // （实测剩余 40 场），单场每场都要回来手动点一次，效率差 5 倍。
        if ctx.ocr.contains("请选择参赛模式") || ctx.ocr.contains("请選擇參賽模式") {
            let w = Self::find_in_band(ctx.ocr, "连续比赛", 0.45, 0.75)
                .or_else(|| Self::find_in_band(ctx.ocr, "連續比賽", 0.45, 0.75));
            self.click_word(w, FALLBACK_CONTINUOUS, "连续比赛");
            return StepOutcome::Wait;
        }

        // 2) 场次弹窗 → 点「下一步」
        //
        // 认页用「请选择连续自动比赛的场次」或「连续比赛场次」——
        // 两者都是这个弹窗独有的文案，主界面和其它页没有。
        if ctx.ocr.contains("请选择连续自动比赛")
            || ctx.ocr.contains("連續比賽場次")
            || ctx.ocr.contains("连续比赛场次")
        {
            let w = Self::find_in_band(ctx.ocr, "下一步", 0.45, 0.75);
            self.click_word(w, FALLBACK_NEXT_STEP, "下一步");
            return StepOutcome::Wait;
        }

        // 3) 教练天梯主页 → 点「前往比赛」
        if ctx.ocr.contains("前往比赛") || ctx.ocr.contains("前往比賽") {
            self.phase = LadderPhase::LadderHome;
            let w = Self::find_in_band(ctx.ocr, "前往比赛", 0.10, 0.45);
            self.click_word(w, FALLBACK_GO_MATCH, "前往比赛");
            return StepOutcome::Wait;
        }

        // 4) 天梯选择页 → 点「天梯巅峰赛-教练」
        //
        // 四张卡：天梯赛-手动 / 天梯巅峰赛-手动 / 天梯赛-教练 / 天梯巅峰赛-教练。
        // 要认的是**同时含「天梯巅峰赛」和「教练」**的那张，y 落在卡片行
        // （实测 0.321 与 0.605 两行，取 0.40~0.90 覆盖下半行）。
        let coach_card = ctx
            .ocr
            .find_all("天梯巅峰赛")
            .into_iter()
            .chain(ctx.ocr.find_all("天梯巅峰賽"))
            .filter(|w| w.y >= 0.40 && w.y <= 0.90 && w.norm().contains("教练"))
            .max_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(w) = coach_card {
            self.phase = LadderPhase::ModeSelect;
            let (x, y) = (w.x, w.y);
            self.click_word(Some(w), (x, y), "天梯巅峰赛-教练");
            return StepOutcome::Wait;
        }

        // 4b) 确认是选择页但没读全卡片文字 → 用兜底坐标点右下那张（教练列下半）
        //
        // 为什么要这一步：选择页的小字在这台机器上会漏读（1280×760 时「天梯
        // 巅峰赛-教练」偶发只读出「教练」）。此时如果落到第 5 步，会把**手动卡**
        // 当主界面卡点掉 —— 那会把玩家送进手动模式，整个挂机就白跑了。
        // 判据用「页面上有『手动』」：这个词只在选择页出现。
        if ctx.ocr.contains("手动") || ctx.ocr.contains("手動") {
            self.phase = LadderPhase::ModeSelect;
            self.click_word(None, FALLBACK_COACH_CARD, "天梯巅峰赛-教练（兜底坐标）");
            return StepOutcome::Wait;
        }

        // 5) 主界面 → 点底部「天梯巅峰赛」大卡
        //
        // 只认 y ≥ 0.72 的那个：教练主页标题「教练天梯巅峰赛」在 y≈0.09，
        // 选择页的卡在 y≈0.605，若放宽到 0.60 会在选择页上误点手动卡。
        if let Some(w) = Self::find_in_band(ctx.ocr, "天梯巅峰赛", 0.72, 1.0)
            .or_else(|| Self::find_in_band(ctx.ocr, "天梯巅峰賽", 0.72, 1.0))
        {
            self.phase = LadderPhase::Home;
            self.click_word(Some(w), FALLBACK_LADDER_TILE, "天梯巅峰赛");
            return StepOutcome::Wait;
        }

        // 5b) 已废弃：这一分支已提到最前面（0c），留注释指向新位置。
        //
        // 原来放在这里时，被第 5 步的「主界面 → 天梯巅峰赛卡」抢先命中：
        // 弹窗盖在主界面上，OCR 两份文字都读得到，y≥0.72 的卡名先被点了。

        // 6) 启动页 → 点「开始游戏」
        //
        // 放在最后判：它是整条链路唯一一个「点错也没关系」的按钮，
        // 但连续点不动就说明游戏没响应，必须报错而不是无限等。
        if let Some(w) = Self::find_in_band(ctx.ocr, "开始游戏", 0.55, 1.0)
            .or_else(|| Self::find_in_band(ctx.ocr, "開始遊戲", 0.55, 1.0))
        {
            self.phase = LadderPhase::Boot;
            self.boot_clicks = self.boot_clicks.saturating_add(1);
            if self.boot_clicks > 10 {
                return StepOutcome::Error(
                    "启动页「开始游戏」点了 10 次仍未进入（游戏可能卡在登录/更新）".into(),
                );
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
            screen,
            ocr,
            streak: 0,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            config: cfg,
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
            screen,
            ocr,
            streak,
            matches_done: 0,
            key_matches: 0,
            frame: None,
            config: cfg,
        }
    }

    #[test]
    fn id_is_cndaily() {
        assert_eq!(CnLadder::new().id(), ids::CN_DAILY);
    }

    #[test]
    fn boot_page_clicks_start_button() {
        let o = ocr(vec![("开始游戏", 0.517, 0.808), ("菜单", 0.889, 0.109)]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert!(matches!(step, StepOutcome::Wait));
        assert_eq!(clicks(&mut m), vec![(0.517, 0.808)]);
    }

    #[test]
    fn home_clicked_at_bottom_card_not_header() {
        // 主界面：底部卡 y=0.79，没有教练词
        let o = ocr(vec![
            ("推荐", 0.257, 0.108),
            ("天梯巅峰赛", 0.122, 0.790),
            ("活动中心", 0.300, 0.791),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.122, 0.790)]);
    }

    #[test]
    fn mode_select_prefers_coach_card() {
        // 选择页四卡：要选「天梯巅峰赛-教练」（y=0.605），不是「天梯赛-教练」/ 手动
        let o = ocr(vec![
            ("天梯赛-手动", 0.118, 0.321),
            ("天梯巅峰赛-手动", 0.119, 0.605),
            ("天梯赛-教练", 0.550, 0.321),
            ("天梯巅峰赛-教练", 0.549, 0.605),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.549, 0.605)]);
    }

    #[test]
    fn ladder_home_header_is_not_clicked_as_tile() {
        // 教练主页：标题含「天梯巅峰赛」但在 y=0.093，且有「前往比赛」
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
            ("本周可参赛场次:40", 0.106, 0.285),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.105, 0.247)]);
    }

    #[test]
    fn mode_dialog_clicks_continuous() {
        let o = ocr(vec![
            ("请选择参赛模式", 0.500, 0.400),
            ("单场比赛", 0.500, 0.512),
            ("连续比赛", 0.500, 0.630),
            ("取消", 0.500, 0.727),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::HasConfirm, &o, cfg()));
        let c = clicks(&mut m);
        assert_eq!(c, vec![(0.500, 0.630)]);
    }

    #[test]
    fn count_dialog_clicks_next_step() {
        let o = ocr(vec![
            ("连续比赛", 0.500, 0.300),
            ("请选择连续自动比赛的场次", 0.500, 0.400),
            ("连续比赛场次", 0.400, 0.500),
            ("下一步", 0.500, 0.570),
            ("返回", 0.500, 0.658),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::HasConfirm, &o, cfg()));
        let c = clicks(&mut m);
        assert_eq!(c, vec![(0.500, 0.570)]);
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
        // 弹窗半透明，背后的「前往比赛」(y=0.204) 照样被 OCR 读到；
        // 必须先点弹窗上的「确认」(y=0.691)，否则会对着被遮住的按钮点到超时。
        let o = ocr(vec![
            ("前往比赛", 0.093, 0.204),
            ("连续比赛已完成", 0.391, 0.442),
            ("已完成5场连续比赛", 0.423, 0.550),
            ("本次段位分+11", 0.440, 0.590),
            ("确认", 0.481, 0.691),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::HasConfirm, &o, cfg()));
        assert!(matches!(step, StepOutcome::Wait));
        assert_eq!(clicks(&mut m), vec![(0.481, 0.691)]);
    }

    #[test]
    fn continuous_done_without_confirm_word_uses_fallback() {
        // 小字漏读时的兜底：只要认得出「连续比赛已完成」就点固定坐标。
        let o = ocr(vec![
            ("前往比赛", 0.093, 0.204),
            ("连续比赛已完成", 0.391, 0.442),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::HasConfirm, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.481, 0.691)]);
    }

    #[test]
    fn ladder_home_still_clicks_go_match_without_done_dialog() {
        // 反向保护：没有结算弹窗时，「前往比赛」还是要正常点。
        let o = ocr(vec![
            ("教练天梯巅峰赛", 0.114, 0.093),
            ("前往比赛", 0.105, 0.247),
            ("本周可参赛场次:40", 0.106, 0.285),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.105, 0.247)]);
    }

    #[test]
    fn abandoned_match_dialog_clicked_before_start_button() {
        // 上一次挂机被强制结束时游戏会弹「上一场比赛被放弃」。
        // 这张图上「开始游戏」也在（y=0.808），必须先点「确定」——
        // 否则会一直在被遮住的启动页上点 10 次然后报错退出。
        let o = ocr(vec![
            ("上一场比赛被放弃", 0.388, 0.390),
            ("无法返回比赛。你败北了。", 0.423, 0.493),
            ("确定", 0.482, 0.589),
            ("开始游戏", 0.517, 0.808),
        ]);
        let mut m = CnLadder::new();
        let step = m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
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
        // 主界面顶部也有「超级联赛」入口时，不能把它当海报页按 B。
        let o = ocr(vec![
            ("超级联赛", 0.150, 0.100),
            ("天梯巅峰赛", 0.115, 0.809),
            ("活动中心", 0.300, 0.791),
        ]);
        let mut m = CnLadder::new();
        m.step(&ctx_with(Screen::MainMenu, &o, cfg()));
        assert_eq!(clicks(&mut m), vec![(0.115, 0.809)]);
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
    fn fresh_page_clicks_in_background_mode() {
        // 新页面第一轮必须走后台消息：不动光标、不抢前台，停靠到屏幕外也能点。
        let o = ocr(vec![("前往比赛", 0.105, 0.247)]);
        let mut m = CnLadder::new();
        m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), 1));
        assert_eq!(clicks(&mut m), vec![(0.105, 0.247)]);
        assert!(foreground_clicks(&mut m).is_empty());
    }

    #[test]
    fn stuck_page_escalates_to_foreground_click() {
        // 卡满 FOREGROUND_FROM_ATTEMPT 轮后必须升级成前台真点击 ——
        // 后台消息在个别页面确实打不动（启动页实测点 10 次没反应）。
        let o = ocr(vec![("前往比赛", 0.105, 0.247)]);
        let mut m = CnLadder::new();
        m.step(&ctx_streak(
            Screen::MainMenu,
            &o,
            cfg(),
            FOREGROUND_FROM_ATTEMPT,
        ));
        assert_eq!(foreground_clicks(&mut m).len(), 1);
    }

    #[test]
    fn foreground_click_is_periodic_not_every_round() {
        // 升级之后不能每轮都抢前台，否则用户没法用电脑。
        let o = ocr(vec![("前往比赛", 0.105, 0.247)]);
        let mut m = CnLadder::new();
        let mut fg = 0;
        for streak in FOREGROUND_FROM_ATTEMPT..(FOREGROUND_FROM_ATTEMPT + FOREGROUND_EVERY) {
            m.step(&ctx_streak(Screen::MainMenu, &o, cfg(), streak));
            fg += foreground_clicks(&mut m).len();
        }
        assert_eq!(fg, 1, "一个周期内只能有一次前台点击");
    }

    #[test]
    fn stuck_click_point_gets_nudged_within_the_widget() {
        // 同一点连续点不动就换邻近落点，但位移必须很小（不能跳到旁边按钮上）。
        let o = ocr(vec![("前往比赛", 0.105, 0.247)]);
        let mut m = CnLadder::new();
        let mut points = std::collections::BTreeSet::new();
        for streak in NUDGE_FROM_ATTEMPT..(NUDGE_FROM_ATTEMPT + 6) {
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
}
