//! bot-core —— beta-rust 的纯业务核心。
//!
//! 架构锁（对应旧仓库 AGENTS.md 的三层结构）：
//! - `catalog` 是模块唯一清单，UI 与运行控制只能从这里派生；
//! - `match_shared` 是共享层，模块之间不许互相依赖；
//! - `runtime` 只认模块 id 和动作意图，不认识具体页面实现。

pub mod catalog;
// 配置层字段名与 C# AppConfig 的 JSON 键一一对应（PascalCase），有意不转 snake_case。
#[allow(non_snake_case)]
pub mod config;
pub mod runtime;

pub use runtime::{RuntimeController, RuntimeSnapshot};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerRegion {
    Intl,
    Cn,
}

impl ServerRegion {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Intl => "国际服",
            Self::Cn => "国服",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModuleKind {
    Scenario,
    Tool,
}

#[derive(Debug, Clone)]
pub struct BotModule {
    pub id: &'static str,
    pub server: ServerRegion,
    pub kind: ModuleKind,
    pub name: &'static str,
    pub summary: &'static str,
    pub handoff_eligible: bool,
    /// 这个模块是不是靠**真实鼠标点击**推进的。
    ///
    /// 国服（网易「实况足球在线」）的前端是手游移植的触屏 UI：启动页、主界面底部
    /// 大卡、赛前的「前往比赛」只认系统级鼠标输入，手柄 A 完全无效（实测发 A
    /// 前后截图 sha256 逐字节一致）。而真鼠标走 `SetCursorPos`，点的是**屏幕
    /// 坐标** —— 窗口一旦被「后台停靠」移出屏幕，光标根本到不了那里，点击全废。
    ///
    /// 所以这类模块启动挂机时**必须跳过后台停靠**（见 `engine_host` 里的判断），
    /// 否则界面看着在跑、日志每秒刷「点前往比赛」，实际一帧没动。
    pub needs_mouse: bool,
}

impl BotModule {
    pub const fn new(
        id: &'static str,
        server: ServerRegion,
        kind: ModuleKind,
        name: &'static str,
        summary: &'static str,
        handoff_eligible: bool,
    ) -> Self {
        Self {
            id,
            server,
            kind,
            name,
            summary,
            handoff_eligible,
            needs_mouse: false,
        }
    }

    /// 标记「这个模块靠真实鼠标点击推进」。链式写法，注册表里只在需要的那条上加。
    pub const fn with_mouse(mut self) -> Self {
        self.needs_mouse = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunState {
    #[default]
    Idle,
    Starting,
    Running,
    Paused,
    Stopping,
}

impl RunState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "待机",
            Self::Starting => "启动中",
            Self::Running => "运行中",
            Self::Paused => "已暂停",
            Self::Stopping => "停止中",
        }
    }

    pub const fn can_start(self) -> bool {
        matches!(self, Self::Idle | Self::Paused)
    }

    pub const fn can_stop(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Starting)
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeStats {
    pub matches_done: u64,
    pub key_matches: u64,
    pub elapsed_seconds: u64,
    pub last_action: String,
}

impl Default for RuntimeStats {
    fn default() -> Self {
        Self {
            matches_done: 0,
            key_matches: 0,
            elapsed_seconds: 0,
            last_action: "等待启动".into(),
        }
    }
}
