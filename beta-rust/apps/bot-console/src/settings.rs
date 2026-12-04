//! 设置页：每个控件都绑定 `AppConfig` 的一个真实字段。
//!
//! 规则：**不编造设置项**。字段名在 `field` 标签里标出，可对照 AppConfig.cs 逐条核对。
//! 分区沿用正式版：全局设置在这里；模块专属设置长在模块自己的页面（待挂机页接入）。

use bot_core::config::{
    AppConfig, CONDITION_LEVELS, DIFFICULTIES, EVENT_LEVELS, EXP_BOOST_LEVELS, CaptureMode,
    OcrEngineKind, PadBackendKind,
};
use gpui_ce_kit as gpui;
use gpui::base::{StyledExt as _, h_flex, v_flex};
use gpui::component::{IndexPath, Size};
use gpui::component::checkbox::Checkbox;
use gpui::component::select::{Select, SelectEvent, SelectState};
use gpui::component::{ActiveTheme, Sizable};
use gpui::{
    App, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    AnyElement, SharedString, Styled, Subscription, Window, div, px,
};

/// 一个下拉框的句柄：实体 + 已订阅事件，生命周期跟随 SettingsPage。
struct EnumSelect {
    state: Entity<SelectState<Vec<SharedString>>>,
    _sub: Subscription,
}

pub struct SettingsPage {
    pub cfg: AppConfig,
    /// 配置被改动时置 true，由壳决定何时落盘。
    pub dirty: bool,
    pad_backend: EnumSelect,
    capture_mode: EnumSelect,
    ocr_engine: EnumSelect,
    myleague_difficulty: EnumSelect,
    cnleague_difficulty: EnumSelect,
    exp_level: EnumSelect,
    cond_level: EnumSelect,
    weekly_level: EnumSelect,
    cnweekly_difficulty: EnumSelect,
}

fn make_select(
    window: &mut Window,
    cx: &mut Context<SettingsPage>,
    items: Vec<SharedString>,
    current: &str,
    apply: fn(&mut AppConfig, String),
) -> EnumSelect {
    let selected = items
        .iter()
        .position(|s| s.as_ref() == current)
        .map(IndexPath::new);
    let state = cx.new(|cx| SelectState::new(items, selected, window, cx));
    let sub = cx.subscribe(&state, move |this, _, ev: &SelectEvent<Vec<SharedString>>, cx| {
        if let SelectEvent::Confirm(Some(v)) = ev {
            (apply)(&mut this.cfg, v.to_string());
            this.dirty = true;
            cx.notify();
        }
    });
    EnumSelect { state, _sub: sub }
}

impl SettingsPage {
    pub fn new(cfg: AppConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pad_backend = make_select(
            window,
            cx,
            PadBackendKind::ALL.iter().map(|(l, _, _)| (*l).into()).collect(),
            PadBackendKind::ALL
                .iter()
                .find(|(_, k, _)| *k == cfg.Pad.Backend)
                .map(|(l, _, _)| *l)
                .unwrap_or(PadBackendKind::ALL[0].0),
            |c, v| {
                c.Pad.Backend = PadBackendKind::ALL
                    .iter()
                    .find(|(l, _, _)| *l == v)
                    .map(|(_, k, _)| *k)
                    .unwrap_or_default();
            },
        );
        let capture_mode = make_select(
            window,
            cx,
            CaptureMode::ALL.iter().map(|(l, _, _)| (*l).into()).collect(),
            CaptureMode::ALL
                .iter()
                .find(|(_, k, _)| *k == cfg.CaptureMode)
                .map(|(l, _, _)| *l)
                .unwrap_or(CaptureMode::ALL[0].0),
            |c, v| {
                c.CaptureMode = CaptureMode::ALL
                    .iter()
                    .find(|(l, _, _)| *l == v)
                    .map(|(_, k, _)| *k)
                    .unwrap_or_default();
            },
        );
        let ocr_engine = make_select(
            window,
            cx,
            vec!["SIMD Paddle（本地）".into(), "Unlimited-OCR（HTTP）".into()],
            match cfg.OcrEngine {
                OcrEngineKind::UnlimitedOcr => "Unlimited-OCR（HTTP）",
                OcrEngineKind::SimdPaddle => "SIMD Paddle（本地）",
            },
            |c, v| {
                c.OcrEngine = if v.starts_with("Unlimited") {
                    OcrEngineKind::UnlimitedOcr
                } else {
                    OcrEngineKind::SimdPaddle
                };
            },
        );
        let strs = |a: &[&str]| a.iter().map(|s| (*s).into()).collect::<Vec<SharedString>>();
        let myleague_difficulty = make_select(
            window,
            cx,
            strs(&DIFFICULTIES),
            &cfg.MyLeague.Difficulty,
            |c, v| c.MyLeague.Difficulty = v,
        );
        let cnleague_difficulty = make_select(
            window,
            cx,
            strs(&DIFFICULTIES),
            &cfg.CnMyLeague.Difficulty,
            |c, v| c.CnMyLeague.Difficulty = v,
        );
        let exp_level = make_select(
            window,
            cx,
            strs(&EXP_BOOST_LEVELS),
            &cfg.MyLeague.ExpBoostLevel,
            |c, v| c.MyLeague.ExpBoostLevel = v,
        );
        let cond_level = make_select(
            window,
            cx,
            strs(&CONDITION_LEVELS),
            &cfg.MyLeague.ConditionLevel,
            |c, v| c.MyLeague.ConditionLevel = v,
        );
        let weekly_level = make_select(
            window,
            cx,
            strs(&EVENT_LEVELS),
            &cfg.Weekly.EventLevel,
            |c, v| c.Weekly.EventLevel = v,
        );
        let cnweekly_difficulty = make_select(
            window,
            cx,
            strs(&DIFFICULTIES),
            &cfg.CnWeekly.Difficulty,
            |c, v| c.CnWeekly.Difficulty = v,
        );

        Self {
            cfg,
            dirty: false,
            pad_backend,
            capture_mode,
            ocr_engine,
            myleague_difficulty,
            cnleague_difficulty,
            exp_level,
            cond_level,
            weekly_level,
            cnweekly_difficulty,
        }
    }
}

// ---------------------------------------------------------------------------
// 小部件：一行「标签 · 字段名」+ 控件
// ---------------------------------------------------------------------------

fn section(title: &str, cx: &App) -> AnyElement {
    div()
        .mt_4()
        .pb_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.to_string())
        .into_any_element()
}

fn row(label: &str, field: &str, cx: &App, control: impl IntoElement) -> AnyElement {
    h_flex()
        .py_1p5()
        .gap_3()
        .items_center()
        .child(
            div()
                .w(px(300.))
                .v_flex()
                .child(label.to_string())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(field.to_string()),
                ),
        )
        .child(div().flex_1().child(control))
        .into_any_element()
}

fn check_row(
    id: &'static str,
    label: &str,
    field: &str,
    checked: bool,
    cx: &Context<SettingsPage>,
) -> AnyElement {
    row(
        label,
        field,
        cx,
        Checkbox::new(id).checked(checked).on_click(cx.listener(
            move |this, checked: &bool, _, cx| {
                apply_bool(&mut this.cfg, id, *checked);
                this.dirty = true;
                cx.notify();
            },
        )),
    )
}

fn apply_bool(cfg: &mut AppConfig, id: &str, v: bool) {
    match id {
        "chk-human-pacing" => cfg.Timing.HumanPacingEnabled = v,
        "chk-hide-pad" => cfg.HidHide.HidePhysicalGamepad = v,
        "chk-parking" => cfg.BackgroundParking.Enabled = v,
        "chk-yolo" => cfg.Yolo.Enabled = v,
        "chk-file-log" => cfg.FileLogEnabled = v,
        "chk-runtime-log" => cfg.ShowRuntimeLog = v,
        "chk-auto-launch" => cfg.AutoLaunchGame = v,
        "chk-auto-close" => cfg.AutoCloseWhenDone = v,
        "chk-dry-run" => cfg.DryRun = v,
        "chk-auto-advance" => cfg.PostMatchActivity.AutoAdvanceWeeklyTasks = v,
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

impl SettingsPage {
    fn render_general(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex().child(section("运行环境（每次挂机现读）", cx)).children([
            row(
                "手柄后端",
                "Pad.Backend",
                cx,
                Select::new(&self.pad_backend.state).with_size(Size::Small),
            ),
            check_row(
                "chk-hide-pad",
                "挂机期间禁用真实手柄（释放 XInput 玩家 1）",
                "HidHide.HidePhysicalGamepad",
                self.cfg.HidHide.HidePhysicalGamepad,
                cx,
            ),
            check_row(
                "chk-human-pacing",
                "拟人节奏（对数正态随机化按键时长）",
                "Timing.HumanPacingEnabled",
                self.cfg.Timing.HumanPacingEnabled,
                cx,
            ),
            check_row(
                "chk-parking",
                "后台停靠（把游戏窗口移出屏幕）",
                "BackgroundParking.Enabled",
                self.cfg.BackgroundParking.Enabled,
                cx,
            ),
            row(
                "单页超时",
                "Timing.PageTimeoutS",
                cx,
                format!("{} s（出厂推荐值，只读）", self.cfg.Timing.PageTimeoutS),
            ),
            row(
                "单场超时",
                "Timing.MatchTimeoutMin",
                cx,
                format!(
                    "{} min（只作废本场、不停会话）",
                    self.cfg.Timing.MatchTimeoutMin
                ),
            ),
        ])
    }

    fn render_vision(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .child(section("画面与识别", cx))
            .children([
                row(
                    "捕获模式",
                    "CaptureMode",
                    cx,
                    Select::new(&self.capture_mode.state).with_size(Size::Small),
                ),
                row(
                    "OCR 引擎",
                    "OcrEngine",
                    cx,
                    Select::new(&self.ocr_engine.state).with_size(Size::Small),
                ),
                check_row(
                    "chk-yolo",
                    "YOLO 目标检测",
                    "Yolo.Enabled",
                    self.cfg.Yolo.Enabled,
                    cx,
                ),
                row(
                    "YOLO 分数阈值",
                    "Yolo.ScoreThreshold",
                    cx,
                    format!("{}", self.cfg.Yolo.ScoreThreshold),
                ),
                row(
                    "YOLO NMS IoU",
                    "Yolo.NmsIou",
                    cx,
                    format!("{}", self.cfg.Yolo.NmsIou),
                ),
                row(
                    "预览刷新间隔",
                    "PreviewIntervalMs",
                    cx,
                    format!("{} ms", self.cfg.PreviewIntervalMs),
                ),
            ])
    }

    fn render_modules(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .child(section("我的联赛（国际服 / 国服共用字段表）", cx))
            .children([
                row(
                    "比赛难度",
                    "MyLeague.Difficulty",
                    cx,
                    Select::new(&self.myleague_difficulty.state).with_size(Size::Small),
                ),
                row(
                    "经验值加成档位",
                    "MyLeague.ExpBoostLevel",
                    cx,
                    Select::new(&self.exp_level.state).with_size(Size::Small),
                ),
                row(
                    "状态加成档位",
                    "MyLeague.ConditionLevel",
                    cx,
                    Select::new(&self.cond_level.state).with_size(Size::Small),
                ),
                row(
                    "完成场次停止（0 = 无限）",
                    "MyLeague.StopAfterMatches",
                    cx,
                    format!("{}", self.cfg.MyLeague.StopAfterMatches),
                ),
                row(
                    "关键场停止（0 = 无限）",
                    "MyLeague.StopAfterKeyMatches",
                    cx,
                    format!("{}", self.cfg.MyLeague.StopAfterKeyMatches),
                ),
                check_row(
                    "chk-auto-advance",
                    "赛后活动地图自动推进周任务",
                    "PostMatchActivity.AutoAdvanceWeeklyTasks",
                    self.cfg.PostMatchActivity.AutoAdvanceWeeklyTasks,
                    cx,
                ),
            ])
            .child(section("周活动", cx))
            .children([
                row(
                    "赛事等级（国际服）",
                    "Weekly.EventLevel",
                    cx,
                    Select::new(&self.weekly_level.state).with_size(Size::Small),
                ),
                row(
                    "比赛难度（国服）",
                    "CnWeekly.Difficulty",
                    cx,
                    Select::new(&self.cnweekly_difficulty.state).with_size(Size::Small),
                ),
                row(
                    "完成后接力（国际服）",
                    "Weekly.AfterCompleteModule",
                    cx,
                    if self.cfg.Weekly.AfterCompleteModule.is_empty() {
                        "停止挂机".to_string()
                    } else {
                        self.cfg.Weekly.AfterCompleteModule.clone()
                    },
                ),
                row(
                    "完成后接力（国服）",
                    "CnWeekly.AfterCompleteModule",
                    cx,
                    if self.cfg.CnWeekly.AfterCompleteModule.is_empty() {
                        "停止挂机".to_string()
                    } else {
                        self.cfg.CnWeekly.AfterCompleteModule.clone()
                    },
                ),
            ])
    }

    fn render_logs(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .child(section("日志与启动", cx))
            .children([
                check_row(
                    "chk-file-log",
                    "文件日志",
                    "FileLogEnabled",
                    self.cfg.FileLogEnabled,
                    cx,
                ),
                check_row(
                    "chk-runtime-log",
                    "界面运行日志",
                    "ShowRuntimeLog",
                    self.cfg.ShowRuntimeLog,
                    cx,
                ),
                row(
                    "日志保留天数",
                    "LogRetentionDays",
                    cx,
                    format!("{}", self.cfg.LogRetentionDays),
                ),
                row(
                    "日志文件上限",
                    "MaxLogFiles",
                    cx,
                    format!("{}", self.cfg.MaxLogFiles),
                ),
                check_row(
                    "chk-auto-launch",
                    "启动时自动拉起游戏",
                    "AutoLaunchGame",
                    self.cfg.AutoLaunchGame,
                    cx,
                ),
                check_row(
                    "chk-auto-close",
                    "完成后自动关闭",
                    "AutoCloseWhenDone",
                    self.cfg.AutoCloseWhenDone,
                    cx,
                ),
                check_row(
                    "chk-dry-run",
                    "DryRun（不发手柄指令，只记录决策）",
                    "DryRun",
                    self.cfg.DryRun,
                    cx,
                ),
            ])
    }

    pub fn render(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .p_5()
            .gap_1()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .child("设置"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("每个控件旁标注的是 AppConfig 字段名；改动即时写入内存，离开页面或停止挂机时落盘。"),
            )
            .child(self.render_general(cx))
            .child(self.render_vision(cx))
            .child(self.render_modules(cx))
            .child(self.render_logs(cx))
            .child(div().h_8())
    }
}

impl Render for SettingsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        SettingsPage::render(self, cx)
    }
}

/// 供挂机页调用：用设置页现有的字段表渲染「本模块设置」。
///
/// 这里不读 `module_id` 字段，而是让调用方直接把当前模块传进来——
/// 避免挂机页切模块时还要绕一圈写回实体。
pub fn render_module_block(
    page: &SettingsPage,
    cx: &App,
    module_id: &str,
    module_name: &str,
) -> AnyElement {
    let title = format!("{module_name} · 本模块设置");
    v_flex()
        .child(section(&title, cx))
        .children(match module_id {
            "intl" | "cnmyleague" => {
                let is_cn = module_id == "cnmyleague";
                let league = if is_cn {
                    &page.cfg.CnMyLeague
                } else {
                    &page.cfg.MyLeague
                };
                vec![
                    row(
                        "比赛难度",
                        if is_cn {
                            "CnMyLeague.Difficulty"
                        } else {
                            "MyLeague.Difficulty"
                        },
                        cx,
                        if is_cn {
                            Select::new(&page.cnleague_difficulty.state).with_size(Size::Small)
                        } else {
                            Select::new(&page.myleague_difficulty.state).with_size(Size::Small)
                        },
                    ),
                    row(
                        "完成场次停止（0 = 无限）",
                        "StopAfterMatches",
                        cx,
                        league.StopAfterMatches.to_string(),
                    ),
                    row(
                        "关键场停止（0 = 无限）",
                        "StopAfterKeyMatches",
                        cx,
                        league.StopAfterKeyMatches.to_string(),
                    ),
                    row(
                        "满级换人间隔场次",
                        "AutoSwapEveryMatches",
                        cx,
                        league.AutoSwapEveryMatches.to_string(),
                    ),
                ]
            }
            "intlweekly" => vec![
                row(
                    "赛事等级",
                    "Weekly.EventLevel",
                    cx,
                    Select::new(&page.weekly_level.state).with_size(Size::Small),
                ),
                row(
                    "完成场次停止（0 = 无限）",
                    "Weekly.StopAfterMatches",
                    cx,
                    page.cfg.Weekly.StopAfterMatches.to_string(),
                ),
            ],
            "cnweekly" => vec![
                row(
                    "比赛难度",
                    "CnWeekly.Difficulty",
                    cx,
                    Select::new(&page.cnweekly_difficulty.state).with_size(Size::Small),
                ),
                row(
                    "完成场次停止（0 = 无限）",
                    "CnWeekly.StopAfterMatches",
                    cx,
                    page.cfg.CnWeekly.StopAfterMatches.to_string(),
                ),
            ],
            "intlladder" => vec![
                row(
                    "达到组别停止（0 = 不启用）",
                    "AiLadder.StopAtDivision",
                    cx,
                    page.cfg.AiLadder.StopAtDivision.to_string(),
                ),
                row(
                    "完成场次停止（0 = 无限）",
                    "AiLadder.StopAfterMatches",
                    cx,
                    page.cfg.AiLadder.StopAfterMatches.to_string(),
                ),
            ],
            "intlstudbuy" | "intlstudtrain" => vec![
                row(
                    "买入门将数量",
                    "StudTraining.BuyGoalkeeperCount",
                    cx,
                    page.cfg.StudTraining.BuyGoalkeeperCount.to_string(),
                ),
                row(
                    "买入非门将数量",
                    "StudTraining.BuyOutfieldCount",
                    cx,
                    page.cfg.StudTraining.BuyOutfieldCount.to_string(),
                ),
                row(
                    "技能卡个数",
                    "StudTraining.SkillCardCount",
                    cx,
                    page.cfg.StudTraining.SkillCardCount.to_string(),
                ),
            ],
            "cndaily" => vec![row(
                "挂机节奏（场次为 0 自动停，无其它可调项）",
                "Timing.IdleTapMinMs ~ IdleTapMaxMs",
                cx,
                format!(
                    "{} ~ {} ms",
                    page.cfg.Timing.IdleTapMinMs, page.cfg.Timing.IdleTapMaxMs
                ),
            )],
            _ => vec![row(
                "本模块无专属设置",
                "—",
                cx,
                "工具模块不占手柄、不建捕获会话。".to_string(),
            )],
        })
        .into_any_element()
}
