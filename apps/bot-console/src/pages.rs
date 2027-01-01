//! 中栏各页面 —— 逐页对着正式版截图还原。
//!
//! 每个页面都返回 `AnyElement`，由 `main.rs::render` 按 `NavMode` 分发。
//! 版式常量与颜色全部来自 [`crate::ui`]（截图逐像素量出来的）。

use gpui_ce_kit as gpui;
use gpui::base::{h_flex, v_flex};
use gpui::component::{Icon, Sizable};
use gpui::component::scroll::{ScrollableElement as _, Scrollbar, ScrollbarMode};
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
    let mut left = v_flex().flex_1().min_w(px(0.)).gap(px(6.));
    for card in INTL_CARDS {
        left = left.child(module_card(app, cx, card));
    }
    let mut right = v_flex().flex_1().min_w(px(0.)).gap(px(6.));
    for card in CN_CARDS {
        right = right.child(module_card(app, cx, card));
    }
    // 「工具」是第三组标题
    right = right
        .child(div().h(px(10.)).flex_shrink_0())
        .child(column_title("实用工具"));
    for card in TOOL_CARDS {
        right = right.child(module_card(app, cx, card));
    }

    v_flex()
        .w_full()
        .min_w_0()
        .px(px(20.))
        // hero
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .flex_wrap()
                        .child(div().size(px(7.)).rounded(px(3.5)).bg(ui::c(ui::BLUE_ICON)))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::c(ui::ACCENT))
                                .child("Ebot-r 正式版"),
                        ),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .text_size(px(24.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child("把比赛跑完，剩下的交给它"),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .max_w(px(660.))
                        .text_size(px(12.5))
                        .line_height(px(19.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("进程内手柄代理 + 离线视觉识别 + 后台自动挂机：我的联赛、周活动、晋级之路、AI 天梯、种马培训全自动跑完，游戏窗口无需置顶。"),
                )
                .child(
                    div()
                        .mt(px(8.))
                        .max_w(px(720.))
                        .child(ui::tip_row(
                            "首次准备",
                            ui::Tone::Warn,
                            "首次运行前请先点左侧「环境检测 → 进程代理」或进入「设置 → 手柄与输入」一键投放代理，状态显示「代理已投放」后即可直接开挂。",
                        )),
                )
                .child(
                    h_flex()
                        .mt(px(12.))
                        .gap(px(10.))
                        .flex_wrap()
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
                            ui::btn_hero_outline("手柄代理设置"),
                            "home-pad-setup",
                            cx,
                            |me, cx| me.goto_settings_tab(2, cx),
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
                .min_w_0()
                .mt(px(16.))
                .gap(px(18.))
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(240.))
                        .gap(px(6.))
                        .child(column_title("国际服 · 挂机模块"))
                        .child(left),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(240.))
                        .gap(px(6.))
                        .child(column_title("国服 · 挂机模块"))
                        .child(right),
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
    ModuleCard {
        label: "国服礼包码",
        desc: "按日期可视化勾选礼包码，自动粘贴兑换",
        icon: IconName::Medal,
        goto: NavMode::Game,
        module_id: Some(bot_core::catalog::ids::CN_GIFT_CODE),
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
        .group("home-card")
        .w_full()
        .min_h(px(54.))
        .px(px(12.))
        .py(px(8.))
        .rounded(px(ui::R_MD))
        .bg(ui::c(ui::BG_CARD))
        .border_1()
        .border_color(if active {
            ui::c(ui::ACCENT)
        } else {
            ui::c(ui::BORDER_CARD)
        })
        .flex()
        .items_center()
        .gap(px(12.))
        .cursor_pointer()
        .when(!active, |d| {
            d.hover(|s| {
                s.bg(ui::c(ui::CARD_HOVER))
                    .border_color(ui::c(ui::BTN_BORDER_HOVER))
                    .shadow(ui::shadow_raised())
            })
            .active(|s| s.bg(ui::c(ui::CARD_ACTIVE)).opacity(0.9))
        })
        .when(active, |d| {
            d.bg(ui::c(ui::CARD_ACTIVE))
                .shadow(ui::shadow_raised())
                .active(|s| s.opacity(0.9))
        })
        .child(ui::icon_tile(card.icon))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .child(card.label),
                )
                .child(
                    div()
                        .text_size(px(11.3))
                        .line_height(px(16.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child(card.desc),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_color(ui::c(if active { ui::ACCENT } else { ui::TEXT_DIM }))
                .group_hover("home-card", |s| s.text_color(ui::c(ui::TEXT_STRONG)))
                .child(Icon::new(IconName::ChevronRight).with_size(px(14.))),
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

    let main_card = ui::card()
        .gap(px(0.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(10.))
                .items_center()
                .child(ui::icon_tile(IconName::SlidersHorizontal))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div()
                                        .text_size(px(17.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child("赛前快捷设置"),
                                )
                                .child(ui::badge(label, ui::INFO)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child("开赛前先把画质、分辨率与键位调好"),
                        ),
                ),
        )
        // 三按钮一行（官方 WrapPanel Margin 0,16,0,0；各 Height=32）
        .child(
            h_flex()
                .mt(px(14.))
                .gap(px(10.))
                .flex_wrap()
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
        // 定位路径框
        .child(
            v_flex()
                .mt(px(10.))
                .w_full()
                .gap(px(4.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(ui::R_MD))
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
        .child(
            div()
                .mt(px(12.))
                .child(ui::bullet("一键启动游戏本体，或直接打开游戏自带的设置工具")),
        )
        .child(
            div().mt(px(8.)).child(ui::tip_row(
                "操作提示",
                ui::Tone::Info,
                "先一键启动游戏本体或打开游戏自带 Settings 工具调好画质/无边框窗口与键位；支持自动定位安装目录，未找到时先启动一次游戏再试。",
            )),
        )
        .child(
            div().mt(px(6.)).child(ui::tip_row(
                "启动方式",
                ui::Tone::Accent,
                format!("{label} · {launch_tip}"),
            )),
        );

    let ultrawide_card = ui::card()
        .gap(px(10.))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.))
                .flex_wrap()
                .child(ui::card_title("超宽屏模拟与画面优化"))
                .child(ui::tag_pill(
                    if app.mpo_disabled { "MPO 已禁用" } else { "MPO 默认" },
                    if app.mpo_disabled { ui::Tone::Success } else { ui::Tone::Info },
                )),
        )
        .child(ui::tip_row(
            "组件含义",
            ui::Tone::Info,
            "对应 ETK 超宽屏工具：在普通 16:9 显示器上模拟 21:9 / 32:9 超宽球场视野（自动去边框并居中），同时将游戏进程优先级提升为高。",
        ))
        .child(ui::tip_row(
            "优化提示",
            ui::Tone::Warn,
            "如窗口化比赛有掉帧/微卡顿，可点击「禁用 Windows MPO」减少桌面合成器干扰（生效需重启系统）。",
        ))
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .flex_wrap()
                .items_center()
                .child(ui::clickable(
                    ui::btn_primary_sm("21:9 超宽屏"),
                    "uw-21-9",
                    cx,
                    |me, cx| me.apply_ultrawide(bot_sys::ultrawide::AspectPreset::Ratio21x9, cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("32:9 极宽屏"),
                    "uw-32-9",
                    cx,
                    |me, cx| me.apply_ultrawide(bot_sys::ultrawide::AspectPreset::Ratio32x9, cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("恢复原生全屏"),
                    "uw-native",
                    cx,
                    |me, cx| me.apply_ultrawide(bot_sys::ultrawide::AspectPreset::Native, cx),
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline(if app.mpo_disabled {
                        "还原默认 MPO"
                    } else {
                        "禁用 Windows MPO"
                    }),
                    "uw-mpo",
                    cx,
                    |me, cx| me.toggle_mpo(cx),
                )),
        )
        .when(!app.ultrawide_status.is_empty(), |d| {
            d.child(ui::note(SharedString::from(app.ultrawide_status.clone())))
        });

    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(10.))
        .child(main_card)
        .child(ultrawide_card)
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
    let mod_role = match app.selected_module.as_ref() {
        bot_core::catalog::ids::INTL_LEAGUE => {
            "自动核对比赛难度、购买经验/教练/状态加成道具并循环开赛；支持按场次自动巡检满级换人。"
        }
        bot_core::catalog::ids::INTL_WEEKLY => {
            "自动遍历国际服周活动列表、活动地图与挑战节点，刷满当前活动后自动切换下一个未完成活动。"
        }
        bot_core::catalog::ids::INTL_LADDER => {
            "自动循环 AI 天梯组别比赛冲级，可设定目标组别到达后自动停机，避免无意义空转。"
        }
        bot_core::catalog::ids::INTL_STUD_TRAIN | bot_core::catalog::ids::INTL_STUD_BUY => {
            "支持批量买入 0GP 种马球员，或按筛选条件自动消耗技巧训练卡批量练技能。"
        }
        bot_core::catalog::ids::CN_DAILY => {
            "教练模式 AI 自动单场循环冲分，场次用尽后自动安全停机。"
        }
        bot_core::catalog::ids::CN_WEEKLY => {
            "自动遍历国服周活动（杯赛 / 巡回 / 晋级之路），支持绿勾完赛过滤、晋级包/增能教练择优与开赛结算。"
        }
        bot_core::catalog::ids::CN_MY_LEAGUE => {
            "自动核对难度、购加成道具、开赛与跳过比赛结算弹窗，整赛季全自动跑完。"
        }
        bot_core::catalog::ids::CN_GIFT_CODE => {
            "从礼包码库按日期可视化勾选需要兑换的礼包码，自动进入设置页打开礼包码弹窗并用手柄 Y 粘贴提交。"
        }
        _ => "自动识别当前画面并按所选模块流程推进比赛与结算。",
    };

    let (state_dot, state_text) = if app.runs.pending.is_some() {
        (ui::INFO, "准备中")
    } else { match state {
        bot_core::RunState::Running => (ui::GREEN, "运行中"),
        bot_core::RunState::Starting => (ui::INFO, "启动中"),
        bot_core::RunState::Paused => (ui::WARN, "已暂停"),
        bot_core::RunState::Stopping => (ui::WARN, "停止中"),
        bot_core::RunState::Idle => (ui::DOT_OFF, "待命"),
    }};

    let compact_hotkey = {
        let raw = app.hotkey_label(cx);
        raw.replace("暂停/终止热键 ", "热键 ")
    };

    let module_icon = match app.selected_module.as_ref() {
        bot_core::catalog::ids::INTL_LEAGUE | bot_core::catalog::ids::CN_MY_LEAGUE => {
            IconName::Trophy
        }
        bot_core::catalog::ids::INTL_WEEKLY | bot_core::catalog::ids::CN_WEEKLY => {
            IconName::Calendar
        }
        bot_core::catalog::ids::INTL_LADDER | bot_core::catalog::ids::CN_DAILY => IconName::Swords,
        bot_core::catalog::ids::INTL_STUD_TRAIN | bot_core::catalog::ids::INTL_STUD_BUY => {
            IconName::Users
        }
        bot_core::catalog::ids::INTL_PRE_MATCH | bot_core::catalog::ids::CN_PRE_MATCH => {
            IconName::SlidersHorizontal
        }
        _ => IconName::Medal,
    };

    // 下方设置卡片的外缘对齐操作栏内的首尾按钮。
    const CONTROL_INSET: f32 = 18.;
    let head = ui::card()
        .px(px(CONTROL_INSET))
        .py(px(16.))
        .gap(px(14.))
        .when(state.can_stop(), |d| d.border_t_2().border_color(ui::c(ui::ACCENT)))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(12.))
                .items_center()
                .flex_wrap()
                .child(ui::icon_tile(module_icon))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(180.))
                        .gap(px(3.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(px(17.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(ui::c(ui::TEXT_STRONG))
                                        .child(format!("{}挂机", module.name)),
                                )
                                .child(ui::status_pill(state_dot, state_text)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child(mod_role),
                        ),
                )
                .child(div().flex_shrink_0().child(app.switch_pill(
                    "挂机时静音",
                    "Audio.MuteGame",
                    cx,
                ))),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .flex_wrap()
                .items_center()
                .child(ui::clickable(
                    crate::motion::enter(if app.runs.pending.is_some() { "preparing" } else if state.can_stop() { "running" } else { "ready" },
                        if app.runs.pending.is_some() {
                            ui::btn_outline("取消启动")
                        } else if state.can_stop() {
                            ui::btn_danger("停止挂机")
                        } else {
                            ui::btn_primary("开始挂机")
                        }, 0., 2., 160),
                    "game-start",
                    cx,
                    move |me, cx| {
                        if me.runs.pending.is_some() || state.can_stop() {
                            me.stop(cx);
                        } else {
                            me.start(cx);
                        }
                    },
                ))
                .child(pause_button(state, cx))
                .child(ui::clickable(
                    ui::btn_outline(compact_hotkey),
                    "game-hotkey",
                    cx,
                    |me, cx| me.hotkey_record(false, cx),
                ))
                .child(div().flex_1())
                .child(ui::clickable(
                    ui::btn_danger(if app.diag_busy { "反馈生成中" } else { "一键反馈" }),
                    "game-feedback", cx, |me, cx| me.open_feedback(cx),
                )),
        );

    let mod_open = app.section_expanded("mod-specific", true);
    let common_open = app.section_expanded("mod-common", false);
    let is_league = matches!(app.selected_module.as_ref(),
        bot_core::catalog::ids::INTL_LEAGUE | bot_core::catalog::ids::CN_MY_LEAGUE);
    let league = if is_cn { &cfg.CnMyLeague } else { &cfg.MyLeague };
    let mut mod_summary = app.module_summary_line(cx);
    if is_league {
        if league.OnlyKeyMatches { mod_summary.push_str(" · 只打关键场"); }
        if league.BuyExpBoost { mod_summary.push_str(&format!(" · 经验 {}", league.ExpBoostLevel)); }
        if league.BuyConditionBoost { mod_summary.push_str(&format!(" · 状态 {}", league.ConditionLevel)); }
        if league.BuyCoachBoost { mod_summary.push_str(" · 教练强化"); }
    }
    let common_summary = app.common_summary_line(cx, is_cn);

    let module_settings_card = ui::accordion_card(
        "mod-specific",
        "模块设置",
        mod_summary,
        mod_open,
        cx,
        v_flex().w_full().gap(px(8.)).child(app.module_settings(cx))
            .when(is_league, |d| d.child(app.league_extras(is_cn, cx))),
    );

    let common_settings_card = ui::accordion_card(
        "mod-common",
        "通用设置",
        common_summary,
        common_open,
        cx,
        app.common_bot_settings(cx, is_cn),
    );

    let mut body = v_flex()
        .w_full()
        .min_w_0()
        .px(px(CONTROL_INSET))
        .gap(px(8.))
        .child(module_settings_card);

    if is_league {
        let swap_open = app.section_expanded("mod-swap", false);
        let swap_body = v_flex()
            .w_full()
            .gap(px(8.))
            .child(
                ui::switch_row_layout()
                    .w_full()
                    .flex_wrap()
                    .child(div().flex_shrink_0().child(app.switch_pill(
                        "满级自动换人",
                        if is_cn { "CnSwap.Enabled" } else { "Swap.Enabled" },
                        cx,
                    )))
                    .child(app.picker_num(
                        "pick-swap-every",
                        format!("每 {} 场", league.AutoSwapEveryMatches),
                        crate::SWAP_EVERY_LABELS,
                        &crate::SWAP_EVERY_VALUES,
                        league.AutoSwapEveryMatches,
                        96.,
                        cx,
                        if is_cn { |c, v| c.CnMyLeague.AutoSwapEveryMatches = v } else { |c, v| c.MyLeague.AutoSwapEveryMatches = v },
                    ))
                    .child(ui::clickable(
                        ui::btn_sm_outline("测试换人"),
                        "swap-test-start",
                        cx,
                        move |me, cx| {
                            me.start_module(if is_cn { bot_core::catalog::ids::CN_SWAP_TEST } else { bot_core::catalog::ids::INTL_SWAP_TEST }, cx);
                        },
                    ))
                    .child(div().text_size(px(11.5)).text_color(ui::c(ui::TEXT_MUTED))
                        .child("仅支持色卡，普卡需手动培养")),
            );
        body = body.child(ui::accordion_card(
            "mod-swap",
            "特殊设置",
            if league.AutoSwapMaxLevel { format!("满级换人每 {} 场", league.AutoSwapEveryMatches) } else { "满级自动换人未开启".into() },
            swap_open,
            cx,
            swap_body,
        ));
    }
    body = body.child(common_settings_card);
    // 国服使用提示（默认折叠，点击展开，避免挤占单屏操作区）
    if is_cn {
        let cn_open = app.section_expanded("mod-cn-hints", false);
        body = body.child(ui::accordion_card(
            "mod-cn-hints",
            "国服使用提示",
            "需管理员运行 · 简体中文 · 场次用尽自动停（点击展开 5 条要点）",
            cn_open,
            cx,
            cn_hints_body(),
        ));
    }

    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(12.))
        .child(head)
        .child(ui::divider())
        .child(body)
        .into_any_element()
}

fn cn_hints_body() -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(ui::tip_row("启动顺序", ui::Tone::Info, "先启动国服「实况足球在线」进入主界面或活动页，再点击「开始挂机」。"))
        .child(ui::tip_row("推荐后端", ui::Tone::Success, "默认使用「进程内代理」，完全后台运行、不占真实手柄槽位、不串流前台应用。"))
        .child(ui::tip_row("管理员权限", ui::Tone::Warn, "国服客户端为提权进程，必须以管理员身份运行本软件，否则抓帧与投放会被系统拦截。"))
        .child(ui::tip_row("自动停机", ui::Tone::Accent, "每日场次或活动进度用尽时会自动停止，刷新后直接再次启动即可。"))
        .child(ui::tip_row("排查反馈", ui::Tone::Info, "游戏语言需为简体中文；遇到问题请点「一键反馈」，生成反馈包并检查后发到 QQ 群。"))
        .into_any_element()
}

// MARK: 设置页

/// 设置页：筛选工具栏 + 4 个子页签（防检测 / 画面与性能 / 手柄与输入 / 挂机与日志）。
pub fn settings(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let cfg = app.cfg(cx);
    let query = app.settings_filter_query();
    let only_modified = app.settings_only_modified();
    let filter_active = app.settings_filter_active();
    let content = if filter_active {
        settings_filtered_view(app, &cfg, &query, only_modified, cx)
    } else {
        match app.subtab(NavMode::Settings) {
            0 => detect_card(app, cx),
            1 => display_page(app, cx),
            2 => input_page(app, cx),
            _ => daily_page(app, cx),
        }
    };

    v_flex()
        .w_full()
        .gap(px(12.))
        .child(settings_filter_bar(app, &cfg, &query, only_modified, filter_active, cx))
        .child(content)
        .into_any_element()
}

fn setting_reset_badge(
    cfg: &AppConfig,
    key: &'static str,
    id_prefix: &'static str,
    cx: &Context<ConsoleApp>,
) -> Option<AnyElement> {
    if !crate::settings_tools::is_item_modified(cfg, key) {
        return None;
    }
    Some(
        h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(ui::tag_pill("已修改", ui::Tone::Warn))
            .child(ui::clickable(
                ui::btn_sm_outline("恢复默认"),
                SharedString::from(format!("{id_prefix}-{key}")),
                cx,
                move |me, cx| me.reset_setting_item(key, cx),
            ))
            .into_any_element(),
    )
}

fn setting_reset_compact(
    cfg: &AppConfig,
    key: &'static str,
    id_prefix: &'static str,
    cx: &Context<ConsoleApp>,
) -> Option<AnyElement> {
    if !crate::settings_tools::is_item_modified(cfg, key) {
        return None;
    }
    Some(ui::clickable(
        div()
            .h(px(22.))
            .px(px(7.))
            .rounded(px(ui::R_XS))
            .bg(ui::c(ui::BTN_BG))
            .border_1()
            .border_color(ui::c(ui::BTN_BORDER))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ui::c(ui::WARN))
            .child("恢复默认"),
        SharedString::from(format!("{id_prefix}-{key}")),
        cx,
        move |me, cx| me.reset_setting_item(key, cx),
    ))
}

fn setting_switch_row(
    app: &ConsoleApp,
    cfg: &AppConfig,
    title: &'static str,
    key: &'static str,
    id_prefix: &'static str,
    cx: &Context<ConsoleApp>,
) -> AnyElement {
    let reset = setting_reset_badge(cfg, key, id_prefix, cx);
    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(div().flex_1().min_w_0().child(app.switch_row_with(title, key, cx)))
        .when_some(reset, |d, el| d.child(el))
        .into_any_element()
}

fn settings_filter_bar(
    app: &ConsoleApp,
    cfg: &AppConfig,
    query: &str,
    only_modified: bool,
    filter_active: bool,
    cx: &Context<ConsoleApp>,
) -> AnyElement {
    let modified_total = crate::settings_tools::modified_count(cfg);
    let total_count = crate::settings_tools::all_specs().len();
    let match_count = if filter_active {
        crate::settings_tools::filter_specs(cfg, query, only_modified).len()
    } else {
        total_count
    };
    let display_hit = filter_active && crate::settings_tools::matches_display_info(query, only_modified);
    let only_mod_label = format!("只看已修改 ({modified_total})");

    ui::card()
        .p(px(12.))
        .gap(px(8.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .flex_wrap()
                .child(div().flex_1().min_w(px(200.)).child(app.text_input("Settings.Filter", None)))
                .child(ui::clickable(
                    if only_modified {
                        ui::btn_primary_sm(only_mod_label)
                    } else {
                        ui::btn_sm_outline(only_mod_label)
                    },
                    "settings-only-modified",
                    cx,
                    |me, cx| me.toggle_settings_only_modified(cx),
                ))
                .when(filter_active, |d| {
                    let badge_text = if match_count == 0 && display_hit {
                        "匹配 画面与性能（只读）".to_string()
                    } else {
                        format!("匹配 {match_count} / 共 {total_count} 项")
                    };
                    d.child(ui::tag_pill(badge_text, ui::Tone::Info)).child(ui::clickable(
                        ui::btn_sm_outline("清空筛选"),
                        "settings-clear-filter",
                        cx,
                        |me, cx| me.clear_settings_filter(cx),
                    ))
                }),
        )
        .into_any_element()
}

fn settings_filtered_view(
    app: &ConsoleApp,
    cfg: &AppConfig,
    query: &str,
    only_modified: bool,
    cx: &Context<ConsoleApp>,
) -> AnyElement {
    let hits = crate::settings_tools::filter_specs(cfg, query, only_modified);
    let display_hit = crate::settings_tools::matches_display_info(query, only_modified);

    if hits.is_empty() && !display_hit {
        let trimmed = query.trim();
        let (title, desc, btn_label) = if only_modified && trimmed.is_empty() {
            (
                "当前全部设置均为出厂默认值",
                "修改任意设置项后，这里会自动汇总变更项并支持单项恢复默认。",
                "显示全部设置",
            )
        } else {
            (
                "未找到匹配的设置项",
                "可尝试更换关键词（支持名称、分组、字段路径多词筛选）或清空当前筛选条件。",
                "清空筛选",
            )
        };
        return ui::card()
            .gap(px(10.))
            .child(ui::card_title(title))
            .child(ui::note(desc))
            .child(
                h_flex().child(ui::clickable(
                    ui::btn_sm_outline(btn_label),
                    "settings-empty-clear",
                    cx,
                    |me, cx| me.clear_settings_filter(cx),
                )),
            )
            .into_any_element();
    }

    // 保持原页面与分组顺序，按 (subtab, group) 聚合，自动隐藏空分组。
    let mut groups: Vec<(usize, &'static str, &'static str, Vec<&'static crate::settings_tools::SettingSpec>)> =
        Vec::new();
    for spec in hits {
        if let Some(last) = groups.last_mut() {
            if last.0 == spec.subtab && last.2 == spec.group {
                last.3.push(spec);
                continue;
            }
        }
        groups.push((spec.subtab, spec.tab_label, spec.group, vec![spec]));
    }

    let mut out = v_flex().w_full().gap(px(12.));
    for (subtab, tab_label, group, specs) in groups {
        let mut card = ui::card().gap(px(10.)).child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(ui::card_title(group))
                        .child(ui::tag_pill(tab_label, ui::Tone::Info)),
                )
                .child(ui::clickable(
                    ui::btn_sm_outline("定位页签"),
                    SharedString::from(format!("settings-goto-tab-{subtab}-{group}")),
                    cx,
                    move |me, cx| me.jump_to_setting_tab(subtab, cx),
                )),
        );
        for (ix, spec) in specs.into_iter().enumerate() {
            if ix > 0 {
                card = card.child(ui::divider());
            }
            card = card.child(render_filtered_setting_row(app, cfg, spec, cx));
        }
        out = out.child(card);
    }

    if display_hit {
        out = out.child(display_page(app, cx));
    }

    out.into_any_element()
}

fn render_filtered_setting_row(
    app: &ConsoleApp,
    cfg: &AppConfig,
    spec: &'static crate::settings_tools::SettingSpec,
    cx: &Context<ConsoleApp>,
) -> AnyElement {
    let field_hint = div()
        .text_size(px(10.5))
        .text_color(ui::c(ui::TEXT_DIM))
        .child(spec.field_path);

    if let Some(toggle_key) = spec.toggle_key {
        return v_flex()
            .w_full()
            .gap(px(2.))
            .child(setting_switch_row(app, cfg, spec.label, toggle_key, "reset-flt", cx))
            .child(div().pl(px(52.)).child(field_hint))
            .into_any_element();
    }

    let reset = setting_reset_badge(cfg, spec.key, "reset-flt", cx);
    let label_col = v_flex()
        .flex_1()
        .min_w(px(160.))
        .gap(px(2.))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(ui::c(ui::TEXT))
                .child(spec.label),
        )
        .child(field_hint);

    let control: AnyElement = match spec.key {
        "Hotkey.Primary" => {
            let recording = app.hotkey_capturing();
            let shown = if recording == Some(false) {
                "按键…".to_string()
            } else {
                cfg.Hotkey.display_string()
            };
            h_flex()
                .gap(px(8.))
                .items_center()
                .flex_shrink_0()
                .child(ui::clickable(
                    ui::btn_sm_outline(if recording == Some(false) {
                        "按下目标键…"
                    } else {
                        "点击记录按键"
                    }),
                    "hotkey-record-flt",
                    cx,
                    |me, cx| me.hotkey_record(false, cx),
                ))
                .child(ui::tag_pill(shown, ui::Tone::Accent))
                .into_any_element()
        }
        "Pad.Backend" => app.picker(
            "pick-pad-flt",
            app.pad_backend_label(cx),
            crate::PAD_LABELS,
            match cfg.Pad.Backend {
                bot_core::config::PadBackendKind::XInputProxy => 0,
                bot_core::config::PadBackendKind::Vigem => 1,
            },
            250.,
            cx,
            |me, ix, cx| {
                let b = if ix == 0 {
                    bot_core::config::PadBackendKind::XInputProxy
                } else {
                    bot_core::config::PadBackendKind::Vigem
                };
                me.set_cfg(cx, |c| c.Pad.Backend = b)
            },
        ),
        // 秘密字段在筛选汇总视图中只展示脱敏状态，不暴露明文 URL。
        "Notify.WebhookUrl" => {
            let modified = crate::settings_tools::is_item_modified(cfg, spec.key);
            let subtab = spec.subtab;
            h_flex()
                .gap(px(8.))
                .items_center()
                .flex_shrink_0()
                .child(ui::tag_pill(
                    crate::settings_tools::safe_summary(cfg, spec),
                    if modified { ui::Tone::Success } else { ui::Tone::Info },
                ))
                .child(ui::clickable(
                    ui::btn_sm_outline("前往编辑"),
                    "settings-edit-webhook",
                    cx,
                    move |me, cx| me.jump_to_setting_tab(subtab, cx),
                ))
                .into_any_element()
        }
        "Notify.InstanceName" => app.text_input("Notify.InstanceName", Some(180.)),
        "Notify.MergeMinutes" => h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(app.text_input("Notify.MergeMinutes", Some(72.)))
            .child(ui::note("分钟"))
            .into_any_element(),
        "Notify.DailySendLimit" => h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(app.text_input("Notify.DailySendLimit", Some(72.)))
            .child(ui::note("条/天"))
            .into_any_element(),
        "Notify.SummaryIntervalMinutes" => h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(app.text_input("Notify.SummaryIntervalMinutes", Some(72.)))
            .child(ui::note("分钟"))
            .into_any_element(),
        _ => ui::tag_pill(crate::settings_tools::safe_summary(cfg, spec), ui::Tone::Info)
            .into_any_element(),
    };

    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(10.))
        .items_center()
        .flex_wrap()
        .child(label_col)
        .child(control)
        .when_some(reset, |d, el| d.child(el))
        .into_any_element()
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
    let cfg = app.cfg(cx);
    ui::card()
        .gap(px(10.0))
        .child(ui::card_title("防检测保护"))
        .child(ui::callout_box(
            "安全说明",
            ui::Tone::Info,
            "服务端行为检测防护",
            "封号风险主要源于 7×24 恒定机械节奏等行为特征，与窗口摆放无关；建议保持以下保护项全部开启。",
        ))
        .child(setting_switch_row(
            app,
            &cfg,
            "后台停靠：挂机时把游戏窗口移出屏幕",
            "BackgroundParking.Enabled",
            "reset-detect",
            cx,
        ))
        .child(ui::tip_row(
            "组件含义",
            ui::Tone::Accent,
            "挂机开始时自动将游戏窗口停靠到同 DPI 屏外区域，停止或异常崩溃重启时自动拉回原位，桌面无遮挡。",
        ))
        .child(ui::tip_row(
            "注意",
            ui::Tone::Warn,
            "独占全屏模式无法移出屏幕，请先在游戏设置中切换为「无边框窗口」；国服天梯巅峰赛走鼠标点击会自动跳过停靠。",
        ))
        .child(setting_switch_row(
            app,
            &cfg,
            "拟人节奏：按键时长与间隔对数正态随机化",
            "Timing.HumanPacingEnabled",
            "reset-detect",
            cx,
        ))
        .child(ui::tip_row(
            "组件含义",
            ui::Tone::Success,
            "按真人操作分布随机抖动按键按下时长与间隔，并偶发插入微停顿，消除固定毫秒周期的机器特征。",
        ))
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
        .gap(px(10.))
        .child(ui::card_title("全局热键"))
        .child(ui::tip_row(
            "组件含义",
            ui::Tone::Info,
            "单热键控制挂机启停：运行中第一次按下暂停，第二次按下彻底终止；游戏全屏或前台切到其他软件时同样响应。",
        ))
        .child(setting_switch_row(
            app,
            &cfg,
            "启用全局热键",
            "Hotkey.Enabled",
            "reset-hotkey",
            cx,
        ))
        .child(
            h_flex()
                .gap(px(10.))
                .items_center()
                .flex_wrap()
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
                .child(ui::tag_pill(shown, ui::Tone::Accent))
                .when_some(
                    setting_reset_badge(&cfg, "Hotkey.Primary", "reset-hotkey", cx),
                    |d, el| d.child(el),
                ),
        )
        .child(ui::tip_row(
            "操作提示",
            ui::Tone::Accent,
            "支持键盘任意键与鼠标侧键；暂停后如需恢复挂机，请点击主界面「继续」按钮。",
        ))
        .into_any_element()
}

/// 画面与性能（已收敛：捕获固定走 WGC、OCR 固定走离线 PP-OCRv6 Tiny）。
fn display_page(_app: &ConsoleApp, _cx: &Context<ConsoleApp>) -> AnyElement {
    ui::card()
        .gap(px(10.0))
        .child(ui::card_title("捕获与识别"))
        .child(ui::tip_row(
            "画面捕获",
            ui::Tone::Info,
            "固定采用 Windows WGC 后台窗口捕获，游戏被其他窗口遮挡或移出屏幕时仍可稳定抓帧；建议设为无边框窗口。",
        ))
        .child(ui::tip_row(
            "视觉引擎",
            if crate::vision_client::find_vision_svc().is_some() {
                ui::Tone::Success
            } else {
                ui::Tone::Danger
            },
            if crate::vision_client::find_vision_svc().is_some() {
                "离线 PP-OCRv6 Tiny + YOLO26n（进程内原生推理，单帧约 80~96ms，零子进程、低占用）。"
            } else {
                "未找到离线模型文件，视觉识别将不可用，请重新下载或构建完整版。"
            },
        ))
        .into_any_element()
}

/// 手柄与输入（默认/推荐进程内代理 + 首次使用引导 + 对比色风险与状态框）。
fn input_page(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let cfg = app.cfg(cx);
    let pad = app.pad_backend_label(cx);
    let is_proxy = cfg.Pad.Backend == bot_core::config::PadBackendKind::XInputProxy;

    let (intl_found, intl_ok, intl_path) = app.pad_dir_status_parts(true);
    let (cn_found, cn_ok, cn_path) = app.pad_dir_status_parts(false);
    let exe_status = app.exe_dir_proxy_status();
    let exe_ok = !exe_status.contains("缺失");

    let (steam_status, steam_tone, steam_hint) = match app.env_status().steam_override {
        Some(true) => ("已开启覆盖", ui::Tone::Warn, "如按键失效，在游戏属性 → 控制器中禁用 Steam 输入并重启游戏。"),
        Some(false) => ("未强制开启", ui::Tone::Success, "当前账号未检测到 eFootball 强制开启项，仍可能受 Steam 全局设置影响。"),
        None => ("未知", ui::Tone::Info, "请登录 Steam 后重新检测。"),
    };
    let status_panel = v_flex()
        .w_full()
        .p(px(10.))
        .gap(px(3.))
        .rounded(px(ui::R_MD))
        .bg(ui::c(ui::BG_CODE))
        .border_1()
        .border_color(ui::c(ui::BORDER_INNER))
        .child(ui::status_kv_row(
            "当前后端",
            if is_proxy { "进程内代理" } else { "ViGEmBus" },
            if is_proxy { ui::Tone::Success } else { ui::Tone::Warn },
            "切换后下次开始挂机生效（优先推荐使用进程内代理）",
        ))
        .child(ui::status_kv_row(
            "Steam 输入",
            steam_status,
            steam_tone,
            steam_hint,
        ))
        .child(ui::status_kv_row(
            "代理组件",
            if exe_ok { "已就绪" } else { "缺失" },
            if exe_ok { ui::Tone::Success } else { ui::Tone::Danger },
            exe_status.trim_start_matches("代理组件: ").to_string(),
        ))
        .child(ui::status_kv_row(
            "国际服",
            if intl_ok {
                "代理已投放"
            } else if intl_found {
                "未投放代理"
            } else {
                "未定位目录"
            },
            if intl_ok {
                ui::Tone::Success
            } else if intl_found {
                ui::Tone::Warn
            } else {
                ui::Tone::Danger
            },
            intl_path.unwrap_or_else(|| "未自动找到目录，可先启动一次游戏或点「手动选择目录...」".to_string()),
        ))
        .child(ui::status_kv_row(
            "国服",
            if cn_ok {
                "代理已投放"
            } else if cn_found {
                "未投放代理"
            } else {
                "未定位目录"
            },
            if cn_ok {
                ui::Tone::Success
            } else if cn_found {
                ui::Tone::Warn
            } else {
                ui::Tone::Danger
            },
            cn_path.unwrap_or_else(|| "未自动找到目录，可先启动一次游戏或点「手动选择目录...」".to_string()),
        ));

    v_flex()
        .w_full()
        .gap(px(10.))
        .child(
            ui::card()
                .gap(px(10.))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(ui::card_title("手柄后端"))
                        .child(ui::tag_pill("默认 · 进程内代理", ui::Tone::Success)),
                )
                .child(ui::callout_box(
                    "首次使用必看",
                    ui::Tone::Success,
                    "点击下方「投放代理到游戏目录」，状态显示「代理已投放」即为正常",
                    "首次使用时请先点击「投放代理到游戏目录」按钮，程序会自动定位国服/国际服 Binaries\\Win64 并写入代理文件；当下方对应服显示绿色「代理已投放」即可正常挂机（如游戏已开，请重启一次游戏生效）。",
                ))
                .child(ui::callout_box(
                    "推荐 · 默认",
                    ui::Tone::Info,
                    "进程内代理（DLL 文件投放方案 · 请知悉并自愿承担风险）",
                    "实现方式为向游戏目录投放 xinput1_3.dll / xinput1_4.dll 代理文件：不创建系统虚拟设备、不占 XInput 槽位、按键仅在目标游戏进程内生效，前台办公/玩其他游戏完全互不干扰。因涉及游戏目录 DLL 文件投放，请知悉原理并自愿承担相关风险；不用时可随时点「撤回代理」一键清除。",
                ))
                .child(ui::callout_box(
                    "不推荐 · 仅备选",
                    ui::Tone::Danger,
                    "ViGEmBus 虚拟手柄（前台模式 · 系统级输入）",
                    "ViGEm 直连或代理回退时会校验玩家 1，并让游戏保持可见。请保持游戏在前台，避免其他应用收到按键。实体手柄占位时可先拔掉，或开启下方选项（需要管理员权限，停止后自动恢复）。",
                ))
                .child(
                    h_flex()
                        .gap(px(12.))
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .w(px(58.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child("手柄后端"),
                        )
                        .child(app.picker(
                            "pick-pad-page",
                            pad.clone(),
                            crate::PAD_LABELS,
                            match cfg.Pad.Backend {
                                bot_core::config::PadBackendKind::XInputProxy => 0,
                                bot_core::config::PadBackendKind::Vigem => 1,
                            },
                            280.,
                            cx,
                            |me, ix, cx| {
                                let b = if ix == 0 {
                                    bot_core::config::PadBackendKind::XInputProxy
                                } else {
                                    bot_core::config::PadBackendKind::Vigem
                                };
                                me.set_cfg(cx, |c| c.Pad.Backend = b)
                            },
                        ))
                        .when_some(
                            setting_reset_badge(&cfg, "Pad.Backend", "reset-input", cx),
                            |d, el| d.child(el),
                        ),
                )
                .child(setting_switch_row(
                    app,
                    &cfg,
                    "ViGEm 争用玩家 1 时临时禁用实体手柄",
                    "Pad.VigemHidePhysical",
                    "reset-input",
                    cx,
                ))
                .child(status_panel)
                .child(
                    h_flex()
                        .gap(px(10.))
                        .flex_wrap()
                        .items_center()
                        .child(ui::clickable(
                            ui::btn_primary("投放代理到游戏目录"),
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
                            ui::btn_outline("Steam 游戏属性"),
                            "pad-steam-properties",
                            cx,
                            |me, _| me.shell_bg("Steam 游戏属性", || {
                                let id = bot_sys::gamepath::INTL_STEAM_APP_ID;
                                bot_sys::shell::open_uri(&format!("steam://gameproperties/{id}"))
                                    .map(|_| "请在「控制器」中检查 Steam 输入覆盖，修改后重启游戏".into())
                            }),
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
                )
                .child(if app.pad_status_text().is_empty() {
                    ui::tip_row(
                        "操作反馈",
                        ui::Tone::Accent,
                        "点击上方按钮后，投放/撤回/检测结果会实时显示在这里，同时同步刷新左栏「环境检测」。",
                    )
                    .into_any_element()
                } else if app.pad_status_is_bad() {
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(ui::tip_row("执行异常", ui::Tone::Danger, SharedString::from(app.pad_status_text())))
                        .child(app.error_help(cx))
                        .into_any_element()
                } else {
                    ui::tip_row("执行结果", ui::Tone::Success, SharedString::from(app.pad_status_text()))
                        .into_any_element()
                }),
        )
        .into_any_element()
}

/// 挂机与日志。
fn daily_page(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let cfg = app.cfg(cx);
    let hairline = || -> Div {
        div()
            .mt(px(16.6))
            .h(px(0.8))
            .w_full()
            .flex_shrink_0()
            .bg(ui::c(ui::HAIRLINE))
    };
    // 标签 + 可编辑输入框（key 见 `text_fields::SPECS`），已修改时附带单项恢复默认
    let field = |label: &'static str, key: &'static str| -> AnyElement {
        let reset = setting_reset_compact(&cfg, key, "reset-daily", cx);
        gpui::base::v_flex()
            .gap(px(5.6))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(13.))
                            .text_color(ui::c(ui::TEXT))
                            .child(label),
                    )
                    .when_some(reset, |d, el| d.child(el)),
            )
            .child(app.text_input(key, None))
            .into_any_element()
    };
    let pill_item = |label: &'static str, key: &'static str| -> AnyElement {
        let reset = setting_reset_compact(&cfg, key, "reset-daily", cx);
        h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(app.switch_pill(label, key, cx))
            .when_some(reset, |d, el| d.child(el))
            .into_any_element()
    };
    let num_item = |label: &'static str, key: &'static str| -> AnyElement {
        let reset = setting_reset_compact(&cfg, key, "reset-daily", cx);
        h_flex()
            .gap(px(6.))
            .items_center()
            .flex_shrink_0()
            .child(ui::note(label))
            .child(app.text_input(key, Some(59.)))
            .when_some(reset, |d, el| d.child(el))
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
                        .flex_wrap()
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .flex_shrink_0()
                                .child(div().flex_shrink_0().child(app.switch_row_with(
                                    "全部流程完毕后自动关闭程序",
                                    "AutoCloseWhenDone",
                                    cx,
                                )))
                                .when_some(
                                    setting_reset_compact(&cfg, "AutoCloseWhenDone", "reset-daily", cx),
                                    |d, el| d.child(el),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .flex_shrink_0()
                                .child(div().flex_shrink_0().child(app.switch_row_with(
                                    "完成后自动关闭游戏",
                                    "CloseGameOnComplete",
                                    cx,
                                )))
                                .when_some(
                                    setting_reset_compact(&cfg, "CloseGameOnComplete", "reset-daily", cx),
                                    |d, el| d.child(el),
                                ),
                        ),
                )
                .child(ui::tip_row(
                    "电源收尾动作",
                    ui::Tone::Info,
                    "如需刷完后自动休眠或 60 秒倒计时关机，可在 data-beta/config.json 中将 PostCompletePowerAction 设为 \"sleep\" 或 \"shutdown\"（默认 \"none\" 不操作）。",
                )),
        )
        .child(
            ui::card()
                .gap(px(0.))
                .child(ui::card_title("消息通知"))
                .child(ui::tip_row(
                    "组件含义",
                    ui::Tone::Info,
                    "挂机事件（完赛 / 满级 / 异常 / 警告 / 摘要）可实时推送到微信、企微、飞书或钉钉；留空不发送，改动下次开始挂机生效。",
                ))
                .child(div().mt(px(6.)).child(ui::tip_row(
                    "格式适配",
                    ui::Tone::Accent,
                    "支持 GET 占位（{msg} 或 {title}/{body}/{instance}，适配 Server酱 / PushPlus）；无占位符默认 POST JSON（飞书 / 钉钉）；企微地址自动转企微格式。",
                )))
                .child(div().mt(px(6.)).child(ui::tip_row(
                    "额度控制",
                    ui::Tone::Warn,
                    "免费推送通道通常有每日条数上限（如 Server酱免费版 5 条/天），可通过下方「合并分钟」与「每日上限」避免配额耗尽。",
                )))
                .child(
                    h_flex()
                        .w_full()
                        .mt(px(12.0))
                        .gap(px(12.8))
                        .items_end()
                        .child(div().flex_1().min_w(px(0.)).child(field("Webhook URL", "Notify.WebhookUrl")))
                        .child(div().w(px(176.)).flex_shrink_0().child(field("实例名", "Notify.InstanceName"))),
                )
                .child(
                    div().mt(px(13.0)).child(
                        h_flex()
                            .gap(px(18.))
                            .flex_wrap()
                            .child(pill_item("正常停止时通知", "Notify.OnStop"))
                            .child(pill_item("异常停止时通知", "Notify.OnError")),
                    ),
                )
                .child(
                    div().mt(px(12.2)).child(
                        h_flex()
                            .gap(px(18.))
                            .flex_wrap()
                            .child(pill_item("比赛完成推送", "Notify.OnMatchDone"))
                            .child(pill_item("球员满级推送", "Notify.OnMaxLevel"))
                            .child(pill_item("警告/错误日志推送", "Notify.OnWarnLog"))
                            .child(pill_item("运行中定时摘要", "Notify.OnRunningSummary")),
                    ),
                )
                .child(
                    div().mt(px(14.2)).child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .flex_wrap()
                            .child(num_item("合并分钟", "Notify.MergeMinutes"))
                            .child(num_item("每日上限", "Notify.DailySendLimit"))
                            .child(num_item("摘要间隔分钟", "Notify.SummaryIntervalMinutes")),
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
                .child(div().mt(px(12.6)).child(setting_switch_row(
                    app,
                    &cfg,
                    "影子模式（不实际按键，只记录「本来会按什么」）",
                    "DryRun",
                    "reset-daily",
                    cx,
                )))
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
                    .rounded(px(ui::R_MD))
                    .bg(ui::c(ui::BLOCK_BG))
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
                        .child(block("当前版本", crate::APP_VERSION, ui::INFO))
                        .child(block("GitHub 仓库", bot_sys::update::DEFAULT_REPOSITORY, ui::TEXT)),
                )
                .child(
                    gpui::base::v_flex()
                        .w_full()
                        .mt(px(8.8))
                        .h(px(48.8))
                        .rounded(px(ui::R_MD))
                        .bg(ui::c(ui::BLOCK_BG))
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
                .child(div().mt(px(8.)).child(ui::note("程序更新需手动确认，检查更新时自动同步 OCR 词表。")))
                .child(div().mt(px(4.)).child(ui::note(app.hotfix_status.clone())))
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
                .when(app.update_failed(), |el| el.child(app.error_help(cx)))
                .into_any_element()
        }
        _ => ui::card()
            .gap(px(10.))
            .child(ui::card_title("更新日志"))
            .child(ui::note(app.pending_update.as_ref().and_then(|info| info.body.clone())
                .unwrap_or_else(|| "点击顶栏版本号查看更新详情和 GitHub 发布记录。".into())))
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

/// 正式版内置的服务器清单（与 `Core/System/efootball-servers.json` 逐条对齐）。
fn network_ingame_monitor(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let snap = &app.ingame_snap;
    let npcap_ok = snap.using_npcap || bot_sys::npcap::is_npcap_available();
    let hud_on = app.hud_overlay.is_visible();

    let fmt_ms = |v: i32| -> String {
        if v < 0 {
            "—".into()
        } else {
            format!("{v} ms")
        }
    };
    let tile = |label: SharedString, val: String, accent: u32| -> AnyElement {
        v_flex()
            .flex_1()
            .min_w(px(120.))
            .p(px(12.))
            .rounded(px(ui::R_MD))
            .bg(ui::c(ui::BG_TILE))
            .border_1()
            .border_color(ui::c(ui::BORDER_INNER))
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(ui::c(ui::TEXT_MUTED))
                    .child(label),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(18.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ui::c(accent))
                    .child(val),
            )
            .into_any_element()
    };

    let cur_color = if snap.delay_ms < 0 {
        ui::TEXT_STRONG
    } else if snap.delay_ms <= 60 {
        ui::GREEN
    } else if snap.delay_ms <= 120 {
        ui::WARN
    } else {
        ui::DANGER
    };

    let delay_label = if snap.delay_source.is_empty() {
        SharedString::from("当前延迟")
    } else {
        SharedString::from(format!("延迟（{}）", snap.delay_source))
    };

    let loss_str = if snap.loss_pct < 0.0 {
        "—".to_string()
    } else {
        format!("{:.1}%", snap.loss_pct)
    };
    let loss_color = if snap.loss_pct < 0.0 {
        ui::TEXT_STRONG
    } else if snap.loss_pct < 1.0 {
        ui::GREEN
    } else if snap.loss_pct < 5.0 {
        ui::WARN
    } else {
        ui::DANGER
    };

    let pps_str = if snap.up_pps + snap.down_pps > 0 {
        format!("↑{} / ↓{}", snap.up_pps, snap.down_pps)
    } else {
        "—".to_string()
    };

    // 最近 40 次采样的延迟柱状条
    let mut bars = h_flex().w_full().h(px(48.)).gap(px(2.5)).items_end();
    for &ms in &snap.curve {
        let (h, col) = if ms >= 0 {
            let ratio = (ms as f32 / 180.0).clamp(0.15, 1.0);
            let c = if ms <= 60 {
                ui::GREEN
            } else if ms <= 120 {
                ui::WARN
            } else {
                ui::DANGER
            };
            (44.0 * ratio, c)
        } else {
            (6.0, ui::DANGER)
        };
        bars = bars.child(div().flex_1().h(px(h)).rounded(px(2.)).bg(ui::c(col)));
    }

    let status_text = if !app.ingame_running {
        "未启动监控；点击「启动监控」自动开启 Npcap 抓包（或系统连接表回落）并弹出置顶透明悬浮窗。".to_string()
    } else {
        let mut s = format!("{} · 对端 {} · 归属 {}", snap.state, snap.remote, snap.region);
        if snap.bars_estimate > 0.0 {
            s.push_str(&format!(" · 估算 ≈{:.1} 格", snap.bars_estimate));
        }
        if snap.up_kbps + snap.down_kbps > 0 {
            s.push_str(&format!(" · ↑{}/↓{} kbps", snap.up_kbps, snap.down_kbps));
        }
        s
    };

    let mut recent_list = v_flex().w_full().gap(px(5.));
    if app.ingame_recent.is_empty() {
        recent_list = recent_list.child(ui::note(
            "还没有结束的对局。打完一场（对手切换或流量停止 8 秒）会自动生成网络评级小结。",
        ));
    } else {
        for m in &app.ingame_recent {
            let bar_col = match m.grade.as_str() {
                "优秀" | "良好" => ui::GREEN,
                "一般" => ui::WARN,
                _ => ui::DANGER,
            };
            recent_list = recent_list.child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .w(px(3.))
                            .h(px(14.))
                            .rounded(px(ui::R_FULL))
                            .bg(ui::c(bar_col))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(ui::c(ui::TEXT))
                            .truncate()
                            .child(m.line.clone()),
                    ),
            );
        }
    }

    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(10.))
        .child(
            ui::card()
                .gap(px(10.))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(ui::card_title("游戏内连接监控"))
                        .child(ui::badge(
                            if npcap_ok { "Npcap 就绪" } else { "连接表回落" },
                            if npcap_ok { ui::GREEN } else { ui::WARN },
                        ))
                        .child(div().flex_1().min_w(px(8.)))
                        .child(ui::clickable(
                            if app.ingame_running {
                                ui::btn_danger("停止监控")
                            } else {
                                ui::btn_primary("启动监控")
                            },
                            "net-ingame-toggle",
                            cx,
                            |me, cx| me.ingame_toggle(cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_sm_outline(if hud_on { "隐藏悬浮窗" } else { "显示悬浮窗" }),
                            "net-ingame-hud",
                            cx,
                            |me, cx| me.ingame_toggle_overlay(cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_sm_outline("一键切无边框全屏"),
                            "net-ingame-borderless",
                            cx,
                            |me, cx| me.ingame_force_borderless(cx),
                        )),
                )
                .child(ui::note(SharedString::from(status_text)))
                .when(!snap.note.is_empty() && app.ingame_running, |d| {
                    d.child(ui::warn(SharedString::from(snap.note.clone())))
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.))
                        .flex_wrap()
                        .child(tile(delay_label, fmt_ms(snap.delay_ms), cur_color))
                        .child(tile(
                            SharedString::from("均值 / 抖动"),
                            format!("{} / {}", fmt_ms(snap.avg_ms), fmt_ms(snap.jitter_ms)),
                            ui::INFO,
                        ))
                        .child(tile(SharedString::from("丢包率"), loss_str, loss_color))
                        .child(tile(SharedString::from("上下行 pps"), pps_str, ui::TEXT_STRONG)),
                )
                .child(
                    v_flex()
                        .w_full()
                        .p(px(10.))
                        .rounded(px(ui::R_MD))
                        .bg(ui::c(ui::BG_CODE))
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .w_full()
                                .justify_between()
                                .child(ui::note("最近 40 秒延迟波动（绿 ≤60ms · 黄 ≤120ms · 红 >120ms）"))
                                .when(!snap.direction.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(11.))
                                            .text_color(ui::c(ui::ACCENT))
                                            .child(format!("双向: {}", snap.direction)),
                                    )
                                }),
                        )
                        .child(if snap.curve.is_empty() {
                            div()
                                .h(px(48.))
                                .flex()
                                .items_center()
                                .text_size(px(11.5))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .child("暂无采样数据（启动监控并进入对局后自动绘制）")
                                .into_any_element()
                        } else {
                            bars.into_any_element()
                        }),
                ),
        )
        .child(
            ui::card()
                .gap(px(8.))
                .child(ui::card_title("最近对局网络评级"))
                .child(recent_list),
        )
        .into_any_element()
}

fn network_match_route(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    let p2p_line = format!(
        "当前规则：UDP {} · TCP {} · 游戏路径：{}",
        if app.route_p2p.udp_rule { "已开启" } else { "未开启" },
        if app.route_p2p.tcp_rule { "已开启" } else { "未开启" },
        app.route_p2p
            .game_exe
            .as_deref()
            .unwrap_or("未定位（点右侧刷新）"),
    );
    let hosts_line = match app.route_hosts.active_ip.as_deref() {
        Some(ip) => format!("当前更新服优选 IP：{ip}（已写入系统 hosts）"),
        None => "当前未写入 hosts 更新服优选规则（使用系统默认 DNS 解析）".to_string(),
    };

    v_flex()
        .w_full()
        .gap(px(12.))
        .child(
            ui::card()
                .gap(px(8.))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .child(ui::card_title("强制 P2P（Windows 防火墙策略）"))
                        .child(div().flex_1())
                        .child(ui::clickable(
                            ui::btn_sm_outline("刷新状态"),
                            "route-refresh",
                            cx,
                            |me, cx| me.route_refresh(cx),
                        )),
                )
                .child(ui::note(
                    "通过 Windows 防火墙出站规则屏蔽 eFootball 服务器中继端口（UDP 5521/10000/30000/50000），引导对战走直连 P2P；需管理员权限，使用加速器时请勿开启。",
                ))
                .child(ui::note(SharedString::from(p2p_line)))
                .child(ui::clickable(
                    ui::switch_row(
                        "同时屏蔽 TCP 服务器模式（端口 30000-35000, 5736）",
                        app.route_block_tcp,
                        "route-tcp-sw",
                    ),
                    "route-tcp-toggle",
                    cx,
                    |me, cx| me.route_toggle_tcp(cx),
                ))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(ui::clickable(
                            ui::btn_primary("开启强制 P2P"),
                            "route-p2p-on",
                            cx,
                            |me, cx| me.route_p2p_action(true, cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_outline("关闭强制 P2P"),
                            "route-p2p-off",
                            cx,
                            |me, cx| me.route_p2p_action(false, cx),
                        )),
                ),
        )
        .child(
            ui::card()
                .gap(px(8.))
                .child(ui::card_title("更新服测速加速（CloudFront Hosts 优选）"))
                .child(ui::note(
                    "探测 d1ln4m3c7n87ju.cloudfront.net 所有可用节点，自动选出 TCP 443 延迟最低的 IP 写入系统 hosts 并刷新 DNS，加速游戏内数据更新下载（自动备份原 hosts）。",
                ))
                .child(ui::note(SharedString::from(hosts_line)))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(ui::clickable(
                            ui::btn_primary("测速优选并写入 hosts"),
                            "route-hosts-opt",
                            cx,
                            |me, cx| me.route_hosts_action(true, cx),
                        ))
                        .child(ui::clickable(
                            ui::btn_outline("还原 hosts"),
                            "route-hosts-restore",
                            cx,
                            |me, cx| me.route_hosts_action(false, cx),
                        )),
                ),
        )
        .when(!app.route_status.is_empty(), |this| {
            this.child(ui::card().child(if app.route_status_bad {
                ui::warn(SharedString::from(app.route_status.clone())).into_any_element()
            } else {
                ui::bullet_info(SharedString::from(app.route_status.clone())).into_any_element()
            }))
        })
        .into_any_element()
}

pub fn network(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> AnyElement {
    match app.subtab(NavMode::Network) {
        1 => return network_ingame_monitor(app, cx),
        2 => return network_match_route(app, cx),
        _ => {}
    }

    // 官方列偏移（物理，卡片内左边界 x=290）：名称 10 / IP 397 / 类型 707 / 延迟 934；
    // 折算逻辑 = 物理 ÷ 1.25 → 8 / 317.6 / 565.6 / 747.2；行高 34 物理 = 27.2 逻辑。
    const COL_IP: f32 = 317.6;
    const COL_KIND: f32 = 565.6;
    const COL_LAT: f32 = 747.2;

    let max_ms_filter = app
        .ui_text_of("Net.MaxLatencyMs", "")
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0);
    let kw_filter = app.ui_text_of("Net.Filter", "").trim().to_ascii_lowercase();

    let all_rows = app.net_all_rows();
    // 先筛选并按点击表头排序
    let mut visible: Vec<(usize, &String, &String, &String, Option<u32>)> = Vec::new();
    for (ix, (name, ip, kind)) in all_rows.iter().enumerate() {
        let lat = app.net_latency.get(ix).copied().flatten();
        if let Some(limit) = max_ms_filter {
            match lat {
                Some(ms) if ms <= limit => {}
                _ => continue,
            }
        }
        if !kw_filter.is_empty() {
            let hay = format!("{name} {ip} {kind}").to_ascii_lowercase();
            if !hay.contains(&kw_filter) {
                continue;
            }
        }
        visible.push((ix, name, ip, kind, lat));
    }
    visible.sort_by(|a, b| {
        let ord = match app.net_sort_col {
            0 => a.1.cmp(b.1),
            1 => a.2.cmp(b.2),
            2 => a.3.cmp(b.3),
            _ => {
                let ka = a.4.unwrap_or(u32::MAX);
                let kb = b.4.unwrap_or(u32::MAX);
                ka.cmp(&kb)
            }
        };
        if app.net_sort_asc { ord } else { ord.reverse() }
    });

    let mut rows = v_flex().w_full();
    let shown_count = visible.len();
    for (ix, name, ip, kind, lat) in visible {
        let (dot, text) = match lat {
            Some(ms) if ms < 60 => (ui::GREEN, format!("{ms} ms")),
            Some(ms) if ms < 150 => (ui::WARN, format!("{ms} ms")),
            Some(ms) => (ui::DANGER, format!("{ms} ms")),
            None => (ui::DOT_OFF, "—".to_string()),
        };
        let selected = app.net_selected == Some(ix);
        let name_owned = name.clone();
        let ip_owned = ip.clone();
        let kind_owned = kind.clone();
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
                        .text_color(ui::c(text_color))
                        .child(name_owned),
                )
                .child(
                    div()
                        .w(px(COL_KIND - COL_IP))
                        .flex_shrink_0()
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child(ip_owned),
                )
                .child(
                    div()
                        .w(px(COL_LAT - COL_KIND))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child(kind_owned),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(dot)))
                        .child(
                            div()
                                .font_family("Consolas")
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

    let sort_hdr = |col: usize, w: f32, title: &'static str| -> AnyElement {
        let arrow = if app.net_sort_col == col {
            if app.net_sort_asc { " ▲" } else { " ▼" }
        } else {
            ""
        };
        let label = format!("{title}{arrow}");
        let color = if app.net_sort_col == col {
            ui::TEXT_STRONG
        } else {
            ui::TEXT_MUTED
        };
        ui::clickable(
            div()
                .w(px(w))
                .h(px(27.2))
                .flex()
                .items_center()
                .flex_shrink_0()
                .text_size(px(11.5))
                .font_weight(if app.net_sort_col == col {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(ui::c(color))
                .child(label),
            format!("net-sort-{col}"),
            cx,
            move |me, cx| me.toggle_net_sort(col, cx),
        )
    };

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
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(ui::DANGER)))
                .child(ui::note("高"))
                .child(div().size(px(5.6)).rounded(px(2.8)).bg(ui::c(ui::DOT_OFF)))
                .child(ui::note("无响应")),
        )
        .child(
            h_flex()
                .w_full()
                .h(px(27.2))
                .items_center()
                .bg(ui::c(ui::TABLE_HEAD))
                .child(sort_hdr(0, COL_IP, "名称"))
                .child(sort_hdr(1, COL_KIND - COL_IP, "IP"))
                .child(sort_hdr(2, COL_LAT - COL_KIND, "类型"))
                .child(sort_hdr(3, 180., "延迟")),
        )
        // 155 台完整清单：固定高度可滚动
        .child(
            div()
                .id("net-rows-scroll")
                .w_full()
                .h(px(408.))
                .overflow_y_scrollbar()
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
            if shown_count < total {
                format!("显示 {shown_count}/{total} · 已测 {tested}/{total} · 可达 {reachable}{measuring}")
            } else {
                format!("已测 {tested}/{total} · 可达 {reachable}{measuring}")
            }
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
                                    .rounded(px(ui::R_FULL))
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
                .rounded(px(ui::R_MD))
                .bg(ui::c(ui::LOG_BG))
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
        .child(ui::card_title("一键反馈"))
        .child(div().mt(px(10.)).child(ui::note(
            "在独立窗口填写问题说明，默认附带近期异常截图和可疑帧，可手动关闭。生成时可置顶或最小化窗口，挂机不受影响。",
        )))
        .child(div().mt(px(13.)).child(h_flex().gap(px(10.))
            .child(ui::clickable(ui::btn_primary(if app.diag_busy { "查看生成进度" } else { "打开反馈窗口" }),
                "fb-diag", cx, |me,cx| me.open_feedback(cx)))
            .child(ui::clickable(ui::btn_outline("打开报告目录"), "fb-open-dir", cx, |me,cx| {
                let dir = me.diag_root();
                me.open_folder(&dir, "诊断报告目录", cx)
            }))))
        .child(div().mt(px(10.)).child(ui::note(app.diag_status.clone())))
        .when(!app.diag_status.starts_with("生成失败"), |el| {
            el.child(div().mt(px(10.)).child(ui::note(
                "定时存帧不会自动打包。分享前请检查日志和截图中的个人信息。",
            )))
            .child(ui::clickable(
                ui::btn_sm_outline("开发者选项"), "feedback-dev", cx,
                |me, cx| me.goto(NavMode::DevTools, cx),
            ))
        })
        .when(app.diag_status.starts_with("生成失败"), |el| el.child(app.error_help(cx)))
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
            .rounded(px(ui::R_MD))
            .border_1()
            .border_color(ui::c(ui::BORDER_INNER))
            .bg(ui::c(ui::SUB_BLOCK))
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
                    "挂机时按间隔保存游戏画面 JPG，帮助复现识别问题。反馈时请另附相关截图，排查完可关闭。",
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
                .child(
                    h_flex().w_full().items_center().justify_between()
                        .child(ui::card_title("可疑帧收集（排障）"))
                        .child(ui::clickable(
                            ui::btn_sm_outline("前往反馈"), "dev-feedback", cx,
                            |me, cx| me.goto(NavMode::Feedback, cx),
                        )),
                )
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
