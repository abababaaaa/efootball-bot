//! `--smoke` 真实装配冒烟测试：用**真实 IO** 启动引擎，跑几帧，看是否装配成功。
//!
//! ## 与前面四个工具的分工
//!
//! | 工具 | IO | 验证什么 |
//! |---|---|---|
//! | `--selftest` | 脚本帧 | 状态机逻辑 |
//! | `--replay` | 静态截图 | OCR + 决策 |
//! | `--live` | 真抓帧（一次性） | 抓帧 + OCR 链路 |
//! | `--padtest` | 真 ViGEm | 按键送达 |
//! | **`--smoke`** | **真 RealIo 全装配** | **引擎能否带着真实 IO 跑起来** |
//!
//! 前面几个都是「单独测某个零件」。`--smoke` 测的是**装配**：
//! `RealIo::new` → 挂 OCR → 挂 ViGEm → 引擎循环 → 清理手柄。
//!
//! 这是最接近「用户点开始挂机」的验证——只是不依赖游戏窗口。

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use bot_core::config::AppConfig;
use bot_engine::{EngineIo, LoopOutcome, Observation, OcrSnapshot};

/// 冒烟结果。
pub struct SmokeReport {
    pub steps: Vec<(String, bool, String)>,
    pub frames: usize,
    pub elapsed_ms: u128,
    pub logs: Vec<String>,
    pub screens: Vec<String>,
    pub evidence: Vec<String>,
}

impl SmokeReport {
    pub fn all_ok(&self) -> bool {
        self.steps.iter().all(|(_, ok, _)| *ok)
    }
}

/// 包一层：把 RealIo 放进可观测的壳里，记录日志与帧数。
struct ObservedIo {
    inner: crate::real_io::RealIo,
    frames: usize,
    logs: Vec<String>,
    /// 每帧实际发出的动作（用来确认状态机真的在决策，不是空转）。
    actions: Vec<String>,
    /// 每帧 OCR 词数（确认 OCR 真的在工作）。
    ocr_word_counts: Vec<usize>,
    /// 每帧界面分类（排查「探测与 OCR 矛盾」）。
    screens: Vec<String>,
    /// 每帧证据摘要。
    evidence: Vec<String>,
}

impl EngineIo for ObservedIo {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        let r = self.inner.observe();
        if let Ok(o) = &r {
            self.frames += 1;
            self.screens.push(format!("{:?}", o.screen));
            self.evidence.push(o.evidence.clone());
        }
        r
    }
    fn tap(&mut self, action: bot_engine::decide::ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        self.actions.push(format!("{action:?}"));
        self.inner.tap(action, hold_ms)
    }
    fn log(&mut self, level: &str, text: &str) {
        self.logs.push(format!("[{level}] {text}"));
        self.inner.log(level, text);
    }
    fn report_stats(&mut self, stats: &bot_engine::EngineStats) {
        self.inner.report_stats(stats);
    }
    fn now_ms(&mut self) -> u64 {
        self.inner.now_ms()
    }
    fn preview_frame(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        self.inner.preview_frame()
    }
    fn ocr_result(&mut self) -> Option<OcrSnapshot> {
        let r = self.inner.ocr_result();
        if let Some(s) = &r {
            self.ocr_word_counts.push(s.words.len());
        }
        r
    }
}

/// 跑冒烟测试。
pub fn run(module_id: &str) -> SmokeReport {
    let mut steps: Vec<(String, bool, String)> = Vec::new();
    let started = Instant::now();

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let cfg = AppConfig::load(&exe_dir).0;

    // 1) 建 RealIo（会自动降级抓帧后端）
    let mut rio = match crate::real_io::RealIo::new(
        match cfg.CaptureMode {
            bot_core::config::CaptureMode::Dxgi => "dxgi",
            bot_core::config::CaptureMode::Wgc => "wgc",
        },
        0, // 整屏
        bot_input::HumanPacing::from_config(&cfg.Timing),
        cfg.Timing.OcrIntervalMs.max(0) as u64,
        crate::real_io::ProbeThresholds::default(),
    ) {
        Ok(r) => {
            steps.push((
                "创建 RealIo".into(),
                true,
                format!("抓帧后端={}", r.backend_name()),
            ));
            r
        }
        Err(e) => {
            steps.push(("创建 RealIo".into(), false, e));
            return SmokeReport {
                steps,
                frames: 0,
                elapsed_ms: started.elapsed().as_millis(),
                logs: Vec::new(),
                screens: Vec::new(),
                evidence: Vec::new(),
            };
        }
    };

    let (tx, _rx) = channel();
    rio.set_log_sink(Box::new(move |level: &str, text: &str| {
        let _ = tx.send(format!("[{level}] {text}"));
    }));
    // 采集开关也照配置接上：`--smoke` 要能验「开关打开后真的会写盘」，
    // 不然这个探针就只是跑一遍抓帧，验不到开发者页那两个开关。
    rio.set_data_dir(exe_dir.clone());
    rio.set_telemetry(
        if cfg.FrameDump.Enabled { cfg.FrameDump.IntervalMs.max(2000) } else { 0 },
        if cfg.Learning.CollectSuspicious { cfg.Learning.ThrottleSeconds.max(1) } else { 0 },
    );

    // 2) 挂 OCR
    let models = crate::vision_client::find_models_dir();
    let status = crate::vision_client::models_status(models.as_deref());
    match models {
        Some(m) => {
            let ok = rio.attach_vision(Some(&m), 0, 0);
            // 把视觉服务自己的日志也带出来，否则只知道「失败」不知道为什么
            let vlogs = rio.drain_vision_log();
            steps.push((
                "挂真实 OCR".into(),
                ok,
                if ok {
                    status
                } else {
                    format!("挂载失败（{status}）；日志：{}", vlogs.join(" | "))
                },
            ));
        }
        None => steps.push(("挂真实 OCR".into(), false, status)),
    }

    // 3) 挂 ViGEm
    let pad_ok = rio.attach_vigem(&exe_dir);
    steps.push((
        "挂 ViGEm 手柄".into(),
        pad_ok,
        format!("实际后端={}", rio.pad_name()),
    ));

    // 4) 跑引擎循环几帧
    let engine_cfg = bot_engine::EngineConfig {
        ocr_interval_ms: 200,
        ocr_interval_in_match_ms: 400,
        page_timeout_s: 60,
        loading_timeout_s: 120,
        match_timeout_min: 60,
        tap_hold_ms: 60,
        poll_ms: 100,
        stop_after_matches: 0,
        stop_after_key_matches: 0,
        capture: rio.backend_name().to_string(),
        pad_backend: rio.pad_name().to_string(),
        retap_after_ms: 1500,
        idle_tap_min_ms: 1000,
        idle_tap_max_ms: 4000,
        idle_use_trigger: false,
        result_a_key_count: 24,
        schedule: bot_engine::ScheduleOptions::default(),
    };

    let observed = ObservedIo {
        inner: rio,
        frames: 0,
        logs: Vec::new(),
        actions: Vec::new(),
        ocr_word_counts: Vec::new(),
        screens: Vec::new(),
        evidence: Vec::new(),
    };

    let mut engine = bot_engine::Engine::new(observed, engine_cfg);
    if let Err(e) = engine.start(module_id, None) {
        steps.push(("启动会话".into(), false, e));
        return SmokeReport {
            steps,
            frames: 0,
            elapsed_ms: started.elapsed().as_millis(),
            logs: Vec::new(),
            screens: Vec::new(),
            evidence: Vec::new(),
        };
    }
    steps.push(("启动会话".into(), true, format!("模块 {module_id}")));

    // 挂状态机
    if let Some(sc) = bot_modules::create(module_id) {
        let brain = crate::brain_adapter::BrainAdapter::new(sc, cfg);
        engine.set_brain(Box::new(brain));
        steps.push(("挂模块状态机".into(), true, module_id.to_string()));
    } else {
        steps.push(("挂模块状态机".into(), false, "无状态机".into()));
    }

    // 帧数可由 --frames N 指定（默认 20，长跑测试可调到几百）
    let rounds: usize = std::env::args()
        .skip_while(|a| a != "--frames")
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);

    // 跑 N 轮，每轮之间 sleep —— 引擎的节流按 now_ms() 判断，
    // 不 sleep 的话 12 轮可能在 10ms 内跑完，一帧都抓不到。
    let mut outcome = String::from("继续");
    for _ in 0..rounds {
        std::thread::sleep(Duration::from_millis(120));
        match engine.step() {
            LoopOutcome::Continue => {}
            LoopOutcome::Completed(r) => {
                outcome = format!("完成：{r}");
                break;
            }
            LoopOutcome::Failed(r) => {
                outcome = format!("失败：{r}");
                break;
            }
        }
    }

    let frames = engine.io_mut().frames;
    let logs = engine.io_mut().logs.clone();
    // 日志条数：验证「长跑时日志不会无限增长」。
    // ObservedIo.logs 是本进程内的累积（没有上限，正是要观测的对象）。
    let log_count = logs.len();
    let actions = engine.io_mut().actions.clone();
    let ocr_counts = engine.io_mut().ocr_word_counts.clone();
    let screens = engine.io_mut().screens.clone();
    let evidence = engine.io_mut().evidence.clone();

    steps.push((
        "引擎跑过多帧".into(),
        frames >= 3,
        format!("{frames} 帧，结果 {outcome}"),
    ));

    // 长跑时日志线性增长是可接受的（ObservedIo 只是测试壳），
    // 但**平均每帧的日志量**应该稳定。远超 3 条/帧说明有异常刷日志。
    let per_frame = if frames > 0 { log_count as f64 / frames as f64 } else { 0.0 };
    steps.push((
        "日志增长可控".into(),
        per_frame <= 3.0,
        format!("{log_count} 条 / {frames} 帧 = {per_frame:.2} 条每帧"),
    ));

    // 确认状态机在「认不出界面」时**正确地不动**。
    //
    // 注意判据：桌面不是游戏界面 → Screen::Unknown → 状态机按设计返回 Wait。
    // 这是**正确行为**，不是缺陷。所以这一步的通过条件是：
    //   - 有动作  → 说明状态机在决策（环境恰好像某个界面）
    //   - 没动作  → 说明它在 Unknown 上正确地不动
    // 两种情况都算通过；真正的失败是「OCR 读到文字但状态机 panic 或报错」。
    let acted = actions.iter().filter(|a| *a != "None").count();
    let failed_outcome = outcome.starts_with("失败");
    steps.push((
        "状态机行为合理".into(),
        !failed_outcome,
        if failed_outcome {
            format!("引擎报错：{outcome}")
        } else if actions.is_empty() {
            "全程 Wait（桌面非游戏界面，正确不动）".to_string()
        } else {
            format!("{acted}/{} 次有动作：{:?}", actions.len(), actions)
        },
    ));

    // OCR 是否真的读到东西
    let max_words = ocr_counts.iter().copied().max().unwrap_or(0);
    steps.push((
        "OCR 读到文字".into(),
        max_words > 0,
        format!("{} 次调用，最多 {max_words} 词", ocr_counts.len()),
    ));

    // 5) 清理：恢复物理手柄
    //
    // 冒烟测试是**独立进程**：如果它跑的时候用户已经开了正式实例在挂机，
    // 这一刀恢复会把那个实例的接管撤销。所以同样走「别的会话在跑就不动手」。
    let (restored, msg) = bot_padctl::restore_all_unless_other_session(&exe_dir)
        .unwrap_or((0, "新挂机会话已接管，跳过恢复".to_string()));
    steps.push((
        "清理手柄接管".into(),
        true,
        format!("恢复 {restored} 个：{msg}"),
    ));

    SmokeReport {
        steps,
        frames,
        elapsed_ms: started.elapsed().as_millis(),
        logs,
        screens,
        evidence,
    }
}

/// 打印报告。
pub fn print_report(r: &SmokeReport) {
    use std::io::Write;
    let mut w = std::io::stdout();
    let _ = writeln!(w, "\n===== 真实装配冒烟测试 =====");
    for (name, ok, detail) in &r.steps {
        let _ = writeln!(
            w,
            "  [{}] {} —— {}",
            if *ok { "OK" } else { "FAIL" },
            name,
            detail
        );
    }
    let _ = writeln!(w, "\n帧数 {}  耗时 {}ms", r.frames, r.elapsed_ms);

    if !r.screens.is_empty() {
        let _ = writeln!(w, "\n逐帧感知（前 8 帧）：");
        for (i, (s, e)) in r.screens.iter().zip(r.evidence.iter()).take(8).enumerate() {
            let _ = writeln!(w, "  #{i} {s}  {e}");
        }
    }

    if !r.logs.is_empty() {
        let _ = writeln!(w, "\n引擎日志（前 15 条）：");
        for l in r.logs.iter().take(15) {
            let _ = writeln!(w, "  {l}");
        }
    }

    let _ = writeln!(
        w,
        "\n结论：{}",
        if r.all_ok() {
            "真实 IO 全装配成功"
        } else {
            "存在失败项"
        }
    );
}
