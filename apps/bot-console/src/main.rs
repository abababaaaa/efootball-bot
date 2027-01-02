// 必须以 Windows GUI 子系统链接：默认 console 子系统的 exe 双击会先弹一个 CMD 黑框，
// 再出现界面窗口。这一行让 PE 头写成 Subsystem=2（GUI），彻底不长控制台。
#![cfg_attr(windows, windows_subsystem = "windows")]
// 二进制 crate：工具子命令（--live / --padtest / --smoke / --replay …）与备用组件
// 不都在主路径上被调用，dead_code 提示对可执行程序没有意义，这里统一放行。
#![allow(dead_code)]

mod right_panel;
mod hotfix;
mod preview;
mod dwm_preview;
mod ort_ocr;
mod vision_client;
mod brain_adapter;
mod selftest;
mod replay;
mod sparkline;
mod nav;
mod embedded;
mod live;
mod padtest;
mod smoke;
mod settings;
mod settings_tools;
mod dry_run_io;
mod engine_host;
mod real_io;
mod ui;
mod moments;
mod perf;
mod release_notes;
mod shell;
mod pages;
mod feedback;
mod text_fields;
mod logview;
mod abnormal_stop;
mod checkpoint;
mod runs;
mod run_panel;
mod motion;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bot_core::catalog::{self, ids};
use bot_core::config::AppConfig;
use bot_core::{RunState, RuntimeController, ServerRegion};
use bot_ipc::{ev, Msg};
use settings::SettingsPage;
use engine_host::{LocalEngine, StartOptions};
use gpui_ce_kit as gpui;
use gpui::component::{Theme, ThemeMode};
use gpui::component::TitleBar;
use gpui::component::scroll::ScrollableElement as _;
use gpui::base::{h_flex, v_flex};
use gpui::InteractiveElement as _;
use gpui::StatefulInteractiveElement as _;
use gpui::StyledImage as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FontWeight, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, WindowBounds, WindowOptions, div, px, size,
};

use crate::nav::{NavMode, RailTarget, RailTool, TopSection};

gpui::actions!(bot_console, [Quit, QuickSearch]);

const APP_TITLE: &str = "Ebot-r";
const APP_SUBTITLE: &str = "自动化控制台";
const APP_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

// ── 下拉候选 ────────────────────────────────────────────────────────────────
//
// 这些是「跟配置字段一一对应」的候选值，所以值数组与标签数组必须等长，
// 下标就是回写时用的键。写成 const 而不是运行时现拼，是为了让
// `ui::select` 能拿到 `&'static [&'static str]`（它要把标签直接塞进浮层）。

/// 完成场次停止：0 表示无限。
pub(crate) const STOP_MATCH_LABELS: &[&str] = &["0（无限）", "50 场", "100 场", "150 场", "300 场", "500 场"];
const STOP_MATCH_VALUES: [i32; 6] = [0, 50, 100, 150, 300, 500];

/// 关键比赛停止：同上。
const STOP_KEY_LABELS: &[&str] = &["0（无限）", "5 场", "10 场", "20 场", "30 场"];
const STOP_KEY_VALUES: [i32; 5] = [0, 5, 10, 20, 30];

/// AI 天梯「达到组别停止」：0 表示不停止。
const DIVISION_LABELS: &[&str] = &["不停止", "组别 1", "组别 2", "组别 3", "组别 4", "组别 5", "组别 6", "组别 7", "组别 8"];
const DIVISION_VALUES: [i32; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 8];

/// 种马购买数量。
const STUD_LABELS: &[&str] = &["0 名", "3 名", "5 名", "10 名", "自定义输入数字"];
const STUD_VALUES: [i32; 4] = [0, 3, 5, 10];

fn stud_count_index(count: i32) -> usize {
    STUD_VALUES.iter().position(|&v| v == count).unwrap_or(STUD_VALUES.len())
}

#[test]
fn stud_count_presets_and_legacy_values() {
    assert_eq!(STUD_LABELS.len(), STUD_VALUES.len() + 1);
    for (ix, count) in [0, 3, 5, 10].into_iter().enumerate() {
        assert_eq!(stud_count_index(count), ix);
    }
    for count in [1, 2, 17] {
        assert_eq!(stud_count_index(count), STUD_VALUES.len());
    }
}

/// 技能卡数量（最后一项是「全部用掉」）。
const SKILL_LABELS: &[&str] = &["0 张", "1 张", "2 张", "3 张", "全部用掉"];
const SKILL_VALUES: [i32; 5] = [0, 1, 2, 3, 0];

/// 手柄后端（`PadBackendKind::ALL` 的标签，顺序一致）。
pub(crate) const PAD_LABELS: &[&str] = &[
    "进程内代理（推荐 · 默认）",
    "ViGEmBus 虚拟手柄（不推荐）",
];

/// 「满级换人」每 N 场换一次。
pub(crate) const SWAP_EVERY_LABELS: &[&str] = &["每 1 场", "每 2 场", "每 3 场", "每 5 场", "每 10 场"];
pub(crate) const SWAP_EVERY_VALUES: [i32; 5] = [1, 2, 3, 5, 10];

/// 把值映射回候选下标（找不到就给 0，即「无限 / 不停止」那一项）。
fn ix_of<V: PartialEq + Copy>(values: &[V], v: V) -> usize {
    values.iter().position(|x| *x == v).unwrap_or(0)
}

/// 左栏环境检测的状态（手柄驱动 / 进程代理双服 / OCR / 游戏窗口）。
///
/// 为什么不每帧现算：`enumerate_hid_nodes` 与目录扫描涉及文件系统/SetupAPI，
/// 每帧跑会白白吃掉 UI 线程预算。改成启动算一次 + 点「重测」/投放撤回时重算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvStatus {
    pub pad_ready: bool,
    pub pad_note: Option<&'static str>,
    pub proxy_cn: bool,
    pub proxy_cn_dir_found: bool,
    pub proxy_intl: bool,
    pub steam_override: Option<bool>,
    pub proxy_intl_dir_found: bool,
    pub ocr_ready: bool,
    pub game_found: bool,
}

impl Default for EnvStatus {
    fn default() -> Self {
        Self {
            pad_ready: false,
            pad_note: None,
            proxy_cn: false,
            proxy_cn_dir_found: false,
            proxy_intl: false,
            steam_override: None,
            proxy_intl_dir_found: false,
            ocr_ready: false,
            game_found: false,
        }
    }
}

/// 诊断包生成进度：后台线程回主线程的两类消息。
enum DiagMsg {
    Progress(String),
    Done(Result<bot_sys::diag::Report, String>),
}

/// 日志历史页后台加载的分阶段回传。
struct LogBgMsg {
    /// 发起请求时的序号：结果回来时若与当前序号不一致说明用户已切走/刷新，直接丢弃。
    seq: u64,
    kind: LogBgKind,
}

enum LogBgKind {
    /// 目录扫描完成（随后同一线程继续读尾）。
    Files {
        files: Vec<bot_sys::filelog::LogFileInfo>,
        sel: usize,
    },
    /// 末 `MAX_LOADED_LINES` 行已解析完成（总行数待 `count_lines` 校准）。
    Tail {
        path: PathBuf,
        lines: Vec<(String, String, String)>,
    },
    /// 精确总行数（零分配字节流统计）已算完。
    Total { path: PathBuf, total: u64 },
    /// 读尾失败：清空列表并报错。
    ReadError { path: PathBuf, msg: String },
    /// 数行失败：保留已显示的行，只在状态行标注。
    CountError { path: PathBuf, msg: String },
}

/// 日志历史页每次只载入末尾这么多行（与正式版一致，避免几十万行渲染卡死界面）。
const MAX_LOADED_LINES: usize = 5000;

fn log_status_text(path: &std::path::Path, loaded: usize, total: u64) -> String {
    let skipped = total.saturating_sub(MAX_LOADED_LINES as u64);
    if skipped > 0 {
        format!(
            "{} | 末尾 {loaded} / {total} 条日志（大文件仅载入末尾 {MAX_LOADED_LINES} 行）",
            path.display()
        )
    } else {
        format!("{} | {loaded} / {total} 条日志", path.display())
    }
}

/// 后台：读尾 + 解析 + 数总行数，分阶段回传（先快速显示末尾行，再校准精确总行数）。
fn run_log_tail(seq: u64, path: PathBuf, tx: std::sync::mpsc::Sender<LogBgMsg>) {
    match bot_sys::filelog::read_tail_chunks(&path, MAX_LOADED_LINES) {
        Ok(raw) => {
            let lines: Vec<(String, String, String)> = raw
                .iter()
                .filter_map(|line| bot_sys::filelog::parse_line(line))
                .collect();
            let _ = tx.send(LogBgMsg {
                seq,
                kind: LogBgKind::Tail {
                    path: path.clone(),
                    lines,
                },
            });
            // 同一线程紧接着零分配数总行数，保证 Tail 一定先于 Total 到达。
            match bot_sys::filelog::count_lines(&path) {
                Ok(total) => {
                    let _ = tx.send(LogBgMsg {
                        seq,
                        kind: LogBgKind::Total { path, total },
                    });
                }
                Err(e) => {
                    let _ = tx.send(LogBgMsg {
                        seq,
                        kind: LogBgKind::CountError {
                            path,
                            msg: format!("统计总行数失败：{e}"),
                        },
                    });
                }
            }
        }
        Err(e) => {
            let _ = tx.send(LogBgMsg {
                seq,
                kind: LogBgKind::ReadError {
                    path,
                    msg: format!("读取失败：{e}"),
                },
            });
        }
    }
}

/// 后台：扫描目录 → 选中当前文件 → 读尾，分阶段回传。
fn run_log_refresh(
    seq: u64,
    dir: PathBuf,
    current: Option<PathBuf>,
    tx: std::sync::mpsc::Sender<LogBgMsg>,
) {
    let files = bot_sys::filelog::list_files(&dir);
    let sel = current
        .and_then(|cur| files.iter().position(|f| f.path == cur))
        .unwrap_or(0);
    let path = files.get(sel).map(|f| f.path.clone());
    let _ = tx.send(LogBgMsg {
        seq,
        kind: LogBgKind::Files { files, sel },
    });
    if let Some(path) = path {
        run_log_tail(seq, path, tx);
    }
}

/// 多行输出的最后一条非空行（子进程结论用来放进输入页那一行提示里）。
fn last_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .unwrap_or("（无输出）")
        .to_string()
}

/// 手柄进程内代理引导/更新弹窗类型。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProxyGuideModal {
    /// 首次运行或尚未投放代理文件。
    Missing(ServerRegion),
    /// 检测到旧版代理 DLL 或配置不匹配，需要立即更新。
    Outdated(Vec<ServerRegion>),
}

/// 代理投放成功后的重启提示弹窗态。
#[derive(Debug, Clone)]
struct ProxyDeployedModalState {
    /// 已投放成功的目标条目（如 `国际服（eFootball.exe） · I:\...\Win64`）。
    targets: Vec<String>,
    /// 投放时对应服游戏是否正在运行。
    game_running: bool,
    /// 部分成功、部分失败时的失败摘要（`None` 表示全部成功）。
    partial_fail: Option<String>,
}

/// 代理投放/撤回后台任务回传给主线程的结构化结果。
#[derive(Debug, Clone)]
struct PadProxyFeedback {
    bad: bool,
    text: String,
    deployed: Option<ProxyDeployedModalState>,
}

/// 非正常结束弹窗的展示态（含缓存好的 GPUI 纹理，关闭时统一归入 `preview_image_stale` 释放）。
struct AbnormalStopModalState {
    report: abnormal_stop::AbnormalStopReport,
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    frame_size: Option<(u32, u32)>,
    copied: bool,
}

struct ConsoleApp {
    /// 当前页面（正式版的 NavMode，10 个值）。
    mode: NavMode,
    /// 每个页面各自的三级页签索引，下标 = `NavMode::index()`。
    sub_tabs: [usize; 10],
    /// 各开关的运行时覆盖值（配置键 → 当前值）。
    ///
    /// 为什么不直接改 AppConfig：这些开关里有一半（虚拟显示器、作息调度、
    /// 通知推送、局域网监控）在 Rust 配置里还没有字段，是纯前端状态；
    /// 有字段的那一半会同时写回配置，所以覆盖表只负责「当前显示值」。
    toggles: Vec<(&'static str, bool)>,
    region: ServerRegion,
    selected_module: SharedString,
    runtime: RuntimeController,
    logs: logview::History,
    /// 右栏日志列表的滚动位置（`uniform_list` 只渲染可见行，滚动是自己做的）。
    ///
    /// 放在 view 上而不是每次 render 新建：新 handle 每帧归零，
    /// 表现为「一滚就弹回顶部」。
    log_scroll: gpui::UniformListScrollHandle,
    exe_dir: PathBuf,
    settings: Entity<SettingsPage>,
    engine: LocalEngine,
    /// 右栏实时画面（引擎每帧更新）。
    preview: Option<right_panel::PreviewFrame>,
    /// `preview` 已转换好的可渲染图。
    ///
    /// **必须缓存**：`RenderImage::new` 每次都给新 `ImageId`，GPUI 的 sprite atlas
    /// 按 ID 存纹理、只在显式 `Window::drop_image` 时释放。在 `render()` 里现转
    /// 一帧 = 每次重绘多一份整帧纹理且永不回收 —— 这是长跑变卡的根因。
    ///
    /// 新帧到达时才重建；换掉旧图时**必须有 `&mut Window` 才能 `drop_image`**
    /// （见 `set_preview_image`），否则旧纹理仍留在 atlas 里。
    preview_image: Option<std::sync::Arc<gpui::RenderImage>>,
    /// 还没能从 atlas 里摘掉的旧预览图（`set_preview_image` 拿不到 `Window` 时
    /// 先记在这儿，下一次 `render` 里补摘）。不补摘就是显存泄漏。
    preview_image_stale: Vec<std::sync::Arc<gpui::RenderImage>>,
    /// 上一次换预览图的时刻（`self_hwnd_ms` 的单调毫秒）。
    ///
    /// 帧流预览要按 `PreviewIntervalMs` 节流：ticker 是 250ms，配置默认 300ms，
    /// 不自己计时就会错相成「每拍都换」，白白多一轮整帧转换 + 一次纹理上传。
    preview_last_ms: u64,
    /// 本次「DWM 预览不可用」是否已经打过日志。
    ///
    /// 打日志这件事必须去重：`Lost` 是**每拍都会重新判一次**的状态，
    /// 3 秒退避到期后重试失败又是同一条 `Lost`。不去重就是「卡住不动，
    /// 日志一秒四条」，用户关掉游戏后尤其明显（源句柄失效，永远 Lost）。
    /// 一旦回到 `Ok`（画面真的出来了）就复位，下次真坏了才再报。
    dwm_lost_logged: bool,
    /// 最近一次 `tick_dwm_preview` 探到的游戏窗口句柄（0 = 没找到）。
    ///
    /// 帧流预览要靠它判活：没游戏窗口的时候不能起抓帧线程，否则线程建不起来
    /// 又每拍重建，`[Warn] 未找到游戏窗口` 会照样刷屏。
    game_hwnd: isize,
    /// 本次预览开启后是否曾探测到存活的游戏窗口（用于区分「游戏关闭」与「尚未启动」）。
    preview_had_window: bool,
    /// 帧流抓帧线程「起不来」这件事是否已经报过。
    ///
    /// 和 `dwm_lost_logged` 分开记：DWM 那条路只要 `place()` 回 `Ok` 就会把
    /// `dwm_lost_logged` 清掉，而这个失败是独立原因（句柄无效 / WGC 建不起来），
    /// 共用标记会变成「DWM 好了 → 标记清零 → 抓帧失败又刷屏」。
    preview_err_logged: bool,
    /// 场次曲线（Argus 风格的迷你折线图）。
    spark_matches: sparkline::Sparkline,
    /// 用时曲线。
    spark_elapsed: sparkline::Sparkline,
    /// 引擎侧上报的统计（真值来源，不是 UI 自己数的）。
    engine_matches: u64,
    engine_key_matches: u64,
    engine_elapsed: u64,
    /// 盘上待恢复的断点存档（启动时读一次；被消费或过期后清空）。
    checkpoint: Option<checkpoint::Checkpoint>,
    runs: runs::Runs,
    /// 本次会话已恢复的场次基线（只用于展示与存档；引擎自己仍从 0 记账）。
    checkpoint_base_matches: u64,
    checkpoint_base_key_matches: u64,
    /// 本次会话是否配置了跨模块接力（接力会话不存不恢复）。
    session_handoff: bool,
    /// 本次会话实际启动的模块 id（存档只认它，不认当前页签）。
    session_module_id: String,
    session_steam_user: Option<u32>,
    /// 种马购买/技巧培训持久化交易账本快照缓存（避免每帧读盘）。
    stud_ledger: Result<bot_modules::stud::StudLedgerSnapshot, String>,
    /// 环境检测结果（启动算一次，点「重新检测」重算）。
    env: EnvStatus,
    /// 引擎最近上报的界面名（右栏「当前画面」）。
    last_screen: Option<String>,
    /// 深色主题（`--light` 关掉）。
    dark: bool,
    /// 右栏是否展开（挂机页「>` 折叠按钮）。
    right_open: bool,
    /// 设置类页面的右侧栏是否展开（官方默认折叠成窄条，但必须能点开）。
    side_open: bool,
    /// 是否抓取实时预览画面（右栏「开启预览」）。
    preview_on: bool,
    /// 预览专用抓帧线程（引擎没跑时也能看画面）。
    preview_cap: Option<preview::PreviewCapture>,
    /// DWM 缩略图预览（Windows 原生零拷贝）。
    ///
    /// 正式版 `MainWindow.Preview.cs` 先试这条、失败才回退帧流；本版同样。
    /// 与帧流的取舍见 `dwm_preview` 模块文档（尤其第 5 条限制：停靠到屏外时
    /// DWM 不维持合成表面，必须回退）。
    dwm: dwm_preview::PreviewHost,
    /// DWM 是否**此刻真的在接管**这块画面（决定要不要贴帧流图、要不要抓帧）。
    ///
    /// 与 `dwm.is_attached()` 不是一回事：注册成功后源表面仍可能查不到尺寸
    /// （典型：游戏窗口被停靠到屏外），那时 `Placement::Lost` 就要把控制权
    /// 交回帧流，否则画面永远是空白。
    dwm_active: bool,
    /// 本次预览会话里 DWM 是否已经失败过（失败后不每拍重试，避免日志刷屏）。
    dwm_failed: bool,
    /// 上一次尝试重连 DWM 的时刻（`Lost` 之后按秒级重试，不每拍打日志）。
    dwm_retry_ms: u64,
    /// 画面框在客户区里的物理像素矩形（`right_panel` 的 canvas 每帧回填）。
    dwm_rect: std::rc::Rc<std::cell::Cell<Option<dwm_preview::Rect>>>,
    /// 本程序主窗口 HWND（同一个 canvas 回填，用来注册缩略图）。
    self_hwnd: std::rc::Rc<std::cell::Cell<isize>>,
    /// 当前展开着的下拉选择器（`ui::select` 的 key）。同一时刻只允许一个。
    ///
    /// `Popover` 的 open 存在 element state 里，菜单项点击那条路径只有 `&mut App`，
    /// 拿不到 `Entity<PopoverState>`；所以「哪个下拉开着」提升成应用级状态，
    /// 选中项或点外面都写回这里，下一帧 `Popover::open(...)` 自动同步。
    select_open: Option<SharedString>,
    // 输入到预设数值时仍保留编辑框，直到用户主动选取预设。
    stud_editing: std::collections::HashSet<&'static str>,

    /// 可编辑输入框的句柄（`InputState` 需要 window，只能在 `new` 里造）。
    texts: text_fields::TextFields,
    /// 设置页筛选、只看已修改与编辑框定向回填状态。
    settings_tools: settings_tools::SettingsUiState,

    /// 纯 UI 文本（网络页筛选之类，没有配置字段）。
    ui_text: Vec<(&'static str, String)>,

    /// 只影响界面、没有对应配置字段的下拉（OCR 性能档 / 日志过滤 / 镜像选择 …）。
    ///
    /// 这些项在正式版里也是纯前端状态，所以不写进 `AppConfig`；但仍然要能选中、
    /// 要能记住 —— 一个点了没反应的下拉比不存在的下拉更糟。
    picks: Vec<(&'static str, usize)>,

    /// 后台任务（推送 / 更新检查 / 测速）回主线程的日志通道。
    ///
    /// 为什么要有：这些动作都是网络 IO，最长 8 秒（`http::TIMEOUT_MS`）。
    /// 直接在按钮回调里同步发，整个窗口会卡住——用户以为程序死了。
    /// 现在按钮只负责把活丢进线程，结果从这条通道回到 `pump_events`，
    /// 由 ticker 每帧取一次，界面永远不阻塞。
    bg_tx: std::sync::mpsc::Sender<String>,
    bg_rx: std::sync::mpsc::Receiver<String>,

    /// 事件推送状态机（完赛 / 满级 / 警告 / 摘要 → 合并节流 + 每日配额）。
    ///
    /// 它只产出「该发什么」，真发送由 `pump_notify` 丢到后台线程。
    /// 这样免费渠道（Server酱一天 5 条）不会被打爆，也不会给每条事件都
    /// 分配一个线程。
    feed: bot_sys::notify_feed::Feed,
    /// 上次给 `feed` 的 `flush_due` 心跳（毫秒，进程启动起算）。
    feed_tick_ms: u64,
    /// 会话开始时刻，用来算 `feed` 的单调毫秒。`None` = 还没开始过会话。
    feed_start: Option<std::time::Instant>,
    /// 上次已经推过「完赛」的场次数。用差值判断新增了几场——
    /// `stats` 事件是周期上报的，同一场会被多次看到，直接用场次数会重复推。
    feed_last_matches: u64,

    /// 网络页实测延迟：下标对应 `pages::NET_ROWS`，`None` = 无响应。
    ///
    /// 放应用状态而不是页面局部变量：测量是异步的，结果回来时页面函数
    /// 早就返回了，只有存在 `ConsoleApp` 上下一帧才能画出来。
    net_latency: Vec<Option<u32>>,
    /// 这一轮测量是否还在跑（用来禁用按钮 + 显示进度）。
    net_measuring: bool,
    /// 是否已经完整测过至少一轮。
    ///
    /// 与 `net_measuring` 分开：`net_latency` 里 `None` 既可能是「没测过」也可能是
    /// 「测了但无响应」，光看表分不出来，所以单独记一个轮次标记。
    net_done: bool,
    /// 网络测量专用通道：测完一轮把整份延迟表发回来。
    ///
    /// 不复用 `bg_tx`（那是纯文本日志）：延迟表是结构化数据，混进字符串
    /// 再解析回来纯属自找麻烦。分离后两边都简单。
    net_tx: std::sync::mpsc::Sender<Vec<Option<u32>>>,
    net_rx: std::sync::mpsc::Receiver<Vec<Option<u32>>>,
    /// 用户手动添加的监测目标（名称 / 主机 / 是否游戏服）。
    /// 追加在内置清单后面，两者共用同一份延迟表。
    net_extra: Vec<(String, String, bool)>,
    /// 表格里被点中的行（内置 + 自定义统一索引）。
    net_selected: Option<usize>,
    /// 服务器测速表排序列（0=名称 1=IP 2=类型 3=延迟）与方向。
    net_sort_col: usize,
    net_sort_asc: bool,
    /// 可折叠卡片的展开状态表（key → 是否展开；用于单屏紧凑显示）。
    expanded_sections: std::collections::BTreeMap<String, bool>,
    /// 游戏内连接监控（优先 Npcap 抓包 + STUN RTT，未装自动回落系统连接表）。
    ingame_running: bool,
    ingame_gen: u64,
    ingame_stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ingame_snap: bot_sys::npcap::RichInGameUpdate,
    ingame_recent: Vec<bot_sys::npcap::MatchSummary>,
    ingame_tx: std::sync::mpsc::Sender<(u64, bot_sys::npcap::RichInGameUpdate)>,
    ingame_rx: std::sync::mpsc::Receiver<(u64, bot_sys::npcap::RichInGameUpdate)>,
    /// 透明置顶悬浮窗（Pitch Tactical HUD）。
    hud_overlay: bot_sys::overlay::OverlayHost,
    /// 超宽屏与 MPO 优化状态。
    mpo_disabled: bool,
    ultrawide_status: String,
    /// 对战线路（强制 P2P + 更新服 hosts 优选）。
    route_block_tcp: bool,
    route_p2p: bot_sys::netroute::P2pStatus,
    route_hosts: bot_sys::netroute::UpdateHostsStatus,
    route_status: String,
    route_status_bad: bool,
    route_busy: bool,
    route_tx: std::sync::mpsc::Sender<(
        bool,
        String,
        bot_sys::netroute::P2pStatus,
        bot_sys::netroute::UpdateHostsStatus,
    )>,
    route_rx: std::sync::mpsc::Receiver<(
        bool,
        String,
        bot_sys::netroute::P2pStatus,
        bot_sys::netroute::UpdateHostsStatus,
    )>,

    /// 文件夹选择对话框的结果通道。
    ///
    /// `SHBrowseForFolderW` 是**模态对话框**，它内部同样泵 Windows 消息 ——
    /// 在 UI 线程里直接调会重入 gpui 的事件分发（与「快速打开游戏」闪退同一个根因，
    /// 见 `shell_bg` 的注释）。所以放到后台线程弹，结果从这里回主线程。
    /// 只有 `Option<PathBuf>` 一种载荷，用户取消就是 `None`。
    pick_tx: std::sync::mpsc::Sender<Option<std::path::PathBuf>>,
    pick_rx: std::sync::mpsc::Receiver<Option<std::path::PathBuf>>,
    /// 是否已经有一个选择对话框开着（`SHBrowseForFolderW` 是模态的，连点会叠出好几个）。
    pick_pending: bool,

    /// 输入页「投放 / 撤回 / 重新检测」最近一次的结论文案。
    ///
    /// 为什么必须单独存一份：这四个按钮的结论以前**只进 200 行滚动日志**，用户点了按钮
    /// 在输入页上什么也看不到（实机反馈：「只能去日志才知道发生什么」）。现在结论同时
    /// 落到这里，由输入页按钮下方那一行原样显示。
    pad_status: String,
    /// 上面那条结论是不是「失败」（决定显示成黄色警示还是绿色成功）。
    pad_status_bad: bool,
    /// 代理操作的后台结果通道（自举副本 / 提权复制都在后台线程跑，结果从这里回主线程）。
    pad_tx: std::sync::mpsc::Sender<PadProxyFeedback>,
    pad_rx: std::sync::mpsc::Receiver<PadProxyFeedback>,

    /// UI 线程保留最近可用版本，关闭弹窗或下载失败后仍可重试。
    pending_update: Option<bot_sys::update::UpdateInfo>,
    update_dialog: bool,
    installed_notes: Option<release_notes::Installed>,
    release_folds: std::collections::HashSet<usize>,
    startup_check: bool,
    check_rx: Option<std::sync::mpsc::Receiver<bot_sys::update::Check>>,
    hotfix_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    hotfix_status: String,
    /// 更新下载/应用是否进行中（守卫连点）。
    update_busy: bool,
    update_progress: u8,
    /// 更新进度文案（显示在按钮下方）。
    update_status: String,
    /// 更新任务回主线程的通道（进度百分比 + 最终结论文案）。
    update_tx: std::sync::mpsc::Sender<(u8, String)>,
    update_rx: std::sync::mpsc::Receiver<(u8, String)>,

    /// FastGithub 内核下载是否进行中（守卫连点）。
    kernel_busy: bool,
    /// 内核下载的进度/结论文案。
    kernel_status: String,
    /// 内核下载任务回主线程的通道（只走文本，没有百分比进度条）。
    kernel_tx: std::sync::mpsc::Sender<String>,
    kernel_rx: std::sync::mpsc::Receiver<String>,

    /// 国服礼包码库快照、拉取状态与后台通道。
    gift_codes_lib: bot_sys::giftcodes::GiftCodeLibrary,
    gift_codes_busy: bool,
    gift_codes_loaded: bool,
    gift_codes_status: String,
    gift_codes_tx: std::sync::mpsc::Sender<Result<bot_sys::giftcodes::FetchResult, String>>,
    gift_codes_rx: std::sync::mpsc::Receiver<Result<bot_sys::giftcodes::FetchResult, String>>,

    /// 运行日志写盘器（`logs\bot-YYYYMMDD-HHmmss-PID.yml`，格式与正式版逐字一致）。
    ///
    /// 为什么要有：界面那 200 行滚动日志一关程序就没了。用户报「跑了一夜出问题」
    /// 时只有磁盘上的文件能查。`None` = 配置里关了文件日志，或建文件失败（不致命）。
    filelog: Option<bot_sys::FileLogger>,

    /// 日志历史页看到的文件列表（缓存，点「刷新」或启动时重算）。
    log_files: Vec<bot_sys::filelog::LogFileInfo>,
    /// 当前选中的日志文件下标。
    log_sel: usize,
    /// 当前加载的日志尾部（已解析成 time / level / msg 三段）。
    log_lines: Vec<(String, String, String)>,
    /// 日志历史页列表的滚动位置（跨帧保持，否则一滚就弹回顶部）。
    pub(crate) log_page_scroll: gpui::UniformListScrollHandle,
    /// 文件总行数（超过加载上限时界面要说明「只载入末尾 N 行」）。
    log_total: u64,
    /// 日志页底部状态行文案。
    log_status: String,
    /// 日志加载请求序号：每次刷新/切文件递增，后台结果带回来对不上就丢弃。
    log_req_seq: u64,
    /// 日志后台加载的结果通道（结构化分阶段回传，不复用 `bg_tx` 纯文本日志）。
    log_tx: std::sync::mpsc::Sender<LogBgMsg>,
    log_rx: std::sync::mpsc::Receiver<LogBgMsg>,
    /// 诊断包：是否正在生成 / 状态行文案 / 后台回传通道
    feedback_window: Option<gpui::AnyWindowHandle>,
    last_abnormal_summary: Option<String>,
    diag_include_frames: bool,
    diag_busy: bool,
    diag_status: String,
    diag_tx: std::sync::mpsc::Sender<DiagMsg>,
    diag_rx: std::sync::mpsc::Receiver<DiagMsg>,
    /// 是否已经做过首次扫描（启动后第一帧补一次，之后只在点「刷新」时重算）。
    log_loaded: bool,

    /// 全局热键（`WH_KEYBOARD_LL` + `WH_MOUSE_LL` 低级钩子）。
    ///
    /// 放应用状态而不是页面局部：钩子要在整个进程生命周期里活着，页面函数
    /// 每帧都在重建，挂在页面上等于每帧重装一次钩子。
    hotkey: Option<bot_sys::hotkey::HotkeyListener>,
    /// 正在录制哪个热键：`None` = 没在录，`Some(false)` = 主热键，`Some(true)` = 恢复热键。
    hotkey_capture: Option<bool>,
    /// 手柄进程内代理引导/旧版更新弹窗。
    proxy_guide_modal: Option<ProxyGuideModal>,
    /// 代理投放完成后的「请重启游戏生效」模态提示弹窗。
    proxy_deployed_modal: Option<ProxyDeployedModalState>,
    /// 未检测到对应游戏进程等启动拦截提示弹窗（标题, 说明）。
    start_blocked_modal: Option<(String, String)>,
    /// 置顶栏 QQ 群号复制成功后的短暂提示截止时刻。
    qq_copied_until: Option<Instant>,
    /// 左键单击右栏日志弹出的「完整日志详情」弹窗。
    log_detail_modal: Option<logview::Line>,
    /// 右键单击右栏日志弹出的「复制菜单框」：(选中日志, 点击坐标)。
    log_context_menu: Option<(logview::Line, gpui::Point<gpui::Pixels>)>,
    /// 非正常结束流程时弹出的「返回 Bot + 状态帧截图 + 简易判断」弹窗。
    abnormal_stop_modal: Option<AbnormalStopModalState>,
    /// 下一帧 render 时额外调一次 `window.activate_window()`，与 Win32 置顶双保险。
    pending_activate_window: bool,

    /// 退出收尾防重入标记（避免 `shutdown_and_exit` 与 `on_app_quit` 重复执行清理）。
    exiting: bool,

    _quit_sub: Subscription,
}

impl ConsoleApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let (cfg, warning) = AppConfig::load(&exe_dir);
        // 建日志文件之前攒的这些行先按纯文本收着（`boot`），等 `FileLogger`
        // 起来之后一次性补写进文件、再转成带级别的界面行。级别靠正文里
        // 手写的 `[Warn]` 前缀反推 —— 这几行历史文案就带前缀，不改文案。
        let mut boot: Vec<String> = vec![format!("启动 {APP_VERSION} · Ebot-r 正式版")];
        if let Some(w) = warning {
            boot.push(String::from(w));
        }
        // 只留最后两段（`data-beta/config.json`）：完整路径 60+ 字符会把这一行挤成
        // 「配置文件：D:\Efootball…」，而排障要看的是「哪个 profile 的配置」，两段就够。
        let config_path = AppConfig::config_path(&exe_dir);
        let tail = config_path
            .parent()
            .and_then(|p| p.file_name())
            .map(|d| format!("{}/config.json", d.to_string_lossy()))
            .unwrap_or_else(|| config_path.display().to_string());
        boot.push(String::from(format!("配置文件：{tail}")));
        // 权限级别必须写进日志：抓帧失败（0x80070005）与投放失败（os error 5）
        // 都由它决定，用户在群里贴日志时这一行就能定位一半问题。
        // 文案压到一行放得下：右栏一行装不下就会截断，截掉后半句等于没写。
        boot.push(String::from(if bot_sys::shell::is_elevated() {
            "权限：管理员"
        } else {
            "权限：普通用户（抓帧/投放可能失败，请以管理员运行）"
        }));

        // 上次异常退出可能把游戏窗口留在屏幕外（停靠中崩溃/被强杀，来不及 stop()）。
        // 启动时按 parked-window.json 把它拉回来，否则用户会看到「游戏窗口不见了」。
        if let Some(note) = bot_sys::try_restore_from_record(&exe_dir) {
            boot.push(String::from(note));
        }

        // 输入框必须在 cfg 被 `settings` 拿走之前造好（初始文案要读配置）。
        let texts = text_fields::TextFields::build(&cfg, window, cx);

        // 文件日志：建会话文件 + 清旧日志。必须在 `cfg` 被给 `settings` 之前读配置。
        // 失败返回 None（不致命），但要在界面上说清楚，否则用户以为日志在写。
        let filelog = bot_sys::FileLogger::start(
            &exe_dir,
            APP_VERSION,
            cfg.FileLogEnabled,
            bot_sys::LogLevel::parse(&cfg.FileLogLevel),
            cfg.MaxLogFiles,
            cfg.LogRetentionDays,
        );
        // 建文件之前攒的那几条（版本、配置路径）现在补进去，否则日志文件里
        // 只有「会话开始」，看不到这次跑的是哪个配置。
        let mut filelog = filelog;
        if let Some(lg) = filelog.as_mut() {
            for line in boot.iter() {
                let (lv, rest) = logview::split_level_tag(line);
                lg.write(lv.unwrap_or(bot_sys::LogLevel::Info), rest.trim());
            }
        }
        match (&filelog, cfg.FileLogEnabled) {
            (Some(lg), _) => boot.push(String::from(format!(
                "日志文件：{}",
                lg.path().display()
            ))),
            (None, true) => boot.push(String::from(
                "[Warn] 日志文件创建失败（目录不可写？），本次只在界面里留日志",
            )),
            (None, false) => {}
        }

        // 热键配置要在 `cfg` 被 `settings` 拿走之前读出来。
        let hotkey_cfg = cfg.Hotkey.clone();

        // 推送事件层同样要在 `cfg` 被搬走之前造。配置里的合并窗口 / 每日上限 /
        // 摘要间隔只在会话开始时定一次——和正式版一致（改配置「下次开始挂机生效」）。
        let feed = Self::build_feed(&cfg.Notify);

        let settings = cx.new(|cx| SettingsPage::new(cfg, window, cx));
        let (diag_tx, diag_rx) = std::sync::mpsc::channel();
        let _quit_sub = cx.on_app_quit(|this, cx| {
            // 关窗口 / Alt+F4 / Quit 走这条路：
            // 必须按确定性顺序同步收尾（先关 DWM 预览与预览抓帧线程 → 等待引擎线程释放
            // WGC/虚拟手柄/窗口停靠/物理手柄/静音 → 最后兜底 final_cleanup），
            // 绝不能未等引擎线程退出就让主进程直接 ExitProcess 撕裂 WGC/DXGI/手柄清理。
            this.prepare_for_exit(cx);
            async {}
        });

        // 装全局热键。失败不是致命错误：界面上的「暂停 / 继续 / 停止」仍然可用。
        let hotkey = if hotkey_cfg.Enabled {
            let spec = |vk: i32, mods: i32, mouse: bool| bot_sys::hotkey::HotkeySpec::new(vk, mods, mouse);
            match bot_sys::hotkey::HotkeyListener::start(
                spec(hotkey_cfg.VirtualKey, hotkey_cfg.Modifiers, hotkey_cfg.IsMouse),
                spec(
                    hotkey_cfg.ResumeVirtualKey,
                    hotkey_cfg.ResumeModifiers,
                    hotkey_cfg.ResumeIsMouse,
                ),
            ) {
                Some(h) => {
                    boot.push(String::from(format!(
                        "全局热键：暂停/终止 {} · 恢复 {}",
                        hotkey_cfg.display_string(),
                        hotkey_cfg.resume_display_string()
                    )));
                    Some(h)
                }
                None => {
                    boot.push(String::from(
                        "[Warn] 全局热键注册失败（系统拒绝了低级钩子），界面按钮仍可用",
                    ));
                    None
                }
            }
        } else {
            None
        };

        let env = probe_env();
        if !env.game_found {
            boot.push(String::from(
                "[Warn] 未找到 eFootball 游戏窗口，请先启动游戏（无需置顶）",
            ));
        }

        // `--page <alias>[:<sub>]` 直接停在某一页（与正式版 NavKey 深链等价）。
        // 价值：截图回归、QA 复现、开发调试都能脚本化，
        // 不用靠模拟点击（坐标会随窗口位置/DPI 漂移，实测很难稳定）。
        let raw_page = std::env::args()
            .skip_while(|a| a != "--page")
            .nth(1)
            .unwrap_or_default();
        let (mode, sub) = parse_page_deep(&raw_page).unwrap_or((NavMode::Home, 0));
        let mut sub_tabs = [0usize; 10];
        sub_tabs[mode.index()] = sub;
        // `--page game:cn` 显式切国服；`--page game:2` 是国际服第 3 个页签。
        // 之前把「sub > 0」当国服，导致 `game:2` 也跑到国服去，页签和模块对不上。
        let cn_flag = raw_page
            .splitn(2, [':', '/'])
            .nth(1)
            .map(|s| {
                let t = s.trim().to_ascii_lowercase();
                t == "cn" || t == "国服"
            })
            .unwrap_or(false);
        let region = if mode == NavMode::Game && cn_flag {
            ServerRegion::Cn
        } else {
            ServerRegion::Intl
        };
        // 选中模块由页签下标派生：页签就是模块，二者必须同源，
        // 否则「点页签只换高亮、内容不变」。
        let selected_module = nav::game_module_ids(region)
            .get(sub)
            .or_else(|| nav::game_module_ids(region).first())
            .map(|id| SharedString::from(*id))
            .unwrap_or_else(|| SharedString::from(ids::INTL_LEAGUE));

        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        let (net_tx, net_rx) = std::sync::mpsc::channel();
        let (update_tx, update_rx) = std::sync::mpsc::channel();
        let (kernel_tx, kernel_rx) = std::sync::mpsc::channel();
        let (gift_codes_tx, gift_codes_rx) = std::sync::mpsc::channel();
        let gift_cache_path = exe_dir.join("data-beta").join("gift-codes-cache.json");
        let initial_gift_lib = bot_sys::giftcodes::load_local_library(&gift_cache_path)
            .or_else(|_| {
                bot_sys::giftcodes::load_local_library(std::path::Path::new(
                    bot_sys::giftcodes::GIFT_CODES_FILENAME,
                ))
            })
            .unwrap_or_default();
        let (ingame_tx, ingame_rx) = std::sync::mpsc::channel();
        let (route_tx, route_rx) = std::sync::mpsc::channel();
        let (pick_tx, pick_rx) = std::sync::mpsc::channel();
        let (pad_tx, pad_rx) = std::sync::mpsc::channel();
        let (log_tx, log_rx) = std::sync::mpsc::channel();

        let custom_targets_path = exe_dir.join("data-beta").join("network-custom.json");
        let loaded_extra: Vec<(String, String, bool)> =
            bot_sys::servers::load_custom_targets(&custom_targets_path)
                .into_iter()
                .map(|h| (h.clone(), h, false))
                .collect();
        let initial_net_len = bot_sys::servers::seed_servers().len() + loaded_extra.len();
        let mpo_disabled = bot_sys::ultrawide::is_mpo_disabled();
        let installed_notes = release_notes::startup(
            &exe_dir, APP_VERSION, std::env::args().any(|a| a == bot_sys::applier::UPDATED_ARG),
        );

        // 启动时检测已定位的游戏目录中是否存在旧版/不完整的代理 DLL（仅 XInputProxy 后端）：
        // 若存在，立即排队弹出更新提示框（若同时展示了新版本更新日志，等其关闭后顺次弹出）。
        let startup_outdated =
            if settings.read_with(cx, |s, _| s.cfg.Pad.Backend)
                == bot_core::config::PadBackendKind::XInputProxy
            {
                let regions = detect_outdated_proxy_regions();
                if !regions.is_empty() {
                    let names = format_region_list(&regions);
                    boot.push(format!(
                        "[Warn] 检测到 {names} 游戏目录中存在旧版手柄代理 DLL，请尽快点击「立即更新代理文件」升级至最新版"
                    ));
                    Some(ProxyGuideModal::Outdated(regions))
                } else {
                    None
                }
            } else {
                None
            };

        Self {
            mode,
            sub_tabs,
            toggles: Vec::new(),
            region,
            selected_module,
            runtime: RuntimeController::default(),
            logs: boot.into_iter().map(logview::Line::from_text).collect(),
            log_scroll: gpui::UniformListScrollHandle::new(),
            exe_dir: exe_dir.clone(),
            settings,
            texts,
            settings_tools: settings_tools::SettingsUiState::default(),
            ui_text: Vec::new(),
            engine: LocalEngine::new(),
            preview: None,
            preview_image: None,
            preview_image_stale: Vec::new(),
            preview_last_ms: 0,
            dwm_lost_logged: false,
            game_hwnd: 0,
            preview_had_window: false,
            preview_err_logged: false,
            right_open: true,
            side_open: false,
            preview_on: false,
            preview_cap: None,
            dwm: dwm_preview::PreviewHost::new(),
            dwm_active: false,
            dwm_failed: false,
            dwm_retry_ms: 0,
            dwm_rect: std::rc::Rc::new(std::cell::Cell::new(None)),
            self_hwnd: std::rc::Rc::new(std::cell::Cell::new(0isize)),
            select_open: None,
            stud_editing: Default::default(),
            picks: Vec::new(),
            bg_tx,
            bg_rx,
            feed,
            feed_tick_ms: 0,
            feed_start: None,
            feed_last_matches: 0,
            net_latency: vec![None; initial_net_len],
            net_measuring: false,
            net_done: false,
            net_tx,
            net_rx,
            net_extra: loaded_extra,
            net_selected: None,
            net_sort_col: 3,
            net_sort_asc: true,
            expanded_sections: std::collections::BTreeMap::new(),
            ingame_running: false,
            ingame_gen: 0,
            ingame_stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ingame_snap: bot_sys::npcap::RichInGameUpdate::default(),
            ingame_recent: Vec::new(),
            ingame_tx,
            ingame_rx,
            hud_overlay: bot_sys::overlay::OverlayHost::new(),
            mpo_disabled,
            ultrawide_status: String::new(),
            route_block_tcp: false,
            route_p2p: bot_sys::netroute::P2pStatus::default(),
            route_hosts: bot_sys::netroute::UpdateHostsStatus::default(),
            route_status: String::new(),
            route_status_bad: false,
            route_busy: false,
            route_tx,
            route_rx,
            pick_tx,
            pick_rx,
            pick_pending: false,
            pad_status: String::new(),
            pad_status_bad: false,
            pad_tx,
            pad_rx,
            pending_update: None,
            update_dialog: installed_notes.is_some(),
            installed_notes,
            release_folds: Default::default(),
            startup_check: true,
            check_rx: None,
            hotfix_rx: None,
            hotfix_status: "签名词表在下次挂机时加载，本机词表优先".into(),
            update_busy: false,
            update_progress: 0,
            update_status: String::new(),
            update_tx,
            update_rx,
            kernel_busy: false,
            kernel_status: String::new(),
            kernel_tx,
            kernel_rx,
            gift_codes_lib: initial_gift_lib,
            gift_codes_busy: false,
            gift_codes_loaded: false,
            gift_codes_status: "点击「刷新礼包码库」同步云端最新礼包码".to_string(),
            gift_codes_tx,
            gift_codes_rx,
            filelog,
            log_files: Vec::new(),
            log_sel: 0,
            log_lines: Vec::new(),
            log_page_scroll: gpui::UniformListScrollHandle::new(),
            log_total: 0,
            log_status: String::new(),
            log_req_seq: 0,
            log_tx,
            log_rx,
            feedback_window: None,
            last_abnormal_summary: None,
            diag_include_frames: bot_sys::diag::DEFAULT_INCLUDE_FRAMES,
            diag_busy: false,
            diag_status: String::new(),
            diag_tx,
            diag_rx,
            log_loaded: false,
            // 预填几个 0 点：让曲线一开始就有基线可看，
            // 否则空图看起来像「功能没生效」。
            spark_matches: {
                let mut s = sparkline::Sparkline::new(40);
                for _ in 0..8 {
                    s.push(0.0);
                }
                s
            },
            spark_elapsed: {
                let mut s = sparkline::Sparkline::new(40);
                for _ in 0..8 {
                    s.push(0.0);
                }
                s
            },
            engine_matches: 0,
            engine_key_matches: 0,
            engine_elapsed: 0,
            checkpoint: checkpoint::load(&exe_dir),
            runs: runs::Runs::load(&exe_dir),
            checkpoint_base_matches: 0,
            checkpoint_base_key_matches: 0,
            session_handoff: false,
            session_module_id: String::new(),
            session_steam_user: None,
            stud_ledger: bot_modules::stud::ledger::inspect_exe_dir(
                &exe_dir,
                bot_sys::steam_input::active_user(),
                8,
            ),
            env,
            last_screen: None,
            dark: {
                let dark = !std::env::args().any(|a| a == "--light");
                ui::set_dark(dark);
                dark
            },
            hotkey,
            hotkey_capture: None,
            proxy_guide_modal: startup_outdated,
            proxy_deployed_modal: None,
            start_blocked_modal: None,
            qq_copied_until: None,
            log_detail_modal: None,
            log_context_menu: None,
            abnormal_stop_modal: None,
            pending_activate_window: false,
            exiting: false,
            _quit_sub,
        }
    }

    fn selected(&self) -> &'static bot_core::BotModule {
        catalog::find(self.selected_module.as_ref())
            .or_else(|| catalog::scenarios(self.region).next())
            .expect("模块注册表不能为空")
    }

    fn select_first_module(&mut self) {
        if let Some(module) = catalog::scenarios(self.region).next() {
            self.select_module(module.id);
        }
    }

    pub(crate) fn log(&mut self, text: impl Into<SharedString>) {
        // 兼容历史调用点：`self.log("[Warn] 反馈包：…")` 这种把级别写进正文的写法，
        // 级别在这里被认出来并按真实级别落盘/上色，正文里的标签剥掉，不再出现
        // 「[警告] [Warn] 反馈包…」双重前缀。
        let raw = text.into();
        let (tag, rest) = logview::split_level_tag(raw.as_ref());
        let level = tag.unwrap_or(bot_sys::LogLevel::Info);
        self.push_line(level, rest);
    }

    /// 按级别写日志（`Warn`/`Error` 会立即落盘，崩前最后几条不会丢）。
    pub(crate) fn log_at(&mut self, level: bot_sys::LogLevel, text: impl Into<SharedString>) {
        let raw = text.into();
        // 引擎转发的文案里若自带 `[Debug]`/`[Warn]` 前缀，以前缀为准。
        let (tag, rest) = logview::split_level_tag(raw.as_ref());
        let level = tag.unwrap_or(level);
        self.push_line(level, rest);
    }

    /// 落盘 + 上屏的唯一入口。
    ///
    /// 文件保留全量，各界面模式分别缓存可见行。
    fn push_line(&mut self, level: bot_sys::LogLevel, text: &str) {
        let active_mod = bot_core::catalog::find(self.selected_module.as_ref()).map(|m| m.name);
        let formatted = logview::ensure_category_prefix(text, active_mod);
        if let Some(lg) = self.filelog.as_mut() {
            lg.write(level, &formatted);
        }
        self.logs.push(logview::Line::new(level, formatted));
    }

    /// 清空运行日志（右栏「清空」）。
    pub(crate) fn clear_logs(&mut self, cx: &mut Context<Self>) {
        self.logs = logview::History::default();
        self.log_scroll = gpui::UniformListScrollHandle::new();
        cx.notify();
    }

    /// 当前日志全文（右栏「复制」写剪贴板用，按当前「调试 / 正常 / 静默」模式筛选）。
    fn visible_logs(&self) -> &std::collections::VecDeque<logview::Line> {
        let ix = self.pick_ix("pick-rp-filter", logview::LogMode::DEFAULT_IX);
        self.logs.lines(logview::LogMode::from_ix(ix))
    }

    /// 启动挂机：先本地校验（模块合法），再拉起 Rust 引擎并通过管道下发 start。
    ///
    /// 本地校验保留是刻意的：连不上引擎时也要给出「这个模块不能跑」这类明确错误，
    /// 而不是笼统的连接失败。
    fn start(&mut self, cx: &mut Context<Self>) {
        let mid = self.selected_module.to_string();
        self.start_module(&mid, cx);
    }

    /// 按指定模块 id 启动挂机（供主「开始」按钮与「一键测试换人」共用，不强制改当前页签）。
    ///
    /// 这条路**永远不恢复断点**：新会话从 0 开始记账。
    pub(crate) fn start_module(&mut self, target_id: &str, cx: &mut Context<Self>) {
        self.schedule(target_id, false, cx)
    }

    /// 仅在执行记录中主动选择继续时恢复场次。
    pub(crate) fn resume_module(&mut self, target_id: &str, cx: &mut Context<Self>) {
        self.schedule(target_id, true, cx)
    }

    fn start_module_inner(&mut self, target_id: &str, resume: bool, cx: &mut Context<Self>) {
        let Some(target_meta) = bot_core::catalog::find(target_id) else {
            self.log(format!("启动失败：未知模块 {target_id}"));
            cx.notify();
            return;
        };

        // 优先检测对应服的进程内代理是否正确投放（默认/推荐后端为 XInputProxy）：
        // 若检测到旧版 DLL/损坏配置，弹窗要求更新；若未投放，弹窗「首次运行需添加进程代理文件」。
        let pre_cfg = self.settings.read_with(cx, |s, _| s.cfg.clone());
        if target_meta.server == ServerRegion::Intl && !pre_cfg.DryRun {
            self.env.steam_override = bot_sys::steam_input::active_override();
            if self.env.steam_override == Some(true) {
                self.log(format!("[Warn] {}", bot_sys::steam_input::OVERRIDE_NOTICE));
            }
        }
        if pre_cfg.Pad.Backend == bot_core::config::PadBackendKind::XInputProxy {
            let (proxy_ok, dir) = check_server_proxy(target_meta.server);
            if !proxy_ok {
                self.env = probe_env();
                let srv = if target_meta.server == ServerRegion::Cn {
                    "国服"
                } else {
                    "国际服"
                };
                let p = bot_sys::gamepath::profile(target_meta.server != ServerRegion::Cn);
                let is_outdated = dir
                    .as_deref()
                    .is_some_and(|d| bot_sys::proxy::inspect_proxy(d, p.game_exe_name).needs_update());
                if is_outdated {
                    self.log(format!(
                        "[Warn] 启动前检测：{srv}游戏目录中的代理文件为旧版本或配置不匹配，已弹窗提示更新并跳转至「设置 → 手柄与输入」"
                    ));
                    self.goto_settings_tab(2, cx);
                    self.proxy_guide_modal =
                        Some(ProxyGuideModal::Outdated(vec![target_meta.server]));
                } else {
                    self.log(format!(
                        "[Warn] 启动前检测：{srv}尚未投放进程内代理文件（xinput1_3.dll / xinput1_4.dll），已自动跳转至「设置 → 手柄与输入」"
                    ));
                    self.goto_settings_tab(2, cx);
                    self.proxy_guide_modal = Some(ProxyGuideModal::Missing(target_meta.server));
                }
                cx.notify();
                return;
            }
        }

        if let Err(err) = self.runtime.start(target_id, None) {
            self.log(format!("启动失败：{err}"));
            cx.notify();
            return;
        }

        let module_id = target_meta.id.to_string();
        let module_name = target_meta.name;
        let module_region = target_meta.server;

        // 每次新会话启动前都必须收掉上一次遗留的引擎线程并重建：
        // 引擎线程内部在启动时固化了模块状态机（`BrainAdapter`）、`AppConfig` 快照、
        // 游戏窗口句柄 `hwnd` 以及手柄/视觉实例。若复用旧线程，切换模块、修改配置或
        // 后补启动游戏都会继续沿用第一次启动时的旧状态。
        if self.engine.is_connected() {
            self.engine.send(Msg::cmd_stop());
            self.engine.shutdown();
            for line in self.engine.drain_log() {
                self.log(line);
            }
        }

        let cfg = pre_cfg;
        let found_hwnd = find_game_window_for(Some(module_region));
        let other = if module_region == ServerRegion::Cn { ServerRegion::Intl } else { ServerRegion::Cn };
        let wrong_region_running = found_hwnd.is_none() && find_game_window_for(Some(other)).is_some();

        if found_hwnd.is_none() {
            let want_srv = if module_region == ServerRegion::Cn {
                "国服"
            } else {
                "国际服"
            };
            let other_srv = if module_region == ServerRegion::Cn {
                "国际服"
            } else {
                "国服"
            };
            let (title, detail) = if wrong_region_running {
                (
                    format!("未检测到{want_srv}游戏进程"),
                    format!(
                        "当前选择的是「{want_srv}」模块，但检测到正在运行的是「{other_srv}」客户端，已停止本次启动。请切换顶部服务器页签，或先启动{want_srv}游戏后再试。"
                    ),
                )
            } else if cfg.AutoLaunchGame {
                (
                    format!("未检测到{want_srv}游戏进程"),
                    format!(
                        "未检测到运行中的{want_srv}游戏进程（尝试自动拉起后仍未出现窗口），已停止本次启动。请手动启动{want_srv}游戏后再试。"
                    ),
                )
            } else {
                (
                    format!("未检测到{want_srv}游戏进程"),
                    format!(
                        "未检测到运行中的{want_srv}游戏进程，已停止本次启动。请先启动{want_srv}游戏（或在设置中开启「自动启动游戏」）后再试。"
                    ),
                )
            };
            self.log(format!("[Warn] {title}：{detail}"));
            self.start_blocked_modal = Some((title, detail));
            let _ = self.runtime.stop();
            cx.notify();
            return;
        }

        let region = if module_region == ServerRegion::Cn { "cn" } else { "intl" };
        match hotfix::activate(&self.data_dir(), region) {
            Ok(note) => self.log(format!("[Info] {note}")),
            Err(e) => self.log(format!("[Warn] 本地纠错词表加载失败：{e}")),
        }

        if let Some(h) = found_hwnd {
            if bot_sys::winpos::restore_if_minimized(h) {
                self.log("[Info] 检测到游戏窗口处于最小化状态，已自动还原后再启动后台挂机");
                std::thread::sleep(Duration::from_millis(250));
            }
        }

        let plan = plan_io(found_hwnd);
        let hwnd = plan.hwnd;
        let real = plan.real;

        // 没找到游戏窗口 → 演练模式，必须明确告知。
        for w in &plan.warnings {
            self.log(*w);
        }
        if real && cfg.DryRun {
            self.log("[Info] 影子模式（DryRun）已开启：真实抓帧与识别照常运行，仅拦截手柄输出");
        }

        let mut opts = StartOptions::from_config(&cfg, real, hwnd)
            .with_module(target_meta.id);
        // 接力目标由 `with_module` 按模块挑好；配了接力就不允许断点续挂。
        if self.runs.queued {
            opts = opts.for_queue();
        }
        let handoff_cfg = opts.handoff_target.is_some() || self.runs.queued;

        // 续挂校验失败时取消启动，避免意外从零开始。
        //
        // 校验放在引擎启动之前：任何一条不满足都不该先拉起引擎再反悔。
        // 真正的「消费存档」放到引擎就绪之后 —— 启动失败时存档必须还在盘上，
        // 而消费失败时必须整体放弃本次恢复（否则同一批场次会被记两次）。
        let steam_user = if target_meta.server == ServerRegion::Intl {
            bot_sys::steam_input::active_user()
        } else { None };
        if self.runs.queued && target_meta.server == ServerRegion::Intl {
            if self.runs.book.steam_user.is_none() && self.runs.book.cursor == 0 {
                self.runs.book.steam_user = steam_user;
            }
            if let Err(e) = checkpoint::verify_owner(target_meta.id, self.runs.book.steam_user, steam_user) {
                self.log(format!("[Warn] 队列已暂停：{e}"));
                let _ = self.runtime.stop();
                cx.notify();
                return;
            }
        }
        if matches!(
            target_meta.id,
            bot_core::catalog::ids::INTL_STUD_BUY | bot_core::catalog::ids::INTL_STUD_TRAIN
        ) {
            self.refresh_stud_ledger();
            match &self.stud_ledger {
                Err(e) => {
                    self.log(format!("[Error] 种马交易账本异常，已阻止启动：{e}"));
                    let _ = self.runtime.stop();
                    cx.notify();
                    return;
                }
                Ok(snap) if !snap.pending.is_empty() => {
                    let first = &snap.pending[0];
                    self.log(format!(
                        "[Warn] 存在 {} 笔未核对的种马交易（{} / {} / {}），请先在游戏内核对并在下方确认解除后再启动",
                        snap.pending.len(),
                        first.kind.label(),
                        first.detail,
                        first.id
                    ));
                    let _ = self.runtime.stop();
                    cx.notify();
                    return;
                }
                Ok(_) => {}
            }
        }
        let mut resume_base: Option<(u64, u64)> = None;
        if resume {
            let now = checkpoint::now_unix();
            match self.checkpoint.as_ref() {
                Some(cp) => {
                    match checkpoint::verify_owner(target_meta.id, cp.steam_user, steam_user)
                        .and_then(|_| checkpoint::check_resume(
                        cp,
                        target_meta.id,
                        now,
                        handoff_cfg,
                    )) {
                        Ok(()) => resume_base = Some((cp.matches_done, cp.key_matches)),
                        Err(e) => {
                            self.log(format!("[Warn] 断点续挂已取消：{e}"));
                        }
                    }
                }
                None => self.log("[Warn] 没有可用的断点存档，已取消启动"),
            }
            // 上限已经被基线吃满时不恢复：`0` 在引擎里是「无限」，
            // 把上限扣成 0 会变成再跑一整轮，直接多跑。
            if let Some((base_m, base_k)) = resume_base {
                let cap = opts.limits.matches;
                let key_cap = opts.limits.key_matches;
                if !opts.apply_resume_baseline(base_m, base_k) {
                    self.log(format!(
                        "[Warn] 断点续挂已取消：存档场次已达上限（{base_m}/{cap}，关键 {base_k}/{key_cap}）"
                    ));
                    resume_base = None;
                }
            }
            if resume_base.is_none() {
                let _ = self.runtime.stop();
                cx.notify();
                return;
            }
        }

        let target_matches = opts.limits.matches;
        let ok = self.engine.start(opts);
        for line in self.engine.drain_log() {
            self.log(line);
        }
        if !ok {
            let reason = match self.engine.state() {
                engine_host::HostState::Failed(r) => r.clone(),
                other => other.label().to_string(),
            };
            self.log(format!("引擎未就绪：{reason}"));
            let _ = self.runtime.stop();
            cx.notify();
            return;
        }

        // 引擎已就绪 → 现在才消费存档。消费不掉就整体放弃本次恢复：
        // 存档还留在盘上，再启动一次就会把同一批场次重复记账。
        let mut base_matches = 0u64;
        let mut base_key = 0u64;
        if let Some((m, k)) = resume_base {
            let cp = self.checkpoint.clone().expect("上面已确认存档存在");
            match checkpoint::consume_then_check(
                &self.exe_dir,
                &cp,
                target_meta.id,
                checkpoint::now_unix(),
                handoff_cfg,
                bot_sys::steam_input::active_user(),
            ) {
                Ok(()) => {
                    base_matches = m;
                    base_key = k;
                    self.checkpoint = None;
                    self.log(format!(
                        "[Info] 断点续挂：已恢复 {} 场（关键 {}）为基线，本次上限按剩余数执行；不恢复任何导航或按键状态",
                        m, k
                    ));
                }
                Err(e) => {
                    self.log(format!("[Warn] 断点续挂失败：{e}；已停止本次启动，存档保持原样"));
                    self.engine.send(Msg::cmd_stop());
                    self.engine.shutdown();
                    let _ = self.runtime.stop();
                    cx.notify();
                    return;
                }
            }
        }

        if self.engine.send(Msg::cmd_start(&module_id)) {
            self.runtime.mark_running();
            self.session_module_id = module_id.clone();
            self.session_steam_user = steam_user;
            self.engine_matches = 0;
            self.engine_key_matches = 0;
            self.session_handoff = handoff_cfg;
            self.checkpoint_base_matches = base_matches;
            self.checkpoint_base_key_matches = base_key;
            self.engine_elapsed = 0;
            self.runs.target_matches = target_matches;
            self.feed_last_matches = 0;
            self.begin_record();
            if resume { self.persist_checkpoint(); }
            self.log(format!("已下发启动：{module_name}（{module_id}）"));
            // 开始挂机就自动开实时画面（对齐正式版 `MainWindow.xaml.cs:445`
            // 的 `AutoOpenPreview()`）。挂机时用户最需要看的就是"它现在在干嘛"，
            // 还要手动点一次「开启预览」属于多余一步。
            if !self.preview_on {
                self.toggle_preview(cx);
            }
            // 推送会话开始：清掉上一次的积压、摘要计时归零。
            // 配置在这里重读一次——用户在设置页改了 Webhook 后直接开跑，
            // 不该还要重启程序才生效（正式版是启动时快照，这里更宽松）。
            self.feed = Self::build_feed(&self.cfg(cx).Notify);
            self.feed_start = Some(std::time::Instant::now());
            self.feed_tick_ms = 0;
            self.feed.session_start(self.feed_moment());
        } else {
            self.log("命令下发失败：引擎线程不可用");
            if let Some((matches_done, key_matches)) = resume_base {
                let cp = checkpoint::Checkpoint {
                    steam_user,
                    module_id: module_id.clone(), matches_done, key_matches,
                    saved_at_unix: checkpoint::now_unix(),
                };
                if let Err(e) = checkpoint::save(&self.exe_dir, &cp) {
                    self.log(format!("[Warn] 恢复存档失败：{e}"));
                }
                self.checkpoint = Some(cp);
            }
            let _ = self.runtime.stop();
        }
        cx.notify();
    }

    fn pause_or_resume(&mut self, cx: &mut Context<Self>) {
        let pausing = self.runtime.snapshot().state == RunState::Running;
        let result = if pausing {
            self.runtime.pause()
        } else {
            self.runtime.resume()
        };
        match result {
            Ok(()) => {
                // 真发命令；失败要让用户看见，不是改个枚举了事
                if self.engine.send(Msg::cmd_pause(pausing)) {
                    self.log(if pausing { "已下发暂停" } else { "已下发继续" });
                } else {
                    self.log("命令下发失败：管道已断开");
                }
            }
            Err(err) => self.log(format!("状态切换失败：{err}")),
        }
        cx.notify();
    }

    /// 把当前实际完成场次落盘成断点存档。
    ///
    /// **每场进度变化都写**：进程崩溃时盘上必须已经有最近一场的断点，
    /// 否则崩溃后只能从 0 开始，之前跑的都白跑。
    /// 只在安全场次模块、无接力、且确实跑过场次时才写。
    fn persist_checkpoint(&mut self) {
        if self.session_module_id.is_empty() {
            return;
        }
        if !checkpoint::should_save(&self.session_module_id, self.session_handoff) {
            return;
        }
        let total = checkpoint::total(self.checkpoint_base_matches, self.engine_matches);
        let total_key = checkpoint::total(self.checkpoint_base_key_matches, self.engine_key_matches);
        if total == 0 {
            // 一场都没跑完就没有断点可存（写了也是 0 场，续挂没有意义）。
            return;
        }
        if checkpoint::verify_owner(&self.session_module_id, self.session_steam_user,
            bot_sys::steam_input::active_user()).is_err() {
            self.log("[Warn] Steam 账号未核实，未覆盖断点进度");
            return;
        }
        let cp = checkpoint::Checkpoint {
            steam_user: self.session_steam_user,
            module_id: self.session_module_id.clone(),
            matches_done: total,
            key_matches: total_key,
            saved_at_unix: checkpoint::now_unix(),
        };
        match checkpoint::save(&self.exe_dir, &cp) {
            Ok(()) => {
                self.checkpoint = Some(cp);
            }
            Err(e) => self.log(format!("[Warn] 断点存档写入失败：{e}")),
        }
    }

    fn refresh_stud_ledger(&mut self) {
        self.stud_ledger = bot_modules::stud::ledger::inspect_exe_dir(
            &self.exe_dir,
            bot_sys::steam_input::active_user(),
            8,
        );
    }

    fn reconcile_stud_ledger(
        &mut self,
        resolution: bot_modules::stud::ReconcileOutcome,
        cx: &mut Context<Self>,
    ) {
        let rev = self.stud_ledger.as_ref().ok().map(|s| s.revision);
        match bot_modules::stud::ledger::reconcile_all_in_exe_dir(
            &self.exe_dir,
            bot_sys::steam_input::active_user(),
            rev,
            resolution,
            None,
        ) {
            Ok(n) => {
                self.log(format!(
                    "[Info] 已人工核对并解除 {n} 笔种马未决交易（{}）",
                    resolution.label()
                ));
            }
            Err(e) => {
                self.log(format!("[Warn] 解除种马未核对交易失败：{e}"));
            }
        }
        self.refresh_stud_ledger();
        cx.notify();
    }

    fn quarantine_stud_ledger(&mut self, cx: &mut Context<Self>) {
        match bot_modules::stud::ledger::quarantine_corrupted_in_exe_dir(&self.exe_dir) {
            Ok(Some(path)) => {
                self.log(format!(
                    "[Info] 已隔离损坏的种马交易账本至 {}",
                    path.display()
                ));
            }
            Ok(None) => self.log("[Info] 未发现损坏的种马交易账本"),
            Err(e) => self.log(format!("[Warn] 隔离种马交易账本失败：{e}")),
        }
        self.refresh_stud_ledger();
        cx.notify();
    }

    fn render_stud_ledger_card(&self, cx: &Context<Self>) -> AnyElement {
        match &self.stud_ledger {
            Err(err) => v_flex()
                .mt(px(10.))
                .p(px(12.))
                .gap(px(8.))
                .rounded(px(ui::R_MD))
                .border_1()
                .border_color(ui::c(ui::DANGER))
                .bg(ui::c(ui::BG_CARD))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::c(ui::DANGER))
                        .child("种马交易记录异常，已停机保护"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(ui::c(ui::TEXT))
                        .child(err.clone()),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(ui::clickable(
                            ui::btn_sm_outline("已核对游戏内结果 · 隔离损坏账本"),
                            "stud-ledger-quarantine",
                            cx,
                            |me, cx| me.quarantine_stud_ledger(cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_sm_outline("刷新账本"),
                            "stud-ledger-refresh-err",
                            cx,
                            |me, cx| {
                                me.refresh_stud_ledger();
                                cx.notify();
                            },
                        )),
                )
                .into_any_element(),
            Ok(snap) if !snap.pending.is_empty() => {
                let mut box_el = v_flex()
                    .mt(px(10.))
                    .p(px(12.))
                    .gap(px(6.))
                    .rounded(px(ui::R_MD))
                    .border_1()
                    .border_color(ui::c(ui::WARN))
                    .bg(ui::c(ui::BG_CARD))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::c(ui::WARN))
                            .child(format!(
                                "存在 {} 笔未核对交易（已禁止自动重复提交）",
                                snap.pending.len()
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(ui::c(ui::TEXT_MUTED))
                            .child("异常退出前曾发出购买/培训确认，请先在游戏内确认是否已扣费或耗卡，再点下方按钮解除拦截："),
                    );
                for rec in snap.pending.iter().take(3) {
                    box_el = box_el.child(
                        div()
                            .text_size(px(12.))
                            .text_color(ui::c(ui::TEXT))
                            .child(format!(
                                "• {} · {} · {}（{}）",
                                rec.kind.label(),
                                rec.detail,
                                rec.receipt.label(),
                                rec.id
                            )),
                    );
                }
                box_el
                    .child(
                        h_flex()
                            .mt(px(4.))
                            .gap(px(8.))
                            .flex_wrap()
                            .child(ui::clickable(
                                ui::btn_sm_outline("游戏内已生效 · 解除拦截"),
                                "stud-ledger-confirmed",
                                cx,
                                |me, cx| {
                                    me.reconcile_stud_ledger(
                                        bot_modules::stud::ReconcileOutcome::ConfirmedInGame,
                                        cx,
                                    )
                                },
                            ))
                            .child(ui::clickable(
                                ui::btn_sm_outline("游戏内未生效 · 解除拦截"),
                                "stud-ledger-not-exec",
                                cx,
                                |me, cx| {
                                    me.reconcile_stud_ledger(
                                        bot_modules::stud::ReconcileOutcome::NotExecutedInGame,
                                        cx,
                                    )
                                },
                            ))
                            .child(ui::clickable(
                                ui::btn_sm_outline("刷新"),
                                "stud-ledger-refresh",
                                cx,
                                |me, cx| {
                                    me.refresh_stud_ledger();
                                    cx.notify();
                                },
                            )),
                    )
                    .into_any_element()
            }
            Ok(snap) => {
                if let Some(last) = snap.recent.first() {
                    let detail = last.outcome.as_deref().unwrap_or(&last.detail);
                    div()
                        .mt(px(6.))
                        .text_size(px(11.5))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child(format!(
                            "交易记录正常 · 最近：{} · {}（{}）",
                            last.kind.label(),
                            last.status.label(),
                            detail
                        ))
                        .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
        }
    }

    /// 正常跑完（达到场次上限等正常收尾）时清档：目标已经达成，
    /// 留着旧断点只会在下次启动时被误当成「还没跑完」。
    fn clear_checkpoint_on_complete(&mut self) {
        if !checkpoint::should_save(&self.session_module_id, self.session_handoff) {
            return;
        }
        match checkpoint::clear(&self.exe_dir) {
            Ok(()) => {
                if self.checkpoint.take().is_some() {
                    self.log("[Info] 本次已正常跑完，断点存档已清除");
                }
            }
            Err(e) => self.log(format!("[Warn] {e}")),
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.runs.pending.take().is_some() {
            self.runs.queued = false;
            self.log("[Info] 已取消启动");
            cx.notify();
            return;
        }
        self.finish_record(runs::End::Manual, "用户手动停止");
        self.persist_config(cx);
        // 手动停止也是一次中断：先把当前进度落盘，再收尾。
        self.persist_checkpoint();
        // 先收推送层：积压直接丢弃（停止摘要本身会带总场次，
        // 明细在用户已经关掉程序后再炸一串推送是反效果）。
        self.feed.session_stop();
        // 先注销 GUI 线程的 DWM 原生缩略图，再通知引擎线程收尾，
        // 避免 DwmUnregisterThumbnail 与引擎线程的 WGC 释放/窗口还原并发争抢游戏 HWND。
        self.close_preview(None);
        match self.runtime.stop() {
            Ok(()) => {
                if self.engine.is_connected() {
                    let _ = self.engine.send(Msg::cmd_stop());
                    self.engine.shutdown();
                    for line in self.engine.drain_log() {
                        self.log(line);
                    }
                    self.log("已停止挂机并释放会话资源");
                } else {
                    self.log("已停止（引擎未连接）");
                }
            }
            Err(err) => self.log(format!("停止失败：{err}")),
        }
        cx.notify();
    }

    /// 消费引擎事件。每帧调用（ticker 驱动），非阻塞。
    ///
    /// 这里是「后端连上了没有」的唯一真相来源：
    /// worker 发的 log/stats/stopped/exited 都从这里进 UI。
    fn pump_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;

        for line in self.engine.drain_log() {
            if let Some(code) = extract_redeemed_gift_code(&line) {
                self.mark_gift_code_redeemed(&code, cx);
            }
            self.log(line);
            changed = true;
        }

        // 后台任务（推送 / 更新检查 / 测速）的结果。
        while let Ok(line) = self.bg_rx.try_recv() {
            self.log(line);
            changed = true;
        }

        // 后台文件夹选择对话框的结果（`pad_pick_dir` 丢出去的那个）。
        while let Ok(picked) = self.pick_rx.try_recv() {
            self.finish_pick_dir(picked, cx);
            changed = true;
        }

        // 代理投放/撤回经 %TEMP% 副本或 UAC 的最终结论（输入页按钮下面那行）。
        while let Ok(fb) = self.pad_rx.try_recv() {
            self.set_pad_status(fb.bad, fb.text, cx);
            if let Some(modal) = fb.deployed {
                self.proxy_deployed_modal = Some(modal);
            }
            changed = true;
        }

        // 内核下载的进度/结论。内核只走文本通道：38 MB 包没有可展示的稳定百分比
        // （镜像可能不给 Content-Length），硬编进度条反而会卡在 0% 让人以为死了。
        while let Ok(text) = self.kernel_rx.try_recv() {
            let done = text.starts_with("[OK]") || text.starts_with("[Error]");
            self.kernel_status = text;
            if done {
                self.kernel_busy = false;
                self.log(self.kernel_status.clone());
            }
            changed = true;
        }

        // 国服礼包码库后台拉取结果
        while let Ok(res) = self.gift_codes_rx.try_recv() {
            self.gift_codes_busy = false;
            self.gift_codes_loaded = true;
            match res {
                Ok(fetched) => {
                    let count = fetched.library.codes.len();
                    let updated = if fetched.library.updated_at.is_empty() {
                        "未知日期".to_string()
                    } else {
                        fetched.library.updated_at.clone()
                    };
                    self.gift_codes_lib = fetched.library;
                    self.gift_codes_status = if fetched.from_cache {
                        format!("{}（共 {} 个，更新于 {}）", fetched.source, count, updated)
                    } else {
                        format!("已同步 {}（共 {} 个，更新于 {}）", fetched.source, count, updated)
                    };
                }
                Err(err) => {
                    self.gift_codes_status = format!("同步失败：{err}");
                }
            }
            changed = true;
        }
        if self.selected_module.as_ref() == bot_core::catalog::ids::CN_GIFT_CODE
            && !self.gift_codes_loaded
            && !self.gift_codes_busy
        {
            self.refresh_gift_codes(cx);
        }

        if std::mem::take(&mut self.startup_check) && self.cfg(cx).Update.CheckOnStartup {
            self.check_update(cx);
        }
        if let Some(result) = self.hotfix_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err("同步线程已退出".into())),
        }) {
            self.hotfix_rx = None;
            self.hotfix_status = result.unwrap_or_else(|e| format!("词表未更新，沿用本机版本（{e}）"));
            self.log(format!("[Info] {}", self.hotfix_status));
            changed = true;
        }
        if let Some(result) = self.check_rx.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(check) => Some(check),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(bot_sys::update::Check::Error("检查线程已退出".into())),
        }) {
            self.check_rx = None;
            self.update_status = match result {
                bot_sys::update::Check::Available(info) => {
                    let message = format!("发现新版本 v{}，清单已验签", info.version);
                    self.pending_update = Some(info);
                    message
                }
                bot_sys::update::Check::UpToDate(msg) => {
                    self.pending_update = None;
                    msg
                }
                bot_sys::update::Check::Error(err) => format!("检查更新失败：{err}"),
            };
            self.log(self.update_status.clone());
            changed = true;
        }

        // 更新下载/应用的进度与结论。进度走单独通道，避免每 256 KB 都刷一行日志。
        // 约定：百分比 100 = 结束（成功或失败都已写过日志），255 = 交换完成、本进程该退了。
        while let Ok((pct, text)) = self.update_rx.try_recv() {
            self.update_progress = pct.min(100);
            self.update_status = text;
            if pct == 255 {
                // 新版本已经就位并启动了。这里必须自己走正常退出（存配置 → 停引擎 →
                // 恢复手柄），不能 taskkill：引擎可能正写着配置，手柄还处在接管态。
                self.log(self.update_status.clone());
                self.update_busy = false;
                self.shutdown_and_exit(cx);
                return;
            }
            if pct >= 100 {
                self.update_busy = false;
                self.log(self.update_status.clone());
            }
            changed = true;
        }

        // 全局热键：低级钩子的回调在专用线程里，事件从这里回到界面线程。
        while let Some(ev) = self.hotkey.as_ref().and_then(|h| h.poll()) {
            changed = true;
            match ev {
                bot_sys::hotkey::HotkeyEvent::Captured(spec) => {
                    let which = self.hotkey_capture.take();
                    // Esc 当取消：给用户留一条退出录制的路，否则一进录制就必须绑个键。
                    if !spec.is_mouse && spec.vk == 0x1B {
                        self.log("[Info] 已取消热键录制");
                        continue;
                    }
                    let apply = |c: &mut AppConfig| {
                        let (vk, mods, mouse) = (spec.vk, spec.modifiers, spec.is_mouse);
                        if which == Some(true) {
                            c.Hotkey.ResumeVirtualKey = vk;
                            c.Hotkey.ResumeModifiers = mods;
                            c.Hotkey.ResumeIsMouse = mouse;
                        } else {
                            c.Hotkey.VirtualKey = vk;
                            c.Hotkey.Modifiers = mods;
                            c.Hotkey.IsMouse = mouse;
                        }
                    };
                    self.set_cfg(cx, apply);
                    let cfg = self.cfg(cx);
                    let shown = if which == Some(true) {
                        cfg.Hotkey.resume_display_string()
                    } else {
                        cfg.Hotkey.display_string()
                    };
                    self.log(format!(
                        "[Info] 已记录热键：{shown}（重新挂机后生效）"
                    ));
                    // 规格变了要重新装钩子：全局原子量虽然立刻生效，
                    // 但用户看不到任何反馈，重装一次顺便把结果写进日志。
                    self.hotkey_reload(cx);
                }
                bot_sys::hotkey::HotkeyEvent::PauseStop => {
                    let state = self.runtime.snapshot().state;
                    match state {
                        RunState::Running => self.pause_or_resume(cx),
                        RunState::Paused => self.stop(cx),
                        // 没在挂机时按热键不能「什么都不发生」—— 用户会以为热键坏了。
                        _ => self.log("[Info] 热键已响应，但当前没有在挂机"),
                    }
                }
                bot_sys::hotkey::HotkeyEvent::Resume => {
                    let state = self.runtime.snapshot().state;
                    if state == RunState::Paused {
                        self.pause_or_resume(cx);
                    } else {
                        self.log("[Info] 恢复热键已响应，但当前没有暂停");
                    }
                }
            }
        }
        // 网络测量的结构化结果。
        while let Ok(table) = self.net_rx.try_recv() {
            self.net_latency = table;
            self.net_measuring = false;
            self.net_done = true;
            changed = true;
        }
        // 游戏内连接监控的 1Hz Npcap / 回落快照（按会话世代号隔离，避免启停竞态覆盖）。
        while let Ok((gen_id, mut snap)) = self.ingame_rx.try_recv() {
            if let Some(summary) = snap.new_match_summary.take() {
                self.log(format!("[Info] [本场网络] {}", summary.line));
                self.ingame_recent.insert(0, summary);
                if self.ingame_recent.len() > 10 {
                    self.ingame_recent.truncate(10);
                }
                changed = true;
            }
            if !self.ingame_running || gen_id != self.ingame_gen {
                continue;
            }
            self.hud_overlay.update(bot_sys::overlay::HudSnapshot {
                delay_ms: snap.delay_ms,
                delay_source: snap.delay_source.clone(),
                loss_pct: snap.loss_pct,
                region: snap.region.clone(),
                up_pps: snap.up_pps,
                down_pps: snap.down_pps,
                state: snap.state.clone(),
            });
            self.ingame_snap = snap;
            changed = true;
        }
        // 对战线路（强制 P2P / 更新服 hosts）后台执行结果。
        while let Ok((ok, msg, p2p, hosts)) = self.route_rx.try_recv() {
            self.route_busy = false;
            self.route_p2p = p2p;
            self.route_hosts = hosts;
            self.route_status_bad = !ok;
            self.route_status = msg.clone();
            if !msg.is_empty() {
                self.log(if ok {
                    format!("[Success] [对战线路] {msg}")
                } else {
                    format!("[Warn] [对战线路] {msg}")
                });
            }
            changed = true;
        }

        // 日志历史页后台加载结果：序号过期（用户已切文件/刷新）直接丢弃。
        while let Ok(msg) = self.log_rx.try_recv() {
            if msg.seq != self.log_req_seq {
                continue;
            }
            self.apply_log_msg(msg);
            changed = true;
        }

        // 诊断包：进度更新状态行，完成写日志并弹提示。
        while let Ok(msg) = self.diag_rx.try_recv() {
            match msg {
                DiagMsg::Progress(step) => {
                    self.diag_status = step;
                }
                DiagMsg::Done(result) => {
                    self.diag_busy = false;
                    match result {
                        Ok(rep) => {
                            self.diag_status = if rep.zipped {
                                format!("完成 · {:.2} MB · {}", rep.path.metadata().map_or(0, |m| m.len()) as f64 / 1_000_000., rep.path.display())
                            } else {
                                format!("打包失败，报告目录：{}", rep.path.display())
                            };
                            self.log(if rep.zipped {
                                format!("[Info] 诊断报告已生成：{}", rep.path.display())
                            } else {
                                format!("[Warn] 诊断包未能压缩，报告在：{}", rep.path.display())
                            });
                            for w in &rep.warnings {
                                self.log(format!("[Warn] 反馈包：{w}"));
                            }
                        }
                        Err(e) => {
                            self.diag_status = format!("生成失败：{e}");
                            self.log(format!("[Error] 生成诊断报告失败：{e}"));
                        }
                    }
                }
            }
            changed = true;
        }

        // 首次进「日志历史」时扫一次目录。
        //
        // 为什么放在这里而不是页面函数里：页面函数拿的是 `&ConsoleApp`，
        // 只读；而扫描要写 `log_files` / `log_lines`。放在 ticker 里能拿到 `&mut self`，
        // 又正好每帧都跑，切页即生效。
        if self.mode == NavMode::LogViewer {
            if !self.log_loaded {
                self.log_loaded = true;
                self.refresh_log_files(cx);
                changed = true;
            }
        } else {
            // 离开时复位：再进来要重新扫，否则新写出来的日志文件看不到。
            self.log_loaded = false;
        }

        // 实时预览统一走系统原生 DWM 缩略图（与 Windows 任务栏悬停预览同一套 API）：
        // 由 DWM 在 GPU 合成阶段直接显示游戏画面，零抓帧、零 CPU 拷贝、零 GPUI 纹理重绘。
        // 不再落回 WGC 帧流，彻底杜绝闪烁与卡顿。
        if self.preview_on {
            let prev_active = self.dwm_active;
            self.tick_dwm_preview();
            if !self.preview_on || self.dwm_active != prev_active {
                changed = true;
            }
        }
        // 排空引擎帧槽位，避免积压帧内存。
        let _ = self.engine.take_frame();
        if let Some(c) = self.preview_cap.as_ref() {
            let _ = c.take();
        }

        let worker_finished = self.engine.worker_finished();
        while let Some(msg) = self.engine.try_recv() {
            changed = true;
            if msg.is_ev(ev::LOG) {
                let level = msg.Level.as_deref().unwrap_or("Info");
                let text = msg.Text.as_deref().unwrap_or("");
                // 级别**不再拼进正文**：以前是 `self.log(format!("[{level}] {text}"))`，
                // 于是 log() 一律按 Info 落盘，文件里永远没有 WARN/ERROR。
                // 现在级别原样传给 log_at，正文保持干净，右栏按级别上色。
                if let Some(code) = extract_redeemed_gift_code(text) {
                    self.mark_gift_code_redeemed(&code, cx);
                }
                self.log_at(bot_sys::filelog::level_from_tag(level), text);
                // 警告 / 错误转发到推送层。**必须排除推送自身产生的日志**，
                // 否则「推送失败 → 记 Warn → 又触发推送」会自己喂自己。
                if !text.starts_with("推送") {
                    let is_error = level.eq_ignore_ascii_case("Error");
                    if is_error && self.runs.live() {
                        self.runs.book.records[0].errors += 1;
                    }
                    let is_warn = level.eq_ignore_ascii_case("Warn");
                    if is_error || is_warn {
                        let moment = self.feed_moment();
                        if let Some(out) = self.feed.log_line(moment, text, is_error) {
                            self.dispatch_notify(out);
                        }
                    }
                }
            } else if msg.is_ev(ev::STATS) {
                if !self.runs.live() { continue; }
                self.runs.maxed = msg.PlayersMaxed.unwrap_or_default().max(0) as u64;
                self.runs.skipped = msg.Skipped.unwrap_or_default().max(0) as u64;
                let prev_matches = self.engine_matches;
                let prev_key = self.engine_key_matches;
                self.engine_matches = msg.Matches.unwrap_or(0).max(0) as u64;
                self.engine_key_matches = msg.KeyMatches.unwrap_or(0).max(0) as u64;
                // 每场进度变化立刻落盘：进程崩溃时盘上必须已有最近一场的断点。
                // 只在数字真的变了时写，避免 5 秒一次的心跳把磁盘写爆。
                if self.engine_matches != prev_matches || self.engine_key_matches != prev_key {
                    self.persist_checkpoint();
                }
                // 场次涨了就推一条完赛。用差值而不是「等于」：
                // stats 是周期上报，一次心跳里可能涨了 2 场（合并窗口会收住）。
                if self.engine_matches > self.feed_last_matches {
                    self.feed_last_matches = self.engine_matches;
                    let module = catalog::find(&self.session_module_id).unwrap_or_else(|| self.selected()).name;
                    let moment = self.feed_moment();
                    let total = self.engine_matches;
                    let key_total = self.engine_key_matches;
                    let key_hit = key_total > prev_key;
                    if let Some(out) = self.feed.match_done(moment, module, key_hit, total, key_total)
                    {
                        self.dispatch_notify(out);
                    }
                }
                // 同一拍的终场仍属于原模块。通知完成后再切换右栏名称与预计目标。
                if let (Some(id), Some(target)) = (&msg.Mode, msg.TargetMatches) {
                    self.session_module_id.clone_from(id);
                    self.runs.target_matches = target;
                }
                if let Some(perf) = &msg.Perf {
                    self.engine_elapsed = perf
                        .trim_start_matches("用时 ")
                        .trim_end_matches('s')
                        .parse()
                        .unwrap_or(self.engine_elapsed);
                }
                self.record_stats();
                // 喂给迷你折线图：场次与用时各一条曲线
                self.spark_matches.push(self.engine_matches as f64);
                self.spark_elapsed.push(self.engine_elapsed as f64);
            } else if let Some(screen) = &msg.Screen {
                self.last_screen = Some(screen.clone());
            } else if msg.is_ev(ev::PID) {
                if let Some(pid) = msg.Pid {
                    self.log(format!("引擎 PID {pid}"));
                }
            } else if msg.is_ev(ev::PONG) {
                self.log("引擎心跳正常");
            } else if msg.is_ev(ev::STOPPED) {
                if !self.runs.live() { continue; }
                if self.session_module_id == bot_core::catalog::ids::CN_GIFT_CODE {
                    self.prune_redeemed_gift_codes(cx);
                }
                self.finish_record(runs::End::Interrupted, "引擎停止会话");
                self.close_preview(None);
                let _ = self.runtime.stop();
                // 停止即中断：先把当前实际完成场次落盘，再收尾。
                self.persist_checkpoint();
                self.refresh_stud_ledger();
                self.log("引擎已停止会话");
                self.engine.shutdown();
            } else if msg.is_ev(ev::EXITED) {
                if !self.runs.live() { continue; }
                self.close_preview(None);
                let reason = msg.Text.clone().unwrap_or_else(|| "未知原因".into());
                let abnormal_report = self.engine.take_abnormal_stop();
                let _ = self.runtime.stop();
                self.refresh_stud_ledger();
                self.log(format!("引擎退出：{reason}"));
                self.engine.shutdown();
                if reason.contains("游戏窗口已关闭") {
                    self.env.game_found = false;
                    self.game_hwnd = 0;
                }
                let is_abnormal = abnormal_report.is_some();
                if self.session_module_id == bot_core::catalog::ids::CN_GIFT_CODE {
                    self.prune_redeemed_gift_codes(cx);
                }
                if let Some(report) = abnormal_report {
                    self.show_abnormal_stop_modal(report);
                }
                let cfg_done = self.cfg(cx);
                let clean_finish = msg.Level.as_deref() == Some("Success") && !is_abnormal
                    && !reason.contains("失败")
                    && !reason.contains("PAD_TAKEOVER_BLOCKED")
                    && !reason.contains("游戏窗口已关闭")
                    && !reason.contains("[流程循环停机]");
                // 正常跑完（达到场次上限等）→ 目标已达成，清档；
                // 其余任何退出（崩溃、窗口关闭、手柄接管受阻）→ 先把进度落盘。
                if clean_finish {
                    self.clear_checkpoint_on_complete();
                } else {
                    self.persist_checkpoint();
                }
                let end = if clean_finish { runs::End::Complete } else { runs::End::Interrupted };
                self.feed.session_stop();
                if self.finish_record(end, &reason) {
                    self.next_task(cx);
                    continue;
                }
                if clean_finish && cfg_done.CloseGameOnComplete {
                    let exe_name = if catalog::find(&self.session_module_id).is_some_and(|m| m.server == ServerRegion::Cn) {
                        "eFootballOnline.exe"
                    } else {
                        "eFootball.exe"
                    };
                    self.log(format!("[Info] 已开启「完成后关闭游戏」，正在关闭 {exe_name}…"));
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        let _ = std::process::Command::new("taskkill")
                            .args(["/IM", exe_name, "/F"])
                            .creation_flags(0x0800_0000)
                            .status();
                    }
                }
                if clean_finish {
                    let pwr = bot_sys::power::parse_power_action(&cfg_done.PostCompletePowerAction);
                    if pwr != bot_sys::power::PowerAction::None {
                        match bot_sys::power::execute_power_action(pwr) {
                            Ok(msg) => self.log(format!("[Info] 完成后电源动作：{msg}")),
                            Err(e) => self.log(format!("[Warn] 完成后电源动作执行失败：{e}")),
                        }
                    }
                }
                if cfg_done.AutoCloseWhenDone && clean_finish {
                    self.log("[Info] 已开启「全部流程完毕后自动关闭程序」，即将退出…");
                    self.shutdown_and_exit(cx);
                    return;
                }
            }
        }

        if worker_finished && self.runs.live() {
            self.persist_checkpoint();
            self.finish_record(runs::End::Interrupted, "引擎线程意外退出");
            self.close_preview(None);
            self.engine.shutdown();
            let _ = self.runtime.stop();
            changed = true;
        }
        if self.runs.toast.as_ref().is_some_and(|(t, _)| t.elapsed().as_secs() >= 6) {
            self.runs.toast = None;
            changed = true;
        }
        self.poll_start(cx);

        // 兜底消费：防止异常报告在事件之外到达而漏弹
        if let Some(report) = self.engine.take_abnormal_stop() {
            self.show_abnormal_stop_modal(report);
            changed = true;
        }

        if changed {
            cx.notify();
        }
    }

    /// 把设置页里改动过的配置落盘到 `data-beta\\config.json`。
    pub(crate) fn persist_config(&mut self, cx: &mut Context<Self>) {
        let (cfg, dirty) = self
            .settings
            .read_with(cx, |s, _| (s.cfg.clone(), s.dirty));
        if !dirty {
            return;
        }
        let dir = self.exe_dir.clone();
        match cfg.save(&dir) {
            Ok(()) => {
                self.log("配置已保存");
                self.settings.update(cx, |s, cx| {
                    s.dirty = false;
                    cx.notify();
                });
            }
            Err(e) => self.log(format!("配置保存失败：{e}")),
        }
    }
}

/// 检查缓存的窗口句柄是否仍然有效，避免每 250ms 调 `EnumWindows`。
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
    false
}

/// 解析 `--page` 深链：支持 `page` 与 `page:sub` 两段，返回（页面, 二级页签索引）。
fn parse_page_deep(raw: &str) -> Option<(NavMode, usize)> {
    let mut parts = raw.splitn(2, [':', '/']);
    let first = parts.next()?;
    let mode = nav::parse_page_alias(first)?;
    let sub = parts
        .next()
        .and_then(|s| nav::parse_sub_index(mode, s))
        .unwrap_or(0);
    Some((mode, sub))
}

/// 探测一次环境（手柄驱动 / OCR 模型 / 游戏窗口）。
/// 赛前快捷设置（工具页）在当前服务器下对应的模块 id。
///
/// 它是 `ModuleKind::Tool`，不是挂机场景：挂机页第一页签就是它，但渲染内容
/// 与 `module_settings` 完全不同（见 `pages::prematch`）。
pub(crate) fn prematch_module_id(region: ServerRegion) -> &'static str {
    if region == ServerRegion::Cn {
        ids::CN_PRE_MATCH
    } else {
        ids::INTL_PRE_MATCH
    }
}

fn check_server_proxy(region: ServerRegion) -> (bool, Option<PathBuf>) {
    let intl = region != ServerRegion::Cn;
    let p = bot_sys::gamepath::profile(intl);
    let dir = bot_sys::gamepath::game_bin_dir(p).or_else(|| {
        bot_sys::gamepath::locate_game_exe(p, None)
            .and_then(|e| e.parent().map(|x| x.to_path_buf()))
    });
    match dir {
        Some(d) => {
            let ok = bot_sys::proxy::has_proxy_for(&d, p.game_exe_name);
            (ok, Some(d))
        }
        None => (false, None),
    }
}

fn detect_outdated_proxy_regions() -> Vec<ServerRegion> {
    let mut out = Vec::new();
    for region in [ServerRegion::Cn, ServerRegion::Intl] {
        let intl = region != ServerRegion::Cn;
        let p = bot_sys::gamepath::profile(intl);
        let dir = bot_sys::gamepath::game_bin_dir(p).or_else(|| {
            bot_sys::gamepath::locate_game_exe(p, None)
                .and_then(|e| e.parent().map(|x| x.to_path_buf()))
        });
        if let Some(d) = dir {
            if bot_sys::proxy::inspect_proxy(&d, p.game_exe_name).needs_update() {
                out.push(region);
            }
        }
    }
    out
}

fn format_region_list(regions: &[ServerRegion]) -> String {
    let mut names = Vec::new();
    for &r in regions {
        let s = if r == ServerRegion::Cn {
            "国服"
        } else {
            "国际服"
        };
        if !names.contains(&s) {
            names.push(s);
        }
    }
    names.join(" / ")
}

fn extract_redeemed_gift_code(line: &str) -> Option<String> {
    let tag = "[GIFT_CODE_DONE:";
    let start = line.find(tag)? + tag.len();
    let rest = &line[start..];
    let end = rest.find(']')?;
    let payload = &rest[..end];
    let (code, status) = payload.rsplit_once(':')?;
    if status == "MARK_REDEEMED" && !code.trim().is_empty() {
        Some(code.trim().to_string())
    } else {
        None
    }
}

/// 根据目标目录里实际存在的游戏 exe 决定 `TargetProcess`（杜绝切错服签导致写错 TargetId）。
fn infer_exe_name_for_dir(dir: &std::path::Path, fallback_region: ServerRegion) -> &'static str {
    if dir.join("eFootballOnline.exe").is_file() {
        "eFootballOnline"
    } else if dir.join("eFootball.exe").is_file() {
        "eFootball"
    } else {
        bot_sys::gamepath::profile(fallback_region != ServerRegion::Cn).game_exe_name
    }
}

fn probe_env() -> EnvStatus {
    let pad_ready = bot_input::vigem::bus_available();
    let (proxy_cn, cn_dir) = check_server_proxy(ServerRegion::Cn);
    let (proxy_intl, intl_dir) = check_server_proxy(ServerRegion::Intl);
    EnvStatus {
        pad_ready,
        pad_note: Some(if pad_ready {
            "（ViGEmBus 已就绪）"
        } else {
            "（无法连接 ViGEmBus）"
        }),
        proxy_cn,
        proxy_cn_dir_found: cn_dir.is_some(),
        proxy_intl,
        proxy_intl_dir_found: intl_dir.is_some(),
        steam_override: bot_sys::steam_input::active_override(),
        ocr_ready: vision_client::find_models_dir().is_some(),
        game_found: find_game_window().is_some(),
    }
}

// MARK: 供 shell.rs / pages.rs 调用的取值与跳转

impl ConsoleApp {
    /// 当前页面。
    pub fn mode(&self) -> NavMode {
        self.mode
    }

    /// 当前服务器（国际服 / 国服）。
    pub fn region(&self) -> ServerRegion {
        self.region
    }

    // MARK: 赛前快捷设置（工具页）

    /// 赛前工具页的当前动作：定位 Settings.exe / 拉起游戏 / 打开目录。
    ///
    /// 照抄正式版 `Core/Tools/PreMatchTool.cs`：国际服优先 `steam://rungameid/1665460`，
    /// 失败或国服才直启 exe；已经在跑就不重复启动。
    pub(crate) fn prematch_launch_game(&mut self, cx: &mut Context<Self>) {
        let intl = self.region != ServerRegion::Cn;
        let p = bot_sys::gamepath::profile(intl);
        if bot_sys::gamepath::is_running(p) {
            self.log(format!("{}游戏已在运行，未重复启动", p.label));
            cx.notify();
            return;
        }
        // 定位是纯同步 IO（注册表 + 进程枚举，实测全程 0.185s），留在这里。
        // 但**起进程 / 起 URI 必须后台**：`ShellExecuteW` 会泵消息并重入 gpui，
        // 详见 `shell_bg` 的注释（这就是「快速打开游戏」闪退的根因）。
        let saved = self.saved_settings_tool(cx, intl);
        let settings = bot_sys::gamepath::locate_settings(p, &saved);
        if let Some(s) = settings.as_deref() {
            self.remember_settings_tool(intl, s, cx);
        }
        let exe = bot_sys::gamepath::locate_game_exe(p, None);
        let label = p.label;
        let app_id = p.steam_app_id;
        let exe_name = p.game_exe_name;
        self.shell_bg("启动游戏", move || {
            if let Some(id) = app_id {
                if bot_sys::shell::open_uri(&format!("steam://rungameid/{id}")).is_ok() {
                    return Ok(format!("{label}游戏：已经交 Steam 拉起（appid {id}）"));
                }
            }
            match exe {
                Some(path) => bot_sys::shell::run_exe(&path)
                    .map(|_| format!("{label}游戏已启动：{}", path.display())),
                None => Err(format!(
                    "未找到{label}游戏本体（{exe_name}）—— 请先点一次「打开设置工具」形成路径记忆，或手动启动一次游戏"
                )),
            }
        });
        cx.notify();
    }

    /// 打开游戏自带的 Settings.exe（与本体同目录）。
    pub(crate) fn prematch_open_settings(&mut self, cx: &mut Context<Self>) {
        let intl = self.region != ServerRegion::Cn;
        let p = bot_sys::gamepath::profile(intl);
        let saved = self.saved_settings_tool(cx, intl);
        let found = bot_sys::gamepath::locate_settings(p, &saved);
        match found {
            Some(path) => {
                self.remember_settings_tool(intl, &path, cx);
                let label = p.label;
                let shown = path.display().to_string();
                // 起进程一律后台，理由见 `shell_bg`。
                self.shell_bg("启动设置工具", move || {
                    bot_sys::shell::run_exe(&path)
                        .map(|_| format!("已启动{label}设置工具：{shown}"))
                });
            }
            None => self.log(format!(
                "未找到{} Settings.exe —— 请先启动{}游戏（保持运行）再点一次；定位成功一次后会记住路径",
                p.label, p.label
            )),
        }
        cx.notify();
    }

    /// 在资源管理器里打开游戏安装目录。
    pub(crate) fn prematch_open_game_dir(&mut self, cx: &mut Context<Self>) {
        let intl = self.region != ServerRegion::Cn;
        let p = bot_sys::gamepath::profile(intl);
        let saved = self.saved_settings_tool(cx, intl);
        let dir = bot_sys::gamepath::game_directory(p, &saved);
        match dir {
            Some(d) => {
                let what = format!("{}游戏目录", p.label);
                self.open_folder(&d, &what, cx);
            }
            None => {
                self.log(format!(
                    "还没定位到{}游戏目录 —— 先点「打开设置工具」或启动一次游戏",
                    p.label
                ));
                cx.notify();
            }
        }
    }

    // MARK: 手柄代理投放（照抄正式版 DeployProxyTo / BtnProxyRemove_Click）

    /// 输入页「投放 / 撤回 / 重新检测」最近一次的结论文案（给 `pages::input_page` 读）。
    pub fn pad_status_text(&self) -> String {
        self.pad_status.clone()
    }

    /// 上面那条结论是不是失败（决定显示成黄色警示还是蓝色成功行）。
    pub fn pad_status_is_bad(&self) -> bool {
        self.pad_status_bad
    }

    /// 落一条「按钮结果」到输入页并写日志，顺带刷新环境检测与界面。
    fn set_pad_status(
        &mut self,
        bad: bool,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.pad_status_bad = bad;
        self.pad_status = text.to_string();
        self.env = probe_env();
        self.log(text);
        cx.notify();
    }

    /// 置顶栏点击 QQ 群号：复制到剪贴板并短暂显示「已复制」。
    pub fn copy_qq_group(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("1128646247".to_string()));
        self.qq_copied_until = Some(Instant::now() + Duration::from_secs(2));
        self.log("[Info] 已复制官方 QQ 群号：1128646247");
        cx.notify();
    }

    pub fn qq_just_copied(&self) -> bool {
        self.qq_copied_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false)
    }

    /// 返回指定服的代理投放结构化状态：(目录是否找到, 是否已投放, 目录路径)。
    pub fn pad_dir_status_parts(&self, intl: bool) -> (bool, bool, Option<String>) {
        let region = if intl {
            ServerRegion::Intl
        } else {
            ServerRegion::Cn
        };
        let (ok, dir) = check_server_proxy(region);
        match dir {
            Some(d) => (true, ok, Some(d.display().to_string())),
            None => (false, false, None),
        }
    }

    /// 左键单击日志行：弹出完整日志详情框。
    pub fn open_log_detail(&mut self, line: logview::Line, cx: &mut Context<Self>) {
        self.log_context_menu = None;
        self.log_detail_modal = Some(line);
        cx.notify();
    }

    /// 右键单击日志行：选中该行并弹出复制菜单框。
    pub fn open_log_context_menu(
        &mut self,
        line: logview::Line,
        pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.log_context_menu = Some((line, pos));
        cx.notify();
    }

    /// 复制单条完整日志到剪贴板。
    pub fn copy_single_log(&mut self, line: &logview::Line, cx: &mut Context<Self>) {
        let full = format!("[{}] {}", line.time, line.text);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(full));
        self.log_context_menu = None;
        cx.notify();
    }

    /// 把 `xinput1_3.dll` + `xinput1_4.dll` + `xinput_proxy.ini` 投到游戏 Binaries\Win64。
    ///
    /// - `dir` 为 `Some(d)`（手动选目录）时，按目录内真实 exe 名推断 `TargetProcess`（杜绝跨服写错 ini）。
    /// - `dir` 为 `None`（一键投放）时，自动扫描国服与国际服目录，为所有已定位的服分别写入正确的 `TargetProcess / TargetId`。
    pub(crate) fn pad_deploy_proxy(
        &mut self,
        dir: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let mut jobs: Vec<(std::path::PathBuf, &'static str, &'static str)> = Vec::new();
        if let Some(d) = dir {
            let exe_name = infer_exe_name_for_dir(&d, self.region);
            let label = if exe_name == "eFootballOnline" {
                "国服"
            } else {
                "国际服"
            };
            jobs.push((d, exe_name, label));
        } else {
            for region in [ServerRegion::Cn, ServerRegion::Intl] {
                let intl = region != ServerRegion::Cn;
                let p = bot_sys::gamepath::profile(intl);
                let found = bot_sys::gamepath::game_bin_dir(p).or_else(|| {
                    bot_sys::gamepath::locate_game_exe(p, None)
                        .and_then(|e| e.parent().map(|x| x.to_path_buf()))
                });
                if let Some(d) = found {
                    if !jobs.iter().any(|(existing, _, _)| existing == &d) {
                        jobs.push((d, p.game_exe_name, p.label));
                    }
                }
            }
        }

        if jobs.is_empty() {
            self.set_pad_status(
                true,
                "未找到游戏目录 —— 先启动一次游戏，或点「手动选择目录...」指定 Binaries\\Win64",
                cx,
            );
            return;
        }

        let mut ok_summaries = Vec::new();
        let mut deployed_targets = Vec::new();
        let mut any_game_running = false;
        let mut first_err: Option<(std::path::PathBuf, String)> = None;
        for (target, exe_name, label) in jobs {
            match bot_sys::proxy::deploy(&target, exe_name) {
                Ok(report) => {
                    for line in &report.lines {
                        self.log(format!("[Info] {line}"));
                    }
                    let is_running = bot_sys::gamepath::is_running(
                        bot_sys::gamepath::profile(exe_name != "eFootballOnline"),
                    );
                    any_game_running |= is_running;
                    let running_note = if is_running {
                        "（游戏运行中，请重启一次游戏生效）"
                    } else {
                        ""
                    };
                    deployed_targets.push(format!(
                        "{label}（{}） · {}",
                        report.exe_name,
                        target.display()
                    ));
                    ok_summaries.push(format!(
                        "{label}: TargetProcess={} TargetId={}{running_note}",
                        report.exe_name, report.target_id
                    ));
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some((target, e));
                    }
                }
            }
        }

        if let Some((target, e)) = first_err {
            if bot_sys::proxy::is_access_denied(&e) {
                self.log(format!("[Warn] {e}"));
                self.set_pad_status(
                    false,
                    format!("直接写入被拒（{e}）—— 正在用临时目录副本重试…"),
                    cx,
                );
                self.pad_proxy_via_temp_copy(
                    target,
                    "--deploy-proxy",
                    deployed_targets,
                    any_game_running,
                    cx,
                );
            } else {
                self.set_pad_status(true, format!("投放失败：{e}（目录 {}）", target.display()), cx);
                if !deployed_targets.is_empty() {
                    self.proxy_deployed_modal = Some(ProxyDeployedModalState {
                        targets: deployed_targets,
                        game_running: any_game_running,
                        partial_fail: Some(format!("{}：{e}", target.display())),
                    });
                    cx.notify();
                }
            }
        } else {
            self.set_pad_status(
                false,
                format!("代理已投放 → {}", ok_summaries.join(" · ")),
                cx,
            );
            if !deployed_targets.is_empty() {
                self.proxy_deployed_modal = Some(ProxyDeployedModalState {
                    targets: deployed_targets,
                    game_running: any_game_running,
                    partial_fail: None,
                });
                cx.notify();
            }
        }
    }

    /// 起一个「临时目录里的自己」把这次代理操作做完，结果回主线程。
    ///
    /// 为什么不是在当前进程里重试：限制认的是**映像路径**，同一个 exe 在受限目录里
    /// 怎么重试都一样被拒。复制出去换个路径跑，才是那条实测可行的路。
    ///
    /// **不再退回 `runas` 提权**：自提权已经挪到 `main` 最顶端，能走到这里的进程
    /// 一律已经是管理员，再 `ShellExecuteW("runas")` 只会起一个同样权限的子进程，
    /// 徒增一次「等 UAC」的假象 —— 上一版就是在这里骗了用户：界面写「已弹出 UAC
    /// 提权…」，而本机 `ConsentPromptBehaviorAdmin=0` 根本不弹窗，等于让用户对着
    /// 一行没有下文的话干等。现在临时副本失败就如实报失败，并把原因一次说全。
    fn pad_proxy_via_temp_copy(
        &mut self,
        dir: std::path::PathBuf,
        mode: &'static str,
        mut prior_targets: Vec<String>,
        prior_game_running: bool,
        _cx: &mut Context<Self>,
    ) {
        let tx = self.pad_tx.clone();
        let log_tx = self.bg_tx.clone();
        let exe = std::env::current_exe().unwrap_or_else(|_| self.exe_dir.join("Ebot-r.exe"));
        let is_deploy = mode == "--deploy-proxy";
        let action = if is_deploy { "投放" } else { "撤回" };
        let region_hint = self.region;
        std::thread::spawn(move || {
            match Self::proxy_via_copy(&exe, &dir, mode) {
                Ok(text) => {
                    let tail = last_line(&text);
                    let _ = log_tx.send(format!("[Info] 临时副本{action}成功：{text}"));
                    let deployed = if is_deploy {
                        let exe_name = infer_exe_name_for_dir(&dir, region_hint);
                        let label = if exe_name == "eFootballOnline" {
                            "国服"
                        } else {
                            "国际服"
                        };
                        let game_running = prior_game_running
                            || bot_sys::gamepath::is_running(bot_sys::gamepath::profile(
                                exe_name != "eFootballOnline",
                            ));
                        prior_targets.push(format!(
                            "{label}（{exe_name}.exe） · {}",
                            dir.display()
                        ));
                        Some(ProxyDeployedModalState {
                            targets: prior_targets,
                            game_running,
                            partial_fail: None,
                        })
                    } else {
                        None
                    };
                    let _ = tx.send(PadProxyFeedback {
                        bad: false,
                        text: format!("{action}完成（经临时副本）：{tail}"),
                        deployed,
                    });
                }
                Err(e) => {
                    let _ = log_tx.send(format!("[Error] 临时副本{action}失败：{e}"));
                    let deployed = if is_deploy && !prior_targets.is_empty() {
                        Some(ProxyDeployedModalState {
                            targets: prior_targets,
                            game_running: prior_game_running,
                            partial_fail: Some(format!("{}：{e}", dir.display())),
                        })
                    } else {
                        None
                    };
                    let _ = tx.send(PadProxyFeedback {
                        bad: true,
                        text: format!(
                            "{action}失败（目录 {}）：{e}\n本进程已是管理员，这条拒绝不是权限问题 —— 多半是安全软件按文件名拦截 xinput*.dll，或游戏正占用文件",
                            dir.display()
                        ),
                        deployed,
                    });
                }
            }
        });
    }

    /// 代理三件套的指纹（名字 + 长度 + 修改时间）。
    ///
    /// 现在只给「点完按钮立刻核对一次落盘结果」用；提权子进程轮询那套已经删掉
    /// （自提权前移到 `main` 顶端之后，本进程自己就干这件事，不需要隔着一个进程猜）。
    fn proxy_dir_sig(dir: &std::path::Path) -> Vec<(String, u64, u64)> {
        let mut out = Vec::new();
        for name in [
            bot_sys::proxy::DLL13,
            bot_sys::proxy::DLL14,
            bot_sys::proxy::INI_NAME,
        ] {
            let p = dir.join(name);
            match std::fs::metadata(&p) {
                Ok(m) => {
                    let secs = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    out.push((name.to_string(), m.len(), secs));
                }
                Err(_) => out.push((name.to_string(), u64::MAX, 0)),
            }
        }
        out
    }

    /// 把自身复制到一个**确定在受限区外**的临时目录里跑一次命令行分支
    /// （`--deploy-proxy` / `--remove-proxy`），把它的 stdout/stderr 原样取回来。
    ///
    /// 子进程不建窗口（`exec::run` 带 `CREATE_NO_WINDOW`），也不会被单实例锁挡住 ——
    /// 那两个分支在锁之前就 `exit` 了。
    ///
    /// **不能直接用 `std::env::temp_dir()`**：实机踩过（v7.5.4）—— 某些 shell /
    /// 构建脚本会把 `TEMP` 指到项目自己的工作目录里，于是「临时副本」又落回了那个
    /// 受限目录，照样 `os error 5`。所以这里按候选根逐个试，谁先能跑通就用谁。
    fn proxy_via_copy(
        exe: &std::path::Path,
        dir: &std::path::Path,
        mode: &str,
    ) -> Result<String, String> {
        let dir_arg = dir.to_string_lossy().to_string();
        let mut tried: Vec<String> = Vec::new();
        let mut last_err = String::from("没有可用的临时目录");
        for root in Self::proxy_copy_roots(exe) {
            let stage = root.join("PitchConsole-padproxy");
            match std::fs::create_dir_all(&stage) {
                Ok(()) => {}
                Err(e) => {
                    tried.push(format!("{}（建目录失败：{e}）", stage.display()));
                    last_err = format!("建临时目录 {} 失败：{e}", stage.display());
                    continue;
                }
            }
            let copy = stage.join("Ebot-r.exe");
            if let Err(e) = std::fs::copy(exe, &copy) {
                tried.push(format!("{}（复制失败：{e}）", copy.display()));
                last_err = format!("把自身复制到 {} 失败：{e}", copy.display());
                let _ = std::fs::remove_dir_all(&stage);
                continue;
            }
            let program = copy.to_string_lossy().to_string();
            let out = bot_sys::exec::run(
                &program,
                &[mode, &dir_arg],
                std::time::Duration::from_secs(120),
            );
            let text = out.text.trim().to_string();
            if out.status == 0 && !out.timed_out {
                let _ = std::fs::remove_dir_all(&stage);
                return Ok(text);
            }
            last_err = if out.timed_out {
                format!("临时副本超时（已读到的输出：{text}）")
            } else if text.is_empty() {
                format!("临时副本退出码 {}", out.status)
            } else {
                text
            };
            tried.push(format!("{}（{last_err}）", copy.display()));
            let _ = std::fs::remove_dir_all(&stage);
        }
        Err(format!("{last_err}；已试过：{}", tried.join(" / ")))
    }

    /// 「临时副本」的候选落地根目录，按可信度排序：用户真正的 Local 临时目录在前，
    /// 环境变量 `TEMP` 放最后（它可能被指到受限目录里）。
    fn proxy_copy_roots(exe: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out: Vec<std::path::PathBuf> = Vec::new();
        let mut push = |p: std::path::PathBuf| {
            if p.as_os_str().is_empty() || out.iter().any(|q| q == &p) {
                return;
            }
            out.push(p);
        };
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.trim().is_empty() {
                push(std::path::PathBuf::from(local).join("Temp"));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                push(
                    std::path::PathBuf::from(profile)
                        .join("AppData")
                        .join("Local")
                        .join("Temp"),
                );
            }
        }
        push(std::path::PathBuf::from("C:\\Windows\\Temp"));
        push(std::env::temp_dir());
        if let Some(parent) = exe.parent() {
            push(parent.to_path_buf());
        }
        out
    }

    /// 撤回投放：删两个 DLL 与 ini，有 `.bak` 就还原。
    pub(crate) fn pad_remove_proxy(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pad_target_dir() else {
            self.set_pad_status(true, "没有可撤回的文件 —— 没找到游戏目录", cx);
            return;
        };
        if !bot_sys::proxy::has_proxy(&target) {
            self.set_pad_status(false, "没有可撤回的文件（该目录里没有 xinput1_3.dll）。", cx);
            return;
        }
        let lines = bot_sys::proxy::remove(&target);
        let denied = lines.iter().any(|l| bot_sys::proxy::is_access_denied(l));
        let failed = lines.iter().any(|l| l.contains("失败"));
        for line in &lines {
            self.log(format!("[Info] {line}"));
        }
        if denied {
            // 与投放同一条路：先自举到临时目录副本，不行再提权。
            self.set_pad_status(
                false,
                "有文件删不掉 —— 正在用临时目录副本重试…",
                cx,
            );
            self.pad_proxy_via_temp_copy(target, "--remove-proxy", Vec::new(), false, cx);
            return;
        }
        if failed {
            // 删除动作本身没报权限错，但有条目失败：不能再说「已撤回」。
            self.set_pad_status(
                true,
                format!("撤回未完成 —— 详见上面逐条结果（目录 {}）", target.display()),
                cx,
            );
            return;
        }
        self.set_pad_status(false, format!("代理已撤回：{}", target.display()), cx);
    }

    /// 手动指定游戏目录（要选 `Binaries\Win64` 本身，不能选上层）。
    ///
    /// 对话框在后台线程弹（`SHBrowseForFolderW` 是模态的，会泵消息并重入 gpui），
    /// 结果从 `pick_rx` 回到 `pump_events` 里处理。
    pub(crate) fn pad_pick_dir(&mut self, cx: &mut Context<Self>) {
        if self.pick_pending {
            self.set_pad_status(true, "已经有一个选择对话框开着，先把它关掉", cx);
            return;
        }
        self.pick_pending = true;
        self.set_pad_status(false, "已打开目录选择框 —— 请选游戏本体的 Binaries\\Win64 目录", cx);
        let tx = self.pick_tx.clone();
        std::thread::spawn(move || {
            let dir = bot_sys::shell::pick_folder("选择游戏 Binaries\\Win64 目录");
            let _ = tx.send(dir);
        });
    }

    /// 后台对话框回来之后的落地：校验目录里有没有游戏本体，再投放代理。
    fn finish_pick_dir(&mut self, dir: Option<std::path::PathBuf>, cx: &mut Context<Self>) {
        self.pick_pending = false;
        let Some(dir) = dir else {
            self.set_pad_status(true, "已取消选择目录", cx);
            return;
        };
        let has_exe = ["eFootball.exe", "eFootballOnline.exe"]
            .iter()
            .any(|n| dir.join(n).is_file());
        if !has_exe {
            self.set_pad_status(
                true,
                format!(
                    "该目录里没有 eFootball.exe / eFootballOnline.exe，换个目录（要选 Binaries\\Win64 本身）：{}",
                    dir.display()
                ),
                cx,
            );
            return;
        }
        self.set_pad_status(
            false,
            format!("已选定游戏目录：{} —— 正在投放代理…", dir.display()),
            cx,
        );
        self.pad_deploy_proxy(Some(dir), cx);
    }

    /// 当前要投放的目标目录：优先游戏在跑时的真实映像目录，其次 Settings.exe 所在目录下找。
    fn pad_target_dir(&self) -> Option<std::path::PathBuf> {
        for intl in [self.region != ServerRegion::Cn, self.region == ServerRegion::Cn] {
            let p = bot_sys::gamepath::profile(intl);
            if bot_sys::gamepath::is_running(p) {
                if let Some(b) = bot_sys::gamepath::game_bin_dir(p) {
                    return Some(b);
                }
            }
        }
        for intl in [self.region != ServerRegion::Cn, self.region == ServerRegion::Cn] {
            let p = bot_sys::gamepath::profile(intl);
            if let Some(exe) = bot_sys::gamepath::locate_game_exe(p, None) {
                if let Some(parent) = exe.parent() {
                    return Some(parent.to_path_buf());
                }
            }
        }
        None
    }

    fn saved_settings_tool(&self, cx: &App, intl: bool) -> String {
        let cfg = self.cfg(cx);
        if intl {
            cfg.GamePaths.IntlSettingsTool
        } else {
            cfg.GamePaths.CnSettingsTool
        }
    }

    /// 定位成功后写回配置并落盘（正式版同样是「记住一次，之后不用游戏在运行」）。
    fn remember_settings_tool(&mut self, intl: bool, path: &std::path::Path, cx: &mut Context<Self>) {
        let text = path.to_string_lossy().into_owned();
        let cfg = self.cfg(cx);
        let same = if intl {
            cfg.GamePaths.IntlSettingsTool == text
        } else {
            cfg.GamePaths.CnSettingsTool == text
        };
        if same {
            return;
        }
        self.set_cfg(cx, |c| {
            if intl {
                c.GamePaths.IntlSettingsTool = text;
            } else {
                c.GamePaths.CnSettingsTool = text;
            }
        });
    }

    /// 是否深色主题。
    pub fn dark(&self) -> bool {
        self.dark
    }

    /// 某个页面的三级页签索引。
    pub fn subtab(&self, mode: NavMode) -> usize {
        self.sub_tabs[mode.index()]
    }

    /// 环境检测结果。
    pub fn env_status(&self) -> EnvStatus {
        self.env.clone()
    }

    /// 只读拿配置快照（`pages.rs` 里算显示文案用）。
    pub fn cfg(&self, cx: &App) -> AppConfig {
        self.settings.read_with(cx, |s, _| s.cfg.clone())
    }

    /// 切页面。
    pub fn goto(&mut self, mode: NavMode, cx: &mut Context<Self>) {
        self.mode = mode;
        // 挂机页切到国服/国际服模块时，region 与二级页签下标强制同步到当前选中模块，
        // 避免从首页/设置跳转过来时「二级页签高亮」与「模块正文内容」不一致。
        if mode == NavMode::Game {
            let cur = self.selected();
            self.region = cur.server;
            if let Some(ix) = nav::game_subtab_of(cur.server, cur.id) {
                self.sub_tabs[NavMode::Game.index()] = ix;
            }
        }
        cx.notify();
    }

    /// 点顶栏一级页签：进该分区的入口页。
    pub fn goto_section(&mut self, section: TopSection, cx: &mut Context<Self>) {
        self.goto(NavMode::section_entry(section), cx);
    }

    /// 点左栏一条：Mode → 切页；Region → 切服并同步模块与二级页签；Tool → 打开工具弹窗；ParkTool → 窗口防卡死。
    pub fn rail_click(&mut self, target: RailTarget, cx: &mut Context<Self>) {
        self.close_search();
        match target {
            RailTarget::Mode(m) => self.goto(m, cx),
            RailTarget::Region(region) => {
                if region != self.region
                    && (self.runs.pending.is_some() || !self.runtime.snapshot().state.can_start())
                {
                    let msg = format!(
                        "当前正在启动或运行中，暂不可切换至{}，请先停止当前会话。",
                        if region == ServerRegion::Cn { "国服" } else { "国际服" }
                    );
                    self.log(format!("[Warn] {msg}"));
                    self.runs.toast = Some((Instant::now(), msg));
                    cx.notify();
                    return;
                }
                let region_changed = self.region != region || self.selected().server != region;
                if self.region != region {
                    self.game_hwnd = 0;
                }
                self.region = region;
                self.mode = NavMode::Game;
                if region_changed {
                    self.select_first_module();
                } else if let Some(ix) = nav::game_subtab_of(region, self.selected_module.as_ref())
                {
                    self.sub_tabs[NavMode::Game.index()] = ix;
                }
                self.log(if region == ServerRegion::Cn {
                    "已切到国服（网易·实况足球在线）"
                } else {
                    "已切到国际服（Steam PC 版）"
                });
                cx.notify();
            }
            RailTarget::Tool(tool) => {
                let panel = match tool {
                    RailTool::Plan => runs::Panel::Plan,
                    RailTool::History => runs::Panel::History,
                    RailTool::Check => runs::Panel::Check,
                };
                self.open_tool(panel, cx);
            }
            RailTarget::ParkTool => {
                // 正式版这里是「窗口防卡死」工具。这里做真事：把游戏窗口拉回屏幕内。
                self.park_window(cx);
            }
        }
    }

    /// 跳转到「设置」指定子页签（0=防检测 / 1=画面与性能 / 2=手柄与输入 / 3=挂机与日志）。
    pub fn goto_settings_tab(&mut self, subtab: usize, cx: &mut Context<Self>) {
        self.goto(NavMode::Settings, cx);
        self.set_subtab(subtab, cx);
    }

    /// 设三级页签。
    ///
    /// 挂机页的页签就是模块本身：点「周活动」必须真的切到周活动模块，
    /// 否则五个页签的卡片标题、副标题、运行设置全都一样（用户报过这个问题）。
    pub fn set_subtab(&mut self, index: usize, cx: &mut Context<Self>) {
        let mode = self.mode;
        let max = mode.subtabs_for(self.region).len();
        if max == 0 {
            return;
        }
        let index = index.min(max - 1);
        self.sub_tabs[mode.index()] = index;
        if mode == NavMode::Game {
            if let Some(id) = nav::game_module_ids(self.region).get(index) {
                self.select_module(id);
            }
        }
        cx.notify();
    }

    /// 选模块（首页卡片 / 挂机页都走这里，无条件同步挂机页二级页签下标）。
    pub fn select_module(&mut self, id: &str) {
        if let Some(module) = catalog::find(id) {
            self.selected_module = module.id.into();
            if self.region != module.server {
                self.game_hwnd = 0;
            }
            self.region = module.server;
            if let Some(ix) = nav::game_subtab_of(module.server, module.id) {
                self.sub_tabs[NavMode::Game.index()] = ix;
            }
        }
    }

    /// 重新探测环境。
    /// 手柄页的「重新检测」——**重查代理投放状态与游戏目录**，不是左栏那个环境检测。
    ///
    /// 这两件事容易混：左栏「环境检测」查的是 ViGEmBus 驱动 / OCR 模型 / 游戏窗口
    /// 三件事，属于「能不能跑」；手柄页这一行查的是「代理投到哪个目录了、还在不在」，
    /// 属于「投没投进去」。用户刚点完投放/撤回，要确认结果时会点这个按钮，
    /// 这时候刷一行「手柄驱动 就绪 · OCR 就绪」毫无信息量。
    ///
    /// 目录探测本身不缓存（见 `pad_dir_status` 的注释），所以这里只需把结论写进日志
    /// 并让界面重绘一次即可。
    pub(crate) fn recheck_pad_dir(&mut self, cx: &mut Context<Self>) {
        self.env.steam_override = bot_sys::steam_input::active_override();
        let exe_line = self.exe_dir_proxy_status();
        let intl = self.pad_dir_status(cx, true);
        let cn = self.pad_dir_status(cx, false);
        self.log(format!("代理重新检测：{exe_line}"));
        self.log(format!("  {intl}"));
        self.log(format!("  {cn}"));
        // 后端（ViGEmBus / 进程内代理）也一并报一句：切换后端后用户会顺手点这个按钮，
        // 光看目录状态无法确认「现在到底用哪套」。
        let game_running = bot_sys::gamepath::is_running(bot_sys::gamepath::profile(
            self.region != ServerRegion::Cn,
        ));
        self.log(format!(
            "  当前后端：{}（游戏{}）",
            self.pad_backend_label(cx),
            if game_running { "运行中" } else { "未运行" }
        ));
        self.set_pad_status(
            false,
            format!(
                "重新检测完成：{exe_line} · {intl} · {cn}"
            ),
            cx,
        );
    }

    /// 左栏「环境检测 → 重新检测」：进程代理 / 手柄驱动 / OCR / 游戏窗口。
    pub fn recheck_env(&mut self, cx: &mut Context<Self>) {
        self.env = probe_env();
        self.log(format!(
            "重新检测完成：代理(国服{} / 国际服{}) · 手柄驱动 {} · OCR {} · 游戏窗口 {}",
            if self.env.proxy_cn { "已投放" } else { "未投放" },
            if self.env.proxy_intl { "已投放" } else { "未投放" },
            if self.env.pad_ready { "就绪" } else { "缺失" },
            if self.env.ocr_ready { "就绪" } else { "缺失" },
            if self.env.game_found { "已找到" } else { "未启动" },
        ));
        cx.notify();
    }

    /// 由配置造一个事件推送状态机。
    ///
    /// 单独抽出来是因为 `--notify-selftest` 与单测也要用同一份构造逻辑；
    /// 手抄一遍参数顺序极易把「合并分钟」和「摘要间隔」写反。
    fn build_feed(n: &bot_core::config::NotifyConfig) -> bot_sys::notify_feed::Feed {
        let target = bot_sys::notify::Target {
            url: n.WebhookUrl.clone(),
            instance: n.InstanceName.clone(),
            on_stop: n.OnStop,
            on_error: n.OnError,
            on_match_done: n.OnMatchDone,
            on_max_level: n.OnMaxLevel,
            on_warn_log: n.OnWarnLog,
            on_running_summary: n.OnRunningSummary,
        };
        bot_sys::notify_feed::Feed::new(
            target,
            n.MergeMinutes,
            n.DailySendLimit,
            n.SummaryIntervalMinutes,
        )
    }

    /// 当前时刻，两套口径一起给：`ms` 用于算间隔（进程启动起算的单调毫秒），
    /// `day` 用于判跨天重置配额（本地日序号）。
    fn feed_moment(&self) -> bot_sys::notify_feed::Moment {
        let ms = self
            .feed_start
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0);
        let (y, mo, d, ..) = bot_sys::filelog::now_parts6();
        // 日序号用「年 * 512 + 月 * 32 + 日」这种不重复的简单编码，
        // 只为判「是不是同一天」，不需要真实历法值。
        let day = (y as u32) * 512 + (mo as u32) * 32 + (d as u32);
        bot_sys::notify_feed::Moment::new(ms, day)
    }

    /// 把一条 [`Outgoing`] 丢到后台线程真发。
    ///
    /// 不在此处等结果：HTTP 超时 8 秒，等就把界面卡住了。成功失败都回日志。
    fn dispatch_notify(&self, msg: bot_sys::notify_feed::Outgoing) {
        let target = self.feed_target();
        let tx = self.bg_tx.clone();
        let kind_label = msg.kind.label();
        std::thread::spawn(move || {
            let line = match bot_sys::notify::send(&target, msg.kind, &msg.title, &msg.body) {
                Ok(bot_sys::notify::Sent::Ok(code)) => {
                    format!("[Info] 推送已发出（{kind_label}，HTTP {code}）")
                }
                Ok(bot_sys::notify::Sent::Skipped(why)) => {
                    format!("[Info] 推送跳过（{kind_label}）：{why}")
                }
                Err(e) => format!("[Warn] 推送失败（{kind_label}）：{e}"),
            };
            let _ = tx.send(line);
        });
    }

    /// 状态机内部只存了一份 `Target`，取出来给发送线程用。
    fn feed_target(&self) -> bot_sys::notify::Target {
        self.feed.target().clone()
    }

    /// 心跳：每 250ms 由 ticker 调用一次，但真正干活最多 20 秒一次
    /// （与正式版 `WeChatFeed` 的定时器周期一致——合并窗口以分钟计，
    /// 更密的心跳只是白烧 CPU）。
    pub(crate) fn pump_notify(&mut self, cx: &mut Context<Self>) {
        if !self.feed.is_active() {
            return;
        }
        let now_ms = self.feed_moment().ms;
        if now_ms.saturating_sub(self.feed_tick_ms) < 20_000 {
            return;
        }
        self.feed_tick_ms = now_ms;

        let summary = format!(
            "已完成 {} 场（关键 {}）· 用时 {} 秒",
            self.engine_matches, self.engine_key_matches, self.engine_elapsed
        );
        let moment = self.feed_moment();
        let out = self.feed.flush_due(moment, Some(&summary));
        for m in out {
            self.dispatch_notify(m);
        }
        if let Some(warn) = self.feed.take_quota_warning() {
            self.log(format!("[Warn] {warn}"));
            cx.notify();
        }
    }

    /// 「测试发送」：真发一条推送，不在主线程上发。
    ///    /// 走后台线程的原因见 `bg_tx` 的注释：HTTP 超时 8 秒，同步发会把窗口卡死。
    pub(crate) fn notify_test(&mut self, cx: &mut Context<Self>) {
        let n = self.cfg(cx).Notify;
        if n.WebhookUrl.trim().is_empty() {
            self.log("[Warn] 测试发送：还没填 Webhook URL");
            cx.notify();
            return;
        }
        let target = bot_sys::notify::Target {
            url: n.WebhookUrl.clone(),
            instance: n.InstanceName.clone(),
            on_stop: n.OnStop,
            on_error: n.OnError,
            on_match_done: n.OnMatchDone,
            on_max_level: n.OnMaxLevel,
            on_warn_log: n.OnWarnLog,
            on_running_summary: n.OnRunningSummary,
        };
        let tx = self.bg_tx.clone();
        let host = match bot_sys::http::host_of(&n.WebhookUrl) {
            Some(h) => h,
            None => n.WebhookUrl.clone(),
        };
        self.log(format!("[Info] 测试发送 → {host} …"));
        cx.notify();
        // join 不能要：这里必须立刻返回，否则界面还是卡 8 秒。
        std::thread::spawn(move || {
            let msg = match bot_sys::notify::send(
                &target,
                bot_sys::notify::NotifyKind::Test,
                "eFootballBot 测试消息",
                "如果你看到这条，说明推送通道已接通",
            ) {
                Ok(bot_sys::notify::Sent::Ok(code)) => {
                    format!("[Info] 测试发送成功（HTTP {code}）")
                }
                Ok(bot_sys::notify::Sent::Skipped(why)) => {
                    format!("[Warn] 测试发送跳过：{why}")
                }
                Err(e) => format!("[Error] 测试发送失败：{e}"),
            };
            let _ = tx.send(msg);
        });
    }

    /// 「检查更新」：主源清单优先、GitHub 兜底，全在后台线程跑。
    ///
    /// 只检查不下载：替换正在运行的 exe 要独立更新器进程，那是另一件事。
    /// 这里把「有没有新版本、从哪下、校验值是多少」查清楚写进日志，
    /// 用户点「立即更新」时才有真实信息可依据，而不是一个永远灰色的按钮。
    pub(crate) fn check_update(&mut self, cx: &mut Context<Self>) {
        if self.check_rx.is_some() || self.update_busy { return; }
        let u = self.cfg(cx).Update;
        let opts = bot_sys::update::CheckOptions {
            repository: if u.Repository.trim().is_empty() {
                bot_sys::update::DEFAULT_REPOSITORY.to_string()
            } else {
                u.Repository.trim().to_string()
            },
            primary_base_url: if u.PrimaryBaseUrl.trim().is_empty() {
                bot_sys::update::BUILTIN_PRIMARY_BASE_URL.to_string()
            } else {
                u.PrimaryBaseUrl.trim().to_string()
            },
            include_prerelease: u.IncludePrerelease,
            default_mirror: Some(
                bot_sys::update::MIRROR_PREFIXES
                    [self.pick_ix("pick-gh-mirror", 0).min(bot_sys::update::MIRROR_PREFIXES.len() - 1)]
                    .to_string(),
            ),
        };
        let current = APP_VERSION.trim_start_matches('v').to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        self.check_rx = Some(rx);
        self.pending_update = None;
        if self.hotfix_rx.is_none() {
            let base = opts.primary_base_url.clone();
            let data = self.data_dir();
            let (sender, receiver) = std::sync::mpsc::channel();
            self.hotfix_rx = Some(receiver);
            self.hotfix_status = "正在检查签名词表…".into();
            std::thread::spawn(move || {
                let _ = sender.send(hotfix::refresh(&data, &base));
            });
        }
        self.update_status = "正在检查更新…".into();
        cx.notify();
        std::thread::spawn(move || {
            let _ = tx.send(bot_sys::update::check(&opts, &current));
        });
    }

    /// 「立即更新」：下载 → 校验 → 原子交换 → 起新实例 → 本进程退出。
    pub(crate) fn apply_update(&mut self, cx: &mut Context<Self>) {
        if self.update_busy || self.check_rx.is_some() {
            self.log("[Warn] 更新正在进行，请等它结束");
            cx.notify();
            return;
        }
        let info = match self.pending_update.clone() {
            Some(i) => i,
            None => {
                // 没先点「检查更新」就直接点「立即更新」：说明用户不知道要先查。
                // 直接替他查一遍，而不是报「没有可用的更新包」这种废话说。
                self.log("[Info] 还没检查过更新，先查一遍…");
                self.check_update(cx);
                return;
            }
        };

        self.update_busy = true;
        self.update_progress = 0;
        self.update_status = format!("准备下载 v{}…", info.version);
        let tx = self.update_tx.clone();
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                self.update_busy = false;
                self.update_status = format!("[Error] 更新失败：取不到当前 exe 路径（{e}）");
                self.log(self.update_status.clone());
                cx.notify();
                return;
            }
        };
        let temp = self.exe_dir.join("data-beta").join("tmp").join("update");
        let host = info
            .urls
            .first()
            .and_then(|u| bot_sys::http::host_of(u))
            .unwrap_or_else(|| "?".into());
        self.log(format!(
            "[Info] 开始下载 v{}（来源 {host}，约 {:.1} MB，{} 个候选地址）",
            info.version,
            info.total_bytes as f64 / 1_048_576.0,
            info.urls.len()
        ));
        cx.notify();

        std::thread::spawn(move || {
            bot_sys::applier::update_log(&exe, &format!("开始安装已验签版本 {}", info.version));
            let result = download_and_apply(&info, &exe, &temp, &tx, true);
            bot_sys::applier::update_log(&exe, result.as_ref().unwrap_or_else(|e| e));
            // 结论只走 tx：pct 100 记「失败」、255 记「就位并退出」。
            // 再往 bg 发一份就会在运行日志里出现两条一模一样的结论。
            let (code, text) = match result {
                Ok(note) => (255, note),
                Err(e) => (100, format!("[Error] 更新失败：{e}")),
            };
            let _ = tx.send((code, text));
        });
    }

    /// 「下载内核」：镜像链逐个试，成功即装到 `<data>/fastgithub/FastGithub.exe`。
    ///
    /// 38 MB 的包 + 5 个候选地址，串行最坏要几分钟，必须后台跑；进度走
    /// `kernel_tx` 回主线程，界面里只显示当前在做什么，不画进度条。
    pub(crate) fn download_kernel(&mut self, cx: &mut Context<Self>) {
        let data_dir = self.data_dir();
        if self.kernel_busy {
            self.log("[Info] 内核正在下载中，请稍候");
            return;
        }
        if bot_sys::kernel::is_installed(&data_dir) {
            let bytes = bot_sys::kernel::installed_bytes(&data_dir).unwrap_or(0);
            self.log(format!(
                "[Info] 内核已安装（{}，{:.1} MB），重新下载会覆盖",
                bot_sys::kernel::exe_path(&data_dir).display(),
                bytes as f64 / 1_048_576.0
            ));
        }

        self.kernel_busy = true;
        self.kernel_status = format!(
            "正在准备下载 FastGithub {}（约 38 MB，{} 个通道）…",
            bot_sys::kernel::VERSION,
            bot_sys::update::MIRROR_PREFIXES.len() + 1
        );
        cx.notify();

        let tx = self.kernel_tx.clone();
        let data_dir2 = data_dir.clone();
        let mirror = bot_sys::update::MIRROR_PREFIXES
            [self.pick_ix("pick-gh-mirror", 0).min(bot_sys::update::MIRROR_PREFIXES.len() - 1)]
        .to_string();

        std::thread::spawn(move || {
            let r = bot_sys::kernel::download(&data_dir2, Some(&mirror), &mut |line| {
                let _ = tx.send(line);
            });
            let note = match r {
                Ok(p) => format!("[OK] 内核已就绪：{}", p.display()),
                Err(e) => format!("[Error] 内核下载失败：{e}"),
            };
            let _ = tx.send(note);
        });
    }

    /// 统一且幂等的退出收尾链路（`on_app_quit` 与 `shutdown_and_exit` 共用）：
    /// 返回 `true` 表示本次调用首次执行了退出收尾；若已在退出中则返回 `false`。
    /// 1) 保存配置；
    /// 2) 立刻注销 DWM 预览缩略图并停止/join 预览抓帧线程（确保 UI 侧不再持有游戏 HWND 捕获/合成引用）；
    /// 3) 同步等待引擎线程完成确定性收尾（drop WGC/虚拟手柄 → 80ms 缓冲 → 停靠还原 → 恢复物理手柄 → 恢复静音）；
    /// 4) 最后执行 `final_cleanup()` 兜底（若引擎超时未退则跳过可能与活跃 WGC 竞态的窗口还原）。
    pub(crate) fn prepare_for_exit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.exiting {
            return false;
        }
        self.exiting = true;
        if self.runs.live() {
            self.persist_checkpoint();
            self.finish_record(runs::End::Manual, "程序退出");
        }
        self.persist_config(cx);
        self.close_preview(None);
        // 即使 preview_on 为 false，也无条件确保 DWM 缩略图与预览抓帧线程彻底释放。
        self.dwm.detach();
        if let Some(mut cap) = self.preview_cap.take() {
            cap.stop();
        }
        let engine_stopped = self
            .engine
            .shutdown_and_wait(std::time::Duration::from_secs(3));
        final_cleanup_with(engine_stopped);
        true
    }

    /// 走正常退出流程：先按确定性顺序同步完成收尾，再通知 gpui 退出。
    pub(crate) fn shutdown_and_exit(&mut self, cx: &mut Context<Self>) {
        if self.exiting {
            return;
        }
        self.log("[Info] 正在安全收尾并退出…");
        if !self.prepare_for_exit(cx) {
            return;
        }
        cx.notify();
        cx.quit();
        if bot_sys::applier::monitoring() {
            return;
        }
        // 兜底：若 gpui 事件循环异常未能在 2 秒内结束，因 `prepare_for_exit` 已完成清理，
        // 此时再退出不会撕裂引擎线程。
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(2));
            std::process::exit(0);
        });
    }

    /// 「镜像测速」：并发探所有镜像 + 直连，结果按耗时排序写日志。
    ///
    /// 串行最坏 5 × 8 秒 = 40 秒，用户会以为卡死，所以必须并发 + 后台线程。
    pub(crate) fn probe_mirrors(&mut self, cx: &mut Context<Self>) {
        let chosen = bot_sys::update::MIRROR_PREFIXES
            [self.pick_ix("pick-gh-mirror", 0).min(bot_sys::update::MIRROR_PREFIXES.len() - 1)]
        .to_string();
        let tx = self.bg_tx.clone();
        self.log(format!("[Info] 镜像测速：并发探 {} 条线路（含 GitHub 直连）…", bot_sys::update::MIRROR_PREFIXES.len() + 1));
        cx.notify();
        std::thread::spawn(move || {
            let results = bot_sys::update::probe_mirrors(Some(&chosen));
            let mut lines = vec!["[Info] 镜像测速结果（快 → 慢）：".to_string()];
            for r in &results {
                lines.push(format!("    {}", r.summary()));
            }
            match results.first() {
                Some(best) if best.ok() => {
                    lines.push(format!("  最快：{}", best.summary()));
                }
                _ => lines.push("[Warn] 全部线路都不通，检查网络或代理".to_string()),
            }
            let _ = tx.send(lines.join("\n"));
        });
    }

    /// 「设为默认镜像」：把当前下拉选中的镜像记住并落盘。
    ///
    /// 正式版把默认镜像写在内核自己的 `mirror.txt`，这里还留在界面状态里——
    /// 挂机自身不用镜像，只有更新/内核下载用，等内核移植时再一起落盘。
    pub(crate) fn set_default_mirror(&mut self, cx: &mut Context<Self>) {
        let ix = self.pick_ix("pick-gh-mirror", 0);
        let prefix = bot_sys::update::MIRROR_PREFIXES[ix.min(bot_sys::update::MIRROR_PREFIXES.len() - 1)];
        self.log(format!("[Info] 默认镜像已设为 {prefix}（更新下载优先走它）"));
        cx.notify();
    }

    /// 「测量全部」：并发探所有服务器，失败不重试（用户点一次就是想知道当下能不能连）。
    ///
    /// 为什么要并发 + 后台线程：16 台 × 1.5 秒超时 = 24 秒串行，窗口会被冻住。
    /// 并发上限与正式版 `SemaphoreSlim(16)` 对齐。
    pub(crate) fn measure_networks(&mut self, cx: &mut Context<Self>) {
        if self.net_measuring {
            self.log("[Info] 网络测量：上一轮还在跑，等它结束");
            cx.notify();
            return;
        }
        self.net_measuring = true;
        let tx = self.net_tx.clone();
        let log = self.bg_tx.clone();
        let extra = self.net_extra.clone();
        let seeds = bot_sys::servers::seed_servers();
        let total = seeds.len() + extra.len();
        self.log(format!(
            "[Info] 网络测量：并发探 {total} 个服务器（游戏服 ICMP / 更新与候选服 TCP）…",
        ));
        cx.notify();
        std::thread::spawn(move || {
            let mut rows: Vec<(String, bot_sys::netprobe::Method)> = seeds
                .iter()
                .map(|s| {
                    let m = if s.use_icmp {
                        bot_sys::netprobe::Method::Icmp
                    } else {
                        bot_sys::netprobe::Method::Tcp(s.port)
                    };
                    (s.ip.clone(), m)
                })
                .collect();
            for (_, host, is_game) in extra.iter() {
                rows.push((
                    host.clone(),
                    bot_sys::netprobe::Method::for_kind(*is_game),
                ));
            }
            let mut table: Vec<Option<u32>> = vec![None; rows.len()];
            // 每批 32 并发，155 台服务器约 5~7 秒完成
            for (base, chunk) in rows.chunks(32).enumerate() {
                let mut handles = Vec::new();
                for (j, (ip, method)) in chunk.iter().enumerate() {
                    let ip = ip.clone();
                    let method = *method;
                    handles.push((
                        base * 32 + j,
                        std::thread::spawn(move || {
                            let probe = bot_sys::netprobe::Probe::new("", &ip, method);
                            probe.run(1200).0.ms()
                        }),
                    ));
                }
                for (idx, h) in handles {
                    if idx < table.len() {
                        table[idx] = h.join().unwrap_or(None);
                    }
                }
            }
            let reachable = table.iter().filter(|x| x.is_some()).count();
            let best = table.iter().flatten().min().copied();
            let _ = log.send(format!(
                "[Info] 网络测量完成：可达 {reachable}/{} 台{}",
                table.len(),
                match best {
                    Some(ms) => format!("，最快 {ms} ms"),
                    None => "，全部无响应（检查网络 / 代理 / 防火墙）".to_string(),
                }
            ));
            let _ = tx.send(table);
        });
    }

    /// 取消测量：没有真的中断在跑的线程（TCP 建连无法从外部打断），
    /// 只是不再等结果 —— 所以这里如实说明，而不是假装取消了。
    pub(crate) fn cancel_measure(&mut self, cx: &mut Context<Self>) {
        if !self.net_measuring {
            self.log("[Info] 取消测量：当前没有正在进行的测量");
        } else {
            self.log("[Warn] 测量进行中：单台超时 1.2 秒，32 并发分批跑完后自动刷新");
        }
        cx.notify();
    }

    /// 表格的完整行：内置 155 台清单 + 用户添加的。返回 `(名称, 主机, 类型)`。
    pub(crate) fn net_all_rows(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = bot_sys::servers::seed_servers()
            .iter()
            .map(|s| (s.label.clone(), s.ip.clone(), s.kind.clone()))
            .collect();
        for (host, ip, is_game) in self.net_extra.iter() {
            out.push((
                host.clone(),
                ip.clone(),
                if *is_game { "游戏服" } else { "自定义" }.to_string(),
            ));
        }
        out
    }

    /// 点击表头切换排序列 / 升降序。
    pub(crate) fn toggle_net_sort(&mut self, col: usize, cx: &mut Context<Self>) {
        if self.net_sort_col == col {
            self.net_sort_asc = !self.net_sort_asc;
        } else {
            self.net_sort_col = col;
            self.net_sort_asc = true;
        }
        cx.notify();
    }

    fn save_net_custom(&self) {
        let path = self.exe_dir.join("data-beta").join("network-custom.json");
        let hosts: Vec<String> = self.net_extra.iter().map(|(_, h, _)| h.clone()).collect();
        bot_sys::servers::save_custom_targets(&path, &hosts);
    }

    /// 「添加 IP / 域名」：接受 IP、域名，`域名:端口` 不处理（探测方法由类型决定）。
    ///
    /// 只做**格式层面**的校验（非空、无空格、不是明显乱码），能不能连上交给测量。
    /// 用户想加一台连不上的服务器是合法需求（比如想知道「这台是不是真的挂了」）。
    pub(crate) fn add_net_target(&mut self, cx: &mut Context<Self>) {
        let raw = self.ui_text_of("Net.NewTarget", "").trim().to_string();
        if raw.is_empty() {
            self.log("[Warn] 添加监测目标：先在上面输入 IP 或域名");
            cx.notify();
            return;
        }
        if raw.chars().any(|c| c.is_whitespace()) || raw.contains('/') {
            self.log(format!("[Warn] 添加监测目标：`{raw}` 格式不对（只填 IP 或域名，别带空格 / 路径）"));
            cx.notify();
            return;
        }
        if self
            .net_all_rows()
            .iter()
            .any(|(_, host, _)| host.eq_ignore_ascii_case(&raw))
        {
            self.log(format!("[Warn] 添加监测目标：`{raw}` 已经在列表里了"));
            cx.notify();
            return;
        }
        // 手动加的一律按候选服（TCP 443）探：游戏服的 ICMP 端口 5735 只对官方服务器有意义，
        // 用户自己填的目标用 TCP 反而更有参考价值（能连上就说明主机活着）。
        self.net_extra.push((raw.clone(), raw.clone(), false));
        self.net_latency.push(None);
        self.save_net_custom();
        self.set_ui_text("Net.NewTarget", String::new(), cx);
        self.log(format!("[Info] 已添加监测目标：{raw}（已持久化，点「测量全部」测延迟）"));
        cx.notify();
    }

    /// 「移除选中」：只删用户添加的项，内置清单是只读的。
    pub(crate) fn remove_net_target(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.net_selected else {
            self.log("[Warn] 移除选中：先点一行把它选中");
            cx.notify();
            return;
        };
        let builtin = bot_sys::servers::seed_servers().len();
        if ix < builtin {
            self.log(format!(
                "[Warn] 移除选中：第 {} 行是内置清单（只读），只能删自己添加的",
                ix + 1
            ));
            cx.notify();
            return;
        }
        let extra_ix = ix - builtin;
        if extra_ix >= self.net_extra.len() {
            self.log("[Warn] 移除选中：行号已失效（列表变过），重新点一行");
            self.net_selected = None;
            cx.notify();
            return;
        }
        let (name, _, _) = self.net_extra.remove(extra_ix);
        if ix < self.net_latency.len() {
            self.net_latency.remove(ix);
        }
        self.save_net_custom();
        self.net_selected = None;
        self.log(format!("[Info] 已移除监测目标：{name}"));
        cx.notify();
    }

    // --------------------------------------------------------------- 国服礼包码库

    /// 合并云端礼包码库与用户手动添加的礼包码（按礼包码大小写不敏感去重）。
    pub(crate) fn gift_code_all_entries(&self, cx: &App) -> Vec<bot_sys::giftcodes::GiftCodeEntry> {
        let cfg = self.cfg(cx);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for item in &self.gift_codes_lib.codes {
            let key = item.code.trim().to_ascii_uppercase();
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            out.push(item.clone());
        }
        for raw in &cfg.CnGiftCode.CustomCodes {
            let c = raw.trim();
            let key = c.to_ascii_uppercase();
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            out.push(bot_sys::giftcodes::GiftCodeEntry {
                date: "手动添加".to_string(),
                code: c.to_string(),
                note: "本机手动补充".to_string(),
            });
        }
        out
    }

    /// 后台刷新云端礼包码库（主源 R2 → GitHub Raw/镜像 → 本地缓存）。
    pub(crate) fn refresh_gift_codes(&mut self, cx: &mut Context<Self>) {
        if self.gift_codes_busy {
            return;
        }
        self.gift_codes_busy = true;
        self.gift_codes_status = "正在同步礼包码库…".to_string();
        let remote_url = self.cfg(cx).CnGiftCode.RemoteUrl.clone();
        let cache_path = self.exe_dir.join("data-beta").join("gift-codes-cache.json");
        let tx = self.gift_codes_tx.clone();
        std::thread::spawn(move || {
            let res = bot_sys::giftcodes::fetch_library(&remote_url, Some(&cache_path));
            let _ = tx.send(res);
        });
        cx.notify();
    }

    /// 勾选或取消勾选某条礼包码。
    pub(crate) fn toggle_gift_code(&mut self, code: String, cx: &mut Context<Self>) {
        let clean = code.trim().to_string();
        if clean.is_empty() {
            return;
        }
        self.settings.update(cx, |s, cx| {
            let list = &mut s.cfg.CnGiftCode.SelectedCodes;
            if let Some(pos) = list.iter().position(|x| x.eq_ignore_ascii_case(&clean)) {
                list.remove(pos);
            } else {
                list.push(clean.clone());
            }
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    /// 快捷按钮：「全选未领」。
    pub(crate) fn select_gift_codes_unredeemed(&mut self, cx: &mut Context<Self>) {
        let entries = self.gift_code_all_entries(cx);
        self.settings.update(cx, |s, cx| {
            let redeemed: std::collections::HashSet<String> = s
                .cfg
                .CnGiftCode
                .RedeemedCodes
                .iter()
                .map(|x| x.trim().to_ascii_uppercase())
                .collect();
            s.cfg.CnGiftCode.SelectedCodes = entries
                .iter()
                .filter(|e| !redeemed.contains(&e.code.to_ascii_uppercase()))
                .map(|e| e.code.clone())
                .collect();
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    /// 快捷按钮：「全选」。
    pub(crate) fn select_gift_codes_all(&mut self, cx: &mut Context<Self>) {
        let entries = self.gift_code_all_entries(cx);
        self.settings.update(cx, |s, cx| {
            s.cfg.CnGiftCode.SelectedCodes = entries.iter().map(|e| e.code.clone()).collect();
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    /// 快捷按钮：「清空」。
    pub(crate) fn clear_gift_codes_selection(&mut self, cx: &mut Context<Self>) {
        self.settings.update(cx, |s, cx| {
            s.cfg.CnGiftCode.SelectedCodes.clear();
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    /// 手动添加一个临时礼包码并自动勾选。
    pub(crate) fn add_manual_gift_code(&mut self, cx: &mut Context<Self>) {
        let raw = self.ui_text_of("CnGiftCode.ManualCode", "").trim().to_string();
        if raw.is_empty() {
            self.log("[Warn] 添加礼包码：请先输入礼包码内容");
            cx.notify();
            return;
        }
        self.settings.update(cx, |s, cx| {
            if !s
                .cfg
                .CnGiftCode
                .CustomCodes
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&raw))
            {
                s.cfg.CnGiftCode.CustomCodes.insert(0, raw.clone());
            }
            if !s
                .cfg
                .CnGiftCode
                .SelectedCodes
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&raw))
            {
                s.cfg.CnGiftCode.SelectedCodes.push(raw.clone());
            }
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        self.set_ui_text("CnGiftCode.ManualCode", String::new(), cx);
        self.log(format!("[Info] 已添加并勾选礼包码：{raw}"));
        cx.notify();
    }

    /// 运行日志上报兑换成功/已使用时，自动写入「已领」并从待兑换勾选队列移除。
    fn mark_gift_code_redeemed(&mut self, code: &str, cx: &mut Context<Self>) {
        let clean = code.trim();
        if clean.is_empty() {
            return;
        }
        self.settings.update(cx, |s, cx| {
            if !s
                .cfg
                .CnGiftCode
                .RedeemedCodes
                .iter()
                .any(|x| x.eq_ignore_ascii_case(clean))
            {
                s.cfg.CnGiftCode.RedeemedCodes.push(clean.to_string());
            }
            s.cfg
                .CnGiftCode
                .SelectedCodes
                .retain(|x| !x.eq_ignore_ascii_case(clean));
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    /// 本次礼包码会话结束后，自动取消勾选所有已使用/已领取的礼包码并落盘。
    fn prune_redeemed_gift_codes(&mut self, cx: &mut Context<Self>) {
        let mut removed = 0usize;
        self.settings.update(cx, |s, cx| {
            let redeemed: std::collections::HashSet<String> = s
                .cfg
                .CnGiftCode
                .RedeemedCodes
                .iter()
                .map(|x| x.trim().to_ascii_uppercase())
                .collect();
            let before = s.cfg.CnGiftCode.SelectedCodes.len();
            s.cfg
                .CnGiftCode
                .SelectedCodes
                .retain(|x| !redeemed.contains(&x.trim().to_ascii_uppercase()));
            removed = before.saturating_sub(s.cfg.CnGiftCode.SelectedCodes.len());
            if removed > 0 {
                s.dirty = true;
                cx.notify();
            }
        });
        if removed > 0 {
            self.persist_config(cx);
            self.log(format!(
                "[Info] 国服礼包码：已自动取消勾选 {removed} 个已使用礼包码"
            ));
        }
    }

    /// 点表格某行：选中（正式版同一行为）。
    pub(crate) fn select_net_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.net_selected = Some(ix);
        cx.notify();
    }

    /// 未移植动作的统一出口：**明确告诉用户没做**，而不是点了没反应。
    ///
    /// 之前按钮根本没挂 `on_click`，用户点下去毫无反馈——那是最差的一种「假界面」。
    /// 现在哪怕功能没实现，也在运行日志里写清楚是哪一项、缺什么。
    /// 单步排障：暂停态让引擎强行走一拍（观察 + 决策），随后继续暂停。
    ///
    /// 三个拒绝场景都要说清理由，不能只写「无法执行」——
    /// 用户点这个按钮就是为了知道「为什么它不动」。
    pub(crate) fn dev_step(&mut self, cx: &mut Context<Self>) {
        let state = self.runtime.snapshot().state;
        if !self.engine.is_connected() {
            self.log("[Info] 单步：当前没有运行中的挂机。");
            cx.notify();
            return;
        }
        match state {
            RunState::Paused => {}
            RunState::Running => {
                self.log("[Info] 单步：请先暂停（单步只用于暂停状态下看一拍）。");
                cx.notify();
                return;
            }
            _ => {
                self.log("[Info] 单步：当前没有运行中的挂机。");
                cx.notify();
                return;
            }
        }
        if self.engine.send(Msg::cmd_step()) {
            self.log("[Info] 单步：已请求执行一拍。");
        } else {
            self.log("[Error] 单步命令发送失败：引擎线程不可用");
        }
        cx.notify();
    }

    pub(crate) fn action_stub(&mut self, what: &str, detail: &str, cx: &mut Context<Self>) {
        self.log(format!("[Info] {what}：{detail}"));
        cx.notify();
    }

    /// 是否正在跑训练帧采集（开发页按钮文案与置灰用）。
    pub fn collecting_frames(&self) -> bool {
        self.selected_module.as_ref() == ids::INTL_TRAIN_FRAMES
            && self.runtime.snapshot().state != RunState::Idle
    }

    /// 开发页「开始自动采集」：切到训练帧采集模块并启动。
    ///
    /// 为什么不能直接改 `selected_module` 就开跑：`module_id` 只在
    /// `LocalEngine::start` 里读一次，引擎线程里的那个 `Scenario` 之后不会变。
    /// 想换模块只能把线程收掉重建 —— 这里先 `shutdown()` 就是干这个。
    pub(crate) fn dev_collect_start(&mut self, cx: &mut Context<Self>) {
        let state = self.runtime.snapshot().state;
        if state != RunState::Idle {
            self.log("[Info] 训练帧采集：当前有挂机在跑，先停下来再开始采集。");
            cx.notify();
            return;
        }

        if self.engine.is_connected() {
            self.engine.send(Msg::cmd_stop());
            self.engine.shutdown();
            for line in self.engine.drain_log() {
                self.log(line);
            }
        }

        self.select_module(ids::INTL_TRAIN_FRAMES);
        self.log(
            "[Info] 训练帧采集：开始自动导航，采集 主菜单 / 比赛选择页 / 我的联赛 / 锦标赛 / 周活动 五页各一张。",
        );
        self.start(cx);
        cx.notify();
    }

    /// 开发页「立即停止」。
    pub(crate) fn dev_collect_stop(&mut self, cx: &mut Context<Self>) {
        if self.runtime.snapshot().state == RunState::Idle {
            self.log("[Info] 停止采集：当前没有正在进行的采集。");
            cx.notify();
            return;
        }
        self.log("[Info] 训练帧采集：已请求停止。");
        self.stop(cx);
    }

    /// 把日志写进系统剪贴板。
    pub(crate) fn copy_logs(&mut self, cx: &mut Context<Self>) {
        let lines = self.visible_logs();
        let n = lines.len();
        let text = lines.iter().map(logview::Line::plain).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.log(format!("已复制 {n} 行日志到剪贴板"));
        cx.notify();
    }

    /// 把「阻塞的 shell 激活」丢到后台线程。
    ///
    /// ## 为什么必须后台（这是一次真实闪退的根因）
    ///
    /// `ShellExecuteW` 起 `steam://rungameid/…` 走的是 shell 的 DDE/COM 激活，
    /// 它是**同步且会泵 Windows 消息**的。在主线程里调用，等于让 gpui 的事件分发
    /// 重入一遍：外层持有 `App` 的 RefCell 借用，内层再 `borrow_mut()` 就直接 panic
    /// —— 实测 panic 位置 `gpui-ce-0.3.0/src/app/async_context.rs:102:27`，
    /// 消息 `RefCell already borrowed`（`update_entity` 里的 `app.borrow_mut()`）。
    ///
    /// release 配置是 `panic = "abort"`，所以这个 panic 表现为 Windows 事件日志里的
    /// `0xc0000409 / BEX64 / P9:7`（`FAST_FAIL_FATAL_APP_EXIT`），用户看到的是
    /// 「点了『快速打开游戏』就系统卡死、程序闪退」——Steam 冷启动那几秒正是卡死，
    /// 卡死结束时 panic 已经把进程带走。
    ///
    /// 顺带的好处：Steam 冷启动要几十秒，后台起不会让窗口变「未响应」。
    fn shell_bg<F>(&self, what: &'static str, f: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let msg = match f() {
                Ok(detail) => detail,
                Err(e) => format!("[{e}] {what}失败"),
            };
            let _ = tx.send(msg);
        });
    }

    /// 在资源管理器里打开一个目录（不存在就退到上一级已有的目录）。
    pub(crate) fn open_folder(&mut self, dir: &std::path::Path, what: &str, cx: &mut Context<Self>) {
        let mut target = dir.to_path_buf();
        while !target.exists() {
            match target.parent() {
                Some(p) => target = p.to_path_buf(),
                None => {
                    self.log(format!("[Warn] {what}：目录不存在（{}）", dir.display()));
                    cx.notify();
                    return;
                }
            }
        }
        // explorer.exe 也要后台起：它会同步做 COM 初始化，走 UI 线程同样有重入风险。
        let label = what.to_string();
        let shown = target.display().to_string();
        self.shell_bg("打开目录", move || {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
                if std::process::Command::new("explorer.exe")
                    .arg(&target)
                    .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
                    .spawn()
                    .is_ok()
                {
                    return Ok(format!("已打开 {label}：{shown}"));
                }
            }
            std::process::Command::new("explorer.exe")
                .arg(&target)
                .spawn()
                .map(|_| format!("已打开 {label}：{shown}"))
                .map_err(|e| e.to_string())
        });
        cx.notify();
    }

    /// 右栏折叠/展开（挂机页右上角 `>` / `<`）。
    pub(crate) fn toggle_right_panel(&mut self, cx: &mut Context<Self>) {
        // 挂机页与设置类页面各有自己的展开状态：官方截图里挂机页右栏是展开的、
        // 设置类是折叠的，用一个字段会在切页时把两种默认值互相污染。
        if self.mode.right_column() == nav::RightColumn::Full {
            self.right_open = !self.right_open;
        } else {
            self.side_open = !self.side_open;
        }
        cx.notify();
    }

    /// 换上新的一帧预览。
    ///
    /// **必须走这里，不能直接给 `self.preview` 赋值**：新帧要顺手转成
    /// `RenderImage` 并缓存，旧图要登记到 `preview_image_stale` 等下一次
    /// `render` 里用 `Window::drop_image` 摘掉 atlas 纹理。
    /// 少这一步 → atlas 里每帧留一份整帧纹理，挂机越久显存越满。
    fn set_preview_frame(&mut self, bgra: Vec<u8>, w: u32, h: u32) {
        let frame = right_panel::PreviewFrame {
            width: w,
            height: h,
            bgra,
        };
        let new_image = right_panel::preview_to_image(&frame);
        if let Some(old) = std::mem::replace(&mut self.preview_image, new_image) {
            self.preview_image_stale.push(old);
        }
        self.preview = Some(frame);
    }

    /// 展示非正常结束弹窗，并将 Bot 主窗口从最小化/后台拉回前台。
    fn show_abnormal_stop_modal(&mut self, mut report: abnormal_stop::AbnormalStopReport) {
        self.last_abnormal_summary = Some(report.format_summary());
        let frame_size = report.frame.as_ref().map(|(_, w, h)| (*w, *h));
        let image = report.frame.take().and_then(|(bgra, width, height)| {
            let pf = right_panel::PreviewFrame {
                width,
                height,
                bgra,
            };
            right_panel::preview_to_image(&pf)
        });
        if let Some(old_modal) = self.abnormal_stop_modal.take() {
            if let Some(old_img) = old_modal.image {
                self.preview_image_stale.push(old_img);
            }
        }
        if let Some(p) = &report.saved_png {
            self.log_at(
                bot_sys::LogLevel::Warn,
                &format!(
                    "非正常结束已截取现场状态帧：{}（简易判断：{}）",
                    p.display(),
                    report.diagnosis.category
                ),
            );
        }
        self.abnormal_stop_modal = Some(AbnormalStopModalState {
            report,
            image,
            frame_size,
            copied: false,
        });
        // 返回 Bot：拉起并前置当前进程主窗口，同时标记在下一帧 render 再调用 GPUI activate_window
        let _ = bot_sys::bring_current_process_window_to_front();
        self.pending_activate_window = true;
    }

    /// 从错误现场跳转时关闭遮罩，复用正常导航，不改采集开关、不提交反馈。
    fn open_error_help(&mut self, mode: NavMode, cx: &mut Context<Self>) {
        self.close_abnormal_stop_modal();
        self.start_blocked_modal = None;
        self.proxy_deployed_modal = None;
        self.proxy_guide_modal = None;
        self.log_detail_modal = None;
        self.log_context_menu = None;
        self.update_dialog = false;
        self.runs.panel = None;
        self.runs.toast = None;
        self.close_search();
        self.goto(mode, cx);
    }

    fn update_failed(&self) -> bool {
        self.update_status.starts_with("检查更新失败")
            || self.update_status.starts_with("[Error] 更新失败")
    }

    fn error_help(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let enabled = self.settings.read_with(cx, |s, _| {
            (s.cfg.FrameDump.Enabled, s.cfg.Learning.CollectSuspicious)
        });
        v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(px(7.))
            .p(px(10.))
            .rounded(px(ui::R_MD))
            .bg(ui::c(ui::BG_APP))
            .border_1()
            .border_color(ui::c(ui::BORDER_CARD))
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(ui::c(ui::TEXT_STRONG))
                    .child(screenshot_advice(enabled)),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(ui::clickable(
                        ui::btn_sm_outline("开发者选项"),
                        "error-help-dev",
                        cx,
                        |me, cx| me.open_error_help(NavMode::DevTools, cx),
                    ))
                    .child(ui::clickable(
                        ui::btn_primary_sm("前往反馈"),
                        "error-help-feedback",
                        cx,
                        |me, cx| me.open_error_help(NavMode::Feedback, cx),
                    )),
            )
            .into_any_element()
    }

    /// 关闭非正常结束弹窗并登记释放其 GPUI sprite atlas 纹理。
    fn close_abnormal_stop_modal(&mut self) {
        if let Some(old_modal) = self.abnormal_stop_modal.take() {
            if let Some(old_img) = old_modal.image {
                self.preview_image_stale.push(old_img);
            }
        }
    }

    /// 清掉预览图（关预览 / 切到 DWM 接管时）。
    fn clear_preview_frame(&mut self) {
        self.preview = None;
        if let Some(old) = self.preview_image.take() {
            self.preview_image_stale.push(old);
        }
    }

    /// 把 `preview_image_stale` 里攒下的旧纹理从 atlas 摘掉。
    ///
    /// 只有拿到 `&mut Window` 的地方能调（`drop_image` 需要 window 才能清
    /// 当前窗口那一份），所以放在 `render` 开头跑。
    fn flush_stale_preview_images(&mut self, window: &mut Window) {
        if self.preview_image_stale.is_empty() {
            return;
        }
        for old in std::mem::take(&mut self.preview_image_stale) {
            let _ = window.drop_image(old);
        }
    }

    /// DWM 缩略图的一拍：注册 / 摆放 / 自检 / 回退。
    ///
    /// 对齐正式版 `MainWindow.Preview.cs` 的 `TryStartDwmPreview` +
    /// `UpdateDwmPlacement` 两段逻辑，节拍挂在 250ms 的 ticker 上。
    fn tick_dwm_preview(&mut self) {
        let dest = self.self_hwnd.get();
        // 主窗口句柄要等首帧 canvas paint 之后才有。
        if dest == 0 {
            return;
        }

        // 游戏窗口句柄每拍探一次，**放在 `visible` / `dwm_rect` 两道早退之前**：
        // 那两道在页面切走、右栏折叠时会命中，而 `ensure_preview_capture()`
        // 要用这个值起帧流抓帧线程 —— 停在旧值上就会拿一个已经失效的句柄去建
        // WGC，线程建不起来又每拍重建。
        // 仅在尚未缓存句柄或旧句柄失效时才枚举系统顶层窗口（EnumWindows），
        // 避免每 250ms 全桌面扫描一次。
        let src = if self.game_hwnd != 0 && is_window_alive(self.game_hwnd) {
            self.game_hwnd
        } else {
            find_game_window_for(Some(self.region)).unwrap_or(0)
        };
        self.game_hwnd = src;
        if src != 0 {
            self.preview_had_window = true;
            self.env.game_found = true;
        } else {
            self.env.game_found = false;
            if self.preview_on
                && (self.preview_had_window
                    || self.dwm.is_attached()
                    || self.preview_cap.is_some())
            {
                self.close_preview(Some("检测到游戏窗口已关闭，已自动关闭实时预览"));
                return;
            }
        }

        // 是否应该显示：预览开关 + 右栏此刻真的是展开的。
        // 三态各用各的开关（`right_open` 管挂机页，`side_open` 管设置类页面），
        // 混用会出现「点了折叠但缩略图还浮在那里」。
        let visible = self.preview_on
            && match self.mode.right_column() {
                nav::RightColumn::Hidden => false,
                nav::RightColumn::Full => self.right_open,
                nav::RightColumn::Collapsed => self.side_open,
            };

        if !visible {
            self.dwm.hide();
            self.dwm_active = false;
            return;
        }
        let Some(rect) = self.dwm_rect.get() else {
            // 布局还没跑（刚切页/刚展开），这一拍不动。
            return;
        };

        // 源窗口还找得到吗？（上面已经探过并存进 `game_hwnd`）
        let src = self.game_hwnd;

        // ── 游戏被关掉（或从来没起来）──────────────────────────────
        //
        // 这是「关上游戏、预览没关，日志就无限跳」的那条路：缩略图注册时的源
        // 句柄已经失效，但 `PreviewHost` 仍然 `is_attached()`，于是每一拍都进
        // `place()` → `source_alive()` 失败 → 计数 → `Lost` → 打日志 →
        // 250ms 后再来一遍，一秒四条，一直刷到用户手动关预览为止。
        //
        // 正确处理是**把缩略图注销掉**（`PreviewHost` 换成全新的，旧的在 Drop
        // 里 `DwmUnregisterThumbnail`），然后把这个会话标成失败并只打一条。
        // 之后靠 `dwm_failed` 锁住，不再每拍重试；游戏重新起来（`src != 0`）
        // 立刻清标记，不等退避到期 —— 用户重开游戏就该马上恢复画面。
        if src == 0 {
            if self.dwm.is_attached() {
                self.dwm = dwm_preview::PreviewHost::new();
            }
            self.dwm_active = false;
            if !self.dwm_failed {
                self.dwm_failed = true;
                self.dwm_retry_ms = 0;
                self.dwm_lost_logged = true;
                self.log("[Info] 未找到游戏窗口，实时预览已暂停（重新打开游戏后自动恢复）");
            }
            return;
        }

        // 失败过就退避 3 秒再试，别每拍重走一遍。
        //
        // 注意条件**不能**再带 `!self.dwm.is_attached()`：进入 `Lost` 之后缩略图
        // 仍然注册着（只 hide、不 unregister），带上这个条件等于退避永远不生效，
        // 实测 70 秒刷了 268 条日志。
        let now = self.self_hwnd_ms();
        if self.dwm_failed && now < self.dwm_retry_ms {
            return;
        }
        if self.dwm_failed {
            // 退避到期：清掉累计的 unhealthy（否则下一拍立刻又判 Lost，
            // 永远出不来），允许真正重试一次。
            self.dwm.reset_health();
            self.dwm_failed = false;
        }

        // 源窗口换了（游戏重启）就重注册。
        if !self.dwm.is_attached() || self.dwm.source_handle() != src {
            match self.dwm.attach(dest, src) {
                Ok(()) => {
                    self.dwm_failed = false;
                    self.dwm_active = true;
                    self.dwm_lost_logged = false;
                    self.log(format!(
                        "[Info] 实时画面已开启（DWM 缩略图，源 #0x{src:X}）"
                    ));
                    // DWM 接管后帧流线程没有意义了，收掉省一份 WGC 会话。
                    if let Some(mut cap) = self.preview_cap.take() {
                        cap.stop();
                    }
                }
                Err(e) => {
                    self.dwm_failed = true;
                    self.dwm_retry_ms = now.saturating_add(3000);
                    self.dwm_active = false;
                    if !self.dwm_lost_logged {
                        self.dwm_lost_logged = true;
                        self.log(format!(
                            "[Info] 实时画面使用帧流预览（DWM 缩略图不可用：{e}）"
                        ));
                    }
                    return;
                }
            }
        }

        match self.dwm.place(rect) {
            dwm_preview::Placement::Ok => {
                self.dwm_active = true;
                self.dwm_lost_logged = false;
            }
            dwm_preview::Placement::Lost => {
                self.dwm.detach();
                self.dwm_active = false;
                self.dwm_failed = true;
                self.dwm_retry_ms = self.self_hwnd_ms().saturating_add(3000);
                if !self.dwm_lost_logged {
                    self.dwm_lost_logged = true;
                    self.log("[Info] 系统 DWM 缩略图暂时不可用，等待游戏窗口恢复后自动重连");
                }
            }
        }
    }

    /// 取一个单调毫秒（DWM 重连节流用，不需要绝对墙钟）。
    fn self_hwnd_ms(&self) -> u64 {
        use std::sync::OnceLock;
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
    }

    /// 开/关实时预览抓帧。关掉时把上一帧清掉，避免停在一个过时画面。
    ///
    /// ## 为什么要有独立的预览抓帧线程
    ///
    /// 引擎那条帧通道只在「开始挂机」之后才有帧。用户想确认「认没认到游戏窗口」
    /// 时通常会先去点预览，而这时引擎根本没跑 —— 于是只看到一个空框写
    /// 「预览未开启」，被当成功能坏了（实机反馈 2026-12-01）。
    ///
    /// 现在另起一条只读抓帧线程：不碰手柄、不碰 OCR、不改引擎状态。
    /// 引擎在跑时仍优先用引擎的帧（那是真正喂给 OCR 的那一张）。
    /// 关闭实时预览并注销 DWM 缩略图、停止帧流抓帧线程（幂等）。
    pub(crate) fn close_preview(&mut self, reason: Option<&str>) {
        if !self.preview_on {
            return;
        }
        self.preview_on = false;
        self.preview_had_window = false;
        if let Some(mut cap) = self.preview_cap.take() {
            cap.stop();
        }
        // 关预览就把缩略图**注销**，不是只 hide。
        //
        // 只 hide 的话 `PreviewHost` 一直持着 `DwmRegisterThumbnail` 的句柄，
        // 而 DWM 会继续为这个源维持一份合成表面 —— 预览关着、游戏还在跑，
        // 照样白占显存。换成新的 `PreviewHost` 让旧的走 `Drop` →
        // `DwmUnregisterThumbnail`。
        self.dwm = dwm_preview::PreviewHost::new();
        self.dwm_active = false;
        self.dwm_failed = false;
        self.dwm_retry_ms = 0;
        self.dwm_lost_logged = false;
        self.preview_err_logged = false;
        self.clear_preview_frame();
        let _ = self.engine.take_frame();
        if let Some(msg) = reason {
            self.log(format!("[Info] {msg}"));
        } else {
            self.log("[Info] 已关闭实时预览");
        }
    }

    pub(crate) fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview_on {
            self.close_preview(None);
        } else {
            self.preview_on = true;
            self.preview_had_window = false;
            // 重新开预览要重置「DWM 失败过」的标记 —— 用户手动重试就该真的重试一次
            // （比如刚才游戏窗口被停靠着，现在搬回来了）。
            self.dwm_failed = false;
            self.dwm_retry_ms = 0;
            self.dwm_lost_logged = false;
            self.preview_err_logged = false;
            self.preview_last_ms = 0;
            self.log("[Info] 已开启实时预览");
        }
        cx.notify();
    }

    /// 帧流预览按需起线程（DWM 接管时不必抓帧，省一份 WGC 会话与 CPU）。
    fn ensure_preview_capture(&mut self, _cx: &App) {
        // 线程自己退出过（抓帧器建不起来 / 重建失败）就丢掉重起 ——
        // 只看 `is_some()` 的话，线程死了槽位永远是空的，预览永久黑屏。
        if let Some(cap) = self.preview_cap.as_ref() {
            if !cap.is_finished() {
                return;
            }
        }
        if let Some(mut dead) = self.preview_cap.take() {
            dead.stop();
        }
        let backend = "wgc";
        // 没游戏窗口就**别起线程**。
        //
        // 以前这里是 `find_game_window().unwrap_or(0)` 直接把 0 传下去：WGC 后端
        // 在 `hwnd==0` 时立刻报错退出，于是 `preview_cap` 每拍被判「线程没了 →
        // 重建」→ 每拍一条 `[Warn] 预览抓帧启动失败`。用户关掉游戏、预览没关，
        // 日志就这么无限跳下去。
        //
        // 现在统一用 `tick_dwm_preview` 探到的 `game_hwnd`：没有窗口就静默返回，
        // 等窗口出现（游戏重开）自然在下一拍起线程。
        let hwnd = if self.game_hwnd != 0 {
            self.game_hwnd
        } else {
            // 兜底自查一次（`tick_dwm_preview` 在右栏不可见/布局未就绪时会提前
            // return，没机会更新 `game_hwnd`）。找不到就静默等下一拍。
            let h = find_game_window_for(Some(self.region)).unwrap_or(0);
            self.game_hwnd = h;
            h
        };
        if hwnd == 0 {
            return;
        }
        let interval: u32 = 300;
        match preview::PreviewCapture::start(backend, hwnd, interval) {
            Ok(cap) => {
                self.preview_cap = Some(cap);
                self.preview_err_logged = false;
            }
            Err(e) => {
                // 失败也只说一次：这个函数每 250ms 就会被调，重复打就是刷屏。
                if !self.preview_err_logged {
                    self.preview_err_logged = true;
                    self.log(format!("[Warn] 预览抓帧启动失败：{e}"));
                }
            }
        }
    }

    /// 正在录制哪个热键（`None` = 没在录）。
    pub fn hotkey_capturing(&self) -> Option<bool> {
        self.hotkey_capture
    }

    /// 挂机页那个按钮上的文案：`暂停/终止热键 F10`。
    pub fn hotkey_label(&self, cx: &App) -> String {
        if self.hotkey_capture == Some(false) {
            return "按下目标键…".to_string();
        }
        format!("暂停/终止热键 {}", self.cfg(cx).Hotkey.display_string())
    }

    /// 开始录制主热键 / 恢复热键。`resume = true` 录恢复键。
    ///
    /// 录制期间钩子仍在工作，但 `CAPTURING` 为真时任何非修饰键都会被当成
    /// 「用户想要的键」上报，不再匹配已有热键 —— 否则录 F10 时按下去就先把挂机停了。
    pub(crate) fn hotkey_record(&mut self, resume: bool, cx: &mut Context<Self>) {
        match self.hotkey.as_ref() {
            Some(h) => {
                h.begin_capture();
                self.hotkey_capture = Some(resume);
                self.log(if resume {
                    "[Info] 正在录制恢复热键：按任意键或鼠标键（Esc 取消）"
                } else {
                    "[Info] 正在录制暂停/终止热键：按任意键或鼠标键（Esc 取消）"
                });
            }
            None => {
                self.log("[Warn] 全局热键未启用或注册失败，先在下面打开开关并重启程序");
            }
        }
        cx.notify();
    }

    /// 热键配置改了之后重新装钩子（旧的先卸、再按新配置装）。
    ///
    /// 为什么必须重装：`SetWindowsHookEx` 的钩子只按「类型」注册，规格存在
    /// 本模块的全局原子量里；原子量虽然立刻生效，但开关从关到开需要真的装钩子。
    pub(crate) fn hotkey_reload(&mut self, cx: &mut Context<Self>) {
        let cfg = self.cfg(cx).Hotkey;
        // 先卸：`Drop` 会等待泵消息线程退出，避免和新钩子抢配置。
        self.hotkey = None;
        if cfg.Enabled {
            let spec =
                |vk: i32, mods: i32, mouse: bool| bot_sys::hotkey::HotkeySpec::new(vk, mods, mouse);
            self.hotkey = bot_sys::hotkey::HotkeyListener::start(
                spec(cfg.VirtualKey, cfg.Modifiers, cfg.IsMouse),
                spec(cfg.ResumeVirtualKey, cfg.ResumeModifiers, cfg.ResumeIsMouse),
            );
            self.log(if self.hotkey.is_some() {
                format!(
                    "[Info] 全局热键已生效：{} / 恢复 {}",
                    cfg.display_string(),
                    cfg.resume_display_string()
                )
            } else {
                "[Warn] 全局热键注册失败（系统拒绝了低级钩子）".to_string()
            });
        } else {
            self.log("[Info] 全局热键已关闭");
        }
        cx.notify();
    }

    /// 切深浅色（左栏「主题与外观」）。
    pub(crate) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        // 本程序的界面颜色全部是 `ui::c(深色值)` 走 token 表出来的，
        // 只改 gpui 组件库的 Theme 是看不出任何变化的 —— 两件都要做。
        ui::set_dark(self.dark);
        if self.dark {
            gpui::component::Theme::change(gpui::component::ThemeMode::Dark, None, cx);
            self.log("已切到深色主题");
        } else {
            gpui::component::Theme::change(gpui::component::ThemeMode::Light, None, cx);
            self.log("已切到浅色主题");
        }
        cx.notify();
    }

    /// 左栏「窗口防卡死」的实际动作：把游戏窗口拉回屏幕内并置顶一次。
    pub(crate) fn park_window(&mut self, cx: &mut Context<Self>) {
        match find_game_window() {
            Some(hwnd) => match bot_sys::winpos::move_onscreen(hwnd) {
                Ok((x, y)) => {
                    self.log(format!("[Info] 已把游戏窗口移回屏幕内：({x}, {y})"));
                }
                Err(err) => self.log(format!("[Warn] 窗口校正失败：{err}")),
            },
            None => self.log("[Warn] 窗口防卡死：没有找到游戏窗口"),
        }
        cx.notify();
    }

    /// 开关当前值：先看运行期覆盖表，没有就读配置。
    fn toggle_value(&self, cx: &App, key: &'static str) -> bool {
        if let Some((_, v)) = self.toggles.iter().find(|(k, _)| *k == key) {
            return *v;
        }
        cfg_bool(&self.cfg(cx), key).unwrap_or_else(|| Self::default_on(key))
    }

    /// 翻转开关并写回配置（能映射到配置的才写，其余是纯前端状态）。
    /// 一个能点开的下拉（外观 + 浮层选项 + 选中回写）。
    ///
    /// `key` 是全局唯一的元素 id，同时用来记「现在开着哪个」。
    #[allow(clippy::too_many_arguments)]
    pub fn picker(
        &self,
        key: &'static str,
        value: impl Into<SharedString>,
        options: &'static [&'static str],
        selected: usize,
        width: f32,
        cx: &Context<Self>,
        on_pick: impl Fn(&mut Self, usize, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        ui::select(
            key,
            value,
            options,
            selected,
            width,
            self.is_select_open(key),
            cx,
            on_pick,
        )
    }

    /// 选项随时间变的下拉（日志文件列表）：外观与 [`picker`] 完全一致，
    /// 只是选项是运行时算出来的 `Vec<SharedString>` 而不是 `&'static [...]`。
    pub fn picker_dyn(
        &self,
        key: &'static str,
        value: impl Into<SharedString>,
        options: Vec<SharedString>,
        selected: usize,
        width: f32,
        cx: &Context<Self>,
        on_pick: impl Fn(&mut Self, usize, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        ui::select_owned(
            key,
            value,
            options,
            selected,
            width,
            self.is_select_open(key),
            cx,
            on_pick,
        )
    }

    fn stud_count_picker(
        &self,
        key: &'static str,
        count: i32,
        cx: &Context<Self>,
        apply: fn(&mut AppConfig, i32),
    ) -> AnyElement {
        let selected = stud_count_index(count);
        let picker = self.picker(
            key,
            format!("{count} 名"),
            STUD_LABELS,
            selected,
            136.,
            cx,
            move |me, ix, cx| {
                if let Some(&value) = STUD_VALUES.get(ix) {
                    me.stud_editing.remove(key);
                    me.set_cfg(cx, |cfg| apply(cfg, value));
                } else {
                    me.stud_editing.insert(key);
                }
                me.queue_text_field_sync(key);
                cx.notify();
            },
        );
        if self.stud_editing.contains(key) || selected == STUD_VALUES.len() {
            v_flex()
                .gap(px(5.))
                .child(picker)
                .child(self.text_input(key, Some(136.)))
                .into_any_element()
        } else {
            picker
        }
    }

    /// 数字型下拉：`labels` 与 `values` 等长，选中第 `ix` 项就把 `values[ix]` 交给 `apply`。
    ///
    /// 为什么用 `fn` 指针而不是 `FnMut` 闭包：这些回写全都是「改某个字段」这一种形状，
    /// 没有捕获。用 fn 指针能省掉每个调用点的 `move` 与生命周期噪声。
    pub fn picker_num(
        &self,
        key: &'static str,
        value: impl Into<SharedString>,
        labels: &'static [&'static str],
        values: &'static [i32],
        current: i32,
        width: f32,
        cx: &Context<Self>,
        apply: fn(&mut AppConfig, i32),
    ) -> AnyElement {
        let selected = values.iter().position(|v| *v == current).unwrap_or(0);
        self.picker(key, value, labels, selected, width, cx, move |me, ix, cx| {
            let v = values[ix];
            me.set_cfg(cx, |c| apply(c, v));
        })
    }

    /// 字符串型下拉（难度、加成等级这类）。
    pub fn picker_str(
        &self,
        key: &'static str,
        value: impl Into<SharedString>,
        labels: &'static [&'static str],
        current: &str,
        width: f32,
        cx: &Context<Self>,
        apply: fn(&mut AppConfig, String),
    ) -> AnyElement {
        let selected = labels.iter().position(|v| *v == current).unwrap_or(0);
        self.picker(key, value, labels, selected, width, cx, move |me, ix, cx| {
            let v = labels[ix].to_string();
            me.set_cfg(cx, |c| apply(c, v));
        })
    }

    /// 纯前端下拉的当前下标（没选过就用 `default`）。
    pub fn pick_ix(&self, key: &'static str, default: usize) -> usize {
        self.picks
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or(default)
    }

    /// 记住纯前端下拉的选择。值没变就不通知，避免无意义重绘。
    pub fn set_pick(&mut self, key: &'static str, ix: usize, cx: &mut Context<Self>) {
        match self.picks.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => {
                if slot.1 == ix {
                    return;
                }
                slot.1 = ix;
            }
            None => self.picks.push((key, ix)),
        }
        if key == "pick-rp-filter" {
            self.log_scroll = gpui::UniformListScrollHandle::new();
        }
        cx.notify();
    }

    /// 某个下拉此刻是不是展开着（`ui::select` 的 `open` 参数直接用它）。
    pub fn is_select_open(&self, key: &str) -> bool {
        self.select_open.as_ref().map(|k| k.as_ref() == key).unwrap_or(false)
    }

    // ---------------- 日志历史页 ----------------

    /// `logs` 目录（与正式版一致：exe 同级 `logs\`，拷走整个文件夹时日志跟着走）。
    pub fn log_dir(&self) -> PathBuf {
        bot_sys::filelog::log_dir(&self.exe_dir)
    }

    /// 重新扫描日志目录，并默认选中当前正在写的那个文件。
    ///
    /// 与正式版 `RefreshLogFileList` 一致：按创建时间倒序；选中的优先是
    /// `FileLogger.CurrentLogPath`，其次是第一条。扫描与读尾都丢进后台线程，
    /// UI 只发起请求并立刻把状态改成「正在载入日志…」，结果从 `log_rx` 回主线程。
    pub(crate) fn refresh_log_files(&mut self, cx: &mut Context<Self>) {
        self.log_req_seq = self.log_req_seq.wrapping_add(1);
        let seq = self.log_req_seq;
        self.log_status = "正在载入日志…".into();
        cx.notify();

        let dir = self.log_dir();
        let current = self.filelog.as_ref().map(|l| l.path().to_path_buf());
        let tx = self.log_tx.clone();
        std::thread::spawn(move || run_log_refresh(seq, dir, current, tx));
    }

    /// 载入第 `ix` 个文件的尾部（后台线程读尾 + 数总行数，分阶段回传）。
    ///
    /// 只取末尾 5000 行：Debug 级跑 8 小时能写几十万行，全量渲染会卡死界面 ——
    /// 而那正是用户最需要它响应的时刻。
    pub(crate) fn load_log_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(info) = self.log_files.get(ix) else {
            return;
        };
        let path = info.path.clone();
        self.log_req_seq = self.log_req_seq.wrapping_add(1);
        let seq = self.log_req_seq;
        self.log_sel = ix;
        self.log_status = "正在载入日志…".into();
        cx.notify();

        let tx = self.log_tx.clone();
        std::thread::spawn(move || run_log_tail(seq, path, tx));
    }

    /// 后台结果落地：序号对不上（用户已切走/刷新）直接丢弃。
    fn apply_log_msg(&mut self, msg: LogBgMsg) {
        match msg.kind {
            LogBgKind::Files { files, sel } => {
                self.log_files = files;
                if self.log_files.is_empty() {
                    self.log_sel = 0;
                    self.log_lines.clear();
                    self.log_total = 0;
                    self.log_status = "暂无日志文件".into();
                } else {
                    self.log_sel = sel.min(self.log_files.len() - 1);
                }
            }
            LogBgKind::Tail { path, lines } => {
                // 文件头那几行（`# 注释` / `session:` / `pid:` / `logs:`）不是日志行，
                // 已经在后台 `parse_line` 时滤掉；这里先快速显示末尾行，精确总行数
                // 随后由 `Total` 校准。
                self.log_lines = lines;
                self.log_total = self.log_lines.len() as u64;
                self.log_status = format!(
                    "{} | 末尾 {} 条日志（正在统计总行数…）",
                    path.display(),
                    self.log_lines.len()
                );
            }
            LogBgKind::Total { path, total } => {
                self.log_total = total;
                self.log_status = log_status_text(&path, self.log_lines.len(), total);
            }
            LogBgKind::ReadError { path, msg } => {
                self.log_lines.clear();
                self.log_total = 0;
                self.log_status = format!("{} | {msg}", path.display());
            }
            LogBgKind::CountError { path, msg } => {
                // 已显示的行保留，只在状态行标注统计失败，不崩溃。
                self.log_status = format!("{} | {msg}", path.display());
            }
        }
    }

    /// 删除第 `ix` 个日志文件。
    ///
    /// 正式版同款规则：**当前正在写的文件不能删**（Windows 上其实删得掉，
    /// 但写指针会继续指向已删除的 inode，后面整段日志静默丢失）。
    pub(crate) fn delete_log_file(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(info) = self.log_files.get(ix) else {
            return;
        };
        let name = info.name.clone();
        let path = info.path.clone();
        if let Some(cur) = self.filelog.as_ref().map(|l| l.path().to_path_buf()) {
            if cur == path {
                self.log_at(
                    bot_sys::LogLevel::Warn,
                    "当前正在写入的日志文件不能删除。",
                );
                cx.notify();
                return;
            }
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                self.log_at(bot_sys::LogLevel::Info, format!("已删除日志：{name}"));
                self.refresh_log_files(cx);
            }
            Err(e) => {
                self.log_at(
                    bot_sys::LogLevel::Error,
                    format!("删除日志失败：{e}"),
                );
                cx.notify();
            }
        }
    }

    /// 生成诊断反馈包（对齐正式版 `BtnDiagReport_Click`）。
    ///
    /// 采集在后台线程跑：systeminfo + 几条 PowerShell + wevtutil，最坏一分多钟。
    /// 同步做的话窗口会白掉，用户以为死了。进度用单独的通道回主线程，
    /// 因为这里要更新的是「状态行」而不是运行日志。
    pub(crate) fn diag_report(&mut self, note: String, include_frames: bool, cx: &mut Context<Self>) {
        if self.diag_busy {
            self.log("[Info] 反馈包正在生成，稍等…");
            cx.notify();
            return;
        }
        self.diag_busy = true;
        self.diag_status = "正在准备反馈包，可最小化此窗口。请保持主程序运行。".into();
        self.log("[Info] 开始收集诊断信息…");
        cx.notify();

        let exe_dir = self.exe_dir.clone();
        let data_dir = bot_core::config::AppConfig::config_path(&exe_dir)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| exe_dir.clone());
        let log_dir = self.log_dir();
        let version = APP_VERSION.to_string();
        if let Some(logger) = &mut self.filelog {
            logger.flush();
        }
        let snapshot = self.feedback_snapshot(cx);
        let trace = self.engine.trace.snapshot();
        let previous = self.engine.previous_failure.as_ref()
            .filter(|(at,_)|at.elapsed().as_secs()<3600)
            .map(|(_,s)|s.clone());
        let progress_tx = self.diag_tx.clone();
        let done_tx = self.diag_tx.clone();

        std::thread::spawn(move || {
            let result = bot_sys::diag::collect_with_context(
                &exe_dir,
                &data_dir,
                &log_dir,
                &version,
                &note,
                bot_sys::diag::Context { snapshot: &snapshot, include_frames,
                    trace: feedback::trace_bundle(&trace,previous.as_ref(),include_frames) },
                |step| {
                    let _ = progress_tx.send(DiagMsg::Progress(step.to_string()));
                },
            );
            let _ = done_tx.send(DiagMsg::Done(result));
        });
    }

    /// 诊断报告根目录（`<data>/DiagReport`）。
    /// 数据目录：`<exe_dir>/data-beta`。与 `AppConfig::config_path` 的上层一致。
    pub fn data_dir(&self) -> PathBuf {
        bot_core::config::AppConfig::config_path(&self.exe_dir)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.exe_dir.join("data-beta"))
    }

    pub fn diag_root(&self) -> PathBuf {
        bot_core::config::AppConfig::config_path(&self.exe_dir)
            .parent()
            .map(|p| p.join("DiagReport"))
            .unwrap_or_else(|| self.exe_dir.join("DiagReport"))
    }

    /// 日志筛选档位（`全部 / Info / Warn / Error`）。
    ///
    /// 「全部」直接返回全部行；其余档按严重度**下限**过滤（选 Warn 只留 Warn+Error，
    /// 与正式版 `PassesLogFilter` 同义）。
    pub fn log_lines_filtered(&self) -> Vec<(String, String, String)> {
        let pick = self.pick_ix("pick-log-filter", 0);
        let min = match pick {
            1 => 1u8, // Info：Info/Success 及以上
            2 => 2,   // Warn
            3 => 3,   // Error
            _ => 0,   // 全部（含 Debug）
        };
        if min == 0 {
            return self.log_lines.clone();
        }
        self.log_lines
            .iter()
            .filter(|(_, lv, _)| bot_sys::filelog::severity(bot_sys::filelog::level_from_tag(lv)) >= min)
            .cloned()
            .collect()
    }

    /// 取一个可编辑输入框（外观已按官方对齐）。key 见 `text_fields::SPECS`。
    ///
    /// 宽 `None` = 占满父容器。
    pub fn text_input(&self, key: &str, width: Option<f32>) -> AnyElement {
        match self.texts.get(key) {
            Some(state) => ui::text_input(state, width).into_any_element(),
            // 键写错时降级成只读框，绝不 panic、绝不留空位。
            None => ui::text_field("").into_any_element(),
        }
    }

    /// 输入框改动 → 写配置（不落盘，等失焦/回车）。
    ///
    /// 返回 `true` 表示确实写进去了。解析失败返回 `false`，输入框里的字保留
    /// 让用户继续改 —— 敲到一半的「1」不该被强行改回「4」。
    pub(crate) fn apply_text_field(
        &mut self,
        key: &'static str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let (valid, changed) = self.settings.update(cx, |s, cx| {
            let res = s.apply_text_value(key, text);
            if res.1 {
                cx.notify();
            }
            res
        });
        if changed {
            cx.notify();
        }
        valid
    }

    /// 纯 UI 文本（没有配置字段的那些框）。
    pub(crate) fn set_ui_text(&mut self, key: &'static str, text: String, _cx: &mut Context<Self>) {
        match self.ui_text.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = text,
            None => self.ui_text.push((key, text)),
        }
    }

    /// 取纯 UI 文本（没有就用兜底值）。
    pub fn ui_text_of(&self, key: &str, fallback: &str) -> String {
        self.ui_text
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| fallback.to_string())
    }

    /// 改配置并立刻落盘。
    ///
    /// 下拉选中就是一次真正的配置变更 —— 不落盘的话用户改完重启又变回去了，
    /// 那种「假设置」比没有设置更气人。
    pub fn set_cfg(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut AppConfig)) {
        self.settings.update(cx, |s, cx| {
            f(&mut s.cfg);
            s.dirty = true;
            cx.notify();
        });
        self.persist_config(cx);
        cx.notify();
    }

    fn toggle_set(&mut self, cx: &mut Context<Self>, key: &'static str) {
        let now = !self.toggle_value(cx, key);
        match self.toggles.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = now,
            None => self.toggles.push((key, now)),
        }
        // 能映射的键同步落配置，用户在设置页改了，下次启动还在
        self.settings.update(cx, |s, cx| {
            if set_cfg_bool(&mut s.cfg, key, now) {
                s.dirty = true;
            }
            cx.notify();
        });
        // 落盘：之前这里只在 `Hotkey.Enabled` 分支里调 `persist_config`，
        // 其它开关虽然把 `dirty` 置了真，但没有任何地方触发保存 ——
        // 界面上开关会翻，`config.json` 却一直是旧值，重启又变回去。
        // （实机验过：点「训练数据采集」开关后像素从灰轨道变白钮，文件没动。）
        self.persist_config(cx);
        // 热键开关必须真的装卸钩子：只改配置的话，用户在界面上打开开关
        // 会发现热键依然不响应，直到重启程序（这属于「点了没反应」）。
        if key == "Hotkey.Enabled" {
            self.hotkey_reload(cx);
        }
    }

    /// 没有对应配置项、但出厂默认开启的纯前端开关（与正式版一致）。
pub fn default_on(key: &str) -> bool {
    matches!(key, "Hotkey.Enabled")
}

/// 一行开关（标题 + 药丸），点了就地翻转。
    pub fn switch_row_with(
        &self,
        title: impl Into<SharedString>,
        key: &'static str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let on = self.toggle_value(cx, key);
        let weak = cx.weak_entity();
        let mut row = ui::switch_row(title, on, SharedString::from(format!("sw-{key}")));
        row = row.on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| me.toggle_set(cx, key));
        });
        row.into_any_element()
    }

    /// 一个药丸 + 小标签（设置页通知区那种并排开关），可点击翻转。
    /// 拆分交互的开关胶囊：点左侧胶囊切开关，点右侧文字跳转到对应详细设置页签。
    pub fn switch_pill_link(
        &self,
        label: impl Into<SharedString>,
        key: &'static str,
        settings_subtab: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let on = self.toggle_value(cx, key);
        let weak_toggle = cx.weak_entity();
        let weak_nav = cx.weak_entity();
        h_flex()
            .gap(px(7.))
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .id(SharedString::from(format!("spl-pill-{key}")))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let _ = weak_toggle.update(cx, |me, cx| me.toggle_set(cx, key));
                    })
                    .child(ui::pill(on)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("spl-lbl-{key}")))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(ui::c(ui::TEXT))
                    .hover(|s| s.text_color(ui::c(ui::ACCENT)))
                    .on_click(move |_, _, cx| {
                        let _ = weak_nav
                            .update(cx, |me, cx| me.goto_settings_tab(settings_subtab, cx));
                    })
                    .child(label.into()),
            )
            .into_any_element()
    }

    /// 可点击跳转到对应详细设置页签的字段文字标签。
    pub fn setting_label_link(
        &self,
        label: &'static str,
        id: &'static str,
        settings_subtab: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        div()
            .id(id)
            .cursor_pointer()
            .flex_shrink_0()
            .text_size(px(11.5))
            .line_height(px(16.))
            .text_color(ui::c(ui::TEXT_MUTED))
            .hover(|s| s.text_color(ui::c(ui::ACCENT)))
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |me, cx| me.goto_settings_tab(settings_subtab, cx));
            })
            .child(label)
            .into_any_element()
    }

    pub fn switch_pill(
        &self,
        label: impl Into<SharedString>,
        key: &'static str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let on = self.toggle_value(cx, key);
        let weak = cx.weak_entity();
        h_flex()
            .id(SharedString::from(format!("sp-{key}")))
            .gap(px(7.))
            .items_center()
            .cursor_pointer()
            .child(ui::pill(on))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(ui::c(ui::TEXT))
                    .child(label.into()),
            )
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |me, cx| me.toggle_set(cx, key));
            })
            .into_any_element()
    }

    pub fn league_extras(&self, cn: bool, cx: &Context<Self>) -> AnyElement {
        let cfg = self.cfg(cx);
        let league = if cn { &cfg.CnMyLeague } else { &cfg.MyLeague };
        let row = || h_flex().w_full().min_w_0().items_center().flex_wrap().gap_x(px(14.)).gap_y(px(8.));
        let group = || h_flex().items_center().flex_shrink_0().gap(px(7.));
        let mut extras = v_flex().w_full().min_w_0().gap(px(8.));
        {
            extras = extras.child(ui::switch_row_layout().flex_wrap()
                .child(self.switch_pill("只打关键比赛", if cn { "CnMyLeague.OnlyKeyMatches" } else { "MyLeague.OnlyKeyMatches" }, cx))
                .child(group().text_size(px(12.)).text_color(ui::c(ui::TEXT_MUTED))
                    .child("普通场开赛后")
                    .child(self.text_input(if cn { "CnMyLeague.SkipNormalMatchDelaySeconds" } else { "MyLeague.SkipNormalMatchDelaySeconds" }, Some(48.)))
                    .child("秒重启")));
            if league.OnlyKeyMatches {
                extras = extras.child(ui::warn("跳过普通场需重启游戏，约需 1～2 分钟，连续失败 3 次后自动停用。"));
            }
        }
        extras.child(div().w_full().h(px(1.)).bg(ui::c(ui::BORDER_CARD)))
            .child(ui::card_subtitle("自动购买道具").text_color(ui::c(ui::WARN)))
            .child(row()
            .child(ui::switch_group()
                .child(self.switch_pill("经验加成", if cn { "CnMyLeague.BuyExpBoost" } else { "MyLeague.BuyExpBoost" }, cx))
                .child(self.picker_str("pick-league-expboost", league.ExpBoostLevel.clone(),
                    &bot_core::config::EXP_BOOST_LEVELS, &league.ExpBoostLevel, 82., cx,
                    if cn { |c, v| c.CnMyLeague.ExpBoostLevel = v } else { |c, v| c.MyLeague.ExpBoostLevel = v })))
            .child(ui::switch_sep())
            .child(ui::switch_group()
                .child(self.switch_pill("状态加成", if cn { "CnMyLeague.BuyConditionBoost" } else { "MyLeague.BuyConditionBoost" }, cx))
                .child(self.picker_str("pick-league-condition", league.ConditionLevel.clone(),
                    &bot_core::config::CONDITION_LEVELS, &league.ConditionLevel, 82., cx,
                    if cn { |c, v| c.CnMyLeague.ConditionLevel = v } else { |c, v| c.MyLeague.ConditionLevel = v })))
            .child(ui::switch_sep())
            .child(ui::switch_group().child(self.switch_pill("教练强化", if cn { "CnMyLeague.BuyCoachBoost" } else { "MyLeague.BuyCoachBoost" }, cx))))
            .into_any_element()
    }

    /// 挂机页「运行设置」卡片：基础三项 + 物品/加成 + 节奏 + 赛后 + 运行环境。
    /// 「运行设置」卡片内容 —— 官方 `shot-game.png` 卡2：
    /// 5 个分区，之间用 `#434343` 1px 分隔线（官方 y=448/508/568/666，x=290..1125）。
    pub fn module_settings(&self, cx: &Context<Self>) -> AnyElement {
        let cfg = self.cfg(cx);

        let difficulty = if self.region == ServerRegion::Cn {
            cfg.CnMyLeague.Difficulty.clone()
        } else {
            cfg.MyLeague.Difficulty.clone()
        };
        let difficulty = if difficulty.is_empty() {
            "传奇".to_string()
        } else {
            difficulty
        };

        let field_label = |t: &'static str| -> Div {
            div()
                .text_size(px(11.5))
                .text_color(ui::c(ui::TEXT))
                .child(t)
        };
        // 自适应字段列：不再锁死固定宽度，彻底避免内部控件比列宽大时溢出重叠。
        let col = |label: &'static str, ctl: AnyElement, min_w: f32| -> AnyElement {
            v_flex()
                .min_w(px(min_w))
                .flex_shrink_0()
                .gap(px(5.))
                .child(field_label(label))
                .child(ctl)
                .into_any_element()
        };

        let _tip = |t: &'static str| -> Div {
            div()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(ui::c(ui::TEXT_MUTED))
                .child(t)
        };
        let tip_plain = |t: &'static str| -> Div {
            div()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(ui::c(ui::TEXT))
                .child(t)
        };

        let mid = self.selected_module.to_string();

        // 国际服「我的联赛」是唯一有难度 / 场次 / 物品加成 / 赛后地图四项的模块，整块单独写。
        if mid == bot_core::catalog::ids::INTL_LEAGUE {
            return v_flex()
                .w_full()
                .min_w_0()
                .gap(px(0.))
                // ── 分区 1：难度 / 场次 ───────────────────────────────
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(14.))
                        .flex_wrap()
                        .items_start()
                        .child(col(
                            "比赛难度",
                            self.picker_str(
                                "pick-intl-difficulty",
                                difficulty.clone(),
                                &bot_core::config::DIFFICULTIES,
                                difficulty.as_str(),
                                116.,
                                cx,
                                |c, v| c.MyLeague.Difficulty = v,
                            ),
                            116.,
                        ))
                        .child(col(
                            "完成场次停止",
                            self.picker_num(
                                "pick-intl-stop",
                                if cfg.MyLeague.StopAfterMatches > 0 {
                                    format!("{} 场", cfg.MyLeague.StopAfterMatches)
                                } else {
                                    "0（无限）".to_string()
                                },
                                STOP_MATCH_LABELS,
                                &STOP_MATCH_VALUES,
                                cfg.MyLeague.StopAfterMatches,
                                118.,
                                cx,
                                |c, v| c.MyLeague.StopAfterMatches = v,
                            ),
                            118.,
                        ))
                        .child(col(
                            "关键比赛停止",
                            self.picker_num(
                                "pick-intl-stop-key",
                                if cfg.MyLeague.StopAfterKeyMatches > 0 {
                                    format!("{} 场", cfg.MyLeague.StopAfterKeyMatches)
                                } else {
                                    "0（无限）".to_string()
                                },
                                STOP_KEY_LABELS,
                                &STOP_KEY_VALUES,
                                cfg.MyLeague.StopAfterKeyMatches,
                                118.,
                                cx,
                                |c, v| c.MyLeague.StopAfterKeyMatches = v,
                            ),
                            118.,
                        )),
                )
                .into_any_element();
        }

        // 其它模块：先渲染「本模块自己的参数」，再接公共的节奏 + 运行环境尾段。
        let mut body = v_flex().w_full().min_w_0().gap(px(0.));

        match mid.as_str() {
            bot_core::catalog::ids::INTL_WEEKLY => {
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .flex_wrap()
                            .items_start()
                            .child(col(
                                "活动难度",
                                self.picker_str(
                                    "pick-weekly-level",
                                    cfg.Weekly.EventLevel.clone(),
                                    &bot_core::config::EVENT_LEVELS,
                                    cfg.Weekly.EventLevel.as_str(),
                                    116.,
                                    cx,
                                    |c, v| c.Weekly.EventLevel = v,
                                ),
                                116.,
                            ))
                            .child(col(
                                "完成场次停止",
                                self.picker_num(
                                    "pick-weekly-stop",
                                    if cfg.Weekly.StopAfterMatches > 0 {
                                        format!("{} 场", cfg.Weekly.StopAfterMatches)
                                    } else {
                                        "0（无限）".to_string()
                                    },
                                    STOP_MATCH_LABELS,
                                    &STOP_MATCH_VALUES,
                                    cfg.Weekly.StopAfterMatches,
                                    118.,
                                    cx,
                                    |c, v| c.Weekly.StopAfterMatches = v,
                                ),
                                118.,
                            )),
                    )
                    .child(div().h(px(10.0)).flex_shrink_0())
                    .child(tip_plain("按活动地图从上往下推进，当前活动刷满后自动换下一个；活动列表走完就停下等你。"));
            }
            bot_core::catalog::ids::INTL_LADDER => {
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .flex_wrap()
                            .items_start()
                            .child(col(
                                "达到组别停止",
                                self.picker_num(
                                    "pick-ladder-division",
                                    if cfg.AiLadder.StopAtDivision > 0 {
                                        format!("组别 {}", cfg.AiLadder.StopAtDivision)
                                    } else {
                                        "不停止".to_string()
                                    },
                                    DIVISION_LABELS,
                                    &DIVISION_VALUES,
                                    cfg.AiLadder.StopAtDivision,
                                    116.,
                                    cx,
                                    |c, v| c.AiLadder.StopAtDivision = v,
                                ),
                                116.,
                            ))
                            .child(col(
                                "完成场次停止",
                                self.picker_num(
                                    "pick-ladder-stop",
                                    if cfg.AiLadder.StopAfterMatches > 0 {
                                        format!("{} 场", cfg.AiLadder.StopAfterMatches)
                                    } else {
                                        "0（无限）".to_string()
                                    },
                                    STOP_MATCH_LABELS,
                                    &STOP_MATCH_VALUES,
                                    cfg.AiLadder.StopAfterMatches,
                                    118.,
                                    cx,
                                    |c, v| c.AiLadder.StopAfterMatches = v,
                                ),
                                118.,
                            )),
                    )
                    .child(div().h(px(10.0)).flex_shrink_0())
                    .child(tip_plain("组别循环往上冲：赢了继续，输了不降组；到达设定组别或场次用尽就停。"));
            }
            bot_core::catalog::ids::INTL_STUD_TRAIN | bot_core::catalog::ids::INTL_STUD_BUY => {
                let is_buy = mid == bot_core::catalog::ids::INTL_STUD_BUY;
                const STUD_MODE_LABELS: &[&str] = &["种马培训（打技能卡）", "种马购买（0GP 签人）"];
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(10.))
                            .flex_wrap()
                            .items_center()
                            .child(field_label("当前模式"))
                            .child(self.picker(
                                "pick-stud-mode",
                                if is_buy {
                                    "种马购买（0GP 签人）".to_string()
                                } else {
                                    "种马培训（打技能卡）".to_string()
                                },
                                STUD_MODE_LABELS,
                                if is_buy { 1 } else { 0 },
                                168.,
                                cx,
                                |me, ix, cx| {
                                    let target = if ix == 1 {
                                        bot_core::catalog::ids::INTL_STUD_BUY
                                    } else {
                                        bot_core::catalog::ids::INTL_STUD_TRAIN
                                    };
                                    me.selected_module = SharedString::from(target);
                                    cx.notify();
                                },
                            ))
                            .child(ui::clickable(
                                ui::btn_primary_sm("开始购买种马"),
                                "stud-buy-start",
                                cx,
                                |me, cx| {
                                    me.selected_module =
                                        SharedString::from(bot_core::catalog::ids::INTL_STUD_BUY);
                                    me.start_module(bot_core::catalog::ids::INTL_STUD_BUY, cx);
                                },
                            ))
                            .child(ui::clickable(
                                ui::btn_primary_sm("开始培训种马"),
                                "stud-train-start",
                                cx,
                                |me, cx| {
                                    me.selected_module =
                                        SharedString::from(bot_core::catalog::ids::INTL_STUD_TRAIN);
                                    me.start_module(bot_core::catalog::ids::INTL_STUD_TRAIN, cx);
                                },
                            )),
                    )
                    .child(div().h(px(10.0)).flex_shrink_0())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .flex_wrap()
                            .items_start()
                            .child(col(
                                "买入门将",
                                self.stud_count_picker(
                                    "StudTraining.BuyGoalkeeperCount",
                                    cfg.StudTraining.BuyGoalkeeperCount,
                                    cx,
                                    |c, v| c.StudTraining.BuyGoalkeeperCount = v,
                                ),
                                136.,
                            ))
                            .child(col(
                                "买入外场",
                                self.stud_count_picker(
                                    "StudTraining.BuyOutfieldCount",
                                    cfg.StudTraining.BuyOutfieldCount,
                                    cx,
                                    |c, v| c.StudTraining.BuyOutfieldCount = v,
                                ),
                                136.,
                            ))
                            .child(col(
                                "技能卡",
                                // 技能卡最后一项是「全部用掉」，不是数字，所以直接给下标。
                                self.picker(
                                    "pick-stud-skill",
                                    if cfg.StudTraining.SkillCardAll {
                                        "全部用掉".to_string()
                                    } else {
                                        format!("{} 张", cfg.StudTraining.SkillCardCount)
                                    },
                                    SKILL_LABELS,
                                    if cfg.StudTraining.SkillCardAll {
                                        4
                                    } else {
                                        ix_of(&SKILL_VALUES[..4], cfg.StudTraining.SkillCardCount)
                                    },
                                    104.,
                                    cx,
                                    |me, ix, cx| {
                                        me.set_cfg(cx, |c| {
                                            if ix == 4 {
                                                c.StudTraining.SkillCardAll = true;
                                            } else {
                                                c.StudTraining.SkillCardAll = false;
                                                c.StudTraining.SkillCardCount = SKILL_VALUES[ix];
                                            }
                                        })
                                    },
                                ),
                                104.,
                            )),
                    )
                    .child(div().h(px(10.0)).flex_shrink_0())
                    .child(self.switch_row_with(
                        "训练门将（默认只练外场）",
                        "StudTraining.TrainGoalkeepers",
                        cx,
                    ))
                    .child(div().h(px(6.0)).flex_shrink_0())
                    .child(tip_plain("只买 0 GP 球员。自定义数量为 0–999，按回车或移开焦点保存。"))
                    .child(self.render_stud_ledger_card(cx));
            }
            bot_core::catalog::ids::CN_WEEKLY => {
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .flex_wrap()
                            .items_start()
                            .child(col(
                                "比赛难度",
                                self.picker_str(
                                    "pick-cnweekly-difficulty",
                                    cfg.CnWeekly.Difficulty.clone(),
                                    &bot_core::config::DIFFICULTIES,
                                    cfg.CnWeekly.Difficulty.as_str(),
                                    116.,
                                    cx,
                                    |c, v| c.CnWeekly.Difficulty = v,
                                ),
                                116.,
                            ))
                            .child(col(
                                "完成场次停止",
                                self.picker_num(
                                    "pick-cnweekly-stop",
                                    if cfg.CnWeekly.StopAfterMatches > 0 {
                                        format!("{} 场", cfg.CnWeekly.StopAfterMatches)
                                    } else {
                                        "0（无限）".to_string()
                                    },
                                    STOP_MATCH_LABELS,
                                    &STOP_MATCH_VALUES,
                                    cfg.CnWeekly.StopAfterMatches,
                                    118.,
                                    cx,
                                    |c, v| c.CnWeekly.StopAfterMatches = v,
                                ),
                                118.,
                            )),
                    )
                    .child(div().h(px(10.0)).flex_shrink_0())
                    .child(tip_plain("比赛活动冠军赛：自动报名、自动配队，把整期打满。"));
            }
            bot_core::catalog::ids::CN_MY_LEAGUE => {
                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(14.))
                            .flex_wrap()
                            .items_start()
                            .child(col(
                                "比赛难度",
                                self.picker_str(
                                    "pick-cnleague-difficulty",
                                    difficulty.clone(),
                                    &bot_core::config::DIFFICULTIES,
                                    difficulty.as_str(),
                                    116.,
                                    cx,
                                    |c, v| c.CnMyLeague.Difficulty = v,
                                ),
                                116.,
                            ))
                            .child(col(
                                "完成场次停止",
                                self.picker_num(
                                    "pick-cnleague-stop",
                                    if cfg.CnMyLeague.StopAfterMatches > 0 {
                                        format!("{} 场", cfg.CnMyLeague.StopAfterMatches)
                                    } else {
                                        "0（无限）".to_string()
                                    },
                                    STOP_MATCH_LABELS,
                                    &STOP_MATCH_VALUES,
                                    cfg.CnMyLeague.StopAfterMatches,
                                    118.,
                                    cx,
                                    |c, v| c.CnMyLeague.StopAfterMatches = v,
                                ),
                                118.,
                            ))
                        .child(col(
                            "关键比赛停止",
                            self.picker_num(
                                "pick-cn-stop-key",
                                if cfg.CnMyLeague.StopAfterKeyMatches > 0 {
                                    format!("{} 场", cfg.CnMyLeague.StopAfterKeyMatches)
                                } else {
                                    "0（无限）".to_string()
                                },
                                STOP_KEY_LABELS,
                                &STOP_KEY_VALUES,
                                cfg.CnMyLeague.StopAfterKeyMatches,
                                118.,
                                cx,
                                |c, v| c.CnMyLeague.StopAfterKeyMatches = v,
                            ),
                            118.,
                        )),
                    );
            }
            bot_core::catalog::ids::CN_GIFT_CODE => {
                let entries = self.gift_code_all_entries(cx);
                let selected_set: std::collections::HashSet<String> = cfg
                    .CnGiftCode
                    .SelectedCodes
                    .iter()
                    .map(|s| s.trim().to_ascii_uppercase())
                    .collect();
                let redeemed_set: std::collections::HashSet<String> = cfg
                    .CnGiftCode
                    .RedeemedCodes
                    .iter()
                    .map(|s| s.trim().to_ascii_uppercase())
                    .collect();

                let mut list_box = v_flex()
                    .id("cn-giftcode-list")
                    .w_full()
                    .min_w_0()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .gap(px(6.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(ui::c(ui::FIELD_BG))
                    .border_1()
                    .border_color(ui::c(ui::BORDER_CARD));

                if entries.is_empty() {
                    list_box = list_box.child(
                        div()
                            .py(px(14.0))
                            .text_xs()
                            .text_color(ui::c(ui::TEXT_MUTED))
                            .child("礼包码库暂无条目，可点「刷新礼包码库」或在下方手动添加。"),
                    );
                } else {
                    for (idx, entry) in entries.iter().enumerate() {
                        let key_upper = entry.code.to_ascii_uppercase();
                        let is_selected = selected_set.contains(&key_upper);
                        let is_redeemed = redeemed_set.contains(&key_upper);
                        let code_for_click = entry.code.clone();
                        let date_label = if entry.date.is_empty() {
                            "未标日期".to_string()
                        } else {
                            entry.date.clone()
                        };

                        let row = h_flex()
                            .id(SharedString::from(format!("giftcode-row-{idx}")))
                            .w_full()
                            .min_w_0()
                            .px(px(10.0))
                            .py(px(7.0))
                            .gap(px(10.0))
                            .items_center()
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if is_selected {
                                if is_redeemed {
                                    ui::c(ui::WARN)
                                } else {
                                    ui::c(ui::ACCENT)
                                }
                            } else {
                                ui::c(ui::BORDER_CARD)
                            })
                            .bg(if is_redeemed {
                                ui::c(ui::BG_TILE)
                            } else if is_selected {
                                ui::c(ui::BG_APP)
                            } else {
                                ui::c(ui::BG_CARD)
                            })
                            .when(is_redeemed, |d| d.opacity(0.75))
                            .on_click(cx.listener(move |me, _, _, cx| {
                                me.toggle_gift_code(code_for_click.clone(), cx);
                            }))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if is_selected {
                                        if is_redeemed {
                                            ui::c(ui::WARN)
                                        } else {
                                            ui::c(ui::ACCENT)
                                        }
                                    } else {
                                        ui::c(ui::BORDER_CARD)
                                    })
                                    .bg(if is_selected {
                                        if is_redeemed {
                                            ui::c(ui::WARN)
                                        } else {
                                            ui::c(ui::ACCENT)
                                        }
                                    } else {
                                        ui::c(ui::FIELD_BG)
                                    })
                                    .text_xs()
                                    .text_color(ui::c(ui::TEXT))
                                    .child(if is_selected { "✓" } else { "" }),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(ui::c(ui::FIELD_BG))
                                    .text_xs()
                                    .text_color(ui::c(ui::TEXT_MUTED))
                                    .flex_shrink_0()
                                    .child(date_label),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::c(if is_redeemed {
                                        ui::TEXT_MUTED
                                    } else {
                                        ui::TEXT
                                    }))
                                    .flex_shrink_0()
                                    .child(entry.code.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(ui::c(ui::TEXT_MUTED))
                                    .truncate()
                                    .child(entry.note.clone()),
                            )
                            .child(
                                div()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(ui::R_FULL))
                                    .border_1()
                                    .border_color(if is_redeemed {
                                        gpui::rgb(0x1f7360)
                                    } else {
                                        ui::c(ui::BORDER_CARD)
                                    })
                                    .bg(if is_redeemed {
                                        gpui::rgb(0x0c2d27)
                                    } else {
                                        ui::c(ui::FIELD_BG)
                                    })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_redeemed {
                                        gpui::rgb(0x5eead4)
                                    } else {
                                        ui::c(ui::TEXT_DIM)
                                    })
                                    .flex_shrink_0()
                                    .child(if is_redeemed {
                                        if is_selected {
                                            "已使用 · 跳过"
                                        } else {
                                            "已使用"
                                        }
                                    } else {
                                        "未使用"
                                    }),
                            );
                        list_box = list_box.child(row);
                    }
                }

                let refresh_label = if self.gift_codes_busy {
                    "同步中…"
                } else {
                    "刷新礼包码库"
                };

                body = body
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(8.0))
                            .flex_wrap()
                            .items_center()
                            .child(ui::clickable(
                                ui::btn_sm_outline(refresh_label),
                                "giftcode-refresh",
                                cx,
                                |me, cx| me.refresh_gift_codes(cx),
                            ))
                            .child(ui::clickable(
                                ui::btn_sm_outline("全选未领"),
                                "giftcode-sel-unredeemed",
                                cx,
                                |me, cx| me.select_gift_codes_unredeemed(cx),
                            ))
                            .child(ui::clickable(
                                ui::btn_sm_outline("全选"),
                                "giftcode-sel-all",
                                cx,
                                |me, cx| me.select_gift_codes_all(cx),
                            ))
                            .child(ui::clickable(
                                ui::btn_sm_outline("清空"),
                                "giftcode-sel-clear",
                                cx,
                                |me, cx| me.clear_gift_codes_selection(cx),
                            ))
                            .child(
                                div()
                                    .ml_auto()
                                    .text_xs()
                                    .text_color(ui::c(ui::TEXT_MUTED))
                                    .child(format!(
                                        "待兑 {} · 已使用 {} / 共 {} · {}",
                                        selected_set.difference(&redeemed_set).count(),
                                        redeemed_set.len(),
                                        entries.len(),
                                        self.gift_codes_status
                                    )),
                            ),
                    )
                    .child(div().h(px(8.0)).flex_shrink_0())
                    .child(list_box)
                    .child(div().h(px(8.0)).flex_shrink_0())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(self.text_input("CnGiftCode.ManualCode", None))
                            .child(ui::clickable(
                                ui::btn_sm_outline("添加并勾选"),
                                "giftcode-add-manual",
                                cx,
                                |me, cx| me.add_manual_gift_code(cx),
                            )),
                    )
                    .child(div().h(px(6.0)).flex_shrink_0())
                    .child(tip_plain(
                        "流程：推荐页下排「设置」→ 翻找「礼包码」进入 → 写剪贴板后按手柄 Y 粘贴并点「确认」，逐个兑换完自动停。",
                    ));
            }
            bot_core::catalog::ids::INTL_PRE_MATCH | bot_core::catalog::ids::CN_PRE_MATCH => {
                body = body
                    .child(tip_plain("调用游戏自带的赛前设置工具，把难度、镜头、手柄布局一次配好。"))
                    .child(div().h(px(8.0)).flex_shrink_0())
                    .child(div().child(ui::bullet("只需在游戏大版本更新后，或换新电脑时跑一次")))
                    .child(div().mt(px(4.0)).child(ui::bullet("配好之后直接切到对应挂机模块开跑")))
                    .child(div().mt(px(4.0)).child(ui::bullet("工具弹的是游戏自己的设置界面，不会改注册表")));
            }
            _ => {
                body = body.child(tip_plain("本模块没有可调参数，直接点「开始」即可。"));
            }
        }

        body.into_any_element()
    }

    /// 折叠态下「模块设置」标题栏的一行动态摘要。
    pub fn module_summary_line(&self, cx: &App) -> String {
        let cfg = self.cfg(cx);
        match self.selected_module.as_ref() {
            bot_core::catalog::ids::INTL_LEAGUE => format!(
                "难度 {} · 完赛停 {} · 关键停 {}{}",
                cfg.MyLeague.Difficulty,
                if cfg.MyLeague.StopAfterMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.MyLeague.StopAfterMatches)
                },
                if cfg.MyLeague.StopAfterKeyMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.MyLeague.StopAfterKeyMatches)
                },
                if cfg.MyLeague.OnlyKeyMatches { " · 只打关键场" } else { "" },
            ),
            bot_core::catalog::ids::INTL_WEEKLY => format!(
                "赛事等级 {} · 完赛停 {}",
                cfg.Weekly.EventLevel,
                if cfg.Weekly.StopAfterMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.Weekly.StopAfterMatches)
                }
            ),
            bot_core::catalog::ids::INTL_LADDER => format!(
                "目标组别 {} · 完赛停 {}",
                if cfg.AiLadder.StopAtDivision == 0 {
                    "不限".into()
                } else {
                    format!("D{}", cfg.AiLadder.StopAtDivision)
                },
                if cfg.AiLadder.StopAfterMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.AiLadder.StopAfterMatches)
                }
            ),
            bot_core::catalog::ids::CN_WEEKLY => format!(
                "难度 {} · 完赛停 {}",
                cfg.CnWeekly.Difficulty,
                if cfg.CnWeekly.StopAfterMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.CnWeekly.StopAfterMatches)
                }
            ),
            bot_core::catalog::ids::CN_MY_LEAGUE => format!(
                "难度 {} · 完赛停 {}",
                cfg.CnMyLeague.Difficulty,
                if cfg.CnMyLeague.StopAfterMatches == 0 {
                    "不限".into()
                } else {
                    format!("{}场", cfg.CnMyLeague.StopAfterMatches)
                }
            ),
            bot_core::catalog::ids::CN_GIFT_CODE => format!(
                "已勾选 {} 个 · 库共 {} 个",
                cfg.CnGiftCode.SelectedCodes.len(),
                self.gift_code_all_entries(cx).len()
            ),
            _ => "本模块专属参数".to_string(),
        }
    }

    /// 折叠态下「通用设置」标题栏的一行动态摘要。
    pub fn common_summary_line(&self, cx: &App, is_cn: bool) -> String {
        let cfg = self.cfg(cx);
        let pad = self.pad_backend_label(cx);
        let min_s = cfg.Timing.IdleTapMinMs as f64 / 1000.0;
        let max_s = cfg.Timing.IdleTapMaxMs as f64 / 1000.0;
        let mut parts = vec![
            format!("节奏 {min_s:.0}~{max_s:.0}s"),
            pad,
        ];
        if !is_cn && cfg.PostMatchActivity.AutoAdvanceWeeklyTasks {
            parts.push("赛后周任务".into());
        }
        if cfg.BackgroundParking.Enabled {
            parts.push("后台停靠".into());
        }
        if cfg.Hotkey.Enabled {
            parts.push(cfg.Hotkey.display_string());
        }
        parts.join("  /  ")
    }

    /// 全挂机模块通用的运行设置（通用设置卡片）：
    /// - 比赛中挂机节奏
    /// - 国际服通用：赛后活动地图自动推进周任务
    /// - 全模块通用：手柄后端（默认进程内代理）、拟人节奏、后台停靠、全局热键
    pub fn common_bot_settings(&self, cx: &Context<Self>, is_cn: bool) -> AnyElement {
        let field_label = |text: &'static str| -> Div {
            div()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(ui::c(ui::TEXT_MUTED))
                .child(text)
        };
        let tip = |text: &'static str| -> Div {
            div()
                .text_size(px(10.5))
                .line_height(px(15.5))
                .text_color(ui::c(ui::TEXT_DIM))
                .child(text)
        };
        let hairline = || -> Div {
            div()
                .h(px(0.8))
                .w_full()
                .flex_shrink_0()
                .bg(ui::c(ui::HAIRLINE))
        };

        let cfg = self.cfg(cx);
        let recording = self.hotkey_capturing();
        let hotkey_text = if recording == Some(false) {
            "请按下目标键…".to_string()
        } else {
            cfg.Hotkey.display_string()
        };

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(0.))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.))
                    .flex_wrap()
                    .items_center()
                    .child(self.setting_label_link("比赛中挂机节奏", "common-link-pacing", 3, cx))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .flex_shrink_0()
                            .child(field_label("最小"))
                            .child(self.text_input("Timing.IdleTapMinSec", Some(48.)))
                            .child(field_label("秒")),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .flex_shrink_0()
                            .child(field_label("最大"))
                            .child(self.text_input("Timing.IdleTapMaxSec", Some(48.)))
                            .child(field_label("秒")),
                    )
                    .child(field_label("越小点得越勤，越大越像真人")),
            );

        // 国际服通用设置：赛后活动地图自动推进周任务（点胶囊开关，点文字跳转挂机与日志）
        if !is_cn {
            body = body
                .child(div().h(px(8.0)).flex_shrink_0())
                .child(self.switch_pill_link(
                    "赛后活动地图：自动完成（推进）周任务（国际服通用）",
                    "PostMatchActivity.AutoAdvanceWeeklyTasks",
                    3,
                    cx,
                ));
        }

        body = body
            .child(div().h(px(8.0)).flex_shrink_0())
            .child(hairline())
            .child(div().h(px(10.0)).flex_shrink_0())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(12.))
                    .flex_wrap()
                    .items_center()
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_center()
                            .flex_shrink_0()
                            .child(self.setting_label_link("手柄后端", "common-link-pad", 2, cx))
                            .child(self.picker(
                                "pick-pad-common",
                                self.pad_backend_label(cx),
                                PAD_LABELS,
                                match cfg.Pad.Backend {
                                    bot_core::config::PadBackendKind::XInputProxy => 0,
                                    bot_core::config::PadBackendKind::Vigem => 1,
                                },
                                136.,
                                cx,
                                |me, ix, cx| {
                                    let b = if ix == 0 {
                                        bot_core::config::PadBackendKind::XInputProxy
                                    } else {
                                        bot_core::config::PadBackendKind::Vigem
                                    };
                                    me.set_cfg(cx, |c| c.Pad.Backend = b)
                                },
                            )),
                    ),
            )
            .child(div().h(px(8.0)).flex_shrink_0())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(14.))
                    .flex_wrap()
                    .items_center()
                    .child(ui::switch_group().child(self.switch_pill_link("拟人节奏", "Timing.HumanPacingEnabled", 0, cx)))
                    .child(ui::switch_sep())
                    .child(ui::switch_group().child(self.switch_pill_link("后台停靠", "BackgroundParking.Enabled", 3, cx)))
                    .child(ui::switch_sep())
                    .child(ui::switch_group().flex_wrap().child(self.switch_pill_link("全局热键", "Hotkey.Enabled", 0, cx))
                    .child(ui::clickable(
                        ui::btn_sm_outline(if recording == Some(false) {
                            "按下目标键…"
                        } else {
                            "修改热键"
                        }),
                        "hotkey-record-common",
                        cx,
                        |me, cx| me.hotkey_record(false, cx),
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ui::c(ui::TEXT_STRONG))
                            .child(hotkey_text),
                    )),
            )
            .child(div().h(px(8.0)).flex_shrink_0())
            .child(tip("超时: 单页 45 秒 · 单场 30 分钟；单场超时只作废本场并回菜单，会话继续跑，不会停挂机"));

        body.into_any_element()
    }

    /// 查询某折叠分区是否处于展开态（未记录时使用调用方传入的默认展开态）。
    pub fn section_expanded(&self, key: &str, default_open: bool) -> bool {
        self.expanded_sections
            .get(key)
            .copied()
            .unwrap_or(default_open)
    }

    /// 切换某折叠分区的展开/收起态。
    pub fn toggle_section(&mut self, key: &str, cx: &mut Context<Self>) {
        // 默认展开的只有「模块设置」(`mod-specific`)，其余默认收起以保证单屏完整展示。
        let default_open = key == "mod-specific";
        let cur = self.section_expanded(key, default_open);
        self.expanded_sections.insert(key.to_string(), !cur);
        cx.notify();
    }

    /// 手柄后端显示名。
    pub fn pad_backend_label(&self, cx: &App) -> String {
        match self.cfg(cx).Pad.Backend {
            bot_core::config::PadBackendKind::Vigem => "ViGEmBus 虚拟手柄（不推荐）".to_string(),
            bot_core::config::PadBackendKind::XInputProxy => "进程内代理（推荐 · 默认）".to_string(),
        }
    }

    // ---- 游戏内连接监控（Npcap 抓包 + 悬浮窗 + 全屏兼容）----

    pub fn ingame_toggle(&mut self, cx: &mut Context<Self>) {
        if self.ingame_running {
            self.ingame_stop
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.ingame_running = false;
            self.ingame_snap = bot_sys::npcap::RichInGameUpdate::default();
            self.hud_overlay.update(bot_sys::overlay::HudSnapshot::default());
            self.hud_overlay.hide();
            self.log("[Info] [游戏内监控] 已停止实时监控并隐藏悬浮窗");
            cx.notify();
            return;
        }
        self.ingame_gen = self.ingame_gen.wrapping_add(1);
        let gen_id = self.ingame_gen;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.ingame_stop = stop.clone();
        self.ingame_running = true;
        self.ingame_snap = bot_sys::npcap::RichInGameUpdate {
            state: "正在初始化监控网卡…".to_string(),
            ..Default::default()
        };
        let tx = self.ingame_tx.clone();
        let has_npcap = bot_sys::npcap::is_npcap_available();
        self.log(if has_npcap {
            "[Info] [游戏内监控] 检测到 Npcap DLL，正在打开默认路由网卡与加速隧道网卡…"
        } else {
            "[Info] [游戏内监控] 未检测到 Npcap，已启动系统连接表回落监控"
        });
        // 启动监控自动弹出置顶透明 HUD 悬浮窗（不改动游戏窗口模式）
        self.hud_overlay.show();
        std::thread::spawn(move || {
            bot_sys::npcap::run_monitor_loop(stop, move |upd| {
                let _ = tx.send((gen_id, upd));
            });
        });
        cx.notify();
    }

    pub fn ingame_toggle_overlay(&mut self, cx: &mut Context<Self>) {
        if self.hud_overlay.is_visible() {
            self.hud_overlay.hide();
            self.log("[Info] [游戏内监控] 已隐藏桌面悬浮窗");
        } else {
            self.hud_overlay.show();
            self.log("[Info] [游戏内监控] 已显示桌面透明置顶悬浮窗（每 500ms 自动维持最顶端，左键按住可拖动）");
        }
        cx.notify();
    }

    pub fn ingame_force_borderless(&mut self, cx: &mut Context<Self>) {
        let hwnd = self.locate_game_hwnd();
        match bot_sys::overlay::force_borderless(hwnd) {
            Ok(msg) => {
                self.log(format!("[Success] [全屏兼容] {msg}"));
                self.hud_overlay.show();
            }
            Err(e) => self.log(format!("[Warn] [全屏兼容] {e}")),
        }
        cx.notify();
    }

    // ---- 超宽屏与 MPO 优化（ETK 附加工具）----

    pub fn apply_ultrawide(&mut self, preset: bot_sys::ultrawide::AspectPreset, cx: &mut Context<Self>) {
        let hwnd = self.locate_game_hwnd();
        match bot_sys::ultrawide::apply_ultrawide(hwnd, preset) {
            Ok(msg) => {
                self.ultrawide_status = msg.clone();
                self.log(format!("[Success] [超宽屏] {msg}"));
            }
            Err(e) => {
                self.ultrawide_status = e.clone();
                self.log(format!("[Warn] [超宽屏] {e}"));
            }
        }
        cx.notify();
    }

    pub fn toggle_mpo(&mut self, cx: &mut Context<Self>) {
        let target = !self.mpo_disabled;
        match bot_sys::ultrawide::set_mpo_disabled(target) {
            Ok(msg) => {
                self.mpo_disabled = bot_sys::ultrawide::is_mpo_disabled();
                self.ultrawide_status = msg.clone();
                self.log(format!("[Success] [MPO 优化] {msg}"));
            }
            Err(e) => {
                self.ultrawide_status = e.clone();
                self.log(format!("[Warn] [MPO 优化] {e}"));
            }
        }
        cx.notify();
    }

    fn locate_game_hwnd(&self) -> isize {
        if self.game_hwnd != 0 {
            return self.game_hwnd;
        }
        find_game_window_for(Some(self.region))
            .or_else(|| find_game_window_for(None))
            .unwrap_or(0)
    }

    // ---- 对战线路（强制 P2P / 更新服 hosts 优选）----

    pub fn route_toggle_tcp(&mut self, cx: &mut Context<Self>) {
        self.route_block_tcp = !self.route_block_tcp;
        cx.notify();
    }

    pub fn route_refresh(&mut self, cx: &mut Context<Self>) {
        if self.route_busy {
            return;
        }
        self.route_busy = true;
        let tx = self.route_tx.clone();
        std::thread::spawn(move || {
            let p2p = bot_sys::netroute::p2p_status();
            let hosts = bot_sys::netroute::update_hosts_status();
            let _ = tx.send((true, "已刷新防火墙与 hosts 状态".into(), p2p, hosts));
        });
        cx.notify();
    }

    pub fn route_p2p_action(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.route_busy {
            return;
        }
        self.route_busy = true;
        let block_tcp = self.route_block_tcp;
        let tx = self.route_tx.clone();
        std::thread::spawn(move || {
            let res = if enable {
                bot_sys::netroute::p2p_enable(block_tcp)
            } else {
                bot_sys::netroute::p2p_disable()
            };
            let p2p = bot_sys::netroute::p2p_status();
            let hosts = bot_sys::netroute::update_hosts_status();
            match res {
                Ok(msg) => {
                    let _ = tx.send((true, msg, p2p, hosts));
                }
                Err(err) => {
                    let _ = tx.send((false, err, p2p, hosts));
                }
            }
        });
        cx.notify();
    }

    pub fn route_hosts_action(&mut self, optimize: bool, cx: &mut Context<Self>) {
        if self.route_busy {
            return;
        }
        self.route_busy = true;
        let tx = self.route_tx.clone();
        std::thread::spawn(move || {
            let res = if optimize {
                bot_sys::netroute::optimize_update_hosts()
            } else {
                bot_sys::netroute::restore_update_hosts()
            };
            let p2p = bot_sys::netroute::p2p_status();
            let hosts = bot_sys::netroute::update_hosts_status();
            match res {
                Ok(msg) => {
                    let _ = tx.send((true, msg, p2p, hosts));
                }
                Err(err) => {
                    let _ = tx.send((false, err, p2p, hosts));
                }
            }
        });
        cx.notify();
    }

    /// 日志保留说明（挂机与日志页尾部）。
    pub fn retention_note(&self, cx: &App) -> String {
        let cfg = self.cfg(cx);
        format!(
            "日志保留：最多 {} 个文件 / {} 天（data-beta\\logs）· 级别 {}",
            cfg.MaxLogFiles, cfg.LogRetentionDays, cfg.FileLogLevel
        )
    }

    /// 手柄页四行状态之一：某个服的「游戏目录 / 代理是否已投放」。
    ///
    /// 为什么做成实时探测而不是缓存：用户点「投放代理」「撤回代理」「手动选择目录」
    /// 之后这三行必须立刻反映新状态，缓存住就会出现「日志说投放成功、状态行还写着未定位」。
    /// 探测本身只查文件是否存在 + 走一遍定位链，`--paths` 实测 0.185s，够快。
    pub fn pad_dir_status(&self, _cx: &App, intl: bool) -> String {
        let p = bot_sys::gamepath::profile(intl);
        let label = p.label;
        // 优先用运行中进程的映像目录（最准），退回定位链（读配置 + 扫 Steam 库）。
        let dir = bot_sys::gamepath::game_bin_dir(p).or_else(|| {
            bot_sys::gamepath::locate_game_exe(p, None)
                .and_then(|e| e.parent().map(|x| x.to_path_buf()))
        });
        match dir {
            Some(d) => {
                if bot_sys::proxy::has_proxy_for(&d, p.game_exe_name) {
                    format!("{label}: 已定位 · 代理已投放（{}）", d.display())
                } else if bot_sys::proxy::has_proxy(&d) {
                    format!("{label}: 已定位 · 代理版本需更新或配置不匹配，请重新投放（{}）", d.display())
                } else {
                    format!("{label}: 已定位 · 未投放代理（{}）", d.display())
                }
            }
            None => format!("{label}: 未定位到游戏目录"),
        }
    }

    /// 手柄页状态行之一：「代理组件状态」——优先检测内嵌字节是否完整，其次看 exe 同级目录。
    pub fn exe_dir_proxy_status(&self) -> String {
        let d3 = self.exe_dir.join(bot_sys::proxy::DLL13).is_file();
        let d4 = self.exe_dir.join(bot_sys::proxy::DLL14).is_file();
        let embedded_ok = !bot_sys::proxy::EMBEDDED_DLL13.is_empty()
            && !bot_sys::proxy::EMBEDDED_DLL14.is_empty();
        if d3 && d4 {
            "代理组件: 已就绪（程序目录外置 xinput1_3.dll / xinput1_4.dll）".to_string()
        } else if embedded_ok {
            "代理组件: 已就绪（xinput1_3.dll / xinput1_4.dll 已内嵌，可直接投放）".to_string()
        } else {
            format!(
                "代理组件: 缺失（{}= {}, {}= {}）",
                bot_sys::proxy::DLL13,
                if d3 { "有" } else { "缺" },
                bot_sys::proxy::DLL14,
                if d4 { "有" } else { "缺" }
            )
        }
    }
}

/// 一个「标签 + 只读值块」竖排块（挂机页运行设置的三联参数）。
fn value_block(label: &'static str, value: impl Into<gpui::SharedString>) -> AnyElement {
    v_flex()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(ui::c(ui::TEXT_MUTED))
                .child(label),
        )
        .child(ui::dropdown(value))
        .into_any_element()
}

/// 配置键 → 当前布尔值。返回 `None` 表示这个键没有对应的配置字段。
fn cfg_bool(cfg: &AppConfig, key: &str) -> Option<bool> {
    Some(match key {
        "BackgroundParking.Enabled" => cfg.BackgroundParking.Enabled,
        "Timing.HumanPacingEnabled" => cfg.Timing.HumanPacingEnabled,
        "AutoCloseWhenDone" => cfg.AutoCloseWhenDone,
        "CloseGameOnComplete" => cfg.CloseGameOnComplete,
        "DryRun" => cfg.DryRun,
        "CnMyLeague.OnlyKeyMatches" => cfg.CnMyLeague.OnlyKeyMatches,
        "MyLeague.OnlyKeyMatches" => cfg.MyLeague.OnlyKeyMatches,
        "MyLeague.BuyExpBoost" => cfg.MyLeague.BuyExpBoost,
        "MyLeague.BuyCoachBoost" => cfg.MyLeague.BuyCoachBoost,
        "MyLeague.BuyConditionBoost" => cfg.MyLeague.BuyConditionBoost,
        "CnMyLeague.BuyExpBoost" => cfg.CnMyLeague.BuyExpBoost,
        "CnMyLeague.BuyCoachBoost" => cfg.CnMyLeague.BuyCoachBoost,
        "CnMyLeague.BuyConditionBoost" => cfg.CnMyLeague.BuyConditionBoost,
        "PostMatchActivity.AutoAdvanceWeeklyTasks" => cfg.PostMatchActivity.AutoAdvanceWeeklyTasks,
        "StudTraining.TrainGoalkeepers" => cfg.StudTraining.TrainGoalkeepers,
        "StudTraining.SkillCardAll" => cfg.StudTraining.SkillCardAll,
        "ShowRuntimeLog" => cfg.ShowRuntimeLog,
        "FileLogEnabled" => cfg.FileLogEnabled,
        "Notify.OnStop" => cfg.Notify.OnStop,
        "Notify.OnError" => cfg.Notify.OnError,
        "Notify.OnMatchDone" => cfg.Notify.OnMatchDone,
        "Notify.OnMaxLevel" => cfg.Notify.OnMaxLevel,
        "Notify.OnWarnLog" => cfg.Notify.OnWarnLog,
        "Notify.OnRunningSummary" => cfg.Notify.OnRunningSummary,
        "Pad.VigemHidePhysical" => cfg.Pad.VigemHidePhysical,
        "Hotkey.Enabled" => cfg.Hotkey.Enabled,
        "Update.CheckOnStartup" => cfg.Update.CheckOnStartup,
        "Update.IncludePrerelease" => cfg.Update.IncludePrerelease,
        "Update.AutoDownloadInstall" => cfg.Update.AutoDownloadInstall,
        "Audio.MuteGame" => cfg.Audio.MuteGame,
        // 满级换人用的是联赛模块的字段（官方同一份配置里也是 MyLeague.AutoSwapMaxLevel）
        "CnSwap.Enabled" => cfg.CnMyLeague.AutoSwapMaxLevel,
        "Swap.Enabled" => cfg.MyLeague.AutoSwapMaxLevel,
        // 开发者页两个存帧开关
        "FrameDump.Enabled" => cfg.FrameDump.Enabled,
        "Learning.CollectSuspicious" => cfg.Learning.CollectSuspicious,
        _ => return None,
    })
}

/// 写回配置。返回 `false` 表示这个键没有对应字段（纯前端状态）。
fn set_cfg_bool(cfg: &mut AppConfig, key: &str, value: bool) -> bool {
    match key {
        "BackgroundParking.Enabled" => cfg.BackgroundParking.Enabled = value,
        "Timing.HumanPacingEnabled" => cfg.Timing.HumanPacingEnabled = value,
        "AutoCloseWhenDone" => cfg.AutoCloseWhenDone = value,
        "CloseGameOnComplete" => cfg.CloseGameOnComplete = value,
        "DryRun" => cfg.DryRun = value,
        "CnMyLeague.OnlyKeyMatches" => cfg.CnMyLeague.OnlyKeyMatches = value,
        "MyLeague.OnlyKeyMatches" => cfg.MyLeague.OnlyKeyMatches = value,
        "MyLeague.BuyExpBoost" => cfg.MyLeague.BuyExpBoost = value,
        "MyLeague.BuyCoachBoost" => cfg.MyLeague.BuyCoachBoost = value,
        "MyLeague.BuyConditionBoost" => cfg.MyLeague.BuyConditionBoost = value,
        "CnMyLeague.BuyExpBoost" => cfg.CnMyLeague.BuyExpBoost = value,
        "CnMyLeague.BuyCoachBoost" => cfg.CnMyLeague.BuyCoachBoost = value,
        "CnMyLeague.BuyConditionBoost" => cfg.CnMyLeague.BuyConditionBoost = value,
        "PostMatchActivity.AutoAdvanceWeeklyTasks" => {
            cfg.PostMatchActivity.AutoAdvanceWeeklyTasks = value
        }
        "StudTraining.TrainGoalkeepers" => cfg.StudTraining.TrainGoalkeepers = value,
        "StudTraining.SkillCardAll" => cfg.StudTraining.SkillCardAll = value,
        "ShowRuntimeLog" => cfg.ShowRuntimeLog = value,
        "FileLogEnabled" => cfg.FileLogEnabled = value,
        "Notify.OnStop" => cfg.Notify.OnStop = value,
        "Notify.OnError" => cfg.Notify.OnError = value,
        "Notify.OnMatchDone" => cfg.Notify.OnMatchDone = value,
        "Notify.OnMaxLevel" => cfg.Notify.OnMaxLevel = value,
        "Notify.OnWarnLog" => cfg.Notify.OnWarnLog = value,
        "Notify.OnRunningSummary" => cfg.Notify.OnRunningSummary = value,
        "Pad.VigemHidePhysical" => cfg.Pad.VigemHidePhysical = value,
        "Hotkey.Enabled" => cfg.Hotkey.Enabled = value,
        "Update.CheckOnStartup" => cfg.Update.CheckOnStartup = value,
        "Update.IncludePrerelease" => cfg.Update.IncludePrerelease = value,
        "Update.AutoDownloadInstall" => cfg.Update.AutoDownloadInstall = value,
        "Audio.MuteGame" => {
            cfg.Audio.MuteGame = value;
            let _ = bot_sys::audio::apply_game_mute(value);
        }
        "CnSwap.Enabled" => cfg.CnMyLeague.AutoSwapMaxLevel = value,
        "Swap.Enabled" => cfg.MyLeague.AutoSwapMaxLevel = value,
        "FrameDump.Enabled" => cfg.FrameDump.Enabled = value,
        "Learning.CollectSuspicious" => cfg.Learning.CollectSuspicious = value,
        _ => return false,
    }
    true
}

/// 非 YAML 行（文件头、旧版 .log/.txt）按内容猜级别。
///
/// 与正式版 `GuessLegacyLevel` 同义：认 `[ERROR]/[WARN]/[OK]/[DEBUG]` 这几种前缀，
/// 认不出来一律 Info —— 猜错级别最多是颜色不对，比整行不显示强。
// MARK: 更新下载与交换

/// 下载候选地址 → 校验 → 拆包 → 原子交换。返回给用户看的一句话。
///
/// ## 为什么候选之间要「回卷文件长度」
///
/// 同一份字节有多个来源（主源 / 各加速镜像 / GitHub 直连）。前一个来源下了一半
/// 就断掉、下一个来源接着往同一个文件里写 —— 不截断就会得到「前半段来自 A、
/// 后半段来自 B」的缝合怪，SHA256 必然对不上但报错信息会指向哈希而不是网络。
///
/// ## SHA256 什么时候一定校验
///
/// 正式安装必须有签名清单登记的哈希和体积。只有隔离的 --apply-test 可用无摘要样本。
fn download_and_apply(
    info: &bot_sys::update::UpdateInfo,
    exe_path: &std::path::Path,
    temp_root: &std::path::Path,
    tx: &std::sync::mpsc::Sender<(u8, String)>,
    launch: bool,
) -> Result<String, String> {
    std::fs::create_dir_all(temp_root).map_err(|e| format!("建临时目录失败：{e}"))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let work = temp_root.join(format!("staging-{}-{}", std::process::id(), stamp.as_nanos()));
    std::fs::create_dir(&work).map_err(|e| format!("建暂存目录失败：{e}"))?;
    struct Staging(std::path::PathBuf);
    impl Drop for Staging {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    let _cleanup = Staging(work.clone());
    let bin = work.join("download.bin");

    let expected = info
        .expected_sha256
        .as_ref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if launch && (expected.is_none() || !info.single_executable || info.total_bytes <= 0) {
        return Err("缺少已验证的程序摘要或大小".into());
    }

    // 差量失败只回退到同一份签名清单的整包。
    if info.single_executable && !info.delta_urls.is_empty() {
        if let Some(note) = try_delta_update(info, exe_path, &work, expected.as_deref(), tx, launch) {
            install_verified(exe_path, &work.join("patched.exe"), info, launch)?;
            return Ok(note);
        }
    }

    let mut last_err = String::from("没有可用的下载地址");
    let mut ok = false;
    for (i, url) in info.urls.iter().enumerate() {
        let host = bot_sys::http::host_of(url).unwrap_or_else(|| "?".into());
        let _ = tx.send((
            0,
            format!("下载中（{}/{}) {host}…", i + 1, info.urls.len()),
        ));
        // 每个候选都从零写：File::create 会截断，这就是「回卷」。
        let mut last_report = 0u64;
        let r = bot_sys::http::download_exact(url, &bin, info.total_bytes.max(0) as u64, &mut |written, _total| {
            // 每 2 MB 报一次：100 MB 的包不会把界面刷成刷屏，而进度条仍然在动。
            if written - last_report >= 2 * 1024 * 1024 {
                last_report = written;
                let pct = if info.total_bytes > 0 {
                    ((written as f64 / info.total_bytes as f64) * 100.0).min(99.0) as u8
                } else {
                    50
                };
                let _ = tx.send((
                    pct,
                    format!(
                        "下载中 {:.1} / {:.1} MB（{host}）",
                        written as f64 / 1_048_576.0,
                        info.total_bytes as f64 / 1_048_576.0
                    ),
                ));
            }
        });
        match r {
            Ok(_) => {
                let _ = tx.send((99, "校验完整性…".to_string()));
                if let Some(want) = &expected {
                    if bot_sys::applier::sha256_file(&bin)? != *want {
                        last_err = format!("{host} SHA256 不符，已拒绝");
                        continue;
                    }
                }
                ok = true;
                break;
            }
            Err(e) => {
                last_err = format!("{host}：{e}");
                let _ = std::fs::remove_file(&bin);
            }
        }
    }
    if !ok {
        return Err(format!("所有下载通道均失败（最后一条：{last_err}）"));
    }

    // 取出新版 exe：裸 exe 直接用；zip 解压后找第一层（或根级）的 exe。
    let new_exe = if info.single_executable {
        // 只读前 2 字节验 MZ 魔数，不再把整份 exe 读进内存。
        if !bot_sys::applier::file_starts_with(&bin, b"MZ")
            .map_err(|e| format!("读取下载内容失败：{e}"))?
        {
            return Err("下载内容不是 PE 可执行文件（镜像可能返回了错误页）".to_string());
        }
        bin.clone()
    } else {
        let _ = tx.send((99, "解包…".to_string()));
        let dir = work.join("extracted");
        unzip_to(&bin, &dir)?;
        find_exe(&dir).ok_or_else(|| "zip 里找不到 exe".to_string())?
    };

    let _ = tx.send((99, "交换文件…".to_string()));
    install_verified(exe_path, &new_exe, info, launch)?;
    let hash_note = if expected.is_some() {
        "SHA256 已校验"
    } else {
        "清单未提供 SHA256，仅校验体积"
    };
    // 只有真启动了新实例才能说「已启动」；`--apply-test` 走 launch=false，
    // 说「已启动」就是在报告一件没发生的事。
    if launch {
        Ok(format!(
            "[Info] v{} 已就位（{hash_note}），新版本已启动，本窗口即将退出",
            info.version
        ))
    } else {
        Ok(format!(
            "[Info] v{} 已就位（{hash_note}），未启动新实例（测试模式）",
            info.version
        ))
    }
}

/// 尝试差量更新：下载小体积 `.ebdp` 补丁 → 本地与当前 exe 合成新版 → 双 SHA256 校验 → 原子交换。
/// 返回 `Some(成功说明)` 表示已彻底完成；返回 `None` 表示不可用/校验失败，由调用方无缝回退整包下载。
fn try_delta_update(
    info: &bot_sys::update::UpdateInfo,
    exe_path: &std::path::Path,
    work: &std::path::Path,
    expected_new_sha: Option<&str>,
    tx: &std::sync::mpsc::Sender<(u8, String)>,
    launch: bool,
) -> Option<String> {
    let want_old = info.delta_from_sha256.as_deref()?;
    let want_patch = info.delta_sha256.as_deref()?;
    let want_new = expected_new_sha?;
    if info.delta_bytes <= 0 || bot_sys::applier::sha256_file(exe_path).ok()?.as_str() != want_old {
        let _ = tx.send((0, "差量基线不符，回退整包下载…".to_string()));
        return None;
    }

    let patch_file = work.join("update.ebdp");
    let patched_exe = work.join("patched.exe");
    let mut downloaded = false;
    let mut patch_written = 0u64;

    for (i, url) in info.delta_urls.iter().enumerate() {
        let host = bot_sys::http::host_of(url).unwrap_or_else(|| "?".into());
        let _ = tx.send((
            0,
            format!("差量补丁下载中（{}/{}) {host}…", i + 1, info.delta_urls.len()),
        ));
        let mut last_report = 0u64;
        let r = bot_sys::http::download_exact(url, &patch_file, info.delta_bytes as u64, &mut |written, _total| {
            if written - last_report >= 512 * 1024 {
                last_report = written;
                let pct = if info.delta_bytes > 0 {
                    ((written as f64 / info.delta_bytes as f64) * 90.0).min(90.0) as u8
                } else {
                    45
                };
                let _ = tx.send((
                    pct,
                    format!(
                        "差量补丁 {:.1} / {:.1} MB（{host}）",
                        written as f64 / 1_048_576.0,
                        info.delta_bytes as f64 / 1_048_576.0
                    ),
                ));
            }
        });
        if let Ok(n) = r {
            if info.delta_bytes > 0 && n != info.delta_bytes as u64 {
                let _ = std::fs::remove_file(&patch_file);
                continue;
            }
            patch_written = n;
            downloaded = true;
            break;
        }
        let _ = std::fs::remove_file(&patch_file);
    }
    if !downloaded {
        let _ = tx.send((0, "差量补丁下载失败，自动回退整包下载…".to_string()));
        return None;
    }

    if bot_sys::applier::sha256_file(&patch_file).ok().as_deref() != Some(want_patch) {
        let _ = std::fs::remove_file(&patch_file);
        let _ = tx.send((0, "差量补丁校验不通过，自动回退整包下载…".to_string()));
        return None;
    }

    let _ = tx.send((94, "正在本地合成新版程序（差量应用）…".to_string()));
    if let Err(e) = bot_sys::deltapatch::apply_patch(exe_path, &patch_file, &patched_exe) {
        let _ = std::fs::remove_file(&patch_file);
        let _ = std::fs::remove_file(&patched_exe);
        let _ = tx.send((0, format!("差量合成失败（{e}），自动回退整包下载…")));
        return None;
    }

    if std::fs::metadata(&patched_exe).ok()?.len() != info.total_bytes as u64
        || bot_sys::applier::sha256_file(&patched_exe).ok().as_deref() != Some(want_new)
        || !bot_sys::applier::file_starts_with(&patched_exe, b"MZ").unwrap_or(false)
    {
        let _ = std::fs::remove_file(&patched_exe);
        let _ = tx.send((0, "差量合成后校验失败，自动回退整包下载…".to_string()));
        return None;
    }
    let _ = tx.send((99, "交换文件…".to_string()));

    let delta_mb = patch_written as f64 / 1_048_576.0;
    let full_mb = info.total_bytes as f64 / 1_048_576.0;
    let summary = if info.total_bytes > 0 {
        format!("差量补丁 {delta_mb:.1} MB，省去整包 {full_mb:.1} MB，双 SHA256 已校验")
    } else {
        format!("差量补丁 {delta_mb:.1} MB，双 SHA256 已校验")
    };
    if launch {
        Some(format!(
            "[Info] v{} 差量更新已就位（{summary}），新版本已启动，本窗口即将退出",
            info.version
        ))
    } else {
        Some(format!(
            "[Info] v{} 差量更新已就位（{summary}），未启动新实例（测试模式）",
            info.version
        ))
    }
}

/// 极简 zip 解包（只认 store + deflate，够解官方发的发版包）。
/// 解包 zip 到 `out`。用系统的 `tar.exe`（Windows 10 1803 起自带 bsdtar，认 zip）。
///
/// 自己写 deflate 解码器是能写的，但那是 400 行没人测过的位操作代码，只在
/// 「兼容 ≤2.0.2 老发版 zip」这条冷路径上跑 —— 一旦有 bug 就是把一个坏 exe
/// 换上去。系统自带 bsdtar 用的是 libarchive，比这个项目里任何自研代码都可靠。
fn unzip_to(zip: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("建解包目录失败：{e}"))?;
    let o = bot_sys::exec::run(
        "tar.exe",
        &[
            "-xf",
            &zip.to_string_lossy(),
            "-C",
            &out.to_string_lossy(),
        ],
        std::time::Duration::from_secs(120),
    );
    if o.status != 0 || o.timed_out {
        return Err(format!("解包失败（tar 退出码 {}）：{}", o.status, o.text.trim()));
    }
    Ok(())
}

fn install_verified(exe: &std::path::Path, staged: &std::path::Path, info: &bot_sys::update::UpdateInfo, launch: bool) -> Result<(), String> {
    let old = bot_sys::applier::swap_exe(exe, staged)?;
    if launch {
        bot_sys::applier::launch_new_version(exe, old, info.expected_sha256.as_deref().unwrap_or_default())?;
        release_notes::record(exe, info);
    }
    Ok(())
}

/// 在解包目录里找一个 exe：先根级，再一层子目录（老发版包的内层目录不固定）。
fn find_exe(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dirs = vec![dir.to_path_buf()];
    let mut best: Option<(u64, std::path::PathBuf)> = None;
    while let Some(d) = dirs.pop() {
        let rd = std::fs::read_dir(&d).ok()?;
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if dirs.len() < 8 {
                    dirs.push(p);
                }
            } else if p
                .extension()
                .map(|x| x.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                // 多个 exe 时取最大的那个：发版包里常常带一堆运行时 dll/exe。
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                if best.as_ref().map(|(s, _)| size > *s).unwrap_or(true) {
                    best = Some((size, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

// MARK: 渲染

fn screenshot_advice((frames, suspicious): (bool, bool)) -> String {
    let status = match (frames, suspicious) {
        (false, false) => "请在开发者选项中开启「训练数据采集（存帧）」和「可疑帧收集（排障）」。",
        (true, false) => "「训练数据采集（存帧）」已开启，请再开启「可疑帧收集（排障）」。",
        (false, true) => "「可疑帧收集（排障）」已开启，请再开启「训练数据采集（存帧）」。",
        (true, true) => "「训练数据采集（存帧）」和「可疑帧收集（排障）」均已开启。",
    };
    format!("{status}更改将在下次挂机时生效。为帮助我们定位并修复问题，请在复现后将相关截图和反馈包一起发送。")
}

impl Render for ConsoleApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 先把上一帧（或上几帧）换下来的预览纹理从 sprite atlas 里摘掉。
        //
        // `pump_events` 拿不到 `&mut Window`，只能把旧 `RenderImage` 攒在
        // `preview_image_stale` 里，到这里统一 `drop_image`。少这一步，
        // atlas 里每帧留一份整帧纹理 —— 挂机越久显存越满、整机越卡。
        self.flush_stale_preview_images(window);
        if std::mem::take(&mut self.runs.clear_search_input) {
            self.texts.set("Search", "", window, cx);
        }
        self.flush_settings_text_sync(window, cx);
        if std::mem::take(&mut self.runs.blur_search) && self.search_input_focused(window, cx) {
            window.blur(cx);
        }
        if std::mem::take(&mut self.runs.focus_search) {
            if let Some(input) = self.texts.get("Search") {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        if self.pending_activate_window {
            self.pending_activate_window = false;
            window.activate();
        }
        let mode = self.mode;

        // 中栏内容由 NavMode 决定（正式版：10 个页面各有自己的面板）
        let body = match mode {
            NavMode::Home => pages::home(self, cx),
            NavMode::Game => pages::game(self, cx),
            NavMode::Settings | NavMode::DevTools => {
                if mode == NavMode::DevTools {
                    pages::devtools(self, cx)
                } else {
                    pages::settings(self, cx)
                }
            }
            NavMode::Update => pages::update(self, cx),
            NavMode::GitHub => pages::github(self, cx),
            NavMode::Network => pages::network(self, cx),
            NavMode::LogViewer => pages::logs(self, cx),
            NavMode::Feedback => pages::feedback(self, cx),
            NavMode::About => pages::about(self, cx),
        };

        // 中栏顶部的三级页签条（首页没有）
        let subtabs = if mode.subtabs_for(self.region).is_empty() {
            None
        } else {
            Some(
                shell::render_subtabs(mode, self.region, self.subtab(mode), self.runs.tab_marker, cx).into_any_element(),
            )
        };

        // 右栏三态：首页不显示、设置类折叠成窄条、挂机页完整
        let right = match mode.right_column() {
            nav::RightColumn::Hidden => None,
            // 设置类页面右栏默认折叠，但**必须能展开**：早先这里无视开关恒渲染窄条，
            // 点窄条时状态翻了却没有任何视觉变化 —— 表现为「点了没反应」。
            // 挂机页与设置类各有一个开关，各自的默认值都保留官方截图的像素基准。
            nav::RightColumn::Collapsed if !self.side_open => {
                Some(right_panel::render_collapsed(cx).into_any_element())
            }
            nav::RightColumn::Full if !self.right_open => {
                Some(right_panel::render_collapsed(cx).into_any_element())
            }
            nav::RightColumn::Collapsed | nav::RightColumn::Full => Some(
                right_panel::render(
                    right_panel::RightPanelData {
                        preview: self.preview.as_ref(),
                        preview_image: self.preview_image.as_ref(),
                        preview_on: self.preview_on,
                        preview_rect: &self.dwm_rect,
                        preview_hwnd: &self.self_hwnd,
                        dwm_active: self.dwm_active,
                        step_label: if self.runtime.snapshot().state == RunState::Running {
                            self.engine.trace.status()
                        } else { String::new() },
                        screen_label: self.last_screen_label(),
                        state_label: self.runtime.snapshot().state.label(),
                        module_name: catalog::find(&self.session_module_id).unwrap_or_else(|| self.selected()).name,
                        matches: self.engine_matches,
                        target_matches: if self.session_module_id.is_empty() {
                            self.settings.read_with(cx, |s, _| {
                                s.cfg.match_limits(self.selected().id).matches
                            })
                        } else {
                            self.runs.target_matches
                        },
                        key_matches: self.engine_key_matches,
                        leveled: self.leveled_count(),
                        elapsed_s: self.engine_elapsed,
                        logs: self.visible_logs(),
                        log_scroll: &self.log_scroll,
                        log_filter_ix: self.pick_ix("pick-rp-filter", logview::LogMode::DEFAULT_IX),
                        log_filter_open: self.is_select_open("pick-rp-filter"),
                        selected_log: self.log_context_menu.as_ref().map(|(l, _)| l),
                    },
                    cx,
                )
                .into_any_element(),
            ),
        };

        // 外壳：顶栏横跨整个窗口，下面才是三列；外层 relative 承载引导/更新弹窗遮罩。
        // 若正在展示「新版本更新内容」弹窗，待其关闭后再顺次显示代理更新弹窗，避免双层遮罩重叠。
        let modal = (!self.update_dialog)
            .then(|| self.proxy_guide_modal.clone())
            .flatten()
            .map(|kind| {
                let (tag, title, headline, detail, tip, secondary_label, primary_label) = match kind
                {
                    ProxyGuideModal::Missing(region) => {
                        let srv = if region == ServerRegion::Cn {
                            "国服"
                        } else {
                            "国际服"
                        };
                        (
                            "首次运行引导",
                            "首次运行需添加进程代理文件",
                            format!("{srv}尚未投放进程内代理（xinput1_3.dll / xinput1_4.dll）"),
                            "已为你自动跳转至「设置 → 手柄与输入」页面。首次使用时请点击下方「立即投放代理」或页面中的「投放代理到游戏目录」，当状态显示为「代理已投放」即为正常。",
                            "若游戏已在运行，投放完成后请重启一次游戏让代理 DLL 生效；若未自动定位到游戏目录，可点「手动选择目录...」指定 Binaries\\Win64。",
                            "留在手柄后端页",
                            "立即投放代理到游戏目录",
                        )
                    }
                    ProxyGuideModal::Outdated(ref regions) => {
                        let srv = format_region_list(regions);
                        (
                            "代理组件更新",
                            "检测到旧版手柄代理 DLL，需要更新",
                            format!("{srv}游戏目录中的代理文件（xinput1_3.dll / xinput1_4.dll）为旧版本或配置不匹配"),
                            "旧版代理在关闭挂机后可能导致物理手柄无法占用 slot0 接管游戏控制权。请点击下方「立即更新代理文件」，将游戏目录中的代理组件覆盖升级为最新版。",
                            "若游戏正在运行，更新完成后请重启一次游戏，新版代理 DLL 才会生效。",
                            "稍后再说",
                            "立即更新代理文件",
                        )
                    }
                };
                let weak_deploy = cx.weak_entity();
                let weak_close = cx.weak_entity();
                div()
                    .id("proxy-guide-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(gpui::rgba(0x000000b8))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .id("proxy-guide-card")
                            .max_h(gpui::relative(0.94))
                            .overflow_y_scrollbar()
                            .w(px(480.))
                            .max_w(px(520.))
                            .p(px(20.))
                            .gap(px(12.))
                            .rounded(px(ui::R_LG))
                            .bg(ui::c(ui::BG_CARD))
                            .border_1()
                            .border_color(ui::c(ui::WARN))
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .items_center()
                                    .child(ui::tag_pill(tag, ui::Tone::Warn))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(ui::c(ui::TEXT_STRONG))
                                            .child(title),
                                    ),
                            )
                            .child(ui::callout_box(
                                "检测结果",
                                ui::Tone::Danger,
                                headline,
                                detail,
                            ))
                            .child(ui::tip_row("操作提示", ui::Tone::Info, tip))
                            .child(self.error_help(cx))
                            .child(
                                h_flex()
                                    .w_full()
                                    .mt(px(4.))
                                    .gap(px(10.))
                                    .justify_end()
                                    .child(
                                        div()
                                            .id("proxy-modal-stay")
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                let _ = weak_close.update(cx, |me, cx| {
                                                    me.proxy_guide_modal = None;
                                                    cx.notify();
                                                });
                                            })
                                            .child(ui::btn_outline(secondary_label)),
                                    )
                                    .child(
                                        div()
                                            .id("proxy-modal-deploy")
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                let _ = weak_deploy.update(cx, |me, cx| {
                                                    me.proxy_guide_modal = None;
                                                    me.goto_settings_tab(2, cx);
                                                    me.pad_deploy_proxy(None, cx);
                                                });
                                            })
                                            .child(ui::btn_primary(primary_label)),
                                    ),
                            ),
                    )
            });

        let start_blocked_overlay = self.start_blocked_modal.clone().map(|(title, detail)| {
            let weak_bg = cx.weak_entity();
            let weak_btn = cx.weak_entity();
            div()
                .id("start-blocked-backdrop")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x000000b8))
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, _, cx| {
                    let _ = weak_bg.update(cx, |me, cx| {
                        me.start_blocked_modal = None;
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .id("start-blocked-card")
                        .max_h(gpui::relative(0.94))
                        .w(px(460.))
                        .max_w(px(500.))
                        .p(px(20.))
                        .gap(px(12.))
                        .rounded(px(ui::R_LG))
                        .bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(ui::c(ui::WARN))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .overflow_y_scrollbar()
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(ui::tag_pill("无法启动挂机", ui::Tone::Warn))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child(title.clone()),
                                ),
                        )
                        .child(ui::callout_box(
                            "原因说明",
                            ui::Tone::Warn,
                            title,
                            detail,
                        ))
                        .child(self.error_help(cx))
                        .child(
                            h_flex()
                                .w_full()
                                .mt(px(4.))
                                .justify_end()
                                .child(
                                    div()
                                        .id("start-blocked-ok")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_btn.update(cx, |me, cx| {
                                                me.start_blocked_modal = None;
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_primary("我知道了")),
                                ),
                        ),
                )
        });

        let log_detail_overlay = self.log_detail_modal.clone().map(|line| {
            let weak_copy = cx.weak_entity();
            let weak_close = cx.weak_entity();
            let weak_bg = cx.weak_entity();
            let line_for_copy = line.clone();
            let tone = match line.level {
                bot_sys::LogLevel::Error => ui::Tone::Danger,
                bot_sys::LogLevel::Warn => ui::Tone::Warn,
                bot_sys::LogLevel::Success => ui::Tone::Success,
                bot_sys::LogLevel::Info | bot_sys::LogLevel::Debug => ui::Tone::Info,
            };
            let level_label = match line.level {
                bot_sys::LogLevel::Error => "ERROR",
                bot_sys::LogLevel::Warn => "WARN",
                bot_sys::LogLevel::Success => "SUCCESS",
                bot_sys::LogLevel::Debug => "DEBUG",
                bot_sys::LogLevel::Info => "INFO",
            };
            div()
                .id("log-detail-backdrop")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x000000b0))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    let _ = weak_bg.update(cx, |me, cx| {
                        me.log_detail_modal = None;
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .id("log-detail-card")
                        .max_h(gpui::relative(0.94))
                        .overflow_y_scrollbar()
                        .w(px(580.))
                        .max_w(px(640.))
                        .p(px(18.))
                        .gap(px(12.))
                        .rounded(px(ui::R_LG))
                        .bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(ui::c(ui::BORDER_CARD))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .items_center()
                                .child(ui::tag_pill(level_label, tone))
                                .child(ui::tag_pill(format!("[{}]", line.time), ui::Tone::Warn))
                                .child(
                                    div()
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child("完整日志内容"),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .id("log-detail-text")
                                .max_h(px(300.))
                                .overflow_y_scrollbar()
                                .p(px(12.))
                                .rounded(px(ui::R_MD))
                                .bg(ui::c(ui::LOG_BOX))
                                .border_1()
                                .border_color(ui::c(ui::BORDER_INNER))
                                .text_size(px(12.5))
                                .line_height(px(19.5))
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child(line.text.clone()),
                        )
                        .when(matches!(line.level, bot_sys::LogLevel::Warn | bot_sys::LogLevel::Error), |el| {
                            el.child(self.error_help(cx))
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(10.))
                                .justify_end()
                                .child(
                                    div()
                                        .id("log-detail-copy")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_copy.update(cx, |me, cx| {
                                                me.copy_single_log(&line_for_copy, cx);
                                                me.log_detail_modal = None;
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_primary("复制完整日志")),
                                )
                                .child(
                                    div()
                                        .id("log-detail-close")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_close.update(cx, |me, cx| {
                                                me.log_detail_modal = None;
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_outline("关闭")),
                                ),
                        ),
                )
        });

        let proxy_deployed_overlay = self.proxy_deployed_modal.as_ref().map(|state| {
            let weak_close = cx.weak_entity();
            let tone = if state.game_running || state.partial_fail.is_some() {
                ui::Tone::Warn
            } else {
                ui::Tone::Success
            };
            let border_color = if state.game_running || state.partial_fail.is_some() {
                ui::c(ui::WARN)
            } else {
                ui::c(ui::ACCENT)
            };
            let tag_text = if state.game_running {
                "请重启游戏"
            } else if state.partial_fail.is_some() {
                "部分成功"
            } else {
                "投放成功"
            };
            let title_text = if state.partial_fail.is_some() {
                "代理部分投放成功 · 请重启游戏生效"
            } else {
                "代理已投放 · 请重启游戏生效"
            };
            let main_tip = if state.game_running {
                "检测到游戏正在运行中：请先彻底关闭游戏，再重新启动游戏，否则新投放的代理不会生效！"
            } else {
                "代理文件已写入游戏目录：如果游戏之前已打开，请彻底关闭并重新启动一次游戏；若尚未打开，直接启动游戏即可开始挂机。"
            };
            let targets = state.targets.clone();
            let partial_fail = state.partial_fail.clone();

            div()
                .id("proxy-deployed-backdrop")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x000000c2))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .id("proxy-deployed-card")
                        .max_h(gpui::relative(0.94))
                        .overflow_y_scrollbar()
                        .w(px(520.))
                        .max_w(px(580.))
                        .p(px(20.))
                        .gap(px(12.))
                        .rounded(px(ui::R_LG))
                        .bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(border_color)
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .items_center()
                                .child(ui::tag_pill(tag_text, tone))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child(title_text),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .p(px(12.))
                                .gap(px(6.))
                                .rounded(px(ui::R_MD))
                                .bg(ui::ca(ui::WASH))
                                .border_1()
                                .border_color(border_color)
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(if state.game_running {
                                            ui::c(ui::WARN)
                                        } else {
                                            ui::c(ui::TEXT_STRONG)
                                        })
                                        .child(main_tip),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(ui::c(ui::TEXT_MUTED))
                                        .child("提示：进程内代理生效后，挂机时无需拔掉实体手柄。"),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .p(px(10.))
                                .gap(px(4.))
                                .rounded(px(ui::R_MD))
                                .bg(ui::ca(ui::WASH))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ui::c(ui::TEXT_MUTED))
                                        .child("已投放目录"),
                                )
                                .children(targets.into_iter().map(|line| {
                                    div()
                                        .text_size(px(12.))
                                        .text_color(ui::c(ui::TEXT))
                                        .child(format!("• {line}"))
                                })),
                        )
                        .when_some(partial_fail, |this, err| {
                            this.child(
                                div()
                                    .w_full()
                                    .p(px(10.))
                                    .rounded(px(ui::R_MD))
                                    .bg(ui::ca(ui::WASH))
                                    .text_size(px(12.))
                                    .text_color(ui::c(ui::DANGER))
                                    .child(format!("未投放目录失败原因：{err}")),
                            ).child(self.error_help(cx))
                        })
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .pt(px(4.))
                                .child(
                                    div()
                                        .id("proxy-deployed-ok")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_close.update(cx, |me, cx| {
                                                me.proxy_deployed_modal = None;
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_primary("我知道了")),
                                ),
                        ),
                )
        });

        let abnormal_stop_overlay = self.abnormal_stop_modal.as_ref().map(|state| {
            let weak_bg = cx.weak_entity();
            let weak_close = cx.weak_entity();
            let weak_copy = cx.weak_entity();
            let weak_open = cx.weak_entity();
            let report = &state.report;
            let tone = match report.diagnosis.severity {
                abnormal_stop::DiagnosisSeverity::Danger => ui::Tone::Danger,
                abnormal_stop::DiagnosisSeverity::Warn => ui::Tone::Warn,
            };
            let border_color = match report.diagnosis.severity {
                abnormal_stop::DiagnosisSeverity::Danger => ui::c(ui::DANGER),
                abnormal_stop::DiagnosisSeverity::Warn => ui::c(ui::WARN),
            };
            let img_src = state
                .image
                .as_ref()
                .map(|arc| gpui::ImageSource::Render(arc.clone()));
            let frame_meta = match (state.frame_size, &report.saved_png) {
                (Some((w, h)), Some(p)) => format!("{w}×{h} · 已保存至 {}", p.display()),
                (Some((w, h)), None) => format!("{w}×{h} · 内存状态帧"),
                (None, _) => "未采集到有效游戏画面（例如窗口已关闭或尚未抓到首帧）".to_string(),
            };
            let copy_text = report.format_summary();
            let copy_label = if state.copied {
                "已复制摘要 ✓"
            } else {
                "复制诊断摘要"
            };
            let saved_dir = report
                .saved_png
                .as_ref()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()));
            let screen_meta = format!(
                "{}（OCR {} 词{}）",
                report.screen_label,
                report.ocr_words,
                if report.blind { " · 全黑帧" } else { "" }
            );
            let evidence_text = report.evidence.trim().to_string();
            let hints = report.diagnosis.hints.clone();

            div()
                .id("abnormal-stop-backdrop")
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x000000c2))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    let _ = weak_bg.update(cx, |me, cx| {
                        me.close_abnormal_stop_modal();
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .id("abnormal-stop-card")
                        .w(px(620.))
                        .max_w(px(680.))
                        .max_h((window.viewport_size().height - px(32.)).min(px(790.)))
                        .p(px(20.))
                        .gap(px(12.))
                        .rounded(px(ui::R_LG))
                        .bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(border_color)
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // 顶栏：标签 + 标题 + 时间/模块信息
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .items_center()
                                .child(ui::tag_pill(report.diagnosis.category.clone(), tone))
                                .child(
                                    div()
                                        .text_size(px(16.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child("流程非正常结束 · 现场状态"),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(ui::c(ui::TEXT_MUTED))
                                        .child(format!(
                                            "{} · {}（{}场）",
                                            report.timestamp,
                                            report.module_name,
                                            report.matches_done
                                        )),
                                ),
                        )
                        // 中部可滚动区：截图 + 简易判断 + 建议
                        .child(
                            v_flex()
                                .id("abnormal-stop-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scrollbar()
                                .gap(px(10.))
                                // 游戏状态帧截图预览
                                .child(
                                    v_flex()
                                        .w_full()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(260.))
                                                .rounded(px(ui::R_MD))
                                                .bg(ui::c(ui::BG_APP))
                                                .border_1()
                                                .border_color(ui::c(ui::BORDER_CARD))
                                                .overflow_hidden()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .map(|box_el| match img_src {
                                                    Some(src) => box_el.child(
                                                        gpui::img(src)
                                                            .w_full()
                                                            .h_full()
                                                            .object_fit(gpui::ObjectFit::Contain),
                                                    ),
                                                    None => box_el.child(
                                                        div()
                                                            .text_size(px(13.))
                                                            .text_color(ui::c(ui::TEXT_MUTED))
                                                            .child("暂无可展示的游戏状态帧截图"),
                                                    ),
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ui::c(ui::TEXT_MUTED))
                                                .child(frame_meta),
                                        ),
                                )
                                // 简易判断 Callout
                                .child(ui::callout_box(
                                    "简易判断",
                                    tone,
                                    report.diagnosis.summary.clone(),
                                    format!("结束原因：{}", report.reason),
                                ))
                                // 当时画面与识别依据
                                .child(
                                    v_flex()
                                        .w_full()
                                        .p(px(10.))
                                        .gap(px(4.))
                                        .rounded(px(ui::R_MD))
                                        .bg(ui::c(ui::BG_APP))
                                        .border_1()
                                        .border_color(ui::c(ui::BORDER_CARD))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(ui::c(ui::TEXT_STRONG))
                                                .child(format!("当时识别画面：{screen_meta}")),
                                        )
                                        .when(!evidence_text.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(ui::c(ui::TEXT_MUTED))
                                                    .child(format!("识别依据：{evidence_text}")),
                                            )
                                        }),
                                )
                                // 排查建议
                                .when(!hints.is_empty(), |el| {
                                    el.child(
                                        v_flex()
                                            .w_full()
                                            .p(px(10.))
                                            .gap(px(4.))
                                            .rounded(px(ui::R_MD))
                                            .bg(ui::c(ui::BG_APP))
                                            .border_1()
                                            .border_color(ui::c(ui::BORDER_CARD))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ui::c(ui::TEXT_STRONG))
                                                    .child("排查建议"),
                                            )
                                            .children(hints.into_iter().enumerate().map(|(i, h)| {
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(ui::c(ui::TEXT_MUTED))
                                                    .child(format!("{}. {h}", i + 1))
                                            })),
                                    )
                                }),
                        )
                        // 固定在滚动区外，截图或排查建议很长时也能直接跳转。
                        .child(self.error_help(cx))
                        // 底部操作按钮
                        .child(
                            h_flex()
                                .w_full()
                                .pt(px(4.))
                                .gap(px(8.))
                                .justify_end()
                                .when_some(saved_dir, |el, dir| {
                                    el.child(
                                        div()
                                            .id("abnormal-stop-open-dir")
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                let dir_clone = dir.clone();
                                                let _ = weak_open.update(cx, |me, cx| {
                                                    me.open_folder(&dir_clone, "截图目录", cx);
                                                });
                                            })
                                            .child(ui::btn_outline("打开截图目录")),
                                    )
                                })
                                .child(
                                    div()
                                        .id("abnormal-stop-copy")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                            let _ = weak_copy.update(cx, |me, cx| {
                                                if let Some(m) = me.abnormal_stop_modal.as_mut() {
                                                    m.copied = true;
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_outline(copy_label)),
                                )
                                .child(
                                    div()
                                        .id("abnormal-stop-ok")
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = weak_close.update(cx, |me, cx| {
                                                me.close_abnormal_stop_modal();
                                                cx.notify();
                                            });
                                        })
                                        .child(ui::btn_primary("我知道了")),
                                ),
                        ),
                )
        });

        let log_ctx_overlay = self.log_context_menu.clone().map(|(line, pos)| {
            let weak_dismiss = cx.weak_entity();
            let weak_copy_one = cx.weak_entity();
            let weak_open = cx.weak_entity();
            let weak_copy_all = cx.weak_entity();
            let line_copy = line.clone();
            let line_open = line.clone();
            let vp = window.viewport_size();
            let menu_w = px(176.);
            let menu_h = px(114.);
            let left = if pos.x + menu_w + px(12.) > vp.width {
                (vp.width - menu_w - px(12.)).max(px(8.))
            } else {
                pos.x
            };
            let top = if pos.y + menu_h + px(12.) > vp.height {
                (vp.height - menu_h - px(12.)).max(px(8.))
            } else {
                pos.y
            };
            div()
                .id("log-ctx-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    let _ = weak_dismiss.update(cx, |me, cx| {
                        me.log_context_menu = None;
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .id("log-ctx-menu")
                        .absolute()
                        .left(left)
                        .top(top)
                        .w(menu_w)
                        .p(px(5.))
                        .gap(px(2.))
                        .rounded(px(ui::R_MD))
                        .bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(ui::c(ui::BTN_BORDER))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .id("log-ctx-copy-one")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(ui::R_SM))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .cursor_pointer()
                                .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_copy_one.update(cx, |me, cx| {
                                        me.copy_single_log(&line_copy, cx);
                                    });
                                })
                                .child("复制选中日志"),
                        )
                        .child(
                            div()
                                .id("log-ctx-view-full")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(ui::R_SM))
                                .text_size(px(12.))
                                .text_color(ui::c(ui::TEXT))
                                .cursor_pointer()
                                .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_open.update(cx, |me, cx| {
                                        me.open_log_detail(line_open.clone(), cx);
                                    });
                                })
                                .child("查看完整内容"),
                        )
                        .child(
                            div()
                                .id("log-ctx-copy-all")
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(ui::R_SM))
                                .text_size(px(12.))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .cursor_pointer()
                                .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_copy_all.update(cx, |me, cx| {
                                        me.log_context_menu = None;
                                        me.copy_logs(cx);
                                    });
                                })
                                .child("复制全部日志"),
                        ),
                )
        });

        let body = self.page(body);
        div()
            .relative()
            .w_full()
            .h_full()
            .capture_key_down(cx.listener(|me, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if !me.has_blocking_modal() && me.runs.search_open {
                        me.close_search();
                        cx.stop_propagation();
                        cx.notify();
                    } else if me.runs.panel.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                    }
                } else if me.runs.search_open
                    && !me.has_blocking_modal()
                    && me.search_input_focused(window, cx)
                    && ev.keystroke.key == "down"
                {
                    me.search_move(1, cx);
                    cx.stop_propagation();
                } else if me.runs.search_open
                    && !me.has_blocking_modal()
                    && me.search_input_focused(window, cx)
                    && ev.keystroke.key == "up"
                {
                    me.search_move(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .w_full()
                    .h_full()
                    .bg(ui::c(ui::BG_APP))
                    .text_color(ui::c(ui::TEXT))
                    .child(shell::render_top_bar(self, window, cx))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(shell::render_rail(self, cx))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .when_some(subtabs, |this, tabs| {
                                        this.child(
                                            h_flex()
                                                .w_full()
                                                .h(px(46.))
                                                .flex_shrink_0()
                                                .px(px(ui::CONTENT_PAD))
                                                .border_b_1()
                                                .border_color(ui::c(ui::BORDER_LINE))
                                                .items_center()
                                                .child(tabs),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id(("page-scroll", mode.index()))
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scrollbar()
                                            .px(px(ui::CONTENT_PAD))
                                            .py(px(ui::CONTENT_PAD))
                                            .child(body),
                                    ),
                            )
                            .when_some(right, |this, panel| this.child(panel)),
                    ),
            )
            .when_some(self.search_overlay(window, cx), |this, m| this.child(m))
            .when_some(self.tools_overlay(cx), |this, m| this.child(motion::overlay("run-tools", m)))
            .when_some(modal, |this, m| this.child(motion::overlay("show-modal", m)))
            .when_some(proxy_deployed_overlay, |this, m| this.child(motion::overlay("show-proxy_deployed_overlay", m)))
            .when_some(start_blocked_overlay, |this, m| this.child(motion::overlay("show-start_blocked_overlay", m)))
            .when_some(log_detail_overlay, |this, m| this.child(motion::overlay("show-log_detail_overlay", m)))
            .when_some(abnormal_stop_overlay, |this, m| this.child(motion::overlay("show-abnormal_stop_overlay", m)))
            .when_some(log_ctx_overlay, |this, m| this.child(motion::overlay("show-log_ctx_overlay", m)))
            .when(self.update_dialog, |root| root.child(motion::overlay("show-update", shell::update_dialog(self, cx))))
    }
}

impl ConsoleApp {
    /// 右栏「当前画面」标签：由引擎最近一帧上报的界面名给出。
    fn last_screen_label(&self) -> &str {
        self.last_screen.as_deref().unwrap_or("—")
    }

    fn leveled_count(&self) -> u64 {
        self.runs.maxed
    }
}

// MARK: 窗口 / IO 决策

/// 「用真实 IO 还是演练」的决策结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoPlan {
    pub hwnd: isize,
    /// true = 抓真实画面 + 发真实按键；false = DryRun（空转）。
    pub real: bool,
    /// 需要提示用户的告警（real=false 时非空）。
    pub warnings: Vec<&'static str>,
}

/// 由「是否找到游戏窗口」推导 IO 方案。
///
/// 抽成纯函数是为了可测：`start()` 里那段逻辑嵌在需要 `Context<Self>` 的方法中，
/// 单测没法覆盖。而「没窗口必须告警」是防止用户挂了几小时发现一场没打的关键，
/// 必须能测。
pub fn plan_io(hwnd: Option<isize>) -> IoPlan {
    let h = hwnd.unwrap_or(0);
    let real = h != 0;
    let warnings = if real {
        Vec::new()
    } else {
        vec![
            "[Warn] 未找到游戏窗口 —— 当前为演练模式（DryRun）",
            "[Warn] 演练模式不会发送任何手柄按键，也不会产生战绩",
            "[Warn] 请先启动游戏，再点停止后重新开始",
        ]
    };
    IoPlan {
        hwnd: h,
        real,
        warnings,
    }
}

/// 按可选服务器归属精确匹配游戏进程的主窗口句柄（对齐正式版 `GameWindow.cs`）。
///
/// - `Some(ServerRegion::Intl)`：只认 `eFootball.exe` 的可见主窗口；
/// - `Some(ServerRegion::Cn)`：只认 `eFootballOnline.exe` 的可见主窗口；
/// - `None`：两服进程都认（供「窗口防卡死」等跨服工具使用）。
///
/// 彻底杜绝旧版「只看窗口标题含 eFootball / 实况足球」把资源管理器目录、浏览器标签页
/// 或另一服客户端误抓成游戏画面的问题。
fn find_game_window() -> Option<isize> {
    find_game_window_for(None)
}

#[cfg(windows)]
fn find_game_window_for(region: Option<ServerRegion>) -> Option<isize> {
    let mut target_pids: Vec<u32> = match region {
        Some(ServerRegion::Intl) => bot_sys::gamepath::pids_of(bot_sys::gamepath::INTL_GAME_EXE),
        Some(ServerRegion::Cn) => bot_sys::gamepath::pids_of(bot_sys::gamepath::CN_GAME_EXE),
        None => {
            let mut v = bot_sys::gamepath::pids_of(bot_sys::gamepath::INTL_GAME_EXE);
            v.extend(bot_sys::gamepath::pids_of(bot_sys::gamepath::CN_GAME_EXE));
            v
        }
    };
    target_pids.sort_unstable();
    target_pids.dedup();
    if target_pids.is_empty() {
        return None;
    }

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn GetWindowTextLengthW(hwnd: isize) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }

    struct ScanCtx {
        pids: Vec<u32>,
        best_hwnd: Option<isize>,
        best_area: i64,
    }

    extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let ctx = &mut *(lparam as *mut ScanCtx);
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if ctx.pids.binary_search(&pid).is_err() {
                return 1;
            }
            let mut r = Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut r) == 0 {
                return 1;
            }
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            if w < 320 || h < 240 {
                return 1;
            }
            if GetWindowTextLengthW(hwnd) <= 0 {
                return 1;
            }
            let area = (w as i64) * (h as i64);
            if area > ctx.best_area {
                ctx.best_area = area;
                ctx.best_hwnd = Some(hwnd);
            }
            1
        }
    }

    let mut ctx = ScanCtx {
        pids: target_pids,
        best_hwnd: None,
        best_area: 0,
    };
    unsafe {
        EnumWindows(enum_proc, &mut ctx as *mut ScanCtx as isize);
    }
    ctx.best_hwnd
}

#[cfg(not(windows))]
fn find_game_window_for(_region: Option<ServerRegion>) -> Option<isize> {
    None
}

fn spawn_ticker(cx: &mut App, entity: gpui::Entity<ConsoleApp>, mut updated: bool) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = entity.update(cx, |app, cx| {
                // 引擎事件是统计的唯一真相来源；本地 tick 只在本机计时（无引擎时也能看到用时）
                app.pump_events(cx);
                app.pump_notify(cx);
                app.runtime.tick();
                if std::mem::take(&mut updated) {
                    bot_sys::applier::acknowledge_startup();
                }
                // GPUI 动画会自行请求下一帧；没有新事件时不重复重绘闲置窗口。
                if app.qq_copied_until.is_some_and(|until| Instant::now() >= until) {
                    app.qq_copied_until = None;
                    cx.notify();
                }
                if app.runtime.snapshot().state == RunState::Running {
                    cx.notify();
                }
            });
        }
    })
    .detach();
}

/// `--paths`：把游戏定位结果全打出来。现场排查「为什么找不到游戏」用它，
/// 不用开界面、不用管理员权限、不碰游戏进程。
fn paths_report() {
    use std::io::Write as _;
    let mut w = std::io::stdout();
    let _ = writeln!(w, "\n===== 游戏路径定位 =====");
    for intl in [true, false] {
        let p = bot_sys::gamepath::profile(intl);
        let _ = writeln!(w, "\n[{}]", p.label);
        let _ = writeln!(
            w,
            "  进程 {}：运行中 {} 个",
            p.process_name,
            bot_sys::gamepath::running_count(p)
        );
        match bot_sys::gamepath::locate_settings(p, "") {
            Some(s) => {
                let _ = writeln!(w, "  Settings.exe：{}", s.display());
                if let Some(d) = bot_sys::gamepath::game_directory(p, "") {
                    let _ = writeln!(w, "  游戏目录：{}", d.display());
                }
            }
            None => {
                let _ = writeln!(w, "  Settings.exe：未定位（游戏没启动过就找不到）");
            }
        }
        match bot_sys::gamepath::locate_game_exe(p, None) {
            Some(e) => {
                let _ = writeln!(w, "  游戏本体：{}", e.display());
                if let Some(d) = e.parent() {
                    let _ = writeln!(
                        w,
                        "  投放目标：{}（代理已投放：{}）",
                        d.display(),
                        bot_sys::proxy::has_proxy(d)
                    );
                }
            }
            None => {
                let _ = writeln!(w, "  游戏本体：未定位");
            }
        }
    }
    let libs = bot_sys::gamepath::steam_libraries();
    let _ = writeln!(w, "\nSteam 库：{} 个", libs.len());
    for l in libs {
        let _ = writeln!(w, "  {}", l.display());
    }
}

/// 装 panic 钩子：把 panic 文本落到 `data-beta/panic-*.txt`。
///
/// 为什么必须有：release 配置是 `panic = "abort"`（`Cargo.toml` 的 `[profile.release]`），
/// panic 之后进程直接 `__fastfail(7)`，Windows 事件日志里只有
/// `0xc0000409 / BEX64 / P9:7`，**一个字的原因都没有**。用户报「点一下某个按钮就闪退」
/// 时，没有这个钩子就只能靠猜。GUI 子系统下 stderr 也是黑洞，打不到任何地方。
///
/// 写盘失败不重试、不 panic：钩子里再 panic 会直接把 abort 变成死循环。
fn install_panic_hook() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "?".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "（payload 不是字符串）".into()
        };
        let bt = std::backtrace::Backtrace::force_capture();
        let text = format!(
            "位置：{loc}\n消息：{payload}\n\n调用栈：\n{bt}\n",
        );
        // 文件名带秒级时间戳：连点几次能分别留下证据，不会被后一次覆盖。
        let (y, mo, d, h, mi, s) = bot_sys::filelog::now_parts6();
        let dir = bot_core::config::AppConfig::beta_data_dir(&exe_dir);
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("panic-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}.txt"));
        let _ = std::fs::write(&path, &text);
        // panic 之后进程会 `__fastfail(7)` 直接死，`Drop` 全不跑。
        // 这里抢在死之前把手柄接管状态清掉：否则共享内存里 `PAD_FLAG_ACTIVE`
        // 一直挂着，用户看到「软件明明没开，手柄却还写着被接管」。
        // C 侧 1500ms 心跳超时会自己透传，所以这不影响游戏能不能操作，
        // 只是让状态和现实一致（并顺手把 PANIC 置位，让代理立刻松手）。
        let _ = bot_input::proxy::clear_takeover_default();
        // 同步抢救已开启「后台停靠 / 幽灵隐藏」的游戏窗口，避免进程 abort 闪退后游戏窗口永久透明隐身在后台。
        let _ = bot_sys::park::try_restore_from_record(&dir);
        // 有控制台时也打一份（`--xxx` 诊断分支跑在终端里，看得到）。
        eprintln!("[panic] {text}");
    }));
}

/// 退出前的最后一道清理（正常退、新版本接管、panic 之外的所有路径都会走到）。
///
/// 三件事，对应三个「软件已经关了但东西还在动」的现场：
///
/// 1. **把手柄接管状态复位**。`PAD_FLAG_ACTIVE` 留在共享内存里时，
///    界面上的「接管中」灯一直亮着，用户以为还有东西在操作游戏。
///    顺手置 `PANIC` 让 C 侧立刻透传，不等 1500ms 心跳超时。
/// 2. **把还没恢复的物理手柄恢复回来**。`pad-restore.txt` 是落盘的恢复记录，
///    引擎线程正常收尾时会 `restore_all`；但如果退出走的是 UI 线程先死的那条路，
///    这里补一刀 —— 真手柄卡在「被禁用」状态是最难自救的故障。
/// 3. **收掉残留的视觉服务**。作业对象会兜住它，但那是内核行为，用户看不见；
///    这里主动杀一次，好让日志和现实一致。
pub(crate) fn final_cleanup() {
    final_cleanup_with(true);
}

fn final_cleanup_with(engine_stopped: bool) {
    let _ = bot_input::proxy::clear_takeover_default();

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    // 手柄恢复与会话标记清理会动 PnP/会话状态：必须在引擎线程**已确认退出**时才做，
    // 否则会与仍在收尾的引擎线程并发触发 PnP 风暴（设备反复枚举）。超时未退时
    // 跳过、留给下次启动兜底——比现在强行恢复更安全。
    if engine_stopped {
        if bot_padctl::has_pending_restore(&exe_dir) {
            // 走 `unless_other_session`：退出兜底与引擎线程同进程，若标记里是**自己**
            // 的 pid（引擎线程异常退出、没来得及撤标记），必须照样恢复 ——
            // 否则用户的手柄永远禁用在设备管理器里，这是最难自救的故障。
            match bot_padctl::restore_all_unless_other_session(&exe_dir) {
                Some((n, msg)) => {
                    if n > 0 {
                        eprintln!("[cleanup] 退出恢复手柄 {n} 个：{msg}");
                    }
                }
                None => eprintln!("[cleanup] 新挂机会话已接管手柄，跳过恢复"),
            }
        }
        // 无论有没有待恢复记录，都把自己留下的会话标记清掉：留着一条指向已退出
        // 进程的标记本身无害（pid 复用那一层已经挡住），但下次排障时看到它还在，
        // 会误以为「上次退出时挂机还没结束」。
        if !bot_padctl::is_other_bot_session_active(&exe_dir) {
            bot_padctl::remove_session_marker(&exe_dir);
        }
    } else {
        eprintln!(
            "[cleanup] 引擎线程退出超时，跳过手柄恢复与会话标记清理（下次启动兜底，避免与仍在收尾的引擎线程并发触发 PnP 风暴）"
        );
    }

    let killed = bot_sys::orphan::kill_orphans_named("vision-svc.exe");
    for k in &killed {
        eprintln!("[cleanup] 收掉视觉服务 pid={}（父进程 {} 已退出）", k.pid, k.ppid);
    }

    // 兜底恢复游戏音频（若用户开启了挂机静音后直接关闭窗口）
    let _ = bot_sys::audio::apply_game_mute(false);

    // 兜底还原停靠窗口：仅在引擎线程已确认退出时执行，避免与仍在运行中的 WGC 并发改写窗口样式。
    if engine_stopped {
        let beta_dir = bot_core::config::AppConfig::beta_data_dir(&exe_dir);
        let _ = bot_sys::park::try_restore_from_record(&beta_dir);
        let _ = bot_sys::park::try_restore_from_record(&exe_dir);
    } else {
        eprintln!("[cleanup] 引擎线程退出超时，跳过并发窗口还原（下次启动自动按停靠记录兜底）");
    }
}

/// 控制台类入口（跑完就 `exit`，不出界面）。
///
/// 这批开关**不能**自提权：`ShellExecuteW("runas")` 起的是新进程，标准输出不会
/// 回到调用者的终端 —— 一旦在这里提权重来，`--diag` / `--selftest` 之类在
/// CI、bash、cmd 里跑就变成「什么都不打印，退出码还是 0」，比失败更难查。
/// 它们本来也不需要管理员（不碰游戏目录、不抓帧）。
const CONSOLE_MODES: &[&str] = &[
    "--smoke",
    "--padtest",
    "--live",
    "--perf",
    "--perf-offline",
    "--replay",
    "--replay-seq",
    "--paths",
    "--make-delta",
    "--apply-delta",
    "--update-check",
    "--apply-test",
    "--kernel-test",
    "--net-probe",
    "--notify-feed-selftest",
    "--diag",
    "--selftest-all",
    "--selftest",
    // 这两个放在这里 = 命令行投放 / 撤回**不会**自己再提权一次。
    //
    // 界面那条路是：本进程已是管理员 → 把自身复制到临时目录 → 带这两个参数跑一次
    // → 读它的 stdout。如果它自己又 `runas` 一次，真正干活的就是第三个进程了，
    // 调用方读到的变成空 stdout + 退出码 0，比直接失败更难查。
    // 命令行直接跑也一样：提权重来会丢掉 stdout，所以宁可如实报 os error 5，
    // 由调用者自己开一个管理员终端。
    "--deploy-proxy",
    "--remove-proxy",
];

fn main() {
    // 必须在任何东西之前：panic 钩子只影响之后发生的 panic。
    install_panic_hook();

    // ---- 自提权（比进程守护还早，顺序不能换）----
    //
    // ## 为什么必须排在 `jobguard::ensure_installed()` **之前**
    //
    // 2026-12-02 实机事故：双击 exe 后**什么都不发生**——没有窗口、没有日志、
    // 没有报错，进程看一眼就没了。禁用提权（`PITCH_NO_ELEVATE=1`）能正常开界面，
    // 直接用 `-Verb RunAs` 启动也能正常开界面，说明死在「自提权重启」这一步。
    //
    // 根因是两条机制撞在一起：
    //
    // 1. `ensure_installed()` 给**自身进程**建了一个带
    //    `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的作业，把自己加进去；
    // 2. `ShellExecuteW` 派生的提权子进程作为作业成员的子进程，**自动继承**
    //    作业身份（这正是作业守护能收掉 `vision-svc` 的原理）；
    // 3. 父进程走 `std::process::exit(0)`，作业句柄随之关闭 →
    //    内核立刻终止作业里的**所有**进程，包括刚刚起来的提权界面。
    //
    // 于是「先装守护、再提权重启」这条路径在 release 下必然自杀，而且
    // 因为杀在子进程的 `main` 之前，一个字节的日志都不会留下。
    //
    // 顺序换成「先提权、后装守护」后：父进程此时不属任何作业，派生的提权子进程
    // 干净存活；子进程走到下面自己装守护，`vision-svc` 照样被守住。
    //
    // ## 其余说明（保留）
    //
    // 为什么放在最顶端而不是「所有诊断分支之后、单实例锁之前」：位置决定覆盖面。
    // 放后面时 `--deploy-proxy` 分支在它之前就 `exit` 了，命令行投放永远以
    // asInvoker 跑；界面里的按钮也只能靠另起一个提权子进程去干活，自己仍是普通
    // 权限 —— 于是 WGC 抓管理员游戏的窗口返回 `0x80070005`、OCR 全空、模块永远
    // Wait，用户看到「在跑但一动不动」。放到最顶端，**整个进程**从头到尾都是
    // 管理员，这两个问题一起消失。
    //
    // 为什么不能只靠 `app.manifest` 的 `requireAdministrator`：gpui-ce 的
    // `windows-manifest` 默认特性也会 embed 一份 `asInvoker` 的 RT_MANIFEST，
    // 两个 `.res` 撞在一起时链接器报 `.rsrc merge failure: multiple non-default
    // manifests` 并自行保留一份 —— 实测留下的是 gpui 那份 asInvoker。
    // 所以运行时这道 `ensure_elevated_or_relaunch` 才是真正的保证。
    //
    // 提权成功后本进程 `exit(0)`，由提权子进程接管；用户看到的就是界面正常打开。
    // 本机 `ConsentPromptBehaviorAdmin=0`（不提示直接提升）时全程无 UAC 弹窗。
    let all_args: Vec<String> = std::env::args().skip(1).collect();
    let console_mode = all_args
        .iter()
        .any(|a| CONSOLE_MODES.iter().any(|m| a == m));
    if !console_mode && !bot_sys::shell::ensure_elevated_or_relaunch(&all_args) {
        // 已经派生了提权后的自己，本进程静默退出（不开第二个窗口）。
        //
        // **这里千万不能先 `jobguard::ensure_installed()`** —— 见上面的说明，
        // 装了守护再退出会把提权子进程一起带走。
        std::process::exit(0);
    }

    // ---- 进程守护（分离式作业，绝不绑定 Ebot-r 自身）----
    //
    // 视觉引擎已内置于进程内，不再依赖外部 `vision-svc.exe`；若仍将本进程自身放进
    // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 作业，由本程序拉起的游戏 / Steam / Settings.exe
    // 会自动继承作业身份，导致关闭挂机软件时 Windows 内核直接强杀游戏（100% 闪退）。
    // `ensure_installed()` 现改为创建分离式作业（`JobGuard::create_detached`），仅在将来
    // 明确需要托管私有辅助子进程时通过 `jobguard::assign(pid)` 单独绑定。
    if let Err(e) = bot_sys::jobguard::ensure_installed() {
        eprintln!("[warn] 进程守护未安装：{e}");
    }

    // 各种无 GUI 自检分支必须在建窗口之前返回，否则会先起 D3D 再退出。
    //
    // `--replay`：用仓库里 153 张真实截图的 OCR 结果驱动状态机。
    // 比 `--selftest` 更有说服力：selftest 用手写脚本帧（我知道答案），
    // replay 用真实 OCR（我不能控制识别结果）。
    // `--live`：真机感知自检（抓真实桌面 → 真实 OCR → 决策）。
    // `--padtest`：真手柄闭环验证（插虚拟手柄 → 发键 → XInput 读回）。
    // `--smoke`：真实 IO 全装配冒烟（RealIo + OCR + ViGEm + 引擎循环）。
    if std::env::args().any(|a| a == "--smoke") {
        let module = std::env::args()
            .skip_while(|a| a != "--module")
            .nth(1)
            .unwrap_or_else(|| bot_core::catalog::ids::INTL_LEAGUE.to_string());
        let report = smoke::run(&module);
        smoke::print_report(&report);
        std::process::exit(if report.all_ok() { 0 } else { 1 });
    }

    if std::env::args().any(|a| a == "--padtest") {
        let report = padtest::run();
        padtest::print_report(&report);
        std::process::exit(if report.all_ok() { 0 } else { 1 });
    }

    if std::env::args().any(|a| a == "--live") {
        let reports = live::run();
        live::print_report(&reports);
        let ok = reports.iter().filter(|r| r.ok()).count();
        std::process::exit(if ok > 0 { 0 } else { 1 });
    }

    // `--perf`：端到端性能基准（抓帧 / 常驻 OCR 冷启动 / 首帧 / 稳态 / 决策）。
    //
    // 为什么不用 `--live` 的 OCR 数字：它每次起一个新进程，1.6 秒里大半是
    // 进程启动 + ONNX 模型加载，不是推理。拿它和正式版日志里的 61ms 比是错的。
    if std::env::args().any(|a| a == "--perf") {
        let rest: Vec<String> = std::env::args()
            .skip_while(|a| a != "--perf")
            .skip(1)
            .collect();
        let rounds: usize = rest.first().and_then(|s| s.parse().ok()).unwrap_or(15);
        // 可选第二个参数 = 检测长边上限，第三个 = 模型档位（tiny / small）。
        //   PitchConsole.exe --perf 15 800 small
        let det_limit: i32 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let tier: &str = rest.get(2).map(|s| s.as_str()).unwrap_or("tiny");
        let report = perf::run_full(rounds, det_limit, tier);
        perf::print_report(&report);
        std::process::exit(if report.errors.is_empty() { 0 } else { 1 });
    }

    if std::env::args().any(|a| a == "--perf-offline") {
        let rest: Vec<String> = std::env::args()
            .skip_while(|a| a != "--perf-offline")
            .skip(1)
            .collect();
        let samples: usize = rest.first().and_then(|s| s.parse().ok()).unwrap_or(20);
        let tier: &str = rest.get(1).map(|s| s.as_str()).unwrap_or("tiny");
        let det_limit: i32 = rest.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        let ocr_t: usize = rest.get(3).and_then(|s| s.parse().ok()).unwrap_or(vision_client::OCR_THREADS);
        let yolo_t: usize = rest.get(4).and_then(|s| s.parse().ok()).unwrap_or(vision_client::YOLO_THREADS);
        std::process::exit(perf::run_offline(samples, tier, det_limit, ocr_t, yolo_t));
    }

    if std::env::args().any(|a| a == "--replay") {
        let report = replay::run(&["intl"]);
        replay::print_report(&report);
        std::process::exit(if report.crashed == 0 && report.empty_ocr == 0 {
            0
        } else {
            1
        });
    }

    // `--replay-seq [path] [--baseline <json>] [--save-baseline <json>]`：
    // 连续时序回放、历史事故回归与跨版本 A/B 决策对比。
    if std::env::args().any(|a| a == "--replay-seq") {
        let rest: Vec<String> = std::env::args()
            .skip_while(|a| a != "--replay-seq")
            .skip(1)
            .collect();
        let mut extra: Option<std::path::PathBuf> = None;
        let mut baseline: Option<std::path::PathBuf> = None;
        let mut save_baseline: Option<std::path::PathBuf> = None;
        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "--baseline" => {
                    if let Some(p) = rest.get(i + 1) {
                        baseline = Some(std::path::PathBuf::from(p));
                        i += 2;
                        continue;
                    }
                }
                "--save-baseline" => {
                    if let Some(p) = rest.get(i + 1) {
                        save_baseline = Some(std::path::PathBuf::from(p));
                        i += 2;
                        continue;
                    }
                }
                arg if !arg.starts_with("--") && extra.is_none() => {
                    extra = Some(std::path::PathBuf::from(arg));
                }
                _ => {}
            }
            i += 1;
        }
        let code = replay::run_sequence_suite(
            extra.as_deref(),
            baseline.as_deref(),
            save_baseline.as_deref(),
        );
        std::process::exit(code);
    }

    // `--selftest-all`：从清单派生的全模块自检（不用记列表）。
    if std::env::args().any(|a| a == "--paths") {
        paths_report();
        std::process::exit(0);
    }

    // `--make-delta <old.exe> <new.exe> <out.ebdp> [--legacy]` / `--apply-delta <old.exe> <patch.ebdp> <out.exe>`：
    // 发布侧一键制作差量补丁 & 本地验证差量合成（无需额外工具）。
    if let Some(mode) = std::env::args().find(|a| a == "--make-delta" || a == "--apply-delta") {
        let rest: Vec<String> = std::env::args()
            .skip_while(|a| a != &mode)
            .skip(1)
            .take(3)
            .collect();
        if rest.len() < 3 {
            if mode == "--make-delta" {
                eprintln!("用法：Ebot-r.exe --make-delta <旧版.exe> <新版.exe> <输出.ebdp> [--legacy]");
            } else {
                eprintln!("用法：Ebot-r.exe --apply-delta <旧版.exe> <补丁.ebdp> <输出.exe>");
            }
            std::process::exit(2);
        }
        let (p1, p2, p3) = (
            std::path::PathBuf::from(&rest[0]),
            std::path::PathBuf::from(&rest[1]),
            std::path::PathBuf::from(&rest[2]),
        );
        if mode == "--make-delta" {
            let old_bytes = match std::fs::read(&p1) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("[Error] 读取旧版文件失败：{e}");
                    std::process::exit(1);
                }
            };
            let new_bytes = match std::fs::read(&p2) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("[Error] 读取新版文件失败：{e}");
                    std::process::exit(1);
                }
            };
            let generate = if std::env::args().any(|arg| arg == "--legacy") {
                bot_sys::deltapatch::create_legacy_patch
            } else {
                bot_sys::deltapatch::create_patch
            };
            match generate(&old_bytes, &new_bytes, &p3) {
                Ok(()) => {
                    let old_sha = bot_sys::applier::sha256_file(&p1).unwrap_or_default();
                    let new_sha = bot_sys::applier::sha256_file(&p2).unwrap_or_default();
                    let patch_sha = bot_sys::applier::sha256_file(&p3).unwrap_or_default();
                    let new_size = new_bytes.len() as u64;
                    let patch_size = std::fs::metadata(&p3).map(|m| m.len()).unwrap_or(0);
                    let desc = bot_sys::deltapatch::describe_patch(patch_size, new_size);
                    println!("[OK] 差量补丁生成完成：{desc}");
                    println!(
                        "{{\"fromSha256\":\"{old_sha}\",\"newSha256\":\"{new_sha}\",\"newSize\":{new_size},\"patchSha256\":\"{patch_sha}\",\"patchSize\":{patch_size}}}"
                    );
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("[Error] 生成差量补丁失败：{e}");
                    std::process::exit(1);
                }
            }
        } else {
            match bot_sys::deltapatch::apply_patch(&p1, &p2, &p3) {
                Ok(()) => {
                    let out_sha = bot_sys::applier::sha256_file(&p3).unwrap_or_default();
                    println!("[OK] 差量应用成功 → {} (SHA256={out_sha})", p3.display());
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("[Error] 差量应用失败：{e}");
                    std::process::exit(1);
                }
            }
        }
    }

    // `--deploy-proxy <dir>` / `--remove-proxy <dir>`：命令行投放 / 撤回入口。
    //
    // 没界面时也能用（`PitchConsole.exe --deploy-proxy "…\Win64"`），界面按钮那条路
    // 则是把本进程复制到临时目录再带这两个参数跑一次，靠 stdout 拿逐条结果。
    //
    // **必须放在单实例锁之前**：它跑完就 exit，不该因为主界面正开着而失败。
    if let Some(mode) = std::env::args().find(|a| a == "--deploy-proxy" || a == "--remove-proxy") {
        let dir = std::env::args()
            .skip_while(|a| a != &mode)
            .nth(1)
            .unwrap_or_default();
        if dir.is_empty() {
            eprintln!("用法：Ebot-r.exe {mode} <游戏 Binaries\\Win64 目录>");
            std::process::exit(2);
        }
        let path = std::path::PathBuf::from(&dir);
        if mode == "--deploy-proxy" {
            // 提权进程里服务端不知道界面选的是哪个服，按目录里现有 exe 判：
            // 有 eFootballOnline.exe 就是国服，否则国际服。
            let exe_name = if path.join("eFootballOnline.exe").is_file() {
                bot_sys::gamepath::CN_GAME_EXE
            } else {
                bot_sys::gamepath::INTL_GAME_EXE
            };
            match bot_sys::proxy::deploy(&path, &format!("{exe_name}.exe")) {
                Ok(r) => {
                    for line in &r.lines {
                        println!("{line}");
                    }
                    println!("[OK] 投放完成：{}", r.dir.display());
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("[Error] 投放失败：{e}");
                    std::process::exit(1);
                }
            }
        } else {
            let lines = bot_sys::proxy::remove(&path);
            let failed = lines.iter().any(|l| l.contains("失败"));
            for line in &lines {
                println!("{line}");
            }
            std::process::exit(if failed { 1 } else { 0 });
        }
    }
    // `--update-check`：跑一次真实版本检查（给自动化验证用，不开界面）。
    // 可选第二参数覆盖「当前版本」，用来验证「发现新版本」那条分支。
    if std::env::args().any(|a| a == "--update-check") {
        let opts = bot_sys::update::CheckOptions::default();
        let forced = std::env::args()
            .skip_while(|a| a != "--update-check")
            .nth(1)
            .filter(|s| !s.starts_with("--"));
        let current = match forced.as_deref() {
            Some(v) => v.trim_start_matches('v').to_string(),
            None => APP_VERSION.trim_start_matches('v').to_string(),
        };
        println!(
            "仓库 {} · 主源 {} · 当前 v{current} · 含测试版 {}",
            opts.repository, opts.primary_base_url, opts.include_prerelease
        );
        match bot_sys::update::check(&opts, &current) {
            bot_sys::update::Check::UpToDate(w) => println!("[UP-TO-DATE] {w}"),
            bot_sys::update::Check::Available(i) => {
                println!("[AVAILABLE] {}  {} 字节", i.name, i.total_bytes);
                println!("  裸 exe：{}", i.single_executable);
                println!("  SHA256：{:?}", i.expected_sha256);
                for u in &i.urls {
                    println!("  · {u}");
                }
            }
            bot_sys::update::Check::Error(e) => println!("[ERROR] {e}"),
        }
        std::process::exit(0);
    }
    // `--apply-test`：实测「下载 → 校验 → 解包 → 交换」这条链，但不启动新实例、不退本进程。
    //
    // 交换的目标换成临时目录里的假 exe，真实程序本体一根手指都不碰 —— 更新器写错的
    // 代价是用户机器上多一个坏文件，所以验证必须在替身上做。
    if std::env::args().any(|a| a == "--apply-test") {
        let dir = std::env::temp_dir().join("pitch-apply-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake_exe = dir.join("PitchConsole.exe");
        std::fs::write(&fake_exe, b"OLD-BUILD").unwrap();
        println!("替身：{}", fake_exe.display());

        let (tx, rx) = std::sync::mpsc::channel();
        // 进度另起一个线程打印：`download_to` 的回调是同步的，主线程被它占着。
        let printer = std::thread::spawn(move || {
            let mut last = String::new();
            while let Ok((_p, t)) = rx.recv() {
                if t != last {
                    println!("  {t}");
                    last = t;
                }
            }
        });
        // 用本地桩跑：真发版包 131 MB，本机从 R2 只有 70 KB/s，一次验证半小时。
        // 桩用 python http.server 起，内容可以是任意字节 —— 链路本身与包大小无关。
        //   PITCH_APPLY_URL=http://127.0.0.1:PORT/x.bin
        //   PITCH_APPLY_SHA=<sha256>   可选，给了就强制校验
        //   PITCH_APPLY_ZIP=1          可选，按 zip 走解包分支
        let info = if let Ok(url) = std::env::var("PITCH_APPLY_URL") {
            // PITCH_APPLY_URL2 给第二个候选：验证「前一个失败后回卷文件、下一个接着下」。
            let mut urls = vec![url];
            if let Ok(u2) = std::env::var("PITCH_APPLY_URL2") {
                urls.push(u2);
            }
            let probe = dir.join("probe.bin");
            let mut total = 0u64;
            // 候选可能都是坏的，探测失败不影响后面的正式下载（拿不到体积就按 0 走）。
            let _ = bot_sys::http::download_to(&urls[0], &probe, &mut |w, _| total = w);
            let size = std::fs::metadata(&probe).map(|m| m.len()).unwrap_or(total);
            let _ = std::fs::remove_file(&probe);
            // PITCH_APPLY_SIZE 允许谎报体积，用来验证「体积不符必须拒绝」这条分支。
            // 不这么做的话，这里用真实下载量填 total_bytes，永远自洽、永远测不到。
            let claimed = std::env::var("PITCH_APPLY_SIZE")
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(size as i64);
            bot_sys::update::UpdateInfo {
            published_at: None, prerelease: None, from_github: false,
                version: "9.9.9-test".into(),
                name: "stub".into(),
                urls,
                total_bytes: claimed,
                body: None,
                single_executable: std::env::var("PITCH_APPLY_ZIP").is_err(),
                expected_sha256: std::env::var("PITCH_APPLY_SHA").ok(),
                delta_urls: Vec::new(),
                delta_bytes: 0,
                delta_sha256: None,
                delta_from_sha256: None,
            }
        } else {
            let mut opts = bot_sys::update::CheckOptions::default();
            // 本地签名验收使用隔离目录，不启动下载的程序，也不查询线上仓库。
            if let Ok(base) = std::env::var("PITCH_APPLY_BASE") {
                opts.primary_base_url = base;
                opts.repository.clear();
            }
            match bot_sys::update::check(&opts, "3.0.0") {
                bot_sys::update::Check::Available(i) => i,
                bot_sys::update::Check::UpToDate(w) => {
                    println!("[SKIP] 已是最新，无可更新：{w}");
                    std::process::exit(0);
                }
                bot_sys::update::Check::Error(e) => {
                    println!("[FAIL] 检查更新失败：{e}");
                    std::process::exit(1);
                }
            }
        };
        println!(
            "目标 v{}  {:.1} MB  裸 exe={}  来源 {} 个",
            info.version,
            info.total_bytes as f64 / 1_048_576.0,
            info.single_executable,
            info.urls.len()
        );
        // 只印体积与哈希，不印完整 URL（里面可能带签名令牌）
        // 保留前两个候选：多候选回卷这件事只有两个以上候选才测得到。
        let mut info = info;
        if std::env::var_os("PITCH_APPLY_BASE").is_some() {
            info.urls.truncate(1);
            info.delta_urls.truncate(1);
        } else {
            info.urls.truncate(2);
        }
        let t0 = std::time::Instant::now();
        let r = download_and_apply(&info, &fake_exe, &dir, &tx, false);
        let exit_code = i32::from(r.is_err());
        let secs = t0.elapsed().as_secs_f64();
        drop(tx);
        let _ = printer.join();
        match r {
            Ok(note) => {
                let size = std::fs::metadata(&fake_exe).map(|m| m.len()).unwrap_or(0);
                let bak = bot_sys::applier::old_path_for(&fake_exe);
                println!("[OK] {note}");
                println!("  用时 {secs:.1}s  新本体 {size} 字节  备份存在={}", bak.is_file());
                // 只校验它是个 PE，不执行 —— 执行就等于把用户的程序换成了发版包
                let head = std::fs::read(&fake_exe).unwrap_or_default();
                println!("  PE 头 = {:?}", &head[..2.min(head.len())]);
            }
            Err(e) => println!("[FAIL] {e}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(exit_code);
    }
    // `--kernel-test`：走完整条内核安装链（下载 → 校验 → 解包 → 落地），但用 PITCH_KERNEL_URL
    // 指向的桩包，不下 38 MB。装到临时 data 目录，不碰用户真实内核。
    if std::env::args().any(|a| a == "--kernel-test") {
        let root = std::env::temp_dir().join("pitch-kernel-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        println!("data_dir = {}", root.display());
        println!("asset    = {}", bot_sys::kernel::release_asset_url());
        let t0 = std::time::Instant::now();
        let r = bot_sys::kernel::download(&root, None, &mut |line| println!("  {line}"));
        let secs = t0.elapsed().as_secs_f64();
        match r {
            Ok(p) => {
                let bytes = bot_sys::kernel::installed_bytes(&root).unwrap_or(0);
                println!("[OK] 用时 {secs:.1}s");
                println!("  路径 = {}", p.display());
                println!("  体积 = {bytes} 字节");
                println!("  is_installed = {}", bot_sys::kernel::is_installed(&root));
                let head = std::fs::read(&p).unwrap_or_default();
                println!("  头两字节 = {:?}", &head[..2.min(head.len())]);
                println!(
                    "  .new 残留 = {}",
                    root.join("fastgithub").join("FastGithub.exe.new").exists()
                );
            }
            Err(e) => println!("[FAIL] {e}"),
        }
        let _ = std::fs::remove_dir_all(&root);
        std::process::exit(0);
    }
    // `--net-probe`：真跑一遍网络测量（不开界面），把延迟表打出来。
    // 复用 `netprobe`，验证的是界面按钮用的同一套探测代码。
    if std::env::args().any(|a| a == "--net-probe") {
        let seeds = bot_sys::servers::seed_servers();
        println!("内置 {} 个服务器", seeds.len());
        // 先做一次最朴素的单点探测：把 8.8.8.8 和第一个游戏服直接打出来。
        // 如果这里就是「无响应」而并发表也全空，说明是探测本身不通（环境/防火墙），
        // 不是并发逻辑的问题——两步分开打就是为了省掉这种猜测。
        for ip in ["8.8.8.8", "1.1.1.1", "34.175.145.144"] {
            println!(
                "  预检 {ip}  icmp={:?}  tcp443={:?}",
                bot_sys::netprobe::icmp_ping(ip, 1500),
                bot_sys::netprobe::tcp_latency(ip, 443, 1500)
            );
        }
        let mut rows: Vec<(String, String, bool)> = seeds
            .iter()
            .map(|s| (s.label.clone(), s.ip.clone(), s.use_icmp))
            .collect();
        // 额外探一个已知不可达的保留域，验证「无响应」这条路。
        rows.push(("不可达样本".into(), "no-such-host.invalid".into(), false));
        let mut table: Vec<Option<u32>> = vec![None; rows.len()];
        for (base, chunk) in rows.chunks(16).enumerate() {
            let mut handles = Vec::new();
            for (j, (_, ip, is_game)) in chunk.iter().enumerate() {
                let ip = ip.clone();
                let is_game = *is_game;
                handles.push((
                    base * 16 + j,
                    std::thread::spawn(move || {
                        bot_sys::netprobe::Probe::new(
                            "",
                            &ip,
                            bot_sys::netprobe::Method::for_kind(is_game),
                        )
                        .run(1500)
                        .0
                        .ms()
                    }),
                ));
            }
            for (idx, h) in handles {
                if idx < table.len() {
                    table[idx] = match h.join() {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("  线程 {idx} 崩了：{e:?}");
                            None
                        }
                    };
                }
            }
        }
        for ((name, ip, kind), lat) in rows.iter().zip(table.iter()) {
            let cell = match lat {
                Some(ms) => format!("{ms} ms"),
                None => "无响应".to_string(),
            };
            println!("  {name:<18} {ip:<18} {kind}  {cell}");
        }
        let reachable = table.iter().filter(|x| x.is_some()).count();
        println!("可达 {reachable}/{} 台", table.len());
        std::process::exit(0);
    }

    // `--notify-test <url>`：真发一条测试推送（给自动化验证用）。
    // 直接复用界面按钮那条路径，所以它验证的是生产代码，不是替身。
    if let Some(url) = std::env::args()
        .skip_while(|a| a != "--notify-test")
        .nth(1)
    {
        let target = bot_sys::notify::Target {
            url,
            instance: "CI".into(),
            ..Default::default()
        };
        let outcome = bot_sys::notify::send(
            &target,
            bot_sys::notify::NotifyKind::Test,
            "eFootballBot 测试消息",
            "如果你看到这条，说明推送通道已接通",
        );
        match outcome {
            Ok(bot_sys::notify::Sent::Ok(code)) => println!("[OK] HTTP {code}"),
            Ok(bot_sys::notify::Sent::Skipped(why)) => println!("[SKIP] {why}"),
            Err(e) => println!("[FAIL] {e}"),
        }
        std::process::exit(0);
    }
    // `--notify-feed-selftest`：不联网，跑一遍事件推送状态机，把它「会发什么」打出来。
    // 用来验证合并节流与每日配额真的按预期收敛——这两条逻辑出错的表现是
    // 「推送太多被平台封」或「一场都没推」，都很难在真机上复现。
    if std::env::args().any(|a| a == "--notify-feed-selftest") {
        use bot_sys::notify_feed::{Feed, Moment};
        let target = bot_sys::notify::Target {
            url: "https://example.com/hook".into(),
            instance: "selftest".into(),
            ..Default::default()
        };
        // 默认值全开（`Target::default()` 是全 false，会被 precheck 全拦掉）。
        let target = bot_sys::notify::Target {
            on_stop: true,
            on_error: true,
            on_match_done: true,
            on_max_level: true,
            on_warn_log: true,
            on_running_summary: true,
            ..target
        };
        let mut feed = Feed::new(target, 5, 50, 60);
        let t = |secs: u64| Moment::new(secs * 1000, 1);
        feed.session_start(t(0));
        println!("\n===== 事件推送状态机自测（合并 5 分钟 / 配额 50 / 摘要 60 分钟）=====");
        let mut n = 0;
        let emit = |out: Option<bot_sys::notify_feed::Outgoing>, n: &mut i32| {
            if let Some(o) = out {
                *n += 1;
                println!("[{:>2}] {:<8} {} | {}", n, o.kind.label(), o.title, o.body.replace('\n', " ⏎ "));
            }
        };
        emit(feed.match_done(t(10), "我的联赛", false, 1, 0), &mut n);
        emit(feed.match_done(t(40), "我的联赛", false, 2, 0), &mut n);
        emit(feed.match_done(t(80), "我的联赛", true, 3, 1), &mut n);
        println!("    —— 上面两场落在 5 分钟窗口内，被合并 ——");
        emit(feed.match_done(t(400), "我的联赛", false, 4, 0), &mut n);
        emit(feed.log_line(t(410), "某次重连", false), &mut n);
        emit(feed.log_line(t(412), "一次真错误", true), &mut n);
        for o in feed.flush_due(t(3700), Some("已完成 4 场 · 用时 900 秒")) {
            n += 1;
            println!("[{n:>2}] {:<8} {} | {}", o.kind.label(), o.title, o.body);
        }
        println!("\n今日已发 {} 条，配额 {} 条", feed.sent_today(), 50);
        println!("结论：{}", if n == 5 { "全部符合预期" } else { "数量与预期不符" });
        std::process::exit(if n == 5 { 0 } else { 1 });
    }
    // `--diag`：跑一次完整诊断打包（给自动化验证用，不开界面）。
    // 走的是界面按钮同一条 `bot_sys::diag::collect`，所以验证的是生产代码。
    if std::env::args().any(|a| a == "--diag") {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let data_dir = bot_core::config::AppConfig::beta_data_dir(&exe_dir);
        let log_dir = bot_sys::filelog::log_dir(&exe_dir);
        println!("exe_dir  = {}", exe_dir.display());
        println!("data_dir = {}", data_dir.display());
        println!("log_dir  = {}", log_dir.display());
        let t0 = std::time::Instant::now();
        let out = bot_sys::diag::collect(
            &exe_dir,
            &data_dir,
            &log_dir,
            APP_VERSION,
            "命令行 --diag 验证",
            |step| println!("  … {step}"),
        );
        match out {
            Ok(rep) => {
                println!("[OK] 用时 {:.1}s", t0.elapsed().as_secs_f32());
                println!("     路径 = {}", rep.path.display());
                println!("     打包 = {}", rep.zipped);
                for w in &rep.warnings {
                    println!("     [Warn] {w}");
                }
                if rep.zipped {
                    match std::fs::metadata(&rep.path) {
                        Ok(m) => println!("     体积 = {} KB", m.len() / 1024),
                        Err(e) => println!("     体积读取失败：{e}"),
                    }
                }
            }
            Err(e) => println!("[FAIL] {e}"),
        }
        std::process::exit(0);
    }
    if std::env::args().any(|a| a == "--selftest-all") {
        let (sc, tool, fails) = selftest::run_all();
        let mut w = std::io::stdout();
        use std::io::Write as _;
        let _ = writeln!(w, "\n===== 全模块自检（从清单派生）=====");
        let _ = writeln!(w, "  场景通过：{sc}");
        let _ = writeln!(w, "  工具正确拒绝：{tool}");
        if fails.is_empty() {
            let _ = writeln!(w, "\n结论：全部通过");
            std::process::exit(0);
        } else {
            let _ = writeln!(w, "\n失败项：");
            for f in &fails {
                let _ = writeln!(w, "  {f}");
            }
            std::process::exit(1);
        }
    }

    if std::env::args().any(|a| a == "--selftest") {
        let module = std::env::args()
            .skip_while(|a| a != "--module")
            .nth(1)
            .unwrap_or_else(|| bot_core::catalog::ids::INTL_LEAGUE.to_string());

        let report = selftest::run(&module);
        selftest::print_report(&report);
        std::process::exit(if report.all_passed() { 0 } else { 1 });
    }

    // ---- 单实例 ----
    //
    // 自提权已经挪到 `main` 最顶端（见那里的长注释）：放在这里时
    // `--deploy-proxy` 分支早已 `exit`，命令行投放仍以 asInvoker 跑。
    //
    // 放在所有无界面自检分支**之后**：`--selftest` / `--live` / `--padtest` 这些是
    // 诊断入口，不会占手柄也不会动游戏窗口，不该被正在跑的界面挡住。
    // 界面本体则必须唯一 —— 两份同时跑会互相覆盖 `pad-restore.txt`，
    // 先退出的那份只恢复自己记的手柄，另一份记的就永久留在禁用态。
    let updated = std::env::args().any(|a| a == bot_sys::applier::UPDATED_ARG);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let _instance = loop {
        match bot_sys::acquire(bot_sys::MUTEX_NAME) {
            Ok(lock) => break lock,
            Err(_) if updated && std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(_) => {
                // 已经有界面在跑：把它叫到前台，然后本进程安静退出。
                // 用户双击图标的本意是「我要用这个程序」，已经开着的那个就是他要的。
                bot_sys::activate_existing(&["挂机助手", "Pitch Console"]);
                std::process::exit(0);
            }
        }
    };


    // ---- 启动清理：上一版留下的孤儿 + 残留手柄接管状态 ----
    //
    // 作业对象只能守住「本次运行之后」spawn 的子进程；上一版被任务管理器结束时
    // 留下的 `vision-svc.exe` 还在后台抓帧（2026-12-01 现场实测：PitchConsole
    // 已经不在进程列表里，但 vision-svc 还活着、还在往帧环里写）。
    //
    // 单实例锁之后做，保证不会误杀另一份正在正常运行的界面所拥有的子进程。
    {
        let killed = bot_sys::orphan::kill_orphans_named("vision-svc.exe");
        for k in &killed {
            eprintln!("[cleanup] 收掉孤儿视觉服务 pid={}（父进程 {} 已退出）", k.pid, k.ppid);
        }
    }
    // panic / 强杀之后共享内存里 `PAD_FLAG_ACTIVE` 可能还挂着，这里复位一次，
    // 让「接管中」灯不会在软件已经起来的时候还亮着。
    let _ = bot_input::proxy::clear_takeover_default();
    // 后台静默清理旧版 C# 残留的登录计划任务与 `.vbs` 垫片（不阻塞首屏启动）。
    let _ = std::thread::Builder::new()
        .name("legacy-cleanup".into())
        .spawn(|| {
            let report = bot_sys::legacy::cleanup_legacy_artifacts();
            if !report.deleted_tasks.is_empty() {
                eprintln!(
                    "[cleanup] 已清理旧版 C# 残留计划任务：{}",
                    report.deleted_tasks.join(", ")
                );
            }
            if !report.deleted_files.is_empty() || report.removed_dir {
                eprintln!(
                    "[cleanup] 已清理旧版 C# 残留脚本：{}（空目录已删除={}）",
                    report.deleted_files.join(", "),
                    report.removed_dir
                );
            }
        });
    // 后台静默回收更新残留：`staging-*` 暂存目录、超期备份、已 ready 的精确备份。
    // 不阻塞首屏；作为更新子进程（EBOT_UPDATE_PARENT 已设置）时不动 ready 备份，
    // 因为父进程还在 watch，此时备份仍是 pending。temp_root 用程序更新实际使用的
    // `<exe>/data-beta/tmp/update`，不会去删通用临时目录里的无关目录。
    let update_parent = std::env::var("EBOT_UPDATE_PARENT").is_ok();
    let _ = std::thread::Builder::new()
        .name("update-cleanup".into())
        .spawn(move || {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let temp_root = exe.with_file_name("data-beta").join("tmp").join("update");
            let _ = bot_sys::applier::cleanup_stale(&temp_root, &exe);
            if !update_parent {
                let _ = bot_sys::applier::reclaim_ready_backup(&exe);
            }
        });

    let app = gpui::application().with_assets(gpui::assets::AllAssets);

    app.run(move |cx| {
        gpui::init(cx);

        cx.bind_keys([
            #[cfg(target_os = "macos")]
            gpui::KeyBinding::new("cmd-q", Quit, None),
            #[cfg(not(target_os = "macos"))]
            gpui::KeyBinding::new("alt-f4", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx: &mut App| cx.quit());

        let window_options = WindowOptions {
            // 窗口尺寸是**逻辑像素**，并锁定最小尺寸防止缩放过窄导致卡片/文案错版。
            window_bounds: Some(WindowBounds::centered(size(px(1260.), px(780.)), cx)),
            window_min_size: Some(size(px(1060.), px(660.))),
            ..TitleBar::window_options()
        };

        gpui::open_window(window_options, cx, |window, cx| {
            window.set_window_title(APP_TITLE);
            apply_taskbar_icon(window);
            let dark = !std::env::args().any(|a| a == "--light");
            ui::set_dark(dark);
            Theme::change(
                if dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                Some(window),
                cx,
            );
            let entity = cx.new(|cx| ConsoleApp::new(window, cx));
            let weak = entity.downgrade();
            cx.bind_keys([gpui::KeyBinding::new("ctrl-k", QuickSearch, None)]);
            cx.on_action(move |_: &QuickSearch, cx: &mut App| {
                let _ = weak.update(cx, |me, cx| me.open_search_bar(cx));
            });
            spawn_ticker(cx, entity.clone(), updated);
            entity
        })
        .expect("Failed to open console window");
    });
    drop(_instance);
    bot_sys::applier::finish_handoff();
}

/// 主动把当前 exe 内嵌的 1 号图标资源（`app.ico`）通过 `WM_SETICON` 应用到窗口大/小图标，
/// 避免 Windows 任务栏沿用旧版图标缓存。
#[cfg(windows)]
fn apply_taskbar_icon(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    const IMAGE_ICON: u32 = 1;
    const LR_DEFAULTSIZE: u32 = 0x0000_0040;
    const LR_SHARED: u32 = 0x0000_8000;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;

    extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
        fn LoadImageW(
            hinst: isize,
            name: *const u16,
            r#type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> isize;
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get();
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let big = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, 48, 48, LR_SHARED);
        let small = LoadImageW(
            hinst,
            1usize as *const u16,
            IMAGE_ICON,
            16,
            16,
            LR_DEFAULTSIZE | LR_SHARED,
        );
        if big != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, big);
        }
        if small != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small);
        }
    }
}

#[cfg(not(windows))]
fn apply_taskbar_icon(_window: &Window) {}

#[cfg(test)]
mod plan_tests {
    use super::plan_io;

    #[test]
    fn no_window_means_dry_run_with_warnings() {
        let p = plan_io(None);
        assert!(!p.real, "没窗口时必须 real=false");
        assert_eq!(p.hwnd, 0);
        assert_eq!(p.warnings.len(), 3, "必须给三条告警");
        assert!(p.warnings[0].contains("演练模式"));
        assert!(p.warnings[1].contains("不会发送"));
    }

    #[test]
    fn zero_hwnd_is_treated_as_missing() {
        let p = plan_io(Some(0));
        assert!(!p.real, "hwnd=0 等同没有窗口");
        assert_eq!(p.warnings.len(), 3);
    }

    #[test]
    fn real_window_enables_real_io() {
        let p = plan_io(Some(123456));
        assert!(p.real, "有窗口应走真实 IO");
        assert_eq!(p.hwnd, 123456);
        assert!(p.warnings.is_empty(), "正常情况不该有告警");
    }
}

#[cfg(test)]
mod shell_tests {
    use crate::nav::{NavMode, TopSection};

    #[test]
    fn error_help_covers_both_screenshot_settings_without_asking_to_reenable() {
        for flags in [(false, false), (false, true), (true, false), (true, true)] {
            let text = super::screenshot_advice(flags);
            assert!(text.contains("训练数据采集（存帧）") && text.contains("可疑帧收集（排障）"));
            assert_eq!(text.contains("均已开启"), flags.0 && flags.1);
            assert_eq!(text.contains("请再开启"), flags.0 != flags.1);
            assert!(text.contains("下次挂机") && text.contains("截图和反馈包"));
        }
    }

    #[test]
    fn settings_like_pages_share_one_panel() {
        // 正式版：Settings 与 DevTools 复用同一个面板，只换页签
        assert_eq!(NavMode::Settings.section(), NavMode::DevTools.section());
    }

    #[test]
    fn only_three_top_sections() {
        assert_eq!(TopSection::ALL.len(), 3);
    }

    #[test]
    fn every_mode_has_a_distinct_subtab_slot() {
        let mut seen = Vec::new();
        for m in NavMode::ALL {
            assert!(!seen.contains(&m.index()), "{m:?} 的页签槽位重复");
            seen.push(m.index());
        }
        assert_eq!(seen.len(), 10);
    }
}
