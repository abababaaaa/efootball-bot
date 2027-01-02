//! bot-engine —— 挂机会话引擎（Rust 重写）。
//!
//! 设计要点：**IO 全部走 trait**，引擎本体是纯编排。
//! 这样单测可以用假 IO 跑完整状态机，实机再注入真抓帧/推理/手柄。
//!
//! ```text
//!   Observe → Classify → Decide → PadCommand → Execute
//!      ↑                                          │
//!      └──────────── loop (按 OcrIntervalMs 节流) ─┘
//! ```
//!
//! 与正式版的对应关系：
//! - `BotEngine.ObserveAsync`      → [`EngineIo::observe`]
//! - `MatchBrain.Classify/Decide`  → [`crate::decide`]
//! - `MatchPlay`                   → [`crate::Session`] 的场次记账
//! - `IPad` 三后端                 → [`EngineIo::tap`]

pub mod classify;
pub mod decide;
pub mod flow;
pub mod liveness;
pub mod navigation;
pub mod perf;
pub mod reconnect;
pub mod session;
pub mod tracker;
pub mod trace;
mod recovery;
mod history;
pub mod feedback;
pub mod ui_fusion;
pub mod replay_seq;
pub mod ledger;
use feedback::{Feedback, Input, Verdict};

pub use classify::{
    classify, Classified, ClassifyContext, DetCounts, ProbeInput, Thresholds as ClassifyThresholds,
};
pub use decide::{ActionKind, Decision, PopupAction, PopupProbe, QuickHint, Screen};
pub use flow::{plan as plan_flow, FlowLocator, FlowPlan, FlowUpdate};
pub use liveness::{LivenessVerdict, LivenessWatch};
pub use perf::{IoTiming, PerfTrace};
pub use reconnect::{ReconnectAction, ReconnectProbe, ReconnectVerdict, ReconnectWatch};
pub use session::{EngineConfig, EngineStats, Session, SessionPhase, TimeoutKind};
pub use tracker::{MatchEndReason, MatchTick, MatchTracker};

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::reconnect::{RECONNECT_ACT_COOLDOWN_MS, RECONNECT_PENDING_LOG_MS};

/// 性能摘要的报盘间隔（对应 C# `PerfTrace` 的 60 秒节奏）。
///
/// 为什么不是每拍：一行 7 个数字，`OcrIntervalMs=900` 时每 0.9 秒一条，
/// 十几分钟就把日志刷到看不见真正的事件。
const PERF_LOG_INTERVAL_MS: u64 = 60_000;

/// 弹窗处置结论的重复心跳：结论没变时，每 20 轮同屏才再写一行。
///
/// 为什么是「轮」不是「秒」：同屏轮数是引擎自己的节拍（菜单态约 0.9s 一轮），
/// 用它算节流不受抓帧快慢影响；20 轮≈18 秒，正好是一个弹窗「明显卡住了」的量级。
const POPUP_LOG_HEARTBEAT: u32 = 20;

/// 右摇杆拨动的保持时长（毫秒）。
///
/// 正式版 `Pad.RsFlick` → `FlickRightStickAsync(dir, Jitter(160), Jitter(200))`：
/// 保持 160ms、相隔 200ms。这里不抖 —— 拨动是「一次到位」的动作，抖动只会让
/// 偶发落空（`130ms` 时实机上会「拨了但面板没换」）。
const FLICK_HOLD_MS: u32 = 160;

/// 引擎与外界的所有边界。实机实现抓帧/OCR/手柄；测试实现返回脚本化数据。
///
/// 之所以是 `Send`：worker 可能把引擎挪到线程上跑，而 IO 里的设备句柄跨线程移动是安全的
/// （每个后端自己保证串行使用）。
pub trait EngineIo {
    /// 抓一帧并识别，返回当前界面与证据。
    fn observe(&mut self) -> anyhow::Result<Observation>;
    /// 下一轮用完整画面复核可疑跳转，不直接重复缓存分类。
    fn refresh_navigation(&mut self) {}
    /// 与 `frame_time_ms` 同源的无副作用单调时钟；测试替身可返回 `None` 以避免额外推进模拟时钟。
    fn clock_ms(&self) -> Option<u64> { None }
    fn frame_time_ms(&self) -> Option<u64> { None }
    fn rebuild_capture(&mut self) -> bool { false }
    /// 执行一个手柄动作。`hold_ms` 是该键的保持时长。
    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()>;
    /// 写一条运行日志。
    fn log(&mut self, level: &str, text: &str);
    /// 上报统计（GUI 侧栏直显）。
    fn report_stats(&mut self, stats: &EngineStats);
    /// 当前毫秒时间戳（供节流/超时判定，可注入假时钟）。
    fn now_ms(&mut self) -> u64;

    /// 取最近一帧的预览图（BGRA）。默认没有——只有真实抓帧的 IO 才实现。
    ///
    /// 返回 `(bgra, width, height)`。GUI 右栏的实时画面用它。
    fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        None
    }

    /// 取本帧的 OCR 结果。默认空——只有接了推理的 IO 才实现。
    ///
    /// 模块状态机（`bot_modules::Scenario`）靠它做菜单判定。
    fn ocr_result(&mut self) -> Option<crate::OcrSnapshot> {
        None
    }

    /// 借出本帧的原始像素（BGRA，行优先）给模块做像素探针。
    ///
    /// 与 [`EngineIo::preview_frame`] 的区别是**借用**而不是交出所有权：
    /// 预览是「取走一帧给界面画」，探针是「看一眼就还回来」——同一帧要同时
    /// 供右栏画面和模块判定，`take` 会让界面黑一帧。
    ///
    /// 默认 `None`：只有真实抓帧的 IO（`RealIo`）有；测试用 IO 不必实现，
    /// 探针在无帧时会自然落到页面兜底档。
    fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
        None
    }

    /// 上一帧是不是「感知全盲」（整幅全黑）。
    ///
    /// 引擎用它做两件事：① `tick()` 里挂起整拍决策（见 `Observation::blind`）；
    /// ② 主循环里判断「GDI 兜底 + 后台停靠 = 黑帧」这个组合要不要放弃停靠。
    fn last_frame_blind(&self) -> bool {
        false
    }

    /// 当前绑定的游戏窗口句柄（游戏自动重启后会切换为新窗口句柄）。
    fn active_hwnd(&self) -> isize {
        0
    }

    /// 当前抓帧后端是不是 GDI PrintWindow 兜底。
    ///
    /// 只为一件事存在：正式版 `BotEngine.cs:487-497` 那条守卫 ——
    /// 「GDI 兜底捕获在停靠状态下取到黑帧（PrintWindow 取不到屏外 D3D 内容）→
    /// 停掉停靠、还原窗口、本次运行不再停靠，放弃隐藏优先保证挂机可用」。
    fn capture_backend_is_gdi(&self) -> bool {
        false
    }

    /// 本帧对「掉线重连弹窗」的识别结论；`None` = 不是（或证据不足，引擎不碰）。
    ///
    /// 识别在 `RealIo` 里做（`bot_vision::reconnect` + `bot_vision::dialog_panel`），
    /// 引擎只吃结论：`bot-engine` 不依赖 `bot-vision`，否则引擎单测要拖进整条视觉链路。
    ///
    /// 为什么必须在引擎层做而不是模块层：这枚弹窗是系统级的，盖在任何界面上，
    /// 七个模块都看不见它；不拦就会「盲按 A 落在『取消』上 → 放弃重连 → 挂机整夜空转」。
    fn reconnect_probe(&mut self) -> Option<ReconnectProbe> {
        None
    }

    /// 弹窗焦点识别结论（读白底高光、认按钮词），只在 `Screen::HasConfirm` 时才被调用。
    ///
    /// 对应 C# `PopupBrain.Decide`：国服确认弹窗的默认焦点**不一定**在推进键上
    /// （关键比赛提示 `OK` 在上、`取消` 在下且焦点在 `取消`；购买替换弹窗焦点在
    /// 下方蓝色 `取消`；跳过比赛确认窗焦点在 `关闭`）。盲按 A 会把弹窗关掉但该做的
    /// 事没做 —— 奖励没领、比赛没进。
    ///
    /// 识别放在 `bot_vision::popup`（要读像素），引擎只吃结论。
    fn popup_probe(&mut self) -> Option<PopupProbe> {
        None
    }

    /// 「右下角下一步」快通道（对应 C# `MatchBrain.Decide.cs:34-61` 的 `quickAdvance`）。
    ///
    /// 返回 `Some` 时引擎立刻按 A，不等挂机节奏：右下角印着一枚推进键的过渡页
    /// 本来就该「看到就点」，等 1~4 秒纯属白等。
    ///
    /// **三条否决由识别层做完**（弹窗 / 设置难度面板 / 带「取消·关闭」的页面），
    /// 引擎不再判：这里看不到 OCR 也看不到像素，判一遍就是第三份实现。
    fn quick_hint(&mut self) -> Option<QuickHint> {
        None
    }

    /// 当前这一屏的**文字指纹**（对应 C# `InputLivenessProbe.TextSignature`）。
    ///
    /// 返回 `None` 表示这一拍不参与输入活性判定：空页、字数太少、
    /// 或者只剩水印/版本号的加载页（水印页必须排除，否则加载超过 45 秒就会被
    /// 误判成「手柄输入已死」把挂机停掉 —— 2026-11-20 00:52 实机）。
    ///
    /// 指纹与像素无关：菜单背景动画不影响它，页面内容一变就会变。
    fn liveness_signature(&mut self) -> Option<String> {
        None
    }

    /// 跑一次完整的输入活性探测序列：依次按 下 / A / B，每次之后强制重读一次
    /// 页面文字；任何一次变了就判活。
    ///
    /// 返回 `None` 表示「这个 IO 不会探测」（演练 / 测试 IO）：此时引擎保守判活，
    /// 绝不因为「探测不了」就把用户的会话停掉。
    ///
    /// 为什么整段序列放在 IO 层而不是引擎：每一步之后都要「强制重跑一次 OCR」，
    /// 而 OCR 在 `RealIo` 手里（异步 sidecar + 节流）。引擎只该看到结论。
    fn liveness_probe(&mut self) -> Option<bool> {
        None
    }

    /// 本地日历时间（`(日期序号, 当日分钟数)`）；作息调度要用它判「几点、几号」。
    ///
    /// 返回 `None` 表示这个 IO 不知道真实时间（测试 / 演练）：此时调度器不参与判定，
    /// 绝不因为「读不到时间」把用户的会话停掉。
    fn local_now(&self) -> Option<(i64, u32)> {
        None
    }

    /// 把所有可能还按着的键全部松手（对应正式版 `Pad360.ResetAll()`）。
    ///
    /// 作息进入休息期、暂停、异常收尾时都会调；默认实现什么都不做
    /// （DryRun 本来就没真按键）。
    fn reset_pad(&mut self) -> anyhow::Result<()> {
        Ok(())
    }

    /// 动作后闭环验证：刚发过键/点击后，目标 UI 区域是否已「变化并稳定」。
    ///
    /// 返回 `Some(true)` 表示画面已切好、引擎可以跳过剩余的固定节拍立刻重读（每次动作仅触发一次）；
    /// 默认 `None`：不支持的 IO（测试/演练）保持原有固定节拍，行为零变化。
    fn ui_settled_after_action(&mut self) -> Option<bool> {
        None
    }

    /// 是否有在途异步 OCR 或待全图回退的视觉任务需要尽快收割（默认 `false`）。
    fn vision_pending(&self) -> bool {
        false
    }

    /// 比赛态轻量像素探测（仅取帧 + 像素探针，不跑 OCR/YOLO）。
    ///
    /// 返回 `true` 表示检测到候选推进/过场/弹窗信号（如右下蓝块、遮罩、居中弹窗、
    /// 右上跳过胶囊、草地消失）或已有待收割的视觉结果，引擎应立刻唤醒完整 `observe()`。
    fn probe_match_wake(&mut self) -> bool {
        false
    }

    /// 上一拍 `observe()` 内部的分段耗时（取帧 / 指纹 / OCR / YOLO）。
    ///
    /// 返回 `None` 表示「这个 IO 不统计」（测试 / 演练）：此时引擎的分段统计
    /// 只算「整轮」与「动作」两项，其余按 0 计 —— 绝不让「没数据」变成
    /// 一条假日志说「OCR 0ms」。
    fn last_timing(&self) -> Option<crate::perf::IoTiming> {
        None
    }

    /// 把当前帧存成一张带标签的训练样本。默认什么也不做。
    ///
    /// 训练帧采集是**开发者选项**，正式挂机路径永不触发；
    /// 所以这里给空默认实现，让所有测试用 IO（Fake/Scripted/DryRun）不必实现它。
    /// 失败的实现应当只记日志、不返回错误 —— 采不到一帧样本不该让整场会话失败。
    fn capture_frame(&mut self, _tag: &str, _reason: &str) {}

    /// 在游戏客户区内按**归一化坐标**点一下鼠标（后台注入，不动全局光标）。
    ///
    /// 为什么点击必须是一等能力：国服（网易「实况足球在线」）的前端是手游移植的
    /// 触屏 UI —— 启动页的「开始游戏」、主界面底部五张大卡、赛前的「前往比赛」，
    /// **手柄 A 完全无效**（实测：发 A 前后截图 sha256 逐字节一致）。
    /// 只有真鼠标点击能推进，所以 `ModuleStep::Act` 不够用。
    ///
    /// 默认实现什么都不做（返回 Ok）：让所有测试用 IO 不必实现它，
    /// 也让「只在国服走点击」这条策略不会被国际服路径拖累。
    fn click_norm(&mut self, _x: f64, _y: f64, _hold_ms: u32) -> anyhow::Result<()> {
        Ok(())
    }

    /// 带模式选择的点击。`foreground` 为真时要求用「真鼠标」（抢光标/前台）。
    ///
    /// 默认实现退回 [`EngineIo::click_norm`]：绝大多数 IO 只有一条路径，
    /// 有两条路径的（`RealIo`）自己覆盖。这样加这个能力不会让
    /// `dry_run_io` / `ScriptedIo` / `FakeIo` 全部要改。
    fn click_norm_mode(
        &mut self,
        x: f64,
        y: f64,
        hold_ms: u32,
        _foreground: bool,
    ) -> anyhow::Result<()> {
        self.click_norm(x, y, hold_ms)
    }

    /// 向游戏窗口投递一次后台键盘按键（`WM_KEYDOWN` → 保持 → `WM_KEYUP`）。
    ///
    /// 对应正式版 `BackgroundKeyboard.TapAsync`。国服「网页层」页面只认键盘，
    /// 手柄与鼠标都点不动（2026-11-07 实机：段位积分页按钮写「C 下一步」）。
    ///
    /// 默认实现什么都不做（返回 Ok）：DryRun / Scripted / Fake 测试 IO 不必实现。
    fn key_press(&mut self, _vk: i32, _hold_ms: u32) -> anyhow::Result<()> {
        Ok(())
    }

    /// 向游戏窗口客户区归一化坐标 `(x, y)` 投递鼠标滚轮（`delta < 0` 向下翻页）。
    fn scroll_norm(&mut self, _x: f64, _y: f64, _delta: i32) -> anyhow::Result<()> {
        Ok(())
    }

    /// 将纯文本写入系统剪贴板（用于国服礼包码弹窗按手柄 Y 粘贴）。
    fn set_clipboard(&mut self, _text: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// 本帧最新的 YOLO 检测框列表（归一化坐标）；未启用 YOLO 或测试 IO 默认返回空切片。
    fn det_boxes(&self) -> &[DetBox] {
        &[]
    }

    /// 杀掉当前游戏进程并重新拉起（用于「只打关键比赛」跳过普通比赛）。
    ///
    /// 返回 `Ok(true)` 表示已成功定位到重启后的新游戏窗口并重新绑定捕获；
    /// 测试/演练 IO 默认返回 `Ok(false)`。
    fn restart_game(&mut self) -> anyhow::Result<bool> {
        Ok(false)
    }
}

/// OCR 结果的跨 crate 快照。
///
/// 为什么不直接用 `bot_vision::OcrResult`：`bot-engine` 不该依赖 `bot-vision`
/// （否则引擎会拖进整条视觉链路，单测也变重）。这里用中性结构，
/// 由上层（`bot-worker`/`bot-console`）负责转换。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OcrSnapshot {
    pub words: Vec<OcrSnapshotWord>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OcrSnapshotWord {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// YOLO 12 类视觉检测目标（编号严格对应 `assets/models/yolo/classes.txt`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum DetClass {
    PlayerCard = 0,
    BtnBack = 1,
    BtnConfirm = 2,
    CoinBar = 3,
    MainMenu = 4,
    ItemRow = 5,
    FocusRing = 6,
    CheckMark = 7,
    LockIcon = 8,
    RedDot = 9,
    DialogBox = 10,
    KeyPrompt = 11,
}

impl DetClass {
    pub fn from_id(id: usize) -> Option<Self> {
        match id {
            0 => Some(Self::PlayerCard),
            1 => Some(Self::BtnBack),
            2 => Some(Self::BtnConfirm),
            3 => Some(Self::CoinBar),
            4 => Some(Self::MainMenu),
            5 => Some(Self::ItemRow),
            6 => Some(Self::FocusRing),
            7 => Some(Self::CheckMark),
            8 => Some(Self::LockIcon),
            9 => Some(Self::RedDot),
            10 => Some(Self::DialogBox),
            11 => Some(Self::KeyPrompt),
            _ => None,
        }
    }
}

/// 单个 YOLO 检测框（归一化左上角坐标 `(x, y)` + 宽高 `(w, h)` + 置信度 `score`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetBox {
    pub class: DetClass,
    pub score: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl DetBox {
    /// 框中心 X（0.0..=1.0）。
    pub fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }

    /// 框中心 Y（0.0..=1.0）。
    pub fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }

    /// 判断归一化点 `(px, py)` 是否落在本框内。
    pub fn contains_point(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// 引擎对模块本拍提交动作的执行回执（两阶段动作回执）。
///
/// 模块在 `step()` 里不应假设动作已经发出；只有收到 `Sent` 才真正消费队列或推进状态，
/// 收到 `Deferred`（处于防连点重发窗口内）或 `Failed`（底层发送失败）时应保留待发动作，
/// 收到 `Invalidated`（被突发弹窗或更高优先级规则接管）时应作废旧队列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionReceipt {
    /// 已真实送出到底层输入并成功返回。
    Sent,
    /// 本拍因防连点重发窗口未到被引擎暂缓，未送出。
    Deferred,
    /// 底层发送失败，未送出。
    Failed,
    /// 本拍动作被更高优先级规则（如突发弹窗、副作用接管）覆盖/作废。
    Invalidated,
}

/// 模块状态机的跨 crate 契约。
///
/// 与 `bot_modules::Scenario` 同形，但定义在这里是为了不让引擎依赖 `bot-modules`
/// （否则引擎会拖进七个模块，引擎单测就得加载整套业务）。
/// 上层用一个薄适配器把两者接起来即可。
pub trait ModuleBrain {
    /// 物品购买期间由场景独占弹窗处理，避免普通确认抢先付款。
    fn handles_item_prompts(&self) -> bool {
        false
    }

    /// 跑一轮，返回动作意图。
    fn step(&mut self, frame: &ModuleFrame<'_>) -> ModuleStep;
    /// 当前是否在比赛中。
    fn in_match(&self) -> bool;
    /// 复位（游戏重启时）。
    fn reset(&mut self);

    /// 接力到本场景时使用目标自身的上限，未配置则不限。
    fn match_limits(&self) -> bot_core::config::MatchLimits {
        Default::default()
    }

    /// 放弃当前导航计划，不伪造上一拍的动作回执。
    fn invalidate_plan(&mut self) {}

    /// 已确认切页。只允许模块保留明确授权跨页的计划。
    fn on_page_change(&mut self, _page: Screen) {
        self.invalidate_plan();
    }

    /// 引擎完成本拍动作执行后的回执通知。
    fn on_action_receipt(&mut self, _action: ActionKind, _receipt: ActionReceipt) {}

    /// 游戏重启完成回调（`success` 表示是否已绑上新窗口）。
    fn on_game_restarted(&mut self, _success: bool) {
        self.reset();
    }

    /// 累计检出的满级球员数（用于统计上报）。
    fn players_maxed(&self) -> u64 {
        0
    }

    /// 累计跳过的普通比赛场次数（用于统计上报）。
    fn skipped_matches(&self) -> u64 {
        0
    }

    /// 取走本拍积压的副作用（日志 / 存帧）。
    ///
    /// 为什么模块不直接 `io.log()`：`Scenario` 是**纯状态机**，单测里不接任何设备
    /// 也能跑。需要落盘或写日志时先把请求攒起来，由引擎在同一个 `&mut self`
    /// 作用域里替它执行 —— 这样「模块不碰 IO」这条边界不用破。
    fn take_effects(&mut self) -> Vec<SideEffect> {
        Vec::new()
    }
}

/// 模块希望引擎替它做的事。
///
/// 刻意做得很小：只有「写日志」「把当前帧存成训练样本」「后台点一下鼠标」三类。
/// 手柄动作必须走 `ModuleStep::Act`；点击之所以放在这里，是因为它需要一个
/// **二维坐标**，而 `ActionKind` 是纯枚举（把坐标塞进去会让 `Decision`
/// 与「动作即按键」这个前提全部失效）。
///
/// 为什么不用新的 `ModuleStep::Click`：`ModuleStep` 表达的是「这一拍该做什么」，
/// 每个分支都要在 `to_action`/重发抑制里过一遍；而点击是**一次性副作用**
/// （点完就作废，不需要重发窗口以外的语义），放 `SideEffect` 里引擎能天然
/// 用「同坐标 + retap 窗口」去重，模块侧一行 push 就够。
#[derive(Debug, Clone, PartialEq)]
pub enum SideEffect {
    /// 写一条运行日志。`level` 用引擎既有的字符串约定（Info/Warn/Error/Success）。
    Log { level: &'static str, text: String },
    /// 下一轮强制取新帧并重新识别整屏，避免用缓存的 OCR 重复确认停机条件。
    RefreshNavigation,
    /// 批量任务已实际完成一笔，下一笔可合法重复相同步骤。
    BatchItemCompleted,
    /// 把当前帧按标签存盘（训练帧采集用）。
    Capture { tag: String, reason: String },
    /// 在游戏客户区内按归一化坐标（0~1）点一下鼠标。
    ///
    /// 只给「手柄按键无效」的国服触屏式前端用（启动页 / 主界面卡片 / 前往比赛）。
    /// 引擎会按「同坐标 + `retap_after_ms`」去重，所以模块可以每帧都 push，
    /// 不必自己管节流。
    ///
    /// `foreground`：是否强制走真鼠标（抢光标/前台）。默认 `false` —— 后台
    /// 窗口消息不动光标、不抢前台，**窗口被停靠到屏幕外也能点**。只有后台
    /// 连续几轮打不动时才由模块升级到 `true`（照正式版 `CnAdvance` 的阶梯）。
    Click {
        x: f64,
        y: f64,
        hold_ms: u32,
        foreground: bool,
    },
    /// 向游戏窗口投递一次**后台键盘**按键（`WM_KEYDOWN` / `WM_KEYUP`）。
    KeyPress { vk: i32, hold_ms: u32 },
    /// 向游戏窗口客户区归一化坐标 `(x, y)` 投递鼠标滚轮（`delta < 0` 向下翻页）。
    Scroll { x: f64, y: f64, delta: i32 },
    /// 将纯文本写入系统剪贴板（不视为互斥输入，可与同拍动作配合）。
    SetClipboard(String),
    /// 请求引擎杀进程并重启游戏（「只打关键比赛」跳过普通场次）。
    RestartGame,
}

/// 传给模块状态机的一帧快照。
pub struct ModuleFrame<'a> {
    pub advance: Option<feedback::Advice>,
    pub tracked_ui: Option<&'a ui_fusion::UiScene>,
    pub known_points: Option<u32>,
    pub screen: Screen,
    pub ocr: &'a OcrSnapshot,
    pub streak: u32,
    pub matches_done: u64,
    pub key_matches: u64,
    /// 本帧原始像素（BGRA，行优先）。没有真实抓帧时为 `None`。
    ///
    /// 供模块跑像素探针（国服赛后「球员评价」页的白卡没有可 OCR 的按钮文字，
    /// 只能靠 `bot_vision::locate_result_card` 在像素上找卡）。
    pub frame: Option<(&'a [u8], u32, u32)>,
    /// 本帧 YOLO 检测到的具体元素框列表（按钮、弹窗框、焦点框、绿勾、锁图标、红点等）。
    pub dets: &'a [DetBox],
}

/// 模块状态机的输出。
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleStep {
    /// 允许本拍使用比赛挂机节奏。
    Yield,
    Act(ActionKind),
    Wait,
    Done(String),
    Error(String),
}

impl ModuleStep {
    /// 转成引擎内部的 `Decision`（只取动作部分）。
    fn to_action(&self) -> ActionKind {
        match self {
            Self::Act(a) => *a,
            _ => ActionKind::None,
        }
    }
}

/// 一帧的观察结果。
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub screen: Screen,
    /// 当前比赛的明确关键场文案，独立于页面分类的日志摘要。
    pub key_match_hint: bool,
    /// 分类置信度 0~1。
    pub score: f64,
    /// 证据摘要（OCR 命中词 / 探针结论），写进 GUI 的「感知」行。
    pub evidence: String,
    /// 这一帧 OCR 读出的词数（对应 C# `ScreenEvent.Screen` 里的「OCR N 词」）。
    ///
    /// 正式版原文（`BotEngine.cs:1926-1936`）：
    /// `string summary = $"OCR {ocr.Words.Count} 词" + (yoloOn ? $" / 检测 {dets.Count} 框" : "");`
    /// `ScreenChanged?.Invoke(new ScreenEvent { Screen = summary, Score = yoloOn ? dets.Count : ocr.Words.Count, ... })`
    /// —— GUI 的「当前画面」显示的就是这条摘要，不是枚举名。
    pub words: usize,
    /// 这一帧目标检测的框数（本仓库检测走 sidecar，主循环侧没有独立检测段，恒 0）。
    pub dets: usize,
    /// 这一帧是不是「感知全盲」（整幅全黑）。
    ///
    /// 正式版原文（`BotEngine.cs:512-521`）：「盲操作防护：捕获产出全黑帧
    /// （PrintWindow 取不到屏外 D3D 内容/驱动异常/输出属主不匹配）→ 感知全盲，
    /// 此时的任何『识别』都是噪声。挂起场景决策，绝不盲按：2026-10-11 用户实机，
    /// 黑帧被角区探针连续判成 InMatch，随机按 A 把联赛主页当比赛挂机、误开新比赛、
    /// 不选难度不买道具。」
    ///
    /// 引擎在 `blind` 为真时**整拍挂起**：不发键、不点鼠标、不推进场次状态机。
    /// 判定放在 IO 侧（只有抓帧器知道像素到底黑不黑），引擎只负责遵守。
    pub blind: bool,
    /// 暂停本拍所有操作，保留最近确认的位置和待验证动作。
    pub hold: Option<&'static str>,
    /// 单调递增的画面编号（0 表示无编号测试帧），用于追踪跨帧同步。
    pub frame_seq: u64,
    /// 已抓取画面的 dHash，用于在文字未变时检测转场。
    pub ui_hash: Option<u64>,
    /// 本帧分类结果是否来自弱兜底规则（如角区兜底 / 单返回图标兜底）。
    pub weak_fallback: bool,
}

/// 引擎主循环的返回值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopOutcome {
    /// 继续下一轮。
    Continue,
    /// 会话正常结束（完成场次 / 到达组别 / 全部完成）。
    Completed(String),
    /// 出错了（页面超时、IO 失败）。
    ///
    /// **比赛超时不在此列**：它只是「这场等太久了」，作废本场后会话继续跑
    /// （见 `tick()` 里的软处置分支）。把比赛超时归到这里，会让用户在一场
    /// 打了一半时重启软件后立刻被停会话 —— 那就是「中断过的比赛开不起来」。
    Failed(String),
}

/// 将手柄动作格式化为带图标的直观简写（与键盘 `⌨` 明确区分）。
fn format_gamepad_action(action: ActionKind) -> &'static str {
    match action {
        ActionKind::Confirm | ActionKind::StartMatch | ActionKind::AdvanceResult => "🎮A",
        ActionKind::Back => "🎮B",
        ActionKind::Next => "🎮RT",
        ActionKind::X => "🎮X",
        ActionKind::Y => "🎮Y",
        ActionKind::LB => "🎮LB",
        ActionKind::RB => "🎮RB",
        ActionKind::L3 => "🎮L3",
        ActionKind::R3 => "🎮R3",
        ActionKind::Start => "🎮Start",
        ActionKind::Up => "🎮↑",
        ActionKind::Down => "🎮↓",
        ActionKind::Left => "🎮←",
        ActionKind::Right => "🎮→",
        ActionKind::UpConfirm => "🎮↑A",
        ActionKind::DownConfirm => "🎮↓A",
        ActionKind::LoginNav => "🎮↓→A",
        ActionKind::BackAfterConfirm => "🎮↑AB",
        ActionKind::RsUp => "🎮RS↑",
        ActionKind::RsDown => "🎮RS↓",
        ActionKind::RsLeft => "🎮RS←",
        ActionKind::RsRight => "🎮RS→",
        ActionKind::None => "🎮无",
    }
}

/// 将虚拟键码格式化为带键盘图标的直观简写（与手柄 `🎮` 明确区分）。
fn format_keyboard_vk(vk: i32) -> String {
    match vk {
        0x41..=0x5A => format!("⌨{}", (vk as u8) as char),
        0x30..=0x39 => format!("⌨{}", (vk as u8) as char),
        0x0D => "⌨Enter".to_string(),
        0x1B => "⌨Esc".to_string(),
        0x20 => "⌨Space".to_string(),
        0x25 => "⌨←".to_string(),
        0x26 => "⌨↑".to_string(),
        0x27 => "⌨→".to_string(),
        0x28 => "⌨↓".to_string(),
        other => format!("⌨0x{other:02X}"),
    }
}

/// 输入通道类型（用于操作无推进时给出精准根因告警，不必翻 log 猜原因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputChannel {
    Gamepad,
    BackgroundClick,
    Keyboard,
}

/// 流程追根溯源诊断器：
/// 1) 同页连续操作多次且超过 9 秒画面仍未推进 → 直接报具体输入通道异常告警；
/// 2) 60 秒内同一菜单/弹窗反复出现 ≥ 3 次仍未进比赛 → 直接报流程循环告警。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopRecovery {
    None,
    /// 首次连续 3 次跨页循环：清空旧队列、留证并强制整屏重读复核。
    Refresh,
    /// 90 秒内复发同一循环：自动留证并停止会话，避免通宵死循环空转。
    Halt,
}

#[derive(Debug, Default)]
struct FlowDiag {
    current_page: Option<(Screen, String)>,
    page_since_ms: u64,
    ops_on_page: u32,
    last_op_key: Option<(InputChannel, String)>,
    same_op_streak: u32,
    last_stall_warn_ms: Option<u64>,
    recent_visits: VecDeque<(u64, Screen, String)>,
    last_loop_warn_ms: Option<u64>,
    last_recovery_page: Option<(u64, Screen, String)>,
}

impl FlowDiag {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn short_key(s: &str, max_chars: usize) -> String {
        s.trim().chars().take(max_chars).collect()
    }

    #[cfg(test)]
    fn observe_page(
        &mut self,
        screen: Screen,
        sig: Option<&str>,
        evidence: &str,
        now_ms: u64,
    ) -> Option<String> {
        self.observe_page_recovery(screen, sig, evidence, now_ms).0
    }

    fn observe_page_recovery(
        &mut self,
        screen: Screen,
        sig: Option<&str>,
        evidence: &str,
        now_ms: u64,
    ) -> (Option<String>, LoopRecovery, bool) {
        if matches!(screen, Screen::InMatch | Screen::FullTime) {
            self.current_page = None;
            self.ops_on_page = 0;
            self.last_op_key = None;
            self.same_op_streak = 0;
            self.last_stall_warn_ms = None;
            self.recent_visits.clear();
            self.last_recovery_page = None;
            return (None, LoopRecovery::None, false);
        }
        if screen == Screen::Loading {
            self.current_page = None;
            self.ops_on_page = 0;
            self.last_op_key = None;
            self.same_op_streak = 0;
            self.last_stall_warn_ms = None;
            return (None, LoopRecovery::None, false);
        }

        let raw = sig.filter(|s| !s.trim().is_empty()).unwrap_or(evidence);
        let key = Self::short_key(raw, 36);
        let same_screen_new_content = self
            .current_page
            .as_ref()
            .is_some_and(|(s, k)| *s == screen && *k != key && !key.is_empty());
        if self
            .current_page
            .as_ref()
            .is_some_and(|(s, k)| *s == screen && *k == key)
        {
            return (None, LoopRecovery::None, false);
        }

        self.current_page = Some((screen, key.clone()));
        self.page_since_ms = now_ms;
        self.ops_on_page = 0;
        self.last_op_key = None;
        self.same_op_streak = 0;
        self.last_stall_warn_ms = None;

        // 菜单内移动焦点会改变 OCR 指纹。保留页内进展，但不累计跨页访问。
        if same_screen_new_content && matches!(screen, Screen::MainMenu | Screen::MatchHub) {
            return (None, LoopRecovery::None, true);
        }
        if key.is_empty() {
            return (None, LoopRecovery::None, false);
        }
        while let Some((ts, _, _)) = self.recent_visits.front() {
            if now_ms.saturating_sub(*ts) > 60_000 {
                self.recent_visits.pop_front();
            } else {
                break;
            }
        }
        if self.recent_visits.len() >= 24 {
            self.recent_visits.pop_front();
        }
        self.recent_visits.push_back((now_ms, screen, key.clone()));
        let count = self
            .recent_visits
            .iter()
            .filter(|(_, s, k)| *s == screen && *k == key)
            .count();
        if count >= 3
            && self
                .last_loop_warn_ms
                .map_or(true, |t| now_ms.saturating_sub(t) >= 20_000)
        {
            self.last_loop_warn_ms = Some(now_ms);
            let recurring = self.last_recovery_page.as_ref().is_some_and(|(ts, s, k)| {
                *s == screen && *k == key && now_ms.saturating_sub(*ts) <= 90_000
            });
            if recurring {
                self.last_recovery_page = None;
                return (
                    Some(format!(
                        "[流程循环停机] 「{}」90 秒内复发跨页往返循环（{}），已自动留证并停止挂机，避免死循环空转",
                        screen.label(),
                        key
                    )),
                    LoopRecovery::Halt,
                    same_screen_new_content,
                );
            }
            self.last_recovery_page = Some((now_ms, screen, key.clone()));
            return (
                Some(format!(
                    "[流程循环告警] 「{}」在近 60 秒内已反复出现 {} 次仍未进入比赛（{}），已自动清空旧队列并强制重读画面复核",
                    screen.label(),
                    count,
                    key
                )),
                LoopRecovery::Refresh,
                same_screen_new_content,
            );
        }
        (None, LoopRecovery::None, same_screen_new_content)
    }

    fn note_input(
        &mut self,
        channel: InputChannel,
        detail: &str,
        screen: Screen,
        evidence: &str,
        now_ms: u64,
    ) -> Option<String> {
        if matches!(screen, Screen::InMatch | Screen::Loading) {
            return None;
        }
        if self.current_page.is_none() {
            self.current_page = Some((screen, Self::short_key(evidence, 36)));
            self.page_since_ms = now_ms;
        }
        self.ops_on_page = self.ops_on_page.saturating_add(1);
        let op_key = (channel, detail.to_string());
        if self.last_op_key.as_ref() == Some(&op_key) {
            self.same_op_streak = self.same_op_streak.saturating_add(1);
        } else {
            self.last_op_key = Some(op_key);
            self.same_op_streak = 1;
        }
        let elapsed_ms = now_ms.saturating_sub(self.page_since_ms);
        // 只有连续执行同一动作达到 3 次且画面停滞 >= 9 秒才报「输入无响应」，
        // 避免联赛主页多步导航（RS→/↓/→/↑/A）在第 1 次按 A 时被误报为「已连续执行 3 次手柄 A」。
        if self.same_op_streak < 3 || elapsed_ms < 9_000 {
            return None;
        }
        if self
            .last_stall_warn_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < 18_000)
        {
            return None;
        }
        self.last_stall_warn_ms = Some(now_ms);
        let hint = match channel {
            InputChannel::Gamepad => {
                "疑似手柄输入未生效（请检查 XInputProxy 代理是否已注入、Steam Input 是否抢占，或当前页面不支持手柄）"
            }
            InputChannel::BackgroundClick => {
                "疑似后台鼠标点击未生效（请检查游戏是否以管理员权限运行导致消息被拦截，或按钮坐标偏移/未响应）"
            }
            InputChannel::Keyboard => {
                "疑似后台键盘输入未生效（请检查窗口权限或网页层焦点状态）"
            }
        };
        Some(format!(
            "[输入无响应告警] 在「{}」已连续执行 {} 次「{}」，{} 秒画面仍未推进 → {}（画面依据：{}）",
            screen.label(),
            self.same_op_streak,
            detail,
            elapsed_ms / 1000,
            hint,
            Self::short_key(evidence, 40)
        ))
    }
}

/// 引擎本体：持有会话与 IO，驱动主循环。
pub struct Engine<I: EngineIo> {
    pub trace: trace::Trace,
    recovery: recovery::Recovery,
    feedback: Feedback,
    history: history::History,
    ledger: ledger::ResourceLedger,
    ui_tracker: ui_fusion::UiTracker,
    io: I,
    session: Session,
    config: EngineConfig,
    started: Option<Instant>,
    last_observe_ms: u64,
    /// 流程定位器：对逐帧分类做时序平滑，给出「当前流程位置」，未确认的跳转不推进场次和模块队列。
    flow: flow::FlowLocator,
    navigation: navigation::Progress,
    /// 上一次发出的动作与当时的界面（用于抑制重复发键）。
    last_action: ActionKind,
    last_screen: Screen,
    /// 同一 (界面, 动作) 已连续出现几轮。
    same_action_streak: u32,
    /// 上一次点击的归一化坐标与时刻（用于抑制「同一张卡被连点」）。
    last_click_x: f64,
    last_click_y: f64,
    last_click_ms: u64,
    /// 上一次「比赛内挂机随机点击」的时刻（`IdleTapAsync` 的节奏基准）。
    ///
    /// 与 `last_action_ms` 分开存：那个是「界面没变就等重发窗口」的抑制基准，
    /// 这个只服务于「比赛里多久没动手了」。混用会让比赛内的随机点击被
    /// `retap_after_ms` 拦住（1.5 秒的窗口 < 4 秒的上限，节奏永远发不出来）。
    last_idle_ms: Option<u64>,
    /// 上一次真正发出动作的时刻（重发窗口判定）。
    last_action_ms: u64,
    /// 模块状态机（可选）。有它时决策走模块，没有时走共享 `decide`。
    brain: Option<Box<dyn ModuleBrain>>,
    /// 接力时用来新建模块状态机的工厂。
    ///
    /// 为什么不直接在这里 `bot_modules::create(...)`：`ARCH-ENGINE-KNOWLEDGE`
    /// 要求引擎不认识任何具体场景（`BotEngine.cs` 里也确实没有）。工厂由 GUI
    /// 侧注入，引擎只知道「按 id 要一台状态机」这件事。
    brain_factory: Option<Box<dyn FnMut(&str) -> Option<Box<dyn ModuleBrain>>>>,
    /// 会话已因失败/完成而终止。
    ///
    /// 2026-12-01 实机事故：模块报错之后 `tick()` 仍然每 100ms 被调一次，
    /// 模块状态机没有复位，于是同一条 `ModuleStep::Error` 被反复返回 ——
    /// 22:26:47 到 22:27:29 之间刷了 **206 条**「模块报错 → 引擎已停止会话」。
    /// 日志滚到看不见真实原因，用户以为软件坏了。
    ///
    /// 修法：`Failed` / `Completed` 之后置位，`tick()` 直接早退；
    /// 只有 `start()`（新会话）和 `stop()`（用户手动停）会清掉它。
    halted: bool,
    /// 上次打「捕获画面全黑」告警的时刻（30 秒节流）。
    ///
    /// 黑帧会连续几十拍，不节流会把日志刷满、把真正的原因挤出可见范围。
    hold_since: Option<u64>,
    hold_reason: Option<&'static str>,
    last_black_log_ms: Option<u64>,
    /// 掉线重连弹窗的三档判定器（对应正式版 `PopupBrain.ReconnectWatch`）。
    reconnect: ReconnectWatch,
    /// 上一次「掉线重连已按过键」的时刻（`RECONNECT_ACT_COOLDOWN_MS` 冷却）。
    last_reconnect_ms: Option<u64>,
    /// 重连待确认告警的节流时刻（30 秒）。
    last_reconnect_log_ms: Option<u64>,
    /// 弹窗焦点决策「挪格失效就退回直接 A」的计数（对应 `ConfirmRepositionRounds`）。
    popup_reposition: u32,
    /// 当前弹窗的内容身份（OCR 文字指纹）；同屏换弹窗时据此识别身份切换。
    popup_identity: Option<String>,
    /// 记录 `popup_identity` 时所在的弹窗类界面。
    popup_screen: Option<Screen>,
    /// 当前弹窗连续等待轮数；身份切换时重置，避免沿用旧弹窗的等待。
    popup_streak: u32,
    /// 上一条弹窗处置日志的「结论」与当时的同屏轮数。
    ///
    /// 为什么要记：弹窗页每帧都会重新判一次焦点，结论不变时**不该再写一行** ——
    /// 之前 `弹窗：不动 —— 未识别到按钮词` 会每个决策拍刷一条（截图里那一屏
    /// 「国服天梯：第 N 轮」之间夹着的全是它）。正式版的做法是「只在换招时说话」，
    /// 这里照搬：结论变了必写，没变就按 20 轮心跳一次。
    popup_last_note: Option<String>,
    /// 上一条弹窗日志的同屏轮数（心跳节奏用）。
    popup_last_log_streak: u32,
    /// 右下角「下一步」快通道上一次按下的时刻。
    ///
    /// 快通道有自己的节奏（C# `MatchAction.DelayMs`：200 / 350 / 400），
    /// 不能用 `retap_after_ms`（1500）——那是给「普通重试」用的，
    /// 右下角那枚蓝键通常只闪 1~2 秒，等 1.5 秒就整段过渡白等。
    last_quick_ms: Option<u64>,
    /// 这一拍的动作是快通道给的（跳过 `retap_after_ms` 重发窗口）。
    quick_due: bool,
    /// 同一画面连续命中同一快通道理由的次数（用于 RT↔A 交替及连按 A 无效时退阶后台点击）。
    quick_repeat_reason: &'static str,
    quick_repeat_streak: u32,
    /// 手柄输入活性判定器（对应 C# `InputLivenessProbe`）。
    ///
    /// 为什么必须做：掌机 / 笔记本睡眠唤醒后 Steam Input 转发层偶发卡死，
    /// 设备全部「在线」、bot 照常按键，但游戏一个键都收不到。
    /// 旧实现只能等到页面超时抛一个技术栈，用户看到的是一句莫名其妙的错误。
    liveness: LivenessWatch,
    /// 观察循环分段耗时（对应 C# `PerfTrace`，P1-14）。
    ///
    /// 每次 `start()` 复位：上一场的平均值混进本轮，用户看「轮 480ms」会
    /// 以为是新会话变慢了，其实是上一场加载页的陈旧数据。
    perf: PerfTrace,
    /// 上一次打性能摘要的时刻（60 秒节流，对应 C# `PerfTrace` 的报盘节奏）。
    last_perf_log_ms: Option<u64>,
    /// 这一拍动作耗时（各次 `tap` 的累计），供本轮 `perf.record` 使用。
    action_ms: f64,
    /// 最近一帧的观察结果（供 GUI 的「感知」行与「当前画面」显示）。
    ///
    /// 正式版每个观察帧都会 `ScreenChanged?.Invoke(...)`（`BotEngine.cs:1929`），
    /// 由 Worker 转成 `EvScreen(summary, score, evidence)` 推给界面。Rust 这边
    /// 事件走 [`EngineIo`]，但 IO 不知道界面长什么样，所以引擎把最后一帧留在
    /// 这里，由 GUI 线程每拍读一次 —— 与 `stats()` 是同一套做法。
    last_observation: Option<Observation>,
    /// 操作无推进 / 流程循环的根因诊断器。
    flow_diag: FlowDiag,
    /// 连续处于 `Screen::Loading` 的起始时刻（用于长加载时输出「网络卡顿，请稍候」提示）。
    loading_since_ms: Option<u64>,
    /// 上一次输出加载卡顿提示的时刻（节流，避免 5 分钟宽限期内刷屏）。
    last_loading_hint_ms: Option<u64>,
    /// 上次赛中轻量像素探测的时刻（300ms 节流）。
    last_match_probe_ms: u64,
    /// 赛中候选信号唤醒后的短时加速窗口截止时刻（毫秒）。
    match_burst_until_ms: u64,
    /// 本次自动停机是否属于「非正常结束」（超时、循环停机、输入失活、抓帧/手柄失败、模块报错等）。
    /// 正常结束（`ModuleStep::Done` / 达到目标场次上限 / 用户手动 `stop()`）为 `false`。
    stop_abnormal: bool,
}

impl<I: EngineIo> Engine<I> {
    pub fn new(io: I, config: EngineConfig) -> Self {
        Self {
            io,
            session: Session::new(),
            config,
            started: None,
            last_observe_ms: 0,
            last_action: ActionKind::None,
            last_screen: Screen::Unknown,
            same_action_streak: 0,
            last_click_x: f64::NAN,
            last_click_y: f64::NAN,
            last_click_ms: 0,
            last_idle_ms: None,
            last_action_ms: 0,
            brain: None,
            brain_factory: None,
            halted: false,
            hold_since: None,
            hold_reason: None,
            last_black_log_ms: None,
            reconnect: ReconnectWatch::new(),
            last_reconnect_ms: None,
            last_reconnect_log_ms: None,
            popup_reposition: 0,
            popup_identity: None,
            popup_screen: None,
            popup_streak: 0,
            popup_last_note: None,
            popup_last_log_streak: 0,
            last_quick_ms: None,
            quick_due: false,
            quick_repeat_reason: "",
            quick_repeat_streak: 0,
            liveness: LivenessWatch::new(),
            perf: PerfTrace::new(),
            last_perf_log_ms: None,
            action_ms: 0.0,
            trace: Default::default(),
            recovery: Default::default(),
            feedback: Default::default(),
            history: Default::default(),
            ledger: Default::default(),
            ui_tracker: Default::default(),
            last_observation: None,
            flow: flow::FlowLocator::new(),
            navigation: Default::default(),
            flow_diag: FlowDiag::default(),
            loading_since_ms: None,
            last_loading_hint_ms: None,
            last_match_probe_ms: 0,
            match_burst_until_ms: 0,
            stop_abnormal: false,
        }
    }

    /// 挂上模块状态机。装上之后，决策由模块负责，`decide` 只作为兜底。
    pub fn load_history(&mut self, path: std::path::PathBuf) {
        self.history = history::History::load(path);
    }

    pub fn save_history(&mut self) {
        if let Err(err) = self.history.save() {
            self.io.log("Warn", &format!("未能保存动作统计：{err}"));
        }
    }

    /// 异常停机时自动导出最近 16 帧时序现场包（`.seq.json`），供 `--replay-seq` 离线回归复现。
    pub fn export_incident(&mut self, dir: &std::path::Path, reason: Option<&str>) -> Option<std::path::PathBuf> {
        let module = self.session.module_id().unwrap_or("unknown");
        let case = self.trace.build_incident_case(module, reason)?;
        match replay_seq::export_incident(dir, &case) {
            Ok(path) => {
                self.io.log("Info", &format!("已自动保存时序事故现场包：{}", path.display()));
                Some(path)
            }
            Err(err) => {
                self.io.log("Warn", &format!("保存时序事故现场包失败：{err}"));
                None
            }
        }
    }

    pub fn ledger(&self) -> &ledger::ResourceLedger {
        &self.ledger
    }

    pub fn set_brain(&mut self, brain: Box<dyn ModuleBrain>) {
        self.brain = Some(brain);
        self.reset_navigation();
    }

    fn invalidate_plan(&mut self) {
        if let Some(brain) = self.brain.as_mut() {
            brain.invalidate_plan();
        }
    }

    fn reset_navigation(&mut self) {
        self.recovery = Default::default();
        self.feedback = Feedback::default();
        self.ui_tracker.reset();
        self.hold_since = None;
        self.hold_reason = None;
        self.flow.reset();
        self.navigation = Default::default();
        self.flow_diag.reset();
        self.popup_identity = None;
        self.popup_screen = None;
        self.popup_streak = 0;
        self.popup_reposition = 0;
    }

    /// 注入「按模块 id 造状态机」的工厂（接力用）。
    ///
    /// 引擎自己不认识任何具体场景：`ARCH-ENGINE-KNOWLEDGE` 要求
    /// `BotEngine.cs` 里不出现场景类型，Rust 侧同理。接力发生时才需要新建
    /// 下一个模块的状态机，所以工厂必须由 GUI 侧给。
    pub fn set_brain_factory(
        &mut self,
        factory: Box<dyn FnMut(&str) -> Option<Box<dyn ModuleBrain>>>,
    ) {
        self.brain_factory = Some(factory);
    }

    /// 是否已挂状态机。
    pub fn has_brain(&self) -> bool {
        self.brain.is_some()
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// 可变会话句柄（单测里手工推进场次 / 状态用）。
    ///
    /// 刻意只给测试与引擎内部用：GUI 侧不该直接改会话状态，那等于绕过
    /// `start/stop/pause` 的状态机校验。
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    pub fn io_mut(&mut self) -> &mut I {
        &mut self.io
    }

    /// 启动会话：校验模块 id 与接力目标，进入 Running。
    pub fn start(&mut self, module_id: &str, handoff_to: Option<&str>) -> Result<(), String> {
        self.session.start(module_id, handoff_to)?;
        self.trace.reset();
        self.started = Some(Instant::now());
        // 新会话必须清掉上一轮的死状态，否则 resume 一个失败过的会话什么都不会发生。
        self.halted = false;
        self.stop_abnormal = false;
        self.ledger.reset();
        self.last_match_probe_ms = 0;
        self.match_burst_until_ms = 0;
        self.last_black_log_ms = None;
        self.reconnect.reset();
        self.last_reconnect_ms = None;
        self.last_reconnect_log_ms = None;
        self.popup_reposition = 0;
        self.popup_last_note = None;
        self.popup_last_log_streak = 0;
        self.last_quick_ms = None;
        self.quick_repeat_reason = "";
        self.quick_repeat_streak = 0;
        self.liveness.reset();
        // 上一场的分段耗时混进本轮会让用户以为「新会话变慢了」——
        // 其实是上一场加载页/结算页的陈旧数据。
        self.perf.reset();
        self.last_perf_log_ms = None;
        self.action_ms = 0.0;
        self.loading_since_ms = None;
        self.last_loading_hint_ms = None;
        self.reset_navigation();
        self.io.log(
            "Info",
            &format!("会话启动：{} · {} · {:?}", module_id, self.config.capture, self.config.pad_backend),
        );
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        self.session.pause()
    }

    pub fn resume(&mut self) -> Result<(), String> {
        self.session.resume()?;
        self.invalidate_plan();
        self.reset_navigation();
        self.io.refresh_navigation();
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        let result = self.session.stop();
        if result.is_ok() {
            self.started = None;
            // 用户手动停 → 允许下一次 start 继续跑，所以这里清 halted；
            // 顺便把「同屏同动作」的连击计数清掉，否则新会话第一拍会被
            // 上一轮遗留的 streak 直接判成「重复发键」而静默。
            self.halted = false;
            self.stop_abnormal = false;
            self.same_action_streak = 0;
            self.last_action = ActionKind::None;
            self.last_screen = Screen::Unknown;
            self.last_click_x = f64::NAN;
            self.last_click_y = f64::NAN;
            self.last_click_ms = 0;
            self.last_idle_ms = None;
            self.last_action_ms = 0;
            self.last_black_log_ms = None;
            self.reconnect.reset();
            self.last_reconnect_ms = None;
            self.last_reconnect_log_ms = None;
            self.popup_reposition = 0;
        self.popup_last_note = None;
        self.popup_last_log_streak = 0;
            self.last_quick_ms = None;
        self.quick_repeat_reason = "";
        self.quick_repeat_streak = 0;
            self.loading_since_ms = None;
            self.last_loading_hint_ms = None;
            self.liveness.reset();
            // 停止后侧栏还挂着上一次的「性能」字样，用户会以为软件还在跑。
            self.perf.reset();
            self.last_perf_log_ms = None;
            self.action_ms = 0.0;
            self.reset_navigation();
            self.io.log("Info", "会话已停止");
        }
        result
    }

    /// 是否已因失败/完成而终止（GUI 用这个决定要不要把「开始」按钮点亮）。
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// 跑一轮：观察 → 判定 → 动作。调用方按节奏反复调。
    pub fn step(&mut self) -> LoopOutcome {
        self.timed_tick(false)
    }

    /// 单步：暂停态下强行走一拍（观察 + 决策），随后继续保持暂停。
    ///
    /// 与 `step()` 的两处差别，都是为了「排障时看到它到底看到了什么」：
    /// ① 不因为暂停就早退；② 不吃 OCR 节流（用户点了就立刻要结果，不能等下一轮）。
    pub fn step_once(&mut self) -> LoopOutcome {
        self.timed_tick(true)
    }

    /// 包一层计时，把「整轮」写进分段统计。
    ///
    /// 为什么放在这里而不是 `tick` 内部：`tick` 里有十几个提前 return，
    /// 每个 return 点都要记一次就会漏掉一半（尤其是「节流跳过」这种最常见的）。
    /// 挂在外层只有一个出口，天然覆盖全部路径 —— 节流跳过的那几拍本来也不该
    /// 采样（它们没抓帧、没判定，算进「整轮」只会把平均值拉向 0）。
    fn timed_tick(&mut self, force: bool) -> LoopOutcome {
        let t0 = Instant::now();
        let outcome = self.tick(force);
        match &outcome {
            LoopOutcome::Failed(reason) => self.trace.fault(reason, &mut self.io),
            LoopOutcome::Completed(reason) if self.stop_abnormal => self.trace.fault(reason, &mut self.io),
            _ => (),
        }
        let round_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // 只有真的跑过一轮观察才采样：`tick` 因节流/暂停/已终止早退时
        // 整轮耗时接近 0，混进平均值会把「轮」这一项拉成几十毫秒的假象。
        if round_ms >= 1.0 {
            let timing = self.io.last_timing();
            self.perf.record(timing, self.action_ms, round_ms);
            let now = self.io.now_ms();
            if self
                .last_perf_log_ms
                .map_or(true, |t| now.saturating_sub(t) >= PERF_LOG_INTERVAL_MS)
            {
                self.last_perf_log_ms = Some(now);
                let line = format!("性能：{}", self.perf.describe());
                self.io.log("Debug", &line);
            }
        }
        outcome
    }

    fn tick(&mut self, force: bool) -> LoopOutcome {
        // 已经报过错 / 已完成：不再决策、不再发键、不再刷日志。
        // 这是 206 条重复「模块报错」的补丁（见字段 `halted` 的注释）。
        if self.halted {
            return LoopOutcome::Continue;
        }
        // 暂停态不动作，但仍允许 GUI 看到状态
        if !self.session.is_running() && !(force && self.session.is_paused()) {
            return LoopOutcome::Continue;
        }
        // 单步只在暂停态有意义：运行中直接走正常循环，别让人以为「单步」有额外语义。
        if force && self.session.is_running() {
            return LoopOutcome::Continue;
        }

        // 节流：不到 OcrIntervalMs 就不抓帧（比赛态用更宽的间隔，但支持轻量探针与在途 OCR 唤醒）。
        // 单步不吃节流——用户点了按钮就立刻要看到这一拍的结果。
        let now = self.io.now_ms();
        if !force {
            let vision_pending = self.io.vision_pending();
            let interval = if vision_pending {
                // 在途异步 OCR / ROI 全图回退：100ms 快速收割，避免错过同步等待后白等一整拍（2500ms）。
                self.config.ocr_interval_ms.min(100)
            } else if self.feedback.waiting() || self.flow.awaiting_confirmation() {
                self.config.ocr_interval_ms.min(240)
            } else if self.session.in_match() {
                if now < self.match_burst_until_ms {
                    self.config.ocr_interval_ms.min(250)
                } else {
                    self.config.ocr_interval_in_match_ms
                }
            } else if self.last_action.is_direction() {
                // 多步方向键导航序列（如主页 10 键归位）放宽至 250ms/步，避免 1 键/秒拖满 10 秒并触发页面超时
                self.config.ocr_interval_ms.min(250)
            } else {
                self.config.ocr_interval_ms
            };
            if now.saturating_sub(self.last_observe_ms) < interval {
                if self.session.in_match() && !vision_pending {
                    // 赛中三频调度：300ms 轻量探针（仅取帧+像素，不跑 OCR/YOLO），
                    // 一旦出现右下蓝块/遮罩/居中弹窗/跳过胶囊/草地消失立刻唤醒完整 observe()。
                    if now.saturating_sub(self.last_match_probe_ms) >= 300 {
                        self.last_match_probe_ms = now;
                        if self.io.probe_match_wake() {
                            self.match_burst_until_ms = now.saturating_add(1_500);
                        } else {
                            return LoopOutcome::Continue;
                        }
                    } else {
                        return LoopOutcome::Continue;
                    }
                } else {
                    // 非比赛页面变化并稳定后提前回读。
                    let early = now.saturating_sub(self.last_observe_ms) >= 150
                        && !self.session.in_match()
                        && self.io.ui_settled_after_action() == Some(true);
                    if !early {
                        return LoopOutcome::Continue;
                    }
                }
            }
        }
        self.last_observe_ms = now;

        let mut observation = match self.io.observe() {
            Ok(o) => o,
            Err(e) => {
                self.io.log("Error", &format!("抓帧失败：{e}"));
                self.stop_abnormal = true;
                return LoopOutcome::Failed(format!("抓帧失败：{e}"));
            }
        };

        // 这一拍的动作耗时从 0 开始累计（下面每次 `tap` 都往上加）。
        // 放在 observe 之后而不是函数开头：抓帧失败时提前 return，
        // 残留的累计值会算进下一拍，把「动作」那一项虚高。
        self.action_ms = 0.0;
        // 留着给 GUI 的「感知」行。放在 blind 判定**之前**：
        // 黑帧本身也是有用信息（「全黑帧，已暂停」），不该在界面上什么都不显示。
        if !observation.blind && observation.hold.is_none()
            && !self.feedback.accept(observation.frame_seq, self.io.frame_time_ms())
        {
            observation.hold = Some("等待动作后的新帧");
        }
        self.trace.observe(self.session.module_id().unwrap_or_default(), &observation, now, &mut self.io);
        self.last_observation = Some(observation.clone());
        if let Some(reason) = observation.hold {
            // 等待异步 OCR 复核完成不是画面跳变，绝不清空 FlowLocator 已累积的候选页面；
            // 否则 OCR > 300ms 时「非拓扑跳转 → refresh_navigation → hold → 清候选」会陷入 15 秒永久死锁。
            // 只有断流/等待后台新帧等非 OCR 阻塞才打断候选。
            if reason != "等待当前画面识别" {
                self.flow.interrupt();
            }
            if self.hold_reason != Some(reason) {
                self.hold_reason = Some(reason);
                self.io.log("Debug", &format!("[复核] {reason}，暂停输入"));
            }
            // 连续阻塞绝对计时：不同 hold 原因交替时不重置起点，防止无限绕过 45 秒保护。
            let since = *self.hold_since.get_or_insert(now);
            if now.saturating_sub(since) >= 45_000 {
                self.io.capture_frame("perception-timeout", reason);
                let _ = self.session.stop();
                self.halted = true;
                self.stop_abnormal = true;
                return LoopOutcome::Completed(format!("{reason}，45 秒未能复核，已停止操作"));
            }
            if self.recovery.review(now, since, "等待识别或新画面", &self.trace, &mut self.io) {
                self.invalidate_plan();
            }
            return LoopOutcome::Continue;
        }
        if !observation.blind { self.hold_since = None; }
        self.hold_reason = None;

        // 盲操作防护：捕获产出全黑帧 → 感知全盲，这一拍**什么都不做**。
        //
        // 正式版原文（`BotEngine.cs:512-521`）：「捕获产出全黑帧（PrintWindow 取不到
        // 屏外 D3D 内容/驱动异常/输出属主不匹配）→ 感知全盲，此时的任何『识别』都是
        // 噪声。挂起场景决策，绝不盲按：2026-10-11 用户实机，黑帧被角区探针连续判成
        // InMatch，随机按 A 把联赛主页当比赛挂机、误开新比赛、不选难度不买道具。」
        //
        // 两条都不做：① 不调 `session.observe_at` —— 黑帧的界面分类是噪声，
        // 喂给 `MatchTracker` 会让它误判「回到菜单」而关掉本场，场次跟着乱；
        // ② 不推进节流窗口之外的东西 —— 直接 return Continue，下一拍重新抓帧。
        if observation.blind {
            self.flow.interrupt();
            let since = *self.hold_since.get_or_insert(now);
            // 黑屏可能是过场，按加载超时预算，不发送探测键。
            if now.saturating_sub(since) >= self.config.loading_timeout_s.max(45).saturating_mul(1000) {
                self.halted = true;
                self.stop_abnormal = true;
                let _ = self.session.stop();
                return LoopOutcome::Completed("画面持续全黑，重建采集后仍未恢复".into());
            }
            if self.recovery.review(now, since, "等待非黑画面", &self.trace, &mut self.io) {
                self.invalidate_plan();
            }
            if self.last_black_log_ms.map_or(true, |t| now.saturating_sub(t) >= 30_000) {
                self.last_black_log_ms = Some(now);
                self.io.log("Warn", "画面全黑：已暂停操作，等待恢复（勿最小化游戏）");
            }
            return LoopOutcome::Continue;
        }
        // 这里**不能**清 `last_black_log_ms`。改之前是 `self.last_black_log_ms = None;`，
        // 意味着「盲帧 ↔ 正常帧」来回抖一下就把节流窗口重置，下一条盲帧立刻再报一条。
        // 2026-12-02 实测日志（12:40:37 / 12:40:39 / 12:40:43 … 20 条），两秒一条。
        // 正式版 `BotEngine.cs:508-512` 的 `_lastBlackLogAt` 只在报的时候写，恢复不碰它，
        // 那里同样是「30 秒内最多一条」。

        // 手柄输入活性判定（对应 C# `InputLivenessProbe`）。
        //
        // 为什么要在掉线重连之前：一个是「游戏没弹窗但我们按不进去」，
        // 一个是「游戏弹窗了要挑对按钮」。前者不判死就会一直盲按到页面超时，
        // 用户看到的是「没出错却自己停了」；后者至少还有得救。
        //
        // 放在 `check_timeout` **之前**也是刻意的：两者都以 45 秒为界，
        // 页面超时只会给一句「页面超时：xx」，而这里的提示能告诉用户
        // 「去关 Steam Input」——同样的时刻，更有用的那句话应该赢。
        let signature = self.io.liveness_signature();
        // 国服礼包码是按码批量循环「设置 ↔ 输入弹窗 ↔ 成功弹窗」的工具流程，
        // 每兑换一个码就会合法地往返一次 `确认/弹窗`；通用跨页循环停机会在第 6~10 个码误杀，
        // 且 `cn_giftcode` 内部已有独立的重试与退出上限保护，故跳过 `observe_page_recovery`。
        let is_giftcode = self.session.module_id() == Some(bot_core::catalog::ids::CN_GIFT_CODE);
        let (loop_msg, loop_recovery, in_page_progress) = if is_giftcode {
            (None, LoopRecovery::None, false)
        } else {
            self.flow_diag.observe_page_recovery(
                observation.screen,
                signature.as_deref(),
                &observation.evidence,
                now,
            )
        };
        if in_page_progress {
            self.session.note_in_page_progress(now);
        }
        if let Some(msg) = loop_msg {
            match loop_recovery {
                LoopRecovery::None => self.io.log("Warn", &msg),
                LoopRecovery::Refresh => {
                    self.io.log("Warn", &msg);
                    self.io.capture_frame("loop-recover", &msg);
                    self.feedback.reset_plan();
                    self.navigation = Default::default();
                    self.invalidate_plan();
                    self.io.refresh_navigation();
                    return LoopOutcome::Continue;
                }
                LoopRecovery::Halt => {
                    self.io.log("Error", &msg);
                    self.io.capture_frame("loop-halt", &msg);
                    let _ = self.session.stop();
                    self.halted = true;
                    self.stop_abnormal = true;
                    return LoopOutcome::Completed(msg);
                }
            }
        }
        match self.liveness.observe(signature.as_deref(), now) {
            LivenessVerdict::Idle | LivenessVerdict::Watching => {}
            LivenessVerdict::Probe => {
                if self.probe_liveness(signature.as_deref()) {
                    // 判活：页面在按键之后变了，说明输入链路是通的。
                    self.io.log(
                        "Debug",
                        "输入活性探测：按键后页面有变化，输入链路正常",
                    );
                    self.liveness.reset();
                } else if self.liveness.note_probe_dead(now) {
                    self.io.log("Error", crate::liveness::DEAD_MESSAGE);
                    let _ = self.session.stop();
                    self.halted = true;
                    self.stop_abnormal = true;
                    return LoopOutcome::Completed(crate::liveness::DEAD_MESSAGE.to_string());
                } else {
                    self.io.log(
                        "Warn",
                        "[输入自检] 首轮探测未见页面文字变化，先不停挂机：安静冷却 3 分钟后再复核一次（加载慢/长过场也会暂时不响应；若确实失活下一轮将停机）",
                    );
                }
            }
        }

        // 掉线重连弹窗：**引擎层统一拦截**，优先于一切场景逻辑。
        //
        // 正式版原文（`PopupBrain` / `BotEngine.cs:508-556`）：「掉线重连弹窗（系统级）：
        // 与服务器通讯中断时游戏自己弹出，盖在任何界面上（实机 2026-11-20 11:10：天梯巅峰赛
        // 跑到一半弹出『要重新连接吗？』和『和 实况足球 进行通讯时发生未知错误』/ 上＝取消
        // （默认焦点）、下＝重试）。场景层对此页只有『Unknown → 盲按』，而盲按 A 正好落在
        // 『取消』上 = 放弃重连，游戏随后退回标题/黑屏，挂机整夜空转。统一在引擎层拦截：
        // 向下挪一格到『重试』再 A，场内场外、所有模块都逃不掉。识别不到就不碰（绝不盲按）。」
        //
        // 三档（`ReconnectWatch`）：「文字证据（弹窗带里的标题整词 + 『重试』整词）一票通过；
        // 只有版式证据要连成两轮才动手；没证据就什么都不做。2026-11-20 15:23 实机：天梯活动页
        // 被老版『四周暗 + 中央亮』判成掉线弹窗，于是每 6 秒『下 + A』在活页面上乱点 ——
        // 单帧版式证据从此一律不按键。」
        let probe = self.io.reconnect_probe();
        match self.reconnect.observe(probe.as_ref()) {
            ReconnectVerdict::None => {}
            ReconnectVerdict::Pending => {
                if self
                    .last_reconnect_log_ms
                    .map_or(true, |t| now.saturating_sub(t) >= RECONNECT_PENDING_LOG_MS)
                {
                    self.last_reconnect_log_ms = Some(now);
                    self.io.log(
                        "Warn",
                        "[掉线重连] 画面版式像掉线弹窗，但没有文字证据：先观察一轮，暂不按键",
                    );
                }
                // 不确定就整拍挂起：既不喂场景（场景会把它当 Unknown 盲按 A），
                // 也不动任何键。
                return LoopOutcome::Continue;
            }
            ReconnectVerdict::Act => {
                self.feedback.reset_plan();
                self.invalidate_plan();
                // 按完之后至少等 2.5 秒：重连握手要好几秒，重复按键会被游戏
                // 当成连点「重试」，直接判失败（正式版 `Delay(2500)`）。
                let cooling = self
                    .last_reconnect_ms
                    .is_some_and(|t| now.saturating_sub(t) < RECONNECT_ACT_COOLDOWN_MS);
                if cooling {
                    return LoopOutcome::Continue;
                }
                if let Some(probe) = probe.as_ref() {
                    if let Some(dir) = probe.action.direction() {
                        let key = if dir { ActionKind::Up } else { ActionKind::Down };
                        if let Err(e) = self.tap_counted(key, self.config.tap_hold_ms) {
                            self.io.log("Error", &format!("发手柄失败：{e}"));
                            self.stop_abnormal = true;
                            return LoopOutcome::Failed(format!("发手柄失败：{e}"));
                        }
                        self.liveness.note_action();
                    }
                    if let Err(e) = self.tap_counted(ActionKind::Confirm, self.config.tap_hold_ms) {
                        self.io.log("Error", &format!("发手柄失败：{e}"));
                        self.stop_abnormal = true;
                        return LoopOutcome::Failed(format!("发手柄失败：{e}"));
                    }
                    self.liveness.note_action();
                    self.io.log(
                        "Warn",
                        &format!(
                            "[掉线重连] 已确认为掉线弹窗（{}），处置：{} —— {}",
                            if probe.text_evidence { "有文字证据" } else { "版式证据连成两轮" },
                            probe.action.label(),
                            probe.note
                        ),
                    );
                }
                self.last_reconnect_ms = Some(now);
                self.reconnect.reset();
                return LoopOutcome::Continue;
            }
        }

        let module = self.session.module_id().unwrap_or_default();
        let page = observation.screen;
        let weak = observation.weak_fallback
            || (page == Screen::InMatch && observation.evidence.contains("角区兜底"))
            || (page == Screen::LeaguePage && observation.evidence.contains("btn_back 兜底"));
        let location = self.flow.observe_structured(page, weak, now);
        // `CN_GIFT_CODE` 自带独立 OCR 分类器且需逐帧捕捉 1~2 秒浮动结果提示，
        // 不能在全局分类短暂抖动时被 `location.suppressed` 吞掉帧导致漏判「已使用」。
        if location.suppressed
            && !matches!(
                module,
                bot_core::catalog::ids::INTL_TRAIN_FRAMES | bot_core::catalog::ids::CN_GIFT_CODE
            )
        {
            // 不用旧位置代替新画面发键，也不把未经确认的菜单送进比赛记账。
            let since = *self.navigation.uncertain_since.get_or_insert(now);
            if now.saturating_sub(since) >= 15_000 {
                self.io.capture_frame("nav-unstable", "页面连续跳变，无法确认位置");
                let _ = self.session.stop();
                self.halted = true;
                self.stop_abnormal = true;
                return LoopOutcome::Completed("页面持续跳变 15 秒，已停止操作".into());
            }
            self.invalidate_plan();
            self.io.refresh_navigation();
            self.io.log("Debug", &format!("[导航] {} → {}，暂停发键并复核全图",
                location.position.label(), page.label()));
            return LoopOutcome::Continue;
        }
        // 在进入复核等待前撤销离开原页的计划，避免 A → 加载 → A 时复活剩余按键。
        if self.feedback.left_page(page)
            && !matches!(module, bot_core::catalog::ids::INTL_TRAIN_FRAMES | bot_core::catalog::ids::CN_GIFT_CODE)
        {
            if let Some(brain) = self.brain.as_mut() { brain.on_page_change(page); }
        }
        // 等待期间不消耗动作队列、模块轮次和弹窗重试预算。
        let verdict = self.feedback.observe(&mut self.history, module, &observation, signature.as_deref(), now);
        match verdict {
            Verdict::Wait => return LoopOutcome::Continue,
            Verdict::Review => {
                let reason = "动作未推进或画面持续变化，撤销旧计划并复核整屏";
                self.invalidate_plan();
                self.io.refresh_navigation();
                self.trace.note(reason, "review");
                self.io.log("Warn", reason);
                return LoopOutcome::Continue;
            }
            Verdict::Stop => {
                let reason = "整屏复核后仍未稳定或未推进，停止重复操作";
                self.invalidate_plan();
                self.io.capture_frame("advance-stall", reason);
                self.session.stop().ok();
                self.halted = true;
                self.stop_abnormal = true;
                return LoopOutcome::Completed(reason.into());
            }
            Verdict::Missed | Verdict::Changed | Verdict::Advanced => {
                if verdict == Verdict::Missed {
                    if let Some(next) = self.navigation.expected {
                        self.navigation.note_edge_miss(page, next);
                    }
                }
                let (text, receipt) = match verdict {
                    Verdict::Missed => ("稳定新帧未推进，重新选择动作", "unchanged"),
                    Verdict::Advanced => ("已到达预期页面", "advanced"),
                    _ => ("页面或焦点已变化，重新判断", "changed"),
                };
                self.trace.note(text, receipt);
                self.io.log("Debug", &format!("[动作回读] {} · {text}", page.label()));
            }
            Verdict::Ready => {}
        }
        if self.navigation.expected.is_none() || !matches!(page, Screen::Loading | Screen::Unknown) {
            self.navigation.uncertain_since = None;
        }
        for event in self.navigation.readback(page, now) { self.io.log("Debug", &event); }
        if !matches!(page, Screen::Loading | Screen::Unknown) && (location.changed || self.navigation.expected == Some(page)) {
            if let Some(hit) = self.navigation.arrived(page) {
                self.io.log("Debug", &format!("[导航] {}：{}", if hit { "到达下一页" } else { "落点变化，重新规划" }, page.label()));
            }
        }
        let can_prompt = module != bot_core::catalog::ids::INTL_TRAIN_FRAMES;
        let planned = navigation::route_dynamic(
            module,
            page,
            observation.words == 0 && observation.dets == 0,
            self.brain.is_some(),
            &self.history,
            self.navigation.failed_edges(),
        );
        if self.navigation.update_plan(&planned.path) {
            if let Some(desc) = planned.describe() {
                let msg = format!("[动态规划] {desc}");
                self.trace.note(&msg, "plan");
                self.io.log("Debug", &msg);
            }
        }
        let route = planned.route;

        self.note_popup_identity(page, signature.as_deref());
        if self.navigation.expected.is_some() && matches!(page, Screen::Unknown | Screen::Loading) {
            let since = *self.navigation.uncertain_since.get_or_insert(now);
            self.invalidate_plan();
            if now.saturating_sub(since) < 3000 {
                self.io.refresh_navigation();
                return LoopOutcome::Continue;
            }
            self.navigation = Default::default();
            self.io.log("Warn", "导航过渡未确认，重新定位");
        }
        if route != navigation::Route::Observe &&
            self.navigation.in_loop(page, matches!(route, navigation::Route::Move { .. })) {
            let reason = "公共导航已连续循环三次，停止重复操作";
            self.io.capture_frame("nav-loop", reason);
            let _ = self.session.stop();
            self.halted = true;
            self.stop_abnormal = true;
            return LoopOutcome::Completed(reason.into());
        }

        // 吃帧 + 推进场次状态机。
        //
        // 两个动作合并成一个入口是刻意的：`streak`/`in_match` 与「这一帧结束了一场
        // 比赛吗」必须基于**同一帧**判断。分成两次调用后，中间任何一处早退（比如
        // 页面超时）都会让两者看到不同的画面，场次就会漏计或虚高。
        let match_tick = self.session.observe_at(&observation, now);
        if match_tick.started {
            self.io.log("Info", "开始比赛（已进入比赛画面）");
        }

        // 必须先记账，再处理可能提前结束本拍的导航、发键和接力。
        // 场次记账：只在 MatchPlay 等价层（Session）里 +1
        if match_tick.ended_trusted {
            self.session.record_match(match_tick.key_match);
            self.ledger.on_match_completed();
            let stats = self.session.stats(self.started);
            self.io.report_stats(&stats);
            // 文案对齐正式版 `MatchPlay.cs:118`：一行说清「打完了什么、用了多久、
            // 累计几场、凭什么判定结束」。依据不能省 —— 场次虚高是这套脚本历史上
            // 最大的投诉，用户拿日志对账时全靠这一个词区分「真终场」和「误判」。
            self.io.log(
                "Success",
                &format!(
                    "一场比赛结束（{}用时 {}，累计 {} 场；判定依据：{}）",
                    if match_tick.key_match { "关键比赛，" } else { "" },
                    match_tick.duration_text(),
                    stats.matches_done,
                    self.session.tracker().last_end_reason().label()
                ),
            );
            if let Some(reason) = self.session.check_stop_condition(&self.config) {
                self.io.log("Info", &reason);
                let _ = self.session.stop();
                self.halted = true;
                self.stop_abnormal = false;
                return LoopOutcome::Completed(reason);
            }
        }

        // 判到「回到菜单」但本场还不到 1 分钟 —— 一律按识别误判处理，先打日志。
        //
        // 这不是降噪，是给用户看的事实：真比赛一场 6~20 分钟，60 秒内回菜单只可能是
        // 进球庆祝/回放 CG 被角区探针认成了菜单。正式版为这条踩过「21 秒的比赛被计入
        // 完成场次」，日志里必须留下痕迹，否则用户只看到场次莫名 +1。
        if match_tick.menu_close_suppressed && self.session.menu_veto_log_due(now) {
            self.io.log(
                "Warn",
                &format!(
                    "疑似误判：判到「{}」但本场才 {}（<1 分钟），不计场次",
                    observation.screen.label(),
                    match_tick.duration_text()
                ),
            );
        }

        // 超时判定优先于决策：卡住时要能自己动，而不是一直按 A。
        //
        // 两类超时的处置**必须分开**：
        // - 比赛超时：这场等太久了（正常 6~20 分钟），游戏还在跑。作废本场 +
        //   按一次 B 回菜单 + 继续挂机。用户在一场进行到一半时重启软件、或者
        //   加时/点球把真实时长顶过上限，都属于这种情况 —— 把会话停掉等于
        //   「中断过的比赛永远开不起来」，这是用户 2026-12-02 报的那个 bug。
        // - 页面超时：同一页按什么都没反应，继续跑只是空转，必须停会话。
        if let Some(kind) = self.session.check_timeout(&self.config, now) {
            // 日志与返回值都用 `message()`：`TimeoutKind` 是分类（决定处置方式），
            // 给用户看的是它自己拼好的整句。
            let text = kind.message();
            if kind.is_fatal() {
                self.io.log(
                    "Warn",
                    &format!("{text}（当前画面依据：{}）", observation.evidence),
                );
                self.io.log("Warn", "页面长时间没有变化，会话已停止");
                let _ = self.session.stop();
                // 超时也是「已经结束」，必须置 halt：否则外层每 100ms 还会进来，
                // `!is_running()` 虽然能挡住决策，但反复进出仍让看门狗与日志看起来在动。
                self.halted = true;
                self.stop_abnormal = true;
                return LoopOutcome::Completed(text);
            }

            // 比赛超时的软处置：作废本场，按一次 B 逃生，然后继续跑。
            self.io.log("Warn", &text);
            self.session.void_match(now);
            self.io.log(
                "Warn",
                "本场按超时作废（不计场次），按 B 返回菜单后继续挂机",
            );
            // 必须给一个撤离动作，否则下一帧还在比赛里，永远等不到菜单。
            // 用 B 而不是 A：国服结算页按 A 会直接进下一场信息页，B 才是「返回」。
            if let Err(e) = self.tap_counted(ActionKind::Back, self.config.tap_hold_ms) {
                self.io.log("Error", &format!("发手柄失败：{e}"));
                self.stop_abnormal = true;
                return LoopOutcome::Failed(format!("发手柄失败：{e}"));
            }
            self.session.note_void_escape(now);
            self.liveness.note_action();
            // 刚发过 B：把重发窗口与随机节奏一起按住，避免同一拍紧跟一个 A
            // 把「退出确认」当成确认掉。
            self.last_action = ActionKind::Back;
            self.same_action_streak = 0;
            self.last_action_ms = now;
            self.last_idle_ms = Some(now);
            return LoopOutcome::Continue;
        }

        let progress_at = self.session.no_progress_since();
        if progress_at != 0 && !self.session.in_match() && !self.session.tracker().active()
            && matches!(page, Screen::Unknown|Screen::MainMenu|Screen::MatchHub|Screen::LeaguePage|Screen::PointsPage)
            && self.recovery.review(now, progress_at, "菜单无进展", &self.trace, &mut self.io)
        {
            self.invalidate_plan();
            return LoopOutcome::Continue;
        }

        // 加载中网络卡顿提示：超时判定之后执行，确保自定义短超时优先于等待提示。
        // 连续加载满 20 秒首次提示「网络卡顿，请稍候」，之后每 45 秒节流提醒一次；
        // 离开加载页后自动复位，并在曾提示过卡顿时输出恢复日志。
        if observation.screen == Screen::Loading {
            let since = *self.loading_since_ms.get_or_insert(now);
            let elapsed_ms = now.saturating_sub(since);
            const FIRST_HINT_MS: u64 = 20_000;
            const REPEAT_HINT_MS: u64 = 45_000;
            let due = elapsed_ms >= FIRST_HINT_MS
                && self
                    .last_loading_hint_ms
                    .map_or(true, |t| now.saturating_sub(t) >= REPEAT_HINT_MS);
            if due {
                self.last_loading_hint_ms = Some(now);
                self.io.log(
                    "Warn",
                    &format!(
                        "[加载] 网络卡顿，请稍候…（已加载 {} 秒，最长宽限 {} 秒）",
                        elapsed_ms / 1000,
                        self.config.loading_timeout_s
                    ),
                );
            }
        } else {
            if self.last_loading_hint_ms.take().is_some() {
                self.io.log("Info", "[加载] 画面已恢复，继续挂机");
            }
            self.loading_since_ms = None;
        }

        // 作废后的补按：第一下 B 被过场/回放吞掉时，画面还停在比赛里。
        // 这个时候比赛计时被 `match_voided` 压住了，不补按就是**静默卡死**
        // （比原来的「每半小时超时一次」更糟）。每 8 秒补一下，最多 15 次。
        if self.session.void_escape_due(now) {
            match self.tap_counted(ActionKind::Back, self.config.tap_hold_ms) {
                Ok(()) => {
                    let tries = self.session.note_void_escape(now);
                    self.io.log(
                        "Debug",
                        &format!("本场已作废但仍在比赛内：补按 B 第 {tries} 次促其回菜单"),
                    );
                    self.liveness.note_action();
                    self.last_action = ActionKind::Back;
                    self.same_action_streak = 0;
                    self.last_action_ms = now;
                    self.last_idle_ms = Some(now);
                }
                Err(e) => {
                    self.io.log("Error", &format!("发手柄失败：{e}"));
                    self.stop_abnormal = true;
                    return LoopOutcome::Failed(format!("发手柄失败：{e}"));
                }
            }
            return LoopOutcome::Continue;
        }

        // 弹窗焦点决策**不抢先**：正式版里它是共享决策 `MatchBrain.Decide` 的
        // `case Popup:` 分支内的一次细化（`PopupBrain.Decide`），场景层仍然在前
        // —— 国服「奖励已发放至收件箱」那类弹窗必须由 `cn_reward` 先接住，
        // 引擎抢先按 A 会把它当普通弹窗关掉，奖励就没了。
        //
        // 所以这里只在「屏是 Popup、且模块/共享决策给出的就是直接 A」时才接管，
        // 把「直接 A」细化成「按上下关系挪一格再 A」。
        //
        // 与正式版一致的两条退路：
        //   ① 挪格两轮画面还不变（`CONFIRM_REPOSITION_ROUNDS`）→ 退回「直接 A」。
        //      有些页面的高光框是入场动画，挪格反而离目标更远。
        //   ② streak ≥ `CONFIRM_ESCAPE_STREAK` 且每 5 轮 → B 逃生（A 永不生效的
        //      RT 型页面，一直按 A 只会空转到页面超时）。
        if !observation.screen.is_popup_like() {
            self.popup_reposition = 0;
            self.popup_last_note = None;
            self.popup_last_log_streak = 0;
        }
        // 为什么模块优先：共享 `decide` 只认「界面形态」，它能做的是
        // 「弹窗确认 / 结算连按 / 主页开赛」这类通用推进；
        // 而「周活动的挑战清单要不要重进」「种马要不要继续买」只有模块自己知道。
        let mut side_effect_acted = false;
        let mut menu_input = None;
        let mut module_submitted_action: Option<ActionKind> = None;
        let mut allow_idle = self.brain.is_none() && route == navigation::Route::Scenario;
        self.quick_due = false;
        // 赛中推进提示先于普通业务动作，冷却期间同样占用本拍。
        // 比赛上下文内若弹出「下一步/继续/跳过」覆盖层被归为 `HasConfirm` 且未命中多键弹窗焦点时，
        // 同样立即走快通道按 A（避免右下角 y>0.92 按钮落在 `popup::find_buttons` 范围外导致干等）。
        let buying_items = self.brain.as_ref().is_some_and(|brain| brain.handles_item_prompts());
        let hint = if can_prompt && !buying_items
            && (page == Screen::InMatch
                || (page == Screen::HasConfirm && self.session.in_match()))
        {
            self.io.quick_hint()
        } else { None };
        if hint.is_none() || self.last_screen != page {
            self.quick_repeat_reason = "";
            self.quick_repeat_streak = 0;
        }
        // 只接管明确识别的普通弹窗，付款、购买和关键比赛保留独立策略。
        // 国服部分单键确认弹窗（如我的联赛「挑战失败 + 确定」）不响应手柄 A/B，
        // 若 `popup_priority` 连续 3 轮未能关掉则交还控制权给国服模块走后台鼠标点击退阶。
        let cn_popup_yield = self
            .session
            .module_id()
            .is_some_and(|m| m.starts_with("cn"))
            && self.brain.is_some()
            && self.popup_streak >= 3;
        let cn_giftcode_dialog =
            self.session.module_id() == Some(bot_core::catalog::ids::CN_GIFT_CODE)
                && self.io.ocr_result().is_some_and(|ocr| {
                    let joined: String = ocr.words.iter().map(|w| w.text.as_str()).collect();
                    [
                        "礼包码",
                        "禮包碼",
                        "请使用键盘",
                        "键盘输入",
                        "粘贴",
                        "粘貼",
                        "兑换",
                        "兌換",
                        "使用成功",
                        "请前往收件箱",
                        "請前往收件箱",
                        "请重新输入",
                        "請重新輸入",
                        "礼包码不存在",
                        "礼包码已失效",
                    ]
                    .iter()
                    .any(|kw| joined.contains(kw))
                });
        let ladder_mode_dialog = page == Screen::HasConfirm
            && self.session.module_id() == Some(bot_core::catalog::ids::CN_DAILY)
            && self.brain.is_some()
            && self.io.ocr_result().is_some_and(|ocr| {
                bot_vision::popup::is_ladder_mode_dialog(ocr.words.iter().map(|w| w.text.as_str()))
            });
        // 获得弹窗必须先由购买模块确认交易并扣减配额，不能被通用 OK 抢先关闭。
        let stud_transaction = page == Screen::HasConfirm
            && self.session.module_id() == Some(bot_core::catalog::ids::INTL_STUD_BUY)
            && self.brain.is_some()
            && self.io.ocr_result().is_some_and(|ocr| {
                let text: String = ocr.words.iter().map(|w| w.text.as_str()).collect();
                text.contains("付款确认") || (text.contains("获得") && text.to_ascii_uppercase().contains("OK"))
            });
        // 联赛物品列表或付款框误分类为通用确认时，先由购买流程核验。
        let league_item_prompt = page == Screen::HasConfirm
            && matches!(self.session.module_id(), Some(bot_core::catalog::ids::INTL_LEAGUE
                | bot_core::catalog::ids::CN_MY_LEAGUE | bot_core::catalog::ids::CN_SWAP_TEST))
            && self.brain.is_some()
            && self.io.ocr_result().is_some_and(|ocr| {
                let text: String = ocr.words.iter().map(|w| w.text.as_str()).collect();
                ["我的联赛物品", "使用物品", "消耗我的联赛积分", "覆盖"]
                    .iter().any(|word| text.contains(word))
            });
        let popup = if page == Screen::HasConfirm && can_prompt && !cn_popup_yield && !stud_transaction
            && !cn_giftcode_dialog && !ladder_mode_dialog && !league_item_prompt && !buying_items
        {
            self.io.popup_probe()
        } else { None };
        let popup_priority = popup.as_ref().is_some_and(|p| p.action != PopupAction::None);
        // 公共导航或弹窗接管时场景看不见换页，回到同页也不能续发旧计划。
        if popup_priority || hint.is_some() || route != navigation::Route::Scenario {
            self.invalidate_plan();
        }
        let mut decision = if popup_priority {
            allow_idle = false;
            Decision { action: ActionKind::Confirm, match_finished: false, key_match: false,
                reason: "优先处理已识别弹窗".into() }
        } else if let Some(hint) = hint {
            allow_idle = false;
            let (dec, clicked) = self.match_prompt(hint, now);
            if clicked {
                side_effect_acted = true;
            }
            dec
        } else if let navigation::Route::Move { action, next, goal } = route {
            if self.navigation.sent >= 3 && now.saturating_sub(self.last_action_ms) >= self.config.retap_after_ms {
                if self.navigation.allow_stall_review() {
                    let reason = format!("导航停滞：{} 已尝试 3 次，预期进入{}；先强制整屏复核再判定", page.label(), next.label());
                    self.io.capture_frame("nav-review", &reason);
                    self.io.log("Warn", &reason);
                    self.io.refresh_navigation();
                    return LoopOutcome::Continue;
                }
                let reason = format!("导航停滞：{} 已尝试 3 次，强制复核后仍未进入{}，停止操作", page.label(), next.label());
                self.io.capture_frame("nav-stall", &reason);
                self.io.log("Warn", &reason);
                let _ = self.session.stop();
                self.halted = true;
                self.stop_abnormal = true;
                return LoopOutcome::Completed(reason);
            }
            decide::Decision { action, match_finished: false, key_match: false,
                reason: format!("导航：{} → {}，目标{}", page.label(), next.label(), goal.label()) }
        } else if route == navigation::Route::Observe {
            if page == Screen::Unknown && self.session.streak() <= 2 {
                self.io.refresh_navigation();
                return LoopOutcome::Continue;
            }
            decide::Decision { action: ActionKind::None, match_finished: false, key_match: false, reason: "等待页面证据".into() }
        } else if let Some(brain) = self.brain.as_mut() {
            let ocr = self.io.ocr_result().unwrap_or_default();
            let dets = self.io.det_boxes().to_vec();
            self.ledger.observe_ocr(&ocr, now);
            let tracked_ui = self
                .ui_tracker
                .observe(page, ui_fusion::UiScene::from_snapshot(&ocr, &dets));
            // 控件级跨帧追踪安全护栏：连续 ≥2 帧确认出现高风险弹窗（付款/购买/兑换/签下）时，
            // 屏蔽动态推进评分，防止在弹窗覆盖期间继续按推进键或点击。
            let blocked_by_stable_danger_dialog = tracked_ui
                .dialogs
                .iter()
                .any(|d| d.is_dangerous && d.stable_frames >= 2);
            // 像素只借不取：`preview_frame()` 是 `take`，这拍被模块拿去跑探针，
            // 右栏就等于少了一帧画面（用户会看到闪黑）。
            let pixels = self.io.frame_bgra();
            let frame = ModuleFrame {
                advance: if blocked_by_stable_danger_dialog {
                    None
                } else {
                    self.feedback.advice(&self.history, self.session.module_id().unwrap_or_default(), page)
                },
                tracked_ui: Some(&tracked_ui),
                known_points: self.ledger.fresh_points(now, 10 * 60 * 1000),
                screen: observation.screen,
                ocr: &ocr,
                streak: self.session.streak(),
                // 模块看到的是**本模块自己的**场次（扣掉接力基线）：
                // 接力过去的模块如果拿到全程累计，配了「N 场后停」就会第一拍就 Done。
                matches_done: self.session.module_matches_done(),
                key_matches: self.session.module_key_matches(),
                frame: pixels,
                dets: &dets,
            };
            let step = brain.step(&frame);
            allow_idle = matches!(step, ModuleStep::Yield);
            // 模块攒下的副作用（日志 / 存帧）在这里落地。
            //
            // 为什么不让模块直接调 io：`Scenario` 必须能在**不接任何设备**的单测里跑，
            // 一旦它持有 `&mut dyn EngineIo`，那 40 多个状态机单测就全要造假 IO。
            // 副作用收集还带来一个好处：本拍写盘失败也只是丢一张样本，不会打断会话。
            for effect in brain.take_effects() {
                match effect {
                    SideEffect::Log { level, text } => {
                        if matches!(level,"Info"|"Warn"|"Error"|"Success") {
                            self.trace.note(&text, "step");
                        }
                        self.io.log(level, &text);
                    }
                    SideEffect::Capture { tag, reason } => self.io.capture_frame(&tag, &reason),
                    // 场景主动请求下一帧核验，需保留前一帧的候选证据。
                    SideEffect::RefreshNavigation => self.io.refresh_navigation(),
                    SideEffect::BatchItemCompleted => {
                        self.flow_diag.reset();
                        self.session.note_in_page_progress(now);
                    }
                    SideEffect::Click {
                        x,
                        y,
                        hold_ms,
                        foreground,
                    } => {
                        // 点击去重：同坐标在 `retap_after_ms` 内只点一次。
                        //
                        // 为什么必须去重：模块是每帧都跑的，而「点一下卡片」这件事
                        // 需要 1~3 秒游戏才切换画面（load 图 + 服务器往返）。不去重
                        // 的话一张卡会被连点十几次 —— 国服前端会把第二次点击当成
                        // 「再进一层」，于是流程直接跑飞（实测：连点主界面卡片会进
                        // 到二级菜单并在那里一直点）。
                        //
                        // 阈值复用 `retap_after_ms`（默认 1500ms），与手柄重发窗口
                        // 同一套语义：界面该变了就允许再点，没变就等。
                        let same_point = (self.last_click_x - x).abs() < 1e-3
                            && (self.last_click_y - y).abs() < 1e-3;
                        let due = !same_point
                            || now.saturating_sub(self.last_click_ms) >= self.config.retap_after_ms;
                        if due {
                            let at = self.io.clock_ms().unwrap_or(now);
                            let click = self.io.click_norm_mode(x, y, hold_ms, foreground);
                            let end = self.io.clock_ms().unwrap_or(at);
                            self.trace.input(&format!("点击 {x:.3},{y:.3}"), click.is_ok(), at, end, &mut self.io);
                            if let Err(e) = click {
                                self.io
                                    .log("Warn", &format!("点击 ({x:.3},{y:.3}) 失败：{e}"));
                            } else {
                                menu_input = Some(Input::Click);
                                self.last_click_ms = now;
                                let ev_short = FlowDiag::short_key(&observation.evidence, 32);
                                self.io.log(
                                    "Debug",
                                    &format!(
                                        "[检测] 画面「{}」{}，动作：🖱点击({x:.3},{y:.3})",
                                        observation.screen.label(),
                                        if ev_short.is_empty() {
                                            String::new()
                                        } else {
                                            format!("({ev_short})")
                                        }
                                    ),
                                );
                                side_effect_acted = true;
                                self.navigation.record(page, "点击", now);
                                let detail = format!("后台点击({x:.3},{y:.3})");
                                if let Some(warn) = self.flow_diag.note_input(
                                    InputChannel::BackgroundClick,
                                    &detail,
                                    observation.screen,
                                    &observation.evidence,
                                    now,
                                ) {
                                    self.io.log("Warn", &warn);
                                }
                                // 仅在点击真实成功时更新坐标去重缓存（PR-01：失败不污染去重状态）
                                self.last_click_x = x;
                                self.last_click_y = y;
                            }
                        }
                    }
                    SideEffect::KeyPress { vk, hold_ms } => {
                        // 不参与点击去重：键盘按键的语义是「一次明确的按键」，
                        // 模块自己决定这一拍要不要按（国服的「C 下一步」是单发）。
                        if let Err(e) = self.io.key_press(vk, hold_ms) {
                            self.io
                                .log("Warn", &format!("后台键盘 vk=0x{vk:02X} 失败：{e}"));
                        } else {
                            self.liveness.note_action();
                            let key_icon = format_keyboard_vk(vk);
                            let ev_short = FlowDiag::short_key(&observation.evidence, 32);
                            self.io.log(
                                "Debug",
                                &format!(
                                    "[检测] 画面「{}」{}，动作：{key_icon}",
                                    observation.screen.label(),
                                    if ev_short.is_empty() {
                                        String::new()
                                    } else {
                                        format!("({ev_short})")
                                    }
                                ),
                            );
                            side_effect_acted = true;
                            menu_input = Some(Input::Other);
                            self.navigation.record(page, &key_icon, now);
                            let detail = format!("后台键盘 {key_icon}");
                            if let Some(warn) = self.flow_diag.note_input(
                                InputChannel::Keyboard,
                                &detail,
                                observation.screen,
                                &observation.evidence,
                                now,
                            ) {
                                self.io.log("Warn", &warn);
                            }
                        }
                    }
                    SideEffect::Scroll { x, y, delta } => {
                        if let Err(e) = self.io.scroll_norm(x, y, delta) {
                            self.io
                                .log("Warn", &format!("滚轮 ({x:.3},{y:.3}) delta={delta} 失败：{e}"));
                        } else {
                            self.liveness.note_action();
                            side_effect_acted = true;
                            menu_input = Some(Input::Other);
                            self.navigation.record(page, "滚轮", now);
                        }
                    }
                    SideEffect::SetClipboard(text) => {
                        if let Err(e) = self.io.set_clipboard(&text) {
                            self.io
                                .log("Warn", &format!("写入系统剪贴板失败：{e}"));
                        }
                    }
                    SideEffect::RestartGame => {
                        // 作废当前场次（绝不能把重启后回到主页算成「一场比赛结束」），
                        // 再由 IO 杀进程重拉游戏并重绑新窗口句柄。
                        self.feedback.reset_plan();
                        self.session.void_match(now);
                        self.liveness.reset();
                        self.reconnect.reset();
                        self.flow.reset();
                        self.navigation = Default::default();
                        self.flow_diag.reset();
                        match self.io.restart_game() {
                            Ok(ok) => {
                                brain.on_game_restarted(ok);
                                if !ok {
                                    self.io.log(
                                        "Warn",
                                        "重启游戏后暂未绑到新窗口，将等待窗口就绪",
                                    );
                                }
                            }
                            Err(e) => {
                                self.io.log("Error", &format!("重启游戏失败：{e}"));
                                brain.on_game_restarted(false);
                            }
                        }
                        return LoopOutcome::Continue;
                    }
                }
            }
            match step {
                ModuleStep::Done(reason) => {
                    self.io.log("Info", &format!("模块完成：{reason}"));
                    // 模块干完了：配了接力就换模块继续跑，否则停会话。
                    //
                    // 正式版原文（`BotEngine.cs:720-734`）：「全部完成 → 接力
                    // 「{next.Name}」继续挂机（同一会话，场次从 0 重新计数）」。
                    // 用户 2026-11-28 的要求是「周活动刷完接着挂我的联赛」，
                    // 若这里直接 `stop()`，接力配置等于没有。
                    let target = self.session.handoff_to().map(|s| s.to_string());
                    if let Some(target) = target {
                        let next = match self.brain_factory.as_mut() {
                            Some(f) => f(&target),
                            None => None,
                        };
                        match next {
                            Some(brain) => {
                                let name = bot_core::catalog::find(&target)
                                    .map(|m| m.name)
                                    .unwrap_or(target.as_str());
                                match self.session.hand_off(&target) {
                                    Ok(()) => {
                                        let limits = brain.match_limits();
                                        self.config.stop_after_matches = limits.matches;
                                        self.config.stop_after_key_matches = limits.key_matches;
                                        self.brain = Some(brain);
                                        // 换模块后必须清掉「同动作连续几拍」与
                                        // 「上次动作」——新模块的第一拍不该被
                                        // 旧模块的最后一次按键压住。
                                        self.last_action = ActionKind::None;
                                        self.same_action_streak = 0;
                                        self.last_action_ms = 0;
                                        self.last_idle_ms = None;
                                        self.last_quick_ms = None;
        self.quick_repeat_reason = "";
        self.quick_repeat_streak = 0;
                                        self.last_click_ms = 0;
                                        self.last_click_x = f64::NAN;
                                        self.last_click_y = f64::NAN;
                                        self.reconnect.reset();
                                        self.popup_reposition = 0;
        self.popup_last_note = None;
        self.popup_last_log_streak = 0;
                                        self.liveness.reset();
                                        self.reset_navigation();
                                        self.io.log(
                                            "Success",
                                            &format!(
                                                "{reason} → 接力「{name}」继续挂机\
                                                 （同一会话，本模块场次从 0 重新计数）"
                                            ),
                                        );
                                        return LoopOutcome::Continue;
                                    }
                                    Err(e) => {
                                        self.io
                                            .log("Warn", &format!("接力「{target}」失败：{e}"));
                                    }
                                }
                            }
                            None => {
                                self.io.log(
                                    "Warn",
                                    &format!("接力目标「{target}」没有状态机，改为停止挂机"),
                                );
                            }
                        }
                    }
                    let _ = self.session.stop();
                    self.halted = true;
                    self.stop_abnormal = false;
                    return LoopOutcome::Completed(reason);
                }
                ModuleStep::Error(e) => {
                    self.io.log("Error", &format!("模块报错：{e}"));
                    // 停会话 + 置 halt：不置的话下一拍模块会返回同一个 Error，
                    // 每 100ms 一条，几十秒就把日志刷满（实测 206 条）。
                    let _ = self.session.stop();
                    self.halted = true;
                    self.stop_abnormal = true;
                    return LoopOutcome::Failed(e);
                }
                other => {
                    let action = other.to_action();
                    if action != ActionKind::None {
                        module_submitted_action = Some(action);
                    }
                    // 场次记账由**引擎**判定，不由模块上报。
                    //
                    // 这是 AGENTS.md `ARCH-MATCHPLAY-OWNED` 的要求：模块里出现
                    // 「MatchesDone++」是违规——模块不知道自己是不是真的打完了
                    // （可能只是进了详情页又退回）。
                    //
                    // 判据交给 `MatchTracker`（对应正式版 `MatchSessionTracker`），
                    // 它把「见到终场页 / 回到菜单 / 5 分钟无比赛特征」三种收尾分开，
                    // 并且只有前两种算可信。旧的「上一帧 InMatch 且这一帧 ResultConfirm」
                    // 会在角区误判时重复计数（正式版实测：完成场次 76、游戏战绩 29 场）。
                    decide::Decision {
                        action,
                        match_finished: match_tick.ended_trusted,
                        key_match: match_tick.key_match,
                        reason: format!("模块决策：{action:?}"),
                    }
                }
            }
        } else {
            decide::decide_with(
                observation.screen,
                &observation.evidence,
                self.session.streak(),
                self.session.in_match(),
                self.config.result_a_key_count,
            )
        };

        if side_effect_acted {
            decision.action = ActionKind::None;
        } else if !buying_items && !(observation.screen == Screen::PaymentConfirmDialog
            && self.session.module_id() == Some(bot_core::catalog::ids::INTL_STUD_BUY)
            && module_submitted_action.is_some())
        {
            self.refine_popup(&mut decision, observation.screen, popup);
        }

        self.trace.detail(&decision.reason);
        if let Some(submitted) = module_submitted_action {
            if decision.action != submitted {
                self.trace.note(&format!("取消旧动作 {submitted:?}，焦点或页面已变化"),"invalidated");
                if let Some(brain) = self.brain.as_mut() {
                    brain.on_action_receipt(submitted, ActionReceipt::Invalidated);
                }
                module_submitted_action = None;
            }
        }

        if decision.action != ActionKind::None {
            // 同一界面上重复同一个动作只在**必要时**重发：
            //
            // 1. 第一次必发；
            // 2. 之后要等「重发窗口」——按键没生效（界面没变）时，
            //    隔 `retap_after_ms` 再补一次，而不是每帧狂按；
            // 3. 界面变了立刻允许再发。
            //
            // 为什么不能每帧发：真实游戏里同一个按钮连按，第二次常被当成
            // 「再点一次」——会进二级菜单、重复开赛、或在弹窗上连点跳过奖励。
            // 为什么又不能只发一次：按键被吞（手柄丢帧）时界面永远不动，
            // 会话就卡死到页面超时。所以留一个迟到的重试窗口。
            let same_as_last =
                self.last_action == decision.action && self.last_screen == observation.screen;
            let repeat = if same_as_last { self.same_action_streak + 1 } else { 1 };

            // 方向键**不受重发窗口限制**：它的语义就是「连续按多次移动多格」。
            // 如果按同一套抑制规则，光标只会动一格就停，永远选不到第 3 项。
            //
            // 代价：方向键会每帧都发。这是可接受的——D-pad 移动是幂等的，
            // 按住就是持续移动，游戏本身也是这么处理的。
            let due = if self.quick_due {
                // 快通道自带节奏（`last_quick_ms` + `hold_ms`）已经判过一次了，
                // 再套 `retap_after_ms`（1500）等于把 200/350/400 直接作废。
                true
            } else if decision.action.is_direction() {
                true
            } else if !same_as_last {
                true
            } else {
                now.saturating_sub(self.last_action_ms) >= self.config.retap_after_ms
            };

            if due {
                if let Err(e) = self.send_action(decision.action) {
                    if let Some(submitted) = module_submitted_action.take() {
                        if let Some(brain) = self.brain.as_mut() {
                            brain.on_action_receipt(submitted, ActionReceipt::Failed);
                        }
                    }
                    let msg = format!("发手柄失败：{e}");
                    self.io.log("Error", &msg);
                    self.stop_abnormal = true;
                    return LoopOutcome::Failed(msg);
                }
                if let Some(submitted) = module_submitted_action.take() {
                    if let Some(brain) = self.brain.as_mut() {
                        brain.on_action_receipt(submitted, ActionReceipt::Sent);
                    }
                }
                if let navigation::Route::Move { next, .. } = route {
                    self.navigation.sent(next);
                    self.io.log("Debug", &decision.reason);
                }
                menu_input = Some(Input::Key(decision.action));
                self.session.note_action(decision.action);
                self.liveness.note_action();
                self.last_action_ms = now;
                let pad_icon = format_gamepad_action(decision.action);
                self.navigation.record(page, &pad_icon, now);
                let ev_short = FlowDiag::short_key(&observation.evidence, 32);
                self.io.log(
                    "Debug",
                    &format!(
                        "[检测] 画面「{}」{}，动作：{pad_icon}",
                        observation.screen.label(),
                        if ev_short.is_empty() {
                            String::new()
                        } else {
                            format!("({ev_short})")
                        }
                    ),
                );
                if !decision.action.is_direction() {
                    let detail = format!("手柄 {pad_icon}");
                    if let Some(warn) = self.flow_diag.note_input(
                        InputChannel::Gamepad,
                        &detail,
                        observation.screen,
                        &observation.evidence,
                        now,
                    ) {
                        self.io.log("Warn", &warn);
                        self.io.capture_frame("input-stall", &warn);
                    }
                }
            } else if let Some(submitted) = module_submitted_action.take() {
                self.trace.note(&format!("等待按键间隔，暂缓 {submitted:?}"), "deferred");
                if let Some(brain) = self.brain.as_mut() {
                    brain.on_action_receipt(submitted, ActionReceipt::Deferred);
                }
            }

            self.last_action = decision.action;
            self.same_action_streak = repeat;
        }

        // 比赛内挂机节奏（对应正式版 `MatchPlay.IdleTapAsync`）。
        //
        // 为什么必须做：从判到 InMatch 到终场页有 6~20 分钟，全程零输入会被游戏的
        // 「零输入判定」踢出去，也拿不到任何成就。正式版为此在 `MatchPlay` 里做了
        // 一份共享实现，因为「此前 5 个模块各抄一份，漏改就是场次虚高/漏计」。
        //
        // 只在「比赛内 + 本帧没有别的动作」时点：有其他动作说明模块正在推进某个
        // 页面，此时插一个随机 A/RT 会打断它（国服结算页的确认按钮就会被打偏）。
        if allow_idle && !side_effect_acted && decision.action == ActionKind::None {
            if let Some((idle_action, wait_ms)) =
                self.session
                    .idle_tap(&self.config, observation.screen, now, self.last_idle_ms)
            {
                if let Err(e) = self.tap_counted(idle_action, self.config.tap_hold_ms) {
                    self.io.log("Error", &format!("发手柄失败：{e}"));
                    self.stop_abnormal = true;
                    return LoopOutcome::Failed(format!("发手柄失败：{e}"));
                }
                self.last_idle_ms = Some(now);
                self.liveness.note_action();
                if self.session.idle_log_due(now) {
                    self.io.log(
                        "Debug",
                        &format!(
                            "比赛挂机中：按用户节奏随机点击 {}（{:.1}s 间隔）",
                            if self.config.idle_use_trigger { "RT" } else { "A" },
                            wait_ms as f64 / 1000.0
                        ),
                    );
                }
            }
        }

        // `last_screen` 必须**每帧**更新，不能只在发动作时更新。
        //
        // 原因：比赛内状态机不按键（`ActionKind::None`），如果只在发动作时记录界面，
        // 「上一帧在比赛内」这个事实就永远记不下来——于是
        // 「比赛 → 结算」的场次判定永远不成立，场次永远是 0。
        // 这个 bug 是 `--selftest` 端到端跑出来的，单测覆盖不到。
        if let Some(input) = menu_input {
            let next = match route {
                navigation::Route::Move { next, .. } => Some(next),
                _ => None,
            };
            self.feedback.submitted(&self.history, self.session.module_id().unwrap_or_default(),
                input, next, self.io.clock_ms().unwrap_or(now));
        }
        self.last_screen = observation.screen;

        LoopOutcome::Continue
    }

    /// 发一个键，并把耗时累计到本拍的「动作」项。
    ///
    /// 为什么要包一层而不是在 `observe` 里估：正式版 `PerfTrace.ActionMs`
    /// 统计的是「场景在一轮里花在 Pad 上的累计时间」，而虚拟手柄的一次
    /// `tap` 要等按下、保持、抬起、再等 gap，实机 200~400ms 很常见 ——
    /// 这一段常常是整轮里最大的一块，估出来就失去了「谁慢」的意义。
    fn tap_counted(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        let t0 = Instant::now();
        let start = self.io.clock_ms().unwrap_or(self.last_observe_ms);
        let out = self.io.tap(action, hold_ms);
        let end = self.io.clock_ms().unwrap_or(start);
        self.trace.input(format_gamepad_action(action), out.is_ok(), start, end, &mut self.io);
        self.action_ms += t0.elapsed().as_secs_f64() * 1000.0;
        out
    }

    /// 跟踪弹窗内容身份：同屏换弹窗时重置等待轮数和焦点复核计数。
    ///
    /// 只用 OCR 文字指纹判断身份，不拿焦点结论当身份 —— 同一个弹窗里焦点
    /// 挪动会让结论来回变，若据此重置等待，B 逃生等保护会被永久绕过。
    /// 读不到指纹时保留旧身份、继续累计等待（宁可不重置，也不放松保护）。
    fn note_popup_identity(&mut self, screen: Screen, signature: Option<&str>) {
        if !screen.is_popup_like() {
            self.popup_identity = None;
            self.popup_screen = None;
            self.popup_streak = 0;
            self.popup_reposition = 0;
            self.popup_last_note = None;
            self.popup_last_log_streak = 0;
            return;
        }
        let content = signature.filter(|s| !s.trim().is_empty());
        let screen_changed = self.popup_screen != Some(screen);
        let identity_changed = matches!(
            (self.popup_identity.as_deref(), content),
            (Some(old), Some(new)) if old != new
        );
        if screen_changed || identity_changed {
            self.popup_identity = None;
            self.popup_streak = 1;
            self.popup_reposition = 0;
            self.popup_last_note = None;
            self.popup_last_log_streak = 0;
            if identity_changed && !screen_changed {
                self.io.log("Info", "弹窗：内容已切换，重置等待与焦点复核");
            }
        } else {
            self.popup_streak = self.popup_streak.saturating_add(1).max(1);
        }
        self.popup_screen = Some(screen);
        if let Some(content) = content {
            self.popup_identity = Some(content.to_owned());
        }
    }

    /// 把「直接 A」细化成「按上下关系挪一格再 A」（对应 C# `PopupBrain.Decide`）。
    ///
    /// **只在**屏是 `Popup` 且当前决策已经是「直接确认」时才动手 —— 模块若给了
    /// 别的动作（比如 `cn_reward` 的点击/RT），一律不碰。正式版也是这个位置：
    /// `MatchBrain.Decide` 的 `case Popup:` 里调一次 `PopupBrain.Decide`，改的只是
    /// 那一句「按 A」的细节，不改「要不要按」。
    fn refine_popup(&mut self, decision: &mut Decision, screen: Screen, popup: Option<PopupProbe>) {
        // 若上一拍刚由模块显式发出方向键定位（如「上×2 → A」），不再用通用弹窗高光探针
        // 改写模块紧跟的 `Confirm`，避免把已经移到目标项的焦点重新挪回「取消」。
        if !screen.is_popup_like()
            || decision.action != ActionKind::Confirm
            || (self.last_action.is_direction() && popup.is_none())
        {
            self.popup_reposition = 0;
            self.popup_last_note = None;
            self.popup_last_log_streak = 0;
            return;
        }
        // A 永不生效的 RT 型页面：30 轮后每 5 轮按一次 B 逃生（`PeriodicBackAction`）。
        // 这条要在焦点判定**之前**，因为那时按什么都不重要了，先脱身。
        // ★比赛内（`self.session.in_match()`）绝不把 A 改写成 B（B 在比赛中是铲球/取消键）。
        let streak = self.popup_streak.max(1);
        if !self.session.in_match() && decide::popup_escape_due(streak) {
            decision.action = ActionKind::Back;
            self.log_popup_change(streak, format!("久按无效（{streak} 轮），B 逃生"), "Info");
            return;
        }
        let probe = if screen == Screen::HasConfirm { popup } else { self.io.popup_probe() };
        let (action, note) = match probe {
            Some(p) => (p.action, p.note),
            None => (
                PopupAction::PressConfirm,
                "没读到焦点（无像素帧或读不出高光）→ 直接 A".to_string(),
            ),
        };
        // 挪格两次画面还不变 → 退回「直接 A」。
        //
        // 用同屏轮数当「画面没变」的判据：streak 只在界面不变时累加，
        // 换了画面它就归 1，所以「挪了两轮还在同一屏」正好等价于「没效果」。
        let repositioning =
            matches!(action, PopupAction::UpThenConfirm | PopupAction::DownThenConfirm);
        if repositioning {
            self.popup_reposition = self.popup_reposition.saturating_add(1);
            if self.popup_reposition > decide::CONFIRM_REPOSITION_ROUNDS {
                self.popup_reposition = 0;
                self.log_popup_change(
                    streak,
                    format!(
                        "高光挪格 {} 轮以上画面未变，改用直接 A（原判：{note}）",
                        decide::CONFIRM_REPOSITION_ROUNDS
                    ),
                    "Warn",
                );
                return;
            }
        } else {
            self.popup_reposition = 0;
        }
        // 只在**结论变了**或**很久没说话**时才写一行。
        //
        // 正式版 `PopupBrain.Decide` 是同一条路子：它返回「按哪个键」，
        // 打不打日志由上层按「这一拍结论是否与上一拍相同」决定。不这么做的话，
        // 一个 20 秒没按钮词的弹窗会刷出 20 多条一模一样的「弹窗：不动」。
        // 弹窗「不动」（未识别到按钮词/无像素帧）属于高频无意义流水，只记 Debug 落盘、不刷屏上界面。
        let popup_level = if action == PopupAction::None { "Debug" } else { "Info" };
        self.log_popup_change(streak, format!("{} —— {note}", action.label()), popup_level);

        // 「先挪一格再 A」是**两个**手柄消息。这里直接落成复合动作
        // （正式版 `PadUpConfirm` / `PadDownConfirm`），由 `send_action`
        // 在一拍内按正式版的原配方展开 —— 中间留 250ms，正式版原注释：
        // 「上移后留时给游戏刷新焦点，否则 A 落在旧焦点(取消)上」。
        if let Some(dir) = action.direction() {
            decision.action = if dir {
                ActionKind::UpConfirm
            } else {
                ActionKind::DownConfirm
            };
        }
    }

    /// 弹窗结论日志的节流：结论变化立即写，没变化每 [`POPUP_LOG_HEARTBEAT`] 轮写一次。
    fn log_popup_change(&mut self, streak: u32, note: String, level: &str) {
        let changed = self.popup_last_note.as_deref() != Some(note.as_str());
        let due = changed
            || streak.saturating_sub(self.popup_last_log_streak) >= POPUP_LOG_HEARTBEAT;
        if !due {
            return;
        }
        self.popup_last_note = Some(note.clone());
        self.popup_last_log_streak = streak;
        self.io.log(level, &format!("弹窗：{note}"));
    }

    /// 发一个动作。复合动作（`UpConfirm` / `LoginNav` / `BackAfterConfirm`）
    /// 在这里按正式版 `MatchActionExecutor` 的原配方展开成一串单键。
    ///
    /// 为什么展开点放在引擎而不是模块：模块只看得到「这一步该干什么」，
    /// 而「上移之后必须留 250ms」是**手感**，属于执行层。模块自己排队发的话，
    /// 间隔由 `poll_ms` 决定（菜单态 900ms），A 会晚到将近一秒 —— 焦点早就
    /// 被别的动画抢走了，等于白挪。正式版把这些键序收敛在
    /// `MatchActionExecutor.ExecuteAsync` 一处，改一次全模块生效。
    fn send_action(&mut self, action: ActionKind) -> anyhow::Result<()> {
        let hold = self.config.tap_hold_ms;
        match action {
            ActionKind::UpConfirm => {
                self.tap_counted(ActionKind::Up, hold)?;
                // 正式版原注释：「上移后留时给游戏刷新焦点，否则 A 落在旧焦点(取消)」。
                std::thread::sleep(Duration::from_millis(250));
                self.tap_counted(ActionKind::Confirm, hold)
            }
            ActionKind::DownConfirm => {
                self.tap_counted(ActionKind::Down, hold)?;
                self.tap_counted(ActionKind::Confirm, hold)
            }
            ActionKind::LoginNav => {
                self.tap_counted(ActionKind::Down, hold)?;
                self.tap_counted(ActionKind::Right, hold)?;
                self.tap_counted(ActionKind::Confirm, hold)
            }
            ActionKind::BackAfterConfirm => {
                // 正式版原注释：「B 多次无效：先上移把焦点从「取消」移到确认键，
                // 再 A 确认（直接 A 可能落在取消键上继续死循环），最后 B 返回」。
                self.tap_counted(ActionKind::Up, hold)?;
                self.tap_counted(ActionKind::Confirm, hold)?;
                self.tap_counted(ActionKind::Back, hold)
            }
            // 右摇杆拨动的保持时长与普通按键不同：正式版 `Pad.RsFlick` 走
            // `FlickRightStickAsync(dir, Jitter(160), Jitter(200))`，而普通
            // `TapHoldMs` 是 130。用 130 拨动时，实机上偶尔会「拨了但面板没换」
            // —— 摇杆要停在偏转态撑够时间才被识别成一次拨动。
            action if action.is_flick() => self.tap_counted(action, FLICK_HOLD_MS),
            other => self.tap_counted(other, hold),
        }
    }

    fn match_prompt(&mut self, hint: QuickHint, now: u64) -> (Decision, bool) {
        let mut decision = Decision { action: ActionKind::None, match_finished: false,
            key_match: false, reason: hint.reason.into() };
        if self.last_quick_ms.is_some_and(|last| now.saturating_sub(last) < hint.hold_ms as u64) {
            return (decision, false);
        }
        if self.quick_repeat_reason == hint.reason {
            self.quick_repeat_streak = self.quick_repeat_streak.saturating_add(1);
        } else {
            self.quick_repeat_reason = hint.reason;
            self.quick_repeat_streak = 1;
        }
        let streak = self.quick_repeat_streak;
        if hint.use_trigger {
            // 国服过场「跳过」先试 RT；若同页未跳过（偶数轮）立刻交替试按 A，避免连按 10 次 RT 干等回放播完。
            if streak % 2 == 1 {
                decision.action = ActionKind::Next;
                self.io
                    .log("Debug", &format!("{} —— {}", hint.reason, hint.note));
            } else {
                decision.action = ActionKind::Confirm;
                self.io.log(
                    "Debug",
                    &format!("{} —— 连续 RT 未跳过，改试 A（第 {streak} 轮）", hint.reason),
                );
            }
        } else {
            // 下一步/推进键：前 2 轮按 A；若仍同页不动，第 3 轮优先后台点击按钮坐标（无坐标则试 RT），第 4 轮试 RT。
            match streak % 4 {
                1 | 2 => {
                    decision.action = ActionKind::Confirm;
                    self.io
                        .log("Debug", &format!("{} —— {}", hint.reason, hint.note));
                }
                3 => {
                    if let Some((x, y)) = hint.click_pos {
                        let at = self.io.clock_ms().unwrap_or(now);
                        let click = self.io.click_norm_mode(x, y, 70, false);
                        let end = self.io.clock_ms().unwrap_or(at);
                        self.trace.input(&format!("点击 {x:.3},{y:.3}"), click.is_ok(), at, end, &mut self.io);
                        if let Err(e) = click {
                            self.io.log("Warn", &format!("{} —— 退阶后台点击失败：{e}", hint.reason));
                            decision.action = ActionKind::Next;
                        } else {
                            self.last_quick_ms = Some(now);
                            self.last_idle_ms = Some(now);
                            self.liveness.note_action();
                            self.io.log(
                                "Debug",
                                &format!(
                                    "{} —— 连按 A 未推进，退阶后台点击({x:.3},{y:.3})（第 {streak} 轮）",
                                    hint.reason
                                ),
                            );
                            return (decision, true);
                        }
                    } else {
                        decision.action = ActionKind::Next;
                        self.io.log(
                            "Debug",
                            &format!("{} —— 连按 A 未推进，改试 RT（第 {streak} 轮）", hint.reason),
                        );
                    }
                }
                _ => {
                    decision.action = ActionKind::Next;
                    self.io.log(
                        "Debug",
                        &format!("{} —— 退阶试按 RT（第 {streak} 轮）", hint.reason),
                    );
                }
            }
        }
        // 复用自己的节奏：告诉动作分发处「这一拍不受 `retap_after_ms` 约束」。
        self.quick_due = true;
        self.last_quick_ms = Some(now);
        // 同步刷新保活计时，避免刚发完过场快通道跳过紧接着又补一次随机保活点击。
        self.last_idle_ms = Some(now);
        (decision, false)
    }

    /// 跑一次完整的输入活性探测序列：依次按 下 / A / B，每次之后强制重读一次
    /// 页面文字；任何一次变了就判活。
    ///
    /// ## 为什么在 IO 层而不是引擎
    ///
    /// 每一步之后都要「强制重跑一次 OCR」——OCR 在 `RealIo` 手里
    /// （异步 sidecar + 节流），引擎只该看到结论。
    ///
    /// ## 判死之后怎么办
    ///
    /// 只返回结论，**不在这里停会话**：停会话要打日志、要落 `halted`、
    /// 要让 GUI 看到状态，那是 `tick()` 的事。
    pub fn probe_liveness(&mut self, before: Option<&str>) -> bool {
        let Some(alive) = self.io.liveness_probe() else {
            // IO 不支持探测（演练 / 测试）：保守判活。
            // 宁可让页面超时去兜底，也不能因为「探测不了」把用户的会话停掉。
            return true;
        };
        let _ = before;
        alive
    }

    /// 跑到结束（实机用它；测试用 step 单步）。
    pub fn run(&mut self) -> LoopOutcome {
        loop {
            match self.step() {
                LoopOutcome::Continue => {
                    std::thread::sleep(Duration::from_millis(self.config.poll_ms));
                }
                other => return other,
            }
        }
    }

    /// 取引擎 IO 的预览帧（右栏实时画面用）。
    pub fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        self.io.preview_frame()
    }

    /// 拷贝最近一帧原始 BGRA 像素（不消耗预览槽位），用于非正常结束时截取游戏状态帧。
    pub fn snapshot_frame_bgra(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        self.io
            .frame_bgra()
            .map(|(bgra, w, h)| (bgra.to_vec(), w, h))
    }

    /// 最近一次自动停机是否属于非正常结束。
    pub fn last_stop_abnormal(&self) -> bool {
        self.stop_abnormal
    }

    /// 上一帧是不是全黑。主循环用它判「GDI 兜底 + 停靠 = 黑帧」。
    pub fn last_frame_blind(&self) -> bool {
        self.io.last_frame_blind()
    }

    /// 当前绑定的游戏窗口句柄（自动重启后为新窗口）。
    pub fn active_hwnd(&self) -> isize {
        self.io.active_hwnd()
    }

    /// 当前抓帧后端是不是 GDI PrintWindow 兜底。
    pub fn capture_backend_is_gdi(&self) -> bool {
        self.io.capture_backend_is_gdi()
    }

    pub fn stats(&self) -> EngineStats {
        let mut stats = self.session.stats(self.started);
        if let Some(b) = self.brain.as_ref() {
            stats.players_maxed = b.players_maxed();
            stats.skipped = b.skipped_matches();
        }
        // 分段耗时由引擎持有（`session` 看不到抓帧与发键），所以在这里贴上去。
        // 60 秒内的每一次 `report_stats` 都会带上当前滚动平均值，GUI 侧栏直显。
        stats.perf = Some(self.perf.describe());
        stats
    }

    /// 分段耗时统计（GUI 侧栏 / 日志 / 测试）。
    pub fn perf(&self) -> &PerfTrace {
        &self.perf
    }

    /// 显示实际页面和控制状态，不把预期落点当成当前位置。
    pub fn screen_summary(&self) -> String {
        let Some(obs) = self.last_observation.as_ref() else { return "等待首帧".into(); };
        if obs.blind { return "黑帧 · 暂停输入".into(); }
        if let Some(reason) = obs.hold { return format!("{reason} · 暂停输入"); }
        if self.feedback.waiting() {
            return format!("{} · 等待操作反馈", obs.screen.label());
        }
        if self.flow.awaiting_confirmation() {
            return format!("{} · 复核中", obs.screen.label());
        }
        if let Some(next) = self.navigation.expected {
            return format!("{} → {} · 待验证", obs.screen.label(), next.label());
        }
        let reason = obs.evidence.split('·').next().unwrap_or("").trim();
        let brief: String = reason.chars().take(15).collect();
        if brief.is_empty() || brief.starts_with("角区=") {
            return format!("{} · OCR {} 词", obs.screen.label(), obs.words);
        }
        format!("{} · {brief}", obs.screen.label())
    }

    /// 最近一帧的观察结果（GUI 的「感知」行 / 「当前画面」）。
    ///
    /// 为什么不让 IO 自己发事件：`EngineIo` 是「抓帧 + 发键」的抽象，
    /// 它不该知道界面长什么样；而 GUI 线程本来就在每拍读 `stats()`，
    /// 顺手读一下这里的最后一帧最省事，也不会把事件节奏和观察节奏绑死。
    pub fn last_observation(&self) -> Option<&Observation> {
        self.last_observation.as_ref()
    }
}

impl<I: EngineIo> EngineIo for Box<I> {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        (**self).observe()
    }
    fn refresh_navigation(&mut self) { (**self).refresh_navigation() }
    fn clock_ms(&self) -> Option<u64> { (**self).clock_ms() }
    fn frame_time_ms(&self) -> Option<u64> { (**self).frame_time_ms() }
    fn rebuild_capture(&mut self) -> bool { (**self).rebuild_capture() }
    fn ui_settled_after_action(&mut self) -> Option<bool> { (**self).ui_settled_after_action() }
    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        (**self).tap(action, hold_ms)
    }
    fn log(&mut self, level: &str, text: &str) {
        (**self).log(level, text)
    }
    fn report_stats(&mut self, stats: &EngineStats) {
        (**self).report_stats(stats)
    }
    fn now_ms(&mut self) -> u64 {
        (**self).now_ms()
    }
    fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        (**self).preview_frame()
    }
    /// OCR 快照转发
    fn ocr_result(&mut self) -> Option<OcrSnapshot> {
        (**self).ocr_result()
    }
    fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
        (**self).frame_bgra()
    }
    fn det_boxes(&self) -> &[DetBox] {
        (**self).det_boxes()
    }
    fn last_frame_blind(&self) -> bool {
        (**self).last_frame_blind()
    }
    fn active_hwnd(&self) -> isize {
        (**self).active_hwnd()
    }
    fn capture_backend_is_gdi(&self) -> bool {
        (**self).capture_backend_is_gdi()
    }
    fn reconnect_probe(&mut self) -> Option<ReconnectProbe> {
        (**self).reconnect_probe()
    }
    fn popup_probe(&mut self) -> Option<PopupProbe> {
        (**self).popup_probe()
    }
    fn quick_hint(&mut self) -> Option<QuickHint> {
        (**self).quick_hint()
    }
    fn liveness_signature(&mut self) -> Option<String> {
        (**self).liveness_signature()
    }
    fn liveness_probe(&mut self) -> Option<bool> {
        (**self).liveness_probe()
    }
    fn local_now(&self) -> Option<(i64, u32)> {
        (**self).local_now()
    }
    fn last_timing(&self) -> Option<crate::perf::IoTiming> {
        (**self).last_timing()
    }
    fn vision_pending(&self) -> bool {
        (**self).vision_pending()
    }
    fn probe_match_wake(&mut self) -> bool {
        (**self).probe_match_wake()
    }
    fn reset_pad(&mut self) -> anyhow::Result<()> {
        (**self).reset_pad()
    }
    fn capture_frame(&mut self, tag: &str, reason: &str) {
        (**self).capture_frame(tag, reason)
    }
    fn click_norm(&mut self, x: f64, y: f64, hold_ms: u32) -> anyhow::Result<()> {
        (**self).click_norm(x, y, hold_ms)
    }
    fn click_norm_mode(
        &mut self,
        x: f64,
        y: f64,
        hold_ms: u32,
        foreground: bool,
    ) -> anyhow::Result<()> {
        (**self).click_norm_mode(x, y, hold_ms, foreground)
    }
    fn key_press(&mut self, vk: i32, hold_ms: u32) -> anyhow::Result<()> {
        (**self).key_press(vk, hold_ms)
    }
    fn scroll_norm(&mut self, x: f64, y: f64, delta: i32) -> anyhow::Result<()> {
        (**self).scroll_norm(x, y, delta)
    }
    fn set_clipboard(&mut self, text: &str) -> anyhow::Result<()> {
        (**self).set_clipboard(text)
    }
    fn restart_game(&mut self) -> anyhow::Result<bool> {
        (**self).restart_game()
    }
}

/// 让 `Box<dyn EngineIo>` 也能直接当 `Engine<Box<dyn EngineIo>>` 用。
impl EngineIo for Box<dyn EngineIo> {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        (**self).observe()
    }
    fn refresh_navigation(&mut self) { (**self).refresh_navigation() }
    fn clock_ms(&self) -> Option<u64> { (**self).clock_ms() }
    fn frame_time_ms(&self) -> Option<u64> { (**self).frame_time_ms() }
    fn rebuild_capture(&mut self) -> bool { (**self).rebuild_capture() }
    fn ui_settled_after_action(&mut self) -> Option<bool> { (**self).ui_settled_after_action() }
    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        (**self).tap(action, hold_ms)
    }
    fn log(&mut self, level: &str, text: &str) {
        (**self).log(level, text)
    }
    fn report_stats(&mut self, stats: &EngineStats) {
        (**self).report_stats(stats)
    }
    fn now_ms(&mut self) -> u64 {
        (**self).now_ms()
    }
    fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        (**self).preview_frame()
    }
    /// OCR 快照转发
    fn ocr_result(&mut self) -> Option<OcrSnapshot> {
        (**self).ocr_result()
    }
    fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
        (**self).frame_bgra()
    }
    fn det_boxes(&self) -> &[DetBox] {
        (**self).det_boxes()
    }
    fn last_frame_blind(&self) -> bool {
        (**self).last_frame_blind()
    }
    fn active_hwnd(&self) -> isize {
        (**self).active_hwnd()
    }
    fn capture_backend_is_gdi(&self) -> bool {
        (**self).capture_backend_is_gdi()
    }
    fn reconnect_probe(&mut self) -> Option<ReconnectProbe> {
        (**self).reconnect_probe()
    }
    fn popup_probe(&mut self) -> Option<PopupProbe> {
        (**self).popup_probe()
    }
    fn quick_hint(&mut self) -> Option<QuickHint> {
        (**self).quick_hint()
    }
    fn liveness_signature(&mut self) -> Option<String> {
        (**self).liveness_signature()
    }
    fn liveness_probe(&mut self) -> Option<bool> {
        (**self).liveness_probe()
    }
    fn local_now(&self) -> Option<(i64, u32)> {
        (**self).local_now()
    }
    fn last_timing(&self) -> Option<crate::perf::IoTiming> {
        (**self).last_timing()
    }
    fn vision_pending(&self) -> bool {
        (**self).vision_pending()
    }
    fn probe_match_wake(&mut self) -> bool {
        (**self).probe_match_wake()
    }
    fn reset_pad(&mut self) -> anyhow::Result<()> {
        (**self).reset_pad()
    }
    fn capture_frame(&mut self, tag: &str, reason: &str) {
        (**self).capture_frame(tag, reason)
    }
    fn click_norm(&mut self, x: f64, y: f64, hold_ms: u32) -> anyhow::Result<()> {
        (**self).click_norm(x, y, hold_ms)
    }
    fn click_norm_mode(
        &mut self,
        x: f64,
        y: f64,
        hold_ms: u32,
        foreground: bool,
    ) -> anyhow::Result<()> {
        (**self).click_norm_mode(x, y, hold_ms, foreground)
    }
    fn key_press(&mut self, vk: i32, hold_ms: u32) -> anyhow::Result<()> {
        (**self).key_press(vk, hold_ms)
    }
    fn scroll_norm(&mut self, x: f64, y: f64, delta: i32) -> anyhow::Result<()> {
        (**self).scroll_norm(x, y, delta)
    }
    fn set_clipboard(&mut self, text: &str) -> anyhow::Result<()> {
        (**self).set_clipboard(text)
    }
    fn restart_game(&mut self) -> anyhow::Result<bool> {
        (**self).restart_game()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::Screen;
    use std::collections::VecDeque;

    /// 脚本化 IO：按队列吐出观察结果，记录收到的动作。
    struct FakeIo {
        frames: VecDeque<Observation>,
        actions: Vec<ActionKind>,
        logs: Vec<(String, String)>,
        stats_reports: Vec<EngineStats>,
        clock: u64,
        fail_observe: bool,
        /// 收到的存帧请求（tag, reason）。
        captures: Vec<(String, String)>,
        /// 收到的强制整屏复核请求次数。
        nav_refreshes: u32,
        /// 每帧返回的掉线重连识别结论（队列空了就一直返回 `None`）。
        probes: VecDeque<Option<ReconnectProbe>>,
        /// 每帧返回的弹窗焦点识别结论（队列空了就一直返回 `None`）。
        popups: VecDeque<Option<PopupProbe>>,
        ocr: Option<OcrSnapshot>,
        /// 每帧返回的「右下角下一步」快通道结论（队列空了就一直返回 `None`）。
        quicks: VecDeque<Option<QuickHint>>,
        /// 每帧返回的页面文字指纹（队列空了就一直返回 `None`，即不参与活性判定）。
        signatures: VecDeque<Option<String>>,
        /// `liveness_probe()` 的返回值（`None` = 这个假 IO 不会探测）。
        probe_alive: Option<bool>,
        /// 每拍返回的本地时间（`None` = 不知道时间，作息调度不参与判定）。
        local: Option<(i64, u32)>,
        /// 收到过几次 `reset_pad()`（作息休息那一刻必须调一次）。
        pad_resets: u32,
        /// 每次 `now_ms()` 推进的毫秒数（默认 1000）。
        clock_step: u64,
        /// 模拟 `tap()` 底层报错。
        fail_tap: bool,
        /// 模拟 `click_norm()` 失败剩余次数。
        fail_clicks_left: u32,
        /// 成功发出的后台点击坐标。
        clicks: Vec<(f64, f64)>,
        /// `observe()` 被调用的次数（用于验证赛中节流与唤醒）。
        observe_calls: u32,
        /// `probe_match_wake()` 被调用的次数。
        match_probe_calls: u32,
        /// 模拟 `vision_pending()` 返回值。
        vision_pending_flag: bool,
        /// 模拟 `probe_match_wake()` 返回值队列。
        match_wakes: VecDeque<bool>,
        /// `rebuild_capture()` 被调用次数。
        rebuilds: u32,
    }

    impl FakeIo {
        fn new(frames: Vec<Observation>) -> Self {
            Self {
                frames: frames.into(),
                actions: Vec::new(),
                logs: Vec::new(),
                stats_reports: Vec::new(),
                clock: 0,
                fail_observe: false,
                captures: Vec::new(),
                nav_refreshes: 0,
                probes: VecDeque::new(),
                popups: VecDeque::new(),
                ocr: None,
                quicks: VecDeque::new(),
                signatures: VecDeque::new(),
                probe_alive: None,
                local: None,
                pad_resets: 0,
                clock_step: 1000,
                fail_tap: false,
                fail_clicks_left: 0,
                clicks: Vec::new(),
                observe_calls: 0,
                match_probe_calls: 0,
                vision_pending_flag: false,
                match_wakes: VecDeque::new(),
                rebuilds: 0,
            }
        }
    }

    impl EngineIo for FakeIo {
        fn ocr_result(&mut self) -> Option<OcrSnapshot> {
            self.ocr.clone()
        }
        fn observe(&mut self) -> anyhow::Result<Observation> {
            self.observe_calls += 1;
            if self.fail_observe {
                anyhow::bail!("模拟抓帧失败");
            }
            // 队列空了就一直返回最后一帧
            if self.frames.len() > 1 {
                Ok(self.frames.pop_front().unwrap())
            } else {
                Ok(self.frames.front().cloned().unwrap_or_default())
            }
        }
        fn tap(&mut self, action: ActionKind, _hold_ms: u32) -> anyhow::Result<()> {
            if self.fail_tap {
                anyhow::bail!("模拟手柄发送失败");
            }
            self.actions.push(action);
            Ok(())
        }
        fn click_norm(&mut self, x: f64, y: f64, _hold_ms: u32) -> anyhow::Result<()> {
            if self.fail_clicks_left > 0 {
                self.fail_clicks_left -= 1;
                anyhow::bail!("模拟点击失败");
            }
            self.clicks.push((x, y));
            Ok(())
        }
        fn log(&mut self, level: &str, text: &str) {
            self.logs.push((level.into(), text.into()));
        }
        fn report_stats(&mut self, stats: &EngineStats) {
            self.stats_reports.push(stats.clone());
        }
        fn now_ms(&mut self) -> u64 {
            // 每次询问推进 clock_step（默认 1000ms），方便跨过节流或测试重发窗口
            self.clock += self.clock_step;
            self.clock
        }
        fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
            None
        }
        fn capture_frame(&mut self, tag: &str, reason: &str) {
            self.captures.push((tag.into(), reason.into()));
        }
        fn refresh_navigation(&mut self) {
            self.nav_refreshes = self.nav_refreshes.saturating_add(1);
        }
        fn rebuild_capture(&mut self) -> bool {
            self.rebuilds = self.rebuilds.saturating_add(1);
            false
        }
        fn reconnect_probe(&mut self) -> Option<ReconnectProbe> {
            if self.probes.len() > 1 {
                self.probes.pop_front().unwrap()
            } else {
                self.probes.front().cloned().unwrap_or(None)
            }
        }
        fn popup_probe(&mut self) -> Option<PopupProbe> {
            if self.popups.len() > 1 {
                self.popups.pop_front().unwrap()
            } else {
                self.popups.front().cloned().unwrap_or(None)
            }
        }
        fn quick_hint(&mut self) -> Option<QuickHint> {
            if self.quicks.len() > 1 {
                self.quicks.pop_front().unwrap()
            } else {
                self.quicks.front().cloned().unwrap_or(None)
            }
        }
        fn liveness_signature(&mut self) -> Option<String> {
            if self.signatures.len() > 1 {
                self.signatures.pop_front().unwrap()
            } else {
                self.signatures.front().cloned().unwrap_or(None)
            }
        }
        fn liveness_probe(&mut self) -> Option<bool> {
            self.probe_alive
        }
        fn local_now(&self) -> Option<(i64, u32)> {
            self.local
        }
        fn vision_pending(&self) -> bool {
            self.vision_pending_flag
        }
        fn probe_match_wake(&mut self) -> bool {
            self.match_probe_calls += 1;
            self.match_wakes.pop_front().unwrap_or(false)
        }
        fn reset_pad(&mut self) -> anyhow::Result<()> {
            self.pad_resets = self.pad_resets.saturating_add(1);
            Ok(())
        }
    }

    fn obs(screen: Screen) -> Observation {
        Observation {
            screen,
            score: 0.9,
            evidence: String::new(),
            words: 0,
            dets: 0,
            hold: None,
            blind: false,
            ..Default::default()
        }
    }

    fn cfg() -> EngineConfig {
        EngineConfig {
            ocr_interval_ms: 0,
            ocr_interval_in_match_ms: 0,
            ..Default::default()
        }
    }

    /// 全黑帧（感知全盲）。
    fn blind_obs(screen: Screen) -> Observation {
        Observation {
            hold: None,
            blind: true,
            evidence: "全黑帧".into(),
            ..obs(screen)
        }
    }

    #[test]
    fn held_observations_do_not_consume_a_navigation_or_start_a_match() {
        let mut pending = obs(Screen::InMatch);
        pending.hold = Some("等待新画面");
        let mut e = Engine::new(FakeIo::new(vec![pending, obs(Screen::PointsPage)]), cfg());
        e.start("cnweekly", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.navigation.sent(Screen::PointsPage);
        e.step();
        assert_eq!(e.navigation.expected, Some(Screen::PointsPage));
        assert!(e.io_mut().actions.is_empty());
        assert!(!e.session().in_match());
        assert!(e.screen_summary().contains("暂停输入"));
        e.step();
        assert_eq!(e.io_mut().actions, vec![ActionKind::Back]);
    }

    #[test]
    fn prolonged_perception_hold_stops_without_sending_input() {
        let mut pending = obs(Screen::HasConfirm);
        pending.hold = Some("等待复核");
        let mut e = Engine::new(FakeIo::new(vec![pending]), cfg());
        e.start("intl", None).unwrap();
        e.step();
        e.io_mut().clock = 46000;
        assert!(matches!(e.step(), LoopOutcome::Completed(_)));
        assert!(e.io_mut().actions.is_empty());
        assert_eq!(e.io_mut().captures.len(), 1);
    }

    #[test]
    fn start_rejects_unknown_module() {
        let mut e = Engine::new(FakeIo::new(vec![]), cfg());
        assert!(e.start("nope", None).is_err());
    }

    // ---- 回归：`last_screen` 必须每帧更新 ----
    //
    // 这个 bug 是 `--selftest` 端到端跑出来的：比赛内状态机不按键（ActionKind::None），
    // 而 `last_screen` 原先只在「发了动作」时更新，于是「上一帧在比赛内」这个
    // 事实永远记不下来 → 「比赛 → 结算」的场次判定永不成立 → 场次永远 0。
    //
    // 下面这条测试用**无动作路径**走一遍 比赛→结算，断言场次 +1。

    /// 一个永远返回 Wait（不按键）的状态机。
    struct SilentBrain;

    impl ModuleBrain for SilentBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            ModuleStep::Wait
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn match_counted_even_when_brain_never_taps() {
        // 脚本：比赛 2 帧 → 结算 1 帧
        let mut e = Engine::new(
            FakeIo::new(vec![
                obs(Screen::InMatch),
                obs(Screen::InMatch),
                obs(Screen::FullTime),
                obs(Screen::FullTime),
            ]),
            cfg(),
        );
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(SilentBrain));

        // 跑够帧数让「比赛 → 结算」的转换发生
        for _ in 0..4 {
            e.step();
        }

        assert_eq!(
            e.stats().matches_done,
            1,
            "比赛→结算必须记一场，即使状态机全程没按键"
        );
    }

    // ---- 回归：全黑帧下绝不盲按 ----
    //
    // 正式版踩过的坑（`BotEngine.cs:512-521`，2026-10-11 用户实机）：
    // 捕获链路在停靠/驱动异常时产出全黑帧，角区探针把黑帧连续判成 InMatch，
    // 于是机器人随机按 A —— 把联赛主页当比赛挂机、误开新比赛、不选难度不买道具。
    // 修法是引擎层硬守卫：`blind` 为真就整拍挂起，不识别、不按键、不记账。
    #[test]
    fn blind_frames_suspend_every_action_and_do_not_touch_the_tracker() {
        let mut e = Engine::new(
            FakeIo::new(vec![
                blind_obs(Screen::InMatch),
                blind_obs(Screen::MatchHub),
                blind_obs(Screen::FullTime),
            ]),
            cfg(),
        );
        e.start("intl", None).unwrap();

        for _ in 0..12 {
            e.step();
        }

        let io = e.io_mut();
        assert!(
            io.actions.is_empty(),
            "黑帧下不得发任何键，实际发了 {:?}",
            io.actions
        );
        assert_eq!(
            e.stats().matches_done,
            0,
            "黑帧被当成 InMatch→结算会虚增场次"
        );
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Warn" && t.contains("画面全黑")),
            "必须留下一条「已暂停挂机操作」的告警，否则用户只看到机器不动"
        );
    }

    #[test]
    fn blind_warning_is_throttled_to_one_per_thirty_seconds() {
        // FakeIo 的 now_ms 每次 +1000，12 拍 ≈ 12 秒，只该打一条。
        let mut e = Engine::new(
            FakeIo::new(vec![blind_obs(Screen::Unknown)]),
            cfg(),
        );
        e.start("intl", None).unwrap();
        for _ in 0..12 {
            e.step();
        }
        let hits = e
            .io_mut()
            .logs
            .iter()
            .filter(|(lvl, t)| lvl == "Warn" && t.contains("画面全黑"))
            .count();
        assert_eq!(hits, 1, "30 秒内重复告警会把日志刷满，实际 {hits} 条");
    }

    // ---- 回归：掉线重连弹窗必须由引擎统一拦截 ----
    //
    // 正式版踩过的坑（`PopupBrain` 注释，实机 2026-11-20 11:10）：掉线重连弹窗盖在天梯
    // 活动页上，场景层判 Unknown 后盲按 A，正好落在默认焦点「取消」上 = 放弃重连，
    // 游戏退回标题/黑屏，挂机整夜空转。
    fn reconnect_probe(text: bool) -> ReconnectProbe {
        ReconnectProbe {
            text_evidence: text,
            action: ReconnectAction::DownThenConfirm,
            note: "焦点在「取消」".into(),
        }
    }

    #[test]
    fn text_evidence_reconnect_presses_down_then_a_and_nothing_else() {
        let mut io = FakeIo::new(vec![obs(Screen::Unknown)]);
        io.probes.push_back(Some(reconnect_probe(true)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step();

        let actions = &e.io_mut().actions;
        assert_eq!(
            actions.as_slice(),
            &[ActionKind::Down, ActionKind::Confirm],
            "必须「下×1 → A」，绝不能直接按 A（那一格是取消）"
        );
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Warn" && t.contains("掉线重连")),
            "必须留一条处置日志，否则用户不知道刚才按了什么"
        );
    }

    #[test]
    fn structural_only_evidence_waits_one_round_before_acting() {
        let mut io = FakeIo::new(vec![obs(Screen::Unknown)]);
        // 连续两帧都只有版式证据，第三帧开始冷却
        io.probes.push_back(Some(reconnect_probe(false)));
        io.probes.push_back(Some(reconnect_probe(false)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step();
        assert!(
            e.io_mut().actions.is_empty(),
            "第一帧只有版式证据：不得按键（2026-11-20 15:23 的乱点事故）"
        );
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Warn" && t.contains("先观察一轮")),
            "要留一条「先观察一轮」的说明"
        );

        e.step();
        assert_eq!(
            e.io_mut().actions.as_slice(),
            &[ActionKind::Down, ActionKind::Confirm],
            "第二轮仍成立才动手"
        );
    }

    #[test]
    fn a_single_structural_frame_never_presses_anything() {
        let mut io = FakeIo::new(vec![obs(Screen::Unknown)]);
        io.probes.push_back(Some(reconnect_probe(false)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        // 第二帧识别不到（`probes` 只剩一条时会一直复用它，这里换成显式空结论）
        e.step();
        e.io_mut().probes.clear();
        e.step();

        assert!(
            e.io_mut().actions.is_empty(),
            "单帧版式证据一律不按键，实际 {:?}",
            e.io_mut().actions
        );
    }

    #[test]
    fn reconnect_actions_are_cooled_down_for_two_and_a_half_seconds() {
        let mut io = FakeIo::new(vec![obs(Screen::Unknown)]);
        io.probes.push_back(Some(reconnect_probe(true)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step(); // 第一次：下 + A
        let first = e.io_mut().actions.len();
        assert_eq!(first, 2);
        e.step(); // 冷却中：什么都不该发
        assert_eq!(
            e.io_mut().actions.len(),
            2,
            "2.5 秒冷却内不得重复按（游戏会把连点「重试」判失败）"
        );
    }

    #[test]
    fn menu_to_result_does_not_count() {
        // 反例：没进过比赛就到结算页（比如详情页退出），不该记场次
        let mut e = Engine::new(
            FakeIo::new(vec![obs(Screen::MatchHub), obs(Screen::FullTime)]),
            cfg(),
        );
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(SilentBrain));
        for _ in 0..2 {
            e.step();
        }
        assert_eq!(e.stats().matches_done, 0, "没进过比赛不该记场次");
    }

    // ---- 方向键：不受重发窗口抑制 ----

    /// 永远返回 Up 的假状态机（模拟「在选项列表里往上移动」）。
    struct UpBrain;

    #[test]
    fn unconfirmed_jump_does_not_run_brain_or_close_match() {
        let mut e = Engine::new(FakeIo::new(vec![
            obs(Screen::InMatch), obs(Screen::MatchStartPage), obs(Screen::InMatch)
        ]), cfg());
        e.start("cnweekly", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.step();
        e.step();
        assert_eq!(e.io_mut().actions, vec![ActionKind::Up]);
        assert!(e.session().in_match());
        e.step();
        assert_eq!(e.stats().matches_done, 0);
        assert_eq!(e.io_mut().actions.len(), 2);
    }

    #[test]
    fn navigation_handles_real_landing_before_queued_inputs() {
        let mut e = Engine::new(FakeIo::new(vec![
            obs(Screen::ItemList), obs(Screen::PointsPage),
            obs(Screen::PaymentConfirmDialog), obs(Screen::GachaPage),
            obs(Screen::MainMenu),
        ]), cfg());
        e.start("cnweekly", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        for _ in 0..5 { e.step(); }
        assert_eq!(e.io_mut().actions, vec![
            ActionKind::Back, ActionKind::Back, ActionKind::Back, ActionKind::Back, ActionKind::Up
        ]);
    }

    #[test]
    fn repeated_failed_exit_has_a_real_input_budget() {
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::GachaPage)]), cfg());
        e.start("intl", None).unwrap();
        for _ in 0..12 { e.step(); }
        assert!(e.is_halted());
        assert_eq!(e.io_mut().actions, vec![ActionKind::Back; 3]);
    }

    impl ModuleBrain for UpBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            ModuleStep::Act(ActionKind::Up)
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn direction_keys_are_not_suppressed() {
        // 关键行为：方向键每帧都要发。
        // 如果被「同界面同动作只发一次」的规则抑制，光标只会动一格，
        // 永远选不到列表里的第 3 项。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(UpBrain));

        for _ in 0..5 {
            e.step();
        }

        let ups = e
            .io_mut()
            .actions
            .iter()
            .filter(|a| **a == ActionKind::Up)
            .count();
        assert!(
            ups >= 4,
            "方向键应每帧都发（5 帧至少 4 次 Up），实际 {ups} 次"
        );
    }

    /// 只吐一次副作用（一个存帧 + 一条日志）的 brain，用来验证副作用落地。
    struct ChattyBrain {
        queued: bool,
        emitted: bool,
    }

    impl ModuleBrain for ChattyBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            if !self.emitted {
                self.queued = true;
                self.emitted = true;
            }
            ModuleStep::Wait
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {
            self.queued = false;
            self.emitted = false;
        }
        fn take_effects(&mut self) -> Vec<SideEffect> {
            if !self.queued {
                return Vec::new();
            }
            self.queued = false;
            vec![
                SideEffect::Log {
                    level: "Success",
                    text: "已采集：主菜单".into(),
                },
                SideEffect::Capture {
                    tag: "train_main_menu".into(),
                    reason: "主动采集：主菜单".into(),
                },
            ]
        }
    }

    fn chatty() -> ChattyBrain {
        ChattyBrain {
            queued: false,
            emitted: false,
        }
    }

    /// 永远报同一个错的状态机 —— 复现 206 条刷屏现场。
    struct DoomBrain;

    impl ModuleBrain for DoomBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            ModuleStep::Error("启动页「开始游戏」点了 10 次仍未进入".into())
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn error_is_reported_once_then_halted() {
        // 2026-12-01 实机事故：22:26:47 到 22:27:29 每 ~0.26s 一条
        // 「模块报错：… / 引擎已停止会话」，共 206 条。
        //
        // 要求：报错一次之后 `halted` 置位，后续 `step()` 全部静默，
        // 且不再返回 Failed（否则外层还会 `ev_stopped` 一次，界面闪）。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(DoomBrain));

        let first = e.step();
        assert!(
            matches!(first, LoopOutcome::Failed(_)),
            "第一拍必须把错误报出来，实际：{first:?}"
        );
        assert!(e.is_halted(), "报错后必须置 halted");

        for i in 0..20 {
            let next = e.step();
            assert!(
                matches!(next, LoopOutcome::Continue),
                "第 {} 次重入应静默，实际：{next:?}",
                i + 1
            );
        }

        let errors: Vec<_> = e
            .io
            .logs
            .iter()
            .filter(|(lv, _)| lv == "Error")
            .collect();
        assert_eq!(errors.len(), 1, "错误只该写一条，实际 {} 条：{:?}", errors.len(), errors);
    }

    #[test]
    fn stop_clears_halted_so_restart_works() {
        // 用户手动按「停止」之后必须能重新开始 —— halted 卡住的话
        // 「开始」按钮点了什么都不发生，这一条守住那个出口。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(DoomBrain));
        let _ = e.step();
        assert!(e.is_halted());

        e.stop().unwrap();
        assert!(!e.is_halted(), "手动停止必须清 halted");

        e.start("intl", None).unwrap();
        assert!(!e.is_halted(), "重新开始必须能决策");
        assert!(
            matches!(e.step(), LoopOutcome::Failed(_)),
            "重启后应能重新报出模块错误（证明决策链活着）"
        );
    }

    #[test]
    fn brain_effects_reach_the_io() {
        // 模块不能自己写盘/写日志（它得能在无设备的单测里跑），
        // 所以副作用必须由引擎在 step 之后代执行。这条测试守住那个契约。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(chatty()));

        e.step();

        let io = e.io_mut();
        assert_eq!(
            io.captures.len(),
            1,
            "存帧请求应被执行一次，实际 {:?}",
            io.captures
        );
        assert_eq!(io.captures[0].0, "train_main_menu");
        assert_eq!(io.captures[0].1, "主动采集：主菜单");
        assert!(
            io.logs
                .iter()
                .any(|(lv, t)| lv == "Success" && t.contains("已采集：主菜单")),
            "模块日志应通过引擎的 io.log 落下去，实际 {:?}",
            io.logs
        );
    }

    #[test]
    fn effects_are_not_replayed_when_brain_has_none() {
        // 取走即清空：后面的拍不该再存一张同样的图。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(chatty()));

        e.step();
        e.step();
        e.step();

        assert_eq!(e.io_mut().captures.len(), 1, "同一张图不该重复落盘");
    }

    #[test]
    fn direction_predicate_is_correct() {        assert!(ActionKind::Up.is_direction());
        assert!(ActionKind::Down.is_direction());
        assert!(ActionKind::Left.is_direction());
        assert!(ActionKind::Right.is_direction());
        assert!(!ActionKind::Confirm.is_direction());
        assert!(!ActionKind::None.is_direction());
    }

    #[test]
    fn start_rejects_cross_server_handoff() {
        let mut e = Engine::new(FakeIo::new(vec![]), cfg());
        assert!(e.start("intl", Some("cndaily")).is_err());
    }

    /// 第一拍就报「已完成」的状态机 —— 用来触发接力分支。
    struct DoneBrain(&'static str);

    impl ModuleBrain for DoneBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            ModuleStep::Done(self.0.to_string())
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn weekly_handoff_counts_last_match_once_and_installs_target_limits() {
        use bot_core::{catalog::ids, config::MatchLimits};
        struct Target(MatchLimits);
        impl ModuleBrain for Target {
            fn step(&mut self, _: &ModuleFrame<'_>) -> ModuleStep { ModuleStep::Wait }
            fn reset(&mut self) {}
            fn in_match(&self) -> bool { false }
            fn match_limits(&self) -> MatchLimits { self.0 }
        }
        for (weekly, league) in [(ids::INTL_WEEKLY, ids::INTL_LEAGUE), (ids::CN_WEEKLY, ids::CN_MY_LEAGUE)] {
            for (matches, key_matches) in [(0, 0), (1, 0), (0, 1)] {
                let mut c = cfg();
                c.stop_after_matches = 5;
                let mut e = Engine::new(FakeIo::new(vec![obs(Screen::FullTime)]), c);
                e.start(weekly, Some(league)).unwrap();
                e.set_brain(Box::new(DoneBrain("活动完成")));
                e.set_brain_factory(Box::new(move |_| Some(Box::new(Target(MatchLimits { matches, key_matches })))));
                e.session.record_match(true);
                e.session.observe_at(&obs(Screen::InMatch), 0);
                assert_eq!(e.step(), LoopOutcome::Continue);
                assert_eq!(e.session.module_id(), Some(league));
                assert_eq!(e.session.handoff_to(), None);
                assert_eq!((e.session.matches_done(), e.session.key_matches()), (2, 1));
                assert_eq!((e.session.module_matches_done(), e.session.module_key_matches()), (0, 0));
                assert_eq!(e.io_mut().stats_reports.len(), 1);
                for n in 1..=6 {
                    e.session.record_match(n == 2);
                    let stopped = e.session.check_stop_condition(&e.config).is_some();
                    assert_eq!(stopped, matches == 1 || (key_matches == 1 && n >= 2));
                }
                assert_eq!(e.stats().matches_done, 8);
            }
        }
    }

    #[test]
    fn weekly_limit_wins_over_done_and_no_final_tap_is_sent() {
        let mut c = cfg();
        c.stop_after_matches = 1;
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::FullTime)]), c);
        e.start("intlweekly", Some("intl")).unwrap();
        e.set_brain(Box::new(DoneBrain("活动完成")));
        e.set_brain_factory(Box::new(|_| panic!("已达上限不得接力")));
        e.session.observe_at(&obs(Screen::InMatch), 0);
        assert!(matches!(e.step(), LoopOutcome::Completed(_)));
        assert!(e.io_mut().actions.is_empty());
        assert_eq!(e.stats().matches_done, 1);
    }

    #[test]
    fn key_cap_ignores_ordinary_match_then_stops_on_announced_key_match() {
        for league in ["intl", "cnmyleague"] {
            let mut c = cfg();
            c.stop_after_key_matches = 1;
            let mut e = Engine::new(FakeIo::new(vec![
                obs(Screen::InMatch), obs(Screen::FullTime),
                obs(Screen::KeyMatchDialog), obs(Screen::InMatch), obs(Screen::FullTime),
            ]), c);
            e.start(league, None).unwrap();
            e.set_brain(Box::new(SilentBrain));
            assert_eq!(e.step(), LoopOutcome::Continue);
            assert_eq!(e.step(), LoopOutcome::Continue);
            assert_eq!((e.stats().matches_done, e.stats().key_matches), (1, 0));
            e.session.observe_at(&obs(Screen::LeaguePage), 5000);
            e.io_mut().clock = 100_000;
            assert_eq!(e.step(), LoopOutcome::Continue);
            assert_eq!(e.step(), LoopOutcome::Continue);
            assert!(matches!(e.step(), LoopOutcome::Completed(_)));
            assert_eq!((e.stats().matches_done, e.stats().key_matches), (2, 1));
        }
    }

    #[test]
    fn done_without_a_handoff_target_stops_the_session() {
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(DoneBrain("全部活动刷完")));
        match e.step() {
            LoopOutcome::Completed(reason) => assert_eq!(reason, "全部活动刷完"),
            other => panic!("期望 Completed，得到 {other:?}"),
        }
        assert!(!e.session().is_running(), "没有接力目标时必须停下");
    }

    #[test]
    fn done_with_a_target_hands_off_without_stopping() {
        // `intl` → 候选表里同服且可接力的只有 `intlladder`。
        let mut e = Engine::new(
            FakeIo::new(vec![obs(Screen::MatchHub), obs(Screen::MatchHub)]),
            cfg(),
        );
        e.start(bot_core::catalog::ids::INTL_LEAGUE, Some("intlladder"))
            .unwrap();
        e.set_brain(Box::new(DoneBrain("本轮联赛刷完")));
        e.set_brain_factory(Box::new(|id| {
            (id == "intlladder").then(|| Box::new(SilentBrain) as Box<dyn ModuleBrain>)
        }));

        let outcome = e.step();
        assert_eq!(
            outcome,
            LoopOutcome::Continue,
            "接力成功时不能返回 Completed —— 那会让 GUI 把会话停掉"
        );
        assert!(
            e.session().is_running(),
            "接力之后会话必须继续运行（停靠 / 采集 / 手柄都不能被拆掉）"
        );
        assert_eq!(
            e.session().module_id(),
            Some("intlladder"),
            "接力后模块 id 必须换成目标模块"
        );
        // 下一拍走的是新状态机，不该再报完成。
        assert_eq!(e.step(), LoopOutcome::Continue);
    }

    #[test]
    fn handoff_target_without_a_brain_stops_instead_of_spinning() {
        // 配了接力但工厂造不出状态机（理论上不会发生，防御性）：
        // 必须停下并说清楚，而不是每拍都 Done 一次转圈。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start(bot_core::catalog::ids::INTL_LEAGUE, Some("intlladder"))
            .unwrap();
        e.set_brain(Box::new(DoneBrain("本轮联赛刷完")));

        match e.step() {
            LoopOutcome::Completed(_) => {}
            other => panic!("期望 Completed，得到 {other:?}"),
        }
        let warned = e
            .io_mut()
            .logs
            .iter()
            .any(|(level, text)| *level == "Warn" && text.contains("没有状态机"));
        assert!(warned, "必须明说「接力目标没有状态机」");
    }

    #[test]
    fn handed_off_module_counts_its_own_matches_from_zero() {
        // 接力后模块自己的场次从 0 数：总场次继续累加（用户要看这一晚打了多少），
        // 而新模块的停止条件用差值 —— 否则「我的联赛刷完接 AI 天梯 3 场」
        // 会在刚接力的第一拍就因为总场次已达标而立刻停。
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start(bot_core::catalog::ids::INTL_LEAGUE, Some("intlladder"))
            .unwrap();
        e.set_brain(Box::new(DoneBrain("本轮联赛刷完")));
        e.set_brain_factory(Box::new(|_| Some(Box::new(SilentBrain) as Box<dyn ModuleBrain>)));

        // 手工把总场次推到 3，再接力。
        for _ in 0..3 {
            e.session_mut().record_match(false);
        }
        e.step();
        assert_eq!(e.stats().matches_done, 3, "总场次不清零");
        assert_eq!(
            e.session().module_matches_done(),
            0,
            "新模块的场次必须从 0 数起"
        );
    }

    #[test]
    fn paused_engine_does_not_tap() {
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::MatchHub)]), cfg());
        e.start("intl", None).unwrap();
        e.pause().unwrap();
        let outcome = e.step();
        assert_eq!(outcome, LoopOutcome::Continue);
        assert!(e.io_mut().actions.is_empty());
    }

    #[test]
    fn observe_failure_reports_failed() {
        let mut io = FakeIo::new(vec![obs(Screen::MatchHub)]);
        io.fail_observe = true;
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        match e.step() {
            LoopOutcome::Failed(reason) => assert!(reason.contains("抓帧失败")),
            other => panic!("期望 Failed，得到 {other:?}"),
        }
    }

    #[test]
    fn stop_condition_ends_session() {
        let mut c = cfg();
        c.stop_after_matches = 1;
        // 先看到比赛、再看到终场页 = 一场可信结束
        // （只看终场页不算：那是 `MatchTracker` 的 Timeout/误判防线，正式版同款）
        let mut e = Engine::new(
            FakeIo::new(vec![
                obs(Screen::InMatch),
                obs(Screen::FullTime),
                obs(Screen::FullTime),
            ]),
            c,
        );
        e.start("intl", None).unwrap();
        let mut completed = None;
        for _ in 0..8 {
            if let LoopOutcome::Completed(reason) = e.step() {
                completed = Some(reason);
                break;
            }
        }
        assert!(completed.is_some(), "应在完成 1 场后自动结束");
        assert!(!(e.session().is_running()));
    }

    #[test]
    fn stats_reported_after_match() {
        let mut c = cfg();
        c.stop_after_matches = 0;
        let mut e = Engine::new(
            FakeIo::new(vec![
                obs(Screen::InMatch),
                obs(Screen::FullTime),
                obs(Screen::FullTime),
            ]),
            c,
        );
        e.start("intl", None).unwrap();
        for _ in 0..8 {
            let _ = e.step();
        }
        assert!(
            !e.io_mut().stats_reports.is_empty(),
            "完成场次后必须上报 stats"
        );
    }

    #[test]
    fn result_page_without_a_match_is_not_counted() {
        // 只看到终场页、从没看到比赛：不计场次。
        //
        // 这不是假想场景：结算链（回放、统计、奖励弹窗）里角区探针经常单独
        // 把某一帧判成 ResultConfirm，正式版为此专门加了「须先见 InMatch」
        // 与 90 秒重开冷却（实测「完成场次 76、游戏战绩 29 场」）。
        let mut c = cfg();
        c.stop_after_matches = 0;
        let mut e = Engine::new(
            FakeIo::new(vec![obs(Screen::FullTime), obs(Screen::FullTime)]),
            c,
        );
        e.start("intl", None).unwrap();
        for _ in 0..6 {
            let _ = e.step();
        }
        assert_eq!(e.session().matches_done(), 0, "没有比赛就不该记场次");
    }

    #[test]
    fn in_match_idle_tap_fires_on_rhythm() {
        let mut c = cfg();
        c.idle_tap_min_ms = 200;
        c.idle_tap_max_ms = 200;
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::InMatch)]), c);
        e.start("intl", None).unwrap();
        for _ in 0..6 {
            let _ = e.step();
        }
        assert!(
            e.io_mut().actions.contains(&ActionKind::Confirm),
            "比赛内必须按节奏补 A，否则会被零输入判定踢出去"
        );
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(_, t)| t.contains("比赛挂机中")),
            "比赛内挂机必须有日志，否则用户看不出它在动"
        );
    }

    #[test]
    fn in_match_idle_tap_uses_rt_when_configured() {
        let mut c = cfg();
        c.idle_tap_min_ms = 200;
        c.idle_tap_max_ms = 200;
        c.idle_use_trigger = true;
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::InMatch)]), c);
        e.start("intl", None).unwrap();
        for _ in 0..6 {
            let _ = e.step();
        }
        assert!(
            e.io_mut().actions.contains(&ActionKind::Next),
            "国服必须按 RT"
        );
        assert!(
            !e.io_mut().actions.contains(&ActionKind::Confirm),
            "国服不该按 A"
        );
    }

    #[test]
    fn a_rt_skip_hint_presses_the_trigger_instantly() {
        // 用户 2026-12-05 报的「比赛中自动点击下一步失效」：过场底栏写着「RT跳过)」，
        // 快通道却一直硬写 Confirm（A）—— 比赛内 A 不推进任何东西，录像照播。
        let mut i = FakeIo::new(vec![obs(Screen::InMatch)]);
        i.quicks
            .push_back(Some(quick_hint_rt("比赛过场跳过提示：快按 RT 跳过", 400)));
        let mut e = Engine::new(i, cfg());
        e.start("intl", None).unwrap();
        let _ = e.step();
        assert!(
            e.io_mut().actions.contains(&ActionKind::Next),
            "RT 跳过提示必须按 RT"
        );
    }

    #[test]
    fn a_quick_hint_without_the_trigger_flag_still_presses_a() {
        let mut i = FakeIo::new(vec![obs(Screen::InMatch)]);
        i.quicks
            .push_back(Some(quick_hint("右下推进键：快按 A", 350)));
        let mut e = Engine::new(i, cfg());
        e.start("intl", None).unwrap();
        let _ = e.step();
        assert!(e.io_mut().actions.contains(&ActionKind::Confirm));
    }

    #[test]
    fn match_timeout_voids_the_match_instead_of_stopping() {
        // 用户 2026-12-02 报的 bug：比赛超时曾直接把会话停掉（halted），
        // 于是「中断过的比赛」再也开不起来、加时/点球也会被整场砍掉。
        // 正确行为：作废本场 + 按一次 B + 会话继续跑。
        let mut c = cfg();
        c.match_timeout_min = 1;
        let io = FakeIo::new(vec![obs(Screen::InMatch)]);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();
        let mut saw_void = false;
        for _ in 0..90 {
            let outcome = e.step();
            assert!(
                !matches!(outcome, LoopOutcome::Completed(_) | LoopOutcome::Failed(_)),
                "比赛超时不该终止会话：{outcome:?}"
            );
            if e
                .io
                .logs
                .iter()
                .any(|(_, t)| t.contains("本场按超时作废"))
            {
                saw_void = true;
            }
        }
        assert!(saw_void, "必须打出「本场按超时作废」");
        assert!(!e.is_halted(), "会话必须还活着");
        assert!(e.session().is_running(), "会话必须还在运行");
        assert_eq!(e.session().matches_done(), 0, "作废的比赛不计场次");
        assert!(
            e.io.actions.contains(&ActionKind::Back),
            "作废后必须按一次 B 回菜单"
        );
    }

    #[test]
    fn a_swallowed_escape_b_is_repeated_instead_of_freezing() {
        // 作废后第一下 B 被过场/回放吞掉（帧一直是 InMatch）。若不补按，
        // `match_voided` 会把比赛计时永久压住 —— 静默卡死，比原来更糟。
        let mut c = cfg();
        c.match_timeout_min = 1;
        let io = FakeIo::new(vec![obs(Screen::InMatch)]);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();
        let mut backs = 0;
        for _ in 0..120 {
            let before = e.io.actions.len();
            let outcome = e.step();
            assert!(!matches!(outcome, LoopOutcome::Completed(_) | LoopOutcome::Failed(_)));
            if e.io.actions.len() > before
                && e.io.actions.last() == Some(&ActionKind::Back)
            {
                backs += 1;
            }
        }
        assert!(
            backs >= 3,
            "一直出不去时必须每 8 秒补按一次 B，实际只按了 {backs} 次"
        );
        assert!(!e.is_halted(), "补按期间会话必须还活着");
    }

    #[test]
    fn loading_emits_network_lag_hint_and_recovers_within_five_minute_grace() {
        assert_eq!(
            EngineConfig::default().loading_timeout_s,
            300,
            "默认加载宽限应为 300 秒（5 分钟）"
        );
        let mut c = cfg();
        c.loading_timeout_s = 300;
        let mut frames = vec![obs(Screen::Loading); 15];
        frames.push(obs(Screen::MainMenu));
        let mut io = FakeIo::new(frames);
        io.clock_step = 5_000; // 每步推进 5 秒
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        for _ in 0..16 {
            assert_eq!(e.step(), LoopOutcome::Continue);
        }

        let lag_hints: Vec<_> = e
            .io
            .logs
            .iter()
            .filter(|(_, msg)| msg.contains("网络卡顿，请稍候"))
            .collect();
        assert_eq!(
            lag_hints.len(),
            2,
            "75 秒加载应在 20s 与 65s 附近各提示一次（节流 45s），实际：{} 条 ({:?})",
            lag_hints.len(),
            lag_hints
        );
        assert!(
            e.io.logs.iter().any(|(_, msg)| msg.contains("画面已恢复")),
            "离开 Loading 后应打印恢复提示：{:?}",
            e.io.logs
        );
    }

    #[test]
    fn page_timeout_still_stops_the_engine() {
        // 页面超时是另一种性质：同一页按什么都没反应，继续跑只是空转。
        let mut c = cfg();
        c.page_timeout_s = 1;
        c.loading_timeout_s = 1;
        let io = FakeIo::new(vec![obs(Screen::Unknown)]);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();
        for _ in 0..40 {
            if let LoopOutcome::Completed(reason) = e.step() {
                assert!(reason.contains("页面超时"), "应是页面超时：{reason}");
                assert!(e.is_halted(), "页面超时必须置 halt");
                return;
            }
        }
        panic!("页面超时后应结束会话");
    }

    fn popup_probe(action: PopupAction, note: &str) -> PopupProbe {
        PopupProbe {
            action,
            note: note.into(),
        }
    }

    #[test]
    fn popup_with_focus_on_cancel_moves_down_then_presses_a() {
        // 国服关键比赛提示：OK 在上、取消 在下且默认焦点在取消。
        // 盲按 A 会把弹窗关掉但比赛没进 —— 必须先下移一格。
        let mut io = FakeIo::new(vec![obs(Screen::HasConfirm)]);
        io.popups
            .push_back(Some(popup_probe(PopupAction::DownThenConfirm, "焦点在「取消」")));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step();

        assert_eq!(
            e.io_mut().actions.as_slice(),
            &[ActionKind::Down, ActionKind::Confirm],
            "必须「下×1 → A」"
        );
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(_, t)| t.contains("弹窗") && t.contains("下×1")),
            "必须留一条含落点判据的日志"
        );
    }

    #[test]
    fn popup_focus_already_on_confirm_presses_a_only() {
        let mut io = FakeIo::new(vec![obs(Screen::HasConfirm)]);
        io.popups
            .push_back(Some(popup_probe(PopupAction::PressConfirm, "高光在推进键上")));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step();

        assert_eq!(e.io_mut().actions.as_slice(), &[ActionKind::Confirm]);
    }

    #[test]
    fn popup_reposition_falls_back_to_plain_a_after_two_rounds() {
        // 高光框可能是入场动画：挪格两轮画面还不变就退回「直接 A」。
        let frames: Vec<Observation> = (0..5).map(|_| obs(Screen::HasConfirm)).collect();
        let mut io = FakeIo::new(frames);
        for _ in 0..5 {
            io.popups
                .push_back(Some(popup_probe(PopupAction::UpThenConfirm, "焦点在下方取消")));
        }
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        // 关掉重发窗口，让每一拍都能发键
        e.config.retap_after_ms = 0;

        for _ in 0..3 {
            e.step();
        }
        let actions = e.io_mut().actions.clone();
        // 前两拍：上 + A；第三拍：只按 A（不再上移）
        assert_eq!(
            actions,
            vec![
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Confirm,
            ],
            "第三拍该退回直接 A，实际 {actions:?}"
        );
    }

    #[test]
    fn popup_escape_presses_b_when_streak_is_long_enough() {
        // A 永不生效的 RT 型页面：30 轮后每 5 轮按一次 B。
        let mut c = cfg();
        c.page_timeout_s = 600; // 别让页面超时抢先结束会话
        let frames: Vec<Observation> = (0..40).map(|_| obs(Screen::HasConfirm)).collect();
        let io = FakeIo::new(frames);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();
        e.config.retap_after_ms = 0;

        let mut backs = 0;
        for _ in 0..40 {
            e.step();
            if e.io_mut().actions.last() == Some(&ActionKind::Back) {
                backs += 1;
            }
        }
        assert!(backs >= 1, "40 轮里至少该有一次 B 逃生，实际 {backs} 次");
    }

    fn quick_hint(reason: &'static str, hold_ms: u32) -> QuickHint {
        QuickHint {
            reason,
            note: "命中「下一步/继续」".into(),
            hold_ms,
            use_trigger: false,
            click_pos: None,
        }
    }

    /// 过场「RT 跳过」提示：快通道要按 RT，不是 A。
    fn quick_hint_rt(reason: &'static str, hold_ms: u32) -> QuickHint {
        QuickHint {
            reason,
            note: "读到「RT跳过)」".into(),
            hold_ms,
            use_trigger: true,
            click_pos: None,
        }
    }

    #[test]
    fn liveness_probe_death_stops_the_session_with_a_useful_message() {
        // v7.3.2 两振出局：同一段文字卡 45 秒、期间按过 3 次键 → 首轮判死进 3 分钟冷却；
        // 冷却后再卡 45 秒仍无响应 → 第二轮判死并停会话。
        let mut c = cfg();
        c.page_timeout_s = 600; // 别让页面超时抢先
        let frames: Vec<Observation> = (0..4).map(|_| obs(Screen::MatchHub)).collect();
        let mut io = FakeIo::new(frames);
        for _ in 0..4 {
            io.signatures
                .push_back(Some("我的联赛 开始比赛 赛季".into()));
        }
        io.probe_alive = Some(false);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        // 前 65 拍：触发首轮探测（STUCK_MS=60s），只打 3 分钟冷却告警，不能提前停会话。
        for _ in 0..65 {
            assert!(
                matches!(e.step(), LoopOutcome::Continue),
                "首轮探测无响应应进入 3 分钟冷却，不能直接停会话"
            );
        }
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Warn" && t.contains("安静冷却 3 分钟")),
            "首轮无响应必须打冷却告警"
        );

        // 继续推进跨过 180 秒冷却 + 60 秒二次驻留，触发第二轮判死停会话。
        let mut ended = false;
        for _ in 0..260 {
            match e.step() {
                LoopOutcome::Completed(reason) => {
                    assert!(reason.contains("Steam Input"), "提示要给可操作信息：{reason}");
                    ended = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(ended, "冷却复核再次失败后必须判死并结束会话");
        assert!(
            e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Error" && t.contains("Steam Input")),
            "必须留一条 Error 级提示"
        );
    }

    #[test]
    fn liveness_probe_staying_alive_keeps_the_session_running() {
        let mut c = cfg();
        c.page_timeout_s = 600;
        let frames: Vec<Observation> = (0..80).map(|_| obs(Screen::MatchHub)).collect();
        let mut io = FakeIo::new(frames);
        for _ in 0..80 {
            io.signatures
                .push_back(Some("我的联赛 开始比赛 赛季".into()));
        }
        io.probe_alive = Some(true);
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        for _ in 0..60 {
            assert!(
                matches!(e.step(), LoopOutcome::Continue),
                "判活之后会话不能停"
            );
        }
    }

    #[test]
    fn an_io_without_liveness_support_is_never_declared_dead() {
        // 演练/测试 IO 不会探测：宁可让页面超时兜底，也不能因为「探测不了」停会话。
        let mut c = cfg();
        c.page_timeout_s = 600;
        let frames: Vec<Observation> = (0..60).map(|_| obs(Screen::MatchHub)).collect();
        let mut io = FakeIo::new(frames);
        for _ in 0..60 {
            io.signatures
                .push_back(Some("我的联赛 开始比赛 赛季".into()));
        }
        // probe_alive 保持 None
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();
        for _ in 0..50 {
            assert!(matches!(e.step(), LoopOutcome::Continue));
        }
        assert!(
            !e.io_mut()
                .logs
                .iter()
                .any(|(lvl, t)| lvl == "Error" && t.contains("Steam Input")),
            "不支持探测时不该判死"
        );
    }

    #[test]
    fn unknown_and_explicit_wait_block_quick_hints() {
        for (page, managed) in [(Screen::Unknown, false), (Screen::Unknown, true), (Screen::HasConfirm, true)] {
            let mut frame = obs(page);
            frame.words = 8;
            let mut io = FakeIo::new(vec![frame]);
            io.quicks.push_back(Some(quick_hint("下一步", 200)));
            let mut e = Engine::new(io, cfg());
            e.start("intl", None).unwrap();
            if managed { e.set_brain(Box::new(SilentBrain)); }
            e.step();
            assert!(e.io_mut().actions.is_empty());
            assert_eq!(e.io_mut().quicks.len(), 1);
        }
    }

    #[test]
    fn popup_content_preempts_module_and_next_prompt() {
        let mut io = FakeIo::new(vec![obs(Screen::HasConfirm)]);
        io.popups.push_back(Some(popup_probe(PopupAction::DownThenConfirm, "取消")));
        io.quicks.push_back(Some(quick_hint("下一步", 200)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.step();
        assert_eq!(e.io_mut().actions, vec![ActionKind::Down, ActionKind::Confirm]);
        assert_eq!(e.io_mut().quicks.len(), 1);
    }

    #[test]
    fn match_prompt_preempts_module_direction() {
        let mut io = FakeIo::new(vec![obs(Screen::InMatch)]);
        io.quicks.push_back(Some(quick_hint_rt("RT", 400)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.step();
        assert_eq!(e.io_mut().actions, vec![ActionKind::Next]);
    }

    #[test]
    fn quick_channel_never_fires_on_a_popup() {
        // 弹窗 > 设置/难度面板 > 右下角下一步：屏是 Popup 时快通道一律让位。
        let mut io = FakeIo::new(vec![obs(Screen::HasConfirm)]);
        io.quicks
            .push_back(Some(quick_hint("右下角下一步：立刻点", 200)));
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        e.step();

        // 弹窗屏本身就会「直接 A」（那是 `decide` 的 Popup 分支给的），
        // 这里要验的是快通道**没接管**：不能有它的日志，也不能多发一枚键。
        assert!(
            !e.io_mut()
                .logs
                .iter()
                .any(|(_, t)| t.contains("右下角下一步")),
            "弹窗屏上快通道不该接管，日志：{:?}",
            e.io_mut().logs
        );
        assert_eq!(
            e.io_mut().actions.as_slice(),
            &[ActionKind::Confirm],
            "只该有弹窗分支那一枚 A，不能额外补"
        );
    }

    #[test]
    fn match_prompt_cooldown_blocks_competing_inputs() {
        let mut io = FakeIo::new(vec![obs(Screen::InMatch); 2]);
        for _ in 0..2 { io.quicks.push_back(Some(quick_hint("下一步", 5000))); }
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.step();
        e.step();
        assert_eq!(e.io_mut().actions, vec![ActionKind::Confirm]);
    }

    #[test]
    fn flow_diag_warns_on_repeated_stall_after_widened_window() {
        let mut diag = FlowDiag::default();
        assert!(diag
            .observe_page(Screen::HasConfirm, Some("请选择参赛模式 单场比赛"), "", 0)
            .is_none());
        // 前两次操作或未满 9 秒不告警（给网络/系统卡顿留足窗口）
        assert!(diag
            .note_input(InputChannel::Gamepad, "手柄 Confirm", Screen::HasConfirm, "", 3_000)
            .is_none());
        assert!(diag
            .note_input(InputChannel::Gamepad, "手柄 Confirm", Screen::HasConfirm, "", 6_000)
            .is_none());
        // 第 3 次且满 9 秒 → 明确报输入无响应根因告警
        let warn = diag.note_input(
            InputChannel::Gamepad,
            "手柄 Confirm",
            Screen::HasConfirm,
            "请选择参赛模式",
            9_500,
        );
        assert!(
            warn.as_deref()
                .is_some_and(|w| w.contains("[输入无响应告警]") && w.contains("疑似手柄输入未生效")),
            "应产出手柄根因告警，实际：{warn:?}"
        );
    }

    #[test]
    fn flow_diag_warns_on_cross_page_ping_pong_loop() {
        let mut diag = FlowDiag::default();
        let mut warn = None;
        for i in 0..3u64 {
            let t = i * 10_000;
            if let Some(w) =
                diag.observe_page(Screen::MainMenu, Some("教练天梯巅峰赛 前往比赛"), "", t)
            {
                warn = Some(w);
            }
            if let Some(w) = diag.observe_page(
                Screen::HasConfirm,
                Some("请选择参赛模式 单场比赛"),
                "",
                t + 4_000,
            ) {
                warn = Some(w);
            }
        }
        assert!(
            warn.as_deref().is_some_and(|w| w.contains("[流程循环告警]")),
            "来回循环 3 次应产出流程循环告警，实际：{warn:?}"
        );
    }

    struct ReceiptBrain {
        action: ActionKind,
        effects: Vec<SideEffect>,
        receipts: std::rc::Rc<std::cell::RefCell<Vec<(ActionKind, ActionReceipt)>>>,
    }

    impl ModuleBrain for ReceiptBrain {
        fn step(&mut self, _frame: &ModuleFrame<'_>) -> ModuleStep {
            if self.action == ActionKind::None {
                ModuleStep::Wait
            } else {
                ModuleStep::Act(self.action)
            }
        }
        fn in_match(&self) -> bool {
            false
        }
        fn reset(&mut self) {}
        fn take_effects(&mut self) -> Vec<SideEffect> {
            self.effects.clone()
        }
        fn on_action_receipt(&mut self, action: ActionKind, receipt: ActionReceipt) {
            self.receipts.borrow_mut().push((action, receipt));
        }
    }

    #[test]
    fn action_receipt_reports_sent_then_deferred_then_sent_after_retap_window() {
        let mut io = FakeIo::new(vec![obs(Screen::LeaguePage); 4]);
        io.clock_step = 400; // 每拍推进 400ms，低于重发窗口 1000ms
        let mut c = cfg();
        c.retap_after_ms = 1000;
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        let receipts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        e.set_brain(Box::new(ReceiptBrain {
            action: ActionKind::Back,
            effects: Vec::new(),
            receipts: receipts.clone(),
        }));

        e.step(); // t=400: 首次发 Back -> Sent
        e.step(); // t=800: 距上次 400ms < 1000ms -> Deferred
        e.step(); // t=1200: 距上次 800ms < 1000ms -> Deferred
        e.step(); // t=1600: 距上次 1200ms >= 1000ms -> Sent

        assert_eq!(e.io_mut().actions, vec![ActionKind::Back, ActionKind::Back]);
        assert_eq!(
            *receipts.borrow(),
            vec![
                (ActionKind::Back, ActionReceipt::Sent),
                (ActionKind::Back, ActionReceipt::Deferred),
                (ActionKind::Back, ActionReceipt::Deferred),
                (ActionKind::Back, ActionReceipt::Sent),
            ]
        );
    }

    #[test]
    fn action_receipt_reports_failed_when_tap_errors() {
        let mut io = FakeIo::new(vec![obs(Screen::LeaguePage)]);
        io.fail_tap = true;
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        let receipts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        e.set_brain(Box::new(ReceiptBrain {
            action: ActionKind::Back,
            effects: Vec::new(),
            receipts: receipts.clone(),
        }));

        let out = e.step();
        assert!(matches!(out, LoopOutcome::Failed(_)));
        assert_eq!(
            *receipts.borrow(),
            vec![(ActionKind::Back, ActionReceipt::Failed)]
        );
    }

    #[test]
    fn failed_click_side_effect_does_not_pollute_dedup_cache() {
        let mut io = FakeIo::new(vec![obs(Screen::LeaguePage); 2]);
        io.clock_step = 400;
        io.fail_clicks_left = 1;
        let mut c = cfg();
        c.retap_after_ms = 2000;
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        let receipts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        e.set_brain(Box::new(ReceiptBrain {
            action: ActionKind::None,
            effects: vec![SideEffect::Click {
                x: 0.5,
                y: 0.5,
                hold_ms: 40,
                foreground: false,
            }],
            receipts,
        }));

        e.step(); // 第 1 拍点击失败，不能写入去重坐标缓存
        e.step(); // 第 2 拍虽在 2000ms 窗口内，但上次失败了，应立刻重试并成功

        assert_eq!(e.io_mut().clicks, vec![(0.5, 0.5)]);
    }

    #[test]
    fn successful_click_side_effect_invalidates_submitted_gamepad_action() {
        let io = FakeIo::new(vec![obs(Screen::LeaguePage)]);
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        let receipts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        e.set_brain(Box::new(ReceiptBrain {
            action: ActionKind::Confirm,
            effects: vec![SideEffect::Click {
                x: 0.3,
                y: 0.6,
                hold_ms: 40,
                foreground: false,
            }],
            receipts: receipts.clone(),
        }));

        e.step();

        assert_eq!(e.io_mut().clicks, vec![(0.3, 0.6)]);
        assert!(e.io_mut().actions.is_empty());
        assert_eq!(
            *receipts.borrow(),
            vec![(ActionKind::Confirm, ActionReceipt::Invalidated)]
        );
    }

    #[test]
    fn event_list_focus_changes_do_not_trigger_cross_page_recovery() {
        let mut diag = FlowDiag::default();
        for i in 0..60 {
            let key = if i % 2 == 0 { "活动列表" } else { "活动列表 槽位1" };
            let (_, action, progress) = diag.observe_page_recovery(Screen::MainMenu, Some(key), "", i * 900);
            assert_eq!(action, LoopRecovery::None);
            assert_eq!(progress, i > 0);
        }
    }

    #[test]
    fn loop_refresh_revokes_plan_without_a_fake_receipt_or_another_step() {
        struct Probe(std::rc::Rc<std::cell::Cell<bool>>);
        impl ModuleBrain for Probe {
            fn step(&mut self, _: &ModuleFrame<'_>) -> ModuleStep { panic!("刷新当拍不得执行旧决策") }
            fn reset(&mut self) {}
            fn in_match(&self) -> bool { false }
            fn invalidate_plan(&mut self) { self.0.set(true); }
            fn on_action_receipt(&mut self, _: ActionKind, _: ActionReceipt) { panic!("不应伪造单键回执") }
        }
        let flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let mut frame = obs(Screen::MainMenu);
        frame.evidence = "主页".into();
        let mut e = Engine::new(FakeIo::new(vec![frame]), cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(Probe(flag.clone())));
        for t in [0, 10_000] {
            e.flow_diag.observe_page_recovery(Screen::MainMenu, Some("主页"), "", t);
            e.flow_diag.observe_page_recovery(Screen::HasConfirm, Some("弹窗"), "", t + 4_000);
        }
        e.io_mut().clock = 20_000;
        assert_eq!(e.step(), LoopOutcome::Continue);
        assert!(flag.get());
        assert!(e.io_mut().actions.is_empty());
        assert_eq!(e.io_mut().nav_refreshes, 1);
    }

    #[test]
    fn flow_diag_escalates_recurring_loop_from_refresh_to_halt() {
        let mut diag = FlowDiag::default();
        let mut first_action = LoopRecovery::None;
        for i in 0..3u64 {
            let t = i * 10_000;
            let (_, act, _) =
                diag.observe_page_recovery(Screen::MainMenu, Some("主页"), "", t);
            if act != LoopRecovery::None {
                first_action = act;
            }
            let _ = diag.observe_page_recovery(Screen::HasConfirm, Some("弹窗"), "", t + 4_000);
        }
        assert_eq!(first_action, LoopRecovery::Refresh, "首次循环应先触发刷新自救");

        // 25 秒后（< 90 秒窗口）同一对页面再次陷入循环 → 升级为安全停机
        let _ = diag.observe_page_recovery(Screen::HasConfirm, Some("弹窗"), "", 42_000);
        let (msg, second_action, _) =
            diag.observe_page_recovery(Screen::MainMenu, Some("主页"), "", 46_000);
        assert_eq!(second_action, LoopRecovery::Halt, "90秒内复发应升级停机");
        assert!(msg.as_deref().is_some_and(|m| m.contains("[流程循环停机]")));
    }

    #[test]
    fn in_match_lightweight_probe_wakes_before_interval() {
        let mut io = FakeIo::new(vec![obs(Screen::InMatch), obs(Screen::InMatch)]);
        io.clock_step = 300;
        io.match_wakes.push_back(false); // 300ms：纯踢球，不唤醒
        io.match_wakes.push_back(true);  // 600ms：发现候选信号，立即唤醒

        let mut c = cfg();
        c.ocr_interval_ms = 900;
        c.ocr_interval_in_match_ms = 2500;
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        // 首拍（t=2800）：进入 InMatch
        e.io_mut().clock = 2500;
        e.step();
        assert!(e.session().in_match());
        assert_eq!(e.io_mut().observe_calls, 1);

        // t=600：probe_match_wake 返回 false → 不调用 observe()
        e.step();
        assert_eq!(e.io_mut().match_probe_calls, 1);
        assert_eq!(e.io_mut().observe_calls, 1);

        // t=900：probe_match_wake 返回 true → 远早于 2500ms 立即唤醒 observe()
        e.step();
        assert_eq!(e.io_mut().match_probe_calls, 2);
        assert_eq!(e.io_mut().observe_calls, 2);
    }

    #[test]
    fn vision_pending_harvests_quickly_in_match() {
        let mut io = FakeIo::new(vec![obs(Screen::InMatch), obs(Screen::InMatch)]);
        io.clock_step = 100;
        let mut c = cfg();
        c.ocr_interval_ms = 900;
        c.ocr_interval_in_match_ms = 2500;
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        // 首拍（t=100）进入 InMatch（注意此时 clock=100 < 2500，需先推过首拍）
        e.io_mut().clock = 2500;
        e.step();
        assert!(e.session().in_match());
        assert_eq!(e.io_mut().observe_calls, 1);

        // 标记有在途 OCR：仅过 100ms 即可收割，不等 2500ms
        e.io_mut().vision_pending_flag = true;
        e.step();
        assert_eq!(e.io_mut().observe_calls, 2);
    }

    #[test]
    fn quick_hint_rt_alternates_with_confirm_when_stuck_on_same_cutscene() {
        let mut io = FakeIo::new(vec![
            obs(Screen::InMatch),
            obs(Screen::InMatch),
            obs(Screen::InMatch),
        ]);
        for _ in 0..3 {
            io.quicks
                .push_back(Some(quick_hint_rt("比赛过场跳过提示：快按 RT 跳过", 100)));
        }
        io.clock_step = 500;
        let mut e = Engine::new(io, cfg());
        e.start("cnmyleague", None).unwrap();
        for _ in 0..3 {
            e.step();
        }
        assert_eq!(
            e.io_mut().actions,
            vec![ActionKind::Next, ActionKind::Confirm, ActionKind::Next],
            "国服过场跳过连续未跳过时应 RT ↔ A 交替"
        );
    }

    #[test]
    fn quick_hint_next_escalates_to_background_click_and_rt_after_two_confirms() {
        let mut io = FakeIo::new(vec![
            obs(Screen::InMatch),
            obs(Screen::InMatch),
            obs(Screen::InMatch),
            obs(Screen::InMatch),
        ]);
        for _ in 0..4 {
            io.quicks.push_back(Some(QuickHint {
                reason: "赛中右下角下一步",
                note: "优先于回放跳过".into(),
                hold_ms: 100,
                use_trigger: false,
                click_pos: Some((0.92, 0.93)),
            }));
        }
        io.clock_step = 500;
        let mut e = Engine::new(io, cfg());
        e.start("cnmyleague", None).unwrap();
        for _ in 0..4 {
            e.step();
        }
        assert_eq!(
            e.io_mut().actions,
            vec![ActionKind::Confirm, ActionKind::Confirm, ActionKind::Next],
            "第 1、2 轮按 A，第 3 轮后台点击，第 4 轮试 RT"
        );
        assert_eq!(e.io_mut().clicks, vec![(0.92, 0.93)]);
    }

    #[test]
    fn league_item_prompts_reach_the_buyer_before_generic_popup_handling() {
        for (page, title) in [
            (Screen::HasConfirm, "使用物品 3,000 取消"),
            (Screen::HasConfirm, "我的联赛物品"),
        ] {
            let mut io = FakeIo::new(vec![obs(page)]);
            io.ocr = Some(OcrSnapshot {
                words: vec![OcrSnapshotWord {
                    text: title.into(), x: 0.5, y: 0.4, w: 0.2, h: 0.05,
                }],
                ..Default::default()
            });
            io.popups.push_back(Some(popup_probe(PopupAction::PressConfirm, "默认焦点")));
            let mut e = Engine::new(io, cfg());
            e.start(bot_core::catalog::ids::INTL_LEAGUE, None).unwrap();
            e.set_brain(Box::new(UpBrain));
            e.step();
            assert_eq!(e.io_mut().actions, vec![ActionKind::Up]);
        }
    }

    #[test]
    fn stud_transactions_reach_the_buyer_before_generic_popup_handling() {
        for (page, title) in [
            (Screen::PaymentConfirmDialog, "付款确认"),
            (Screen::HasConfirm, "获得球员OK"),
        ] {
            let mut io = FakeIo::new(vec![obs(page)]);
            io.ocr = Some(OcrSnapshot {
                words: vec![OcrSnapshotWord {
                    text: title.into(), x: 0.5, y: 0.4, w: 0.2, h: 0.05,
                }],
                ..Default::default()
            });
            io.popups.push_back(Some(popup_probe(PopupAction::PressConfirm, "默认焦点")));
            let mut e = Engine::new(io, cfg());
            e.start(bot_core::catalog::ids::INTL_STUD_BUY, None).unwrap();
            e.set_brain(Box::new(UpBrain));
            e.step();
            assert_eq!(e.io_mut().actions, vec![ActionKind::Up]);
        }
    }

    #[test]
    fn ladder_mode_dialog_bypasses_generic_confirm_on_first_frame() {
        for (title, expected) in [
            ("请选择参赛模式", ActionKind::Up),
            ("挑战失败", ActionKind::Confirm),
        ] {
            let mut io = FakeIo::new(vec![obs(Screen::HasConfirm)]);
            io.ocr = Some(OcrSnapshot {
                words: vec![OcrSnapshotWord {
                    text: title.into(), x: 0.5, y: 0.28, w: 0.2, h: 0.05,
                }],
                ..Default::default()
            });
            io.popups.push_back(Some(popup_probe(PopupAction::PressConfirm, "默认焦点")));
            let mut e = Engine::new(io, cfg());
            e.start(bot_core::catalog::ids::CN_DAILY, None).unwrap();
            e.set_brain(Box::new(UpBrain));
            e.step();
            assert_eq!(e.io_mut().actions, vec![expected]);
        }
    }

    #[test]
    fn cn_popup_priority_yields_to_module_after_three_unsuccessful_rounds() {
        // 2026-12-16 国服实机回归（挑战失败 + 确定）：手柄 A 连续 3 轮未关掉时，
        // 必须交还给国服模块走后台鼠标点击退阶，绝不能被 popup_priority 锁死到 45 秒超时。
        let mut io = FakeIo::new(vec![
            obs(Screen::HasConfirm),
            obs(Screen::HasConfirm),
            obs(Screen::HasConfirm),
            obs(Screen::HasConfirm),
        ]);
        for _ in 0..4 {
            io.popups
                .push_back(Some(popup_probe(PopupAction::PressConfirm, "单按钮弹窗")));
        }
        let mut e = Engine::new(io, cfg());
        e.config.retap_after_ms = 0;
        e.start("cnmyleague", None).unwrap();
        e.set_brain(Box::new(UpBrain));

        for _ in 0..2 {
            e.step();
        }
        assert_eq!(
            e.io_mut().actions,
            vec![ActionKind::Confirm, ActionKind::Confirm]
        );
        // 第 3 轮（streak >= 3）交还控制权给国服模块（UpBrain 返回 Up）
        e.step();
        assert_eq!(e.io_mut().actions.last(), Some(&ActionKind::Up));
    }

    #[test]
    fn ocr_hold_does_not_clear_flow_candidate() {
        // 2026-12-16 反馈包现场 1 回归：非拓扑跳转（HasConfirm → ItemList）第 1 帧被 suppress 后
        // 触发 refresh_navigation，慢机 OCR > 300ms 返回 hold("等待当前画面识别")，
        // 绝不能清空 FlowLocator 候选导致 15 秒「页面持续跳变」死锁停机。
        let hold_obs = Observation {
            screen: Screen::Unknown,
            hold: Some("等待当前画面识别"),
            ..Default::default()
        };
        let mut io = FakeIo::new(vec![
            obs(Screen::HasConfirm),
            obs(Screen::ItemList),
            hold_obs.clone(),
            obs(Screen::ItemList),
        ]);
        io.clock_step = 1_000;
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert!(e.flow.awaiting_confirmation(), "第 1 帧 ItemList 应进入候选态");

        // 慢机等待 OCR 复核：必须保留候选，不能清空
        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert!(e.flow.awaiting_confirmation(), "等待 OCR 期间必须保留 Flow 候选");

        // 复核结果回来后第 2 帧 ItemList 立刻提交
        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert_eq!(e.flow.position(), Screen::ItemList);
        assert!(!e.flow.awaiting_confirmation());
    }

    #[test]
    fn different_actions_do_not_trigger_repeated_same_action_stall_warn() {
        // 2026-12-16 反馈包现场 3 回归：联赛主页多步导航（RS→/↓/→/↑/A）超过 9 秒时，
        // 第 1 次按 A 不得被误报为「已连续执行 3 次手柄 A」；只有连续 3 次同一动作才报。
        let mut diag = FlowDiag::default();
        assert_eq!(
            diag.observe_page(Screen::LeaguePage, Some("联赛主页"), "前往比赛", 0),
            None
        );
        assert_eq!(
            diag.note_input(InputChannel::Gamepad, "手柄 🎮↓", Screen::LeaguePage, "前往比赛", 3_000),
            None
        );
        assert_eq!(
            diag.note_input(InputChannel::Gamepad, "手柄 🎮→", Screen::LeaguePage, "前往比赛", 6_000),
            None
        );
        assert_eq!(
            diag.note_input(InputChannel::Gamepad, "手柄 🎮↑", Screen::LeaguePage, "前往比赛", 9_500),
            None
        );
        assert_eq!(
            diag.note_input(InputChannel::Gamepad, "手柄 🎮A", Screen::LeaguePage, "前往比赛", 12_000),
            None,
            "第 1 次按 A 不应误报为连续 3 次 A"
        );
        assert_eq!(
            diag.note_input(InputChannel::Gamepad, "手柄 🎮A", Screen::LeaguePage, "前往比赛", 14_000),
            None
        );
        let warn = diag.note_input(InputChannel::Gamepad, "手柄 🎮A", Screen::LeaguePage, "前往比赛", 16_000);
        assert!(
            warn.as_deref().is_some_and(|w| w.contains("已连续执行 3 次「手柄 🎮A」")),
            "连续 3 次同一动作且超过 9 秒时才应告警，实际：{warn:?}"
        );
    }

    #[test]
    fn navigation_stall_reviews_once_before_stopping() {
        let mut e = Engine::new(FakeIo::new(vec![obs(Screen::ItemList)]), cfg());
        e.start("cnweekly", None).unwrap();
        e.config.retap_after_ms = 0;
        let mut outcome = LoopOutcome::Continue;
        for _ in 0..10 {
            outcome = e.step();
            if !matches!(outcome, LoopOutcome::Continue) {
                break;
            }
        }
        assert!(
            matches!(outcome, LoopOutcome::Completed(ref m) if m.contains("导航停滞") && m.contains("强制复核")),
            "强制复核仍无效后必须停机：{outcome:?}"
        );
        assert_eq!(e.io_mut().actions, vec![ActionKind::Back; 3]);
        assert_eq!(e.io_mut().nav_refreshes, 1, "停滞后只允许一次强制整屏复核，不能无限重读");
        assert!(e.io_mut().captures.iter().any(|(tag, _)| tag == "nav-review"));
        assert!(e.is_halted());
    }

    #[test]
    fn navigation_stall_review_recovers_when_forced_read_shows_expected_page() {
        let mut frames = vec![obs(Screen::ItemList); 4];
        frames.push(obs(Screen::PointsPage));
        frames.push(obs(Screen::PointsPage));
        let mut e = Engine::new(FakeIo::new(frames), cfg());
        e.start("cnweekly", None).unwrap();
        e.config.retap_after_ms = 0;
        for _ in 0..4 {
            assert!(matches!(e.step(), LoopOutcome::Continue));
        }
        assert_eq!(e.io_mut().actions, vec![ActionKind::Back; 3]);
        assert_eq!(e.io_mut().nav_refreshes, 1);
        assert!(!e.is_halted(), "复核前不能提前停机");

        // 第 5 拍：强制复核读到预期 PointsPage → 到达并重新规划下一步。
        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert!(e
            .io_mut()
            .logs
            .iter()
            .any(|(_, t)| t.contains("到达下一页") && t.contains(Screen::PointsPage.label())));
        assert_eq!(e.navigation.expected, Some(Screen::LeaguePage));
        assert_eq!(e.navigation.sent, 1);
    }

    #[test]
    fn continuous_scenario_simulation_handles_popup_switch_then_nav_stall() {
        // 一次会话内连续模拟：同屏弹窗身份切换 → 弹窗结束进入列表页 → 导航停滞复核停机。
        let frames = vec![
            obs(Screen::HasConfirm),
            obs(Screen::HasConfirm),
            obs(Screen::HasConfirm),
            obs(Screen::ItemList),
        ];
        let mut io = FakeIo::new(frames);
        for sig in ["弹窗A：确认奖励", "弹窗A：确认奖励", "弹窗B：确认奖励"] {
            io.signatures.push_back(Some(sig.into()));
        }
        for _ in 0..8 {
            io.popups
                .push_back(Some(popup_probe(PopupAction::UpThenConfirm, "焦点在下方取消")));
        }
        let mut e = Engine::new(io, cfg());
        e.start("cnweekly", None).unwrap();
        e.set_brain(Box::new(UpBrain));
        e.config.retap_after_ms = 0;

        // 前两拍同一弹窗 A：正常挪格两轮。
        for _ in 0..2 {
            assert!(matches!(e.step(), LoopOutcome::Continue));
        }
        assert_eq!(
            e.io_mut().actions,
            vec![
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm
            ]
        );
        assert_eq!(e.popup_streak, 2);
        assert_eq!(e.popup_reposition, 2);

        // 第 3 拍弹窗身份切到 B：等待轮数与焦点复核计数必须清零，
        // 不能沿用 A 的第 3 轮（否则会交还模块或退回盲目直接 A）。
        assert!(matches!(e.step(), LoopOutcome::Continue));
        assert_eq!(
            e.io_mut().actions,
            vec![
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm
            ],
            "身份切换后应按新弹窗重新做焦点挪格，不能盲按"
        );
        assert_eq!(e.popup_streak, 1);
        assert_eq!(e.popup_reposition, 1);
        assert!(e
            .io_mut()
            .logs
            .iter()
            .any(|(_, t)| t.contains("弹窗：内容已切换")));

        // 弹窗结束进入 ItemList：连续帧确认后连续送出 3 次导航键，
        // 第 3 次后只允许一次强制复核，仍停在同一页才停机。
        let mut outcome = LoopOutcome::Continue;
        for _ in 0..16 {
            outcome = e.step();
            if !matches!(outcome, LoopOutcome::Continue) {
                break;
            }
        }
        assert!(
            matches!(outcome, LoopOutcome::Completed(ref m) if m.contains("导航停滞") && m.contains("强制复核")),
            "连续场景最终应安全停机：{outcome:?}"
        );
        assert!(e.is_halted());
        assert_eq!(
            e.io_mut().actions,
            vec![
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Up,
                ActionKind::Confirm,
                ActionKind::Back,
                ActionKind::Back,
                ActionKind::Back
            ],
            "弹窗阶段只做焦点挪格，导航阶段只发 3 次返回，复核拍不得盲按"
        );
        assert!(e.io_mut().captures.iter().any(|(tag, _)| tag == "nav-review"));
        assert_eq!(e.io_mut().nav_refreshes, 2, "一次是入页复核，一次是停滞强制复核");
    }

    #[test]
    fn alternating_hold_reasons_do_not_reset_45s_timeout() {
        let ocr_hold = Observation {
            screen: Screen::Unknown,
            hold: Some("等待当前画面识别"),
            ..Default::default()
        };
        let frame_hold = Observation {
            screen: Screen::Unknown,
            hold: Some("等待后台新帧"),
            ..Default::default()
        };
        let mut io = FakeIo::new(vec![ocr_hold.clone(), frame_hold.clone(), ocr_hold]);
        io.clock_step = 25_000;
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();

        // t=25s: OCR hold (since=25s)
        assert!(matches!(e.step(), LoopOutcome::Continue));
        // t=50s: 切换为等待后台新帧，不重置 since，累计 25s
        assert!(matches!(e.step(), LoopOutcome::Continue));
        // t=75s: 再切回 OCR hold，累计 50s >= 45s → 必须安全停机
        assert!(
            matches!(e.step(), LoopOutcome::Completed(ref m) if m.contains("45 秒未能复核")),
            "交替切换 hold 原因不能绕过 45 秒连续阻塞保护"
        );
    }

    #[test]
    fn boxed_io_forwards_scroll_and_clipboard() {
        #[derive(Default)]
        struct CaptureIo {
            scrolls: Vec<(f64, f64, i32)>,
            clips: Vec<String>,
        }
        impl EngineIo for CaptureIo {
            fn observe(&mut self) -> anyhow::Result<Observation> {
                Ok(obs(Screen::MainMenu))
            }
            fn tap(&mut self, _action: ActionKind, _hold_ms: u32) -> anyhow::Result<()> {
                Ok(())
            }
            fn log(&mut self, _level: &str, _text: &str) {}
            fn report_stats(&mut self, _stats: &EngineStats) {}
            fn now_ms(&mut self) -> u64 {
                0
            }
            fn scroll_norm(&mut self, x: f64, y: f64, delta: i32) -> anyhow::Result<()> {
                self.scrolls.push((x, y, delta));
                Ok(())
            }
            fn set_clipboard(&mut self, text: &str) -> anyhow::Result<()> {
                self.clips.push(text.to_string());
                Ok(())
            }
        }

        let mut b: Box<CaptureIo> = Box::new(CaptureIo::default());
        b.scroll_norm(0.28, 0.55, -3).unwrap();
        b.set_clipboard("2H961T48S0R").unwrap();
        assert_eq!(b.scrolls, vec![(0.28, 0.55, -3)]);
        assert_eq!(b.clips, vec!["2H961T48S0R"]);

        let mut d: Box<dyn EngineIo> = Box::new(CaptureIo::default());
        d.scroll_norm(0.1, 0.2, 4).unwrap();
        d.set_clipboard("EFB2026").unwrap();
    }

    #[test]
    fn sustained_black_screen_runs_staged_recovery_and_classifies_capture_fault() {
        let blind = Observation {
            screen: Screen::Unknown,
            blind: true,
            ..Default::default()
        };
        let mut io = FakeIo::new(vec![blind; 15]);
        io.clock_step = 5_000;
        let mut c = cfg();
        c.loading_timeout_s = 45;
        let mut e = Engine::new(io, c);
        e.start("intl", None).unwrap();

        let mut stopped = None;
        for _ in 0..15 {
            if let LoopOutcome::Completed(reason) = e.step() {
                stopped = Some(reason);
                break;
            }
        }
        let reason = stopped.expect("持续全黑应按预算安全停机");
        assert!(reason.contains("全黑"));
        assert!(e.io_mut().actions.is_empty(), "全黑屏期间禁止发送探测按键");
        assert_eq!(e.io_mut().rebuilds, 1, "20 秒阶段应尝试重建一次采集");
        assert!(e.io_mut().nav_refreshes >= 4, "应完成 5/10/20/30 秒分阶段整屏复核");
        let snap = e.trace.snapshot();
        assert_eq!(snap.fault_kind, Some(trace::FaultKind::CaptureInterrupted));
    }

    #[test]
    fn failed_tap_records_input_unresponsive_fault_in_trace() {
        let mut io = FakeIo::new(vec![obs(Screen::LeaguePage)]);
        io.fail_tap = true;
        let mut e = Engine::new(io, cfg());
        e.start("intl", None).unwrap();
        e.set_brain(Box::new(ReceiptBrain {
            action: ActionKind::Confirm,
            effects: Vec::new(),
            receipts: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        }));

        let out = e.step();
        assert!(matches!(out, LoopOutcome::Failed(_)));
        let snap = e.trace.snapshot();
        assert_eq!(snap.fault_kind, Some(trace::FaultKind::InputUnresponsive));
        assert!(snap.events.iter().any(|ev| ev.receipt == "failed"));
    }
}
