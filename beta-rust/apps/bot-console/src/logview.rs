//! 界面日志行（右栏「运行日志」的唯一载体）。
//!
//! # 为什么要带级别
//!
//! 改之前 `ConsoleApp.logs` 是 `Vec<SharedString>`，级别被调用方**手写进正文**：
//! `self.log(format!("[{level}] {text}"))`。于是
//! ① 不论引擎报的是 Debug 还是 Error，落盘一律 `level: "INFO"`——
//!    用户在 `logs/bot-*.yml` 里 grep 不到一条 WARN；
//! ② 右栏只能靠 `line.contains("[Warn]")` 猜颜色，猜错了就整行变色；
//! ③ `[Debug] [XInputProxy] 按 RT（146ms 保持 + 238ms 间隔，拟人）` 这种
//!    逐键流水每 1.5 秒一条，把真正有用的行全挤出了 200 行缓冲。
//!
//! 现在与正式版 `MainWindow.Logs.cs` 对齐：
//! - 行 = `[HH:mm:ss]` + 正文，正文按**真实级别**着色；
//! - **Debug 只落盘、不上屏**（正式版 `AppendLog` 里 `if (lv == LogLevel.Debug) return;`），
//!   现场排障照样有全量文件；
//! - 过滤档按 `severity` 真过滤（此前下拉只是画着好看，选什么都不影响列表）。

use bot_sys::LogLevel;
// 必须写 `gpui_ce_kit` 全名：`use gpui::X` 在 2018 edition 里先按 **crate** 解析，
// 而本 crate 的依赖名是 `gpui_ce_kit`（`gpui` 只是别的模块内部起的别名），
// 写成 `use gpui::SharedString;` 会报 `error[E0432]: unresolved import gpui`。
use gpui_ce_kit::SharedString;

/// 一条界面日志。
#[derive(Clone, Debug)]
pub struct Line {
    /// `HH:mm:ss`（本地时间，取行产生的那一刻）。
    pub time: SharedString,
    pub level: LogLevel,
    pub text: SharedString,
}

impl Line {
    pub fn new(level: LogLevel, text: impl Into<SharedString>) -> Self {
        let (_, _, _, h, mi, s) = bot_sys::filelog::now_parts6();
        Self {
            time: format!("{h:02}:{mi:02}:{s:02}").into(),
            level,
            text: text.into(),
        }
    }

    /// 从正文里带的前缀（`[Warn] …` / `[Debug] …`）反推级别。
    ///
    /// 启动阶段那些行还没有 `ConsoleApp` 可以直接落盘，只能先进 `logs`；
    /// 它们历史上都是手写 `[Warn]` 前缀的，这里认一下，免得全被当 Info。
    pub fn from_text(text: impl Into<SharedString>) -> Self {
        let s: SharedString = text.into();
        let (level, rest) = split_level_tag(&s);
        Self::new(level.unwrap_or(LogLevel::Info), rest.trim().to_string())
    }

    /// 复制到剪贴板用的纯文本：`[HH:mm:ss] [WARN] 正文`。
    ///
    /// 带上级别是刻意的：用户把日志贴进群里时，`[WARN]` 比颜色更能说明问题
    /// —— 截图里的颜色在别人那儿经常看不出来。
    pub fn plain(&self) -> String {
        format!("[{}] [{}] {}", self.time, self.level.tag(), self.text)
    }

    /// 上屏正文：非 Info 级别带一个短标签，Info 只留正文（与正式版的排版一致）。
    pub fn display(&self) -> String {
        match self.level {
            LogLevel::Info => self.text.to_string(),
            other => format!("[{}] {}", short_tag(other), self.text),
        }
    }
}

/// 中文短标签（正式版的 tag 是模块名，这里没有模块前缀，用级别更直观）。
pub fn short_tag(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "调试",
        LogLevel::Info => "信息",
        LogLevel::Success => "完成",
        LogLevel::Warn => "警告",
        LogLevel::Error => "错误",
    }
}

/// 右栏过滤档（下标与 `right_panel::FILTERS` 一一对应）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    /// 全部（Debug 本来就不上屏，这一档等于 Info 以上）。
    All,
    /// 只要 Info 与 Success。
    Info,
    /// Warn + Error。
    Warn,
    /// 只要 Error。
    Error,
}

impl Filter {
    pub fn from_ix(ix: usize) -> Filter {
        match ix {
            1 => Filter::Info,
            2 => Filter::Warn,
            3 => Filter::Error,
            _ => Filter::All,
        }
    }

    pub fn accepts(self, level: LogLevel) -> bool {
        let sev = bot_sys::filelog::severity(level);
        match self {
            Filter::All => sev >= 1,
            Filter::Info => sev == 1,
            Filter::Warn => sev >= 2,
            Filter::Error => sev >= 3,
        }
    }
}

/// 把正文里手写的 `[Info]` / `[Warn]` / `[Debug]` / `[Error]` / `[Success]` 前缀剥掉，
/// 并把它当成级别返回（调用方给的是 Info 时以正文写的为准）。
///
/// 为什么要有这一步：`main.rs` 里有 30 多处 `self.log(format!("[Warn] 反馈包：{w}"))`
/// 这种历史写法。不改调用点、也不让界面出现 `[警告] [Warn] 反馈包…` 双重前缀，
/// 统一在这里归一。
pub fn split_level_tag(text: &str) -> (Option<LogLevel>, &str) {
    let t = text.trim_start();
    for (pat, lv) in [
        ("[Debug]", LogLevel::Debug),
        ("[INFO]", LogLevel::Info),
        ("[Info]", LogLevel::Info),
        ("[WARN]", LogLevel::Warn),
        ("[Warn]", LogLevel::Warn),
        ("[ERROR]", LogLevel::Error),
        ("[Error]", LogLevel::Error),
        ("[OK]", LogLevel::Success),
        ("[Success]", LogLevel::Success),
    ] {
        if let Some(rest) = t.strip_prefix(pat) {
            return (Some(lv), rest.trim_start());
        }
    }
    (None, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 正文里的级别前缀被剥掉并回填级别() {
        let (lv, rest) = split_level_tag("[Warn] 反馈包：上传失败");
        assert_eq!(lv, Some(LogLevel::Warn));
        assert_eq!(rest, "反馈包：上传失败");
    }

    #[test]
    fn 没有前缀时不改正文() {
        let (lv, rest) = split_level_tag("会话启动：模块 cn_ladder");
        assert!(lv.is_none());
        assert_eq!(rest, "会话启动：模块 cn_ladder");
    }

    #[test]
    fn 过滤档按严重度真过滤() {
        assert!(Filter::Warn.accepts(LogLevel::Warn));
        assert!(Filter::Warn.accepts(LogLevel::Error));
        assert!(!Filter::Warn.accepts(LogLevel::Info));
        assert!(!Filter::All.accepts(LogLevel::Debug));
        // 「Info」这一档是「常规流水」，Success（打完整场那种）与它同级。
        assert!(Filter::Info.accepts(LogLevel::Success));
        assert!(Filter::Error.accepts(LogLevel::Error));
    }

    #[test]
    fn 上屏正文不带级别前缀_调试行也不给信息行加标签() {
        let line = Line::new(LogLevel::Info, "比赛挂机中：按用户节奏随机点击 RT（1.8s 间隔）");
        assert_eq!(line.display(), "比赛挂机中：按用户节奏随机点击 RT（1.8s 间隔）");
        let w = Line::new(LogLevel::Warn, "捕获画面全黑");
        assert_eq!(w.display(), "[警告] 捕获画面全黑");
    }
}
