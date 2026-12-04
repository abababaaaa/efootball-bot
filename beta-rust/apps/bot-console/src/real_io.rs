//! 真实 IO：把 `bot-capture` 的抓帧 + `bot-vision` 的探针/节流 +
//! `bot-input` 的手柄接到引擎的 [`EngineIo`] 边界后面。
//!
//! ## 为什么这样分层
//!
//! 引擎（`bot-engine`）不知道画面从哪来、手柄往哪发。这一层负责把三件事接起来：
//!
//! ```text
//!   Capturer::next_frame()  →  BGRA 帧
//!         ↓
//!   bot_vision::probe_all() →  corner_content / mean_luma / green_ratio
//!         ↓
//!   classify()              →  Screen（探针优先，OCR 暂未接入）
//!         ↓
//!   PadBackend::tap()       →  真实/模拟手柄
//! ```
//!
//! ## 当前的能力边界
//!
//! - **抓帧**：真实（DXGI / WGC，从 git 恢复的实测代码）
//! - **探针**：真实（像素统计）
//! - **界面分类**：探针启发式（不是 OCR/YOLO）。能区分「亮底对话框 / 深色菜单 /
//!   大面积绿」这几类，但读不出文字。真 OCR 要接 `bot-infer`，属下一步。
//! - **手柄**：DryRun（不碰设备），真后端要 `bridge` C# 的 P/Invoke
//!
//! 这个组合的价值：**引擎第一次真的看着游戏画面做决策**，而不是脚本化假帧。

use std::time::Instant;

use bot_capture::Capturer;
use bot_engine::{ActionKind, EngineIo, EngineStats, Observation, Screen};
use bot_input::{Button, DryRunPad, HumanPacing, PadBackend};
use bot_vision::{probe_all, OcrThrottle};

/// 等代理回写 `proxySeenMs` 的超时（毫秒）。
///
/// 为什么是 3000 而不是 C# 的 5000：代理被加载后第一次 XInput 轮询就会回写，
/// 正常情况下 1 秒内必然看到。等太久只会拖慢「启动→第一帧」的时间，
/// 而这里超时也不是致命错误（照样继续跑，只是日志里留一条告警）。
const PROXY_PROBE_TIMEOUT_MS: u64 = 3000;

/// 后台点击的默认按住时长（毫秒）。
///
/// 为什么 70：C# 正式版 `BackgroundMouse.ClickNormalizedAsync` 的 `downHoldMs`
/// 默认就是 70，国服前端按消息序号排队，70ms 稳定（30ms 时约 1/5 被吞）。
///
/// 前台真鼠标则要更长：前端要等一帧（16.7ms）+ UE 的输入采样窗口，
/// 70ms 在实机上表现为「日志显示点了，画面不动」，150ms 才稳定。
const DEFAULT_CLICK_HOLD_MS: u32 = 70;
/// 前台真鼠标的按住时长（毫秒）。见 [`DEFAULT_CLICK_HOLD_MS`] 的说明。
const FOREGROUND_CLICK_HOLD_MS: u32 = 150;
/// 后台键盘的按住时长（毫秒）。正式版 `BackgroundKeyboard.TapAsync` 默认 60。
///
/// 为什么不能像鼠标那样压到 70：键盘消息是按 `WM_KEYDOWN`/`WM_KEYUP` 成对投递的，
/// 前端（UE Slate）在两次消息之间至少要跑一帧输入采样，60ms 是实测能稳定触发的值。
const KEY_HOLD_MS: u32 = 60;

/// 一帧的抓取结果（供 UI 预览用）。
#[derive(Clone)]
pub struct CapturedFrame {
    pub bgra: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub at_ms: u64,
}

pub struct RealIo {
    capturer: Capturer,
    pad: Box<dyn PadBackend>,
    pacing: HumanPacing,
    /// 按键抬起后再停多久（拟人随机化，基准见 `set_tap_gap_ms`）。
    ///
    /// 正式版 `Pad.Confirm()` = `MaybeHesitate() → TapAsync(A, Jitter(TapHoldMs),
    /// Jitter(TapGapMs))`，默认 `TapGapMs = 220`。缺了这一段，连按速度是真人两倍。
    tap_gap_ms: u32,
    throttle: OcrThrottle,
    started: Instant,
    /// 最近一帧的指纹（用于节流的静帧判定）。
    last_fingerprint: u64,
    /// 连续全黑帧计数（DXGI 在窗口遮挡时返回黑帧）。
    black_streak: u32,
    /// 上一帧是不是全黑（给 `observe()` 填 `Observation::blind`）。
    last_was_black: bool,
    /// 日志回调（推给 GUI）。
    log_sink: Option<Box<dyn FnMut(&str, &str) + Send>>,
    /// 最近一次抓到的帧（UI 预览用）。
    pub last_frame: Option<CapturedFrame>,
    /// 探针阈值（从配置来，不写死）。
    probes: ProbeThresholds,
    /// 真实 OCR 客户端（可空：没装视觉服务时退回纯探针分类）。
    vision: Option<crate::vision_client::VisionClient>,
    /// 最近一次的 OCR 快照（供引擎/模块状态机读取）。
    last_ocr: bot_engine::OcrSnapshot,
    /// 是否已经接管过物理手柄（退出时要恢复）。
    pad_taken_over: bool,
    /// 「手柄没让路」的专用消息（带 `[PAD_TAKEOVER_BLOCKED]` 前缀，界面据此弹窗）。
    ///
    /// 为什么单独存一份而不是只写日志：这是唯一一种**必须用户动手**才能解决的
    /// 启动失败（关手柄电源/拔线）。只在日志里打一行，用户看到的仍然是
    /// 「挂机在跑但游戏不动」，会反复重试并且每次都白跑。
    takeover_blocked: Option<String>,
    /// 上一轮的界面分类（画面无变化时复用，避免探针/OCR 帧不同步）。
    last_screen: bot_engine::decide::Screen,
    /// 连续「画面无变化」的帧数。超过阈值就强制重感知，避免永久停在 Unknown。
    stale_streak: u32,
    /// 上一次报出去的 GDI 抓帧失败原因（同一条原因只报一次，换原因才再报）。
    last_gdi_error: Option<String>,
    /// 上次打「GDI 陈旧帧」告警的时刻（30 秒节流）。
    last_stale_warn: std::time::Instant,
    /// 捕获后端记忆文件路径（`<data>/capture-backend.json`）。`None` = 不落盘。
    backend_memory: Option<std::path::PathBuf>,
    /// 本次会话是否已经把「这个后端能出帧」写进记忆（同一会话只写一次）。
    backend_memory_saved: bool,
    /// 本次会话已成功抓到多少帧（决定何时落盘、WGC 是否要标记熔断）。
    backend_frames: u64,
    /// 已收到的 OCR 结果条数（异步模式下用来判断「感知线程还活着」）。
    ocr_received: u64,
    /// 数据目录（训练帧落盘用）。没设就跳过存帧，不报错。
    ///
    /// 为什么不放在 `new()` 的参数里：`RealIo::new` 有 `engine_host` 与 `smoke` 两个调用点，
    /// 而只有前者知道数据目录；塞进参数会让 `smoke` 也得编一个假路径出来。
    data_dir: Option<std::path::PathBuf>,
    /// 训练数据采集（开发者页「训练数据采集」卡）：按间隔把画面存到 `captures/日期/`。
    /// `None` = 关闭。存的是 PNG（`image` crate 在本项目关了 jpeg 特性）。
    frame_dump: Option<i32>,
    /// 上次自动存帧的时刻（毫秒，相对 `started`）。
    last_dump_ms: Option<u64>,
    /// 可疑帧收集（开发者页「可疑帧收集」卡）：判定不稳时存图到 `data/suspicious/日期/`。
    /// `None` = 关闭。
    suspicious_throttle_s: Option<i32>,
    /// 每类可疑原因上次存图的时刻（节流用，避免同一问题每帧刷一张）。
    last_suspicious_ms: std::collections::HashMap<&'static str, u64>,
    /// 后台鼠标（国服触屏式前端专用）。
    ///
    /// 为什么需要它：国服（网易「实况足球在线」）的启动页「开始游戏」、主界面底部
    /// 五张大卡、赛前的「前往比赛」**只认鼠标点击，手柄 A 完全无效**
    /// （实测：发 A 前后截图 sha256 逐字节一致）。没有点击能力，国服挂机在
    /// 主界面就永远卡住，45 秒后「页面超时：比赛菜单」。
    ///
    /// `None` = 没有游戏窗口句柄（演练模式/整屏抓帧），此时点击一律报错，模块会看到。
    mouse: Option<bot_input::BackgroundMouse>,
    /// 后台键盘（国服「网页层」页面用，见 `bot_input::BackgroundKeyboard`）。
    ///
    /// 与 `mouse` 同源：都靠游戏窗口句柄。`None` = 没有句柄，按键会报错。
    keyboard: Option<bot_input::BackgroundKeyboard>,
    /// 上一拍 `observe()` 内部的分段耗时（对应 C# `PerfTrace` 的前四项）。
    ///
    /// 这几项只有抓帧侧知道：引擎看不到 `capturer.next_frame` 等了多久、
    /// 也看不到指纹哈希与 OCR 收割各花了多少，所以由这里测完报上去。
    last_timing: bot_engine::IoTiming,
}

/// 探针阈值。全部来自 `AppConfig` / 实测经验值。
#[derive(Debug, Clone)]
pub struct ProbeThresholds {
    /// 亮底判定阈值（mean_luma 高于它算亮底页）。
    pub light_luma: f32,
    /// 角区「有内容」阈值（低于它认为页面空白/加载）。
    pub corner_content_min: f32,
    /// 中央区域草地绿占比阈值（高于是球场画面，判 `InMatch`）。
    ///
    /// 0.30 直接照抄 C# `ScreenProbe.LooksLikePitch`（`green * 10 >= samples * 3`）。
    /// 实机标定（同口径）：比赛帧 0.82、国服跳过横幅 0.98、赛前起始页 0.38、
    /// 国服主界面 0.2455、菜单/主页/终场页 ≤0.037 —— 主界面离阈值还有 0.055 余量。
    pub pitch_min: f32,
    /// 下半屏「偏绿」占比阈值（暗光球场兜底）。
    ///
    /// 0.60 照抄 C# `LooksLikeDarkPitch`（`greenish * 10 >= samples * 6`）。
    pub dark_pitch_min: f32,
}

impl Default for ProbeThresholds {
    fn default() -> Self {
        Self {
            light_luma: 0.62,
            corner_content_min: 0.04,
            pitch_min: 0.30,
            dark_pitch_min: 0.60,
        }
    }
}

/// 抓帧后端的候选顺序：用户配置的优先，然后是整屏可用的兜底。
///
/// 为什么需要这个：`wgc` 必须有窗口句柄，没游戏窗口时会直接失败。
/// 有这条降级链，至少引擎能起来（dxgi/gdi 抓整屏不需要句柄）。
///
/// `park` 为真时**整体剔除 dxgi**：DXGI 桌面复制抓的是桌面合成结果，
/// 窗口被「后台停靠」移出屏幕后那个区域什么都没有 → 全黑帧。
/// 对应正式版 `BotEngine.cs:1446` 那句「后台停靠已开启…本次自动改用 WGC/GDI 捕获链」。
pub fn capture_candidates(configured: &str, park: bool) -> Vec<&str> {
    let mut out = if park && configured == "dxgi" {
        // 用户明确选了 dxgi，但停靠会让它全黑：退回 wgc（有句柄时最好的选择）
        vec!["wgc"]
    } else {
        vec![configured]
    };
    for fallback in ["dxgi", "gdi"] {
        if park && fallback == "dxgi" {
            continue;
        }
        if !out.contains(&fallback) {
            out.push(fallback);
        }
    }
    out
}

impl RealIo {
    pub fn new(
        backend: &str,
        hwnd: isize,
        pacing: HumanPacing,
        ocr_interval_ms: u64,
        thresholds: ProbeThresholds,
    ) -> Result<Self, String> {
        Self::new_with_opts(backend, hwnd, pacing, ocr_interval_ms, thresholds, false)
    }

    /// `park` = 本次会话要开「后台停靠」（窗口会移出屏幕）→ 抓帧链里剔掉 dxgi。
    pub fn new_with_opts(
        backend: &str,
        hwnd: isize,
        pacing: HumanPacing,
        ocr_interval_ms: u64,
        thresholds: ProbeThresholds,
        park: bool,
    ) -> Result<Self, String> {
        Self::new_with_memory(backend, hwnd, pacing, ocr_interval_ms, thresholds, park, None)
    }

    /// `memory_dir` = 捕获后端记忆文件所在目录（`<data>/capture-backend.json`）。
    ///
    /// 为什么要有这层记忆（正式版 `CaptureBackendMemory.cs` 原文）：「虚拟显示器/无头显卡/
    /// 远程会话机器上，硬件 WGC 会话建立后永远无帧，旧流程每次启动都要把
    /// 『重建×6 → WARP×2 → 熔断』的探测链完整撞一遍（实测约 64s）才轮到 GDI」。
    /// 判定落盘后下次直接命中，启动耗时从 1 分钟降到秒级。
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_memory(
        backend: &str,
        hwnd: isize,
        pacing: HumanPacing,
        ocr_interval_ms: u64,
        thresholds: ProbeThresholds,
        park: bool,
        memory_dir: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        let memory = memory_dir.map(|d| d.join("capture-backend.json"));

        // 上次运行的本机判定：只在用户选 wgc（或 auto）时消费。
        // 用户显式选 dxgi/gdi 时不消费记忆 —— 那是「我就要用这个后端」的明确意图。
        let mut remembered = memory
            .as_deref()
            .filter(|_| backend != "dxgi" && backend != "gdi")
            .and_then(bot_capture::load_backend_memory);

        // GDI 判定有有效期（7 天）+ 复用上限（20 次）：过期就强制重探一次。
        //
        // 理由（2026-11-19 反馈包 R6）：「判定一旦落盘就永久生效——显卡驱动修好、
        // 远程会话结束后，机器仍被一直锁在 GDI PrintWindow 上。而 GDI 在全屏 D3D
        // 游戏里会成片返回陈旧帧，一旦画面停更，下游的『画面变没变』判断（输入活性、
        // 页面识别）全部失效且无从察觉。记忆只该加速启动，不该永久钉死后端。」
        if let Some(e) = remembered.as_ref() {
            if bot_capture::backend_should_reprobe(e, bot_capture::backend_now_secs()) {
                let days = bot_capture::backend_now_secs().saturating_sub(e.at_secs) / 86_400;
                eprintln!(
                    "上次的 {} 判定已过期或已被复用 {} 次（判定于 {} 天前），本次重新探测捕获后端",
                    e.kind.as_str(),
                    e.hits,
                    days
                );
                remembered = None;
            }
        }

        // 记忆命中 GDI：直接抓，跳过整个 D3D 探测链（虚拟显示器机器上那要 1 分钟）。
        if let Some(e) = remembered.as_ref() {
            if e.kind == bot_capture::CaptureBackendKind::Gdi {
                match bot_capture::Capturer::new("gdi", hwnd) {
                    Ok(c) => {
                        eprintln!(
                            "上次运行判定本机 WGC 捕获始终无帧（{}），本次直接使用 GDI 捕获。若显卡驱动已修复，删除 capture-backend.json 可恢复自动探测",
                            e.reason.as_deref().unwrap_or("原因未记录")
                        );
                        if let Some(p) = memory.as_deref() {
                            bot_capture::note_backend_hit(p, bot_capture::backend_now_secs());
                        }
                        return Ok(Self::with_capturer(
                            c,
                            pacing,
                            ocr_interval_ms,
                            thresholds,
                            hwnd,
                            memory,
                        ));
                    }
                    Err(err) => {
                        eprintln!("GDI 捕获启动失败（{err}），忽略上次判定，走完整探测链");
                    }
                }
            }
        }

        // 记忆命中 WARP：WGC 直连软渲染设备，不再撞一遍硬件探测。
        let force_warp = remembered
            .as_ref()
            .map(|e| e.kind == bot_capture::CaptureBackendKind::Warp)
            .unwrap_or(false);
        if force_warp {
            eprintln!("上次运行判定本机需 WARP 兼容模式，WGC 直接以软渲染设备启动");
        }

        let mut tried: Vec<String> = Vec::new();
        let mut chosen: Option<Capturer> = None;
        for cand in capture_candidates(backend, park) {
            let warp = force_warp && cand == "wgc";
            match Capturer::new_with_warp(cand, hwnd, warp) {
                Ok(c) => {
                    chosen = Some(c);
                    break;
                }
                Err(e) => tried.push(format!("{cand}: {e}")),
            }
        }
        let capturer = chosen.ok_or_else(|| {
            format!(
                "所有抓帧后端都不可用：\\n  {}",
                tried.join("\\n  ")
            )
        })?;
        Ok(Self::with_capturer(
            capturer,
            pacing,
            ocr_interval_ms,
            thresholds,
            hwnd,
            memory,
        ))
    }

    /// 把已挑好的抓帧器装进 `RealIo`（记忆命中路径与逐级探测路径共用）。
    fn with_capturer(
        capturer: Capturer,
        pacing: HumanPacing,
        ocr_interval_ms: u64,
        thresholds: ProbeThresholds,
        hwnd: isize,
        memory: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            capturer,
            pad: Box::new(DryRunPad::default()),
            pacing,
            tap_gap_ms: 220,
            throttle: OcrThrottle::new(ocr_interval_ms, 2500),
            started: Instant::now(),
            last_fingerprint: u64::MAX,
            black_streak: 0,
            last_was_black: false,
            log_sink: None,
            last_frame: None,
            probes: thresholds,
            vision: None,
            last_ocr: bot_engine::OcrSnapshot::default(),
            pad_taken_over: false,
            takeover_blocked: None,
            last_screen: bot_engine::decide::Screen::Unknown,
            stale_streak: 0,
            last_gdi_error: None,
            last_stale_warn: Instant::now(),
            ocr_received: 0,
            data_dir: None,
            frame_dump: None,
            last_dump_ms: None,
            suspicious_throttle_s: None,
            last_suspicious_ms: std::collections::HashMap::new(),
            mouse: if hwnd != 0 {
                Some(bot_input::BackgroundMouse::new(hwnd))
            } else {
                None
            },
            keyboard: if hwnd != 0 {
                Some(bot_input::BackgroundKeyboard::new(hwnd))
            } else {
                None
            },
            backend_memory: memory,
            backend_memory_saved: false,
            backend_frames: 0,
            last_timing: bot_engine::IoTiming::default(),
        }
    }

    /// 挂上真实 OCR 服务。失败不致命——退回纯探针分类。
    ///
    /// `det_limit` 传 `0` 用 sidecar 默认值（960）。
    pub fn attach_vision(
        &mut self,
        models_dir: Option<&std::path::Path>,
        hwnd: isize,
        det_limit: i32,
    ) -> bool {
        self.attach_vision_tier(models_dir, hwnd, det_limit, "tiny")
    }

    /// 同 [`Self::attach_vision`]，额外指定 OCR 档位（`"tiny"` / `"small"`）。
    pub fn attach_vision_tier(
        &mut self,
        models_dir: Option<&std::path::Path>,
        hwnd: isize,
        det_limit: i32,
        tier: &str,
    ) -> bool {
        let mut client = crate::vision_client::VisionClient::new();
        let ok = client.start_full(models_dir, hwnd, det_limit, tier);
        for line in client.drain_log() {
            if let Some(sink) = self.log_sink.as_mut() {
                sink(if ok { "Info" } else { "Warn" }, &line);
            }
        }
        // 失败也保留 client：它的 log 里有失败原因（「连接管道超时」
        // 「视觉服务未就绪」等），丢掉就没法诊断了。
        self.vision = Some(client);
        ok
    }

    /// 取出视觉服务自己产生的日志（诊断用）。
    pub fn drain_vision_log(&mut self) -> Vec<String> {
        match self.vision.as_mut() {
            Some(v) => v.drain_log(),
            None => vec!["（未挂载视觉服务）".into()],
        }
    }

    /// 把 DryRun 手柄换成真 ViGEm 手柄，并确保它占到 XInput 玩家 1。
    ///
    /// 顺序与正式版 `PadSlotWitness.EnsureVirtualPadInSlot0Async` 一致：
    /// 1. 先禁物理手柄（释放 slot0）
    /// 2. 插虚拟手柄（**允许 slot0 被占**——刚禁掉的真实手柄系统注销要几百毫秒）
    /// 3. 走完整的让路编排：探测 → 不在玩家 1 就再禁一次 → 断开重连抢槽 → 二次探测
    ///
    /// 为什么第 3 步不能省成「探测一次，不在就报错」：真实手柄可能在第 2 步之后
    /// 才被系统重新认作玩家 1（蓝牙重新连上、开机时序），此时不主动抢槽就只能报错
    /// 让用户重来；正式版也是靠这一段落把「已抢回玩家 1」跑出来的。
    pub fn attach_vigem(&mut self, exe_dir: &std::path::Path) -> bool {
        // 1) 先把物理手柄禁掉，释放 slot0
        let takeover = bot_padctl::disable_all_physical(exe_dir);
        if let Some(sink) = self.log_sink.as_mut() {
            sink(
                if takeover.success { "Info" } else { "Warn" },
                &format!("手柄接管：{}", takeover.message),
            );
        }

        // 2) 再插虚拟手柄。
        //
        // `allow_slot0_occupied = true`：刚刚才禁掉的真实手柄，系统注销它还要几百毫秒，
        // 这里再等 5 秒只会白等。真正该确认的槽位归属由第 3 步的编排来判。
        let pad = match bot_input::VigemPad::connect_with(true) {
            Ok(pad) => pad,
            Err(e) => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &format!("ViGEm 不可用，退回 DryRun：{e}"));
                }
                // 虚拟手柄没插上，但真手柄已经被禁了——必须立刻恢复，
                // 否则用户的手柄会一直失效，这是最不能接受的副作用。
                //
                // 这里用 `restore_all_unless_other_session` 是为了统一入口：
                // 会话标记里若是**别的**进程（用户已经开了新实例），说明那个实例
                // 马上会/已经接管手柄，这一刀回滚会把它的接管撤销。
                if takeover.success && !takeover.disabled.is_empty() {
                    let (n, msg) = bot_padctl::restore_all_unless_other_session(exe_dir)
                        .unwrap_or((0, "新挂机会话已接管，跳过回滚".to_string()));
                    if let Some(sink) = self.log_sink.as_mut() {
                        sink("Warn", &format!("已回滚手柄接管（恢复 {n} 个）：{msg}"));
                    }
                }
                return false;
            }
        };

        // 3) 让路编排：探测归属 → 抢槽 → 二次探测。
        let mut io = VigemSlotIo {
            pad: Some(pad),
            exe_dir: exe_dir.to_path_buf(),
            log: Vec::new(),
        };
        let report = bot_input::ensure_virtual_pad_in_slot0(&mut io, takeover.success, false);
        let VigemSlotIo { pad, log, .. } = io;
        if let Some(sink) = self.log_sink.as_mut() {
            for (level, line) in &log {
                sink(level, line);
            }
        }
        // 编排把「重连」做成了「丢掉旧的、插新的」，所以拿回来的手柄要重新取。
        let Some(pad) = pad else {
            if let Some(sink) = self.log_sink.as_mut() {
                sink("Warn", "让路编排结束后没有可用的虚拟手柄（重连失败）");
            }
            self.takeover_blocked = Some(bot_input::vigem::takeover_blocked_message(
                "虚拟手柄在重连过程中丢失，没能重新插入。",
            ));
            if takeover.success && !takeover.disabled.is_empty() {
                let (n, m) = bot_padctl::restore_all_unless_other_session(exe_dir)
                    .unwrap_or((0, "新挂机会话已接管，跳过回滚".to_string()));
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &format!("已回滚手柄接管（恢复 {n} 个）：{m}"));
                }
            }
            self.pad_taken_over = false;
            return false;
        };

        match report.outcome {
            bot_input::YieldOutcome::Ready | bot_input::YieldOutcome::Recovered => {
                let slot = pad.user_index();
                self.pad = Box::new(pad);
                self.takeover_blocked = None;
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(
                        "Info",
                        &match slot {
                            Some(i) => format!("手柄后端：ViGEm（虚拟手柄，玩家 1，slot {i}）"),
                            None => "手柄后端：ViGEm（虚拟手柄，玩家 1）".to_string(),
                        },
                    );
                }
                self.pad_taken_over = takeover.success;
                true
            }
            // NoPadMode 不会走到这里（调用方已经确定要接管）；
            // AbortAskUser = 用户必须物理断开手柄，带错误码上报，别静默降级。
            other => {
                debug_assert_eq!(other, bot_input::YieldOutcome::AbortAskUser);
                let msg = bot_input::vigem::takeover_blocked_message(&report.message);
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &msg);
                }
                self.takeover_blocked = Some(msg);
                // 手柄已经插上了但没抢到槽：留着它没有意义（后面的按键全打空），
                // 直接丢掉，让上层按 DryRun 处理并提示用户。
                drop(pad);
                if takeover.success && !takeover.disabled.is_empty() {
                    let (n, m) = bot_padctl::restore_all_unless_other_session(exe_dir)
                        .unwrap_or((0, "新挂机会话已接管，跳过回滚".to_string()));
                    if let Some(sink) = self.log_sink.as_mut() {
                        sink("Warn", &format!("已回滚手柄接管（恢复 {n} 个）：{m}"));
                    }
                }
                self.pad_taken_over = false;
                false
            }
        }
    }

    /// 退出时恢复物理手柄。幂等，可重复调用。
    ///
    /// 走 `restore_all_unless_other_session` 而不是裸 `restore_all`：用户点「停止」
    /// 后几百毫秒内又点「开始」时，新会话可能已经把手柄重新接管了，这一刀恢复
    /// 会把新会话的接管当场撤销（日志里两条都写「成功」，现场却是「挂机在跑、
    /// 游戏一动不动」）。另外它顺带撤掉本进程的会话标记 —— 不撤的话下一次恢复
    /// 会读到自己的陈旧标记而不敢动手。
    pub fn release_pads(&mut self, exe_dir: &std::path::Path) {
        if !self.pad_taken_over {
            return;
        }
        match bot_padctl::restore_all_unless_other_session(exe_dir) {
            Some((n, msg)) => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Info", &format!("手柄已恢复（{n} 个）：{msg}"));
                }
            }
            None => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Info", "手柄未恢复：新挂机会话已接管");
                }
            }
        }
        self.pad_taken_over = false;
    }

    /// 挂上进程内代理后端（XInputProxy）。
    ///
    /// 与 [`Self::attach_vigem`] 的差别：**不碰任何系统设备**，所以不需要
    /// 「先禁真实手柄」那一步，也没有回滚动作。它只做三件事：
    /// 建共享内存 → 置 ACTIVE → 等代理回写 `proxySeenMs`。
    ///
    /// 最后一步是判活的唯一凭据：代理没被加载（DLL 没投进游戏目录 / 被 Steam
    /// 文件校验还原 / 游戏先于投放启动）时 `wait_for_proxy` 会超时。
    /// 这时候**不能**装作成功——用户会看到「挂机在跑、游戏一动不动」，
    /// 比直接报错难查得多。
    pub fn attach_proxy(&mut self, target_mask: u32) -> bool {
        match bot_input::ProxyPad::connect(target_mask) {
            Ok(pad) => {
                let seen = pad.wait_for_proxy(PROXY_PROBE_TIMEOUT_MS);
                if let Some(sink) = self.log_sink.as_mut() {
                    if seen {
                        sink(
                            "Info",
                            "手柄后端：XInputProxy（共享内存，接管玩家 1）",
                        );
                    } else {
                        sink(
                            "Warn",
                            &format!(
                                "代理手柄已就绪，但游戏还没读它（等了 {}ms）——\
                                 确认 Binaries\\Win64 里有 xinput1_3.dll，且游戏是在投放之后启动的",
                                PROXY_PROBE_TIMEOUT_MS
                            ),
                        );
                    }
                }
                self.pad = Box::new(pad);
                // 代理不接管物理手柄，所以这里恒为 false：
                // 线程尾部的 `release_pads` 因此不会去动用户的真手柄。
                self.pad_taken_over = false;
                seen
            }
            Err(e) => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &format!("XInputProxy 不可用，退回 DryRun：{e}"));
                }
                false
            }
        }
    }

    pub fn set_log_sink(&mut self, sink: Box<dyn FnMut(&str, &str) + Send>) {
        self.log_sink = Some(sink);
    }

    /// 设定按键之间的拟人间隔基准（毫秒）。0 表示不等待。
    ///
    /// 正式版 `Pad.Confirm()` 是 `MaybeHesitate() → TapAsync(A, Jitter(TapHoldMs),
    /// Jitter(TapGapMs))` —— 抬起之后还要再停一段 `TapGapMs`（默认 220ms）。
    /// Rust 侧此前只做了 hold，gap 段完全没实现，结果是**连按比真人快一倍**：
    /// 国服一些页面对「A 连按太快」直接吞掉，日志看着按了、画面不动。
    pub fn set_tap_gap_ms(&mut self, gap_ms: u32) {
        self.tap_gap_ms = gap_ms;
    }

    /// 指定数据目录（训练帧落盘用）。不设则 `capture_frame` 静默跳过。
    pub fn set_data_dir(&mut self, dir: std::path::PathBuf) {
        self.data_dir = Some(dir);
    }

    /// 接上开发者页的两个采集开关。
    ///
    /// `dump_interval_ms <= 0` 表示关；`suspicious_throttle_s <= 0` 也表关。
    /// 之所以在这里传而不是每帧读配置：引擎线程是长跑的，配置在 GUI 线程里改，
    /// 启动时定一次就够了（界面文案也写着「更改下次挂机生效」）。
    pub fn set_telemetry(&mut self, dump_interval_ms: i32, suspicious_throttle_s: i32) {
        self.frame_dump = if dump_interval_ms > 0 { Some(dump_interval_ms) } else { None };
        self.suspicious_throttle_s =
            if suspicious_throttle_s > 0 { Some(suspicious_throttle_s) } else { None };
        self.last_dump_ms = None;
        self.last_suspicious_ms.clear();
    }

    pub fn backend_name(&self) -> &'static str {
        self.capturer.backend_name()
    }

    pub fn pad_name(&self) -> &'static str {
        self.pad.name()
    }

    /// 「手柄没让路」的专用消息（带 `[PAD_TAKEOVER_BLOCKED]` 前缀）。
    ///
    /// 返回 `Some` 表示**这次会话不可能有手柄输入**：真实手柄占着玩家 1，
    /// 虚拟手柄抢不到槽。这不是可以自动重试的错误 —— 用户必须物理断开手柄。
    /// 上层拿到它要按错误上报（GUI 弹窗），别当成普通的「后端降级」吞掉。
    pub fn takeover_blocked(&self) -> Option<&str> {
        self.takeover_blocked.as_deref()
    }

    pub fn pad_is_real(&self) -> bool {
        self.pad.is_real()
    }

    /// 一屏 OCR 快照的文字指纹（`None` = 这一屏不参与输入活性判定）。
    ///
    /// 两条排除都来自正式版 `InputLivenessProbe`：
    /// - 字数太短（「加载中」之类）参与判定会天天误报；
    /// - **只剩水印/版本号的加载页**必须排除 —— 2026-11-20 00:52 实机：
    ///   这类页面文字拼起来有几十个字符，骗得过长度检查，被当成「可读页面卡住
    ///   45 秒」→ 按下/A/B 全无反应（加载页本来就不吃这些键）→ 判「手柄已死」
    ///   把挂机停了，而画面其实完全正常。
    fn liveness_signature_of(snap: &bot_engine::OcrSnapshot) -> Option<String> {
        if snap.words.is_empty() {
            return None;
        }
        let ocr = crate::brain_adapter::snapshot_to_ocr(snap);
        if !bot_vision::liveness_participates(&ocr) {
            return None;
        }
        let sig = bot_vision::liveness_signature(&ocr);
        if sig.is_empty() {
            None
        } else {
            Some(sig)
        }
    }

    /// 强制重跑一次 OCR 并返回这一帧的指纹（探测序列每按一下键之后都要调）。
    ///
    /// 为什么不能用 `drain_ocr()` 的现成结果：那是按键**之前**发出去那一发，
    /// 拿它比较「按了有没有反应」等于永远比同一帧 —— 判死就是必然结果。
    fn force_ocr_signature(&mut self) -> Option<String> {
        let vision = self.vision.as_mut()?;
        let words = vision.ocr();
        if !words.is_empty() {
            self.last_ocr = crate::vision_client::to_snapshot(&words);
        }
        Self::liveness_signature_of(&self.last_ocr)
    }

    /// 抓一帧并跑探针，返回 (Screen, 证据, 指纹)。
    /// 返回 `(screen, evidence, fingerprint, corner, luma, green, got_new_frame)`。
    ///
    /// `got_new_frame` 很关键：抓帧超时（画面无变化）时为 false，
    /// 此时 sidecar 的帧环也没更新，**不该发起 OCR 请求**（只会拿到旧帧或空）。
    fn grab_and_classify(&mut self) -> anyhow::Result<(Screen, String, u64, f32, f32, f32, bool)> {
        // GDI 后端会「成功返回同一张旧画面」：链路不报错、帧数照涨，画面却停在某一刻。
        // 正式版只在比赛内拿它做告警——菜单页静止是合法状态，当故障会天天误报。
        if let Some(err) = self.capturer.last_gdi_error() {
            let msg = err.to_string();
            if self.last_gdi_error.as_deref() != Some(msg.as_str()) {
                self.last_gdi_error = Some(msg.clone());
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &format!("GDI 兜底捕获失败：{msg}"));
                }
            }
        } else {
            self.last_gdi_error = None;
        }

        // 取帧计时：这一段包含「捕获陈旧时的重建等待」，实机上偶尔能到 200ms，
        // 是分段统计里最容易被忽略的一块。
        let t_frame = Instant::now();
        let frame = self
            .capturer
            .next_frame(200)
            .map_err(|e| anyhow::anyhow!("抓帧失败：{e}"))?;
        self.last_timing.frame_ms = t_frame.elapsed().as_secs_f64() * 1000.0;

        // 出帧成功即记「这个后端在本机可用」：下次启动直连，不再撞完整探测链。
        //
        // 正式版原文（ObservationService.cs:214-218）：GDI 出帧 → Save(Gdi, "GDI 捕获出帧正常")；
        // 其它后端出帧 → Save(对应 kind, …)。同一会话只写一次：Save 本身对同后端不刷新时间戳，
        // 但每帧都调会白写磁盘（60fps 下就是每秒 60 次 rename）。
        if frame.is_some() {
            self.backend_frames = self.backend_frames.saturating_add(1);
            if !self.backend_memory_saved {
                self.backend_memory_saved = true;
                if let Some(path) = self.backend_memory.clone() {
                    let (kind, reason) = match self.capturer.backend_name() {
                        "gdi" => (
                            bot_capture::CaptureBackendKind::Gdi,
                            "GDI 捕获出帧正常".to_string(),
                        ),
                        "wgc" => (
                            bot_capture::CaptureBackendKind::Wgc,
                            "WGC 捕获出帧正常".to_string(),
                        ),
                        other => (
                            bot_capture::CaptureBackendKind::Wgc,
                            format!("{other} 捕获出帧正常"),
                        ),
                    };
                    bot_capture::save_backend_memory(
                        &path,
                        kind,
                        &reason,
                        bot_capture::backend_now_secs(),
                    );
                }
            }
        }

        // GDI 陈旧帧告警：连续 12 帧像素完全一致（约 1.2 秒）且当前在比赛内才说。
        // 阈值取 12 而不取 3：进球回放、球员设置页停留都会静止好几秒，那不是故障。
        const STALE_WARN: u32 = 12;
        let cap_stale = self.capturer.stale_streak();
        if cap_stale >= STALE_WARN && self.last_screen == Screen::InMatch {
            if self.last_stale_warn.elapsed().as_secs() >= 30 {
                self.last_stale_warn = Instant::now();
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(
                        "Warn",
                        &format!(
                            "GDI 抓帧连续 {cap_stale} 帧与上一帧像素完全一致（画面可能停住不动）：\
                             比赛内出现这种陈旧帧会让页面识别与输入活性判断整体带偏，\
                             建议换回 WGC/DXGI 后端"
                        ),
                    );
                }
            }
        }

        let Some(f) = frame else {
            // 超时（画面没变化）：**沿用上一轮分类**，不是 Unknown。
            //
            // 为什么不能用 Unknown：静止画面（加载中/停顿动画/等按键的弹窗）
            // 会让引擎永久停在 Unknown，什么决策都不做（实测第 25 轮：13 帧全 Unknown）。
            // 沿用上一轮至少保持状态连续，等画面再动时自然会更新。
            return Ok((
                self.last_screen,
                "抓帧超时（画面无变化）".into(),
                self.last_fingerprint,
                0.0,
                0.0,
                0.0,
                false, // 没有新帧
            ));
        };

        // 全黑帧：窗口被遮挡 / 最小化 / 独占全屏 / **游戏自己的加载页**。连续两次就报出来。
        if bot_capture::mostly_black(&f) {
            self.black_streak = self.black_streak.saturating_add(1);
            self.last_was_black = true;
            let note = if self.black_streak >= 2 {
                format!("连续 {} 帧全黑：窗口可能被遮挡或最小化", self.black_streak)
            } else {
                "全黑帧".to_string()
            };
            // 连续全黑 ≥3 帧就不再当「遮挡」处理，改判 `Loading`。
            //
            // 为什么要区分：国服点「下一步」后是**纯黑 + 一个白色 spinner** 的
            // 加载画面，实测持续 45 秒。mean_luma 只有个位数，会一直命中
            // `mostly_black`。若继续沿用上一轮分类（MatchMenu），45 秒后就会
            // 被「页面超时：比赛菜单」误杀 —— 而这 45 秒其实是**正常加载**。
            // 判成 Loading 后走 `loading_timeout_s`（默认 120 秒），既不误杀
            // 也仍能兜住「真卡死在加载页」。
            //
            // 前两帧仍沿用上一轮：偶发一帧黑（拖窗/切显示器）不该让状态跳变。
            let screen = if self.black_streak >= 3 {
                Screen::Loading
            } else {
                self.last_screen
            };
            return Ok((
                screen,
                note,
                self.last_fingerprint,
                0.0,
                0.0,
                0.0,
                false,
            ));
        }
        self.black_streak = 0;
        self.last_was_black = false;

        // 探针（像素统计）算进「取帧」：它和抓帧是同一条链路上的一次性成本，
        // 分开记只会让「取帧 12ms / 其余 300ms」这种读数看不出真正花在哪。
        let t_probe = Instant::now();
        let probe = probe_all(&f.bgra, f.w, f.h);
        self.last_timing.frame_ms += t_probe.elapsed().as_secs_f64() * 1000.0;

        // 指纹（全帧哈希）单列：正式版专门优化过「哈希只算一次」，
        // 没有独立读数就永远不知道那次优化到底省了多少。
        let t_hash = Instant::now();
        let fp = fingerprint(&f.bgra);
        self.last_timing.hash_ms = t_hash.elapsed().as_secs_f64() * 1000.0;

        let (screen, evidence) = classify(&probe, &self.probes);
        self.last_frame = Some(CapturedFrame {
            bgra: f.bgra,
            w: f.w,
            h: f.h,
            at_ms: self.now_ms(),
        });

        Ok((
            screen,
            evidence,
            fp,
            probe.corner_content_ratio,
            probe.mean_luma,
            probe.green_ratio,
            true, // 拿到新帧
        ))
    }
}

/// 探针启发式分类。
///
/// ⚠️ 这不是 OCR。它只能区分「页面形态」，读不出「我的联赛」这种文字。
/// 真正的分类要等 `bot-infer` 接入；这里保证引擎能拿到**真实的画面反馈**。
///
/// 判定顺序（2026-12-01 重写，对齐 C# `MatchBrain.Classify` 的探针段）：
/// 1. 角区空白 → `Loading`；
/// 2. **画面还是球场** → `InMatch`（C# 同款守卫，防菜单类判定抢走比赛帧）；
/// 3. 亮底 → `MatchMenu`；
/// 4. 其余深色 → `MatchMenu`（中性值，绝不据此判 `InMatch`）。
///
/// ⚠️ 为什么**不再**用「全帧绿占比 → ResultConfirm」：
/// 旧实现 `if green_ratio > 0.012 { ResultConfirm }` 把国服主界面
/// （大片绿卡 + 绿色赛季横幅，全帧绿 0.0953）判成了赛后结算页，
/// 模块在主界面上连按 A 45 秒后被「页面超时：赛后结算」杀掉
/// （2026-12-01 实机，用户反馈「无法正常开始挂机流程」）。
/// 真结算页 `fulltime_user_1.png` 的全帧绿只有 0.0037，本来就低于旧阈值 ——
/// 那条判据从来没命中过真结算页，只命中过菜单页。
/// 结算页现在**只**由 OCR 词判（`refine_with_ocr` 的 `RESULT_WORDS`）。
fn classify(p: &bot_vision::ProbeResult, t: &ProbeThresholds) -> (Screen, String) {
    let evidence = format!(
        "角区={:.3} 亮度={:.3} 绿={:.4} 草地={:.3}/{:.3}",
        p.corner_content_ratio, p.mean_luma, p.green_ratio, p.pitch_ratio, p.dark_pitch_ratio
    );

    // 空白页（加载中）：角区几乎没有内容
    if p.corner_content_ratio < t.corner_content_min {
        return (Screen::Loading, format!("空白/加载页 · {evidence}"));
    }

    // 画面还是球场 → 比赛中。
    //
    // 这一条必须排在所有菜单类判定之前：进球庆祝/回放/镜头切换都是满屏草地的
    // 3D 场景，OCR 只剩零星碎片词，凑巧命中任何菜单判定都会让场次跟踪器
    // 把这一帧当成「回到菜单」关场（C# 2026-11-20 实机事故：21 秒的「比赛」
    // 凭空计入完成场次）。
    if p.pitch_ratio >= t.pitch_min || p.dark_pitch_ratio >= t.dark_pitch_min {
        return (Screen::InMatch, format!("画面是球场 · {evidence}"));
    }

    // 亮底：白底对话框 / 菜单
    if p.mean_luma > t.light_luma {
        return (Screen::MainMenu, format!("亮底页面 · {evidence}"));
    }

    // 深色且有内容：**不能据此判定「比赛内」**。
    //
    // 原来这里返回 InMatch，但「角区有内容」对任何深色画面都成立
    // （深色壁纸、深色菜单、深色列表都满足）。而 InMatch 的语义是
    // 「比赛内不按键」，误判的后果是引擎**永远不做决策**。
    //
    // 实测（第 24-25 轮）：桌面被误判成 InMatch，7 帧全程 Wait。
    //
    // 正确做法：探针只给中性值 MatchMenu，真正的 InMatch 由上面那条
    // 「画面是球场」和 `refine_with_ocr` 的文字判据负责。
    if p.corner_content_ratio > 0.35 {
        return (
            Screen::MainMenu,
            format!("深色满幅（可能是菜单或比赛，待 OCR 确认） · {evidence}"),
        );
    }

    (Screen::MainMenu, format!("深色菜单 · {evidence}"))
}

/// 帧指纹：按「分块取均值」的方式算，抗微小抖动但能感知界面切换。
///
/// 为什么不用稀疏采样：之前每 997 字节取一个点，100KB 帧只采 100 点，
/// 界面上一小块变化（比分、按钮高亮）根本采不到，静帧判定就失效了。
/// 现在把帧切成固定数量的块（默认 512 块），每块取均值——
/// 小变化一定会影响它所在的块，而整体亮度抖动对均值影响很小。
/// 把 `ActionKind` 的右摇杆拨动翻译成物理方向。
///
/// 为什么不在 `bot_engine` 里直接返回 `bot_input::RightStickDir`：引擎的依赖
/// 里没有 `bot-input`（引擎不认识物理设备，只看得到「意图」）。翻译放在这一层，
/// 正好是「意图 → 设备」的边界。
fn flick_dir_of(action: ActionKind) -> Option<bot_input::RightStickDir> {
    use bot_input::RightStickDir;
    match action {
        ActionKind::RsUp => Some(RightStickDir::Up),
        ActionKind::RsDown => Some(RightStickDir::Down),
        ActionKind::RsLeft => Some(RightStickDir::Left),
        ActionKind::RsRight => Some(RightStickDir::Right),
        _ => None,
    }
}

fn fingerprint(bgra: &[u8]) -> u64 {
    if bgra.is_empty() {
        return 0;
    }
    const BLOCKS: usize = 512;
    let block_len = (bgra.len() / BLOCKS).max(1);

    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    let mut block: usize = 0;
    while block < BLOCKS && i < bgra.len() {
        let end = (i + block_len).min(bgra.len());
        let mut sum: u64 = 0;
        for &b in &bgra[i..end] {
            sum += b as u64;
        }
        let mean = (sum / (end - i) as u64) as u8;
        // 量化到 4 级，进一步抗噪
        let q = mean >> 6;
        h ^= q as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
        i = end;
        block += 1;
    }
    h
}

impl EngineIo for RealIo {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        let (probe_screen, evidence, fp, _c, _l, _g, got_new) = self.grab_and_classify()?;

        // 画面没变化（抓帧超时）时不重新 OCR —— 但**不能永远不重试**。
        //
        // 两个约束要同时满足：
        // 1. 别每帧都 OCR：sidecar 帧环没更新时重跑只会拿到旧帧，
        //    白花 100+ms，还会因「探针用新指纹、OCR 用旧帧」而分类分裂
        //    （实测第 24 轮：探针说 InMatch、OCR 说 Popup）；
        // 2. 但也别永远复用：游戏加载卡住/动画停顿时画面本来就不动，
        //    若一直复用 Unknown 就彻底停摆（实测第 25 轮：10 帧全 Unknown）。
        //
        // 折中：连续 stale 不超过 STALE_LIMIT 帧就复用；超过就强制重感知。
        const STALE_LIMIT: u32 = 8;

        let is_same = fp == self.last_fingerprint;
        let stale = is_same && !self.last_ocr.words.is_empty();
        self.last_fingerprint = fp;

        if stale {
            self.stale_streak = self.stale_streak.saturating_add(1);
        } else {
            self.stale_streak = 0;
        }

        // 静止太久：强制重新感知一次（用当前 OCR 结果覆盖旧结论）
        let force_refresh = self.stale_streak >= STALE_LIMIT;

        if stale && !force_refresh {
            return Ok(Observation {
                screen: self.last_screen,
                score: 0.9,
                evidence: format!("{evidence} · 复用上一轮感知"),
                words: self.last_ocr.words.len(),
                dets: 0,
                blind: self.last_was_black,
            });
        }

        // OCR 触发：**有新帧，或静止每 3 帧重试一次**。
        //
        // 为什么不能只靠 got_new：DXGI 在静止桌面只给首帧，之后一直超时；
        // 而 sidecar 是独立的第二个抓帧器，节奏与引擎不同步。
        // 实测：只靠 got_new 时第 0 帧后永不 OCR，last_ocr 永远为空。
        //
        // 为什么也不能每帧都跑：sidecar 帧环没更新时重跑只会拿到旧帧，
        // 白花 100+ms，还会因两边帧不同步导致分类分裂。
        let should_ocr = got_new || self.stale_streak % 3 == 0;

        // 异步 OCR：这里只做两件事 —— **收割上一发的结果**、**再发一发**，
        // 全程不阻塞。
        //
        // 改成异步前：`vision.ocr()` 同步等一帧推理（实测 200~450ms），
        // 引擎主循环整段卡在 OCR 里，同期「开赛/终场/超时」判定全部被推迟。
        // 正式版日志里 `OCR 61ms`（主循环视角的等待）就是这个原因——
        // 它的推理在独立线程，主循环只读最新结果。
        if let Some(vision) = self.vision.as_mut() {
            // 先做健康检查：sidecar 崩了/管道断了要当场重启，
            // 不然下面每一拍都在对着空气发 OCR，引擎看着「在跑」其实瞎了。
            let t_ocr = Instant::now();
            if let Some(note) = vision.check_alive() {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(if vision.is_ready() { "Info" } else { "Warn" }, &note);
                }
            }
            if let Some(words) = vision.drain_ocr() {
                if !words.is_empty() {
                    self.last_ocr = crate::vision_client::to_snapshot(&words);
                    self.ocr_received += 1;
                }
            }
            if should_ocr {
                // 上一发还没回来时 submit 会自己拒绝，不会把队列越堆越长。
                vision.submit_ocr();
            }
            for line in vision.drain_log() {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Info", &line);
                }
            }
            // 这里量的是「主循环为 OCR 付出的等待」：健康检查、顺手收割上一发
            // 结果、提交下一发 —— 不是推理本身（那在 sidecar 线程里）。
            // 与正式版日志里 `OCR 61ms` 同口径，可以横向对比。
            self.last_timing.ocr_ms = t_ocr.elapsed().as_secs_f64() * 1000.0;
        } else {
            self.last_timing.ocr_ms = 0.0;
        }
        // YOLO 恒 0：本仓库的检测走 sidecar，主循环侧没有单独的目标检测段
        // （正式版未启用模型时也是恒 0，字段留着是为了两侧日志列数一致）。
        self.last_timing.yolo_ms = 0.0;

        let (screen, evidence) = refine_with_ocr(probe_screen, evidence, &self.last_ocr);
        self.last_screen = screen;
        self.run_telemetry(screen, stale);

        Ok(Observation {
            screen,
            score: if self.last_ocr.words.is_empty() { 0.6 } else { 0.9 },
            evidence,
            words: self.last_ocr.words.len(),
            dets: 0,
            blind: self.last_was_black,
        })
    }

    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        // 右摇杆拨动走单独通道：它不是「按键」，`Button` 里表达不出来
        // （左摇杆那一枚 `LeftStick` 是「推到底跑动」，语义不同）。
        if let Some(dir) = flick_dir_of(action) {
            if let Err(e) = self.pad.flick_right_stick(dir, hold_ms.max(1)) {
                return Err(anyhow::anyhow!("{e}"));
            }
            return Ok(());
        }
        let button = match action {
            ActionKind::Confirm | ActionKind::StartMatch | ActionKind::AdvanceResult => Button::A,
            ActionKind::Back => Button::B,
            ActionKind::Next => Button::RT,
            // 方向键映射到 D-pad（选难度/选排序方式都靠它）
            ActionKind::Up => Button::Up,
            ActionKind::Down => Button::Down,
            ActionKind::Left => Button::Left,
            ActionKind::Right => Button::Right,
            // 正式版模块配方专用的面键/肩键（此前一律用 A 顶替，
            // 结果「日志说按了 Y、游戏里没反应」）。
            ActionKind::X => Button::X,
            ActionKind::Y => Button::Y,
            ActionKind::LB => Button::LB,
            ActionKind::RB => Button::RB,
            ActionKind::L3 => Button::L3,
            ActionKind::R3 => Button::R3,
            ActionKind::Start => Button::Start,
            ActionKind::None => return Ok(()),
            // 复合动作（`UpConfirm` / `DownConfirm` / `LoginNav` / `BackAfterConfirm`）
            // 的展开点在引擎的 `Engine::send_action`，不是这里。走到这个分支说明
            // 有调用方绕过了引擎直接发了复合动作 —— 那是代码缺陷，不能静默按 A
            // 顶替（否则「日志说按了 ↑→A、实际只按了 A」，正是此前 `swap.rs`
            // 发 A 却写「按 Y」那类事故的翻版）。发一枚 A 保底让流程能继续，
            // 同时把这件事喊出来。
            ActionKind::UpConfirm
            | ActionKind::DownConfirm
            | ActionKind::LoginNav
            | ActionKind::BackAfterConfirm => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(
                        "Warn",
                        &format!(
                            "复合动作 {} 被直接交给发键层：应由引擎 send_action 展开，此处仅按 A 兜底",
                            action.label()
                        ),
                    );
                }
                Button::A
            }
            // 右摇杆拨动在函数开头已经拦下（走 `flick_right_stick` 通道），
            // 走到这里说明映射被改坏了。不能静默按 A —— 那等于「日志说拨了
            // 右摇杆、实际按了 A」，正是 `swap.rs` 发 A 却写「按 Y」那类事故。
            ActionKind::RsUp | ActionKind::RsDown | ActionKind::RsLeft | ActionKind::RsRight => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(
                        "Warn",
                        &format!("右摇杆动作 {} 落进了按键映射，已跳过", action.label()),
                    );
                }
                return Ok(());
            }
        };
        // 拟人节奏：真实时长由 pacing 决定，不是固定 hold_ms。
        //
        // 与正式版 `Pad.Confirm()` 对齐的三段：
        //   ① 按下前小概率「犹豫」停顿（2%，300~900ms）—— 真人被手机/弹窗打断的瞬间；
        //   ② 按住 `Jitter(TapHoldMs)`；
        //   ③ 抬起后再停 `Jitter(TapGapMs)`。
        // ③ 此前完全没实现，连按速度大约是真人的两倍，国服有些页面会直接吞掉。
        //
        // **这里一条日志都不打**（正式版 `Core/Input/Pad.cs` 同样零日志）。
        // 改之前每次按键都写一行
        // `[XInputProxy] 按 RT（146ms 保持 + 238ms 间隔，拟人）`，
        // 比赛中每 1.5 秒一条，一夜下来几万行，把「第几轮·什么手段」全埋了。
        // 节奏本身是确定性的拟人抖动，出问题时看引擎的决策行就够，
        // 逐键时长对排障没有信息量。
        if self.pacing.roll_hesitation() {
            let pause = self.pacing.hesitation_ms();
            std::thread::sleep(std::time::Duration::from_millis(pause as u64));
        }
        let actual = self.pacing.hold_ms(hold_ms);
        self.pad
            .tap(button, actual)
            .map_err(|e| anyhow::anyhow!("发手柄失败：{e}"))?;
        let gap = if self.tap_gap_ms == 0 {
            0
        } else {
            self.pacing.gap_ms(self.tap_gap_ms)
        };
        if gap > 0 {
            std::thread::sleep(std::time::Duration::from_millis(gap as u64));
        }
        Ok(())
    }

    fn log(&mut self, level: &str, text: &str) {
        if let Some(sink) = self.log_sink.as_mut() {
            sink(level, text);
        }
    }

    /// 在游戏客户区内按归一化坐标点一下鼠标。
    ///
    /// `hold_ms == 0` 用 [`DEFAULT_CLICK_HOLD_MS`]。
    ///
    /// 默认走**后台窗口消息**（不动光标、不抢前台、窗口停靠到屏幕外也能点），
    /// 这是照正式版 `BackgroundMouse` 定的默认路径；只有模块判定「后台连点
    /// 多轮都没推进」时才升级成前台真鼠标。
    fn click_norm(&mut self, x: f64, y: f64, hold_ms: u32) -> anyhow::Result<()> {
        self.click_norm_mode(x, y, hold_ms, false)
    }

    /// 带模式选择的点击实现。
    fn click_norm_mode(
        &mut self,
        x: f64,
        y: f64,
        hold_ms: u32,
        foreground: bool,
    ) -> anyhow::Result<()> {
        let Some(mouse) = self.mouse.as_mut() else {
            anyhow::bail!("没有游戏窗口句柄，无法点击（演练模式只支持手柄动作）");
        };
        // 后台消息可以 70ms（前端按消息序号排队）；真鼠标要等一帧 + 输入采样窗口。
        let hold = if hold_ms == 0 {
            if foreground {
                FOREGROUND_CLICK_HOLD_MS
            } else {
                DEFAULT_CLICK_HOLD_MS
            }
        } else {
            hold_ms
        };
        let mode = if foreground {
            bot_input::MouseMode::Foreground
        } else {
            bot_input::MouseMode::Background
        };
        mouse
            .click_norm_with(x, y, hold, mode)
            .map_err(|e| anyhow::anyhow!("发鼠标失败：{e}"))?;

        // 不逐次打点：正式版 `BackgroundMouse.ClickAsync` 也是零日志。
        // 「点了哪儿」由模块的决策行说明（`国服天梯：点「下一步」(0.870,0.920)…`），
        // 这里再补一条只有 hold 毫秒数不同、信息量为零。
        Ok(())
    }

    fn key_press(&mut self, vk: i32, hold_ms: u32) -> anyhow::Result<()> {
        let Some(kb) = self.keyboard.as_ref() else {
            anyhow::bail!("没有游戏窗口句柄，无法发后台键盘（演练模式只支持手柄动作）");
        };
        let hold = if hold_ms == 0 { KEY_HOLD_MS } else { hold_ms };
        kb.tap(vk, hold)
            .map_err(|e| anyhow::anyhow!("发后台键盘失败：{e}"))?;

        // 同上：不逐次打点，模块层已经记了「按了什么键、为什么」。
        Ok(())
    }

    fn report_stats(&mut self, _stats: &EngineStats) {
        // 统计由 worker 层统一上报，这里不重复
    }

    fn now_ms(&mut self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// 把最近一帧交出去（右栏实时画面）。
    ///
    /// 用 `take()` 而不是 `clone()`：帧是几 MB 的像素，每秒几十次复制会吃掉 CPU。
    /// 取走之后等下一帧 `observe` 再填，右栏最多显示「上一帧」——视觉上无差别。
    fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        let f = self.last_frame.take()?;
        Some((f.bgra, f.w, f.h))
    }

    /// 把本帧的 OCR 结果交给引擎（模块状态机用它判定菜单）。
    fn ocr_result(&mut self) -> Option<bot_engine::OcrSnapshot> {
        Some(self.last_ocr.clone())
    }

    /// 借出本帧像素给模块跑像素探针（**不取走**）。
    ///
    /// 与 `preview_frame()` 的 `take` 不同：同一帧要同时供右栏画面和模块判定，
    /// 取走会让界面黑一帧。国服赛后「球员评价」页的推进键是那块白色大卡本身，
    /// 没有可 OCR 的按钮文字，只能靠 `bot_vision::locate_result_card` 在像素上找。
    fn frame_bgra(&mut self) -> Option<(&[u8], u32, u32)> {
        let f = self.last_frame.as_ref()?;
        Some((f.bgra.as_slice(), f.w, f.h))
    }

    /// 上一帧是不是全黑（引擎据此挂起整拍决策 / 放弃 GDI+停靠组合）。
    fn last_frame_blind(&self) -> bool {
        self.last_was_black
    }

    /// 当前抓帧后端是不是 GDI PrintWindow 兜底。
    fn capture_backend_is_gdi(&self) -> bool {
        self.capturer.backend_name() == "gdi"
    }

    /// 本帧对「掉线重连弹窗」的识别结论。
    ///
    /// 识别本身在 `bot_vision::reconnect`（像素版式 + 弹窗带文字）；这里只负责把
    /// `bot_engine::OcrSnapshot` 转成 `bot_vision::OcrResult` 后跑一次判定，再把结论
    /// 折成引擎的中性结构。三档确认（文字一票通过 / 版式要连两轮）由引擎的
    /// `ReconnectWatch` 维护 —— 它要在冷却与日志节流上跟节拍对齐。
    ///
    /// 为什么识别放这里而不是引擎里：`bot-engine` 不依赖 `bot-vision`
    /// （否则引擎单测要拖进整条视觉链路），所以引擎只吃结论。
    fn reconnect_probe(&mut self) -> Option<bot_engine::ReconnectProbe> {
        let ocr = if self.last_ocr.words.is_empty() {
            None
        } else {
            Some(crate::brain_adapter::snapshot_to_ocr(&self.last_ocr))
        };
        let frame = self
            .last_frame
            .as_ref()
            .map(|f| (f.bgra.as_slice(), f.w, f.h));
        let probe = bot_vision::reconnect::probe_hit(ocr.as_ref(), frame)?;
        Some(bot_engine::ReconnectProbe {
            text_evidence: probe.text_evidence,
            action: match probe.action {
                bot_vision::ReconnectAction::PressConfirm => {
                    bot_engine::ReconnectAction::PressConfirm
                }
                bot_vision::ReconnectAction::UpThenConfirm => {
                    bot_engine::ReconnectAction::UpThenConfirm
                }
                bot_vision::ReconnectAction::DownThenConfirm => {
                    bot_engine::ReconnectAction::DownThenConfirm
                }
            },
            note: probe.note,
        })
    }

    /// 弹窗焦点识别（对应 C# `PopupBrain.Decide`）。
    ///
    /// 只在引擎判到 `Screen::HasConfirm` 时被调。识别本身在 `bot_vision::popup`，
    /// 这里只把中性结论翻成引擎的动作枚举。
    fn popup_probe(&mut self) -> Option<bot_engine::PopupProbe> {
        let ocr = if self.last_ocr.words.is_empty() {
            None
        } else {
            Some(crate::brain_adapter::snapshot_to_ocr(&self.last_ocr))
        };
        let frame = self
            .last_frame
            .as_ref()
            .map(|f| (f.bgra.as_slice(), f.w, f.h));
        let (action, note) = bot_vision::popup::decide(ocr.as_ref(), frame);
        Some(bot_engine::PopupProbe {
            action: match action {
                bot_vision::PopupAction::None => bot_engine::PopupAction::None,
                bot_vision::PopupAction::PressConfirm => bot_engine::PopupAction::PressConfirm,
                bot_vision::PopupAction::UpThenConfirm => bot_engine::PopupAction::UpThenConfirm,
                bot_vision::PopupAction::DownThenConfirm => {
                    bot_engine::PopupAction::DownThenConfirm
                }
            },
            note,
        })
    }

    fn liveness_signature(&mut self) -> Option<String> {
        Self::liveness_signature_of(&self.last_ocr)
    }

    /// 本地时间（作息调度用）。
    ///
    /// 直接走 Win32 `GetLocalTime`：系统时区与夏令时都由它处理完，这里拿到的
    /// 就是用户墙上看到的时间 —— 用户设的「09:00 开始」指的就是它。
    fn local_now(&self) -> Option<(i64, u32)> {
        bot_sys::local_day_and_minute()
    }

    fn last_timing(&self) -> Option<bot_engine::IoTiming> {
        Some(self.last_timing)
    }

    /// 跑一次完整的输入活性探测序列（对应 C# `InputLivenessProbe.ProbeAsync`）。
    ///
    /// 依次按 下 / A / B，每次之后**强制重读一次**页面文字（绕过 900ms 节流），
    /// 任何一次变了就判活。只按这三下是因为它们本来就是「卡住时 bot 会按的键」，
    /// 不会引入额外副作用。
    ///
    /// 为什么每次都要强制重读：`drain_ocr()` 里拿到的可能是按键**之前**那一帧的
    /// 缓存结果 —— 不强制刷新，「按了没反应」与「按了但读到旧帧」分不开。
    fn liveness_probe(&mut self) -> Option<bool> {
        // 没有视觉服务（纯探针模式）：判不了，交回调用方保守处理。
        self.vision.as_ref()?;
        let before = Self::liveness_signature_of(&self.last_ocr)?;
        const SEQ: [bot_input::Button; 3] = [
            bot_input::Button::Down,
            bot_input::Button::A,
            bot_input::Button::B,
        ];
        let mut steps = String::new();
        for button in SEQ {
            let hold = self.pacing.hold_ms(130);
            if let Err(e) = self.pad.tap(button, hold) {
                self.log("Warn", &format!("输入活性探测：发 {} 失败：{e}", button.label()));
                return Some(true);
            }
            std::thread::sleep(std::time::Duration::from_millis(
                bot_engine::liveness::PROBE_STEP_DELAY_MS,
            ));
            let now = self.force_ocr_signature();
            steps.push_str(&format!(
                "{}:{} ",
                button.label(),
                if now.as_deref() == Some(before.as_str()) {
                    "无变化"
                } else {
                    "变化"
                }
            ));
            if now.as_deref() != Some(before.as_str()) {
                self.log("Debug", &format!("输入活性探测：{steps}"));
                return Some(true);
            }
        }
        self.log("Warn", &format!("输入活性探测：{steps}"));
        Some(false)
    }


    /// 「右下角下一步」快通道（对应 C# `MatchBrain.Decide.cs:34-61`）。
    ///
    /// 三条否决（弹窗带取消词 / 设置难度面板 / 右下角没有推进键）都由
    /// `bot_vision::quick` 判完，这里只负责挑入口：
    /// - 比赛内用 `in_match_advance`（多一条「跳过比赛 / 过场回放」的像素兜底）；
    /// - 其它页用 `quick_advance`（只认「下一步 / 继续」与右下角蓝键）。
    ///
    /// 为什么按 `last_screen` 分流而不是让上层再传一次：`EngineIo::quick_hint`
    /// 拿不到当前屏，而 `last_screen` 就是这拍 `observe()` 刚写进去的那一个。
    fn quick_hint(&mut self) -> Option<bot_engine::QuickHint> {
        let ocr = if self.last_ocr.words.is_empty() {
            None
        } else {
            Some(crate::brain_adapter::snapshot_to_ocr(&self.last_ocr))
        };
        let frame = self
            .last_frame
            .as_ref()
            .map(|f| (f.bgra.as_slice(), f.w, f.h));
        let hit = if self.last_screen == Screen::InMatch {
            bot_vision::quick::in_match_advance(ocr.as_ref(), frame)
                .or_else(|| bot_vision::quick::quick_advance(ocr.as_ref(), frame))
        } else {
            bot_vision::quick::quick_advance(ocr.as_ref(), frame)
        }?;
        Some(bot_engine::QuickHint {
            reason: hit.reason,
            note: hit.note,
            hold_ms: hit.hold_ms,
        })
    }

    /// 把当前帧存成训练样本：`<data>/trainingframes/<yyyyMMdd>/<HHmmss_fff>_<tag>.png`
    /// 外加同名 `.txt`（tag / reason / time 三行）。
    ///
    /// 与正式版 `BotEngine.DumpTrainingFrame` 同一套目录约定，方便两边样本混着用。
    /// 差异：正式版写 JPEG（质量 88），这里写 PNG —— `image` crate 在本项目关了默认特性，
    /// 没有 jpeg 编码器；PNG 无损，对训练反而更好，代价是单张大约 3~5 倍。
    ///
    /// 任何失败都只写日志、不 panic：采不到一张样本不该让整场会话失败。
    fn capture_frame(&mut self, tag: &str, reason: &str) {
        let Some(dir) = self.data_dir.clone() else {
            self.log("Warn", "存训练帧：未指定数据目录，已跳过");
            return;
        };
        // 用 clone 而不是 take：`preview_frame()` 也靠 `last_frame` 供右栏画面，
        // take 走会让这一拍的预览黑掉一帧（用户看到闪一下）。
        let Some(frame) = self.last_frame.clone() else {
            self.log("Warn", &format!("存训练帧：当前没有可用帧（{tag}）"));
            return;
        };
        let (y, mo, d, h, mi, s) = bot_sys::filelog::now_parts6();

        // 标签来自模块常量，但仍要过一遍白名单：块里将来若有人把 OCR 文本当标签传进来，
        // 名里带 `\` `/` `:` 会直接把路径写到别处去。
        let safe_tag: String = tag
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let day_dir = dir.join("trainingframes").join(format!("{y:04}{mo:02}{d:02}"));
        if let Err(e) = std::fs::create_dir_all(&day_dir) {
            self.log("Warn", &format!("存训练帧：建目录失败 {e}"));
            return;
        }
        let stem = format!("{h:02}{mi:02}{s:02}_{safe_tag}");
        let png_path = day_dir.join(format!("{stem}.png"));
        match write_bgra_png(&frame.bgra, frame.w, frame.h, &png_path) {
            Ok(()) => {
                let side = format!(
                    "tag={tag}\nreason={reason}\ntime={y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}\n"
                );
                let _ = std::fs::write(day_dir.join(format!("{stem}.txt")), side);
                self.log("Success", &format!("已存训练帧：{}", png_path.display()));
            }
            Err(e) => self.log("Warn", &format!("存训练帧失败：{e}")),
        }
    }
}

impl RealIo {
    /// 开发者页两个采集开关的实际执行点（每帧调一次）。
    ///
    /// 与正式版的分工一致：`FrameDump` 是「按固定间隔无脑存」，给 YOLO 攒训练集；
    /// `Learning.CollectSuspicious` 是「只在判定可疑时存」，给排障用。
    /// 两者都**只写图片，绝不改变任何判定结果**。
    fn run_telemetry(&mut self, screen: bot_engine::decide::Screen, stale: bool) {
        let now = self.now_ms();

        // ① 按间隔存帧。
        if let Some(interval) = self.frame_dump {
            if dump_due(self.last_dump_ms, now, interval) && self.last_frame.is_some() {
                self.last_dump_ms = Some(now);
                self.save_frame_dir("captures", "dump", "按间隔自动存帧");
            }
        }

        // ② 可疑帧：只在「真的可疑」时存，并按原因各自节流。
        let Some(throttle_s) = self.suspicious_throttle_s else {
            return;
        };
        // 判定可疑的四条依据，全部是「这一拍它可能看错了」的信号。
        let reason: Option<&'static str> = if screen == bot_engine::decide::Screen::Unknown {
            Some("unknown_screen")
        } else if stale {
            Some("stale_frame")
        } else if self.last_ocr.words.is_empty() {
            Some("empty_ocr")
        } else if self.stale_streak >= 8 {
            Some("stuck")
        } else {
            None
        };
        let Some(reason) = reason else { return };
        let gap = (throttle_s.max(1) as u64) * 1000;
        let due = match self.last_suspicious_ms.get(reason) {
            None => true,
            Some(t) => now.saturating_sub(*t) >= gap,
        };
        if !due {
            return;
        }
        self.last_suspicious_ms.insert(reason, now);
        self.save_frame_dir("suspicious", reason, &format!("可疑帧：{reason}"));
    }

    /// 把最近一帧存到 `<data>/<sub>/<yyyyMMdd>/<HHmmss>_<tag>.png` + 同名 `.txt`。
    ///
    /// 与 `capture_frame` 的区别只有目录与来源：这里给「开发者页两个开关」用，
    /// 那边给「模块主动请求存训练帧」用。落盘逻辑共用同一套写法。
    fn save_frame_dir(&mut self, sub: &str, tag: &str, reason: &str) {
        let Some(dir) = self.data_dir.clone() else {
            return; // 没数据目录就静默跳过：这是开发者选项，不该在正常使用里刷日志
        };
        let Some(frame) = self.last_frame.clone() else {
            return;
        };
        match write_tagged_frame(&dir, sub, tag, reason, &frame.bgra, frame.w, frame.h) {
            Some(p) => self.log("Debug", &format!("已存{reason}：{}", p.display())),
            None => {}
        }
    }
}

/// 把一帧写到 `<root>/<sub>/<yyyyMMdd>/<HHmmss>_<tag>.png` + 同名 `.txt`。
///
/// 抽成自由函数（不吃 `self`）是为了能在不构造 `RealIo` 的前提下单测落盘——
/// 抓帧器、手柄、OCR 全都要真设备，单测里编不出来。
/// 返回写出的 PNG 路径；建目录或写图失败返回 `None`（调用方只记日志，不打断会话）。
fn write_tagged_frame(
    root: &std::path::Path,
    sub: &str,
    tag: &str,
    reason: &str,
    bgra: &[u8],
    w: u32,
    h: u32,
) -> Option<std::path::PathBuf> {
    let (y, mo, d, hh, mi, ss) = bot_sys::filelog::now_parts6();
    // 标签来自模块常量，但仍要过白名单：块里将来若有人把 OCR 文本当标签传进来，
    // 名里带 `\` `/` `:` 会直接把路径写到别处去。
    let safe: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let day_dir = root.join(sub).join(format!("{y:04}{mo:02}{d:02}"));
    std::fs::create_dir_all(&day_dir).ok()?;
    let png_path = unique_png_path(&day_dir, &format!("{hh:02}{mi:02}{ss:02}_{safe}"));
    write_bgra_png(bgra, w, h, &png_path).ok()?;
    let side = format!(
        "tag={tag}\nreason={reason}\ntime={y:04}-{mo:02}-{d:02} {hh:02}:{mi:02}:{ss:02}\n"
    );
    let _ = std::fs::write(png_path.with_extension("txt"), side);
    Some(png_path)
}

/// 挑一个不覆盖已有文件的 PNG 路径。///
/// 同一秒内同类可能连存两张（间隔拉到 2 秒、或可疑帧两种原因同时成立），
/// 直接 `{stem}.png` 会把前一张顶掉——训练集里丢样本是最难发现的问题。
/// 100 张封顶：真撞到这个量说明间隔配置有问题，宁可覆盖也不要无限找。
fn unique_png_path(dir: &std::path::Path, stem: &str) -> std::path::PathBuf {
    let first = dir.join(format!("{stem}.png"));
    if !first.exists() {
        return first;
    }
    for n in 1..100 {
        let p = dir.join(format!("{stem}_{n}.png"));
        if !p.exists() {
            return p;
        }
    }
    first
}

/// 该不该现在存一张（纯函数，便于单测）。
///
/// 首次调用（`last: None`）立刻存：刚开跑的那一帧往往正是用户想看的界面，
/// 等满一个间隔才存第一张，等于把最有用的样本丢了。
/// 间隔下限 2000ms —— 更密只会产生大量近似重复帧（正式版注释同此）。
fn dump_due(last: Option<u64>, now: u64, interval_ms: i32) -> bool {
    match last {
        None => true,
        Some(t) => now.saturating_sub(t) >= interval_ms.max(2000) as u64,
    }
}

/// 把紧凑的 BGRA 缓冲写成 PNG（R/B 换序）。
/// 抓帧缓冲没有 stride 填充（`CapturedFrame` 只有 `bgra/w/h`），所以按 `w*4` 逐行切。
fn write_bgra_png(
    bgra: &[u8],
    w: u32,
    h: u32,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;

    let row_bytes = (w as usize) * 4;
    let mut rgba = Vec::with_capacity(row_bytes * h as usize);
    for y in 0..h as usize {
        let start = y * row_bytes;
        let end = start + row_bytes;
        if end <= bgra.len() {
            for px in bgra[start..end].chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        } else {
            rgba.extend(std::iter::repeat_n(0u8, row_bytes));
        }
    }
    writer.write_image_data(&rgba)?;
    Ok(())
}

/// 用 OCR 文字纠正探针的粗分类。
///
/// 探针能做的：「这页是亮底/深色/大片绿」。
/// OCR 能做的：「这页写着『选择赛事等级』，所以是难度页」。
/// 两者都不完整，合起来才够：探针兜底 OCR 读不到的页（加载页/纯图形页），
/// OCR 纠正探针分不清的页（深色主页 vs 深色比赛 HUD）。
fn refine_with_ocr(
    probe_screen: Screen,
    probe_evidence: String,
    ocr: &bot_engine::OcrSnapshot,
) -> (Screen, String) {
    if ocr.words.is_empty() {
        return (probe_screen, probe_evidence);
    }

    // 拼出整帧文本用于关键词判断
    let joined: String = ocr
        .words
        .iter()
        .map(|w| bot_vision::OcrText::new(&w.text).norm().to_string())
        .collect::<Vec<_>>()
        .join("");

    // 结算/评价页：出现「评价」「结算」「获得」「经验」等
    const RESULT_WORDS: [&str; 6] = ["评价", "结算", "获得", "经验值", "比赛结束", "全场"];
    // 弹窗：确认/取消/继续
    const POPUP_WORDS: [&str; 5] = ["确认", "取消", "继续", "下一步", "是否"];
    // 比赛内：比分 + HUD 词
    const MATCH_WORDS: [&str; 5] = ["上半场", "下半场", "补时", "换人", "阵型"];

    // 关键词也要归一化后再比（OCR 文本已归一化，两边必须同口径）
    let has = |set: &[&str]| {
        set.iter().any(|k| {
            let nk = bot_vision::OcrText::new(*k);
            joined.contains(nk.norm())
        })
    };

    let evidence = format!("{probe_evidence} · OCR:{}词", ocr.words.len());

    if has(&RESULT_WORDS) {
        return (Screen::FullTime, format!("{evidence} · 命中结算词"));
    }
    if has(&POPUP_WORDS) {
        return (Screen::HasConfirm, format!("{evidence} · 命中弹窗词"));
    }
    if has(&MATCH_WORDS) {
        return (Screen::InMatch, format!("{evidence} · 命中比赛词"));
    }

    // OCR 没命中任何强特征：信探针
    (probe_screen, evidence)
}

/// 让路编排的真实设备实现（对接 `bot_input::SlotIo`）。
///
/// 只做设备动作，不发任何按键 —— 正式版特意写明「改正动作一律留给调用方决定，
/// 绝不在游戏运行中擅自惊动设备」，这里也一样：`reconnect` 会拔插虚拟手柄，
/// 只有 [`RealIo::attach_vigem`] 这种「刚开始跑、还没进游戏」的时机才该调它。
struct VigemSlotIo {
    /// `None` 只在 `reconnect` 中间短暂出现（旧手柄已丢、新手柄还没插上）。
    pad: Option<bot_input::VigemPad>,
    exe_dir: std::path::PathBuf,
    /// 攒起来的日志。编排跑完再一次性吐给 GUI，避免日志和动作交错看不明白。
    log: Vec<(&'static str, String)>,
}

impl bot_input::SlotIo for VigemSlotIo {
    fn witness(&mut self) -> bot_input::vigem::WitnessResult {
        match self.pad.as_mut() {
            Some(pad) => pad.witness_self(),
            // 手柄正在重插：这一拍读到的必然是「slot0 上没有我们的微码」。
            None => bot_input::vigem::WitnessResult {
                slot0_occupied: bot_input::vigem::slot0_occupied(),
                virtual_in_slot0: false,
                lx: 0,
                ly: 0,
            },
        }
    }

    fn slot0_occupied(&mut self) -> bool {
        bot_input::vigem::slot0_occupied()
    }

    fn enabled_physical_nodes(&mut self) -> usize {
        bot_padctl::enabled_physical_count()
    }

    fn hide_physical(&mut self) -> bot_input::HideReport {
        let r = bot_padctl::disable_all_physical(&self.exe_dir);
        bot_input::HideReport {
            // 本进程内直接调 `CM_Disable_DevNode`，内核立刻注销，短等即可。
            in_process: true,
            message: r.message,
        }
    }

    fn reconnect(&mut self) -> Result<(), String> {
        // 顺序照正式版 `ReconnectAndWitnessAsync`：断开 → 等卸载 → 等 slot0 释放 → 重连。
        // `VigemPad` 没有单独的 disconnect 接口，`Drop` 里已经做了 release_all + unplug，
        // 所以直接丢就是「断开」。
        drop(self.pad.take());
        std::thread::sleep(std::time::Duration::from_millis(
            bot_input::slot_witness::RECONNECT_SETTLE_MS,
        ));

        let mut waited = 0u64;
        while bot_input::vigem::slot0_occupied()
            && waited < bot_input::slot_witness::SLOT_FREE_WAIT_MS
        {
            std::thread::sleep(std::time::Duration::from_millis(
                bot_input::slot_witness::SLOT_FREE_POLL_MS,
            ));
            waited += bot_input::slot_witness::SLOT_FREE_POLL_MS;
        }

        // 宽松模式：就是要抢 slot0，不再等 5 秒白等。
        let pad = bot_input::VigemPad::connect_with(true)?;
        self.pad = Some(pad);
        Ok(())
    }

    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }

    fn log(&mut self, level: &str, message: &str) {
        let level = match level {
            "Error" => "Error",
            "Warn" => "Warn",
            "Debug" => "Debug",
            _ => "Info",
        };
        self.log.push((level, message.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::{capture_candidates, dump_due, unique_png_path, write_bgra_png, write_tagged_frame};

    #[test]
    fn candidates_start_with_configured() {
        let c = capture_candidates("wgc", false);
        assert_eq!(c[0], "wgc", "用户配置必须排第一");
    }

    #[test]
    fn candidates_include_fallbacks() {
        let c = capture_candidates("wgc", false);
        assert!(c.contains(&"dxgi"), "应包含 dxgi 兜底");
        assert!(c.contains(&"gdi"), "应包含 gdi 兜底");
    }

    #[test]
    fn candidates_do_not_duplicate() {
        // 配置成 dxgi 时不该出现两次
        let c = capture_candidates("dxgi", false);
        let count = c.iter().filter(|x| **x == "dxgi").count();
        assert_eq!(count, 1, "不该重复，实际 {c:?}");
    }

    #[test]
    fn unknown_backend_still_gets_fallbacks() {
        // 配置写错（拼写错误）也要能兜底
        let c = capture_candidates("nonexistent", false);
        assert!(c.contains(&"dxgi"));
        assert!(c.contains(&"gdi"));
    }

    #[test]
    fn gdi_configured_has_no_duplicate() {
        let c = capture_candidates("gdi", false);
        let count = c.iter().filter(|x| **x == "gdi").count();
        assert_eq!(count, 1, "实际 {c:?}");
    }

    #[test]
    fn parking_drops_dxgi_entirely() {
        // 停靠时窗口移出屏幕 → DXGI 桌面复制只能抓到黑帧，必须整条链都剔掉
        for configured in ["wgc", "dxgi", "gdi", "nonexistent"] {
            let c = capture_candidates(configured, true);
            assert!(
                !c.contains(&"dxgi"),
                "停靠时不该出现 dxgi（配置 {configured}，实际 {c:?}）"
            );
            assert!(c.contains(&"wgc") || c.contains(&"gdi"), "实际 {c:?}");
        }
    }

    #[test]
    fn parking_with_dxgi_configured_falls_back_to_wgc() {
        // 用户选了 dxgi 但开了停靠：不能把 dxgi 留在第一位，否则第一帧就是黑的
        let c = capture_candidates("dxgi", true);
        assert_eq!(c[0], "wgc", "实际 {c:?}");
    }


    use super::*;
    use bot_vision::ProbeResult;

    fn th() -> ProbeThresholds {
        ProbeThresholds::default()
    }

    #[test]
    fn blank_page_is_loading() {
        let p = ProbeResult {
            corner_content_ratio: 0.001,
            mean_luma: 0.1,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(classify(&p, &th()).0, Screen::Loading);
    }

    #[test]
    fn green_menu_card_is_not_result() {
        // ★2026-12-01 实机回归：国服主界面（大片绿卡 + 绿色赛季横幅）
        // 全帧绿 0.0953、中央草地绿 0.2455、亮度 0.257 — 旧实现按
        // `green_ratio > 0.012` 判成 ResultConfirm，模块在主界面上连按 A
        // 45 秒后被「页面超时：赛后结算」杀掉。现在必须判 MatchMenu。
        let p = ProbeResult {
            corner_content_ratio: 0.48,
            mean_luma: 0.257,
            green_ratio: 0.0953,
            pitch_ratio: 0.2455,
            dark_pitch_ratio: 0.115,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(
            classify(&p, &th()).0,
            Screen::MainMenu,
            "国服主界面不是赛后结算页"
        );
    }

    #[test]
    fn real_pitch_frame_is_in_match() {
        // 比赛帧实测：中央草地绿 0.8185（C# 标定 0.819）、下半屏偏绿 0.99
        let p = ProbeResult {
            corner_content_ratio: 0.9,
            mean_luma: 0.45,
            green_ratio: 0.4545,
            pitch_ratio: 0.8185,
            dark_pitch_ratio: 0.9904,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(classify(&p, &th()).0, Screen::InMatch);
    }

    #[test]
    fn dark_night_pitch_is_in_match_via_dark_ratio() {
        // 夜场草地被压暗，亮草地绿判据全灭 → 靠下半屏偏绿接住
        let p = ProbeResult {
            corner_content_ratio: 0.9,
            mean_luma: 0.12,
            green_ratio: 0.02,
            pitch_ratio: 0.02,
            dark_pitch_ratio: 0.98,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(classify(&p, &th()).0, Screen::InMatch);
    }

    #[test]
    fn light_page_is_menu() {
        let p = ProbeResult {
            corner_content_ratio: 0.5,
            mean_luma: 0.8,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(classify(&p, &th()).0, Screen::MainMenu);
    }

    #[test]
    fn dark_full_page_is_neutral_not_in_match() {
        // 深色满幅画面**不能**判成 InMatch。
        //
        // 「角区有内容」对任何深色画面都成立（壁纸/菜单/列表），
        // 而 InMatch 在状态机里意味着「不按键」——误判会让引擎彻底停摆。
        // 实测第 24-25 轮：桌面被误判，7 帧全程 Wait。
        //
        // 真正的比赛内由「画面是球场」探针与 OCR 文字判定，深色画面只给中性值。
        let p = ProbeResult {
            corner_content_ratio: 0.6,
            mean_luma: 0.3,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.02,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(
            classify(&p, &th()).0,
            Screen::MainMenu,
            "深色满幅应给中性值，不是 InMatch"
        );
    }

    #[test]
    fn ocr_overrides_probe_for_in_match() {
        // 探针给 MatchMenu，但 OCR 读到「上半场」→ 应升级为 InMatch
        let probe = ProbeResult {
            corner_content_ratio: 0.6,
            mean_luma: 0.3,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        let (base, ev) = classify(&probe, &th());
        assert_eq!(base, Screen::MainMenu);

        let mut ocr = bot_engine::OcrSnapshot::default();
        ocr.words.push(bot_engine::OcrSnapshotWord {
            text: "上半场".into(),
            x: 0.5,
            y: 0.5,
            w: 0.1,
            h: 0.03,
        });
        let (refined, _) = refine_with_ocr(base, ev, &ocr);
        assert_eq!(refined, Screen::InMatch, "OCR 优先，应升级为 InMatch");
    }

    #[test]
    fn result_words_alone_give_result_confirm() {
        // 结算页现在只由 OCR 词认定（探针不再碰 ResultConfirm）
        let probe = ProbeResult {
            corner_content_ratio: 0.5,
            mean_luma: 0.12,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        let (base, ev) = classify(&probe, &th());
        assert_eq!(base, Screen::MainMenu);

        let mut ocr = bot_engine::OcrSnapshot::default();
        ocr.words.push(bot_engine::OcrSnapshotWord {
            text: "比赛结束".into(),
            x: 0.5,
            y: 0.3,
            w: 0.2,
            h: 0.04,
        });
        let (refined, _) = refine_with_ocr(base, ev, &ocr);
        assert_eq!(refined, Screen::FullTime);
    }

    #[test]
    fn dark_with_low_corner_is_menu() {
        let p = ProbeResult {
            corner_content_ratio: 0.2,
            mean_luma: 0.25,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        assert_eq!(classify(&p, &th()).0, Screen::MainMenu);
    }

    #[test]
    fn evidence_contains_probe_numbers() {
        let p = ProbeResult {
            corner_content_ratio: 0.5,
            mean_luma: 0.8,
            green_ratio: 0.0,
            pitch_ratio: 0.0,
            dark_pitch_ratio: 0.0,
            badge_ratio: 0.0,
            blue_advance_ratio: 0.0,
        };
        let (_, ev) = classify(&p, &th());
        assert!(ev.contains("亮度"));
        assert!(ev.contains("角区"));
        assert!(ev.contains("草地"), "证据里要能看到球场判据的数值");
    }

    #[test]
    fn fingerprint_stable_for_same_data() {
        let data = vec![7u8; 100_000];
        assert_eq!(fingerprint(&data), fingerprint(&data));
    }

    #[test]
    fn fingerprint_ignores_single_pixel_noise() {
        // 单个字节变化是渲染噪声，不该算「换了一张画面」——
        // 否则每帧都被判成静帧失效，退避永远不复位。
        let a = vec![7u8; 100_000];
        let mut b = a.clone();
        b[50_000] = 200;
        assert_eq!(
            fingerprint(&a),
            fingerprint(&b),
            "单像素抖动不该改变指纹（抗噪）"
        );
    }

    #[test]
    fn fingerprint_detects_region_change() {
        // 整块区域变化（界面切换）必须被感知
        let a = vec![7u8; 100_000];
        let mut b = a.clone();
        for i in 40_000..60_000 {
            b[i] = 220;
        }
        assert_ne!(
            fingerprint(&a),
            fingerprint(&b),
            "大面积变化必须改变指纹"
        );
    }

    #[test]
    fn fingerprint_handles_empty() {
        // 不能 panic
        assert_eq!(fingerprint(&[]), 0);
    }

    #[test]
    fn png_round_trips_bgra_as_rgba() {
        // 2x2 图：左上纯蓝 (B=255)、右上纯红 (R=255)、左下纯绿、右下纯白。
        // BGRA 打包 → 写 PNG → 读回，必须拿到 RGBA（R/B 已换回）。
        let bgra: Vec<u8> = vec![
            255, 0, 0, 255, // BGRA 纯蓝
            0, 0, 255, 255, // BGRA 纯红
            0, 255, 0, 255, // BGRA 纯绿
            255, 255, 255, 255, // 白
        ];
        let path = std::env::temp_dir().join("pitch_test_bgra.png");
        let _ = std::fs::remove_file(&path);
        write_bgra_png(&bgra, 2, 2, &path).expect("写 PNG 不该失败");

        let decoder = png::Decoder::new(std::fs::File::open(&path).unwrap());
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(&buf[0..4], &[0, 0, 255, 255], "第一个像素应是纯红");
        assert_eq!(&buf[4..8], &[255, 0, 0, 255], "第二个像素应是纯蓝");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn png_pads_short_buffer_instead_of_failing() {
        // 抓帧偶尔会短一截（DXGI 在窗口缩放瞬间）。补齐成黑比整张丢了好。
        let bgra = vec![9u8; 4]; // 只有 1 个像素
        let path = std::env::temp_dir().join("pitch_test_short.png");
        let _ = std::fs::remove_file(&path);
        write_bgra_png(&bgra, 2, 2, &path).expect("短缓冲也应写得出来");
        assert!(path.is_file());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn first_dump_happens_immediately() {
        // 刚开跑那一帧往往正是用户想抓的界面，不能等满一个间隔。
        assert!(dump_due(None, 0, 10_000));
        assert!(dump_due(None, 123_456, 60_000));
    }

    #[test]
    fn dump_respects_interval_and_floor() {
        assert!(!dump_due(Some(1_000), 5_000, 10_000), "没到间隔不该存");
        assert!(dump_due(Some(1_000), 11_000, 10_000), "到间隔该存");
        // 间隔配置成 500ms 也要按 2000ms 兜底，否则一晚几十万张。
        assert!(!dump_due(Some(0), 1_500, 500));
        assert!(dump_due(Some(0), 2_000, 500));
    }

    #[test]
    fn unique_path_never_overwrites() {
        let dir = std::env::temp_dir().join("pitch_test_unique");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = unique_png_path(&dir, "120000_dump");
        assert_eq!(a.file_name().unwrap(), "120000_dump.png");
        std::fs::write(&a, b"x").unwrap();
        let b = unique_png_path(&dir, "120000_dump");
        assert_eq!(b.file_name().unwrap(), "120000_dump_1.png", "同一秒第二张要换名");
        std::fs::write(&b, b"x").unwrap();
        let c = unique_png_path(&dir, "120000_dump");
        assert_eq!(c.file_name().unwrap(), "120000_dump_2.png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tagged_frame_writes_png_and_sidecar() {
        // 这条测的是「开发者页两个开关真的会落盘」——不构造 RealIo（要真设备），
        // 直接验证落盘函数：目录按日期分层、图能写出来、同名 .txt 里有 tag/reason。
        let root = std::env::temp_dir().join("pitch_test_tagged");
        let _ = std::fs::remove_dir_all(&root);
        let bgra = vec![10u8, 20, 30, 255, 40, 50, 60, 255]; // 2x1
        let p = write_tagged_frame(&root, "captures", "dump", "按间隔自动存帧", &bgra, 2, 1)
            .expect("应当写成功");
        assert_eq!(p.extension().unwrap(), "png");
        assert!(p.is_file());
        // 父目录必须是 captures/<8 位日期>
        let day = p.parent().unwrap();
        assert_eq!(day.parent().unwrap().file_name().unwrap(), "captures");
        assert_eq!(day.file_name().unwrap().to_string_lossy().len(), 8);
        let side = std::fs::read_to_string(p.with_extension("txt")).expect("侧车文件该在");
        assert!(side.contains("tag=dump"), "侧车要记标签：{side}");
        assert!(side.contains("reason=按间隔自动存帧"), "侧车要记原因：{side}");
        assert!(side.contains("time="), "侧车要记时间：{side}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tagged_frame_sanitises_hostile_tags() {
        // 标签若带路径分隔符，不能让它把文件写到别的目录去。
        let root = std::env::temp_dir().join("pitch_test_tagged2");
        let _ = std::fs::remove_dir_all(&root);
        let bgra = vec![1u8, 2, 3, 255];
        let p = write_tagged_frame(&root, "suspicious", "../evil/x", "r", &bgra, 1, 1)
            .expect("应当写成功");
        assert!(p.starts_with(root.join("suspicious")), "必须留在 suspicious 下：{}", p.display());
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.contains(".."), "文件名不能带 ..：{name}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
