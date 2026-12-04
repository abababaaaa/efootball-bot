//! 中栏各页面 —— 逐页对着正式版截图还原。
//!
//! 每个页面都返回 `AnyElement`，由 `main.rs::render` 按 `NavMode` 分发。
//! 版式常量与颜色全部来自 [`crate::ui`]（截图逐像素量出来的）。

use gpui_ce_kit as gpui;
use gpui::base::{h_flex, v_flex};
use gpui::component::{Icon, Sizable};
use gpui::component::scroll::{Scrollbar, ScrollbarMode};
use gpui::assets::IconName;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, div, px, rgb,
};

use crate::nav::{self, NavMode};
use crate::ui;
use crate::ConsoleApp;
use bot_core::config::AppConfig;

// MARK: 页面级下拉候选
//
// 这些都是「界面上必须能选、但没有对应配置字段」的项（正式版里也是纯前端状态），
// 选中结果存在 `ConsoleApp::picks` 里。放在模块级是因为 `ui::select` 要
// `&'static [&'static str]`。

/// GitHub 镜像前缀的**唯一来源**是 `bot_sys::update::MIRROR_PREFIXES`。
///
/// 这里曾经自己写了一份，顺序还和那边不一样（gh-proxy / ghproxy 互换了）——
/// 结果是「界面上选的默认镜像」和「更新下载实际先用哪个」不是同一个，
/// 出问题根本对不上账。现在只留一处定义。
const GH_MIRRORS: &[&str] = &bot_sys::update::MIRROR_PREFIXES;
/// 训练数据采集的存帧间隔档位（秒）。与 `FrameDumpConfig.IntervalMs` 一一对应。
const DUMP_INTERVAL_LABELS: [&str; 4] = ["5 秒", "10 秒", "30 秒", "60 秒"];
const DUMP_INTERVAL_SECS: [i32; 4] = [5, 10, 30, 60];
/// 可疑帧收集的同类节流档位（秒）。对应 `LearningConfig.ThrottleSeconds`。
const THROTTLE_LABELS: [&str; 3] = ["30 秒", "60 秒", "300 秒"];
const THROTTLE_SECS: [i32; 3] = [30, 60, 300];

/// 配置里存的秒数不一定正好落在档位上（手改过 config.json 就会），
/// 所以取「最接近的档」并回退到默认档，而不是直接下标算。
fn nearest_ix(values: &[i32], secs: i32, fallback: usize) -> usize {
    let mut best = fallback.min(values.len().saturating_sub(1));
    let mut best_gap = i32::MAX;
    for (i, v) in values.iter().enumerate() {
        let gap = (*v - secs).abs();
        if gap < best_gap {
            best_gap = gap;
            best = i;
        }
    }
    best
}

fn dup_ix(secs: i32) -> usize {
    nearest_ix(&DUMP_INTERVAL_SECS, secs, 1)
}

fn throttle_ix(secs: i32) -> usize {
    nearest_ix(&THROTTLE_SECS, secs, 1)
}
const LOG_FILTERS: &[&str] = &["全部", "Info", "Warn", "Error"];

/// 日志历史页的固定行高（逻辑像素）。与右栏 `LOG_ROW_H` 同理：
/// `uniform_list` 要等高才敢只渲染可见行，行高浮动会算错滚动范围。
const LOG_PAGE_ROW_H: f32 = 18.;

// MARK: 首页

/// 首页：hero + 双列模块卡 + 页脚。官方 `shot-home.png`。
pub fn home(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let mut left = v_flex().flex_1().min_w(px(0.)).gap(px(0.));
    for card in INTL_CARDS {
        left = left.child(module_card(app, cx, card));
    }
    let mut right = v_flex().flex_1().min_w(px(0.)).gap(px(0.));
    for card in CN_CARDS {
        right = right.child(module_card(app, cx, card));
    }
    // 「工具」是第三组标题，官方在国服 3 张卡之后（tile y 545→629 之间多出 37.6 逻辑）
    right = right
        .child(div().h(px(18.)).flex_shrink_0())
        .child(column_title("工具"));
    for card in TOOL_CARDS {
        right = right.child(module_card(app, cx, card));
    }

    v_flex()
        .w_full()
        // 首页比其它页多缩进 63（官方内容起点 x=278.4 逻辑，左栏到 195.2）
        .px(px(ui::HOME_EXTRA_PAD))
        // hero
        .child(
            v_flex()
                .w_full()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(7.))
                        .items_center()
                        .child(div().size(px(7.)).rounded(px(3.5)).bg(ui::c(ui::BLUE_ICON)))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(ui::c(ui::TEXT))
                                .child("eFootball 挂机助手"),
                        ),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child("把比赛跑完，剩下的交给它"),
                )
                .child(
                    div()
                        .mt(px(4.))
                        .max_w(px(600.))
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("手柄模拟 + 后台挂机：我的联赛、周活动、AI 天梯、种马培训自动跑完，游戏窗口不用置顶。"),
                )
                .child(
                    h_flex()
                        .mt(px(22.))
                        .gap(px(12.))
                        .child(ui::clickable(
                            ui::btn_hero_primary("开始挂机"),
                            "home-start",
                            cx,
                            |me, cx| {
                                me.goto(NavMode::Game, cx);
                                me.start(cx);
                            },
                        ))
                        .child(ui::clickable(
                            ui::btn_hero_outline("加群与反馈"),
                            "home-feedback",
                            cx,
                            |me, cx| me.goto(NavMode::Feedback, cx),
                        )),
                ),
        )
        // 双列模块卡
        .child(
            h_flex()
                .w_full()
                .mt(px(32.2))
                .gap(px(ui::HOME_COL_GAP))
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(0.))
                        .child(column_title("国际服"))
                        .child(left),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(0.))
                        .child(column_title("国服"))
                        .child(right),
                ),
        )
        // 页脚
        .child(
            v_flex()
                .w_full()
                .mt(px(30.4))
                .pt(px(8.))
                .border_t_1()
                .border_color(ui::c(ui::BORDER_LINE))
                .child(
                    h_flex()
                        .items_start()
                        .child(
                            v_flex()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(ui::c(ui::TEXT))
                                        .child("QQ 群 1128646247"),
                                )
                                .child(
                                    div()
                                        .max_w(px(760.))
                                        .text_size(px(11.))
                                        .line_height(px(17.))
                                        .text_color(ui::c(ui::TEXT_DIM))
                                        .child("反馈走「工具 → 反馈 → 诊断报告」一键打包；挂机中出问题点「发现问题手动停止」，会自动截取游戏画面一起打包。"),
                                ),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .child("v7.5.4"),
                        ),
                ),
        )
        .into_any_element()
}

/// 首页列标题（`国际服` / `国服`）。
fn column_title(text: &'static str) -> impl IntoElement {
    div()
        .pb(px(3.))
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ui::c(ui::TEXT_STRONG))
        .child(text)
}

/// 一张首页模块卡。
struct ModuleCard {
    label: &'static str,
    desc: &'static str,
    icon: IconName,
    /// 点了跳到哪个页面。
    goto: NavMode,
    /// 点它同时选中这个模块（`None` = 不是挂机模块，如「网络监测」）。
    module_id: Option<&'static str>,
}

const INTL_CARDS: &[ModuleCard] = &[
    ModuleCard {
        label: "我的联赛",
        desc: "核对难度 → 开赛 → 满级自动换人",
        icon: IconName::Trophy,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::INTL_LEAGUE),
    },
    ModuleCard {
        label: "周活动",
        desc: "按活动地图推进，刷满自动换活动",
        icon: IconName::Calendar,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::INTL_WEEKLY),
    },
    ModuleCard {
        label: "AI 天梯联赛",
        desc: "组别循环冲级，可设达到组别停止",
        icon: IconName::Swords,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::INTL_LADDER),
    },
    ModuleCard {
        label: "种马培训",
        desc: "批量买入 0GP 种马或筛人练技巧",
        icon: IconName::Users,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::INTL_STUD_TRAIN),
    },
];

const CN_CARDS: &[ModuleCard] = &[
    ModuleCard {
        label: "天梯巅峰赛",
        desc: "教练模式单场循环，场次用尽自动停",
        icon: IconName::Medal,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::CN_DAILY),
    },
    ModuleCard {
        label: "国服周活动",
        desc: "比赛活动冠军赛，自动报名配队打满整期",
        icon: IconName::Calendar,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::CN_WEEKLY),
    },
    ModuleCard {
        label: "国服我的联赛",
        desc: "自动核对难度、购加成道具并打完联赛",
        icon: IconName::Trophy,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::CN_MY_LEAGUE),
    },
];

const TOOL_CARDS: &[ModuleCard] = &[
    ModuleCard {
        label: "网络监测",
        desc: "服务器测速 + 游戏内连接监控",
        icon: IconName::Globe,
        goto: NavMode::Network,
        module_id: None,
    },
    ModuleCard {
        label: "常规设置",
        desc: "防检测、全局热键、捕获识别与通知",
        icon: IconName::SlidersHorizontal,
        goto: NavMode::Settings,
        module_id: None,
    },
];

fn module_card(
    app: &ConsoleApp,
    cx: &Context<ConsoleApp>,
    card: &'static ModuleCard,
) -> AnyElement {
    let weak = cx.weak_entity();
    let active = card
        .module_id
        .map(|id| app.selected_module.as_ref() == id)
        .unwrap_or(false);

    div()
        .id(SharedString::from(format!("card-{}", card.label)))
        .w_full()
        .h(px(60.8))
        .px(px(12.8))
        .rounded(px(6.))
        .flex()
        .items_center()
        .gap(px(14.))
        .cursor_pointer()
        .when(!active, |d| d.hover(|s| s.bg(ui::c(0x232323))))
        .when(active, |d| d.bg(ui::c(0x262626)))
        .child(ui::icon_tile(card.icon))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .gap(px(0.5))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child(card.label),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child(card.desc),
                ),
        )
        .child(
            Icon::new(IconName::ChevronRight)
                .with_size(px(14.))
                .text_color(ui::c(ui::TEXT_DIM)),
        )
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| {
                if let Some(id) = card.module_id {
                    me.select_module(id);
                }
                me.goto(card.goto, cx);
            });
        })
        .into_any_element()
}

// MARK: 赛前快捷设置（工具页，不是挂机场景）

/// 赛前快捷设置页 —— 照抄正式版 `MainWindow.xaml:722-778`。
///
/// 正式版这一页**只有**三件事：快速打开游戏 / 打开设置工具 / 打开游戏目录，
/// 加一个「定位路径」框和两条说明。之前这里复用了通用 `module_settings`，
/// 渲染出一堆难度、场次、手柄后端，用户实机反馈「双服的赛前设置也是错的」
/// （2026-12-01）。工具页与挂机场景是两种东西，不能共用模板。
pub fn prematch(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let region = app.region();
    let intl = region != bot_core::ServerRegion::Cn;
    let label = if intl { "国际服" } else { "国服" };

    // 定位路径：配置里记住的 Settings.exe 路径，没有就给正式版那句原文。
    let saved = {
        let cfg = app.cfg(cx);
        if intl {
            cfg.GamePaths.IntlSettingsTool.clone()
        } else {
            cfg.GamePaths.CnSettingsTool.clone()
        }
    };
    let shown = if saved.trim().is_empty() {
        "尚未定位（点击上方按钮后显示结果）".to_string()
    } else {
        saved
    };

    let launch_tip = if intl {
        "启动国际服游戏本体：优先经 Steam 拉起（Steam 未启动会自动带起），游戏已在运行时不重复启动"
    } else {
        "启动国服游戏本体：直接拉起 eFootballOnline.exe，游戏已在运行时不重复启动"
    };

    ui::card()
        .gap(px(0.))
        .child(
            div()
                // PageTitle 样式：FontSize 22 / SemiBold（Surfaces.xaml:45-50）
                .text_size(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ui::c(ui::TEXT_STRONG))
                .child("赛前快捷设置"),
        )
        .child(
            // PageSub 样式：FontSize 12 / Margin 0,5,0,0 / LineHeight 18
            div()
                .mt(px(5.))
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(ui::c(ui::TEXT_MUTED))
                .child("开赛前先把画质、分辨率与键位调好"),
        )
        // 三按钮一行（官方 WrapPanel Margin 0,16,0,0；各 Height=34）
        .child(
            h_flex()
                .mt(px(16.))
                .gap(px(10.))
                .flex_nowrap()
                .items_center()
                .child(ui::clickable(
                    ui::btn_primary("快速打开游戏"),
                    "prematch-launch",
                    cx,
                    |me, cx| me.prematch_launch_game(cx),
                ))
                .child(ui::clickable(
                    ui::btn_outline("打开设置工具"),
                    "prematch-settings",
                    cx,
                    |me, cx| me.prematch_open_settings(cx),
                ))
                .child(ui::clickable(
                    ui::btn_outline("打开游戏目录"),
                    "prematch-dir",
                    cx,
                    |me, cx| me.prematch_open_game_dir(cx),
                )),
        )
        // 定位路径框（官方 Inset：InsetBg 底 + CardBorder 1px + 圆角 10 + Padding 12,10）
        .child(
            v_flex()
                .mt(px(8.))
                .w_full()
                .gap(px(4.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .bg(ui::c(ui::BG_CODE))
                .border_1()
                .border_color(ui::c(ui::BORDER_CARD))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("定位路径"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(ui::c(ui::TEXT))
                        .child(shown),
                ),
        )
        // 两条说明（官方 Grid Margin 0,14,0,0）
        .child(
            div()
                .mt(px(14.))
                .child(ui::bullet("一键启动游戏本体，或直接打开游戏自带的设置工具")),
        )
        .child(
            div()
                .mt(px(4.))
                .child(ui::bullet("支持自动定位安装目录；若未找到请先启动一次游戏再试")),
        )
        .child(
            div()
                .mt(px(10.))
                .child(ui::note(format!(
                    "{} · {launch_tip}",
                    label
                )))
                .max_w(px(560.)),
        )
        .into_any_element()
}

// MARK: 挂机页

/// 「暂停 / 继续」按钮：只有已经开始（启动中 / 运行中 / 已暂停）才有意义。
///
/// 之前它在待机态也是正常亮度、点下去只会在日志里留一行「状态切换失败：
/// 只有运行中才能暂停」——用户实机反馈「还没开始就能点暂停」（2026-12-02）。
/// 现在待机态给禁用样式（灰字描边），并且**不挂 `ui::clickable`**：
/// 那一层会插 hitbox，不挂就是真的点不动，而不只是看起来灰。
fn pause_button(state: bot_core::RunState, cx: &Context<ConsoleApp>) -> AnyElement {
    if !state.can_stop() {
        return div()
            .flex_shrink_0()
            .child(ui::btn_outline_dim("暂停（F10）"))
            .into_any_element();
    }
    let label = if state == bot_core::RunState::Paused {
        "继续（F10）"
    } else {
        "暂停（F10）"
    };
    ui::clickable(ui::btn_outline(label), "game-pause", cx, |me, cx| {
        me.pause_or_resume(cx)
    })
}

/// 「发现问题手动停止」按钮：同样是开始之后才有意义的动作。
///
/// 待机态点它只会得到 `RuntimeController::stop()` 的「当前状态不能停止」，
/// 而且正式版这里还要顺带截游戏画面 + 打包反馈包——没在跑的时候截图纯属浪费。
fn manual_stop_button(state: bot_core::RunState, cx: &Context<ConsoleApp>) -> AnyElement {
    if !state.can_stop() {
        return div()
            .flex_shrink_0()
            .child(ui::btn_outline_dim("发现问题手动停止"))
            .into_any_element();
    }
    ui::clickable(ui::btn_outline("发现问题手动停止"), "game-stop", cx, |me, cx| {
        me.stop(cx)
    })
}

/// 挂机页：卡片式运行控制（官方 `shot-game.png` / `shot-game_cn.png`）。
pub fn game(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    // 「赛前快捷设置」是**工具**不是挂机场景：正式版这一页只有三个按钮 +
    // 定位路径 + 两条说明，没有运行设置/难度/节奏分区。之前这里复用了通用
    // `module_settings`，内容当然不对（用户 2026-12-01 实机反馈）。
    if app.selected_module.as_ref() == crate::prematch_module_id(app.region()) {
        return prematch(app, cx);
    }

    let state = app.runtime.snapshot().state;
    let cfg = app.cfg(cx);
    let is_cn = app.region() == bot_core::ServerRegion::Cn;
    let module = app.selected();
    let subtitle = if is_cn {
        "教练模式 AI 自动踢，场次用尽自动停止"
    } else {
        "自动核对难度、买加成道具，打完整个赛季"
    };

    let head = ui::card()
        .gap(px(0.))
        .when(is_cn, |d| d.pt(px(12.8)).pb(px(11.2)))
        .child(
            div()
                .text_size(px(22.))
                .font_weight(FontWeight::BOLD)
                .text_color(ui::c(ui::TEXT_STRONG))
                .child(format!("{}挂机", module.name)),
        )
        .child(
            div()
                .mt(px(3.))
                .when(is_cn, |d| d.mt(px(-0.6)))
                .text_size(px(11.5))
                .text_color(ui::c(ui::TEXT_MUTED))
                .child(subtitle),
        )
        .child(
            h_flex()
                .mt(px(5.))
                .when(is_cn, |d| d.mt(px(13.)))
                .gap(px(10.))
                .flex_nowrap()
                .items_center()
                .child(ui::clickable(
                    // 同一个主按钮在运行态必须变成「停止」。
                    //
                    // 之前它永远是「开始」：跑起来以后唯一能停的地方是
                    // 「发现问题手动停止」，而热键还是桩、暂停也不真停，
                    // 用户实机反馈「开始后没有停止键」（2026-12-01）。
                    // 正式版就是一个主按钮翻转，这里照做。
                    //
                    // 尺寸/配色也必须同一个：运行态曾经换成 `btn_primary_sm`
                    // （28.8 高、内边距 14），点一次「开始」按钮会自己缩一圈，
                    // 用户实机反馈「开始和停止按钮颜色、大小都对不上」
                    // （2026-12-02）。主按钮就只有一种外观，只翻文案。
                    if state.can_stop() {
                        ui::btn_primary("停止")
                    } else {
                        ui::btn_primary("开始")
                    },
                    "game-start",
                    cx,
                    move |me, cx| {
                        if state.can_stop() {
                            me.stop(cx);
                        } else {
                            me.start(cx);
                        }
                    },
                ))
                .child(pause_button(state, cx))
                .child(manual_stop_button(state, cx))
                .child(div().flex_shrink_0().child(app.switch_pill(
                    "挂机时静音游戏",
                    "Audio.MuteGame",
                    cx,
                )))
                .child(ui::clickable(
                    ui::btn_outline(app.hotkey_label(cx)),
                    "game-hotkey",
                    cx,
                    |me, cx| me.hotkey_record(false, cx),
                )),
        )
        .when(is_cn, |this| {
            this.child(div().mt(px(28.8)).child(ui::bullet(
                "自动打「天梯巅峰赛·教练」，单场比赛循环刷",
            )))
            .child(div().mt(px(5.6)).child(ui::bullet(
                "本场场次用尽自动停止，刷新后再跑即可",
            )))
            .child(div().mt(px(5.6)).child(ui::bullet(
                "需连接虚拟手柄，并以管理员身份运行",
            )))
        });

    let settings_card = ui::card()
        .gap(px(4.))
        .when(is_cn, |d| d.pt(px(11.2)).pb(px(13.6)))
        .child(ui::card_title("运行设置"))
        .child(app.module_settings(cx));

    let mut body = v_flex()
        .w_full()
        .gap(px(0.))
        .child(head)
        .when(is_cn, |this| {
            this.child(div().h(px(12.)).flex_shrink_0())
                .child(cn_hints_card())
                // 官方国服页里「国服使用提示」和「运行设置」两张卡只隔 3 物理像素。
                .child(div().h(px(2.4)).flex_shrink_0())
        })
        .when(!is_cn, |this| this.child(div().h(px(12.)).flex_shrink_0()));

    body = body.child(settings_card);

    // 满级换人（仅国际服「我的联赛」）
    if !is_cn && app.selected_module.as_ref() == bot_core::catalog::ids::INTL_LEAGUE {
        body = body.child(
            ui::card()
                .p(px(13.6))
                .gap(px(3.2))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(12.))
                        .items_center()
                        .child(ui::card_title("满级换人"))
                        .child(div().flex_shrink_0().child(app.switch_row_with(
                            "满级自动换人",
                            "Swap.Enabled",
                            cx,
                        )))
                        .child(app.picker_num(
                            "pick-swap-every",
                            format!("每 {} 场", cfg.MyLeague.AutoSwapEveryMatches),
                            crate::SWAP_EVERY_LABELS,
                            &crate::SWAP_EVERY_VALUES,
                            cfg.MyLeague.AutoSwapEveryMatches,
                            96.,
                            cx,
                            |c, v| c.MyLeague.AutoSwapEveryMatches = v,
                        ))
                        .child(ui::btn_primary_sm("一键测试换人")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(12.5))
                        .text_color(ui::c(ui::WARN))
                        .child("现阶段只能自动更换色卡，普卡无法自动培养，请切换手动模式"),
                ),
        );
    }

    body.into_any_element()
}

fn cn_hints_card() -> AnyElement {
    ui::card()
        .gap(px(4.4))
        .child(ui::card_title("国服使用提示"))
        .child(ui::note(
            "1. 先启动国服「实况足球在线」并进入游戏主界面，再点开始",
        ))
        .child(ui::note(
            "2. 真实手柄可保持连接（无需拔下）：占用时自动让步，停手自动恢复",
        ))
        .child(ui::note(
            "3. 本程序需以管理员身份运行：国服为提权进程，普通权限的鼠标操作会被系统拦截",
        ))
        .child(ui::note("4. 每场场次用尽时自动停止，场次刷新后再跑即可"))
        .child(ui::note(
            "5. 游戏语言需为简体中文；卡住时把日志与预览截图发到群里以便排查",
        ))
        .into_any_element()
}

// MARK: 设置页

/// 设置页：4 个子页签（防检测 / 画面与性能 / 手柄与输入 / 挂机与日志）。
pub fn settings(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    match app.subtab(NavMode::Settings) {
        0 => detect_card(app, cx),
        1 => display_page(app, cx),
        2 => input_page(app, cx),
        _ => daily_page(app, cx),
    }
}

/// 防检测。
fn detect_card(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(14.))
        .child(detect_protect_card(app, cx))
        .child(hotkey_card(app, cx))
        .into_any_element()
}

fn detect_protect_card(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    ui::card()
        .gap(px(8.0))
        .child(ui::card_title("防检测保护"))
        .child(ui::bullet_info(
            "封号风险来自服务端行为检测（7×24 在线、恒定节奏），与窗口摆放无关；三项保护建议保持开启",
        ))
        .child(app.switch_row_with(
            "后台停靠：挂机时把游戏窗口移出屏幕",
            "BackgroundParking.Enabled",
            cx,
        ))
        .child(ui::note(
            "挂机时窗口整体移出屏幕，停止时自动还原（异常退出下次启动也会还原）",
        ))
        .child(ui::warn("全屏模式无法移出，请用无边框窗口"))
        .child(app.switch_row_with(
            "拟人节奏：按键时长/间隔对数正态随机化",
            "Timing.HumanPacingEnabled",
            cx,
        ))
        .child(ui::note(
            "按键时长/间隔按真人节奏随机化，并随机插入「犹豫」停顿，消除恒定节奏这一机器签名",
        ))
        .child(app.switch_row_with(
            "虚拟显示器后台（测试版专用）：游戏停靠到一块看不见的屏幕",
            "VirtualDisplay.Enabled",
            cx,
        ))
        // 这两条说明在官方截图里被卡片内容宽（≈515 逻辑）限制换行：
        // 第二条会折成「…（自动静默安」+「装）」，多占一行 —— 这个折行是行高节奏的一部分，
        // 不折的话后面「作息调度」整块会提前 21 物理。所以显式给 max_w。
        .child(ui::note(
            "游戏跑在控制台会话（非远程登录，游戏不拒绝），渲染/捕获/手柄全部正常，物理屏幕完全看不到",
        ).max_w(px(515.)))
        .child(ui::note(
            "仅测试版构建生效，正式版忽略本项；首次使用需安装 WHQL 签名的虚拟显示器驱动（自动静默安装）",
        ).max_w(px(515.)))
        .child(app.switch_row_with(
            "作息调度：每日活跃时段与时长上限",
            "Schedule.Enabled",
            cx,
        ))
        .child(
            h_flex()
                .gap(px(25.6))
                .items_start()
                .pl(px(20.))
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(ui::note("活跃时段"))
                        .child(
                            h_flex()
                                .gap(px(9.6))
                                .items_center()
                                .child(app.text_input("Schedule.StartTime", Some(70.4)))
                                .child(ui::note("至"))
                                .child(app.text_input("Schedule.EndTime", Some(70.4))),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(ui::note("每日上限"))
                        .child(
                            h_flex()
                                .gap(px(9.6))
                                .items_center()
                                .child(app.text_input("Schedule.DailyCapHours", Some(70.4)))
                                .child(ui::note("小时")),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(8.))
                        .child(ui::note("启停漂移"))
                        .child(
                            h_flex()
                                .gap(px(9.6))
                                .items_center()
                                .child(app.text_input("Schedule.DriftMinutes", Some(70.4)))
                                .child(ui::note("分钟")),
                        ),
                ),
        )
        .child(
            div().pl(px(225.6)).child(ui::bullet(
                "只在活跃时段挂机，每日累计到上限自动休息；启停时间每日随机漂移，运行中会随机短暂离开",
            )),
        )
        .child(
            div().pl(px(225.6)).child(ui::bullet(
                "支持跨午夜时段（如 22:00-02:00）；到点自动暂停/恢复，无需人工干预",
            )),
        )
        .into_any_element()
}

fn hotkey_card(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    // 官方 ink 行（x=285..1490, thr 90）：758..794（标题+副标题连成一带）/ 819..842（开关行）
    // / 881..895（热键行）/ 917..930 + 939..951（说明折成两行，第二行 x 起 305）
    // → 标题与副标题间距为 0；开关行前 18.4；热键行前 19.2；说明前 3.2 且 max_w 让它在
    //   与官方同一处折行（官方首行墨迹到 x=917 物理 = 501.6 逻辑）。
    let cfg = app.cfg(cx);
    let recording = app.hotkey_capturing();
    let shown = if recording == Some(false) {
        "按键…".to_string()
    } else {
        cfg.Hotkey.display_string()
    };
    ui::card()
        .gap(px(0.))
        // 官方卡2 底边 y=952，末行墨迹到 951 → 底部几乎没有内边距；
        // 默认 p(16) 会让卡片撑到窗口底（974），这里单独收掉。
        .pb(px(0.6))
        .child(div().mt(px(-3.2)).child(ui::card_title("全局热键")))
        .child(div().mt(px(-4.8)).child(ui::note("单热键：第一次暂停，第二次终止；游戏全屏时也能响应")))
        .child(div().mt(px(16.8)).child(app.switch_row_with("启用全局热键", "Hotkey.Enabled", cx)))
        .child(
            div()
                .mt(px(17.2))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .items_center()
                        .child(ui::note("暂停/终止"))
                        .child(ui::clickable(
                            ui::btn_outline(if recording == Some(false) {
                                "按下目标键…"
                            } else {
                                "点击记录按键"
                            }),
                            "hotkey-record",
                            cx,
                            |me, cx| me.hotkey_record(false, cx),
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child(shown),
                        ),
                ),
        )
        .child(
            div().mt(px(3.0)).child(
                ui::note(
                    "运行中第一次按 = 暂停，第二次按 = 终止；恢复挂机请点界面「继续」。支持键盘任意键与鼠标键，全屏也能响应",
                )
                .max_w(px(510.4)),
            ),
        )
        .into_any_element()
}

/// 画面与性能。
fn display_page(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let (capture, ocr, interval, preview) = app.display_values(cx);
    let cfg = app.cfg(cx);

    // 下拉选项：官方截图里这五项都是固定候选，不是自由输入。
    const CAPTURE_OPTIONS: &[&str] = &[
        "WGC 窗口捕获（后台挂机，推荐）",
        "DXGI 桌面复制",
    ];
    const OCR_OPTIONS: &[&str] = &["SimdPaddle（离线 PP-OCRv6）", "Unlimited-OCR（外部服务）"];
    const OCR_INTERVAL_OPTIONS: &[&str] = &["200 ms", "300 ms", "500 ms", "800 ms", "1000 ms"];
    const OCR_INTERVAL_MS: [i32; 5] = [200, 300, 500, 800, 1000];
    const PREVIEW_INTERVAL_OPTIONS: &[&str] = &["100 ms", "200 ms", "300 ms", "500 ms", "1000 ms"];
    const PREVIEW_INTERVAL_MS: [i32; 5] = [100, 200, 300, 500, 1000];
    // OCR 识别档：只有 PP-OCRv6 的 tiny 与 small 两档。
    // 靠模型子目录区分（v6-tiny/ 与 v6/），文件名相同，所以不能靠文件名判断。
    const OCR_TIER_OPTIONS: &[&str] = &["tiny（默认，快 2.5 倍）", "small（精度保险档）"];
    const OCR_TIER_NAMES: &[&str] = &["tiny", "small"];

    let capture_ix = match cfg.CaptureMode {
        bot_core::config::CaptureMode::Wgc => 0,
        bot_core::config::CaptureMode::Dxgi => 1,
    };
    let ocr_ix = match cfg.OcrEngine {
        bot_core::config::OcrEngineKind::SimdPaddle => 0,
        bot_core::config::OcrEngineKind::UnlimitedOcr => 1,
    };
    let interval_ix = OCR_INTERVAL_MS
        .iter()
        .position(|v| *v == cfg.Timing.OcrIntervalMs)
        .unwrap_or(2);
    let preview_ix = PREVIEW_INTERVAL_MS
        .iter()
        .position(|v| *v == cfg.PreviewIntervalMs)
        .unwrap_or(2);

    // 正式版布局：每项「标签左 + 下拉右」同一行，说明 bullet 紧随其后。
    // 标签列宽 96 逻辑（官方标签墨迹 x=290..385 物理），下拉起始 x=433 物理 = 346.4 逻辑。
    // 垂直节奏：卡片 gap=5.0，各分组之间用 mt 补足官方墨迹行距
    // （官方 ink tops: 170 / 213 / 252 / 281 / 310 / 369 / 426 / 464 / 493 / 521 / 571 / 607 / 637 / 689 / 728 / 757 / 809）。
    let label_of = |text: &'static str| -> Div {
        div()
            .w(px(96.))
            .flex_shrink_0()
            .text_size(px(11.5))
            .text_color(ui::c(0x9a9a9a))
            .child(text)
    };

    ui::card()
        .gap(px(5.0))
        .child(ui::card_title("捕获与识别"))
        .child(
            h_flex()
                .mt(px(3.2))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("画面捕获方式"))
                .child(app.picker(
                    "pick-capture",
                    capture,
                    CAPTURE_OPTIONS,
                    capture_ix,
                    237.6,
                    cx,
                    |me, ix, cx| {
                        let mode = if ix == 0 {
                            bot_core::config::CaptureMode::Wgc
                        } else {
                            bot_core::config::CaptureMode::Dxgi
                        };
                        me.set_cfg(cx, |c| c.CaptureMode = mode)
                    },
                )),
        )
        .child(
            ui::bullet(
                "WGC：Windows 官方后台捕获（Discord/OBS 同款），游戏被遮挡、操作其他软件时照常挂机",
            )
            .mt(px(1.6)),
        )
        .child(ui::bullet("DXGI：速度略快，但窗口必须可见，会被遮挡"))
        .child(ui::bullet("游戏建议 无边框窗口；更改在下次开始挂机时生效"))
        .child(
            h_flex()
                .mt(px(27.2))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("Rust 侧车捕获"))
                .child(div().flex_shrink_0().child(app.switch_row_with(
                    "交给 vision-svc（实验）",
                    "VisionSidecar.Enabled",
                    cx,
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(ui::c(0xb8b8b8))
                        .child("未找到 vision-svc.exe（rustbuild.bat 构建后放到程序目录）"),
                ),
        )
        .child(
            h_flex()
                .mt(px(12.0))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("OCR 识别引擎"))
                .child(div().w(px(269.6)).flex_shrink_0())
                .child(app.picker(
                    "pick-ocr",
                    ocr,
                    OCR_OPTIONS,
                    ocr_ix,
                    297.6,
                    cx,
                    |me, ix, cx| {
                        let kind = if ix == 0 {
                            bot_core::config::OcrEngineKind::SimdPaddle
                        } else {
                            bot_core::config::OcrEngineKind::UnlimitedOcr
                        };
                        me.set_cfg(cx, |c| c.OcrEngine = kind)
                    },
                )),
        )
        .child(
            ui::bullet(format!(
                "前两项共用随程序自带的 离线 PP-OCRv6 {} 模型，不联网、不装第三方软件",
                if app.cfg(cx).VisionSidecar.Tier.trim().eq_ignore_ascii_case("small") {
                    "Small"
                } else {
                    "Tiny"
                }
            ))
            .mt(px(0.8)),
        )
        .child(ui::bullet(
            "SimdPaddle 更快更稳（真机 1085ms/帧 vs 1764ms），异常时自动回落 RapidOCR",
        ))
        .child(ui::bullet(
            "Unlimited-OCR 是外部 VLM 服务（需自行部署 vLLM/SGLang），秒级~数十秒/帧，仅作精度参照；服务不可达自动回落 SimdPaddle",
        ))
        .child(
            h_flex()
                .mt(px(10.4))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("OCR 识别频率"))
                .child(app.picker(
                    "pick-ocr-interval",
                    interval,
                    OCR_INTERVAL_OPTIONS,
                    interval_ix,
                    113.6,
                    cx,
                    |me, ix, cx| {
                        me.set_cfg(cx, |c| c.Timing.OcrIntervalMs = OCR_INTERVAL_MS[ix])
                    },
                )),
        )
        .child(
            ui::bullet(
                "识别频率为最短间隔，实际节奏 = 设定值与引擎单帧耗时取大者（具体耗时见右栏「性能」行，随机器差异很大），换引擎自动跟随",
            )
            .mt(px(1.6)),
        )
        .child(ui::bullet("比赛画面文字为零时自动放宽 3 倍（封顶 5s），弹窗一出现立即恢复"))
        .child(
            h_flex()
                .mt(px(13.6))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("OCR 识别档"))
                .child({
                    // 只有两档，都是 PP-OCRv6，靠模型子目录区分：
                    //   tiny  → v6-tiny/（6.1 MB）：单帧 95.5ms，业务词命中 202/273
                    //   small → v6/     （30 MB）：单帧 241.1ms，命中 201/273
                    // tiny 又快又准，所以是默认；small 留作「遇到漏读切回去」的保险。
                    let tier_ix =
                        if app.cfg(cx).VisionSidecar.Tier.trim().eq_ignore_ascii_case("small") {
                            1
                        } else {
                            0
                        };
                    app.picker(
                        "pick-ocr-tier",
                        OCR_TIER_OPTIONS[tier_ix],
                        OCR_TIER_OPTIONS,
                        tier_ix,
                        228.,
                        cx,
                        |me, ix, cx| {
                            let tier = OCR_TIER_NAMES[ix].to_string();
                            me.set_cfg(cx, |c| c.VisionSidecar.Tier = tier);
                            me.log(match ix {
                                1 => "[Info] OCR 识别档已切到 small（精度档，单帧约 241ms），下次开始挂机生效".to_string(),
                                _ => "[Info] OCR 识别档已切到 tiny（默认，单帧约 96ms），下次开始挂机生效".to_string(),
                            });
                        },
                    )
                }),
        )
        .child(
            ui::bullet("tiny 与 small 都是 PP-OCRv6，只是模型尺寸不同；tiny 单帧约 96ms、small 约 241ms，判定逻辑完全不变")
                .mt(px(2.4)),
        )
        .child(ui::bullet("侧栏会显示每轮分段耗时（取帧/OCR/YOLO/动作），改完可直接对比"))
        .child(
            h_flex()
                .mt(px(12.8))
                .w_full()
                .gap(px(17.6))
                .items_center()
                .child(label_of("预览刷新间隔"))
                .child(app.picker(
                    "pick-preview",
                    preview,
                    PREVIEW_INTERVAL_OPTIONS,
                    preview_ix,
                    113.6,
                    cx,
                    |me, ix, cx| {
                        me.set_cfg(cx, |c| c.PreviewIntervalMs = PREVIEW_INTERVAL_MS[ix])
                    },
                )),
        )
        .into_any_element()
}

/// 手柄与输入。
fn input_page(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let pad = app.pad_backend_label(cx);
    // 官方 ink 行（x=270..1500, thr 90）：
    //   170 标题 / 200+221 蓝字说明两行 / 260 后端行 / 302·322·344·365 四行状态 /
    //   402 按钮行 / 482 卡2 标题 / 511 开关 / 548+569 第一条 bullet 两行 / 598 / 627
    // 四行状态的墨迹间距是 20/22/21 物理 = 16~17.6 逻辑，正好等于 note 行高 17 →
    // 说明这四行彼此 gap = 0，卡片级 gap 必须为 0，逐行用 mt 摆。
    let notes = gpui::base::v_flex()
        .gap(px(0.))
        .child(ui::note(SharedString::from(format!(
            "当前后端: {pad}（切换后下次开始挂机生效）"
        ))))
        .child(ui::note(SharedString::from(app.exe_dir_proxy_status())))
        .child(ui::note(SharedString::from(app.pad_dir_status(cx, true))))
        .child(ui::note(SharedString::from(app.pad_dir_status(cx, false))));

    v_flex()
        .w_full()
        .gap(px(5.8))
        .child(
            ui::card()
                .gap(px(0.))
                .child(ui::card_title("手柄后端"))
                .child(div().mt(px(2.)).child(ui::bullet_info(
                    "进程内代理：不创建设备、不占 XInput 槽位，按键只出现在目标游戏进程里，前台其他应用收不到；需要把 xinput1_3.dll 放到游戏 Binaries\\Win64（下面按钮可直接投放）。ViGEmBus 接管：传统方式，会占用玩家 1，真实手柄需要让位。切换后下次开始挂机生效。",
                )))
                .child(
                    div()
                        .mt(px(9.6))
                        .child(
                            h_flex()
                                .gap(px(12.))
                                .items_center()
                                .child(
                                    div()
                                        .w(px(52.))
                                        .text_size(px(12.))
                                        .text_color(ui::c(ui::TEXT_MUTED))
                                        .child("后端"),
                                )
                                .child(app.picker(
                                    "pick-pad-page",
                                    pad.clone(),
                                    crate::PAD_LABELS,
                                    match app.cfg(cx).Pad.Backend {
                                        bot_core::config::PadBackendKind::Vigem => 0,
                                        bot_core::config::PadBackendKind::XInputProxy => 1,
                                    },
                                    280.,
                                    cx,
                                    |me, ix, cx| {
                                        let b = if ix == 0 {
                                            bot_core::config::PadBackendKind::Vigem
                                        } else {
                                            bot_core::config::PadBackendKind::XInputProxy
                                        };
                                        me.set_cfg(cx, |c| c.Pad.Backend = b)
                                    },
                                )),
                        ),
                )
                .child(div().mt(px(9.8)).child(notes))
                .child(
                    div()
                        .mt(px(3.2))
                        .child(
                            h_flex()
                                .gap(px(10.))
                                .child(ui::clickable(
                                    ui::btn_outline("投放代理到游戏目录"),
                                    "pad-ghost-deploy",
                                    cx,
                                    |me, cx| me.pad_deploy_proxy(None, cx),
                                ))
                                .child(ui::clickable(
                                    ui::btn_outline("撤回代理"),
                                    "pad-ghost-remove",
                                    cx,
                                    |me, cx| me.pad_remove_proxy(cx),
                                ))
                                .child(ui::clickable(
                                    ui::btn_outline("重新检测"),
                                    "pad-redetect",
                                    cx,
                                    |me, cx| me.recheck_pad_dir(cx),
                                ))
                                .child(ui::clickable(
                                    ui::btn_outline("手动选择目录..."),
                                    "pad-pick-dir",
                                    cx,
                                    |me, cx| me.pad_pick_dir(cx),
                                )),
                        ),
                )
                // 按钮的结论必须留在页面上。
                //
                // 实机反馈（v7.5.4）：这四个按钮的成败以前只进 200 行滚动日志，
                // 用户点完在输入页上什么都看不到，只能自己翻日志文件。这里把最近一次
                // 结论原样摊在按钮下面 —— 失败用黄色警示色，成功用蓝色信息色。
                .child(div().mt(px(8.)).child(if app.pad_status_text().is_empty() {
                    div()
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(ui::c(ui::TEXT_DIM))
                        .child("点上面的按钮，结果会显示在这一行。")
                        .into_any_element()
                } else if app.pad_status_is_bad() {
                    ui::warn(SharedString::from(app.pad_status_text())).into_any_element()
                } else {
                    ui::bullet_info(SharedString::from(app.pad_status_text())).into_any_element()
                })),
        )
        .child(
            ui::card()
                .gap(px(0.))
                .child(ui::card_title("手柄接管"))
                .child(
                    div()
                        .mt(px(4.4))
                        .child(app.switch_row_with(
                            "挂机时禁止真实手柄输入（设备级，停止挂机自动恢复）",
                            "HidHide.HideGamepad",
                            cx,
                        )),
                )
                .child(div().mt(px(6.)).child(ui::bullet(
                    "虚拟手柄为 Xbox 360 形态，必须占用玩家 1：开始挂机时自动禁用真实手柄，停止挂机自动恢复；中途崩溃下次启动也会恢复",
                )))
                .child(div().mt(px(3.2)).child(ui::bullet("首次启用需要管理员授权一次")))
                .child(div().mt(px(4.8)).child(ui::warn(
                    "挂机运行中请勿同时玩其他手柄游戏——玩之前请先停止挂机，真实手柄立即恢复可用",
                ))),
        )
        .into_any_element()
}

/// 挂机与日志。
fn daily_page(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let hairline = || -> Div {
        div()
            .mt(px(16.6))
            .h(px(0.8))
            .w_full()
            .flex_shrink_0()
            .bg(ui::c(0x434343))
    };
    // 标签 + 可编辑输入框（key 见 `text_fields::SPECS`）
    let field = |label: &'static str, key: &'static str| -> AnyElement {
        gpui::base::v_flex()
            .gap(px(5.6))
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(13.))
                    .text_color(ui::c(ui::TEXT))
                    .child(label),
            )
            .child(app.text_input(key, None))
            .into_any_element()
    };
    v_flex()
        .w_full()
        .gap(px(11.))
        .child(
            ui::card()
                .gap(px(13.8))
                .child(ui::card_title("结束行为"))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(24.))
                        .items_center()
                        .child(div().flex_shrink_0().child(app.switch_row_with(
                            "全部流程完毕后自动关闭程序",
                            "AutoCloseWhenDone",
                            cx,
                        )))
                        .child(div().flex_shrink_0().child(ui::switch_row(
                            "结束后最小化到托盘（暂未实现）",
                            false,
                            "sw-tray",
                        ))),
                ),
        )
        .child(
            ui::card()
                .gap(px(0.))
                .child(ui::card_title("通知与远程监控"))
                .child(
                    div().mt(px(1.4)).child(ui::note(
                        "挂机事件（完赛 / 满级 / 异常 / 警告 / 摘要）可实时推送到微信或群机器人；留空不发送，改动下次开始挂机生效。",
                    )),
                )
                .child(
                    div().mt(px(6.6)).max_w(px(600.)).child(ui::bullet(
                        "支持 GET 占位（如 {msg} 或 {title}/{body}/{instance}，适配 Server酱/PushPlus），\n无占位符时默认 POST JSON（飞书/钉钉）",
                    )),
                )
                .child(
                    div().mt(px(7.0)).child(ui::bullet(
                        "填写企微机器人地址（qyapi.weixin.qq.com）自动转为企微格式；微信免安装可在个人微信绑企微消息",
                    )),
                )
                .child(
                    div().mt(px(5.0)).child(ui::bullet(
                        "免费通道有条数上限（如 Server酱免费版 5 条/天），可通过下方「合并分钟」与「每日上限」控量",
                    )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .mt(px(12.0))
                        .gap(px(12.8))
                        .items_end()
                        .child(div().flex_1().min_w(px(0.)).child(field("Webhook URL", "Notify.WebhookUrl")))
                        .child(div().w(px(136.)).flex_shrink_0().child(field("实例名", "Notify.InstanceName"))),
                )
                .child(
                    div().mt(px(13.0)).child(
                        h_flex()
                            .gap(px(18.))
                            .child(app.switch_pill("正常停止时通知", "Notify.OnStop", cx))
                            .child(app.switch_pill("异常停止时通知", "Notify.OnError", cx)),
                    ),
                )
                .child(
                    div().mt(px(12.2)).child(
                        h_flex()
                            .gap(px(18.))
                            .child(app.switch_pill("比赛完成推送", "Notify.OnMatchDone", cx))
                            .child(app.switch_pill("球员满级推送", "Notify.OnMaxLevel", cx))
                            .child(app.switch_pill("警告/错误日志推送", "Notify.OnWarnLog", cx))
                            .child(app.switch_pill("运行中定时摘要", "Notify.OnRunningSummary", cx)),
                    ),
                )
                .child(
                    div().mt(px(14.2)).child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .child(ui::note("合并分钟"))
                            .child(app.text_input("Notify.MergeMinutes", Some(59.)))
                            .child(ui::note("每日上限"))
                            .child(app.text_input("Notify.DailySendLimit", Some(59.)))
                            .child(ui::note("摘要间隔分钟"))
                            .child(app.text_input("Notify.SummaryIntervalMinutes", Some(59.))),
                    ),
                )
                .child(
                    div()
                        .mt(px(8.0))
                        .child(h_flex().child(ui::clickable(
                            ui::btn_outline("测试发送"),
                            "daily-test-push",
                            cx,
                            |me, cx| me.notify_test(cx),
                        ))),
                )
                .child(hairline())
                .child(
                    div().mt(px(4.6)).child(app.switch_row_with(
                        "开启局域网监控页",
                        "MonitorServer.Enabled",
                        cx,
                    )),
                )
                .child(
                    div().mt(px(10.0)).child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .child(ui::note("端口"))
                            .child(app.text_input("MonitorServer.Port", Some(80.)))
                            .child(ui::note("token"))
                            .child(app.text_input("MonitorServer.Token", Some(184.))),
                    ),
                )
                .child(
                    div().mt(px(11.0)).child(ui::note(
                        "同一 WiFi 下手机访问 http://本机IP:端口/?t=token 可看实时日志、对局动态并远程暂停/继续/单步（仅监听局域网，不上传任何数据）。",
                    )),
                )
                .child(hairline())
                .child(
                    div().mt(px(12.6)).child(app.switch_row_with(
                        "影子模式（不实际按键，只记录「本来会按什么」）",
                        "DryRun",
                        cx,
                    )),
                )
                .child(
                    div().mt(px(11.0)).child(ui::note(
                        "感知与判定照常运行，仅拦截虚拟手柄输出并记录日志，用于版本更新后零风险验证决策（下次开始挂机生效）。",
                    )),
                ),
        )
        .into_any_element()
}

// MARK: 更新 / GitHub / 网络 / 日志 / 反馈 / 关于 / 开发者

pub fn update(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    match app.subtab(NavMode::Update) {
        0 => {
            let block = |label: &'static str, value: &'static str, color: u32| -> Div {
                gpui::base::v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(54.4))
                    .rounded(px(4.8))
                    .bg(ui::c(0x4b4b4b))
                    .px(px(10.4))
                    .pt(px(6.4))
                    .gap(px(3.2))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(13.))
                            .text_color(ui::c(ui::TEXT_MUTED))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(15.))
                            .text_color(rgb(color))
                            .child(value),
                    )
            };
            ui::card()
                .gap(px(0.))
                .child(ui::card_title("自动更新"))
                .child(
                    h_flex()
                        .w_full()
                        .mt(px(5.4))
                        .gap(px(12.8))
                        .child(block("当前版本", "v7.5.4", ui::INFO))
                        .child(block("GitHub 仓库", "abababaaaaa/efootball-bot", ui::TEXT)),
                )
                .child(
                    gpui::base::v_flex()
                        .w_full()
                        .mt(px(8.8))
                        .h(px(48.8))
                        .rounded(px(4.8))
                        .bg(ui::c(0x4b4b4b))
                        .px(px(10.4))
                        .pt(px(5.6))
                        .gap(px(2.4))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(13.))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child("下载通道"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(13.))
                                .text_color(ui::c(ui::TEXT))
                                .child("主源 → 加速镜像 → GitHub 直连，自动选路 + SHA256 完整性校验"),
                        ),
                )
                .child(div().mt(px(11.2)).child(app.switch_row_with("启动时自动检查更新", "Update.CheckOnStartup", cx)))
                .child(div().mt(px(10.)).child(app.switch_row_with("包含测试版（pre-release）", "Update.IncludePrerelease", cx)))
                .child(div().mt(px(4.8)).child(app.switch_row_with("发现更新后自动下载安装", "Update.AutoDownloadInstall", cx)))
                .child(
                    div().mt(px(16.)).child(
                        h_flex()
                            .gap(px(10.))
                            .child(ui::clickable(
                                ui::btn_outline("检查更新"),
                                "update-check",
                                cx,
                                |me, cx| me.check_update(cx),
                            ))
                            .child(ui::clickable(
                                if app.update_busy {
                                    ui::btn_primary_sm("更新中…")
                                } else {
                                    ui::btn_primary("立即更新")
                                },
                                "update-apply",
                                cx,
                                |me, cx| me.apply_update(cx),
                            )),
                    ),
                )
                .child(
                    // 进度/结论单独一行：按钮宽度固定，不能在按钮里挤长文案。
                    div().mt(px(8.)).child(ui::note(app.update_status.clone())),
                )
                .into_any_element()
        }
        _ => ui::card()
            .gap(px(10.))
            .child(ui::card_title("更新日志"))
            .child(ui::note("暂无更新记录（Rust 重写版尚未接线自动更新后端）"))
            .into_any_element(),
    }
}

pub fn github(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let bullet_at = |mt: f32, text: &'static str| -> AnyElement {
        div()
            .mt(px(mt))
            .max_w(px(631.))
            .child(ui::bullet(text))
            .into_any_element()
    };
    match app.subtab(NavMode::GitHub) {
        0 => v_flex()
            .w_full()
            .gap(px(14.4))
            .child(
                ui::card()
                    .gap(px(0.))
                    .pt(px(12.))
                    .pb(px(9.6))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .items_center()
                            .child(ui::card_title("GitHub 访问加速"))
                            .child(div().size(px(6.4)).rounded(px(3.2)).bg(ui::c(ui::GREEN)))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(13.))
                                    .text_color(ui::c(ui::TEXT))
                                    .child("内核未下载"),
                            ),
                    )
                    .child(bullet_at(
                        9.6,
                        "把 github.com、api、raw、codeload 等 21 个域名指向实测最快边缘节点（TCP 初筛 + HTTPS 复验择优）：不改系统代\n理、不装证书，全程 HTTPS",
                    ))
                    .child(bullet_at(
                        6.4,
                        "内核来自开源项目 FastGithub（单文件 44 MB），首次使用下载一次；每次「一键加速」实测 21 个域名，约 20-60 秒",
                    ))
                    .child(bullet_at(
                        4.8,
                        "只改 hosts 的固定标记段，其它行原样保留；被其它加速器（Steam++ 等）占用的行会临时注释，点「停止还原」一起复原",
                    ))
                    .child(
                        div().mt(px(16.8)).child(
                            h_flex()
                                .gap(px(11.2))
                                .child(ui::clickable(
                                    if app.kernel_busy {
                                        ui::btn_outline_dim("下载中…")
                                    } else {
                                        ui::btn_outline("下载内核")
                                    },
                                    "gh-kernel-download",
                                    cx,
                                    |me, cx| me.download_kernel(cx),
                                ))
                                .child(ui::btn_outline_dim("内核面板")),
                        ),
                    )
                    .child(
                        div().mt(px(7.2)).child(ui::note(if app.kernel_status.is_empty() {
                            "hosts 已指向实测最快节点（内核）；下载走镜像 https://ghfast.top/".to_string()
                        } else {
                            app.kernel_status.clone()
                        })),
                    ),
            )
            .child(
                ui::card()
                    .gap(px(0.))
                    .pt(px(12.))
                    .pb(px(36.))
                    .child(ui::card_title("下载加速"))
                    .child(bullet_at(
                        9.6,
                        "镜像前缀套在原始链接前（Release / raw / archive 全适用），不依赖 hosts 是否已加速",
                    ))
                    .child(bullet_at(
                        6.4,
                        "本程序的更新下载与内核下载共用同一条镜像链：默认镜像 → 其余预设 → GitHub 直连兜底，任一条失败自动换下一个",
                    ))
                    .child(
                        div().mt(px(17.6)).child(
                            h_flex()
                                .gap(px(11.2))
                                .items_center()
                                .child(app.picker(
                                    "pick-gh-mirror",
                                    GH_MIRRORS[app.pick_ix("pick-gh-mirror", 0)],
                                    GH_MIRRORS,
                                    app.pick_ix("pick-gh-mirror", 0),
                                    232.8,
                                    cx,
                                    |me, ix, cx| me.set_pick("pick-gh-mirror", ix, cx),
                                ))
                                .child(ui::clickable(
                                    ui::btn_sm_outline("镜像测速"),
                                    "gh-mirror-probe",
                                    cx,
                                    |me, cx| me.probe_mirrors(cx),
                                ))
                                .child(ui::clickable(
                                    ui::btn_sm_outline("设为默认"),
                                    "gh-mirror-default",
                                    cx,
                                    |me, cx| me.set_default_mirror(cx),
                                )),
                        ),
                    ),
            )
            .into_any_element(),
        _ => ui::card()
            .gap(px(0.))
            .child(ui::card_title("域名测速"))
            .child(
                div().mt(px(13.6)).child(ui::note(
                    "点「开始测速」逐个域名做 TCP 初筛 + HTTPS 复验，结果按耗时排序；本版尚未接线。",
                )),
            )
            .into_any_element(),
    }
}

/// 正式版内置的服务器清单（`shot-network.png` 实测 16 行）。
pub const NET_ROWS: &[(&str, &str, &str)] = &[
    ("西班牙·马德里", "34.175.145.144", "游戏服"),
    ("西班牙·马德里", "34.175.197.27", "游戏服"),
    ("西班牙·马德里", "34.175.33.36", "游戏服"),
    ("西班牙·马德里", "51.95.38.54", "候选服"),
    ("希腊·雅典", "75.45.131.224", "候选服"),
    ("土耳其·伊斯坦布尔", "83.119.132.5", "候选服"),
    ("尼日利亚·拉各斯", "96.0.47.14", "候选服"),
    ("中国台湾·台北", "35.229.165.185", "游戏服"),
    ("中国香港·香港", "34.92.192.14", "游戏服"),
    ("中国香港·香港", "34.97.138.165", "游戏服"),
    ("日本·大阪", "35.247.162.43", "游戏服"),
    ("新加坡·新加坡", "35.221.126.142", "游戏服"),
    ("日本·东京", "34.15.157.22", "游戏服"),
    ("泰国·曼谷", "34.64.235.198", "游戏服"),
    ("韩国·首尔", "34.131.13.17", "游戏服"),
    ("印度·德里", "34.131.13.17", "候选服"),
];

pub fn network(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    // 官方列偏移（物理，卡片内左边界 x=290）：名称 10 / IP 397 / 类型 707 / 延迟 934；
    // 折算逻辑 = 物理 ÷ 1.25 → 8 / 317.6 / 565.6 / 747.2；行高 34 物理 = 27.2 逻辑。
    const COL_IP: f32 = 317.6;
    const COL_KIND: f32 = 565.6;
    const COL_LAT: f32 = 747.2;
    let cell = |w: f32, color: u32, text: &'static str| -> Div {
        div()
            .w(px(w))
            .flex_shrink_0()
            .text_size(px(11.5))
            .text_color(rgb(color))
            .child(text)
    };

    let all_rows = app.net_all_rows();
    let mut rows = v_flex().w_full();
    for (ix, (name, ip, kind)) in all_rows.iter().enumerate() {
        let lat = app.net_latency.get(ix).copied().flatten();
        let (dot, text) = match lat {
            Some(ms) if ms < 60 => (ui::GREEN, format!("{ms} ms")),
            Some(ms) if ms < 150 => (ui::WARN, format!("{ms} ms")),
            Some(ms) => (0xd9534f, format!("{ms} ms")),
            None => (0x5a5a5a, "—".to_string()),
        };
        let selected = app.net_selected == Some(ix);
        let name_owned = name.to_string();
        let ip_owned = ip.to_string();
        let kind_owned = kind.to_string();
        let text_color = if selected { ui::TEXT_STRONG } else { ui::TEXT };
        rows = rows.child(ui::clickable(
            h_flex()
                .w_full()
                .h(px(27.2))
                .gap(px(0.))
                .items_center()
                .when(selected, |d| d.bg(ui::c(ui::BG_RAIL_SEL)))
                .child(
                    div()
                        .w(px(COL_IP))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(rgb(text_color))
                        .child(name_owned),
                )
                .child(
                    div()
                        .w(px(COL_KIND - COL_IP))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(rgb(ui::TEXT_MUTED))
                        .child(ip_owned),
                )
                .child(
                    div()
                        .w(px(COL_LAT - COL_KIND))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(rgb(ui::TEXT_MUTED))
                        .child(kind_owned),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(dot)))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .child(text),
                        ),
                ),
            format!("net-row-{ix}"),
            cx,
            move |me, cx| me.select_net_row(ix, cx),
        ));
    }

    ui::card()
        .gap(px(5.6))
        .child(ui::card_title("国际服网络监测"))
        .child(ui::note(
            "内置 eFootball 服务器清单（游戏服走 ICMP、更新服/候选服走 TCP，与 ETK 工具同源）：测哪个服务器离你最近、当前能不能连。也可手动添加 IP。",
        ))
        .child(
            h_flex()
                .gap(px(9.6))
                .items_center()
                .child(ui::clickable(
                    ui::btn_primary_sm("测量全部"),
                    "net-measure-all",
                    cx,
                    |me, cx| me.measure_networks(cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("取消"),
                    "net-measure-cancel",
                    cx,
                    |me, cx| me.cancel_measure(cx),
                ))
                .child(ui::note("只看 ≤"))
                .child(app.text_input("Net.MaxLatencyMs", Some(96.)))
                .child(ui::note("ms 筛选"))
                .child(app.text_input("Net.Filter", Some(232.))),
        )
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(ui::GREEN)))
                .child(ui::note("<60"))
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(ui::WARN)))
                .child(ui::note("<150"))
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(0xd9534f)))
                .child(ui::note("高"))
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(0x5a5a5a)))
                .child(ui::note("无响应")),
        )
        .child(
            h_flex()
                .w_full()
                .h(px(27.2))
                .items_center()
                .bg(ui::c(0x616161))
                .child(cell(COL_IP, 0x9a9a9a, "名称"))
                .child(cell(COL_KIND - COL_IP, 0x9a9a9a, "IP"))
                .child(cell(COL_LAT - COL_KIND, 0x9a9a9a, "类型"))
                .child(cell(180., 0x9a9a9a, "延迟")),
        )
        // 官方列表区固定高度只显示 15 行，多出的靠滚动。
        .child(
            div()
                .w_full()
                .h(px(408.))
                .overflow_hidden()
                .child(rows),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(9.6))
                .items_center()
                .child(app.text_input("Net.NewTarget", None))
                .child(ui::clickable(
                    ui::btn_sm_outline("添加 IP / 域名"),
                    "net-add-target",
                    cx,
                    |me, cx| me.add_net_target(cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("移除选中"),
                    "net-remove-target",
                    cx,
                    |me, cx| me.remove_net_target(cx),
                )),
        )
        .child(ui::note({
            let total = all_rows.len();
            let tested = if app.net_done { total } else { 0 };
            let reachable = app.net_latency.iter().filter(|x| x.is_some()).count();
            let measuring = if app.net_measuring { " · 测量中…" } else { "" };
            format!("已测 {tested}/{total} · 可达 {reachable}{measuring}")
        }))
        .into_any_element()
}

pub fn logs(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    // 日志正文：读的是磁盘上真实的日志文件（`bot_sys::filelog`），不再是静态样张。
    //
    // 版式与右栏运行日志统一（见 `right_panel.rs::log_row`）：一行一条、
    // 超长省略、左侧一根级别色条。改之前是 `v_flex` 里自动换行的一堆
    // `h_flex`，`后台停靠已开启：…` 这类长行折成三行，一屏看不到几条，
    // 而且整个列表固定在 566.4px 高、没有滚动 —— 行一多就溢出容器。
    let rows = app.log_lines_filtered();
    let empty = rows.is_empty();
    let body = if empty {
        v_flex().gap(px(2.4)).child(
            div()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(ui::c(ui::TEXT_DIM))
                .child(if app.log_files.is_empty() {
                    "日志目录里还没有文件（开始挂机后会自动写入 logs\\bot-*.yml）"
                } else {
                    "这个文件里没有符合当前筛选条件的日志行"
                }),
        )
        .into_any_element()
    } else {
        // `uniform_list` 的闭包要求 `'static`：把行搬进 `Rc` 每个可滚动帧只做
        // 一次引用计数 clone，可见行由它自己算，几千行也不卡。
        let rows = std::rc::Rc::new(rows);
        let scroll = app.log_page_scroll.clone();
        gpui::uniform_list("log-page-list", rows.len(), {
            let rows = rows.clone();
            move |range, _window, _cx| {
                range
                    .map(|ix| {
                        // YAML 行的 time 是完整时间戳，只显示 HH:mm:ss（与正式版一致）
                        let (time, level, msg) = &rows[ix];
                        let clock = if time.len() >= 19 { &time[11..19] } else { time.as_str() };
                        let color = ui::level_color(level).unwrap_or_else(|| ui::c(ui::TEXT));
                        h_flex()
                            .w_full()
                            .h(px(LOG_PAGE_ROW_H))
                            .flex_shrink_0()
                            .gap(px(8.))
                            .items_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(2.))
                                    .h(px(LOG_PAGE_ROW_H - 6.))
                                    .rounded(px(1.))
                                    .bg(color),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(ui::c(ui::TEXT_DIM))
                                    .child(clock.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(px(11.5))
                                    .text_color(color)
                                    .truncate()
                                    .child(msg.clone()),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<AnyElement>>()
            }
        })
        .px(px(12.))
        .pt(px(10.))
        .pb(px(7.2))
        // 右侧给常显滚动条让出 16 逻辑宽，否则拇指会压住字尾。
        .pr(px(24.))
        .size_full()
        .track_scroll(&scroll)
        .into_any_element()
    };
    ui::card()
        .gap(px(0.))
        .child(
            h_flex()
                .w_full()
                .mt(px(-10.4))
                .items_center()
                .gap(px(9.6))
                .child(
                    div()
                        .text_size(px(13.6))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child("日志历史"),
                )
                .child(div().flex_1())
                .child(ui::clickable(
                    ui::btn_sm_outline("刷新"),
                    "logs-refresh",
                    cx,
                    |me, cx| me.refresh_log_files(cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("打开文件夹"),
                    "logs-open-dir",
                    cx,
                    |me, cx| {
                        let dir = me.log_dir();
                        me.open_folder(&dir, "日志目录", cx)
                    },
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("删除选中"),
                    "logs-delete",
                    cx,
                    |me, cx| {
                        let ix = me.log_sel;
                        me.delete_log_file(ix, cx)
                    },
                )),
        )
        .child(
            h_flex()
                .w_full()
                .mt(px(12.))
                .gap(px(9.6))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .justify_center()
                        .child(log_file_picker(app, cx)),
                )
                .child(app.picker(
                    "pick-log-filter",
                    LOG_FILTERS[app.pick_ix("pick-log-filter", 0)],
                    LOG_FILTERS,
                    app.pick_ix("pick-log-filter", 0),
                    115.2,
                    cx,
                    |me, ix, cx| me.set_pick("pick-log-filter", ix, cx),
                )),
        )
        .child(
            div()
                .relative()
                .w_full()
                .mt(px(14.4))
                .h(px(566.4))
                .rounded(px(4.8))
                .bg(ui::c(0x2d2d2d))
                .overflow_hidden()
                .child(body)
                // 滚动条常显：默认 `Scrolling` 模式滚动后 2 秒就淡出，
                // 用户第一眼看到的是「一大块灰板，不知道能滚」。
                .when(!empty, |this| {
                    this.child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&app.log_page_scroll)
                                .id("log-page-bar")
                                .mode(ScrollbarMode::Always),
                        ),
                    )
                }),
        )
        .child(
            div().mt(px(5.6)).child(ui::note(app.log_status.clone())),
        )
        .into_any_element()
}

/// 日志文件下拉。
///
/// 选项来自磁盘实时扫描（`app.log_files`），所以不能走 `picker`（那个要求
/// `&'static [&'static str]`）。没有文件时给一条占位项，避免下拉是空的点不开。
fn log_file_picker(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    if app.log_files.is_empty() {
        return ui::dropdown("（暂无日志文件）")
            .w(px(320.))
            .into_any_element();
    }
    let labels: Vec<gpui::SharedString> = app
        .log_files
        .iter()
        .map(|f| gpui::SharedString::from(f.name.clone()))
        .collect();
    let sel = app.log_sel.min(labels.len().saturating_sub(1));
    let current = labels[sel].clone();
    app.picker_dyn(
        "pick-log-file",
        current,
        labels,
        sel,
        320.,
        cx,
        |me, ix, cx| me.load_log_file(ix, cx),
    )
}

pub fn feedback(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    ui::card()
        .gap(px(0.))
        .child(ui::card_title("诊断报告"))
        .child(
            div().mt(px(10.8)).child(ui::bullet(
                "出问题点这里：一键打包系统环境、程序日志与崩溃记录，发到群里即可远程排查",
            )),
        )
        .child(
            div().mt(px(5.)).child(ui::bullet("全程只读，不改系统设置，生成约 1~2 分钟")),
        )
        .child(
            div().mt(px(12.8)).child(ui::note(
                "补充说明（可选）：描述遇到的现象，比如卡在哪一步、点了什么没反应、什么时候开始的——会写进反馈包，帮我们更快定位。",
            )),
        )
        .child(
            div()
                .w_full()
                .mt(px(6.))
                .child(app.text_input("Feedback.Note", None)),
        )
        .child(
            div().mt(px(13.)).child(
                h_flex()
                    .gap(px(11.2))
                    .child(ui::clickable(
                        if app.diag_busy {
                            ui::btn_outline_dim("正在生成…")
                        } else {
                            ui::btn_outline("生成反馈包")
                        },
                        "fb-diag",
                        cx,
                        |me, cx| me.diag_report(cx),
                    ))
                    .child(ui::clickable(
                        ui::btn_outline("打开报告目录"),
                        "fb-open-dir",
                        cx,
                        |me, cx| {
                            let dir = me.diag_root();
                            me.open_folder(&dir, "诊断报告目录", cx)
                        },
                    )),
            ),
        )
        .child(div().mt(px(10.)).child(ui::note(app.diag_status.clone())))
        .into_any_element()
}

pub fn about(_app: &ConsoleApp, _cx: &Context<ConsoleApp>) -> AnyElement {
    // 版式照官方 shot-about.png：标题在卡片外；卡片内只有「声明」一块，
    // 里面是 3 个带描边的子块。官方这一页正文字号明显小于其他页
    // （同一句 55 字在 595 逻辑宽内排成一行 → 约 11px），所以这里不复用
    // ui::note/bullet 的 12px，单独写一套 11px 行。
    let line = |text: &'static str, color: u32, dot: bool| -> AnyElement {
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.))
            .text_size(px(11.))
            .text_color(rgb(color))
            .when(dot, |d| d.child(div().text_color(ui::c(ui::TEXT_DIM)).child("·")))
            .child(text)
            .into_any_element()
    };
    let sub_block = |title: &'static str, lines: Vec<AnyElement>| -> AnyElement {
        v_flex()
            .w_full()
            .gap(px(0.))
            .px(px(11.))
            .py(px(13.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui::c(ui::BORDER_INNER))
            .bg(ui::c(0x2b2b2b))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::c(ui::TEXT_STRONG))
                    .child(title),
            )
            .children(lines)
            .into_any_element()
    };

    v_flex()
        .w_full()
        .gap(px(14.))
        .child(
            v_flex()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child("关于"),
                )
                .child(ui::note("使用建议、风险提示与版权信息。")),
        )
        .child(
            ui::card()
                .w_full()
                .max_w(px(648.))
                .p(px(14.))
                .gap(px(0.))
                .child(ui::card_title("声明"))
                .child(div().mt(px(8.)).child(sub_block(
                    "分辨率建议",
                    vec![line(
                        "理论支持全分辨率，强烈建议游戏以「窗口化 720p」运行：分辨率过高会拖慢后台捕获与 OCR，影响稳定性",
                        ui::TEXT,
                        true,
                    )],
                )))
                .child(div().mt(px(10.)).child(sub_block(
                    "封号风险",
                    vec![
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(11.))
                            .text_color(ui::c(ui::TEXT))
                            .child(div().text_color(ui::c(ui::TEXT_DIM)).child("·"))
                            .child("仅供学习交流与个人使用；")
                            .child(
                                div()
                                    .text_color(ui::c(ui::WARN))
                                    .child("使用自动化工具存在被官方封号的风险，后果自负，与作者无关"),
                            )
                            .into_any_element(),
                    ],
                )))
                .child(div().mt(px(10.)).child(sub_block(
                    "版权与分发",
                    vec![
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(11.))
                            .text_color(ui::c(ui::TEXT))
                            .child(div().text_color(ui::c(ui::TEXT_DIM)).child("·"))
                            .child("本软件无偿免费，")
                            .child(
                                div()
                                    .text_color(ui::c(ui::WARN))
                                    .child("禁止二次售卖、付费分发"),
                            )
                            .child("，禁止篡改或移除作者信息后重新发布；转载请注明作者 Dabao#1392")
                            .into_any_element(),
                    ],
                ))),
        )
        .into_any_element()
}

pub fn devtools(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    // 版式照官方 shot-settings_dev.png：4 张卡（单步排障 / 训练数据采集 /
    // 可疑帧收集 / 训练帧自动采集），每张卡都是「说明 + 开关 + 参数字段 + 按钮」。
    //
    // 开关与参数都走真配置（FrameDump / Learning 两个 section，字段名与正式版
    // AppConfig.cs 逐字对齐）—— 这些值要传给引擎，不能只记在界面上。
    let row = |label: &'static str,
               value: &'static str,
               btn: &'static str,
               id: &'static str,
               sub: &'static str,
               options: &'static [&'static str],
               values: &'static [i32],
               current: i32,
               apply: fn(&mut AppConfig, i32)|
     -> AnyElement {
        h_flex()
            .gap(px(12.))
            .items_center()
            .child(
                div()
                    .w(px(70.))
                    .text_size(px(12.))
                    .text_color(ui::c(ui::TEXT_MUTED))
                    .child(label),
            )
            .child(app.picker_num(id, value, options, values, current, 130., cx, apply))
            .child(ui::clickable(ui::btn_outline(btn), id, cx, move |me, cx| {
                let dir = me.exe_dir.join(sub);
                me.open_folder(&dir, btn, cx)
            }))
            .into_any_element()
    };

    let cfg = app.cfg(cx);
    let dump_secs = cfg.FrameDump.IntervalMs.max(1000) / 1000;
    let throttle_secs = cfg.Learning.ThrottleSeconds;

    v_flex()
        .w_full()
        .gap(px(16.))
        .child(
            ui::card()
                .gap(px(10.))
                .child(ui::card_title("单步排障（试走一步）"))
                .child(ui::note(
                    "挂机暂停时点一下，让 Bot 只对当前画面做一拍「观察 + 决策」，随后继续保持暂停。用于排查卡在陌生界面时它到底看到了什么。",
                ))
                // 官方这里是一个窄的、不拉伸的按钮，左对齐。
                // 用真点击（不再 opacity 0.45 假装禁用）——按钮现在真的会干活。
                .child(h_flex().child(ui::clickable(
                    ui::btn_outline("试走一步"),
                    "dev-step",
                    cx,
                    |me, cx| me.dev_step(cx),
                ))),
        )
        .child(
            ui::card()
                .gap(px(10.))
                .child(ui::card_title("训练数据采集（存帧）"))
                .child(ui::bullet(
                    "面向开发调试：挂机时按间隔自动保存画面 JPG，积累识别模型训练集，普通用户无需开启",
                ))
                .child(app.switch_row_with(
                    "启用：挂机时按间隔自动保存画面 JPG",
                    "FrameDump.Enabled",
                    cx,
                ))
                .child(row(
                    "存帧间隔",
                    &DUMP_INTERVAL_LABELS[dup_ix(dump_secs)],
                    "打开存帧目录",
                    "dev-frames-dir",
                    "captures",
                    &DUMP_INTERVAL_LABELS,
                    &DUMP_INTERVAL_SECS,
                    dump_secs,
                    |c, v| c.FrameDump.IntervalMs = v * 1000,
                ))
                .child(ui::bullet(
                    "保存到 exe 同级 captures\\日期\\（每张约 100KB，10 秒间隔一晚约 30MB）",
                ))
                .child(ui::bullet(
                    "标注完成后把 yolo26n.onnx + classes.txt 放回 models\\yolo 生效；更改下次挂机生效",
                )),
        )
        .child(
            ui::card()
                .gap(px(10.))
                .child(ui::card_title("可疑帧收集（排障）"))
                .child(ui::bullet(
                    "挂机遇到低置信度 / 判定卡住 / 残留页 B 退回，以及路过主菜单、比赛页、周活动/锦标赛卡片、联赛主页等主要页面时，自动保存当前画面 JPG + 原因说明。只写图片，不改变任何挂机动作。",
                ))
                .child(app.switch_row_with("启用：自动收集可疑帧", "Learning.CollectSuspicious", cx))
                .child(row(
                    "同类节流",
                    &THROTTLE_LABELS[throttle_ix(throttle_secs)],
                    "打开可疑帧目录",
                    "dev-suspect-dir",
                    "data\\suspicious",
                    &THROTTLE_LABELS,
                    &THROTTLE_SECS,
                    throttle_secs,
                    |c, v| c.Learning.ThrottleSeconds = v,
                ))
                .child(ui::bullet(
                    "保存到 exe 同级 data\\suspicious\\日期\\；同类问题按节流间隔去重，避免刷屏。更改下次挂机生效",
                )),
        )
        .child(
            ui::card()
                .gap(px(10.))
                .child(ui::card_title("训练帧自动采集"))
                .child(ui::bullet(
                    "点开始后机器人自己导航到主菜单、比赛页、周活动卡片、锦标赛卡片、我的联赛主页，每页抓一张训练样本，抓完自动停止。手柄占用期间请勿玩游戏。",
                ))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(ui::clickable(
                            ui::btn_outline("开始自动采集"),
                            "dev-collect-start",
                            cx,
                            |me, cx| me.dev_collect_start(cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_outline("立即停止"),
                            "dev-collect-stop",
                            cx,
                            |me, cx| me.dev_collect_stop(cx),
                        )),
                ),
        )
        .into_any_element()
}

/// 尚未移植的页面占位（明确写「待补」而不是空白，避免看起来像 bug）。
pub fn placeholder(mode: NavMode) -> AnyElement {
    ui::card()
        .gap(px(8.))
        .child(ui::card_title(mode.label()))
        .child(ui::note(mode.hint()))
        .child(ui::note("此页尚未移植：导航结构已与正式版一致，面板内容待补。"))
        .into_any_element()
}

/// 一级分区对应的默认页面。
pub fn default_for(section: nav::TopSection) -> NavMode {
    NavMode::section_entry(section)
}
