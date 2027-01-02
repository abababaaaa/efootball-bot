//! bot-ipc —— GUI ↔ Worker 的命名管道协议（JSON Lines）。
//!
//! 与正式版 `src/EfootballBot/Ipc/PipeProtocol.cs` **逐字段对齐**：
//! 同样的消息名、同样的字段名（PascalCase 由 C# 序列化器写出）、同样一行一条。
//! 双方可以互换——Rust GUI 能连 C# Worker，C# GUI 也能连 Rust Worker。
//!
//! 命令方向 GUI→Worker：`start` / `stop` / `pause` / `resume` / `step` /
//!                     `swapTest` / `preview` / `reloadConfig` / `ping`
//! 事件方向 Worker→GUI：`log` / `stats` / `screen` / `preview` / `pong` /
//!                     `pid` / `exited` / `stopped`

use serde::{Deserialize, Serialize};

pub mod pipe;

pub use pipe::{PipeClient, PipeReader, PipeServer, PipeWriter};

/// 一条管道消息。字段全部 `Option`，与 C# `Msg` 一致（按需填）。
///
/// C# 侧用 `JsonIgnoreCondition.WhenWritingNull`，所以本结构体序列化时也跳过 `None`，
/// 否则 C# 反序列化虽不报错，但线上字节会不一致，调试时对不上。
#[allow(non_snake_case)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Msg {
    // ---- 命令（GUI→Worker）----
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub On: Option<bool>,

    // ---- 事件（Worker→GUI）----
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Ev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Screen: Option<String>,
    /// C# 是 `double`（非可空），缺省 0；这里用 Option + default 保持线格式兼容。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Png: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Matches: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub KeyMatches: Option<i32>,
    /// 接力后的会话累计目标。0 表示总场次不限。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub TargetMatches: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub PlayersMaxed: Option<i32>,
    /// 只打关键比赛模式下跳过（重启放弃）的普通场次，不计入 Matches。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Skipped: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub StartedAt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub LastError: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Perf: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub Pid: Option<i32>,
}

/// 命令名常量（与 C# `PipeProtocol.CmdXxx` 一致）。
pub mod cmd {
    pub const START: &str = "start";
    pub const STOP: &str = "stop";
    pub const PAUSE: &str = "pause";
    pub const RESUME: &str = "resume";
    pub const STEP: &str = "step";
    pub const SWAP_TEST: &str = "swapTest";
    pub const PREVIEW: &str = "preview";
    pub const RELOAD_CONFIG: &str = "reloadConfig";
    pub const PING: &str = "ping";
}

/// 事件名常量（与 C# `PipeProtocol.EvXxx` 一致）。
pub mod ev {
    pub const LOG: &str = "log";
    pub const STATS: &str = "stats";
    pub const SCREEN: &str = "screen";
    pub const PREVIEW: &str = "preview";
    pub const PONG: &str = "pong";
    pub const PID: &str = "pid";
    pub const EXITED: &str = "exited";
    pub const STOPPED: &str = "stopped";
}

impl Msg {
    // ---- 命令构造 ----
    pub fn cmd_start(mode: impl Into<String>) -> Self {
        Self {
            Cmd: Some(cmd::START.into()),
            Mode: Some(mode.into()),
            ..Default::default()
        }
    }
    pub fn cmd_stop() -> Self {
        Self {
            Cmd: Some(cmd::STOP.into()),
            ..Default::default()
        }
    }
    pub fn cmd_pause(on: bool) -> Self {
        Self {
            Cmd: Some(if on { cmd::PAUSE } else { cmd::RESUME }.into()),
            ..Default::default()
        }
    }
    pub fn cmd_step() -> Self {
        Self {
            Cmd: Some(cmd::STEP.into()),
            ..Default::default()
        }
    }
    pub fn cmd_preview(on: bool) -> Self {
        Self {
            Cmd: Some(cmd::PREVIEW.into()),
            On: Some(on),
            ..Default::default()
        }
    }
    pub fn cmd_reload_config() -> Self {
        Self {
            Cmd: Some(cmd::RELOAD_CONFIG.into()),
            ..Default::default()
        }
    }
    pub fn cmd_ping() -> Self {
        Self {
            Cmd: Some(cmd::PING.into()),
            ..Default::default()
        }
    }

    // ---- 事件构造 ----
    pub fn ev_log(level: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            Ev: Some(ev::LOG.into()),
            Level: Some(level.into()),
            Text: Some(text.into()),
            ..Default::default()
        }
    }
    pub fn ev_stats(matches: i32, key_matches: i32) -> Self {
        Self {
            Ev: Some(ev::STATS.into()),
            Matches: Some(matches),
            KeyMatches: Some(key_matches),
            ..Default::default()
        }
    }
    pub fn ev_pong() -> Self {
        Self {
            Ev: Some(ev::PONG.into()),
            ..Default::default()
        }
    }
    pub fn ev_pid(pid: i32) -> Self {
        Self {
            Ev: Some(ev::PID.into()),
            Pid: Some(pid),
            ..Default::default()
        }
    }
    pub fn ev_exited(reason: impl Into<String>) -> Self {
        Self {
            Ev: Some(ev::EXITED.into()),
            Text: Some(reason.into()),
            ..Default::default()
        }
    }
    pub fn ev_stopped() -> Self {
        Self {
            Ev: Some(ev::STOPPED.into()),
            ..Default::default()
        }
    }

    /// 感知摘要事件（对应 C# `PipeProtocol.cs:65-66`
    /// `EvScreen(screen, score, evidence) => new() { Ev = "screen", Screen, Score, Evidence }`）。
    ///
    /// `screen` 是**摘要文本**（正式版原文 `$"OCR {n} 词 / 检测 {m} 框"`），
    /// 不是界面枚举名——GUI 的「当前画面」直接显示这一行。
    pub fn ev_screen(
        screen: impl Into<String>,
        score: f64,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            Ev: Some(ev::SCREEN.into()),
            Screen: Some(screen.into()),
            Score: Some(score),
            Evidence: Some(evidence.into()),
            ..Default::default()
        }
    }

    // ---- 判定辅助 ----
    pub fn is_cmd(&self, name: &str) -> bool {
        self.Cmd.as_deref() == Some(name)
    }
    pub fn is_ev(&self, name: &str) -> bool {
        self.Ev.as_deref() == Some(name)
    }

    pub fn to_line(&self) -> Result<String, serde_json::Error> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn from_line(line: &str) -> Option<Self> {
        serde_json::from_str(line).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_command_matches_csharp_shape() {
        let line = Msg::cmd_start("intl").to_line().unwrap();
        // C# 用 WhenWritingNull，所以只写两个字段
        assert_eq!(line, r#"{"Cmd":"start","Mode":"intl"}"#);
    }

    #[test]
    fn stop_command_shape() {
        assert_eq!(Msg::cmd_stop().to_line().unwrap(), r#"{"Cmd":"stop"}"#);
    }

    #[test]
    fn pause_and_resume_share_field() {
        assert_eq!(Msg::cmd_pause(true).to_line().unwrap(), r#"{"Cmd":"pause"}"#);
        assert_eq!(Msg::cmd_pause(false).to_line().unwrap(), r#"{"Cmd":"resume"}"#);
    }

    #[test]
    fn parses_csharp_event() {
        // 典型 C# stats 事件：含可空字段已剔除
        let raw = r#"{"Ev":"stats","Matches":12,"KeyMatches":3,"StartedAt":"2026-11-29T09:00:00.0000000+08:00","Pid":4321}"#;
        let msg = Msg::from_line(raw).expect("必须能解析 C# 写出的事件");
        assert!(msg.is_ev(ev::STATS));
        assert_eq!(msg.Matches, Some(12));
        assert_eq!(msg.Pid, Some(4321));
    }

    #[test]
    fn parses_log_event() {
        let msg = Msg::from_line(r#"{"Ev":"log","Level":"Warn","Text":"找不到比赛页"}"#).unwrap();
        assert!(msg.is_ev(ev::LOG));
        assert_eq!(msg.Level.as_deref(), Some("Warn"));
        assert_eq!(msg.Text.as_deref(), Some("找不到比赛页"));
    }

    #[test]
    fn unknown_fields_are_ignored() {
        // 未来 C# 加字段时 Rust 侧不能炸
        let msg = Msg::from_line(r#"{"Ev":"stats","Matches":1,"SomeNewField":true}"#);
        assert!(msg.is_some());
    }

    #[test]
    fn malformed_line_returns_none() {
        assert!(Msg::from_line("{ not json").is_none());
        assert!(Msg::from_line("").is_none());
    }

    #[test]
    fn roundtrip_all_event_kinds() {
        for m in [
            Msg::ev_pong(),
            Msg::ev_stopped(),
            Msg::ev_pid(99),
            Msg::ev_exited("worker crashed"),
            Msg::ev_log("Info", "hello"),
            Msg::ev_stats(5, 1),
        ] {
            let line = m.to_line().unwrap();
            let back = Msg::from_line(&line).unwrap();
            assert_eq!(back, m, "roundtrip 失败：{line}");
        }
    }
}
