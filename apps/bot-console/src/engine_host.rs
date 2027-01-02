//! 进程内引擎宿主：把引擎直接跑在 GUI 进程里，**不起子进程、不弹 CMD**。
//!
//! ## 为什么改
//!
//! 上一版是「GUI 拉 bot-worker.exe 子进程 + 命名管道」。问题：
//! 1. 双击开始就跳一个黑色 CMD 窗口（子进程是 console 子系统）；
//! 2. 分发要带两个文件，跟正式版「单 exe」不一致；
//! 3. 子进程崩溃/被杀后要处理孤儿。
//!
//! 现在引擎作为后台线程跑在同一进程里，命令/事件用 `std::sync::mpsc` 传递。
//! 消息模型仍是 [`bot_ipc::Msg`]——所以将来要切回独立进程（比如调试时）
//! 只换这个 host，UI 代码一行不用改。
//!
//! ## 线程模型
//!
//! ```text
//!   GUI 线程                       引擎线程
//!     │  tx_cmd.send(Msg::start) ──►  rx_cmd.recv()
//!     │                                   │
//!     │                              Engine::step()
//!     │                                   │
//!     │  rx_evt.recv() ◄──────────────  tx_evt.send(Msg)
//! ```

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bot_core::config::AppConfig;
use bot_engine::{Engine, EngineConfig, EngineIo, EngineStats, LoopOutcome};
use bot_ipc::{ev, Msg};

/// 检查游戏窗口句柄是否依然有效（游戏关闭或崩溃后 `IsWindow` 返回 0）。
#[cfg(windows)]
fn is_window_alive(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(hwnd: isize) -> i32;
    }
    unsafe { IsWindow(hwnd) != 0 }
}

#[cfg(not(windows))]
fn is_window_alive(_hwnd: isize) -> bool {
    true
}

/// 引擎宿主状态（与旧 `WorkerHost` 保持同名同义，UI 不用改）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostState {
    Idle,
    Launching,
    Connecting,
    Connected,
    Failed(String),
}

impl HostState {
    pub fn label(&self) -> &str {
        match self {
            Self::Idle => "未启动",
            Self::Launching => "启动中",
            Self::Connecting => "连接中",
            Self::Connected => "已连接",
            Self::Failed(_) => "失败",
        }
    }
}

/// 引擎线程的控制句柄。
pub struct LocalEngine {
    pub trace: bot_engine::trace::Trace,
    pub previous_failure: Option<(std::time::Instant, bot_engine::trace::Snapshot)>,
    state: HostState,
    tx_cmd: Option<Sender<Msg>>,
    rx_evt: Receiver<Msg>,
    tx_evt: Sender<Msg>,
    log: Vec<String>,
    /// 当前会话引擎线程是否还活着（每轮独立 Arc，绝不跨会话复用）。
    alive: Arc<AtomicBool>,
    /// 引擎线程句柄（用于退出时确定性等待安全收尾）。
    worker: Option<thread::JoinHandle<()>>,
    /// 当前会话的退出通知信号（每轮独立 Arc，配合 Condvar 立即唤醒看门狗与等待方）。
    done: Arc<(Mutex<bool>, Condvar)>,
    /// 递增的会话编号：每轮 start 分配一次，用于诊断线程命名与会话隔离。
    session_id: u64,
    /// 每帧统计（供 UI 显示）。
    last_stats: EngineStats,
    /// 历史预览帧槽位：DWM 接管预览后引擎不再写入，仅保留供 main.rs 排空调用。
    frame_slot: Arc<Mutex<Option<(Vec<u8>, u32, u32)>>>,
    /// 非正常结束时的现场快照与简易判断槽位：引擎线程写，GUI 线程取走并弹窗。
    abnormal_stop_slot: Arc<Mutex<Option<crate::abnormal_stop::AbnormalStopReport>>>,
}

impl LocalEngine {
    pub fn new() -> Self {
        let (tx_evt, rx_evt) = channel();
        Self {
            trace: Default::default(),
            previous_failure: None,
            state: HostState::Idle,
            tx_cmd: None,
            rx_evt,
            tx_evt,
            log: Vec::new(),
            alive: Arc::new(AtomicBool::new(false)),
            worker: None,
            done: Arc::new((Mutex::new(true), Condvar::new())),
            session_id: 0,
            last_stats: EngineStats::default(),
            frame_slot: Arc::new(Mutex::new(None)),
            abnormal_stop_slot: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> &HostState {
        &self.state
    }

    pub fn is_connected(&self) -> bool {
        self.state == HostState::Connected
    }

    pub fn worker_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.is_finished())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn drain_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// 启动引擎线程。
    ///
    /// `io` 决定抓帧方式：`true` = 真实抓帧（DXGI/WGC），`false` = DryRun。
    pub fn start(&mut self, io: StartOptions) -> bool {
        if self.state == HostState::Connected {
            self.log.push("引擎已在运行".into());
            return true;
        }
        // 若上一轮引擎线程仍在收尾，先等它退出再启动新线程；超时则拒绝重入，
        // 杜绝两个引擎线程并发争抢 WGC / 手柄 / 停靠窗口。
        if self.worker.is_some() && !self.shutdown_and_wait(Duration::from_secs(2)) {
            self.log
                .push("上一轮引擎线程仍在收尾，暂时无法重新启动，请稍后再试".into());
            return false;
        }
        // 上轮已 join。隔离其尾部的 STOPPED / STATS，避免污染新会话。
        (self.tx_evt, self.rx_evt) = channel();
        self.state = HostState::Launching;
        let previous = self.trace.snapshot();
        if previous.fault.is_some() {
            self.previous_failure = Some((std::time::Instant::now(), previous));
        }
        self.trace = Default::default();
        let trace = self.trace.clone();

        let (tx_cmd, rx_cmd) = channel::<Msg>();
        let tx_evt = self.tx_evt.clone();
        // 每轮会话独占 alive / done / session_id：
        // 停后 5 秒内重启时，旧看门狗只盯旧 Arc，绝不会读到新会话的心跳或误判新会话已死。
        let alive = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let alive_for_watchdog = alive.clone();
        let alive_for_host = alive.clone();
        let done_for_watchdog = done.clone();
        let done_for_thread = done.clone();
        // 新会话启动前清空上一次残留的异常停止报告
        if let Ok(mut slot) = self.abnormal_stop_slot.lock() {
            *slot = None;
        }
        let abnormal_stop_slot = self.abnormal_stop_slot.clone();
        // 数据目录：引擎线程退出时按它恢复物理手柄
        let data_dir_for_cleanup = io.data_dir.clone();
        // 模块 id：决定挂哪个状态机。在 io 被 move 进闭包前取出。
        let module_id = io.module_id.clone();
        // 接力目标：由 `with_module` 按模块挑好（周活动刷完要交给谁）。
        let handoff_target = io.handoff_target.clone();
        // 主循环心跳：引擎线程每轮写一次，看门狗线程读。
        let heartbeat = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let heartbeat_for_thread = heartbeat.clone();

        // 引擎线程：建 IO → 跑主循环
        let spawn_result = thread::Builder::new()
            .name("bot-engine".into())
            .spawn(move || {
                struct ExitSignal {
                    alive: Arc<std::sync::atomic::AtomicBool>,
                    done: Arc<(Mutex<bool>, Condvar)>,
                }
                impl Drop for ExitSignal {
                    fn drop(&mut self) {
                        self.alive.store(false, Ordering::SeqCst);
                        let (lock, cvar) = &*self.done;
                        if let Ok(mut finished) = lock.lock() {
                            *finished = true;
                        }
                        cvar.notify_all();
                    }
                }
                let _exit_signal = ExitSignal {
                    alive: alive.clone(),
                    done: done_for_thread,
                };
                alive.store(true, Ordering::SeqCst);

                let mut engine_cfg = EngineConfig {
                    ocr_interval_ms: io.ocr_interval_ms,
                    ocr_interval_in_match_ms: 2500,
                    page_timeout_s: io.page_timeout_s,
                    loading_timeout_s: io.loading_timeout_s,
                    match_timeout_min: io.match_timeout_min,
                    tap_hold_ms: io.tap_hold_ms,
                    poll_ms: 100,
                    stop_after_matches: io.limits.matches,
                    stop_after_key_matches: io.limits.key_matches,
                    capture: io.capture_backend.clone(),
                    // 手柄后端名要反映**实际**情况：
                    // attach_pad 为真时下面会换成真实后端，日志不能还写 DryRun。
                    pad_backend: if io.attach_pad {
                        match io.pad_kind {
                            bot_core::config::PadBackendKind::Vigem => "ViGEm（待连接）".to_string(),
                            bot_core::config::PadBackendKind::XInputProxy => {
                                "XInputProxy（待连接）".to_string()
                            }
                        }
                    } else {
                        "DryRun".to_string()
                    },
                    retap_after_ms: 2800,
                    idle_tap_min_ms: io.idle_tap_min_ms,
                    idle_tap_max_ms: io.idle_tap_max_ms,
                    idle_use_trigger: io.idle_use_trigger,
                    result_a_key_count: io.result_a_key_count,
                };

                let mut park_session = io.park;
                let boxed: Box<dyn EngineIo> = if io.real_capture {
                    match crate::real_io::RealIo::new_with_memory(
                        &io.capture_backend,
                        io.hwnd,
                        bot_input::HumanPacing::from_config(&io.timing),
                        io.ocr_interval_ms,
                        crate::real_io::ProbeThresholds::default(),
                        io.park,
                        Some(io.data_dir.as_path()),
                    ) {
                        Ok(mut rio) => {
                            let tx = tx_evt.clone();
                            rio.set_log_sink(Box::new(move |level: &str, text: &str| {
                                let _ = tx.send(Msg::ev_log(level, text));
                            }));
                            // 训练帧要落到数据目录，和正式版同一处（data/trainingframes/）。
                            rio.set_data_dir(io.data_dir.clone());
                            rio.set_cn(
                                bot_core::catalog::find(&module_id)
                                    .map(|m| m.server == bot_core::ServerRegion::Cn)
                                    .unwrap_or(false),
                            );
                            // 按键抬起后的拟人间隔（正式版 `Timing.TapGapMs`，默认 220）。
                            rio.set_tap_gap_ms(io.timing.TapGapMs.max(0) as u32);
                            // 开发者页两个采集开关：启动时定一次，界面文案也是「下次挂机生效」。
                            rio.set_telemetry(io.frame_dump_interval_ms, io.suspicious_throttle_s);

                            // 挂真实 OCR：有模型目录才挂，失败退回探针分类
                            if io.attach_vision {
                                // 先报告模型状态：缺文件时明确说缺什么，
                                // 而不是等视觉服务启动失败报「加载失败」
                                let status = crate::vision_client::models_status(
                                    io.models_dir.as_deref(),
                                );
                                let level = if io.models_dir.is_some() { "Info" } else { "Warn" };
                                let _ = tx_evt.send(Msg::ev_log(level, status));

                                let models = io.models_dir.as_deref();
                                rio.attach_vision_tier(models, io.hwnd, io.det_limit, &io.tier);
                            }

                            // 仅在 ViGEm 核验冲突后按用户开关临时禁用实体手柄。
                            if io.attach_pad {
                                let base = io.data_dir.clone();
                                let intl = bot_core::catalog::find(&module_id)
                                    .map(|m| m.server != bot_core::ServerRegion::Cn)
                                    .unwrap_or(true);
                                let hide = io.module_config.Pad.VigemHidePhysical;
                                match io.pad_kind {
                                    bot_core::config::PadBackendKind::Vigem => {
                                        rio.attach_vigem_with(&base, hide);
                                    }
                                    bot_core::config::PadBackendKind::XInputProxy => {
                                        rio.attach_proxy_or_fallback(
                                            io.pad_target_mask,
                                            &base,
                                            hide,
                                            intl,
                                        );
                                    }
                                }
                                engine_cfg.pad_backend = rio.pad_backend_name().to_string();
                            }

                            // 手柄接管受阻（如真实手柄死占 slot0，或代理未生效且 ViGEm 亦不可用）：
                            // 对齐正式版 `v7.3.5` `PadTakeoverBlockedException`，立即中止会话并恢复真实手柄，
                            // 绝不带着无输出的手柄空转。
                            if let Some(blocked) = rio.takeover_blocked().map(|s| s.to_string()) {
                                let _ = tx_evt.send(Msg::ev_log("Error", blocked.clone()));
                                let mod_name = bot_core::catalog::find(&module_id)
                                    .map(|m| m.name)
                                    .unwrap_or(module_id.as_str());
                                let report = build_abnormal_report(
                                    mod_name,
                                    &blocked,
                                    None,
                                    None,
                                    0,
                                    &io.data_dir,
                                );
                                if let Ok(mut slot) = abnormal_stop_slot.lock() {
                                    *slot = Some(report);
                                }
                                rio.release_pads(&io.data_dir);
                                bot_padctl::remove_session_marker(&io.data_dir);
                                let _ = tx_evt.send(Msg::ev_exited(blocked));
                                return;
                            }

                            // ViGEm 是系统设备。游戏失焦时可能暂停读取 XInput。
                            // 按实际后端处理（包括代理超时回退），只在启动时请求一次焦点。
                            if rio.pad_name() == "ViGEm" {
                                park_session = false;
                                let window = bot_input::BackgroundMouse::new(io.hwnd);
                                let note = match window.ensure_active() {
                                    Ok(topmost) => {
                                        if topmost {
                                            window.clear_topmost();
                                        }
                                        "[输入] ViGEm 使用前台模式，本次不隐藏游戏窗口，请保持游戏在前台"
                                    }
                                    Err(_) => "[输入] ViGEm 未取得游戏焦点，请手动切到游戏窗口，本次不隐藏游戏",
                                };
                                let _ = tx_evt.send(Msg::ev_log("Info", note));
                            }

                            // 抓帧/手柄后端并进「会话启动」那一行（引擎 start 会打），
                            // 这里只报用户真正要操心的停靠意愿。
                            // 停靠的实际起停跟着会话走（见主循环）。
                            let _ = tx_evt.send(Msg::ev_log(
                                "Info",
                                format!(
                                    "后台停靠：{}",
                                    if park_session { "开" } else { "关" }
                                ),
                            ));
                            Box::new(rio)
                        }
                        Err(e) if io.attach_pad => {
                            let reason = format!("真实抓帧初始化失败，未接管手柄：{e}");
                            bot_padctl::remove_session_marker(&io.data_dir);
                            let _ = tx_evt.send(Msg::ev_log("Error", reason.clone()));
                            let _ = tx_evt.send(Msg::ev_exited(reason));
                            return;
                        }
                        Err(e) => {
                            let _ = tx_evt.send(Msg::ev_log(
                                "Error",
                                format!("真实抓帧初始化失败：{e}，回退 DryRun"),
                            ));
                            Box::new(crate::dry_run_io::DryRunIo::new(tx_evt.clone()))
                        }
                    }
                } else {
                    let _ = tx_evt.send(Msg::ev_log("Info", "IO=dryrun（脚本化帧）"));
                    Box::new(crate::dry_run_io::DryRunIo::new(tx_evt.clone()))
                };

                let mut engine = Engine::new(boxed, engine_cfg);
                engine.trace = trace;
                engine.load_history(io.data_dir.join("action-history.json"));

                // 后台停靠：把游戏窗口移出屏幕（挂机时窗口不该占着别人的屏幕）。
                //
                // ## 为什么改成「跟着会话走」而不是「跟着引擎线程走」
                //
                // 2026-12-02 用户实机反馈：点「停止」后挂机确实停了，但停靠看门狗
                // 还在跑 —— 用左栏的「窗口防卡死」把游戏窗口搬回屏幕，2.5 秒后又被
                // 挪出屏幕，用户根本拿不回窗口。
                //
                // 根因是停靠器在**建引擎线程时**就 start，之后再也无人 stop：
                // 会话的启停只改 `Session::phase`，停靠看门狗完全不看它。
                // 现在改成主循环里比对「会话是否活跃」，活跃→停靠、不活跃→还原，
                // 所以点停止、跑完场次、出错中止都会把窗口放回原处。
                //
                // ## 为什么要跳过硬鼠标模块
                //
                // 停靠对所有模块一律生效，不再按 `needs_mouse` 豁免。
                //
                // 这里曾经有一段「本模块靠真实鼠标点击推进，窗口移出屏幕后光标
                // 够不到，本次不停靠」—— 那是把点击做成真鼠标之后被迫加的保护。
                // 正式版从来没这个豁免：它的 `BackgroundMouse` 默认走
                // `PostMessage` 投窗口消息，窗口在屏幕外照样能点，所以停靠与点击
                // 可以共存。Rust 侧现在把默认路径改回后台消息了（见
                // `bot_input::MouseMode`），这条豁免就应该删掉 ——
                // 留着会让用户看到「后台停靠开关开着却没反应」。
                //
                // 真鼠标只在模块卡住多轮后由 `cn_ladder` 升级使用；那种情况下
                // 窗口被停靠到屏幕外确实点不到，但升级本身就意味着后台模式已经
                // 打不动，此时少一次点击不影响结论。
                let is_giftcode = module_id == bot_core::catalog::ids::CN_GIFT_CODE;
                let wants_park = park_session && !is_giftcode;
                if park_session && is_giftcode {
                    let _ = tx_evt.send(Msg::ev_log(
                        "Info",
                        "[停靠] 国服礼包码需弹窗粘贴交互，本次会话跳过后台停靠",
                    ));
                }
                // 先建好但不启动：会话真正跑起来时才把窗口移走（见主循环里的状态比对）。
                let mut parker = if wants_park && io.hwnd != 0 {
                    let tx = tx_evt.clone();
                    Some(bot_sys::BackgroundParker::new(
                        Some(io.data_dir.clone()),
                        std::sync::Arc::new(move |level: &str, text: &str| {
                            let _ = tx.send(Msg::ev_log(level, text));
                        }),
                    ))
                } else {
                    None
                };
                let mut park_active = false;
                let mut park_attempted = false;
                let mut parked_hwnd: isize = 0;
                // 「GDI + 停靠 = 黑帧」已经触发过，本次运行不再停靠。
                let mut park_black_disabled = false;

        // 挂模块状态机：按当前选中的模块 id 造对应的场景。
        //
        // 这是「引擎不认识具体场景」的落点：这里只出现 `bot_modules::create`
        // 和适配器，具体的 MyLeague/WeeklyEvent/Ladder/Stud 全在 bot-modules 里，
        // 引擎侧一个类型都看不到。
        match crate::brain_adapter::create_runtime_scenario(&module_id, &data_dir_for_cleanup) {
            Some(scenario) => {
                let brain = crate::brain_adapter::BrainAdapter::with_limits(
                    scenario,
                    &io.module_config,
                    io.limits,
                );
                let _ = tx_evt.send(Msg::ev_log(
                    "Debug",
                    format!("模块状态机：{}（{}）", brain.module_id(), module_id),
                ));
                engine.set_brain(Box::new(brain));
            }
            None => {
                let _ = tx_evt.send(Msg::ev_log(
                    "Warn",
                    format!("模块 {module_id} 没有状态机，退回通用决策"),
                ));
            }
        }

        // 接力工厂：刷完周活动要换模块继续跑，那一刻需要新建下一台状态机。
        //
        // 引擎自己不认识任何具体场景（`ARCH-ENGINE-KNOWLEDGE`），所以工厂只能
        // 在这里注入。使用本次启动快照，防止从磁盘重新读回已被队列覆盖的接力设置。
        {
            let factory_cfg = io.module_config.clone();
            let factory_data_dir = data_dir_for_cleanup.clone();
            engine.set_brain_factory(Box::new(move |id: &str| {
                crate::brain_adapter::create_runtime_scenario(id, &factory_data_dir).map(|scenario| {
                    Box::new(crate::brain_adapter::BrainAdapter::new(
                        scenario,
                        factory_cfg.clone(),
                    )) as Box<dyn bot_engine::ModuleBrain>
                })
            }));
        }

                // 主循环
                //
                // `should_exit` 用于「命令通道断开」时跳出外层循环，
                // 而不是 `return` —— 那样会跳过线程尾部的 restore_all。
                // 主循环心跳：每轮写一次毫秒时间戳（引擎线程自己的时钟）。
                //
                // 2026-12-01 实机事故：引擎线程在 23:28:37 之后**完全静默**——
                // 不写日志、不存帧、不报错，11 分钟后进程才崩。用户看到的是
                // 「界面显示在跑，但什么都不发生」，没有任何线索。
                // 心跳让下一个看门狗线程能在 20 秒内把「卡住」变成一条日志。
                let heartbeat = heartbeat_for_thread.clone();
                let hb_start = std::time::Instant::now();

                let mut should_exit = false;
                // 上一次推给 GUI 的场次（变化立刻发，没变化 5 秒补一发）。
                let mut stats_module = module_id.clone();
                let mut last_pushed_matches = u64::MAX;
                let mut last_pushed_key = u64::MAX;
                let mut last_pushed_maxed = u64::MAX;
                let mut last_pushed_skipped = u64::MAX;
                let mut last_stats_push: Option<std::time::Instant> = None;
                let mut last_mute_sync: Option<std::time::Instant> = None;
                let mut game_muted = false;
                if io.mute_game {
                    if let Ok(n) = bot_sys::audio::apply_game_mute(true) {
                        if n > 0 {
                            game_muted = true;
                            let _ = tx_evt.send(Msg::ev_log("Info", "已按配置静音游戏音频会话"));
                        }
                    }
                    last_mute_sync = Some(std::time::Instant::now());
                }
                // 上一次推给 GUI 的感知摘要（变化才发，见下面的注释）。
                let mut last_screen_key: Option<String> = None;
                loop {
                    // 优先处理命令
                    loop {
                        match rx_cmd.try_recv() {
                            Ok(msg) => {
                                if !handle(
                                    &mut engine,
                                    &msg,
                                    &tx_evt,
                                    handoff_target.as_deref(),
                                    &data_dir_for_cleanup,
                                    &abnormal_stop_slot,
                                ) {
                                    engine.stop().ok();
                                    alive.store(false, Ordering::SeqCst);
                                    should_exit = true;
                                    break;
                                }
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                engine.stop().ok();
                                alive.store(false, Ordering::SeqCst);
                                // **不能 return** —— 会跳过下面的 restore_all，
                                // 导致用户的物理手柄被永久禁用（要手动去设备管理器启用）。
                                // 跳出内层循环，让控制流走到线程尾部的清理。
                                should_exit = true;
                                break;
                            }
                        }
                    }

                    let mut terminal = None;
                    // 检测到游戏窗口已关闭时立刻停机并退出循环（交由尾部逻辑释放手柄/音频/停靠资源）
                    if !should_exit && io.real_capture && io.hwnd != 0 && !is_window_alive(io.hwnd) {
                        let reason = "检测到游戏窗口已关闭，已自动停止挂机";
                        let _ = tx_evt.send(Msg::ev_log("Warn", reason));
                        let frame = engine
                            .snapshot_frame_bgra()
                            .or_else(|| engine.preview_frame());
                        let active_mod = engine.session().module_id().unwrap_or(module_id.as_str());
                        let mod_name = bot_core::catalog::find(active_mod)
                            .map(|m| m.name)
                            .unwrap_or(active_mod);
                        let report = build_abnormal_report(
                            mod_name,
                            reason,
                            engine.last_observation(),
                            frame,
                            engine.stats().matches_done,
                            &data_dir_for_cleanup,
                        );
                        if let Ok(mut slot) = abnormal_stop_slot.lock() {
                            *slot = Some(report);
                        }
                        let _ = engine.stop();
                        terminal = Some(Msg::ev_exited(reason));
                        alive.store(false, Ordering::SeqCst);
                        should_exit = true;
                    }

                    // 推进引擎
                    if !should_exit {
                        match engine.step() {
                            LoopOutcome::Completed(reason) => {
                                let abnormal = engine.last_stop_abnormal();
                                if abnormal {
                                    let _ = tx_evt.send(Msg::ev_log("Warn", reason.clone()));
                                    let frame = engine
                                        .snapshot_frame_bgra()
                                        .or_else(|| engine.preview_frame());
                                    let active_mod =
                                        engine.session().module_id().unwrap_or(module_id.as_str());
                                    let mod_name = bot_core::catalog::find(active_mod)
                                        .map(|m| m.name)
                                        .unwrap_or(active_mod);
                                    let report = build_abnormal_report(
                                        mod_name,
                                        &reason,
                                        engine.last_observation(),
                                        frame,
                                        engine.stats().matches_done,
                                        &data_dir_for_cleanup,
                                    );
                                    if let Ok(mut slot) = abnormal_stop_slot.lock() {
                                        *slot = Some(report);
                                    }
                                    terminal = Some(Msg::ev_exited(reason));
                                } else {
                                    let _ = tx_evt.send(Msg::ev_log("Info", reason.clone()));
                                    let mut done = Msg::ev_exited(reason);
                                    done.Level = Some("Success".into());
                                    terminal = Some(done);
                                }
                                // 自然结束/异常停机同样直接走尾部确定性清理（先 drop WGC/手柄，再还原窗口），
                                // 避免在循环内 WGC 仍活跃时提前调用 parker.stop() 引发游戏闪退。
                                alive.store(false, Ordering::SeqCst);
                                should_exit = true;
                            }
                            LoopOutcome::Failed(reason) => {
                                let _ = tx_evt.send(Msg::ev_log("Error", reason.clone()));
                                let frame = engine
                                    .snapshot_frame_bgra()
                                    .or_else(|| engine.preview_frame());
                                let active_mod =
                                    engine.session().module_id().unwrap_or(module_id.as_str());
                                let mod_name = bot_core::catalog::find(active_mod)
                                    .map(|m| m.name)
                                    .unwrap_or(active_mod);
                                let report = build_abnormal_report(
                                    mod_name,
                                    &reason,
                                    engine.last_observation(),
                                    frame,
                                    engine.stats().matches_done,
                                    &data_dir_for_cleanup,
                                );
                                if let Ok(mut slot) = abnormal_stop_slot.lock() {
                                    *slot = Some(report);
                                }
                                terminal = Some(Msg::ev_exited(reason));
                                alive.store(false, Ordering::SeqCst);
                                should_exit = true;
                            }
                            LoopOutcome::Continue => {}
                        }
                    }

                    // 游戏静音周期重放（音频流可能在游戏首次发声或重启后新建）；退出轮次跳过
                    if !should_exit
                        && io.mute_game
                        && last_mute_sync.map_or(true, |t| t.elapsed().as_secs() >= 5)
                    {
                        last_mute_sync = Some(std::time::Instant::now());
                        if let Ok(n) = bot_sys::audio::apply_game_mute(true) {
                            if n > 0 {
                                game_muted = true;
                            }
                        }
                    }

                    // 统计上报。
                    let stats = engine.stats();
                    let active = engine.session().module_id().unwrap_or(&stats_module);
                    let handoff = active != stats_module;
                    let changed = handoff || stats.matches_done != last_pushed_matches
                        || stats.key_matches != last_pushed_key
                        || stats.players_maxed != last_pushed_maxed
                        || stats.skipped != last_pushed_skipped;
                    if terminal.is_some() || changed || last_stats_push.map_or(true, |t| t.elapsed().as_secs() >= 5) {
                        last_pushed_matches = stats.matches_done;
                        last_pushed_key = stats.key_matches;
                        last_pushed_maxed = stats.players_maxed;
                        last_pushed_skipped = stats.skipped;
                        last_stats_push = Some(std::time::Instant::now());
                        let mut msg = Msg::ev_stats(
                            stats.matches_done as i32,
                            stats.key_matches as i32,
                        );
                        if handoff {
                            // 总计继续累加，预计结束场次也要包含前一模块的基线。
                            let cap = io.module_config.match_limits(active).matches;
                            msg.TargetMatches = Some(if cap == 0 { 0 } else {
                                stats.matches_done.saturating_sub(engine.session().module_matches_done())
                                    .saturating_add(cap)
                            });
                            stats_module = active.to_owned();
                            msg.Mode = Some(stats_module.clone());
                        }
                        msg.PlayersMaxed = Some(stats.players_maxed as i32);
                        msg.Skipped = Some(stats.skipped as i32);
                        msg.Perf = Some(format!("用时 {}s", stats.elapsed_seconds));
                        let _ = tx_evt.send(msg);
                    }

                    // 结算必须先收到最终场次。只有正常完成的事件才能推进任务队列。
                    if let Some(msg) = terminal {
                        let _ = tx_evt.send(msg);
                    }

                    // 感知摘要上报（对应 C# `WorkerProgram.cs:172-175`
                    // `EvScreen(s.Screen, s.Score, ...)`）。
                    //
                    // 为什么需要它：`bot-ipc` 里早就定义了 `ev::SCREEN = "screen"`，
                    // GUI 也在 `main.rs:1032` 消费 `msg.Screen` 并显示成右栏的
                    // 「当前画面」，但 Rust 全仓**从没有任何地方发过这条事件** ——
                    // 界面上那一行在真实挂机里永远是「—」。
                    //
                    // 节奏：观察结果每变一次发一条（界面切换 + OCR 词数变化），
                    // 不变就不发 —— `OcrIntervalMs=900` 时每 0.9 秒一条会把管道刷满。
                    if let Some(obs) = engine.last_observation() {
                        let summary = engine.screen_summary();
                        let key = format!("{summary}|{}", obs.evidence);
                        if last_screen_key.as_deref() != Some(key.as_str()) {
                            last_screen_key = Some(key);
                            let _ = tx_evt.send(Msg::ev_screen(
                                summary,
                                obs.score.max(0.0),
                                obs.evidence.clone(),
                            ));
                        }
                    }

                    // GDI 兜底 + 停靠 = 黑帧：放弃隐藏、优先保挂机。
                    //
                    // 正式版原文（`BotEngine.cs:487-497`）：「GDI 兜底捕获在停靠状态下
                    // 取到黑帧（PrintWindow 取不到屏外 D3D 内容）→ 停靠看门狗与还原会
                    // 互相打架 —— 整体停掉停靠（还原窗口 + 停看门狗），放弃隐藏，
                    // 优先保证挂机可用。重启电脑修复显卡驱动后，WGC 捕获 + 后台停靠
                    // 即可兼得。」
                    //
                    // 为什么必须在这里判：PrintWindow 抓的是窗口自己的绘制表面，
                    // 窗口被挪到屏幕外时 D3D 交换链不再向它合成任何东西 —— 抓到的
                    // 全是黑。WGC 走 DWM 表面所以不受影响，这也正是后台停靠
                    // 只对 WGC/DXGI 成立的原因。
                    if park_active
                        && !park_black_disabled
                        && engine.capture_backend_is_gdi()
                        && engine.last_frame_blind()
                    {
                        park_black_disabled = true;
                        park_active = false;
                        park_attempted = true;
                        if let Some(p) = parker.as_mut() {
                            p.stop();
                        }
                        let _ = tx_evt.send(Msg::ev_log(
                            "Warn",
                            "GDI 兜底捕获在停靠状态下取到黑帧（PrintWindow 取不到屏外 D3D 内容）"
                                .to_string(),
                        ));
                        let _ = tx_evt.send(Msg::ev_log(
                            "Warn",
                            "已自动还原窗口位置并停用本次运行的停靠：放弃隐藏，优先保证挂机可用。重启电脑修复显卡驱动后，WGC 捕获 + 后台停靠即可兼得"
                                .to_string(),
                        ));
                    }

                    // 停靠节拍：会话在跑就把窗口移出屏幕，一停/一暂停立刻还原。
                    //
                    // **只有 Running 算活跃**：暂停是用户要「看一眼/插一手」的信号，
                    // 窗口还在屏幕外的话他连游戏画面都看不到，只能靠左栏的
                    // 「窗口防卡死」把窗口拽回来 —— 而那是停靠前的旧行为里
                    // 会被看门狗 2.5 秒后再挪走的死循环（2026-12-02 用户实机反馈）。
                    //
                    // 一次会话只尝试停靠一次（`start` 失败会打一条原因日志，
                    // 每 100ms 重试只会把日志刷满）；离开 Running 就清掉尝试标记，
                    // 恢复挂机时才有机会重新停靠。
                    // 同步游戏重启后可能变更的新窗口句柄，避免重启后窗口弹回桌面且存活检查误判旧窗口。
                    let live_hwnd = engine.active_hwnd();
                    let cur_hwnd = if live_hwnd != 0 { live_hwnd } else { io.hwnd };
                    let session_live =
                        matches!(engine.session().phase(), bot_engine::SessionPhase::Running);
                    // 正在退出线程时跳过循环内的 parker.stop()，留到循环外 `drop(engine)`
                    // （先关闭 WGC 捕获与虚拟手柄）之后再还原窗口，避免并发触发 DXGI/DWM 异常。
                    if !should_exit {
                        if let Some(p) = parker.as_mut() {
                            if session_live {
                                if park_active && parked_hwnd != 0 && cur_hwnd != parked_hwnd {
                                    p.stop();
                                    park_active = false;
                                    park_attempted = false;
                                }
                                if !park_active && !park_attempted && !park_black_disabled && cur_hwnd != 0 {
                                    park_attempted = true;
                                    if p.start(cur_hwnd, io.park_watchdog_ms) {
                                        park_active = true;
                                        parked_hwnd = cur_hwnd;
                                    }
                                }
                            } else {
                                if park_active {
                                    // 暂停态把窗口还原回可见，方便用户看一眼/手动接管。
                                    p.stop();
                                    park_active = false;
                                    parked_hwnd = 0;
                                }
                                park_attempted = false;
                            }
                        }
                    }

                    // Item 7：实时预览已全面改走 DWM 缩略图（见 main.rs 的 tick_dwm_preview），
                    // 这里不再每 100ms 无消费地调用 engine.preview_frame()。
                    // RealIo::preview_frame 内部会 take() 移走 last_frame，而静帧对比/菜单 OCR
                    // 复用窗口依赖上一帧；无消费取帧会让静帧判定恒假、把 5 秒复用退回 2.5 秒。
                    // 异常停止取证仍走下方各自的 snapshot_frame_bgra().or_else(|| preview_frame())，
                    // frame_slot / take_frame() 保留以兼容 main.rs 的排空调用。

                    if should_exit {
                        break;
                    }

                    thread::sleep(Duration::from_millis(100));

                    heartbeat.store(
                        hb_start.elapsed().as_millis() as u64,
                        Ordering::SeqCst,
                    );
                }

                // 确定性安全收尾顺序（防流程终止瞬间引发游戏闪退）：
                // 1) 先显式 drop `engine`：彻底关闭 WGC 捕获会话/帧池并释放虚拟手柄（ProxyPad / VigemPad）；
                // 2) 短暂缓冲 80ms，让 DWM 完成捕获表面解绑、XInput/ViGEm 驱动完成状态收敛；
                // 3) 再停靠还原游戏窗口透明穿透属性（绝不与活跃 WGC 并发改 HWND 样式）；
                // 4) 再恢复物理手柄（绝不与 ViGEm 拔出并发制造 PnP 风暴）；
                // 5) 最后恢复游戏音频会话静音。
                engine.save_history();
                if engine.last_stop_abnormal() {
                    let _ = engine.export_incident(&data_dir_for_cleanup.join("incidents"), None);
                }
                drop(engine);
                thread::sleep(Duration::from_millis(80));

                if let Some(mut p) = parker.take() {
                    p.stop();
                }

                match bot_padctl::restore_all_unless_other_session(&data_dir_for_cleanup) {
                    Some((n, msg)) => {
                        if n > 0 {
                            let _ = tx_evt.send(Msg::ev_log("Info", format!("退出清理：{msg}")));
                        }
                    }
                    None => {
                        let _ = tx_evt.send(Msg::ev_log(
                            "Info",
                            "退出清理：新挂机会话已接管手柄，跳过恢复",
                        ));
                    }
                }

                // 退出会话时若曾静音游戏，自动恢复游戏音频会话音量
                if game_muted || io.mute_game {
                    let _ = bot_sys::audio::apply_game_mute(false);
                }
            });

        match spawn_result {
            Ok(handle) => {
                self.tx_cmd = Some(tx_cmd);
                self.worker = Some(handle);
                self.alive = alive_for_host;
                self.done = done;
                self.session_id = self.session_id.wrapping_add(1);
                self.state = HostState::Connected;
                self.log.push("引擎已就绪（进程内）".into());
                let _ = self.tx_evt.send(Msg::ev_pid(std::process::id() as i32));

                // 看门狗只盯本轮独立的 alive / done / heartbeat，只报不杀。
                // 引擎退出时 ExitSignal 会置 done=true 并 notify_all，
                // 等待中的看门狗立即醒来退出，不会在快速重启后残留并误盯新会话。
                let hb = heartbeat.clone();
                let tx_hb = self.tx_evt.clone();
                let session_id = self.session_id;
                thread::Builder::new()
                    .name(format!("engine-watchdog-{session_id}"))
                    .spawn(move || {
                        run_watchdog(
                            hb,
                            alive_for_watchdog,
                            done_for_watchdog,
                            tx_hb,
                            WatchdogTimings::default(),
                        );
                    })
                    .ok();

                true
            }
            Err(e) => {
                let msg = format!("启动引擎线程失败：{e}");
                self.state = HostState::Failed(msg.clone());
                self.log.push(msg);
                false
            }
        }
    }

    pub fn send(&self, msg: Msg) -> bool {
        match &self.tx_cmd {
            Some(tx) => tx.send(msg).is_ok(),
            None => false,
        }
    }

    pub fn try_recv(&mut self) -> Option<Msg> {
        match self.rx_evt.try_recv() {
            Ok(msg) => {
                if msg.is_ev(ev::STATS) {
                    self.last_stats.matches_done = msg.Matches.unwrap_or(0).max(0) as u64;
                    self.last_stats.key_matches = msg.KeyMatches.unwrap_or(0).max(0) as u64;
                }
                if msg.is_ev(ev::EXITED) {
                    self.state = HostState::Idle;
                }
                Some(msg)
            }
            Err(_) => None,
        }
    }

    pub fn shutdown(&mut self) {
        // 丢 tx_cmd 会让引擎线程的 rx_cmd 断开，主循环随即收尾退出
        self.tx_cmd = None;
        self.state = HostState::Idle;
    }

    /// 通知引擎线程退出并**同步等待**其完成安全收尾（先关 WGC/虚拟手柄 → 80ms 缓冲 →
    /// 还原停靠窗口 → 恢复物理手柄 → 解除游戏静音）。
    ///
    /// 返回 `true` 表示引擎线程已在 `timeout` 内完整退出（或本就没有运行中的线程）；
    /// 返回 `false` 表示超时（例如卡在阻塞调用），调用方可继续走兜底清理。
    pub fn shutdown_and_wait(&mut self, timeout: Duration) -> bool {
        self.tx_cmd = None;
        self.state = HostState::Idle;

        let Some(handle) = self.worker.take() else {
            return true;
        };

        let (lock, cvar) = &*self.done;
        let deadline = Instant::now() + timeout;
        let mut finished = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        while !*finished {
            let now = Instant::now();
            if now >= deadline {
                // 超时则放回句柄不再永久阻塞 UI 退出
                drop(finished);
                self.worker = Some(handle);
                return false;
            }
            let wait = deadline.saturating_duration_since(now);
            let (guard, res) = match cvar.wait_timeout(finished, wait) {
                Ok(v) => v,
                Err(poisoned) => poisoned.into_inner(),
            };
            finished = guard;
            if res.timed_out() && !*finished {
                drop(finished);
                self.worker = Some(handle);
                return false;
            }
        }
        drop(finished);
        let _ = handle.join();
        true
    }

    /// 取最新一帧预览（取走即清空，下一帧由引擎线程重新填）。
    pub fn take_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        self.frame_slot.lock().ok().and_then(|mut slot| slot.take())
    }

    /// 取走非正常结束时采集的现场快照与简易判断报告（取走即清空）。
    pub fn take_abnormal_stop(&mut self) -> Option<crate::abnormal_stop::AbnormalStopReport> {
        self.abnormal_stop_slot
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }
}

impl Default for LocalEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        // 尽量等引擎线程把 WGC/虚拟手柄/窗口停靠安全收尾，避免主进程退出瞬间撕裂清理链路。
        let _ = self.shutdown_and_wait(Duration::from_millis(1500));
    }
}

/// 启动选项。
pub struct StartOptions {
    module_config: AppConfig,
    pub real_capture: bool,
    pub capture_backend: String,
    pub hwnd: isize,
    pub ocr_interval_ms: u64,
    pub page_timeout_s: u64,
    /// 「加载中」页的超时（秒）。国服点「下一步」后纯黑 + spinner 要等 45 秒，
    /// 用普通页面阈值会被误杀。来自 `Timing.LoadingTimeoutS`（默认 300）。
    pub loading_timeout_s: u64,
    pub match_timeout_min: u64,
    pub tap_hold_ms: u32,
    pub limits: bot_core::config::MatchLimits,
    pub timing: bot_core::config::TimingConfig,
    /// 是否挂真实 OCR（需要 vision-svc + 模型目录）。
    pub attach_vision: bool,
    /// 模型目录（`v5/` 的父目录）。
    pub models_dir: Option<std::path::PathBuf>,
    /// OCR 检测阶段长边上限（0 = sidecar 默认 960）。
    pub det_limit: i32,
    /// OCR 模型档位（已统一收敛为 `"tiny"`，保留字段仅作调用兼容）。
    pub tier: String,
    /// 是否挂真实手柄（ViGEm 或进程内代理）。
    pub attach_pad: bool,
    /// 挂哪种真实手柄。`attach_pad == false` 时忽略。
    pub pad_kind: bot_core::config::PadBackendKind,
    /// 挂机期间是否静音游戏音频会话（`Audio.MuteGame`）。
    pub mute_game: bool,
    /// 进程内代理的目标掩码（`PAD_TARGET_GLOBAL` / `PAD_TARGET_CN`）。
    ///
    /// 代理侧 ini 已经按 `TargetProcess` 过滤过一次，这里再对一次是为了
    /// 「同时开着两个服」时不会把按键灌进另一个服的进程。
    pub pad_target_mask: u32,
    /// 数据目录（手柄恢复记录写在这里）。
    pub data_dir: std::path::PathBuf,
    /// 训练数据采集间隔（毫秒，0 = 关）。来自 `FrameDumpConfig.IntervalMs`。
    pub frame_dump_interval_ms: i32,
    /// 可疑帧收集的同类节流（秒，0 = 关）。来自 `LearningConfig.ThrottleSeconds`。
    pub suspicious_throttle_s: i32,
    /// 当前选中的模块 id（决定挂哪个状态机）。
    pub module_id: String,
    /// 是否开启「后台停靠」（挂机时把游戏窗口移出屏幕）。
    pub park: bool,
    /// 停靠看门狗巡检间隔（毫秒）。
    pub park_watchdog_ms: u64,
    /// 比赛内挂机节奏的下限（毫秒）。来自 `Timing.IdleTapMinMs`（默认 1000）。
    pub idle_tap_min_ms: u64,
    /// 比赛内挂机节奏的上限（毫秒）。来自 `Timing.IdleTapMaxMs`（默认 4000）。
    pub idle_tap_max_ms: u64,
    /// 比赛内挂机点 RT 而不是 A。国服必须为真（见 `EngineConfig::idle_use_trigger`）。
    pub idle_use_trigger: bool,
    /// 结算页连按 A 的目标次数。来自 `Timing.ResultAKeyCount`（默认 24）。
    pub result_a_key_count: u32,
    /// 「全部完成后接力」的国际服目标（`Weekly.AfterCompleteModule`）。
    pub after_complete_intl: String,
    /// 「全部完成后接力」的国服目标（`CnWeekly.AfterCompleteModule`）。
    pub after_complete_cn: String,
    /// 本次要传给引擎的接力目标 —— 由 `with_module` 按模块挑。
    ///
    /// 为什么不在 `from_config` 里直接定：接力是「当前模块刷完之后交给谁」，
    /// 只有知道跑哪个模块才有意义。`from_config` 那一刻还不知道用户点了哪个页签。
    pub handoff_target: Option<String>,
}

impl StartOptions {
    pub fn from_config(cfg: &AppConfig, real_capture: bool, hwnd: isize) -> Self {
        Self {
            module_config: cfg.clone(),
            real_capture,
            capture_backend: "wgc".into(),
            hwnd,
            ocr_interval_ms: cfg.Timing.OcrIntervalMs.max(0) as u64,
            page_timeout_s: cfg.Timing.PageTimeoutS.max(0) as u64,
            loading_timeout_s: cfg.Timing.LoadingTimeoutS.max(0) as u64,
            match_timeout_min: cfg.Timing.MatchTimeoutMin.max(0) as u64,
            tap_hold_ms: cfg.Timing.TapHoldMs.max(0) as u32,
            limits: cfg.match_limits(bot_core::catalog::ids::INTL_LEAGUE),
            timing: cfg.Timing.clone(),
            // 真实抓帧时挂 OCR；影子模式（`cfg.DryRun`）照常抓帧+识别，但拦截真实手柄输出。
            attach_vision: real_capture,
            models_dir: crate::vision_client::find_models_dir(),
            det_limit: if cfg.VisionSidecar.DetLimit > 0 {
                cfg.VisionSidecar.DetLimit
            } else {
                0
            },
            tier: "tiny".into(),
            attach_pad: real_capture && !cfg.DryRun,
            pad_kind: cfg.Pad.Backend,
            mute_game: cfg.Audio.MuteGame,
            // 默认两服都认：ini 的 `TargetProcess` 已经按 exe 名过滤过一次，
            // 这里不按当前页签再收窄，免得用户切了服却没重启导致发不出键。
            pad_target_mask: bot_input::proxy::TARGET_GLOBAL | bot_input::proxy::TARGET_CN,
            data_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| std::path::PathBuf::from(".")),
            // 采集开关关掉时传 0，`RealIo::set_telemetry` 会把它当「不启用」。
            frame_dump_interval_ms: if cfg.FrameDump.Enabled {
                cfg.FrameDump.IntervalMs.max(2000)
            } else {
                0
            },
            suspicious_throttle_s: if cfg.Learning.CollectSuspicious {
                cfg.Learning.ThrottleSeconds.max(1)
            } else {
                0
            },
            module_id: bot_core::catalog::ids::INTL_LEAGUE.to_string(),
            // 停靠要游戏窗口真的存在（hwnd=0 时移无可移），并且只在真实抓帧时才有意义。
            park: real_capture && hwnd != 0 && cfg.BackgroundParking.Enabled,
            park_watchdog_ms: if cfg.BackgroundParking.WatchdogIntervalMs > 0 {
                cfg.BackgroundParking.WatchdogIntervalMs as u64
            } else {
                2500
            },
            // 国服必须按 RT：A 在国服客户端里不推进任何东西（用户 2026-11-25 明确
            // 要求国服不用 A）。国际服保持 A —— RT 是冲刺键，按住会乱跑。
            // 具体取值在 `with_module` 里按模块所属服务器定（`from_config` 此刻
            // 还不知道要跑哪个模块）。
            idle_tap_min_ms: cfg.Timing.IdleTapMinMs.max(0) as u64,
            idle_tap_max_ms: cfg.Timing.IdleTapMaxMs.max(0) as u64,
            idle_use_trigger: false,
            result_a_key_count: cfg.Timing.ResultAKeyCount.max(0) as u32,
            after_complete_intl: cfg.Weekly.AfterCompleteModule.clone(),
            after_complete_cn: cfg.CnWeekly.AfterCompleteModule.clone(),
            handoff_target: None,
        }
    }

    /// 指定要跑的模块（决定挂哪个状态机、比赛内按键与对应的完成场次上限）。
    pub fn with_module(mut self, module_id: impl Into<String>) -> Self {
        self.module_id = module_id.into();
        self.limits = self.module_config.match_limits(&self.module_id);
        self.idle_use_trigger = false;
        self.handoff_target = self.handoff_target_for(&self.module_id);
        self
    }

    /// 队列只调度独立任务，不继承周活动接力，也不改写本机设置。
    pub fn for_queue(mut self) -> Self {
        self.module_config.Weekly.AfterCompleteModule.clear();
        self.module_config.CnWeekly.AfterCompleteModule.clear();
        self.after_complete_intl.clear();
        self.after_complete_cn.clear();
        self.handoff_target = None;
        if self.limits.matches == 0 && self.limits.key_matches == 0
            && crate::checkpoint::is_safe_module(&self.module_id)
        {
            self.limits.matches = 1;
        }
        self
    }

    /// 断点续挂基线：把「已恢复的完成场次」从本次上限里扣掉。
    ///
    /// 只改上限，**不恢复任何导航状态、不重放任何按键队列** —— 引擎照常从
    /// 「识别当前画面」开始。`cap == 0`（无限）保持 0。
    /// 任一目标已完成就拒绝续挂，不能把剩余 0 场解释为无限。
    pub fn apply_resume_baseline(&mut self, matches: u64, key_matches: u64) -> bool {
        let cap = self.limits;
        if (cap.matches > 0 && matches >= cap.matches)
            || (cap.key_matches > 0 && key_matches >= cap.key_matches)
        {
            return false;
        }
        self.limits.matches = crate::checkpoint::remaining(cap.matches, matches);
        self.limits.key_matches = crate::checkpoint::remaining(cap.key_matches, key_matches);
        true
    }

    /// 按模块挑接力目标（只对周活动有意义，其它模块返回 `None`）。
    ///
    /// 正式版的「完成后接力」只配在周活动里（`Weekly.AfterCompleteModule` /
    /// `CnWeekly.AfterCompleteModule`）—— 活动刷完接着挂联赛是用户的固定用法。
    /// 目标必须通过 `catalog::handoff_candidates` 校验（同服 + 可接力 + 非自身），
    /// 配了跨服或错 id 时**不要**带着它启动：`Session::start` 会直接报错，
    /// 用户看到的是「启动失败」，而真正的原因只是设置页里填错了。
    fn handoff_target_for(&self, module_id: &str) -> Option<String> {
        use bot_core::catalog::ids;
        let raw = match module_id {
            ids::INTL_WEEKLY => self.after_complete_intl.trim(),
            ids::CN_WEEKLY => self.after_complete_cn.trim(),
            _ => "",
        };
        if raw.is_empty() {
            return None;
        }
        let ok = bot_core::catalog::handoff_candidates(module_id)
            .iter()
            .any(|m| m.id == raw);
        if ok {
            Some(raw.to_string())
        } else {
            None
        }
    }
}

/// 看门狗巡检节奏（生产用默认值，单测可注入短时长加速）。
#[derive(Debug, Clone, Copy)]
struct WatchdogTimings {
    /// 等待本轮 `done` 的超时，即心跳巡检间隔。
    poll: Duration,
    /// 运行中心跳停滞告警阈值。
    stalled: Duration,
    /// 首轮心跳前的启动宽限（模型加载 / 抓帧初始化较慢）。
    startup_grace: Duration,
}

impl Default for WatchdogTimings {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            stalled: Duration::from_secs(20),
            startup_grace: Duration::from_secs(30),
        }
    }
}

/// 引擎看门狗核心：等待本轮 `done` 信号（超时则巡检心跳），只发日志告警。
///
/// - `done` 为真或 `alive` 为假时立刻退出，不残留到下一轮会话；
/// - 首次心跳仍为 `0` 且超过 `startup_grace` 时报告启动停滞，
///   运行中心跳停滞超过 `stalled` 时报告主循环卡住，心跳恢复时打恢复日志；
/// - 不杀线程、不伪造 `ev_exited` —— 保留「卡在哪一步」的现场。
fn run_watchdog(
    hb: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    tx_hb: Sender<Msg>,
    timings: WatchdogTimings,
) {
    let mut warned = false;
    let mut last_hb = (0u64, Instant::now());
    let (lock, cvar) = &*done;
    loop {
        let finished = lock.lock().unwrap_or_else(|p| p.into_inner());
        let (guard, _) = cvar
            .wait_timeout(finished, timings.poll)
            .unwrap_or_else(|p| p.into_inner());
        let is_done = *guard;
        drop(guard);
        if is_done || !alive.load(Ordering::SeqCst) {
            break;
        }

        let now = hb.load(Ordering::SeqCst);
        if now != last_hb.0 {
            last_hb = (now, Instant::now());
            if warned {
                let _ = tx_hb.send(Msg::ev_log("Info", "引擎主循环已恢复"));
                warned = false;
            }
            continue;
        }

        let idle = last_hb.1.elapsed();
        let startup_stalled = now == 0 && idle >= timings.startup_grace;
        let runtime_stalled = now > 0 && idle >= timings.stalled;
        if !warned && (startup_stalled || runtime_stalled) {
            warned = true;
            let text = if startup_stalled {
                format!(
                    "引擎启动已超过 {} 秒仍未完成首轮循环（可能卡在初始化、抓帧或视觉服务）",
                    idle.as_secs()
                )
            } else {
                format!(
                    "引擎主循环已 {} 秒没有推进（可能卡在抓帧或视觉服务）",
                    idle.as_secs()
                )
            };
            // `Trace` 无对外写接口（仅 snapshot/status 为 pub，写入方法均为 pub(crate)），
            // 且不可跨 crate 触碰其内部锁；诊断通过 tx_hb -> ev_log 落盘，避免阻塞主锁。
            let _ = tx_hb.send(Msg::ev_log("Warn", text));
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use bot_core::catalog::ids;

    #[test]
    fn all_catalog_entries_get_only_their_own_limits() {
        use bot_engine::ModuleBrain;
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterMatches = 1;
        cfg.MyLeague.StopAfterKeyMatches = 2;
        cfg.CnMyLeague.StopAfterMatches = 3;
        cfg.CnMyLeague.StopAfterKeyMatches = 4;
        cfg.Weekly.StopAfterMatches = 5;
        cfg.CnWeekly.StopAfterMatches = 6;
        cfg.AiLadder.StopAfterMatches = 7;
        for module in bot_core::catalog::all() {
            let expected = match module.id {
                ids::INTL_LEAGUE => (1, 2),
                ids::CN_MY_LEAGUE => (3, 4),
                ids::INTL_WEEKLY => (5, 0),
                ids::CN_WEEKLY => (6, 0),
                ids::INTL_LADDER => (7, 0),
                _ => (0, 0),
            };
            let opts = StartOptions::from_config(&cfg, false, 0).with_module(module.id);
            assert_eq!((opts.limits.matches, opts.limits.key_matches), expected, "{}", module.id);
            if let Some(scene) = bot_modules::create(module.id) {
                let brain = crate::brain_adapter::BrainAdapter::new(scene, cfg.clone());
                assert_eq!(brain.match_limits(), opts.limits, "{}", module.id);
            }
            if module.id == ids::CN_DAILY {
                assert_eq!(opts.for_queue().limits.matches, 1);
            }
        }
    }

    #[test]
    fn key_only_queue_and_resume_share_the_remaining_limit() {
        use bot_engine::ModuleBrain;
        let mut cfg = AppConfig::default();
        cfg.CnMyLeague.StopAfterMatches = 0;
        cfg.CnMyLeague.StopAfterKeyMatches = 3;
        let options = || StartOptions::from_config(&cfg, false, 0).with_module(ids::CN_MY_LEAGUE);
        let queued = options().for_queue();
        assert_eq!((queued.limits.matches, queued.limits.key_matches), (0, 3));
        let mut resumed = options();
        assert!(resumed.apply_resume_baseline(8, 2));
        assert_eq!((resumed.limits.matches, resumed.limits.key_matches), (0, 1));
        let mut brain = crate::brain_adapter::BrainAdapter::with_limits(
            bot_modules::create(ids::CN_MY_LEAGUE).unwrap(), &cfg, resumed.limits,
        );
        brain.reset();
        assert_eq!(brain.match_limits(), resumed.limits);
        assert!(!options().apply_resume_baseline(9, 3));
        assert!(!options().apply_resume_baseline(9, 4));
        assert_eq!(cfg.CnMyLeague.StopAfterKeyMatches, 3);
    }

    #[test]
    fn plan_excludes_nested_handoff_and_preserves_user_settings() {
        let mut cfg = AppConfig::default();
        cfg.CnWeekly.AfterCompleteModule = ids::CN_MY_LEAGUE.to_owned();
        cfg.CnWeekly.StopAfterMatches = 0;
        let opts = StartOptions::from_config(&cfg, false, 0)
            .with_module(ids::CN_WEEKLY).for_queue();
        assert!(opts.module_config.CnWeekly.AfterCompleteModule.is_empty());
        assert!(opts.handoff_target.is_none());
        assert_eq!(opts.limits.matches, 0);
        assert_eq!(cfg.CnWeekly.AfterCompleteModule, ids::CN_MY_LEAGUE);
    }

    #[test]
    fn only_unlimited_match_tasks_get_a_default_cap() {
        let mut cfg = AppConfig::default();
        cfg.MyLeague.StopAfterKeyMatches = 0;
        for (limit, expected) in [(0, 1), (3, 3)] {
            cfg.MyLeague.StopAfterMatches = limit;
            let opts = StartOptions::from_config(&cfg, false, 0)
                .with_module(ids::INTL_LEAGUE);
            assert_eq!(opts.limits.matches, limit as u64);
            assert_eq!(opts.for_queue().limits.matches, expected);
        }
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::*;

    /// 一轮会话的独立信号集合 + 日志接收端。
    struct SessionSignals {
        hb: Arc<AtomicU64>,
        alive: Arc<AtomicBool>,
        done: Arc<(Mutex<bool>, Condvar)>,
        tx: Sender<Msg>,
        rx: Receiver<Msg>,
    }

    impl SessionSignals {
        fn new() -> Self {
            let (tx, rx) = channel();
            Self {
                hb: Arc::new(AtomicU64::new(0)),
                alive: Arc::new(AtomicBool::new(true)),
                done: Arc::new((Mutex::new(false), Condvar::new())),
                tx,
                rx,
            }
        }

        /// 模拟 ExitSignal::drop：置 false + 置 done + notify_all。
        fn stop(&self) {
            self.alive.store(false, Ordering::SeqCst);
            let (lock, cvar) = &*self.done;
            if let Ok(mut finished) = lock.lock() {
                *finished = true;
            }
            cvar.notify_all();
        }

        fn logs(&self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(msg) = self.rx.try_recv() {
                if msg.is_ev(ev::LOG) {
                    out.push(msg.Text.unwrap_or_default());
                } else {
                    panic!("看门狗不应发送非日志事件：{:?}", msg.Ev);
                }
            }
            out
        }

        fn spawn_watchdog(&self, timings: WatchdogTimings) -> (thread::JoinHandle<()>, Receiver<()>) {
            let (hb, alive, done, tx) = (
                self.hb.clone(),
                self.alive.clone(),
                self.done.clone(),
                self.tx.clone(),
            );
            let (finished_tx, finished_rx) = channel();
            let handle = thread::spawn(move || {
                run_watchdog(hb, alive, done, tx, timings);
                let _ = finished_tx.send(());
            });
            (handle, finished_rx)
        }
    }

    fn fast_timings() -> WatchdogTimings {
        WatchdogTimings {
            poll: Duration::from_millis(15),
            stalled: Duration::from_millis(50),
            startup_grace: Duration::from_millis(60),
        }
    }

    #[test]
    fn done_signal_wakes_watchdog_immediately() {
        let s = SessionSignals::new();
        let (handle, finished) = s.spawn_watchdog(WatchdogTimings {
            poll: Duration::from_secs(5),
            ..Default::default()
        });
        thread::sleep(Duration::from_millis(40));
        let started = Instant::now();
        s.stop();
        finished
            .recv_timeout(Duration::from_secs(2))
            .expect("done 信号应立刻唤醒看门狗，不应等满 5 秒");
        handle.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "看门狗退出耗时 {:?}，应远小于 5 秒",
            started.elapsed()
        );
        assert!(s.logs().is_empty());
    }

    #[test]
    fn startup_stall_warns_once_when_heartbeat_never_leaves_zero() {
        let s = SessionSignals::new();
        let (handle, finished) = s.spawn_watchdog(fast_timings());
        thread::sleep(Duration::from_millis(220));
        s.stop();
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
        handle.join().unwrap();
        let logs = s.logs();
        assert_eq!(logs.len(), 1, "启动停滞只应告警一次：{logs:?}");
        assert!(
            logs[0].contains("引擎启动已超过") && logs[0].contains("首轮循环"),
            "启动停滞告警文案不符：{logs:?}"
        );
    }

    #[test]
    fn runtime_stall_warns_then_recovers() {
        let s = SessionSignals::new();
        s.hb.store(100, Ordering::SeqCst);
        let (handle, finished) = s.spawn_watchdog(fast_timings());
        thread::sleep(Duration::from_millis(140));
        let before = s.logs();
        assert_eq!(before.len(), 1, "运行停滞应告警一次：{before:?}");
        assert!(
            before[0].contains("引擎主循环已") && before[0].contains("没有推进"),
            "运行停滞告警文案不符：{before:?}"
        );
        s.hb.store(200, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(60));
        s.stop();
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
        handle.join().unwrap();
        let mut logs = before;
        logs.extend(s.logs());
        assert_eq!(logs.len(), 2, "心跳推进应打一条恢复日志：{logs:?}");
        assert_eq!(logs[1], "引擎主循环已恢复");
    }

    #[test]
    fn two_rapid_sessions_keep_isolated_signals() {
        let first = SessionSignals::new();
        let second = SessionSignals::new();
        let (h1, done1) = first.spawn_watchdog(WatchdogTimings {
            poll: Duration::from_secs(5),
            ..Default::default()
        });
        thread::sleep(Duration::from_millis(30));
        // 上一轮尚未退出，第二轮立刻启动；两套 Arc 互不重叠。
        let (h2, done2) = second.spawn_watchdog(fast_timings());
        thread::sleep(Duration::from_millis(30));
        let started = Instant::now();
        first.stop();
        done1
            .recv_timeout(Duration::from_secs(2))
            .expect("第一轮看门狗应随本轮 done 立即退出");
        h1.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));

        // 第一轮的 alive=false 不能再影响第二轮。
        thread::sleep(Duration::from_millis(200));
        assert!(second.alive.load(Ordering::SeqCst));
        assert!(!h2.is_finished(), "第二轮看门狗不应被第一轮信号带走");
        second.stop();
        done2.recv_timeout(Duration::from_secs(2)).unwrap();
        h2.join().unwrap();
        let logs1 = first.logs();
        let logs2 = second.logs();
        assert!(logs1.is_empty(), "第一轮日志不应被第二轮污染：{logs1:?}");
        assert_eq!(logs2.len(), 1, "第二轮仍应独立报出启动停滞：{logs2:?}");
        assert!(logs2[0].contains("引擎启动已超过"), "{logs2:?}");
    }
}

/// 组装非正常结束报告，并在有有效帧时落盘保存 PNG。
fn build_abnormal_report(
    module_name: &str,
    reason: &str,
    obs: Option<&bot_engine::Observation>,
    frame: Option<(Vec<u8>, u32, u32)>,
    matches_done: u64,
    data_dir: &std::path::Path,
) -> crate::abnormal_stop::AbnormalStopReport {
    let saved_png = frame.as_ref().and_then(|(bgra, w, h)| {
        crate::abnormal_stop::save_abnormal_frame_png(data_dir, bgra, *w, *h).ok()
    });
    let diagnosis = crate::abnormal_stop::diagnose(reason, obs, frame.is_some());
    let (screen_label, evidence, ocr_words, blind) = match obs {
        Some(o) => (
            o.screen.label().to_string(),
            o.evidence.clone(),
            o.words,
            o.blind,
        ),
        None => ("未采集到画面".to_string(), String::new(), 0, false),
    };
    crate::abnormal_stop::AbnormalStopReport {
        timestamp: crate::abnormal_stop::local_clock_hms(),
        module_name: module_name.to_string(),
        reason: reason.to_string(),
        screen_label,
        evidence,
        ocr_words,
        blind,
        matches_done,
        diagnosis,
        frame,
        saved_png,
    }
}

/// 命令分发。返回 false 表示要停会话。
fn handle(
    engine: &mut Engine<Box<dyn EngineIo>>,
    msg: &Msg,
    tx: &Sender<Msg>,
    handoff_target: Option<&str>,
    data_dir: &std::path::Path,
    abnormal_stop_slot: &Arc<Mutex<Option<crate::abnormal_stop::AbnormalStopReport>>>,
) -> bool {
    let Some(cmd) = msg.Cmd.as_deref() else {
        return true;
    };
    match cmd {
        "ping" => {
            let _ = tx.send(Msg::ev_pong());
        }
        "start" => {
            let mode = msg.Mode.clone().unwrap_or_else(|| "intl".into());
            match engine.start(&mode, handoff_target) {
                Ok(()) => {
                    // 会话标记：告诉「退出兜底的恢复手柄」这里已经有会话在跑。
                    //
                    // 正式版是 `PhysicalPadControl.WriteSessionMarker()`（写 Worker PID），
                    // sync 任务凭它跳过 pad-restore。Rust 版没有独立 sync 进程，
                    // 但**新实例 B 启动、旧实例 A 还在收尾**这条时序是一样的：
                    // A 的退出兜底看到标记里是 B 的 pid，就不该把 B 刚禁用的手柄恢复回来。
                    bot_padctl::write_session_marker(data_dir);
                    // 不再重复打「会话启动：{mode}」：引擎 `start` 里那条
                    // （`会话启动：{模块} · {抓帧} · {手柄}`）信息更全，两条挨着
                    // 输出只会让右栏一行变两行、一行塞不下被截断。
                    if let Some(target) = handoff_target {
                        let name = bot_core::catalog::find(target)
                            .map(|m| m.name)
                            .unwrap_or(target);
                        let _ = tx.send(Msg::ev_log(
                            "Info",
                            format!("本次会话已配置接力：本模块刷完后交给「{name}」继续挂机"),
                        ));
                    }
                }
                Err(e) => {
                    // 启动失败：把刚写的标记撤掉，否则这一进程退出时
                    // `restore_all_unless_other_session` 会看到自己的标记、
                    // 判成「有会话在跑」而不敢恢复。
                    bot_padctl::remove_session_marker(data_dir);
                    let reason = format!("启动失败：{e}");
                    let mod_name = bot_core::catalog::find(&mode)
                        .map(|m| m.name)
                        .unwrap_or(mode.as_str());
                    let frame = engine.snapshot_frame_bgra();
                    let report = build_abnormal_report(
                        mod_name,
                        &reason,
                        engine.last_observation(),
                        frame,
                        0,
                        data_dir,
                    );
                    if let Ok(mut slot) = abnormal_stop_slot.lock() {
                        *slot = Some(report);
                    }
                    let _ = tx.send(Msg::ev_log("Error", reason.clone()));
                    let _ = tx.send(Msg::ev_exited(reason));
                }
            }
        }
        "stop" => {
            engine.stop().ok();
            let _ = tx.send(Msg::ev_stopped());
            // 停止后立刻撤标记并通知外层退出循环、drop(engine) 释放 ProxyPad / VigemPad，
            // 即使调用方仅发送 cmd_stop 未紧跟 shutdown() 也不会遗留接管状态。
            bot_padctl::remove_session_marker(data_dir);
            return false;
        }
        "pause" => {
            engine.pause().ok();
            let _ = tx.send(Msg::ev_log("Info", "已暂停"));
        }
        "resume" => {
            engine.resume().ok();
            let _ = tx.send(Msg::ev_log("Info", "已继续"));
        }
        "step" => {
            // 单步：暂停态强行走一拍（观察 + 决策），随后继续暂停。
            // 用 step_once 而不是 step —— 后者在暂停态直接早退，等于什么都没做。
            match engine.step_once() {
                bot_engine::LoopOutcome::Continue => {
                    let _ = tx.send(Msg::ev_log("Info", "单步：已执行一拍"));
                }
                other => {
                    let _ = tx.send(Msg::ev_log("Info", format!("单步：{other:?}")));
                }
            }
        }
        _ => {
            let _ = tx.send(Msg::ev_log("Warn", format!("未知命令：{cmd}")));
        }
    }
    true
}

/// 让 UI 能拿到最近统计。
impl LocalEngine {
    pub fn last_stats(&self) -> &EngineStats {
        &self.last_stats
    }
}

#[allow(dead_code)]
fn _unused(_: Instant) {}
