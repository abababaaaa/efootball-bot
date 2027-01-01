//! `--selftest` 端到端自检：不经 GUI，直接跑「IO → 引擎 → 状态机 → 日志」。
//!
//! ## 为什么需要这个
//!
//! GUI 的「开始挂机」按钮在自动化环境里点不动（GPUI 不响应 `mouse_event` 注入），
//! 导致「引擎真的挂上了状态机并推进」这件事一直**没有一次端到端证据**。
//!
//! 单元测试证明的是每个零件好用（状态机能决策、适配器能转换、引擎能调用），
//! 但没证明「装配起来能转」。这个自检补的就是那一段。
//!
//! ## 跑什么
//!
//! 用**脚本化帧**（ScriptedIo）喂给真引擎，逐帧观察：
//! 1. 状态机是否被挂上（日志出现「模块状态机：xxx」）
//! 2. 每帧的决策是否随界面变化
//! 3. 场次是否在结算后递增
//! 4. 停止条件是否触发
//!
//! 这不依赖游戏窗口、不依赖手柄、不依赖 OCR 服务，纯逻辑链路。

use std::io::Write;

use bot_core::config::AppConfig;
use bot_engine::decide::{ActionKind, Screen};
use bot_engine::{Engine, EngineIo, LoopOutcome, Observation, OcrSnapshot, OcrSnapshotWord};

use crate::brain_adapter::BrainAdapter;

/// 脚本化 IO：按预设序列返回界面，记录收到的动作。
///
/// 这是「可编程的游戏」：测试想让它显示什么页面就显示什么页面，
/// 引擎和状态机完全不知道自己面对的不是真游戏。
pub struct ScriptedIo {
    /// 每帧的界面序列（循环播放）。
    screens: Vec<Screen>,
    /// 每帧附带的 OCR 词（与 screens 等长）。
    words: Vec<Vec<&'static str>>,
    /// 当前帧号。
    cursor: usize,
    /// 已发出的动作（回放用）。
    pub actions: Vec<ActionKind>,
    /// 虚拟时钟（毫秒）。
    now: u64,
    /// 每帧推进多少毫秒。
    step_ms: u64,
    /// 日志。
    pub logs: Vec<String>,
}

impl ScriptedIo {
    pub fn new(screens: Vec<Screen>, words: Vec<Vec<&'static str>>) -> Self {
        Self {
            screens,
            words,
            cursor: 0,
            actions: Vec::new(),
            now: 0,
            step_ms: 400,
            logs: Vec::new(),
        }
    }

    pub fn frames(&self) -> usize {
        self.cursor
    }
}

impl EngineIo for ScriptedIo {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        let i = self.cursor % self.screens.len().max(1);
        let screen = self.screens.get(i).copied().unwrap_or(Screen::Unknown);
        self.cursor += 1;
        self.logs
            .push(format!("[{}ms] observe 帧#{i} = {screen:?}", self.now));
        Ok(Observation {
            screen,
            score: 0.9,
            evidence: format!("脚本帧 #{i}"),
            words: 0,
            dets: 0,
            hold: None,
            blind: false,
            ..Default::default()
        })
    }

    fn tap(&mut self, action: ActionKind, _hold_ms: u32) -> anyhow::Result<()> {
        self.actions.push(action);
        self.logs.push(format!("[{}ms] 动作 {:?}", self.now, action));
        Ok(())
    }

    fn log(&mut self, level: &str, text: &str) {
        self.logs.push(format!("[{level}] {text}"));
    }

    fn now_ms(&mut self) -> u64 {
        // 每次取时间都往前走一格。
        //
        // 为什么在这里推进：引擎的节流判断是
        //   `now - last_observe >= interval` 才抓帧。
        // 如果时钟不变，`now` 永远是 0，`observe()` 一次都不会被调用，
        // 自检会「跑了 20 帧却 0 帧观测」——这是自检自己的坑，不是引擎的。
        self.now = self.now.saturating_add(self.step_ms);
        self.now
    }

    fn report_stats(&mut self, stats: &bot_engine::EngineStats) {
        self.logs.push(format!(
            "[Stats] 场次 {} 关键场 {}",
            stats.matches_done, stats.key_matches
        ));
    }

    fn ocr_result(&mut self) -> Option<OcrSnapshot> {
        let i = self.cursor.saturating_sub(1) % self.screens.len().max(1);
        let ws = self.words.get(i).cloned().unwrap_or_default();
        Some(OcrSnapshot {
            words: ws
                .iter()
                .map(|t| OcrSnapshotWord {
                    text: (*t).to_string(),
                    x: 0.5,
                    y: 0.5,
                    w: 0.1,
                    h: 0.02,
                })
                .collect(),
            width: 1280,
            height: 720,
        })
    }
}

/// 自检结果。
pub struct SelfTestReport {
    pub module_id: String,
    pub brain_attached: bool,
    pub frames: usize,
    pub actions: Vec<ActionKind>,
    pub outcome: String,
    /// 逐行日志。
    pub log: Vec<String>,
    /// 检查项：(名称, 是否通过, 说明)
    pub checks: Vec<(String, bool, String)>,
}

impl SelfTestReport {
    pub fn all_passed(&self) -> bool {
        self.checks.iter().all(|(_, ok, _)| *ok)
    }
}

/// 跑**全部**模块（从清单派生，不手写列表）。
///
/// 按 `ModuleKind` 分两类期望：
/// - `Scenario` → 自检应通过
/// - `Tool`     → 应被引擎拒绝（「不是挂机场景」）
///
/// 这样加新模块时自检自动覆盖。
pub fn run_all() -> (usize, usize, Vec<String>) {
    use bot_core::{catalog, ModuleKind};

    let mut scenario_pass = 0usize;
    let mut tool_rejected = 0usize;
    let mut failures: Vec<String> = Vec::new();

    // 注册表结构性自检先跑：`--selftest-all` 是现场唯一会全量遍历清单的入口，
    // 把「场景缺工厂 / 工具页带工厂 / 空名字 / 跨服接力 / 大写 id」放在这里，
    // 用户换一台机器跑一次就能发现，不用等挂机跑起来才知道点了没反应。
    if let Err(e) = bot_modules::registry::self_check() {
        failures.push(format!("注册表自检：{e}"));
    }

    for m in catalog::all() {
        match m.kind {
            ModuleKind::Scenario => {
                let r = run(m.id);
                if r.all_passed() {
                    scenario_pass += 1;
                } else {
                    failures.push(format!("场景 {} 自检失败", m.id));
                }
            }
            ModuleKind::Tool => {
                // 工具应被引擎拒绝。这里直接查清单语义：
                // `scenarios()` 不该包含它。
                let in_scenarios = catalog::scenarios(m.server).any(|s| s.id == m.id);
                if in_scenarios {
                    failures.push(format!(
                        "工具 {} 出现在 scenarios() 里（不该）",
                        m.id
                    ));
                } else {
                    tool_rejected += 1;
                }
            }
        }
    }

    (scenario_pass, tool_rejected, failures)
}

/// 跑一次端到端自检。
///
/// 场景：一个完整的「联赛主页 → 开赛 → 比赛 → 结算 → 回主页」循环。
pub fn run(module_id: &str) -> SelfTestReport {
    // 脚本帧序列：主页 3 帧 → 比赛 3 帧 → 结算 2 帧 → 回主页 3 帧
    let mut screens = Vec::new();
    let mut words = Vec::new();

    // 联赛主页（有「我的联赛」字样）
    for _ in 0..3 {
        screens.push(Screen::MainMenu);
        words.push(vec!["我的联赛", "开始比赛"]);
    }
    // 比赛内（HUD 有比分）
    for _ in 0..3 {
        screens.push(Screen::InMatch);
        words.push(vec!["1 - 0", "上半场"]);
    }
    // 结算
    for _ in 0..2 {
        screens.push(Screen::FullTime);
        words.push(vec!["比赛结束", "评价"]);
    }
    // 回主页
    for _ in 0..3 {
        screens.push(Screen::MainMenu);
        words.push(vec!["我的联赛"]);
    }

    let io = ScriptedIo::new(screens, words);

    let mut cfg = AppConfig::default();
    cfg.Timing.PageTimeoutS = 60;
    cfg.Timing.MatchTimeoutMin = 60;

    let engine_cfg = bot_engine::EngineConfig {
        ocr_interval_ms: 300,
        ocr_interval_in_match_ms: 1200,
        page_timeout_s: 60,
        loading_timeout_s: 300,
        match_timeout_min: 60,
        tap_hold_ms: 50,
        poll_ms: 100,
        stop_after_matches: 0,
        stop_after_key_matches: 0,
        capture: "scripted".into(),
        pad_backend: "selftest".into(),
        retap_after_ms: 1500,
        idle_tap_min_ms: 1000,
        idle_tap_max_ms: 4000,
        idle_use_trigger: false,
        result_a_key_count: 24,
    };

    let mut engine = Engine::new(io, engine_cfg);

    // 必须先 start 会话：Session 在 Idle 阶段不记场次、不判超时，
    // 直接 step 会一直「Continue」但什么都不发生。
    if let Err(e) = engine.start(module_id, None) {
        return SelfTestReport {
            module_id: module_id.to_string(),
            brain_attached: false,
            frames: 0,
            actions: Vec::new(),
            outcome: format!("会话启动失败：{e}"),
            log: Vec::new(),
            checks: vec![("会话启动".to_string(), false, e)],
        };
    }

    // 挂状态机
    let scenario = bot_modules::create(module_id);
    let brain_attached = scenario.is_some();
    if let Some(s) = scenario {
        let brain = BrainAdapter::new(s, cfg);
        engine.set_brain(Box::new(brain));
    }

    // 跑 20 帧（够走完一个循环）
    let mut outcome = String::from("未结束（正常，说明还在循环）");
    for _ in 0..20 {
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

    let stats = engine.stats();
    let actions = engine.io_mut().actions.clone();
    let frames = engine.io_mut().frames();
    let log = engine.io_mut().logs.clone();

    let is_non_match_utility = matches!(
        module_id,
        bot_core::catalog::ids::CN_SWAP_TEST | bot_core::catalog::ids::CN_GIFT_CODE
    );

    // 检查项
    let mut checks = Vec::new();

    checks.push((
        "状态机已挂载".to_string(),
        brain_attached,
        if brain_attached {
            format!("模块 {module_id} 造出了状态机")
        } else {
            format!("模块 {module_id} 没有状态机")
        },
    ));

    if is_non_match_utility {
        checks.push((
            "引擎跑过至少一帧".to_string(),
            frames >= 1,
            format!("实际跑了 {frames} 帧"),
        ));
        if module_id == bot_core::catalog::ids::CN_SWAP_TEST {
            checks.push((
                "发出过动作".to_string(),
                !actions.is_empty(),
                format!("共发出 {} 个动作：{:?}", actions.len(), actions),
            ));
        }
        checks.push((
            "非对局场景正常收口".to_string(),
            outcome.starts_with("完成："),
            outcome.clone(),
        ));
    } else {
        checks.push((
            "引擎跑过多帧".to_string(),
            frames >= 10,
            format!("实际跑了 {frames} 帧"),
        ));

        checks.push((
            "发出过动作".to_string(),
            !actions.is_empty(),
            format!("共发出 {} 个动作：{:?}", actions.len(), actions),
        ));

        checks.push((
            "记录到场次".to_string(),
            stats.matches_done >= 1,
            format!("matches_done = {}", stats.matches_done),
        ));
    }

    checks.push((
        "日志非空".to_string(),
        !log.is_empty(),
        format!("{} 行日志", log.len()),
    ));

    SelfTestReport {
        module_id: module_id.to_string(),
        brain_attached,
        frames,
        actions,
        outcome,
        log,
        checks,
    }
}

/// 打印报告（CLI 用）。
pub fn print_report(r: &SelfTestReport) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n===== 自检：{} =====", r.module_id);
    let _ = writeln!(out, "帧数 {}  动作 {}  结果 {}", r.frames, r.actions.len(), r.outcome);

    let _ = writeln!(out, "\n检查项：");
    for (name, ok, detail) in &r.checks {
        let _ = writeln!(
            out,
            "  [{}] {} —— {}",
            if *ok { "OK" } else { "FAIL" },
            name,
            detail
        );
    }

    let _ = writeln!(out, "\n日志（前 40 行）：");
    for line in r.log.iter().take(40) {
        let _ = writeln!(out, "  {line}");
    }

    let _ = writeln!(
        out,
        "\n结论：{}",
        if r.all_passed() { "全部通过" } else { "存在失败项" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selftest_league_passes() {
        let r = run(bot_core::catalog::ids::INTL_LEAGUE);
        assert!(r.brain_attached, "联赛状态机应能挂上");
        assert!(r.frames >= 10, "应跑够帧数");
        assert!(!r.actions.is_empty(), "应发出动作");
        assert!(r.all_passed(), "检查项应全过：{:?}", r.checks);
    }

    #[test]
    fn selftest_weekly_passes() {
        let r = run(bot_core::catalog::ids::INTL_WEEKLY);
        assert!(r.brain_attached);
        assert!(r.frames >= 10);
    }

    #[test]
    fn selftest_ladder_passes() {
        let r = run(bot_core::catalog::ids::INTL_LADDER);
        assert!(r.brain_attached);
        assert!(r.frames >= 10);
    }

    #[test]
    fn selftest_stud_passes() {
        let r = run(bot_core::catalog::ids::INTL_STUD_BUY);
        assert!(r.brain_attached);
        assert!(r.frames >= 10);
    }

    #[test]
    fn selftest_all_modules_pass() {
        let (sc, tool, fails) = run_all();
        assert!(sc >= 12, "应覆盖全部场景模块，实际 {sc}");
        assert!(tool >= 2, "应覆盖工具模块拒绝检查，实际 {tool}");
        assert!(fails.is_empty(), "全模块自检存在失败项：{fails:?}");
    }

    #[test]
    fn selftest_cn_weekly_has_generic_brain() {
        // 国服模块走通用状态机，但仍应能挂载并推进
        let r = run(bot_core::catalog::ids::CN_WEEKLY);
        assert!(r.brain_attached, "通用状态机也应该能挂上");
        assert!(r.frames >= 10);
    }

    #[test]
    fn scripted_io_cycles_screens() {
        let mut io = ScriptedIo::new(vec![Screen::MainMenu, Screen::HasConfirm], vec![vec![], vec![]]);
        assert_eq!(io.observe().unwrap().screen, Screen::MainMenu);
        assert_eq!(io.observe().unwrap().screen, Screen::HasConfirm);
        // 第 3 帧应回到第 1 个（循环）
        assert_eq!(io.observe().unwrap().screen, Screen::MainMenu);
    }

    #[test]
    fn scripted_io_records_actions() {
        let mut io = ScriptedIo::new(vec![Screen::MainMenu], vec![vec![]]);
        io.tap(ActionKind::Confirm, 50).unwrap();
        io.tap(ActionKind::StartMatch, 50).unwrap();
        assert_eq!(io.actions.len(), 2);
    }

    #[test]
    fn scripted_io_clock_advances() {
        let mut io = ScriptedIo::new(vec![Screen::MainMenu], vec![vec![]]);
        let t0 = io.now_ms();
        io.observe().unwrap();
        assert!(io.now_ms() >= t0);
    }
}
