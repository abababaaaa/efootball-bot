//! DryRun IO：没有任何真实设备依赖，纯粹把引擎链路跑通。
//!
//! 按固定节奏在「比赛菜单 → 比赛中 → 结算页」之间循环，
//! 让 GUI 能看到状态、场次、日志真的在流动。
//! 用于联调、单测，以及**没有游戏窗口时的冒烟验证**。

use std::sync::mpsc::Sender;
use std::time::Instant;

use bot_engine::{ActionKind, EngineIo, EngineStats, Observation, Screen};
use bot_ipc::Msg;

pub struct DryRunIo {
    started: Instant,
    phase: usize,
    pub actions: Vec<ActionKind>,
    outbox: Sender<Msg>,
}

impl DryRunIo {
    pub fn new(outbox: Sender<Msg>) -> Self {
        Self {
            started: Instant::now(),
            phase: 0,
            actions: Vec::new(),
            outbox,
        }
    }
}

impl EngineIo for DryRunIo {
    fn observe(&mut self) -> anyhow::Result<Observation> {
        // 每 6 秒推进一个阶段，模拟真实的三段循环
        let elapsed = self.started.elapsed().as_secs();
        self.phase = ((elapsed / 6) % 3) as usize;

        let (screen, evidence) = match self.phase {
            0 => (Screen::MainMenu, "联赛主页 · 可开赛"),
            1 => (Screen::InMatch, "比赛 HUD 可见"),
            _ => (Screen::FullTime, "结算页 · 普通比赛 2-0"),
        };
        Ok(Observation {
            screen,
            score: 0.92,
            evidence: evidence.to_string(),
            words: 0,
            dets: 0,
            hold: None,
            blind: false,
            ..Default::default()
        })
    }

    fn tap(&mut self, action: ActionKind, hold_ms: u32) -> anyhow::Result<()> {
        self.actions.push(action);
        let text = format!("[DryRun] 按 {}（{}ms）", action.label(), hold_ms);
        let _ = self.outbox.send(Msg::ev_log("Debug", text));
        Ok(())
    }

    fn log(&mut self, level: &str, text: &str) {
        let _ = self.outbox.send(Msg::ev_log(level, text));
    }

    fn report_stats(&mut self, stats: &EngineStats) {
        let mut msg = Msg::ev_stats(stats.matches_done as i32, stats.key_matches as i32);
        msg.Perf = Some(format!("用时 {}s", stats.elapsed_seconds));
        let _ = self.outbox.send(msg);
    }

    fn now_ms(&mut self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}
