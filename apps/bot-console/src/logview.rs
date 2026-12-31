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
//! - 各档独立保留最近的可见记录，调试流水不会挤掉业务节点；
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

/// 右栏日志显示模式（有且仅有三档，按钮切换）：
/// - `0 = 调试`：显示所有正常信息、检测/鉴测信息、输出动作（手柄 `🎮` / 键盘 `⌨` 区分）以及警告与错误；
/// - `1 = 正常`（默认）：显示非系统与内部结构的业务信息，不提示警告，只提示错误；
/// - `2 = 静默`：只显示开始比赛、结束比赛、会话启停/完成等重要节点信息和报错信息。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LogMode {
    Debug,
    Normal,
    Silent,
}

impl LogMode {
    pub const DEFAULT_IX: usize = 1;

    pub fn from_ix(ix: usize) -> Self {
        match ix {
            0 => Self::Debug,
            2 => Self::Silent,
            _ => Self::Normal,
        }
    }

    pub fn accepts(self, line: &Line) -> bool {
        // 需要用户处理的账号级输入冲突，静默模式也必须能看到。
        if line.text.starts_with("[手柄冲突]") {
            return true;
        }
        match self {
            Self::Debug => true,
            Self::Normal => match line.level {
                LogLevel::Error | LogLevel::Success => true,
                LogLevel::Warn | LogLevel::Debug => false,
                LogLevel::Info => {
                    is_important_milestone(&line.text) || !is_system_or_structural(&line.text)
                }
            },
            Self::Silent => match line.level {
                LogLevel::Error | LogLevel::Success => true,
                LogLevel::Warn | LogLevel::Debug => false,
                LogLevel::Info => is_important_milestone(&line.text),
            },
        }
    }
}

/// 先筛选再限长，避免长时间比赛中的调试流水挤掉其他两档的记录。
#[derive(Default)]
pub struct History {
    debug: std::collections::VecDeque<Line>,
    normal: std::collections::VecDeque<Line>,
    silent: std::collections::VecDeque<Line>,
}

impl History {
    pub fn lines(&self, mode: LogMode) -> &std::collections::VecDeque<Line> {
        match mode {
            LogMode::Debug => &self.debug,
            LogMode::Normal => &self.normal,
            LogMode::Silent => &self.silent,
        }
    }

    pub fn push(&mut self, line: Line) {
        if self.debug.back().is_some_and(|last| last.level == line.level && last.text == line.text) {
            return;
        }
        for (mode, queue) in [
            (LogMode::Normal, &mut self.normal),
            (LogMode::Silent, &mut self.silent),
            (LogMode::Debug, &mut self.debug),
        ] {
            if mode.accepts(&line) {
                if queue.len() == 400 {
                    queue.pop_front();
                }
                queue.push_back(line.clone());
            }
        }
    }
}

impl FromIterator<Line> for History {
    fn from_iter<T: IntoIterator<Item = Line>>(iter: T) -> Self {
        let mut history = Self::default();
        for line in iter {
            history.push(line);
        }
        history
    }
}

/// 是否为「静默模式」也必须展示的重要业务节点（开始比赛、结束比赛、会话启停、完成/接力）。
pub fn is_important_milestone(text: &str) -> bool {
    const MILESTONES: &[&str] = &[
        "开始比赛",
        "进入比赛",
        "一场比赛结束",
        "比赛结束",
        "会话启动",
        "会话已停止",
        "已停止挂机",
        "挂机已停止",
        "模块完成",
        "全部完成",
        "接力「",
        "自动停止挂机",
        "已用尽",
        "已达目标",
    ];
    MILESTONES.iter().any(|k| text.contains(k))
}

/// 是否属于系统/内部结构日志（正常模式下隐藏，调试模式下完整展示）。
pub fn is_system_or_structural(text: &str) -> bool {
    let t = text.trim();
    const SYS_TAGS: &[&str] = &[
        "[系统]",
        "[引擎]",
        "[视觉]",
        "[停靠]",
        "[预览]",
        "[手柄]",
        "[检测]",
        "[动作]",
        "[网络]",
        "[赛前]",
    ];
    if SYS_TAGS.iter().any(|tag| t.starts_with(tag)) {
        return true;
    }
    let body = match t.strip_prefix('[').and_then(|s| s.find(']').map(|i| s[i + 1..].trim())) {
        Some(rest) => rest,
        None => t,
    };
    const NOISE_PREFIXES: &[&str] = &[
        "启动 ",
        "引擎已就绪",
        "引擎 PID ",
        "引擎已停止会话",
        "模型齐全",
        "视觉服务",
        "已启动视觉服务",
        "已开启实时预览",
        "已关闭实时预览",
        "实时画面",
        "模块状态机：",
        "已下发启动：",
        "后台停靠",
        "配置文件：",
        "日志文件：",
        "已按配置静音",
        "界面：国服周活动.None",
        "界面：周活动.None",
        "弹窗：不动",
        "性能：",
    ];
    NOISE_PREFIXES.iter().any(|p| body.starts_with(p))
}

/// 确保日志正文以 `[模块/分类]` 开头（若已有 `[...]` 前缀则原样保留）。
pub fn ensure_category_prefix(text: &str, active_module: Option<&str>) -> String {
    let t = text.trim();
    if t.starts_with('[') && t.find(']').is_some() {
        return t.to_string();
    }
    let cat = infer_category(t, active_module);
    format!("[{cat}] {t}")
}

fn infer_category<'a>(t: &str, active_module: Option<&'a str>) -> &'a str {
    if t.contains("弹窗") {
        return "弹窗";
    }
    if t.contains("后台停靠") || t.contains("看门狗") || t.contains("窗口防卡死") {
        return "停靠";
    }
    if t.contains("实时画面") || t.contains("DWM") || t.contains("预览") {
        return "预览";
    }
    if t.contains("手柄") || t.contains("XInput") || t.contains("ViGEm") || t.contains("代理") {
        return "手柄";
    }
    if t.contains("视觉") || t.contains("OCR") || t.contains("YOLO") || t.contains("画面全黑") {
        return "视觉";
    }
    if t.contains("网络") || t.contains("Npcap") || t.contains("服务器") {
        return "网络";
    }
    if t.contains("超宽屏") || t.contains("MPO") || t.contains("赛前") {
        return "赛前";
    }
    if t.starts_with("界面：")
        || t.contains("活动列表")
        || t.contains("挑战清单")
        || t.contains("晋级之路")
        || t.contains("阵容奖励")
        || t.contains("跳过比赛")
        || t.contains("教练")
        || t.contains("难度")
        || t.contains("对阵表")
        || t.contains("巡回赛")
        || t.contains("介绍页")
        || t.contains("控制方式")
        || t.contains("页面无法识别")
    {
        return active_module.unwrap_or("模块");
    }
    if t.contains("会话") || t.contains("引擎") || t.contains("页面超时") || t.contains("完成场次")
    {
        return "引擎";
    }
    "系统"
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
    fn long_matches_keep_business_and_milestone_logs() {
        let mut history = History::default();
        history.push(Line::from_text("[手柄] 会话启动：intlweekly"));
        history.push(Line::from_text("[周活动] 活动列表：进入槽位 1"));
        for i in 0..1200 {
            history.push(Line::new(LogLevel::Debug, format!("[检测] 帧 {i}")));
        }
        assert_eq!(history.lines(LogMode::Debug).len(), 400);
        assert_eq!(history.lines(LogMode::Normal).len(), 2);
        for i in 0..500 {
            history.push(Line::from_text(format!("[周活动] 业务 {i}")));
        }
        assert_eq!(history.lines(LogMode::Normal).len(), 400);
        assert_eq!(history.lines(LogMode::Silent).len(), 1);
        assert!(history.lines(LogMode::Silent)[0].text.contains("会话启动"));
    }

    #[test]
    fn 三档日志模式按规则过滤() {
        let conflict = Line::new(LogLevel::Warn, bot_sys::steam_input::OVERRIDE_NOTICE);
        assert!(LogMode::Normal.accepts(&conflict));
        assert!(LogMode::Silent.accepts(&conflict));
        let dbg = Line::new(LogLevel::Debug, "[检测] 画面「确认弹窗」，动作：🎮↑↑A");
        let sys = Line::new(LogLevel::Info, "[系统] 配置文件：data-beta/config.json");
        let biz = Line::new(LogLevel::Info, "[教练天梯] 检测到教练主页「前往比赛」，动作：🎮A");
        let warn = Line::new(LogLevel::Warn, "[根因告警] 输入无响应");
        let err = Line::new(LogLevel::Error, "[引擎] 发手柄失败");
        let start = Line::new(LogLevel::Info, "[引擎] 开始比赛（已进入比赛画面）");
        let end = Line::new(LogLevel::Success, "[引擎] 一场比赛结束（用时 08:12，累计 1 场）");

        // 调试模式：全部展示
        for l in [&dbg, &sys, &biz, &warn, &err, &start, &end] {
            assert!(LogMode::Debug.accepts(l));
        }
        // 正常模式：不显示调试、系统/结构、警告；显示业务信息、重要节点与错误
        assert!(!LogMode::Normal.accepts(&dbg));
        assert!(!LogMode::Normal.accepts(&sys));
        assert!(!LogMode::Normal.accepts(&warn));
        assert!(LogMode::Normal.accepts(&biz));
        assert!(LogMode::Normal.accepts(&start));
        assert!(LogMode::Normal.accepts(&end));
        assert!(LogMode::Normal.accepts(&err));
        // 静默模式：只显示开始/结束比赛等重要节点与错误
        assert!(!LogMode::Silent.accepts(&dbg));
        assert!(!LogMode::Silent.accepts(&sys));
        assert!(!LogMode::Silent.accepts(&biz));
        assert!(!LogMode::Silent.accepts(&warn));
        assert!(LogMode::Silent.accepts(&start));
        assert!(LogMode::Silent.accepts(&end));
        assert!(LogMode::Silent.accepts(&err));
    }

    #[test]
    fn 上屏正文不带级别前缀_调试行也不给信息行加标签() {
        let line = Line::new(LogLevel::Info, "比赛挂机中：按用户节奏随机点击 RT（1.8s 间隔）");
        assert_eq!(line.display(), "比赛挂机中：按用户节奏随机点击 RT（1.8s 间隔）");
        let w = Line::new(LogLevel::Warn, "捕获画面全黑");
        assert_eq!(w.display(), "[警告] 捕获画面全黑");
    }
}
