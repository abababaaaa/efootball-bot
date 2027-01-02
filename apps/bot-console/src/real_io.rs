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
use bot_vision::OcrThrottle;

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
    capture_watch: CaptureWatch,
    force_warp: bool,
    pending_ocr_check: bool,
    /// 本次 `pending_ocr_check` 至少要消费的 OCR 请求序号（防止发键/黑屏前的旧回包误解锁）。
    ocr_check_min_seq: u64,
    pad: Box<dyn PadBackend>,
    /// 实际接管完成后的手柄后端描述（供 `engine_host` 更新会话启动日志，避免回退后仍打印「待连接」）。
    pad_backend_label: String,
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
    /// 最近一帧的像素探针摘要（供共享 24 界面分类器与活体球场豁免复用）。
    last_probe: bot_engine::classify::ProbeInput,
    /// 最近一次收到的 YOLO 检测分类计数（置信度 ≥ 0.45）。
    last_dets: bot_engine::classify::DetCounts,
    /// 最近一次收到的 YOLO 原始检测框（供模块精准定位按钮/选框/弹窗）。
    last_det_boxes: Vec<bot_engine::DetBox>,
    /// 最近一次 YOLO 返回的原始检测框总数（供界面「检测 N 框」显示）。
    last_det_total: usize,
    /// 最近一次收到有效 YOLO 检测结果的时刻（毫秒，相对 `started`；用于过期清零陈旧框）。
    last_det_at_ms: u64,
    /// 单调递增的画面帧编号（每次成功抓帧自增，随 Observation 上报引擎）。
    frame_seq: u64,
    /// 最近一次见到比赛画面或比赛起始页的时刻（90 秒窗口内才允许右上角徽标兜底 `InMatch`）。
    last_match_ctx_ms: Option<u64>,
    match_motion: MatchMotion,
    /// 最近一次见到启动标题页或未登录页的时刻（100 秒掉线重登窗口，门控登录弹窗链推进）。
    last_login_recovery_ms: Option<u64>,
    /// 当前运行的是否为国服模块（决定是否剔除右上角「跳过比赛✅」横幅绿勾误检）。
    is_cn: bool,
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
    /// 会话冷启动期间等待首帧 OCR 到达的拍数（避免首拍空词被判 Unknown 并立刻按 B 返回）。
    cold_start_ticks: u32,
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
    /// 上一次向 vision-svc 提交 OCR/YOLO 的单调毫秒（比赛内节流用）。
    last_vision_submit_ms: Option<u64>,
    /// 当前帧的 UI 区域 dHash（抗背景流光，见 `bot_vision::ui_dhash`）。
    last_dhash: u64,
    /// 上一次真正提交 OCR 时的 dHash：UI 区域没变（汉明距离 ≤ 3）就不重复推理。
    last_submit_dhash: Option<u64>,
    submitted_ui: Option<LocalUi>,
    unchanged_since_submit: bool,
    release_qpc: Option<i64>,
    /// 刚按过键 / 点过鼠标：下一拍必须立刻重读（动作后闭环验证）。
    force_ocr: bool,
    /// 上一发 OCR 用的语义 ROI；ROI 读到 0 词时下一发自动回退全图。
    last_roi: crate::ort_ocr::OcrRoi,
    roi_force_full: bool,
    /// 动作后闭环监听：`(动作时刻 dHash, 动作时刻 ms, 上次轮询 dHash)`。
    action_watch: Option<(u64, u64, Option<u64>)>,
    /// `observe` 抓帧超时（毫秒）：默认 200；闭环监听预取时临时置 0（非阻塞）。
    grab_timeout_ms: u32,
    /// 当前帧是否存在居中灰白/半透明圆角弹窗大框。
    last_center_dialog_panel: bool,
    /// 当前帧右上角是否存在国际服跳过胶囊 `[≡ ▶]`。
    last_top_right_skip_capsule: bool,
    /// 上一帧是否处于赛中非稳态候选（右下蓝块/遮罩/弹窗/跳过胶囊/草地消失），用于边沿唤醒。
    last_match_candidate: bool,
    /// 赛中轻量探针刚检测到候选信号出现，本拍绕过 dHash 门控立刻提交 OCR。
    match_wake_event: bool,
    /// 轻量探针刚预取到的帧结果，供紧随其后的 `observe()` 直接复用，避免重复抓帧。
    cached_probe: Option<(Option<bot_engine::classify::ProbeInput>, String, u64, bool)>,
    /// 当前绑定的游戏窗口句柄（游戏重启后会更新）。
    active_hwnd: isize,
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
    /// 四边暗像素占比阈值（达到它 = 画面背后压着弹窗黑遮罩）。
    ///
    /// 标定（tools/probe_border_dark.py，56 张实机帧）：比赛帧 ≤0.13、
    /// 菜单/磁贴页 0.19~0.62、户内系统弹窗 0.87~1.00。
    pub mask_min: f32,
}

impl Default for ProbeThresholds {
    fn default() -> Self {
        Self {
            light_luma: 0.62,
            corner_content_min: 0.04,
            pitch_min: 0.30,
            dark_pitch_min: 0.60,
            mask_min: 0.55,
        }
    }
}

/// 抓帧后端候选顺序：固定优先 WGC，不可用时兜底 GDI（DXGI 已整体移除）。
pub fn capture_candidates(configured: &str, _park: bool) -> Vec<&str> {
    let mut out = if configured == "gdi" {
        vec!["gdi", "wgc"]
    } else {
        vec!["wgc", "gdi"]
    };
    out.dedup();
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
                            false,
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
            force_warp,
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
        force_warp: bool,
    ) -> Self {
        Self {
            capturer,
            force_warp,
            capture_watch: Default::default(),
            pending_ocr_check: false,
            ocr_check_min_seq: 0,
            pad: Box::new(DryRunPad::default()),
            pad_backend_label: "DryRun".to_string(),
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
            last_probe: bot_engine::classify::ProbeInput::default(),
            last_dets: bot_engine::classify::DetCounts::default(),
            last_det_boxes: Vec::new(),
            last_det_total: 0,
            last_match_ctx_ms: None,
            match_motion: Default::default(),
            last_login_recovery_ms: None,
            is_cn: false,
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
            cold_start_ticks: 0,
            last_det_at_ms: 0,
            frame_seq: 0,
            last_timing: bot_engine::IoTiming::default(),
            last_vision_submit_ms: None,
            last_dhash: 0,
            last_submit_dhash: None,
            submitted_ui: None,
            unchanged_since_submit: false,
            release_qpc: None,
            force_ocr: true,
            last_roi: crate::ort_ocr::OcrRoi::Full,
            roi_force_full: false,
            action_watch: None,
            grab_timeout_ms: 200,
            last_center_dialog_panel: false,
            last_top_right_skip_capsule: false,
            last_match_candidate: false,
            match_wake_event: false,
            cached_probe: None,
            active_hwnd: hwnd,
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
    /// 只在玩家 1 归属有冲突时让编排器处理实体手柄。
    pub fn attach_vigem(&mut self, exe_dir: &std::path::Path) -> bool {
        self.attach_vigem_with(exe_dir, true)
    }

    /// 按 `hide_physical` 开关决定是否禁用真实手柄，并把虚拟手柄插到玩家 1。
    pub fn attach_vigem_with(&mut self, exe_dir: &std::path::Path, hide_physical: bool) -> bool {
        let pad = match bot_input::VigemPad::connect_with(true) {
            Ok(pad) => pad,
            Err(e) => {
                self.takeover_blocked = Some(bot_input::vigem::takeover_blocked_message(
                    &format!("ViGEm 接管失败：{e}。请检查 ViGEmBus 驱动和服务后重试。"),
                ));
                return false;
            }
        };

        if pad.temporary_targets() > 0 {
            if let Some(sink) = self.log_sink.as_mut() {
                sink("Info", &format!(
                    "[输入] ViGEm 已重新分配槽位，释放 {} 个临时手柄，正在核验玩家 1",
                    pad.temporary_targets()
                ));
            }
        }
        let mut io = VigemSlotIo {
            pad: Some(pad),
            exe_dir: exe_dir.to_path_buf(),
            log: Vec::new(),
            disabled_physical: false,
        };
        let report = bot_input::slot_witness::verify_connected_pad(&mut io, hide_physical);
        self.pad_taken_over = io.disabled_physical;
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
                &report.message,
            ));
            self.release_pads(exe_dir);
            return false;
        };

        match report.outcome {
            bot_input::YieldOutcome::Ready | bot_input::YieldOutcome::Recovered => {
                let slot = pad.user_index();
                self.pad = Box::new(pad);
                self.pad_backend_label = match slot {
                    Some(i) => format!("ViGEm（虚拟手柄，玩家 1，slot {i}）"),
                    None => "ViGEm（虚拟手柄，玩家 1）".to_string(),
                };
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
                // 拔出后再恢复实体手柄，中止本次会话。
                drop(pad);
                self.release_pads(exe_dir);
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
                let diag = pad.proxy_diag();
                if let Some(sink) = self.log_sink.as_mut() {
                    if seen {
                        sink(
                            "Info",
                            &format!(
                                "手柄后端：XInputProxy（共享内存，接管玩家 1，proxyPid={}，calls={}）",
                                diag.pid, diag.calls
                            ),
                        );
                    } else {
                        sink(
                            "Warn",
                            &format!(
                                "代理手柄已就绪，但游戏还没读它（等了 {}ms，proxySeenMs={}，proxyPid={}，calls={}，flags=0x{:x}）——\
                                 确认 Binaries\\Win64 代理文件为最新且游戏是在投放之后重启的",
                                PROXY_PROBE_TIMEOUT_MS,
                                diag.seen_ms,
                                diag.pid,
                                diag.calls,
                                diag.flags
                            ),
                        );
                    }
                }
                if seen {
                    self.pad = Box::new(pad);
                    self.pad_backend_label = format!("XInputProxy（PID {}）", diag.pid);
                }
                seen
            }
            Err(e) => {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Warn", &format!("XInputProxy 不可用：{e}"));
                }
                false
            }
        }
    }

    /// 对齐正式版 `v7.3.5` `BotEngine.cs:843-904`：
    /// 1) 代理正常时不操作设备，只有回退 ViGEm 才使用实体手柄开关；
    /// 2) 等代理握手；若游戏未读取代理（缺少 DLL 或投放后未重启游戏），输出精确目录诊断
    ///    并自动换回 ViGEmBus 接管 + 槽位核验；
    /// 3) 若换回 ViGEmBus 依然失败，写入 `[PAD_TAKEOVER_BLOCKED]` 由外层中止本次会话。
    pub fn attach_proxy_or_fallback(
        &mut self,
        target_mask: u32,
        exe_dir: &std::path::Path,
        hide_physical: bool,
        intl: bool,
    ) -> bool {
        if self.attach_proxy(target_mask) {
            self.takeover_blocked = None;
            return true;
        }

        // 代理未被游戏读取：使用 inspect_proxy 精确诊断 1_3 / 1_4 与 ini 状态后自动回退 ViGEmBus
        let p = bot_sys::gamepath::profile(intl);
        let bin_dir = bot_sys::gamepath::game_bin_dir(p);
        let diag = match bin_dir.as_deref() {
            Some(dir) => match bot_sys::proxy::inspect_proxy(dir, p.game_exe_name) {
                bot_sys::proxy::ProxyStatus::Current => format!(
                    "代理尚未被游戏读取：{} 的 xinput1_3.dll / xinput1_4.dll 与 ini 均为最新，但游戏未回写读取状态。\
                     请排查：① 投放/更新 DLL 后是否已完全重启游戏；② Steam 该账号是否开启了 Steam Input / Overlay 接管；③ 可查看该目录下 xinput_proxy.log。",
                    dir.display()
                ),
                bot_sys::proxy::ProxyStatus::Outdated => format!(
                    "代理版本过旧：{} 里存在历史旧版 xinput1_3.dll / xinput1_4.dll。请在「设置 → 手柄与输入」重新投放并完全重启游戏。",
                    dir.display()
                ),
                bot_sys::proxy::ProxyStatus::Damaged => format!(
                    "代理文件不完整或配置不匹配：{} 的 xinput1_3.dll / xinput1_4.dll / xinput_proxy.ini 与当前服务器（{}）不一致。请在「设置 → 手柄与输入」重新一键投放并重启游戏。",
                    dir.display(),
                    bot_sys::proxy::normalize_target_process(p.game_exe_name)
                ),
                bot_sys::proxy::ProxyStatus::Unknown => format!(
                    "代理目录存在未知第三方 xinput1_3.dll / xinput1_4.dll（无 xinput_proxy.ini）：{}。请核实后在「设置 → 手柄与输入」重新投放。",
                    dir.display()
                ),
                bot_sys::proxy::ProxyStatus::Missing => format!(
                    "代理尚未被游戏读取：{} 里缺少 xinput1_3.dll / xinput1_4.dll。可在「设置 → 手柄与输入 → 投放代理到游戏目录」一键投放。",
                    dir.display()
                ),
            },
            None => "代理尚未被游戏读取（未能定位游戏的 Binaries\\Win64 目录）。".to_string(),
        };
        if let Some(sink) = self.log_sink.as_mut() {
            sink("Warn", &diag);
            sink("Warn", "尝试换回 ViGEmBus 虚拟手柄接管…");
        }

        if self.attach_vigem_with(exe_dir, hide_physical) {
            self.pad_backend_label = format!("{}（代理超时回退）", self.pad_backend_label);
            if let Some(sink) = self.log_sink.as_mut() {
                sink(
                    "Warn",
                    if hide_physical {
                        "已改用 ViGEmBus 虚拟手柄接管（代理 DLL 可留待下次重启游戏后再生效）。"
                    } else {
                        "已改用 ViGEmBus 虚拟手柄接管（代理超时回退）。若游戏仍不响应按键，请检查该 Steam 账号的 Steam Input 控制器设置，或完全重启游戏后重试。"
                    },
                );
            }
            return true;
        }

        if self.takeover_blocked.is_none() {
            let fail = bot_input::vigem::takeover_blocked_message(
                "手柄接管失败：进程内代理未被游戏读取，换回 ViGEmBus 也连不上 —— 游戏现在收不到任何按键，本次挂机不启动（先修好手柄接管再开始）。",
            );
            self.takeover_blocked = Some(fail);
        }
        false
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

    /// 标记当前会话是否为国服场景（传给 `bot_engine::classify::ClassifyContext::cn`）。
    pub fn set_cn(&mut self, cn: bool) {
        self.is_cn = cn;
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

    pub fn pad_backend_name(&self) -> &str {
        &self.pad_backend_label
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
        let (_, _, _, fresh) = self.grab_and_probe().ok()?;
        if !fresh { return None; }
        let frame = self.last_frame.as_ref()?;
        let vision = self.vision.as_mut()?;
        vision.upload_frame(&frame.bgra, frame.w, frame.h)?;
        let words = vision.ocr();
        // 活性探测走独立同步请求，不能替代下一次 observe 的复核。
        self.ocr_check_min_seq = vision.last_ocr_seq().saturating_add(1);
        // 即使返回 0 词也必须更新 `last_ocr`：按键后从文字弹窗切到空白加载/球场画面时，
        // 词表变空正是「按键已生效、画面已推进」的直接证据。
        self.last_ocr = crate::vision_client::to_snapshot(&words);
        Self::liveness_signature_of(&self.last_ocr)
    }

    /// 发过键/点击后调用：下一拍必须重读，并开始监听「目标 UI 区域变化并稳定」。
    fn arm_action_watch(&mut self) {
        let now = self.now_ms();
        self.refresh_navigation();
        self.action_watch = Some((self.last_dhash, now, None));
    }

    /// 抓一帧并跑全套像素探针，返回 `(探针摘要, 诊断文本, 帧指纹, 是否拿到新帧)`。
    fn grab_and_probe(
        &mut self,
    ) -> anyhow::Result<(Option<bot_engine::classify::ProbeInput>, String, u64, bool)> {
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
            .next_frame(self.grab_timeout_ms)
            .map_err(|e| anyhow::anyhow!("抓帧失败：{e}"))?;
        let received_ms = self.now_ms();
        let stamp = match &self.capturer {
            Capturer::Wgc(c) => Some(c.last_frame_time.Duration),
            Capturer::Gdi(_) => None,
        };
        let frame = frame.filter(|_| self.capturer.last_gdi_error().is_none()
            && after_release(&mut self.release_qpc, stamp));
        let captured_ms = stamp.filter(|&t| t > 0 && frame.is_some()).map_or(received_ms, |t| {
            received_ms.saturating_sub((qpc_100ns() - t).max(0) as u64 / 10_000)
        });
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
            // 缺帧交给 CaptureWatch，避免沿用上一拍的黑屏状态。
            self.last_was_black = false;
            return Ok((
                None,
                "抓帧超时（画面无变化）".into(),
                self.last_fingerprint,
                false,
            ));
        };

        // 全黑帧：窗口被遮挡 / 最小化 / 独占全屏 / **游戏自己的加载页**。连续两次就报出来。
        self.cached_probe = None;
        if bot_capture::mostly_black(&f) {
            self.black_streak = self.black_streak.saturating_add(1);
            self.last_was_black = true;
            let note = if self.black_streak >= 2 {
                format!("连续 {} 帧全黑：窗口可能被遮挡或最小化", self.black_streak)
            } else {
                "全黑帧".to_string()
            };
            return Ok((None, note, self.last_fingerprint, false));
        }
        self.black_streak = 0;
        self.last_was_black = false;

        // 比较连续帧，不能只靠稀疏 dHash 判定完全相同。保留抓帧时间和看门狗计数。
        self.unchanged_since_submit = self.unchanged_since_submit
            && reusable_menu(self.last_screen)
            && self.last_frame.as_ref().is_some_and(|old| {
                old.w == f.w && old.h == f.h && old.bgra == f.bgra
            });

        // 探针（像素统计）算进「取帧」：包含角区、亮度、草地/暗光草地、右上角徽标、右下角蓝键与整幅白底。
        let t_probe = Instant::now();
        let (probe, mostly_light, dhash) = bot_vision::probe_all_with_dhash(&f.bgra, f.w, f.h);
        self.last_dhash = dhash;
        self.last_center_dialog_panel = probe.has_center_dialog_panel;
        self.last_top_right_skip_capsule = probe.top_right_skip_capsule;
        let probe_input = to_probe_input(&probe, mostly_light);
        self.last_probe = probe_input;
        self.last_timing.frame_ms += t_probe.elapsed().as_secs_f64() * 1000.0;

        // 指纹（全帧哈希）单列：正式版专门优化过「哈希只算一次」。
        let t_hash = Instant::now();
        let fp = fingerprint(&f.bgra);
        self.last_timing.hash_ms = t_hash.elapsed().as_secs_f64() * 1000.0;

        let evidence = format_probe_evidence(&probe_input);
        self.last_frame = Some(CapturedFrame {
            bgra: f.bgra,
            w: f.w,
            h: f.h,
            at_ms: captured_ms,
        });

        Ok((Some(probe_input), evidence, fp, true))
    }
    /// 当前像素探针是否属于「纯踢球稳态」（草地充足、无暗遮罩、无右下蓝键、无弹窗与跳过胶囊）。
    fn is_steady_match_probe(&self) -> bool {
        steady_match_probe(
            &self.last_probe,
            self.last_center_dialog_panel,
            self.last_top_right_skip_capsule,
        )
    }
}

/// 纯踢球稳态判据（自由函数，便于在借用 `self.vision` 时调用）。
fn steady_match_probe(
    p: &bot_engine::classify::ProbeInput,
    center_dialog_panel: bool,
    top_right_skip_capsule: bool,
) -> bool {
    p.pitch_ratio >= 0.08
        && p.mask_dark_ratio <= 0.15
        && p.blue_advance_ratio <= 0.015
        && !center_dialog_panel
        && !top_right_skip_capsule
}

/// 把 `bot_vision::ProbeResult` + 白底判定映射为共享分类器的 [`bot_engine::classify::ProbeInput`]。
fn to_probe_input(
    p: &bot_vision::ProbeResult,
    mostly_light: bool,
) -> bot_engine::classify::ProbeInput {
    bot_engine::classify::ProbeInput {
        lineup_panels: p.lineup_panels,
        broadcast_score: p.broadcast_score,
        campaign_next: p.campaign_next,
        corner_content_ratio: p.corner_content_ratio,
        mean_luma: p.mean_luma,
        pitch_ratio: p.pitch_ratio,
        dark_pitch_ratio: p.dark_pitch_ratio,
        badge_ratio: p.badge_ratio,
        blue_advance_ratio: p.blue_advance_ratio,
        mostly_light,
        mask_dark_ratio: p.mask_dark_ratio,
    }
}

fn format_probe_evidence(p: &bot_engine::classify::ProbeInput) -> String {
    format!(
        "角区={:.3} 亮度={:.3} 草地={:.3}/{:.3} 徽标={:.3} 遮罩={:.3} 白底={}",
        p.corner_content_ratio,
        p.mean_luma,
        p.pitch_ratio,
        p.dark_pitch_ratio,
        p.badge_ratio,
        p.mask_dark_ratio,
        if p.mostly_light { 1 } else { 0 }
    )
}

// WGC SystemRelativeTime 与 QPC 同源，单位 100 ns。仅帧龄换算到 started 的毫秒域。
fn qpc_100ns() -> i64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
        fn QueryPerformanceCounter(value: *mut i64) -> i32;
    }
    static FREQ: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let hz = *FREQ.get_or_init(|| {
        let mut hz = 0;
        unsafe { QueryPerformanceFrequency(&mut hz) };
        hz
    });
    let mut ticks = 0;
    unsafe { QueryPerformanceCounter(&mut ticks) };
    if hz <= 0 { return 0; }
    (ticks as i128 * 10_000_000 / hz as i128) as i64
}

// GDI 同步抓取。WGC 时间缺失时丢弃首次排空帧池的结果，下一次再取。
fn after_release(fence: &mut Option<i64>, stamp: Option<i64>) -> bool {
    let Some(at) = *fence else { return true; };
    if let Some(t) = stamp {
        if t <= 0 || at <= 0 {
            *fence = None;
            return false;
        }
        if t <= at { return false; }
    }
    *fence = None;
    true
}

// 等待中的请求只由 VisionClient 的 can_submit_ocr 放行重试（含超时替换）。
fn should_submit_ocr(ready: bool, received: bool, pending: bool, due: bool) -> bool {
    ready && !received && (pending || due)
}

/// 无帧和静态菜单分开处理。仅比赛中的长时间逐像素重复需要复核。
#[derive(Default)]
struct CaptureWatch {
    unchanged_since: Option<u64>,
    last_rebuild: Option<u64>,
}

impl CaptureWatch {
    fn check(&mut self, now: u64, fresh: bool, same: bool, playing: bool) -> (bool, bool) {
        if fresh && (!same || !playing) {
            self.unchanged_since = None;
            return (false, false);
        }
        let age = now.saturating_sub(*self.unchanged_since.get_or_insert(now));
        let hold = !fresh || age >= 8000;
        let rebuild = hold && age >= 10000
            && self.last_rebuild.is_none_or(|at| now.saturating_sub(at) >= 20000);
        if rebuild { self.last_rebuild = Some(now); }
        (hold, rebuild)
    }
}

/// 只累计连续候选帧之间可观测的 UI 变化。
#[derive(Default)]
struct MatchMotion {
    last: Option<(u64, u64)>,
    first: Option<u64>,
}

impl MatchMotion {
    fn observe(&mut self, hash: u64, now: u64) -> bool {
        let Some((previous, at)) = self.last else {
            self.last = Some((hash, now));
            return false;
        };
        if now.saturating_sub(at) > 3500 {
            self.first = None;
            self.last = Some((hash, now));
            return false;
        }
        let distinct = |x| bot_vision::dhash_distance(x, hash) > bot_vision::UI_DHASH_STILL_MAX_DIST;
        if now.saturating_sub(at) < 150 || !distinct(previous) { return false; }
        // A/B 两张图来回闪烁不能算作第三张独立画面。
        let ready = self.first.is_some_and(distinct);
        self.first = Some(previous);
        self.last = Some((hash, now));
        ready
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct LocalUi {
    size: Option<(u32, u32)>,
    dialog: bool,
    skip: bool,
    blue: bool,
}

impl LocalUi {
    fn changed(self, prior: Option<Self>, hash: u64, submitted: Option<u64>) -> bool {
        prior != Some(self) || submitted.is_none_or(|h| {
            bot_vision::dhash_distance(h, hash) > bot_vision::UI_DHASH_STILL_MAX_DIST
        })
    }
}

fn reusable_menu(screen: Screen) -> bool {
    matches!(screen, Screen::MainMenu | Screen::MatchHub | Screen::CnWeeklyPage)
}

fn refresh_interval(identical: bool, screen: Screen, full_text: bool) -> u64 {
    if identical && full_text && reusable_menu(screen) {
        5_000
    } else {
        2_500
    }
}

#[cfg(test)]
fn classify_frame(
    ocr: &bot_engine::OcrSnapshot,
    probe: &bot_engine::classify::ProbeInput,
    dets: bot_engine::classify::DetCounts,
    ctx: bot_engine::classify::ClassifyContext,
    t: &ProbeThresholds,
) -> (Screen, String, bool) {
    classify_prepared(&bot_engine::classify::PreparedOcr::new(ocr), probe, dets, ctx, t)
}

fn classify_prepared(
    ocr: &bot_engine::classify::PreparedOcr<'_>,
    probe: &bot_engine::classify::ProbeInput,
    dets: bot_engine::classify::DetCounts,
    ctx: bot_engine::classify::ClassifyContext,
    t: &ProbeThresholds,
) -> (Screen, String, bool) {
    let thresholds = bot_engine::classify::Thresholds {
        pitch_min: t.pitch_min,
        dark_pitch_min: t.dark_pitch_min,
        corner_min: t.corner_content_min,
        mask_min: t.mask_min,
    };
    let out = bot_engine::classify::classify_prepared(ocr, probe, dets, ctx, thresholds);
    (
        out.screen,
        format!("{} · {}", out.evidence, format_probe_evidence(probe)),
        out.weak_fallback,
    )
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
    // 步长 64 字节（每 16 个 BGRA 像素抽 1 字节）：3.7MB 帧仅读 ~57KB，
    // 落在 L1/L2 缓存内、带宽降 64 倍，同时保持 512 块 4 级量化的抗噪与变化灵敏度。
    const STRIDE: usize = 64;
    let block_len = (bgra.len() / BLOCKS).max(1);

    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    let mut block: usize = 0;
    while block < BLOCKS && i < bgra.len() {
        let end = (i + block_len).min(bgra.len());
        let mut sum: u64 = 0;
        let mut count: u64 = 0;
        let mut j = i;
        while j < end {
            sum += bgra[j] as u64;
            count += 1;
            j += STRIDE;
        }
        let mean = if count > 0 { (sum / count) as u8 } else { 0 };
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
    fn clock_ms(&self) -> Option<u64> {
        Some(self.started.elapsed().as_millis() as u64)
    }

    fn frame_time_ms(&self) -> Option<u64> { self.last_frame.as_ref().map(|f| f.at_ms) }

    fn rebuild_capture(&mut self) -> bool {
        let now = self.now_ms();
        if self.capture_watch.last_rebuild.is_some_and(|t| now.saturating_sub(t)<20_000) {return false;}
        self.capture_watch.last_rebuild=Some(now);
        let backend=self.capturer.backend_name();
        let Ok(mut cap)=Capturer::new_with_warp(backend,self.active_hwnd,self.force_warp) else { return false; };
        // 只有拿到有效的新帧才替换原捕获器，丢弃建连期间的图像。
        let Ok(Some(frame))=cap.next_frame(500) else {return false};
        if frame.w==0 || frame.h==0 || frame.bgra.len()!=frame.w as usize*frame.h as usize*4 ||
            !frame.bgra.chunks_exact(4).step_by(31).any(|p| p[0].max(p[1]).max(p[2])>24) { return false; }
        self.capturer=cap;
        self.last_frame=None;
        self.last_submit_dhash=None;
        self.match_motion=Default::default();
        self.refresh_navigation();
        true
    }
    fn refresh_navigation(&mut self) {
        self.unchanged_since_submit = false;
        self.cached_probe = None;
        self.release_qpc = Some(qpc_100ns());
        self.last_ocr = Default::default();
        if let Some(v) = self.vision.as_mut() {
            v.invalidate_detections();
        }
        self.pending_ocr_check = self.vision.as_ref().is_some_and(|v| v.is_ready());
        self.last_dets = Default::default();
        self.last_det_boxes.clear();
        self.last_det_total = 0;
        self.force_ocr = true;
        self.roi_force_full = true;
        if let Some(v) = self.vision.as_ref() {
            self.ocr_check_min_seq = v.last_ocr_seq().saturating_add(1);
        }
    }

    fn observe(&mut self) -> anyhow::Result<Observation> {
        let (_probe_opt, probe_note, fp, got_new) = if let Some(cached) = self.cached_probe.take() {
            cached
        } else {
            self.grab_and_probe()?
        };

        if self.last_was_black {
            self.match_motion = Default::default();
            self.last_ocr = Default::default();
            self.force_ocr = true;
            self.roi_force_full = true;
            if let Some(v) = self.vision.as_ref() {
                self.ocr_check_min_seq = v.last_ocr_seq().saturating_add(1);
            }
            let screen = if self.black_streak >= 3 {
                Screen::Loading
            } else {
                self.last_screen
            };
            return Ok(Observation {
                screen,
                score: 0.0,
                evidence: probe_note,
                words: 0,
                dets: 0,
                hold: None,
                blind: true,
                ..Default::default()
            });
        }


        let is_same = fp == self.last_fingerprint;
        let now = self.now_ms();
        let (wait_frame, rebuild) = self.capture_watch.check(now, got_new, is_same, self.last_screen == Screen::InMatch);
        if wait_frame {
            if got_new { self.run_telemetry(self.last_screen, true); }

            if rebuild {
                let backend = self.capturer.backend_name();
                match Capturer::new_with_warp(backend, self.active_hwnd, self.force_warp) {
                    Ok(cap) => {
                        self.capturer = cap;
                        self.refresh_navigation();
                        self.last_frame = None;
                        self.last_dets = Default::default();
                        self.last_det_boxes.clear();
                        self.last_det_total = 0;
                        self.last_submit_dhash = None;
                        self.match_motion = Default::default();
                        self.log("Warn", "后台画面长时间未更新，已重建抓图并等待新帧");
                    }
                    Err(e) => self.log("Warn", &format!("重建抓图失败，保留原后端：{e}")),
                }
            }
            return Ok(Observation { screen: self.last_screen, hold: Some("等待后台新帧"),
                evidence: probe_note, ..Default::default() });
        }
        self.last_fingerprint = fp;

        if is_same {
            self.stale_streak = self.stale_streak.saturating_add(1);
        } else {
            self.stale_streak = 0;
        }


        // 先收割上一发在飞的异步 OCR + YOLO（即使本帧像素未变，上一帧刚提交的推理结果
        // 也往往在本拍到达 —— 必须先收割再判是否复用旧分类，否则静态菜单首帧结果会被吞掉）。
        let mut yolo_ms = 0.0;
        if let Some(vision) = self.vision.as_mut() {
            let t_ocr = Instant::now();
            if let Some(note) = vision.check_alive() {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink(if vision.is_ready() { "Info" } else { "Warn" }, &note);
                }
            }
            let mut fresh_ocr_ready = false;
            if let Some((req_seq, words, w, h)) = vision.drain_ocr_full_seq() {
                if req_seq >= self.ocr_check_min_seq {
                    if words.is_empty() && self.last_roi != crate::ort_ocr::OcrRoi::Full {
                        // ROI 里什么都没读到：不下结论，下一发自动回退全图（同一模型，用户无感）。
                        self.roi_force_full = true;
                        self.force_ocr = true;
                    } else {
                        // 0 词也是有效感知结论（如切进过场/纯草地球场），必须更新快照清空旧菜单残留词。
                        self.last_ocr = crate::vision_client::to_snapshot_sized(&words, w, h);
                        self.ocr_received += 1;
                        self.pending_ocr_check = false;
                        fresh_ocr_ready = true;
                    }
                }
            }
            let now_det = self.started.elapsed().as_millis() as u64;
            if let Some((boxes, ms)) = vision.drain_detect() {
                self.last_dets = crate::vision_client::to_det_counts(&boxes);
                self.last_det_boxes = crate::vision_client::to_det_boxes(&boxes);
                self.last_det_total = boxes.len();
                self.last_det_at_ms = now_det;
                yolo_ms = ms;
            } else if self.last_screen == Screen::InMatch
                && self.last_probe.pitch_ratio >= 0.08
                && self.last_det_total > 0
                && now_det.saturating_sub(self.last_det_at_ms) > 5_000
            {
                // 仅在已进入稳定草地比赛超过 5 秒且跳过 YOLO 时清空历史检测框，防止残留 `btn_confirm`
                // 干扰比赛判定；菜单/弹窗态绝不按 2.5s 强行清空，避免纯 Rust YOLO 推理期间
                // `确认/弹窗 ↔ 未知` 来回横跳把 `streak` 不断归 1。
                self.last_dets = bot_engine::classify::DetCounts::default();
                self.last_det_boxes.clear();
                self.last_det_total = 0;
            }
            // 比赛内（稳定草地画面、无暗遮罩弹窗、无右下推进蓝键、无居中弹窗与右上跳过胶囊）：
            // - 国服老引擎 OCR 节流至 2500ms（兼顾无蓝底白字提示与低功耗）；国际服新引擎 1500ms；
            // - 一旦像素探针发现弹窗遮罩、草地消失、右下蓝键或右上跳过胶囊，立刻打破稳态并绕过 dHash 门控。
            let in_steady_match = self.last_screen == Screen::InMatch
                && steady_match_probe(
                    &self.last_probe,
                    self.last_center_dialog_panel,
                    self.last_top_right_skip_capsule,
                );
            let match_candidate = self.last_screen == Screen::InMatch && !in_steady_match;
            let match_ui_event = std::mem::take(&mut self.match_wake_event)
                || (match_candidate && !self.last_match_candidate);
            self.last_match_candidate = match_candidate;
            let steady_interval_ms = if self.is_cn { 2_500 } else { 1_500 };
            let vision_due = if in_steady_match {
                self.last_vision_submit_ms
                    .map_or(true, |t| now_det.saturating_sub(t) >= steady_interval_ms)
            } else {
                true
            };
            // 局部按钮与面板独立于 dHash。完全静止的菜单最多复用 5 秒，动作后强制刷新。
            let local = LocalUi {
                size: self.last_frame.as_ref().map(|f| (f.w, f.h)),
                dialog: self.last_center_dialog_panel,
                skip: self.last_top_right_skip_capsule,
                blue: self.last_probe.blue_advance_ratio >= bot_vision::quick::PIXEL_STRONG_MIN,
            };
            let ui_changed = local.changed(self.submitted_ui, self.last_dhash, self.last_submit_dhash);
            // 异步回包可能来自切页前。尺寸或控件变化时先复核，避免旧文字与新按钮组合。
            // 物品列表滚动不改变弹窗、尺寸或按钮。画面已变就不能把上一行 OCR 配给当前白底。
            let item_list_changed = ui_changed && self.submitted_ui.is_some()
                && (self.last_screen == Screen::ItemList
                    || self.last_ocr.words.iter().any(|w| w.text.contains("我的联赛物品")));
            if item_list_changed || self.submitted_ui.is_some_and(|prior| prior != local) {
                fresh_ocr_ready = false;
                self.force_ocr = true;
                self.roi_force_full = true;
            }
            // 画面真正切换时立刻作废上一页残留的 YOLO 检测计数，避免「新画面 + 旧按钮」跨帧误判。
            if ui_changed && self.last_det_total > 0 {
                self.last_dets = bot_engine::classify::DetCounts::default();
                self.last_det_boxes.clear();
                self.last_det_total = 0;
            }
            let refresh_ms = refresh_interval(self.unchanged_since_submit, self.last_screen,
                !self.last_ocr.words.is_empty() && !self.pending_ocr_check
                    && self.last_roi == crate::ort_ocr::OcrRoi::Full);
            let keepalive = self.last_vision_submit_ms
                .map_or(true, |t| now_det.saturating_sub(t) >= refresh_ms);
            let gate_open = ui_changed || keepalive;
            // 仅稳态球场免等待，出现遮罩、弹窗等候选时恢复菜单守卫。
            let suppress_match_hold = in_steady_match;
            let ready = vision.is_ready();
            if !ready || suppress_match_hold {
                self.pending_ocr_check = false;
            }
            // 本拍若已收割到新鲜 OCR 结果（fresh_ocr_ready），优先用该结果完成本拍 classify_frame
            // （让 `last_screen` 及时更新，避免动态画面下每拍重新置 pending_ocr_check 形成 45 秒活锁）。
            if should_submit_ocr(ready, fresh_ocr_ready, self.pending_ocr_check,
                self.force_ocr || match_ui_event || (vision_due && gate_open))
            {
                let was_forced = self.force_ocr;
                if (was_forced || ui_changed) && !suppress_match_hold {
                    self.pending_ocr_check = true;
                }
                // 仅在无在途请求或已达 15s 替换宽限时才提交；
                // 在途 Busy 期间不因动态画面 ui_changed 覆写 `force_ocr = true`。
                // can_submit_ocr 内部也会收包。若刚收到当前代次结果，留给下拍收割，
                // 避免 submit_ocr_roi 清空 ready_ocr 并重复提交同一画面。
                let current_in_flight = vision.has_pending_ocr()
                    && vision.last_ocr_seq() >= self.ocr_check_min_seq;
                if vision.can_submit_ocr() && (!current_in_flight || vision.has_pending_ocr()) {
                    // 语义 ROI：只在「同一个弹窗/推进键反复确认」时裁剪；换页（UI 变）一律全图。
                    // 国际服比赛内不做 BottomRightAdvance 裁剪，避免漏看屏幕中央弹窗与顶部终场字样，
                    // 也避免 ROI 读空后再二次回退全图的双倍延迟。
                    let p = self.last_probe;
                    let roi = if self.roi_force_full || ui_changed {
                        crate::ort_ocr::OcrRoi::Full
                    } else if self.last_screen.is_popup_like() && p.mask_dark_ratio >= 0.55 {
                        crate::ort_ocr::OcrRoi::PopupCenter
                    } else if self.is_cn && self.last_screen == Screen::InMatch && p.blue_advance_ratio > 0.015 {
                        crate::ort_ocr::OcrRoi::BottomRightAdvance
                    } else {
                        crate::ort_ocr::OcrRoi::Full
                    };
                    let up_seq = self
                        .last_frame
                        .as_ref()
                        .and_then(|f| vision.upload_frame(&f.bgra, f.w, f.h));
                    let accepted = up_seq.and_then(|seq| vision.submit_ocr_roi(seq, roi));
                    if !in_steady_match && up_seq.is_some() {
                        vision.submit_detect_seq(up_seq);
                    }
                    if let Some(request) = accepted {
                        self.last_vision_submit_ms = Some(now_det);
                        self.last_submit_dhash = Some(self.last_dhash);
                        self.submitted_ui = Some(local);
                        self.unchanged_since_submit = true;
                        self.force_ocr = false;
                        self.roi_force_full = false;
                        self.last_roi = roi;
                        if self.pending_ocr_check {
                            self.ocr_check_min_seq = self.ocr_check_min_seq.max(request);
                        }
                        let result = if (was_forced || ui_changed || match_ui_event || self.last_screen == Screen::InMatch)
                            && !suppress_match_hold
                        {
                            vision.wait_ocr_full_seq(request, 300)
                        } else {
                            None
                        };
                        if let Some((res_seq, words, w, h)) = result {
                            if res_seq >= self.ocr_check_min_seq {
                                if words.is_empty() && roi != crate::ort_ocr::OcrRoi::Full {
                                    self.roi_force_full = true;
                                    self.force_ocr = true;
                                } else {
                                    self.last_ocr = crate::vision_client::to_snapshot_sized(&words, w, h);
                                    self.ocr_received += 1;
                                    self.pending_ocr_check = false;
                                }
                            }
                        }
                    } else if up_seq.is_none() || was_forced {
                        // 上传失败或显式强制重读未提交：保留重试意图。
                        self.force_ocr = true;
                    }
                }
            }
            // 同帧 OCR 等待期间已经完成的检测必须在本拍使用，避免多等一个菜单节拍。
            if let Some((boxes, ms)) = vision.drain_detect() {
                self.last_dets = crate::vision_client::to_det_counts(&boxes);
                self.last_det_boxes = crate::vision_client::to_det_boxes(&boxes);
                self.last_det_total = boxes.len();
                self.last_det_at_ms = now_det;
                yolo_ms = ms;
            }
            for line in vision.drain_log() {
                if let Some(sink) = self.log_sink.as_mut() {
                    sink("Info", &line);
                }
            }
            self.last_timing.ocr_ms = t_ocr.elapsed().as_secs_f64() * 1000.0;
        } else {
            self.last_timing.ocr_ms = 0.0;
        }
        self.last_timing.yolo_ms = yolo_ms;
        if self.pending_ocr_check && self.vision.is_some() {
            return Ok(Observation { screen: Screen::Unknown, hold: Some("等待当前画面识别"),
                evidence: probe_note, ..Default::default() });
        }

        // 冷启动守卫：异步 vision-svc 就绪后首拍刚提交 OCR、尚未收到任何一帧结果时，
        // `self.last_ocr` 是空的；若立刻交给分类器会判成 `Unknown` 并触发模块首拍盲按 B 返回
        // （实机 bot-20261205-222649 每次启动首拍都打出「未知页面 OCR：→ B 返回上一页」）。
        // 最多等 6 拍（约 5 秒），若 vision-svc 异常无响应则自动放行不死等。
        if self.vision.as_ref().is_some_and(|v| v.is_ready())
            && self.ocr_received == 0
            && self.cold_start_ticks < 6
        {
            self.cold_start_ticks = self.cold_start_ticks.saturating_add(1);
            return Ok(Observation {
                screen: Screen::Loading,
                score: 0.5,
                evidence: format!("{probe_note} · 等待首次 OCR 就绪（第 {} 拍）", self.cold_start_ticks),
                words: 0,
                dets: self.last_det_total,
                hold: None,
                blind: false,
                ..Default::default()
            });
        }


        // 构造正式版 `MatchShared` 同口径的时间窗口上下文：
        // - `allow_corner_in_match`：最近 90 秒内见过 `InMatch` 或 `MatchStartPage`；
        // - `login_recovery`：最近 100 秒内见过 `BootSplash` 或 `NotLoggedIn`。
        let now = self.now_ms();
        let ctx = bot_engine::classify::ClassifyContext {
            allow_corner_in_match: self
                .last_match_ctx_ms
                .is_some_and(|t| now.saturating_sub(t) <= 90_000),
            login_recovery: self
                .last_login_recovery_ms
                .is_some_and(|t| now.saturating_sub(t) <= 100_000),
            cn: self.is_cn,
        };

        let mut dets_for_cls = self.last_dets;
        dets_for_cls.center_dialog_panel =
            dets_for_cls.center_dialog_panel || self.last_center_dialog_panel;
        self.frame_seq = self.frame_seq.saturating_add(1);
        let prepared = bot_engine::classify::PreparedOcr::new(&self.last_ocr);
        let (mut screen, mut evidence, mut weak_fallback) = classify_prepared(
            &prepared,
            &self.last_probe,
            dets_for_cls,
            ctx,
            &self.probes,
        );
        if screen == Screen::Unknown && self.ocr_received > 0
            && prepared.candidate(&self.last_probe, dets_for_cls)
        {
            if !is_same && self.match_motion.observe(self.last_dhash, now) {
                screen = Screen::InMatch;
                evidence = format!("连续三帧全屏场景变化，赛中接管 · {probe_note}");
                weak_fallback = false;
            } else {
                self.force_ocr = true;
                self.roi_force_full = true;
                self.last_screen = Screen::Unknown;
                // 待复核画面不交给业务模块执行未知页操作。
                return Ok(Observation {
                    screen: Screen::Unknown, score: 0.4, evidence: format!("比赛候选复核 · {probe_note}"),
                    words: self.last_ocr.words.len(), dets: self.last_det_total, blind: false,
                    hold: Some("比赛候选复核"),
                    frame_seq: self.frame_seq,
                    ui_hash: Some(self.last_dhash),
                    weak_fallback: false,
                    key_match_hint: false,
                });
            }
        } else {
            self.match_motion = Default::default();
        }
        if screen.is_menu_like() || matches!(screen, Screen::FullTime | Screen::CnWeeklyPage | Screen::TitleScreen | Screen::NotLoggedIn) {
            self.last_match_ctx_ms = None;
        }
        // 依赖历史才命中的画面不能自行续期。仅在窗口过半后复核，避免每帧重复分类。
        if screen == Screen::MatchStartPage {
            self.last_match_ctx_ms = Some(now);
        } else if screen == Screen::InMatch
            && self.last_match_ctx_ms.is_none_or(|at| now.saturating_sub(at) >= 45_000)
        {
            let independent = !ctx.allow_corner_in_match || classify_prepared(
                &prepared, &self.last_probe, dets_for_cls,
                bot_engine::ClassifyContext { allow_corner_in_match: false, ..ctx },
                &self.probes,
            ).0 == Screen::InMatch;
            if independent {
                self.last_match_ctx_ms = Some(now);
            }
        }
        if matches!(screen, Screen::BootSplash | Screen::NotLoggedIn) {
            self.last_login_recovery_ms = Some(now);
        }
        let key_match_hint = prepared.key_match_hint(screen);
        self.last_screen = screen;
        self.run_telemetry(screen, false);

        Ok(Observation {
            screen,
            score: if self.last_ocr.words.is_empty() && self.last_det_total == 0 {
                0.6
            } else {
                0.92
            },
            evidence,
            words: self.last_ocr.words.len(),
            dets: self.last_det_total,
            hold: None,
            blind: self.last_was_black,
            frame_seq: self.frame_seq,
            ui_hash: Some(self.last_dhash),
            weak_fallback,
            key_match_hint,
        })
    }

    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        // 动作后闭环：下一拍无条件重读（不受 dHash 静帧门控约束）。
        // 右摇杆拨动走单独通道：它不是「按键」，`Button` 里表达不出来
        // （左摇杆那一枚 `LeftStick` 是「推到底跑动」，语义不同）。
        if let Some(dir) = flick_dir_of(action) {
            if let Err(e) = self.pad.flick_right_stick(dir, hold_ms.max(1)) {
                return Err(anyhow::anyhow!("{e}"));
            }
            self.arm_action_watch();
            return Ok(());
        }
        let button = match action {
            ActionKind::Confirm | ActionKind::StartMatch | ActionKind::AdvanceResult => Button::A,
            ActionKind::Back => Button::B,
            // 国服老引擎「下一步/过场跳过」为 RT；国际服新引擎无 RT 下一步，兜底一律映射为 A。
            ActionKind::Next => {
                if self.is_cn {
                    Button::RT
                } else {
                    if let Some(sink) = self.log_sink.as_mut() {
                        sink("Debug", "国际服无 RT 下一步，已自动改发 A 确认");
                    }
                    Button::A
                }
            }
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
        self.arm_action_watch();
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

    /// 带模式选择的点击实现（默认后台 `PostMessage`，仅在调用方显式指定 `foreground: true` 时走前台真点击）。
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
        self.arm_action_watch();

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
        self.arm_action_watch();

        // 同上：不逐次打点，模块层已经记了「按了什么键、为什么」。
        Ok(())
    }

    fn scroll_norm(&mut self, x: f64, y: f64, delta: i32) -> anyhow::Result<()> {
        let Some(mouse) = self.mouse.as_mut() else {
            anyhow::bail!("没有游戏窗口句柄，无法发滚轮（演练模式只支持手柄动作）");
        };
        mouse
            .scroll_norm(x, y, delta)
            .map_err(|e| anyhow::anyhow!("发鼠标滚轮失败：{e}"))?;
        self.arm_action_watch();
        Ok(())
    }

    fn set_clipboard(&mut self, text: &str) -> anyhow::Result<()> {
        bot_sys::giftcodes::set_clipboard_text(text)
            .map_err(|e| anyhow::anyhow!("写剪贴板失败：{e}"))?;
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
        self.cached_probe = None;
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

    fn det_boxes(&self) -> &[bot_engine::DetBox] {
        &self.last_det_boxes
    }

    /// 上一帧是不是全黑（引擎据此挂起整拍决策 / 放弃 GDI+停靠组合）。
    fn last_frame_blind(&self) -> bool {
        self.last_was_black
    }

    fn active_hwnd(&self) -> isize {
        self.active_hwnd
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
        let dialog_box = self
            .last_det_boxes
            .iter()
            .filter(|d| d.class == bot_engine::DetClass::DialogBox)
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .map(|d| [d.x as f64, d.y as f64, d.w as f64, d.h as f64]);
        let focus_box = self
            .last_det_boxes
            .iter()
            .filter(|d| d.class == bot_engine::DetClass::FocusRing && d.score >= 0.65)
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .map(|d| [d.x as f64, d.y as f64, d.w as f64, d.h as f64]);
        let hints = bot_vision::popup::PopupHints {
            dialog_box,
            focus_box,
        };
        let (action, note) = bot_vision::popup::decide_with_hints(ocr.as_ref(), frame, hints);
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
        // v7.3.2 球场豁免：画面仍是草地球场（含暗光球场）时不参与菜单活体看门狗，
        // 防止赛中静止横幅或回放字样在按 下/A/B 后不变而误判手柄失活停机。
        if self.last_probe.pitch_ratio >= self.probes.pitch_min
            || self.last_probe.dark_pitch_ratio >= self.probes.dark_pitch_min
        {
            return None;
        }
        Self::liveness_signature_of(&self.last_ocr)
    }

    /// 本地时间（作息调度用）。
    ///
    /// 直接走 Win32 `GetLocalTime`：系统时区与夏令时都由它处理完，这里拿到的
    /// 就是用户墙上看到的时间 —— 用户设的「09:00 开始」指的就是它。
    fn local_now(&self) -> Option<(i64, u32)> {
        bot_sys::local_day_and_minute()
    }

    fn ui_settled_after_action(&mut self) -> Option<bool> {
        let (base, at_ms, prev) = self.action_watch?;
        let now = self.now_ms();
        let age = now.saturating_sub(at_ms);
        if age > 1_500 {
            // 超过闭环窗口：放弃监听，回到固定节拍兜底。
            self.action_watch = None;
            return None;
        }
        if age < 120 {
            return Some(false);
        }
        // 非阻塞预取一帧（超时 0）：没有新帧就说明画面没动。
        let saved = self.grab_timeout_ms;
        self.grab_timeout_ms = 0;
        let r = self.grab_and_probe();
        self.grab_timeout_ms = saved;
        let Ok(res @ (_, _, _, true)) = r else {
            return Some(false);
        };
        self.cached_probe = Some(res);
        let cur = self.last_dhash;
        let changed = bot_vision::dhash_distance(cur, base) > bot_vision::UI_DHASH_STILL_MAX_DIST;
        let stable = prev.is_some_and(|p| {
            bot_vision::dhash_distance(cur, p) <= bot_vision::UI_DHASH_STILL_MAX_DIST
        });
        if changed && stable {
            self.action_watch = None;
            return Some(true);
        }
        self.action_watch = Some((base, at_ms, Some(cur)));
        Some(false)
    }

    fn vision_pending(&self) -> bool {
        let Some(vision) = self.vision.as_ref() else {
            return false;
        };
        if !vision.is_ready() {
            return false;
        }
        self.pending_ocr_check
            || self.force_ocr
            || self.roi_force_full
            || vision.has_pending_ocr()
    }

    fn probe_match_wake(&mut self) -> bool {
        if self.vision_pending() {
            return true;
        }
        let saved = self.grab_timeout_ms;
        self.grab_timeout_ms = 0;
        let r = self.grab_and_probe();
        self.grab_timeout_ms = saved;
        let Ok(res @ (_, _, _, true)) = r else {
            return false;
        };
        if self.last_was_black {
            self.cached_probe = Some(res);
            return true;
        }
        let candidate = !self.is_steady_match_probe();
        if candidate {
            if !self.last_match_candidate {
                self.match_wake_event = true;
            }
            self.last_match_candidate = true;
            self.cached_probe = Some(res);
            return true;
        }
        self.last_match_candidate = false;
        false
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
        // 没有视觉服务或没有真实手柄输出：判不了，交回调用方保守处理。
        self.vision.as_ref()?;
        if !self.pad.is_real() {
            return None;
        }
        let before = Self::liveness_signature_of(&self.last_ocr)?;
        const SEQ: [bot_input::Button; 3] = [
            bot_input::Button::Down,
            bot_input::Button::A,
            bot_input::Button::B,
        ];
        for round in 1..=2 {
            let mut steps = String::new();
            for button in SEQ {
                let hold = self.pacing.hold_ms(130);
                if let Err(e) = self.pad.tap(button, hold) {
                    self.log("Warn", &format!("输入活性探测：发 {} 失败：{e}", button.label()));
                    return Some(false);
                }
                self.arm_action_watch();
                std::thread::sleep(std::time::Duration::from_millis(
                    bot_engine::liveness::PROBE_STEP_DELAY_MS,
                ));
                let now = self.force_ocr_signature();
                // 探测中途画面已切进水印/加载/无字画面：说明游戏正在推进，直接判活。
                if now.is_none() {
                    self.log("Info", "[输入自检] 探测期间画面已切入加载/过场，判定输入正常");
                    return Some(true);
                }
                let changed = now.as_deref() != Some(before.as_str());
                steps.push_str(&format!(
                    "{}:{} ",
                    button.label(),
                    if changed { "变化" } else { "无变化" }
                ));
                if changed {
                    self.log("Info", &format!("[输入自检] 输入正常（第{round}轮：{steps}），继续挂机"));
                    return Some(true);
                }
            }
            if round == 1 {
                // 给慢机器加载留 2 秒自更新观察窗口，随后再做第二轮确认（对齐 C# BotEngine.cs:1702-1711）。
                std::thread::sleep(std::time::Duration::from_millis(2000));
                let settle = self.force_ocr_signature();
                if settle.as_deref() != Some(before.as_str()) {
                    self.log("Info", "[输入自检] 页面自行更新（加载/过场），判定输入正常");
                    return Some(true);
                }
            } else {
                self.log("Warn", &format!("输入活性探测两轮无变化：{steps}"));
            }
        }
        Some(false)
    }


    /// 「右下角下一步」快通道（对应 C# `MatchBrain.Decide.cs:34-61`）。
    ///
    /// 所有否决（弹窗带取消词 / 设置难度面板 / 认不出推进键）都由
    /// `bot_vision::quick` 判完，这里只负责挑入口：
    /// - 比赛内用 `in_match_advance`：`RT 跳过` → RT，「下一步/继续」类 → A，
    ///   真在踢的画面（有词却认不出推进键）→ 什么都不按；
    /// - 其它页用 `quick_advance`（只认「下一步 / 继续」、`RT 跳过` 与右下角强蓝键）。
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
        // 比赛内**只**走 `in_match_advance`：早先这里是
        // `in_match_advance(..).or_else(quick_advance(..))`，于是 `in_match_advance`
        // 刚刚按「HUD 里有词但认不出推进键」判完 `None`，转头又被 `quick_advance`
        // 的像素兜底重新捞起来 —— 同一块 HUD 弱蓝块连按 5~6 分钟 A
        // （2026-12-05 实机日志 bot-20261205-222649，用户报的「自动点击下一步失效」）。
        let hit = if self.last_screen == Screen::InMatch {
            bot_vision::quick::in_match_advance_for(ocr.as_ref(), frame, self.is_cn)
        } else {
            bot_vision::quick::quick_advance_for(ocr.as_ref(), frame, self.is_cn)
        }?;
        Some(bot_engine::QuickHint {
            reason: hit.reason,
            note: hit.note,
            hold_ms: hit.hold_ms,
            use_trigger: hit.use_trigger,
            click_pos: hit.click_pos,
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

    #[cfg(windows)]
    fn restart_game(&mut self) -> anyhow::Result<bool> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let intl = !self.is_cn;
        let profile = bot_sys::gamepath::profile(intl);
        let exe_name = format!("{}.exe", profile.process_name);
        self.log("Info", &format!("正在结束 {} 进程并重新拉起游戏…", exe_name));

        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/IM", &exe_name])
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        for _ in 0..16 {
            if bot_sys::gamepath::pids_of(profile.process_name).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }

        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;

        if intl {
            let launched = std::process::Command::new("cmd")
                .args(["/C", "start", "", "steam://rungameid/1665460"])
                .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
                .status();
            if !launched.as_ref().is_ok_and(|s| s.success()) {
                let _ = std::process::Command::new("cmd")
                    .args(["/C", "start", "", "steam://rungameid/1665460"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
        } else if let Some(exe) = bot_sys::gamepath::locate_game_exe(profile, None) {
            let mut cmd = std::process::Command::new(&exe);
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
            if cmd
                .creation_flags(CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS)
                .spawn()
                .is_err()
            {
                let mut fallback = std::process::Command::new(&exe);
                if let Some(dir) = exe.parent() {
                    fallback.current_dir(dir);
                }
                let _ = fallback.spawn();
            }
        }

        // 等待新窗口就绪（最长 45 秒）
        for _ in 0..90 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let pids = bot_sys::gamepath::pids_of(profile.process_name);
            if let Some(new_hwnd) = find_top_window_for_pids(&pids) {
                for cand in ["wgc", "gdi"] {
                    if let Ok(cap) = Capturer::new_with_warp(cand, new_hwnd, false) {
                        self.active_hwnd = new_hwnd;
                        self.capturer = cap;
                        self.capture_watch = Default::default();
                        self.force_warp = false;
                        self.force_ocr = true;
                        self.roi_force_full = true;
                        self.last_submit_dhash = None;
                        self.last_screen = Screen::Unknown;
                        self.mouse = Some(bot_input::BackgroundMouse::new(new_hwnd));
                        self.keyboard = Some(bot_input::BackgroundKeyboard::new(new_hwnd));
                        self.last_frame = None;
                        self.last_ocr = bot_engine::OcrSnapshot::default();
                        self.last_dets = bot_engine::classify::DetCounts::default();
                        self.last_det_total = 0;
                        self.match_motion = Default::default();
                        self.last_match_ctx_ms = None;
                        self.last_login_recovery_ms = None;
                        self.log(
                            "Success",
                            &format!("游戏已重新启动并绑定新窗口（hwnd=0x{new_hwnd:X}）"),
                        );
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

#[cfg(windows)]
fn find_top_window_for_pids(pids: &[u32]) -> Option<isize> {
    if pids.is_empty() {
        return None;
    }
    #[repr(C)]
    struct Ctx<'a> {
        pids: &'a [u32],
        found: isize,
    }
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: isize) -> i32;
    }
    extern "system" fn enum_cb(hwnd: isize, lparam: isize) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut Ctx<'_>);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if ctx.pids.contains(&pid) {
                ctx.found = hwnd;
                return 0;
            }
            1
        }
    }
    let mut ctx = Ctx { pids, found: 0 };
    unsafe {
        EnumWindows(enum_cb, &mut ctx as *mut Ctx<'_> as isize);
    }
    (ctx.found != 0).then_some(ctx.found)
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
        // 判定可疑的四条基础依据 + 融合困难样本主动挖掘（模型不确定/漏检/歧义分歧）。
        let reason: Option<&'static str> = if screen == bot_engine::decide::Screen::Unknown {
            Some("unknown_screen")
        } else if stale {
            Some("stale_frame")
        } else if self.last_ocr.words.is_empty() {
            Some("empty_ocr")
        } else if self.stale_streak >= 8 {
            Some("stuck")
        } else {
            let words: Vec<bot_engine::ui_fusion::UiWord<'_>> = self
                .last_ocr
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
            let scene = bot_engine::ui_fusion::UiScene::from_words(&words, &self.last_det_boxes);
            scene.hard_example_reason(&words, screen)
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
        // 异步落盘：避免 1280×720 PNG 编码（60~120ms）阻塞引擎主循环；
        // 有界队列容量 2，磁盘繁忙时丢弃多余转储帧而不堆积内存。
        let job = DumpJob {
            root: dir,
            sub: sub.to_string(),
            tag: tag.to_string(),
            reason: reason.to_string(),
            bgra: frame.bgra,
            w: frame.w,
            h: frame.h,
        };
        let _ = dump_worker_tx().try_send(job);
    }
}

struct DumpJob {
    root: std::path::PathBuf,
    sub: String,
    tag: String,
    reason: String,
    bgra: Vec<u8>,
    w: u32,
    h: u32,
}

fn dump_worker_tx() -> &'static std::sync::mpsc::SyncSender<DumpJob> {
    static TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<DumpJob>> =
        std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<DumpJob>(2);
        let _ = std::thread::Builder::new()
            .name("frame-dump-writer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let _ = write_tagged_frame(
                        &job.root,
                        &job.sub,
                        &job.tag,
                        &job.reason,
                        &job.bgra,
                        job.w,
                        job.h,
                    );
                }
            });
        tx
    })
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

/// 让路编排的真实设备实现（对接 `bot_input::SlotIo`）。
///
/// 只做设备动作，不发任何按键 —— 正式版特意写明「改正动作一律留给调用方决定，
/// 绝不在游戏运行中擅自惊动设备」，这里也一样：`reconnect` 会拔插虚拟手柄，
/// 只有 [`RealIo::attach_vigem`] 这种「刚开始跑、还没进游戏」的时机才该调它。
struct VigemSlotIo {
    /// `None` 只在 `reconnect` 中间短暂出现（旧手柄已丢、新手柄还没插上）。
    pad: Option<bot_input::VigemPad>,
    exe_dir: std::path::PathBuf,
    disabled_physical: bool,
    /// 攒起来的日志。编排跑完再一次性吐给 GUI，避免日志和动作交错看不明白。
    log: Vec<(&'static str, String)>,
}

impl bot_input::SlotIo for VigemSlotIo {
    fn witness(&mut self) -> Result<bot_input::vigem::WitnessResult, String> {
        let pad = self.pad.as_mut().ok_or("ViGEm 虚拟手柄未连接")?;
        let result = pad.witness_self()?;
        if !result.virtual_in_slot0 {
            self.log.push(("Info", format!(
                "ViGEm 槽位：{:?}，XInput：{}",
                pad.user_index(), bot_input::vigem::describe_slots()
            )));
        }
        Ok(result)
    }

    fn slot0_occupied(&mut self) -> bool {
        bot_input::vigem::slot0_occupied()
    }

    fn enabled_physical_nodes(&mut self) -> usize {
        bot_padctl::enabled_physical_count()
    }

    fn hide_physical(&mut self) -> bot_input::HideReport {
        let r = bot_padctl::disable_all_physical(&self.exe_dir);
        self.disabled_physical |= !r.disabled.is_empty();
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
    #[ignore = "requires ViGEmBus and vacant XInput slots, no button presses"]
    fn live_vigem_takeover_without_physical_pad() {
        use bot_input::{slot_witness::verify_connected_pad, vigem::slot_snapshot, VigemPad};
        assert_eq!(slot_snapshot(), [false; 4]);
        let pad = VigemPad::connect_with(true).unwrap();
        println!("temporary targets: {}", pad.temporary_targets());
        let mut io = super::VigemSlotIo {
            pad: Some(pad),
            exe_dir: Default::default(),
            disabled_physical: false,
            log: Vec::new(),
        };
        let report = verify_connected_pad(&mut io, false);
        println!("{:?}", io.log);
        assert_eq!(report.outcome, bot_input::YieldOutcome::Ready);
        assert!(!io.disabled_physical);
        assert_eq!(slot_snapshot(), [true, false, false, false]);
    }

    #[test]
    #[ignore = "EBOT_LADDER_HOME 和 EBOT_LADDER_DIALOG 指向同一轮国服天梯主页和参赛模式截图"]
    fn ladder_home_and_mode_capture() {
        use bot_modules::cn_ladder::{parse_ladder_points, parse_playable_count};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let mut read = |path: &str| {
            let (pixels, w, h) = bot_capture::load_png_bgra(path).unwrap();
            let seq = client.upload_frame(&pixels, w, h).unwrap();
            let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
            let (words, _, _) = client.wait_ocr_full(id, 5000).expect("OCR 超时");
            let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
            crate::brain_adapter::snapshot_to_ocr(&snap)
        };
        let home = read(&std::env::var("EBOT_LADDER_HOME").unwrap());
        let dialog = read(&std::env::var("EBOT_LADDER_DIALOG").unwrap());
        assert_eq!(parse_playable_count(&home), Some(20));
        assert_eq!(parse_playable_count(&dialog), Some(20));
        assert_eq!(parse_ladder_points(&home), Some(2644));
        assert_eq!(bot_modules::cn_ladder::parse_global_rank(&home).as_deref(), Some("第219名"));

        use bot_engine::{Screen, SideEffect};
        use bot_modules::{ModuleContext, Scenario, StepOutcome};
        let mut ladder = bot_modules::cn_ladder::CnLadder::new();
        let mut clicks = Vec::new();
        for (ocr, screen) in [
            (&home, Screen::LeaguePage),
            (&home, Screen::LeaguePage),
            (&dialog, Screen::HasConfirm),
            (&dialog, Screen::HasConfirm),
            (&dialog, Screen::HasConfirm),
            (&home, Screen::LeaguePage),
        ] {
            let ctx = ModuleContext {
                advance: None, tracked_ui: None, known_points: None,
                screen, ocr, streak: 1, matches_done: 0, key_matches: 0,
                frame: None, dets: &[], config: Default::default(),
            };
            assert_eq!(ladder.step(&ctx), StepOutcome::Wait);
            for effect in ladder.take_effects() {
                if let SideEffect::Click { x, y, foreground, .. } = effect {
                    assert!(!foreground);
                    clicks.push((x, y));
                }
            }
        }
        eprintln!("场次 20，天梯积分 2644，后台点击 {clicks:?}");
        assert_eq!(clicks.len(), 2);
        assert!((clicks[0].0 - 0.129).abs() < 0.015 && (clicks[0].1 - 0.228).abs() < 0.015);
        assert!((clicks[1].0 - 0.500).abs() < 0.015 && (clicks[1].1 - 0.515).abs() < 0.015);
    }

    #[test]
    #[ignore = "EBOT_STUD_PAYMENT_PNG 指向 0 GP 付款确认截图，取消按钮高亮"]
    fn replay_stud_payment() {
        use bot_core::catalog::ids;
        use bot_engine::{navigation, ActionKind, Screen};
        use bot_modules::{ModuleConfig, ModuleContext, Scenario, StepOutcome};
        let path = std::env::var("EBOT_STUD_PAYMENT_PNG").unwrap();
        let (pixels, w, h) = bot_capture::load_png_bgra(&path).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let seq = client.upload_frame(&pixels, w, h).unwrap();
        let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
        let (words, _, _) = client.wait_ocr_full(id, 5000).expect("OCR 超时");
        let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
        let (p, light, _) = bot_vision::probe_all_with_dhash(&pixels, w, h);
        let (screen, _, _) = super::classify_frame(&snap, &super::to_probe_input(&p, light),
            Default::default(), Default::default(), &super::ProbeThresholds::default());
        let ocr = crate::brain_adapter::snapshot_to_ocr(&snap);
        for word in &ocr.words {
            if (0.34..=0.68).contains(&word.x) {
                eprintln!("{} {:.3} {:.3}", word.text, word.x, word.y);
            }
        }
        assert_eq!(screen, Screen::PaymentConfirmDialog);
        assert_eq!(navigation::route(ids::INTL_STUD_BUY, screen, false, true), navigation::Route::Scenario);
        let ctx = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen, ocr: &ocr, streak: 1, matches_done: 0, key_matches: 0,
            frame: Some((&pixels, w, h)), dets: &[],
            config: ModuleConfig { stud_buy_outfield: 1, ..Default::default() },
        };
        let mut buyer = bot_modules::stud::Stud::new();
        assert_eq!(buyer.step(&ctx), StepOutcome::Act(ActionKind::Up));
    }

    /// 离线全图 OCR + 像素探针，按日期分层抽样。独立截图不能冒充连续视频帧。
    #[test]
    #[ignore = "需要本机 dist/captures 历史截图和模型"]
    fn replay_navigation_captures() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let mut counts = std::collections::BTreeMap::new();
        let mut samples = 0;
        for day in std::fs::read_dir(root.join("dist/captures")).unwrap().flatten() {
            if !day.path().is_dir() { continue; }
            let mut frames: Vec<_> = std::fs::read_dir(day.path()).unwrap().flatten()
                .map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
            frames.sort();
            let n = frames.len().min(64);
            for i in 0..n {
                let path = &frames[i * frames.len() / n];
                let (pixels, w, h) = bot_capture::load_png_bgra(path.to_str().unwrap()).unwrap();
                let (p, light, _) = bot_vision::probe_all_with_dhash(&pixels, w, h);
                let seq = client.upload_frame(&pixels, w, h).unwrap();
                let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
                let (words, _, _) = client.wait_ocr_full(id, 5000).expect("OCR 超时");
                let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
                let (screen, _, _) = super::classify_frame(&snap, &super::to_probe_input(&p, light),
                    Default::default(), bot_engine::ClassifyContext { cn: true, ..Default::default() },
                    &super::ProbeThresholds::default());
                if screen == bot_engine::Screen::Unknown {
                    let reward = bot_modules::cn_reward::is_squad_reward_pick(
                        &crate::brain_adapter::snapshot_to_ocr(&snap));
                    eprintln!("待复核 {} {} 词 阵容奖励={reward}", path.display(), words.len());
                }
                *counts.entry(screen.label()).or_insert(0usize) += 1;
                samples += 1;
            }
        }
        eprintln!("历史截图 {samples}：{counts:?}");
        assert!(samples > 0);
    }

    #[test]
    #[ignore = "EBOT_OCR_TEST_PNG 指向国服比赛页，初始焦点位于天梯巅峰赛"]
    fn weekly_ladder_focus_capture() {
        check_weekly_home("EBOT_OCR_TEST_PNG", bot_modules::cn_weekly_brain::CwScreen::HomeMatch);
    }

    #[test]
    #[ignore = "需要国服商店、签约和俱乐部完整截图"]
    fn weekly_other_tabs_capture() {
        use bot_modules::cn_weekly_brain::CwScreen::*;
        check_weekly_home("EBOT_SHOP_PNG", HomeShop);
        check_weekly_home("EBOT_SIGN_PNG", HomeSigning);
        check_weekly_home("EBOT_CLUB_PNG", HomeClub);
    }

    #[test]
    fn release_requires_later_wgc_or_synchronous_gdi() {
        let mut fence = Some(100);
        assert!(!super::after_release(&mut fence, Some(99)));
        assert!(!super::after_release(&mut fence, Some(100)));
        assert!(super::after_release(&mut fence, Some(101)));
        assert_eq!(fence, None);
        assert!(super::after_release(&mut Some(120), None));
        let mut missing = Some(120);
        assert!(!super::after_release(&mut missing, Some(0)));
        assert!(super::after_release(&mut missing, Some(0)));
    }

    #[test]
    fn ocr_retry_does_not_resubmit_a_completed_request() {
        use super::should_submit_ocr;
        assert!(!should_submit_ocr(false, false, true, true));
        assert!(!should_submit_ocr(true, true, true, true));
        assert!(!should_submit_ocr(true, false, false, false));
        assert!(should_submit_ocr(true, false, true, false));
        assert!(should_submit_ocr(true, false, false, true));
    }

    #[test]
    fn capture_watch_distinguishes_missing_static_and_frozen_frames() {
        let mut w = super::CaptureWatch::default();
        assert_eq!(w.check(0, false, true, false), (true,false));
        assert_eq!(w.check(10000, false, true, false), (true,true));
        assert_eq!(w.check(11000, false, true, false), (true,false));
        assert_eq!(w.check(12000, true, true, false), (false,false));
        assert_eq!(w.check(24000, true, true, false), (false,false));
        assert_eq!(w.check(25000, true, true, true), (false,false));
        assert_eq!(w.check(33100, true, true, true), (true,false));
        assert_eq!(w.check(35100, true, true, true), (true,true));
        assert_eq!(w.check(35500, true, false, true), (false,false));
    }

    #[test]
    fn motion_requires_two_distinct_changes_and_expires() {
        let mut m = super::MatchMotion::default();
        assert!(!m.observe(0, 0));
        assert!(!m.observe(0, 400));
        assert!(!m.observe(1, 800));
        assert!(!m.observe(255, 1000));
        assert!(!m.observe(0, 1250));
        assert!(!m.observe(255, 1400));
        assert!(m.observe(65535, 1650));
        assert!(!m.observe(0, 6000));
    }

    #[test]
    fn local_change_wakes_even_with_equal_hash() {
        use super::LocalUi;
        let base = LocalUi { size: Some((1280, 720)), dialog: false, skip: false, blue: false };
        assert!(!base.changed(Some(base), 0, Some(0)));
        for ui in [
            LocalUi { dialog: true, ..base },
            LocalUi { skip: true, ..base },
            LocalUi { blue: true, ..base },
            LocalUi { size: Some((1920, 1080)), ..base },
        ] {
            assert!(ui.changed(Some(base), 0, Some(0)));
            assert!(base.changed(Some(ui), 0, Some(0)));
        }
        assert!(base.changed(Some(base), u64::MAX, Some(0)));
    }

    #[test]
    fn static_menu_reuse_is_bounded() {
        use super::{refresh_interval, Screen};
        assert_eq!(refresh_interval(true, Screen::MainMenu, true), 5000);
        assert_eq!(refresh_interval(false, Screen::MainMenu, true), 2500);
        assert_eq!(refresh_interval(true, Screen::MainMenu, false), 2500);
        assert_eq!(refresh_interval(true, Screen::InMatch, true), 2500);
        assert_eq!(refresh_interval(true, Screen::HasConfirm, true), 2500);
    }

    /// 离线独立帧诊断，不连接游戏，不将目录名当成实际决策依据。
    #[test]
    #[ignore = "需要本地精华图库及 OCR 模型"]
    fn curated_frames() {
        use std::io::Write;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let data = std::env::var_os("EBOT_REPLAY_DIR").map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("dataset_work/for_xanylabeling"));
        std::fs::create_dir_all(root.join("dataset_work")).unwrap();
        let mut files: Vec<_> = std::fs::read_dir(data).unwrap().map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
        files.sort();
        assert_eq!(files.len(), 1085);
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let mut out = std::fs::File::create(root.join("dataset_work/curated-replay.tmp")).unwrap();
        let mut conflicts = Vec::new();
        let mut labeled = 0;
        let mut wrong = 0;
        let mut missed = 0;
        let mut focus_cases = 0;
        let mut repeated_cases = 0;
        writeln!(out, "file\tscreen\tpopup\tmatch_hint\tevidence\tcold_screen\tdialog\tcandidate\tcold_evidence").unwrap();
        for (i, path) in files.iter().enumerate() {
            let (pixels, w, h) = bot_capture::load_png_bgra(path.to_str().unwrap()).unwrap();
            let seq = client.upload_frame(&pixels, w, h).unwrap();
            client.submit_detect_seq(Some(seq));
            let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
            let (words, _, _) = client.wait_ocr_full(id, 10000).expect("OCR 超时");
            let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
            let ocr = crate::brain_adapter::snapshot_to_ocr(&snap);
            let (p, light, hash) = bot_vision::probe_all_with_dhash(&pixels, w, h);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let boxes = loop {
                if let Some((boxes, _)) = client.drain_detect() { break boxes; }
                assert!(std::time::Instant::now() < deadline, "YOLO 超时");
                std::thread::sleep(std::time::Duration::from_millis(2));
            };
            let mut dets = crate::vision_client::to_det_counts(&boxes);
            dets.center_dialog_panel |= p.has_center_dialog_panel;
            let prepared = bot_engine::classify::PreparedOcr::new(&snap);
            let (cold, cold_evidence, _) = super::classify_prepared(&prepared, &super::to_probe_input(&p, light),
                dets, bot_engine::ClassifyContext { cn: true, allow_corner_in_match: false, ..Default::default() },
                &super::ProbeThresholds::default());
            let (screen, evidence, _) = super::classify_prepared(&prepared, &super::to_probe_input(&p, light),
                dets, bot_engine::ClassifyContext { cn: true, ..Default::default() },
                &super::ProbeThresholds::default());
            let frame = Some((pixels.as_slice(), w, h));
            let popup = bot_vision::popup::decide(Some(&ocr), frame).0;
            let hint = if screen == bot_engine::Screen::InMatch {
                bot_vision::quick::in_match_advance(Some(&ocr), frame)
                    .map(|hit| if hit.use_trigger { "RT" } else { "A" }).unwrap_or("-")
            } else { "-" };
            writeln!(out, "{}\t{screen:?}\t{popup:?}\t{hint}\t{}\t{cold:?}\t{}\t{}\t{}", path.file_name().unwrap().to_string_lossy(),
                evidence.replace(['\n','\r','\t'], " "), dets.center_dialog_panel, cold == bot_engine::Screen::Unknown && bot_engine::classify::match_scene_candidate(&snap, &super::to_probe_input(&p, light), dets), cold_evidence.replace(['\n','\r','\t'], " ")).unwrap();
            // 只在推理完成后查标注。分组含误标，使用目视复核的关键场景做断言。
            use bot_engine::Screen::*;
            let name = path.file_name().unwrap().to_str().unwrap();
            let key = name.split('_').next().unwrap();
            let expected = match key {
                "0255" | "0256" | "0260" | "0263" | "0265" | "1032" => Some(CnWeeklyPage),
                "0846" | "0853" => Some(HasConfirm),
                // 04 分组中的五张比赛回放，以及三张右下角 RT 跳过的暗场动画。
                "0038" | "0056" | "0100" | "0122" | "0131" | "0042" | "0045" | "0103" => Some(InMatch),
                "0186" | "0241" | "0252" | "0356" | "0379" | "0613" | "0686" | "0911" => Some(InMatch),
                "0271" | "0275" | "0280" => Some(CampaignGridPage),
                "0002" | "0004" | "0024" | "0067" => Some(CnWeeklyPage),
                _ => None,
            };
            if let Some(want) = expected {
                labeled += 1;
                if cold == Unknown { missed += 1; }
                else if cold != want { wrong += 1; }
            }
            if expected.is_some_and(|want| cold != want || screen != want) {
                conflicts.push(format!("{name} 期望 {expected:?}，实际 {cold:?}/{screen:?}"));
            }
            if matches!(key, "0042" | "0045" | "0103") {
                eprintln!("{key} 蓝键 {:.3}，{dets:?}，{hint}，{:?}", p.blue_advance_ratio,
                    snap.words.iter().filter(|w| w.y > 0.8).map(|w| (&w.text, w.x, w.y)).collect::<Vec<_>>());
                if hint != "RT" { conflicts.push(format!("{name} 未识别 RT 跳过")); }
            }
            if expected != Some(InMatch) && matches!(name.split('_').nth(1), Some("02" | "03" | "04" | "05" | "07" | "09"))
                && (screen == InMatch || cold == InMatch) {
                conflicts.push(format!("{name} 非比赛页面被当作比赛"));
            }
            if let Some(want) = match key { "0002" => Some(2), "0004" => Some(1),
                "0024" => Some(4), "0067" => Some(5), _ => None } {
                let actual = bot_modules::cn_weekly_brain::detect_focused_challenge_card(&ocr, frame);
                if actual != Some(want) { conflicts.push(format!("{name} 焦点 {actual:?}，应为 {want}")); }
                focus_cases += 1;
            }
            if cold == Unknown && bot_engine::classify::match_scene_candidate(
                &snap, &super::to_probe_input(&p, light), dets) {
                let mut motion = super::MatchMotion::default();
                for at in [0, 450, 900, 1350] { assert!(!motion.observe(hash, at)); }
                repeated_cases += 1;
            }
            if i % 100 == 0 { eprintln!("已验证 {} / {}", i + 1, files.len()); }
        }
        drop(out);
        eprintln!("冷启动已标注 {labeled}，误判 {wrong}，漏判 {missed}");
        assert_eq!(labeled, 31);
        assert_eq!(focus_cases, 4);
        assert!(repeated_cases > 0);
        eprintln!("焦点回放 {focus_cases}，重复帧守卫 {repeated_cases}，冲突 {conflicts:?}");
        assert!(conflicts.is_empty());
        std::fs::rename(root.join("dataset_work/curated-replay.tmp"),
            root.join("dataset_work/curated-replay.tsv")).unwrap();
    }

    fn check_weekly_home(var: &str, expected: bot_modules::cn_weekly_brain::CwScreen) {
        use bot_modules::{cn_weekly::CnWeekly, ModuleContext, Scenario, StepOutcome};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let path = std::env::var(var).unwrap();
        let (pixels, w, h) = bot_capture::load_png_bgra(&path).unwrap();
        let seq = client.upload_frame(&pixels, w, h).unwrap();
        let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
        let (words, _, _) = client.wait_ocr_full(id, 5000).expect("OCR 超时");
        let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
        let ocr = crate::brain_adapter::snapshot_to_ocr(&snap);
        let (p, light, _) = bot_vision::probe_all_with_dhash(&pixels, w, h);
        let (screen, evidence, _) = super::classify_frame(&snap, &super::to_probe_input(&p, light),
            Default::default(), bot_engine::ClassifyContext { cn: true, ..Default::default() },
            &super::ProbeThresholds::default());
        let tab = bot_modules::cn_weekly_brain::classify_with_frame(&ocr, Some((&pixels, w, h)));
        eprintln!("{var} {screen:?} {evidence:?} {tab:?} {:?}", ocr.text_in(0., 0., 1., 0.13));
        assert_eq!(tab, expected);
        assert!(matches!(bot_engine::navigation::route(bot_core::catalog::ids::CN_WEEKLY,
            screen, false, true), bot_engine::navigation::Route::Scenario));
        let ctx = ModuleContext {
            advance: None, tracked_ui: None, known_points: None,
            screen, ocr: &ocr, streak: 1,
            matches_done: 0, key_matches: 0, frame: Some((&pixels, w, h)),
            dets: &[], config: Default::default(),
        };
        let mut module = CnWeekly::new();
        let mut clicks = vec![];
        for _ in 0..2 {
            assert_eq!(module.step(&ctx), StepOutcome::Wait);
            for effect in module.take_effects() {
                if let bot_engine::SideEffect::Click { x, y, .. } = effect {
                    clicks.push((x, y));
                }
            }
        }
        eprintln!("比赛页点击 {clicks:?}");
        assert_eq!(clicks.len(), 1);
        let (x, y) = clicks[0];
        if expected == bot_modules::cn_weekly_brain::CwScreen::HomeMatch {
            assert!((0.07..0.33).contains(&x) && (0.17..0.81).contains(&y));
        } else {
            assert!((x * 1280.0 - 494.0).abs() < 15.0 && (y * 720.0 - 56.0).abs() < 12.0);
        }
    }

    #[test]
    #[ignore = "EBOT_CH_0..4 挑战清单首尾、详情两种焦点、奖励全满弹窗"]
    fn weekly_challenge_capture() {
        use bot_modules::{cn_weekly_brain as brain, cn_weekly::CnWeekly, ModuleContext, Scenario, StepOutcome};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut client = crate::vision_client::VisionClient::new();
        assert!(client.start_full(Some(&root.join("assets/models")), 0, 960, "tiny"));
        let mut m = CnWeekly::new();
        for i in 0..5 {
            let path = std::env::var(format!("EBOT_CH_{i}")).unwrap();
            let (pixels, w, h) = bot_capture::load_png_bgra(&path).unwrap();
            let seq = client.upload_frame(&pixels, w, h).unwrap();
            let id = client.submit_ocr_roi(seq, crate::ort_ocr::OcrRoi::Full).unwrap();
            let (words, _, _) = client.wait_ocr_full(id, 5000).unwrap();
            let snap = crate::vision_client::to_snapshot_sized(&words, w, h);
            let ocr = crate::brain_adapter::snapshot_to_ocr(&snap);
            let (p, light, _) = bot_vision::probe_all_with_dhash(&pixels, w, h);
            let (screen, _, _) = super::classify_frame(&snap, &super::to_probe_input(&p, light),
                Default::default(), bot_engine::ClassifyContext { cn: true, ..Default::default() },
                &super::ProbeThresholds::default());
            let frame = Some((&pixels[..], w, h));
            let ctx = ModuleContext { advance: None, tracked_ui: None, known_points: None, screen, ocr: &ocr, streak: 1, matches_done: 0,
                key_matches: 0, frame, dets: &[], config: Default::default() };
            let cw = brain::classify_with_frame(&ocr, frame);
            let cards = brain::scan_challenge_cards(&ocr, frame);
            let peek = brain::has_right_edge_peek_card(frame);
            let focus = brain::detect_focused_challenge_card(&ocr, frame);
            let rewards = brain::parse_main_reward_progress(&ocr);
            if i == 4 { eprintln!("{:?}", ocr.words_in(0., 0.24, 0.86, 0.51)); }
            eprintln!("{i} {screen:?} {cw:?} {cards:?} {peek} {focus:?} {rewards:?} {:?}",ocr.joined_text());
            if i == 2 { m = CnWeekly::new(); }
            for _ in 0..20 {
                let out = m.step(&ctx);
                let effects = m.take_effects();
                if out != StepOutcome::Wait || effects.iter().any(|e| matches!(e,bot_engine::SideEffect::Click{..})) {
                    eprintln!("=> {out:?} {effects:?}");
                    break;
                }
            }
        }
    }

    #[test]
    fn candidates_start_with_configured() {
        let c = capture_candidates("wgc", false);
        assert_eq!(c[0], "wgc", "用户配置必须排第一");
    }

    #[test]
    fn candidates_include_fallbacks() {
        let c = capture_candidates("wgc", false);
        assert!(c.contains(&"wgc"), "应包含 wgc");
        assert!(c.contains(&"gdi"), "应包含 gdi 兜底");
    }

    #[test]
    fn candidates_do_not_duplicate() {
        let c = capture_candidates("wgc", false);
        let count = c.iter().filter(|x| **x == "wgc").count();
        assert_eq!(count, 1, "不该重复，实际 {c:?}");
    }

    #[test]
    fn unknown_backend_still_gets_fallbacks() {
        let c = capture_candidates("nonexistent", false);
        assert!(c.contains(&"wgc"));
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
    use bot_engine::classify::{ClassifyContext, DetCounts, ProbeInput};
    use bot_engine::{OcrSnapshot, OcrSnapshotWord};

    fn th() -> ProbeThresholds {
        ProbeThresholds::default()
    }

    fn snap(words: &[(&str, f64, f64)]) -> OcrSnapshot {
        OcrSnapshot {
            words: words
                .iter()
                .map(|(t, x, y)| OcrSnapshotWord {
                    text: (*t).to_string(),
                    x: *x,
                    y: *y,
                    w: 0.1,
                    h: 0.03,
                })
                .collect(),
            width: 1920,
            height: 1080,
        }
    }

    #[test]
    fn blank_page_is_loading() {
        let p = ProbeInput {
            corner_content_ratio: 0.001,
            mean_luma: 0.1,
            ..Default::default()
        };
        let (sc, _, _) = classify_frame(
            &OcrSnapshot::default(),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc, Screen::Loading);
    }

    #[test]
    fn reward_or_exp_menu_word_never_fakes_full_time() {
        // 回归：旧版 `refine_with_ocr` 把任何含「获得/经验值/评价」的菜单页都判成 FullTime，
        // 触发可信终场关场虚增场次。接入 24 界面分类器后必须精确区分。
        let p = ProbeInput {
            corner_content_ratio: 0.48,
            mean_luma: 0.25,
            pitch_ratio: 0.2455,
            dark_pitch_ratio: 0.115,
            ..Default::default()
        };
        let ocr = snap(&[("获得经验值加成", 0.5, 0.4), ("前往比赛", 0.8, 0.85)]);
        let (sc, _, _) = classify_frame(
            &ocr,
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc, Screen::LeaguePage);
    }

    #[test]
    fn real_pitch_frame_is_in_match() {
        let p = ProbeInput {
            corner_content_ratio: 0.9,
            mean_luma: 0.45,
            pitch_ratio: 0.8185,
            dark_pitch_ratio: 0.9904,
            ..Default::default()
        };
        let (sc, _, _) = classify_frame(
            &snap(&[("我的联赛", 0.5, 0.2)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc, Screen::InMatch);
    }

    #[test]
    fn dark_night_pitch_is_in_match_via_dark_ratio() {
        let p = ProbeInput {
            corner_content_ratio: 0.9,
            mean_luma: 0.12,
            pitch_ratio: 0.02,
            dark_pitch_ratio: 0.98,
            ..Default::default()
        };
        let (sc, _, _) = classify_frame(
            &snap(&[("跳过", 0.85, 0.90)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc, Screen::InMatch);
    }

    #[test]
    fn difficulty_and_key_match_screens_reach_runtime_classifier() {
        let p = ProbeInput {
            corner_content_ratio: 0.45,
            mean_luma: 0.2,
            ..Default::default()
        };
        let (sc_diff, _, _) = classify_frame(
            &snap(&[("选择赛事等级", 0.5, 0.10), ("前往比赛", 0.8, 0.85)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc_diff, Screen::DifficultyPage);

        let (sc_key, _, _) = classify_frame(
            &snap(&[("关键比赛", 0.5, 0.35), ("OK", 0.5, 0.62)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc_key, Screen::KeyMatchDialog);
    }

    #[test]
    fn yolo_item_list_and_main_menu_work_through_classify_frame() {
        let p = ProbeInput {
            corner_content_ratio: 0.45,
            mean_luma: 0.2,
            ..Default::default()
        };
        let (sc_items, _, _) = classify_frame(
            &snap(&[("经验值", 0.3, 0.4)]),
            &p,
            DetCounts {
                item_row: 3,
                btn_back: 1,
                ..Default::default()
            },
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc_items, Screen::ItemList);
    }

    #[test]
    fn full_time_requires_header_line_and_beats_pitch() {
        let p = ProbeInput {
            corner_content_ratio: 0.5,
            mean_luma: 0.12,
            pitch_ratio: 0.50,
            ..Default::default()
        };
        let (sc, _, _) = classify_frame(
            &snap(&[("比赛结束", 0.5, 0.30)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
        assert_eq!(sc, Screen::FullTime);
    }

    #[test]
    fn evidence_contains_probe_numbers() {
        let p = ProbeInput {
            corner_content_ratio: 0.5,
            mean_luma: 0.8,
            mostly_light: true,
            ..Default::default()
        };
        let (_, ev, _) = classify_frame(
            &snap(&[("说明", 0.5, 0.1), ("积分", 0.5, 0.2), ("前往比赛", 0.5, 0.3), ("规则", 0.5, 0.4), ("赛季", 0.5, 0.5)]),
            &p,
            DetCounts::default(),
            ClassifyContext::default(),
            &th(),
        );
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
