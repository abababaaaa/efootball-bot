//! 外壳：顶部标题栏 + 左栏（导航区 / 环境检测区 / 主题与外观）。
//!
//! 版式全部按正式版截图逐像素还原（1575×975 物理 ÷ 1.25 = 逻辑）：
//!
//! ```text
//!   顶栏 h=51，横跨整个窗口，底部 1px #333333
//!     ├ logo 蓝块 26.4×26.4 @ x=15 ─ eFootball 挂机助手 / 自动化控制台
//!     ├ 3 个页签（首页 / 挂机 / 设置），左对齐到 x≈198（紧跟左栏右缘）
//!     └ 右侧 − □ ✕ 三个窗控，各 46 宽
//!   左栏 w=195，bg #111111，右侧 1px #333333
//!     ├ 导航区：小标题（设置 / 游戏模块，首页没有）+ 按钮列表
//!     │    选中项 bg #202020 + 左侧 3.2 宽 #2563eb 竖条
//!     ├ 分隔线 #4b4b4b
//!     ├ 环境检测：4 个圆点状态项 + 「重新检测」
//!     └ 主题与外观（固定在最底，上方 1px 分隔线）
//! ```

use gpui_ce_kit as gpui;
use gpui::base::{h_flex, v_flex};
use gpui::component::scroll::ScrollableElement as _;
use gpui::component::{Icon, Sizable};
use gpui::assets::IconName;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, Window, WindowControlArea, div, px, rgb,
};

use bot_core::ServerRegion;
use crate::nav::{self, NavMode, RailTarget, TopSection};
use crate::ui;
use crate::ConsoleApp;

/// 内嵌的 `Ebot-r` 应用图标（128×128 透明圆角 PNG，全局缓存一次解码）。
fn app_logo_image() -> std::sync::Arc<gpui::Image> {
    static LOGO: std::sync::OnceLock<std::sync::Arc<gpui::Image>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        std::sync::Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../assets/app_icon.png").to_vec(),
        ))
    })
    .clone()
}

/// 顶栏高 51 + 左栏宽 195 的出处见 [`ui`] 模块文档。
pub fn render_top_bar(
    app: &ConsoleApp,
    _window: &mut Window,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let current_section = app.mode().section();

    // 3 个一级页签：Arke 风格凹槽分段胶囊（外框 BG_CODE + 选中项抬升 BG_CARD 描边）
    let mut tabs = h_flex()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(ui::R_MD))
        .bg(ui::c(ui::BG_CODE))
        .border_1()
        .border_color(ui::c(ui::BORDER_LINE))
        .items_center();
    for section in TopSection::ALL {
        let weak = cx.weak_entity();
        let active = section == current_section;
        tabs = tabs.child(
            div()
                .id(SharedString::from(format!("top-tab-{section:?}")))
                .h(px(26.))
                .px(px(14.))
                .rounded(px(ui::R_SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(12.5))
                .when(active, |d| {
                    d.bg(ui::c(ui::BG_CARD))
                        .border_1()
                        .border_color(ui::c(ui::BORDER_CARD))
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |d| {
                    d.text_color(ui::c(ui::TEXT_MUTED))
                        .hover(|s| s.bg(ui::ca(ui::WASH)).text_color(ui::c(ui::TEXT)))
                })
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.goto_section(section, cx));
                })
                .child(section.label()),
        );
    }

    // Argus 风格顶栏实时状态胶囊（当前服 + 引擎状态）
    let run_state = app.runtime.snapshot().state;
    let (dot_hex, state_label) = match run_state {
        bot_core::RunState::Running => (ui::GREEN, "运行中"),
        bot_core::RunState::Starting => (ui::INFO, "启动中"),
        bot_core::RunState::Paused => (ui::WARN, "已暂停"),
        bot_core::RunState::Stopping => (ui::WARN, "停止中"),
        bot_core::RunState::Idle => (ui::DOT_OFF, "待命"),
    };
    let region_label = match app.region() {
        ServerRegion::Intl => "国际服",
        ServerRegion::Cn => "国服",
    };

    h_flex()
        .w_full()
        .h(px(ui::TOPBAR_H))
        .flex_shrink_0()
        .bg(ui::c(ui::BG_APP))
        .border_b_1()
        .border_color(ui::c(ui::BORDER_LINE))
        .items_center()
        // 无边框窗口靠平台拖拽区移动。
        // 注意：`WindowControlArea` 注册的是**窗口控制 hitbox**，优先级高于同一层的
        // 普通点击 hitbox —— 把它挂在整条顶栏上，会把三个一级页签和右端窗控一起吃掉
        // （实测：页签点不动、最小化/关闭也点不动）。所以只挂在没有可点元素的空白处：
        // 左段 logo/标题区 + 中间弹性空白。
        // 左段：logo + 标题（宽度与左栏对齐，让页签正好落在左栏右缘）
        .child(
            h_flex()
                .w(px(ui::RAIL_W))
                .h_full()
                .flex_shrink_0()
                .pl(px(15.))
                .gap(px(10.))
                .items_center()
                .window_control_area(WindowControlArea::Drag)
                .child(
                    gpui::img(app_logo_image())
                        .size(px(28.))
                        .flex_shrink_0(),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child("Ebot-r"),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child("球场战术控制台"),
                        ),
                ),
        )
        .child(tabs)
        // 中间空白：主要拖动区（页签右侧一直到状态胶囊左侧）
        .child(
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
        // 右侧：全局置顶 QQ 群号（点击复制）+ 状态胶囊组（服区 + 运行状态）
        .child({
            let weak_qq = cx.weak_entity();
            let copied = app.qq_just_copied();
            h_flex()
                .gap(px(8.))
                .mr(px(8.))
                .items_center()
                .flex_shrink_0()
                .child(
                    h_flex()
                        .id("topbar-qq-pill")
                        .h(px(26.))
                        .px(px(9.))
                        .gap(px(6.))
                        .rounded(px(ui::R_FULL))
                        .bg(if copied {
                            rgb(0x0f2418)
                        } else {
                            rgb(0x132030)
                        })
                        .border_1()
                        .border_color(if copied {
                            ui::c(ui::GREEN)
                        } else {
                            rgb(0x284b73)
                        })
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(ui::LOG_TAG)))
                        .on_click(move |_, _, cx| {
                            let _ = weak_qq.update(cx, |me, cx| me.copy_qq_group(cx));
                        })
                        .child(ui::tag_pill(
                            if copied { "已复制" } else { "QQ群" },
                            if copied { ui::Tone::Success } else { ui::Tone::Info },
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if copied {
                                    ui::c(ui::GREEN)
                                } else {
                                    rgb(ui::LOG_SUCCESS)
                                })
                                .child("1128646247"),
                        ),
                )
                .child(ui::badge(region_label, ui::TEXT_MUTED))
                .child(ui::status_pill(dot_hex, state_label))
        })
        // 右侧窗控
        .child(window_button(WindowButton::Min))
        .child(window_button(WindowButton::Max))
        .child(window_button(WindowButton::Close))
}

#[derive(Clone, Copy)]
enum WindowButton {
    Min,
    Max,
    Close,
}

fn window_button(kind: WindowButton) -> impl IntoElement {
    let (icon, label) = match kind {
        WindowButton::Min => (IconName::Minus, "最小化"),
        WindowButton::Max => (IconName::Square, "最大化"),
        WindowButton::Close => (IconName::X, "关闭"),
    };
    let area = match kind {
        WindowButton::Min => gpui::WindowControlArea::Min,
        WindowButton::Max => gpui::WindowControlArea::Max,
        WindowButton::Close => gpui::WindowControlArea::Close,
    };
    div()
        .id(SharedString::from(format!("wc-{label}")))
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
        .window_control_area(area)
        .child(Icon::new(icon).with_size(px(14.)).text_color(ui::c(ui::TEXT)))
}

/// 左栏：导航区 + 环境检测区 + 主题与外观。
pub fn render_rail(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> impl IntoElement {
    let mode = app.mode();
    let rail = nav::rail_for(mode);

    let mut nav_items = v_flex().w_full().gap(px(2.));
    for item in rail.items {
        let weak = cx.weak_entity();
        let target = item.target;
        let active = match target {
            RailTarget::Mode(m) => m == mode,
            RailTarget::Region(r) => mode.section() == TopSection::Game && app.region() == r,
            RailTarget::ParkTool => false,
        };
        nav_items = nav_items.child(
            div()
                .id(SharedString::from(format!("rail-{}", item.label)))
                .h(px(if item.sub.is_some() { 44. } else { 34.4 }))
                .w_full()
                .px(px(12.))
                .rounded(px(ui::R_MD))
                .relative()
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(active, |d| d.bg(ui::c(ui::BG_RAIL_SEL)))
                .when(!active, |d| d.hover(|s| s.bg(ui::ca(ui::WASH))))
                .when(active, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.2))
                            .rounded(px(ui::R_FULL))
                            .bg(ui::c(ui::ACCENT)),
                    )
                })
                .child(match target {
                    RailTarget::Region(ServerRegion::Cn) => div()
                        .size(px(24.))
                        .rounded(px(ui::R_SM))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if active { rgb(0x2a151b) } else { ui::c(ui::BG_TILE) })
                        .border_1()
                        .border_color(if active { rgb(0x6b2633) } else { ui::c(ui::BORDER_INNER) })
                        .font_family("Consolas")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if active { rgb(0xf87171) } else { ui::c(ui::TEXT_MUTED) })
                        .child("CN")
                        .into_any_element(),
                    RailTarget::Region(ServerRegion::Intl) => div()
                        .size(px(24.))
                        .rounded(px(ui::R_SM))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(if active { rgb(0x0f2924) } else { ui::c(ui::BG_TILE) })
                        .border_1()
                        .border_color(if active { rgb(0x1d5a4b) } else { ui::c(ui::BORDER_INNER) })
                        .font_family("Consolas")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if active { ui::c(ui::BLUE_ICON) } else { ui::c(ui::TEXT_MUTED) })
                        .child("GL")
                        .into_any_element(),
                    _ => Icon::new(item.icon)
                        .with_size(px(16.))
                        .text_color(ui::c(if active { ui::BLUE_ICON } else { ui::TEXT_MUTED }))
                        .into_any_element(),
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(0.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(ui::c(if active { ui::TEXT_STRONG } else { ui::TEXT }))
                                .child(item.label),
                        )
                        .when_some(item.sub, |this, sub| {
                            this.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(ui::c(ui::TEXT_DIM))
                                    .child(sub),
                            )
                        }),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.rail_click(target, cx));
                }),
        );
    }

    v_flex()
        .w(px(ui::RAIL_W))
        .h_full()
        .flex_shrink_0()
        .bg(ui::c(ui::BG_RAIL))
        .border_r_1()
        .border_color(ui::c(ui::BORDER_LINE))
        // 导航区
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(12.))
                .pt(px(14.))
                .gap(px(6.))
                .when_some(rail.title, |this, title| {
                    this.child(
                        div()
                            .px(px(4.))
                            .pb(px(4.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::c(ui::TEXT_DIM))
                            .child(title),
                    )
                })
                .child(nav_items)
                // 环境检测区（所有页面都有）
                .child(render_env_panel(app, cx)),
        )
        // 主题与外观（固定最底）
        .child(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .h(px(40.))
                .px(px(16.))
                .gap(px(8.))
                .items_center()
                .border_t_1()
                .border_color(ui::c(ui::BORDER_LINE))
                .id("theme-toggle")
                .cursor_pointer()
                .on_click({
                    let me = cx.weak_entity();
                    move |_, _, cx| {
                        let _ = me.update(cx, |app, cx| app.toggle_theme(cx));
                    }
                })
                .child(
                    Icon::new(if app.dark() {
                        IconName::Moon
                    } else {
                        IconName::Sun
                    })
                    .with_size(px(15.))
                    .text_color(ui::c(ui::TEXT_MUTED)),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("主题与外观"),
                ),
        )
}

/// 环境检测面板（Pitch Tactical 紧凑遥测卡：小图标 + 严格左对齐 + 右侧状态圆点 + 顶角重测钮）。
fn render_env_panel(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> impl IntoElement {
    let env = app.env_status();
    let weak = cx.weak_entity();

    let clean_note = |s: &str| -> SharedString {
        let trimmed = s
            .trim()
            .trim_start_matches('（')
            .trim_start_matches('(')
            .trim_end_matches('）')
            .trim_end_matches(')')
            .trim();
        SharedString::from(trimmed.to_string())
    };

    let row = |icon: IconName, ready: bool, title: &'static str, sub: Option<SharedString>| {
        h_flex()
            .w_full()
            .py(px(3.))
            .gap(px(8.))
            .items_start()
            .child(
                div()
                    .pt(px(2.))
                    .flex_shrink_0()
                    .child(
                        Icon::new(icon)
                            .with_size(px(13.))
                            .text_color(ui::c(if ready { ui::BLUE_ICON } else { ui::DOT_OFF })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(ui::c(if ready { ui::TEXT } else { ui::TEXT_DIM }))
                            .truncate()
                            .child(title),
                    )
                    .when_some(sub, |this, s| {
                        this.child(
                            div()
                                .text_size(px(10.5))
                                .line_height(px(14.))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .truncate()
                                .child(s),
                        )
                    }),
            )
            .child(div().pt(px(4.)).flex_shrink_0().child(ui::dot(ready)))
    };

    let pad_sub = env.pad_note.as_deref().map(clean_note);
    let ocr_sub = Some(SharedString::from(if !env.ocr_ready {
        "未就绪"
    } else {
        match app
            .cfg(cx)
            .VisionSidecar
            .Tier
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "small" => "PP-OCRv6 Small",
            _ => "PP-OCRv6 Tiny",
        }
    }));

    let weak_pad = cx.weak_entity();
    let proxy_active_ok = if app.region() == ServerRegion::Cn {
        env.proxy_cn
    } else {
        env.proxy_intl
    };
    let cn_proxy_tone = if env.proxy_cn {
        ui::Tone::Success
    } else if env.proxy_cn_dir_found {
        ui::Tone::Warn
    } else {
        ui::Tone::Danger
    };
    let intl_proxy_tone = if env.proxy_intl {
        ui::Tone::Success
    } else if env.proxy_intl_dir_found {
        ui::Tone::Warn
    } else {
        ui::Tone::Danger
    };
    let proxy_row = v_flex()
        .id("env-proxy-row")
        .w_full()
        .py(px(4.))
        .px(px(5.))
        .rounded(px(ui::R_SM))
        .bg(ui::c(ui::BG_TILE))
        .border_1()
        .border_color(if proxy_active_ok {
            ui::c(ui::BORDER_INNER)
        } else {
            ui::c(ui::WARN)
        })
        .gap(px(4.))
        .cursor_pointer()
        .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
        .on_click(move |_, _, cx| {
            let _ = weak_pad.update(cx, |me, cx| me.goto_settings_tab(2, cx));
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            Icon::new(IconName::Shield)
                                .with_size(px(12.5))
                                .text_color(if proxy_active_ok {
                                    ui::c(ui::BLUE_ICON)
                                } else {
                                    ui::c(ui::WARN)
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child("进程代理"),
                        ),
                )
                .child(ui::dot(proxy_active_ok)),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(4.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(10.2))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("国服"),
                )
                .child(ui::tag_pill(
                    if env.proxy_cn {
                        "已投放"
                    } else if env.proxy_cn_dir_found {
                        "未投放"
                    } else {
                        "未定位"
                    },
                    cn_proxy_tone,
                )),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(4.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(10.2))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("国际服"),
                )
                .child(ui::tag_pill(
                    if env.proxy_intl {
                        "已投放"
                    } else if env.proxy_intl_dir_found {
                        "未投放"
                    } else {
                        "未定位"
                    },
                    intl_proxy_tone,
                )),
        );

    v_flex()
        .w_full()
        .mt(px(12.))
        .pt(px(10.))
        .px(px(4.))
        .gap(px(4.))
        .border_t_1()
        .border_color(ui::c(ui::BORDER_LINE))
        .child(
            h_flex()
                .w_full()
                .pb(px(4.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .child("环境检测"),
                )
                .child(
                    div()
                        .id("env-recheck")
                        .px(px(6.))
                        .py(px(1.5))
                        .rounded(px(ui::R_XS))
                        .bg(ui::c(ui::BTN_BG))
                        .border_1()
                        .border_color(ui::c(ui::BORDER_INNER))
                        .text_size(px(10.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .cursor_pointer()
                        .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)).text_color(ui::c(ui::TEXT_STRONG)))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |me, cx| me.recheck_env(cx));
                        })
                        .child("重测"),
                ),
        )
        .child(proxy_row)
        .child(row(IconName::Gamepad2, env.pad_ready, "ViGEmBus(备选)", pad_sub))
        .child(row(IconName::Frame, true, "后台画面捕获", Some(SharedString::from("WGC 窗口捕获"))))
        .child(row(IconName::Code, env.ocr_ready, "OCR 引擎", ocr_sub))
        .child(row(
            IconName::Globe,
            env.game_found,
            if app.region() == ServerRegion::Cn {
                "游戏窗口 · 国服"
            } else {
                "游戏窗口 · 国际服"
            },
            Some(SharedString::from(if env.game_found { "已连接" } else { "未启动" })),
        ))
}

/// 为每个子模块 / 设置 / 网络三级页签分配专属小图标。
fn subtab_icon(label: &str) -> IconName {
    match label {
        "赛前快捷设置" => IconName::SlidersHorizontal,
        "我的联赛" => IconName::Trophy,
        "周活动" => IconName::Calendar,
        "AI 天梯联赛" | "天梯巅峰赛" => IconName::Swords,
        "种马培训" => IconName::Users,
        "画面与性能" | "通用与运行" | "窗口防卡死" => IconName::Frame,
        "手柄与输入" => IconName::Gamepad2,
        "挂机与日志" => IconName::FileText,
        "服务器测速" | "游戏内监控" | "对战线路" => IconName::Globe,
        _ => IconName::Medal,
    }
}

/// 中栏顶部三级页签条（带对应小图标）。
pub fn render_subtabs(
    mode: NavMode,
    region: crate::ServerRegion,
    active: usize,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let mut bar = h_flex().gap(px(4.)).items_center();
    for (ix, label) in mode.subtabs_for(region).iter().enumerate() {
        let weak = cx.weak_entity();
        let on = ix == active;
        bar = bar.child(
            // hover 必须挂在这一层（和 `on_click` 同一层）。挂在 `leaf_tab` 内部会让
            // 内层自己插 hitbox，把点击全吃掉 —— 见 `moments::leaf_tab` 的注释。
            crate::moments::leaf_tab_with_icon(subtab_icon(label), *label, on)
                .id(SharedString::from(format!("subtab-{ix}")))
                .cursor_pointer()
                .when(!on, |d| d.hover(|s| s.text_color(ui::c(crate::moments::INK))))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.set_subtab(ix, cx));
                }),
        );
    }
    bar
}

/// 中栏骨架：三级页签条（可选）+ 可滚动内容区。
pub fn page_frame(
    subtabs: Option<gpui::Div>,
    body: gpui::AnyElement,
    _cx: &App,
) -> gpui::AnyElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(
            h_flex()
                .w_full()
                .h(px(46.))
                .flex_shrink_0()
                .px(px(ui::CONTENT_PAD))
                .border_b_1()
                .border_color(ui::c(ui::BORDER_LINE))
                .items_center()
                .when_some(subtabs, |this, tabs| this.child(tabs)),
        )
        .child(
            div()
                .id("page-scroll")
                .w_full()
                .min_w_0()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(ui::CONTENT_PAD))
                .py(px(ui::CONTENT_PAD))
                .child(div().w_full().min_w_0().child(body)),
        )
        .into_any_element()
}
