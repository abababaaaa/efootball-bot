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
use crate::nav::{self, NavMode, RailTarget, RailTool, TopSection};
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
                        .shadow(ui::shadow_btn())
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |d| {
                    d.border_1()
                        .border_color(gpui::rgba(0x0000_0000))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .hover(|s| s.bg(ui::ca(ui::WASH)).text_color(ui::c(ui::TEXT_STRONG)))
                        .active(|s| s.bg(ui::ca(ui::WASH_STRONG)))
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
        // 居中搜索框：仿 Windows 11 设置顶栏（两侧独立 Drag 弹性空白夹住非拖拽输入框）。
        .child(
            div()
                .flex_1()
                .min_w(px(12.))
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
        .child(render_top_search(app, cx))
        .child(
            div()
                .flex_1()
                .min_w(px(12.))
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
        // 右侧：全局置顶 QQ 群号（点击复制）+ 状态胶囊组（服区 + 运行状态）
        .child({
            let weak_qq = cx.weak_entity();
            let copied = app.qq_just_copied();
            let available = app.pending_update.is_some();
            let version = if app.update_busy {
                "正在更新".to_owned()
            } else if available {
                format!("{}  ·  有更新", crate::APP_VERSION)
            } else {
                crate::APP_VERSION.to_owned()
            };
            h_flex()
                .gap(px(8.))
                .mr(px(8.))
                .items_center()
                .flex_shrink_0()
                .child(ui::clickable(
                    h_flex().h(px(26.)).px(px(10.)).items_center().gap(px(6.))
                        .rounded(px(ui::R_FULL)).border_1()
                        .bg(if available { rgb(0x103626) } else { ui::c(ui::BG_CODE) })
                        .border_color(ui::c(if available { ui::GREEN } else { ui::BORDER_CARD }))
                        .text_color(if available { rgb(0x83f6ba) } else { ui::c(ui::TEXT) })
                        .text_size(px(12.)).font_weight(FontWeight::SEMIBOLD)
                        .when(available, |d| d.child(div().size(px(6.)).rounded(px(3.)).bg(rgb(0x53ed99))))
                        .child(version),
                    "topbar-version", cx, |me, cx| {
                        me.release_folds.clear();
                        me.update_dialog = true;
                        if me.pending_update.is_none() {
                            me.check_update(cx);
                        }
                        cx.notify();
                    },
                ))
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
                        .hover(|s| {
                            s.border_color(rgb(ui::LOG_TAG))
                                .shadow(ui::shadow_btn_hover())
                        })
                        .active(|s| s.opacity(0.82))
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

/// 顶栏居中搜索框（仿 Windows 11 设置）：非拖拽、可直接输入、实时联想下拉定位测量。
fn render_top_search(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> impl IntoElement {
    let open = app.runs.search_open;
    let query = app.ui_text_of("Search", "");
    let has_text = !query.is_empty();
    let weak = cx.weak_entity();
    let weak_measure = cx.weak_entity();
    let measured = app.runs.search_bounds;
    let show_hint = !has_text && measured.is_none_or(|(_, w)| w >= px(215.));

    let inner = h_flex()
        .id("topbar-search-box")
        .w_full()
        .h(px(30.))
        .px(px(11.))
        .gap(px(8.))
        .rounded(px(ui::R_FULL))
        .bg(ui::c(if open { ui::BG_CARD } else { ui::BG_CODE }))
        .border_1()
        .border_color(ui::c(if open {
            ui::ACCENT
        } else {
            ui::BORDER_CARD
        }))
        .hover(|s| {
            s.border_color(ui::c(if open {
                ui::ACCENT
            } else {
                ui::BTN_BORDER_HOVER
            }))
        })
        .items_center()
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |me, cx| me.open_search_bar(cx));
        })
        .child(
            Icon::new(IconName::Search)
                .with_size(px(13.5))
                .flex_shrink_0()
                .text_color(ui::c(if open { ui::ACCENT } else { ui::TEXT_MUTED })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .child(match app.texts.get("Search") {
                    Some(state) => gpui::component::input::Input::new(state)
                        .appearance(false)
                        .bordered(false)
                        .cleanable(false)
                        .with_size(px(26.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .w_full()
                        .into_any_element(),
                    None => div()
                        .text_size(px(12.))
                        .text_color(ui::c(ui::TEXT_DIM))
                        .child("搜索模块、功能和设置")
                        .into_any_element(),
                }),
        )
        .when(has_text, |d| {
            d.child(ui::clickable(
                div()
                    .size(px(18.))
                    .rounded(px(ui::R_FULL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                    .child(
                        Icon::new(IconName::X)
                            .with_size(px(11.5))
                            .text_color(ui::c(ui::TEXT_MUTED)),
                    ),
                "topbar-search-clear",
                cx,
                |me, cx| me.clear_search(cx),
            ))
        })
        .when(show_hint, |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .h(px(18.))
                    .px(px(6.))
                    .rounded(px(ui::R_XS))
                    .bg(ui::c(ui::BG_TILE))
                    .border_1()
                    .border_color(ui::c(ui::BORDER_INNER))
                    .flex()
                    .items_center()
                    .text_size(px(10.))
                    .text_color(ui::c(ui::TEXT_DIM))
                    .child("Ctrl K"),
            )
        });

    // 外层容器仅测量子元素（搜索框）自身位置，仅在变化超过 0.5px 时更新，避免空闲重绘。
    h_flex()
        .flex_1()
        .min_w(px(150.))
        .max_w(px(340.))
        .h(px(30.))
        .items_center()
        .child(inner)
        .on_children_prepainted(move |bounds, window, _| {
            let Some(b) = bounds.first() else { return };
            let pos = (b.origin.x, b.size.width);
            let changed = measured.is_none_or(|(ox, ow)| {
                (ox - pos.0).abs() > px(0.5) || (ow - pos.1).abs() > px(0.5)
            });
            if changed {
                let weak = weak_measure.clone();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |me, cx| {
                        me.runs.search_bounds = Some(pos);
                        cx.notify();
                    });
                });
            }
        })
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
    let is_close = matches!(kind, WindowButton::Close);
    div()
        .id(SharedString::from(format!("wc-{label}")))
        .group("wc-btn")
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(is_close, |d| {
            d.hover(|s| s.bg(ui::c(ui::DANGER)))
                .active(|s| s.bg(ui::c(ui::DANGER_PRESSED)))
        })
        .when(!is_close, |d| {
            d.hover(|s| s.bg(ui::ca(ui::WASH)))
                .active(|s| s.bg(ui::ca(ui::WASH_STRONG)))
        })
        .window_control_area(area)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .text_color(ui::c(ui::TEXT))
                .when(is_close, |d| {
                    d.group_hover("wc-btn", |s| s.text_color(rgb(0xffffff)))
                })
                .child(Icon::new(icon).with_size(px(14.))),
        )
}

/// 左栏：导航区 + 环境检测区 + 主题与外观。
pub fn render_rail(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> impl IntoElement {
    let mode = app.mode();
    let rail = nav::rail_for(mode);

    let mut nav_items = v_flex().relative().w_full().gap(px(2.));
    let mut marker = None;
    let mut offset = 0.;
    for item in rail.items {
        let weak = cx.weak_entity();
        let target = item.target;
        let active = match target {
            RailTarget::Mode(m) => m == mode,
            RailTarget::Region(r) => mode.section() == TopSection::Game && app.region() == r,
            RailTarget::Tool(t) => app.runs.panel == Some(match t {
                RailTool::Plan => crate::runs::Panel::Plan,
                RailTool::History => crate::runs::Panel::History,
                RailTool::Check => crate::runs::Panel::Check,
            }),
            RailTarget::ParkTool => false,
        };
        let queue_sub = if target == RailTarget::Tool(RailTool::Plan) && app.runs.queued {
            let b = &app.runs.book;
            b.plan.get(b.cursor).map(|id| {
                let name = bot_core::catalog::find(id).map_or(id.as_str(), |m| m.name);
                format!("队列 {}/{} · {}", b.cursor + 1, b.plan.len(), name)
            })
        } else {
            None
        };
        let sub_text = queue_sub.as_deref().or(item.sub);
        let height = if sub_text.is_some() { 44. } else { 34.4 };
        if active && !matches!(target, RailTarget::Tool(_)) {
            marker = Some((offset + 7., height - 14.));
        }
        offset += height + 2.;
        nav_items = nav_items.child(
            div()
                .id(SharedString::from(format!("rail-{}", item.label)))
                .transitions(|t| t.bg(std::time::Duration::from_millis(160)))
                .h(px(height))
                .w_full()
                .px(px(12.))
                .rounded(px(ui::R_MD))
                .relative()
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(ui::c(ui::BG_RAIL_SEL))
                        .shadow(ui::shadow_btn())
                })
                .when(!active, |d| {
                    d.hover(|s| s.bg(ui::ca(ui::WASH)))
                        .active(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                })
                // 选中条由外层统一定位，切换时沿侧栏滑动。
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
                        .when_some(sub_text, |this, sub| {
                            this.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(ui::c(if queue_sub.is_some() {
                                        ui::BLUE_ICON
                                    } else {
                                        ui::TEXT_DIM
                                    }))
                                    .truncate()
                                    .child(sub.to_owned()),
                            )
                        }),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.rail_click(target, cx));
                }),
        );
    }

    if let Some((y, h)) = marker {
        nav_items = nav_items.child(
            div().id("rail-marker").absolute().left(px(0.)).top(px(y)).h(px(h)).w(px(3.2))
                .rounded(px(ui::R_FULL)).bg(ui::c(ui::ACCENT))
                .transitions(|t| t.top(std::time::Duration::from_millis(180)).h(std::time::Duration::from_millis(180))),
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
                .hover(|s| s.bg(ui::ca(ui::WASH)))
                .active(|s| s.bg(ui::ca(ui::WASH_STRONG)))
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
        "PP-OCRv6 Tiny"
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
    marker: Option<(gpui::Pixels, gpui::Pixels)>,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let mut bar = h_flex().relative().gap(px(4.)).items_center();
    for (ix, label) in mode.subtabs_for(region).iter().enumerate() {
        let weak = cx.weak_entity();
        let on = ix == active;
        bar = bar.child(
            // hover 必须挂在这一层（和 `on_click` 同一层）。挂在 `leaf_tab` 内部会让
            // 内层自己插 hitbox，把点击全吃掉 —— 见 `moments::leaf_tab` 的注释。
            crate::moments::leaf_tab_with_icon(subtab_icon(label), *label, on)
                .id(SharedString::from(format!("subtab-{ix}")))
                .transitions(|t| t.bg(std::time::Duration::from_millis(180)))
                .cursor_pointer()
                .when(!on, |d| {
                    d.hover(|s| {
                        s.bg(ui::ca(ui::WASH))
                            .text_color(ui::c(crate::moments::INK))
                    })
                    .active(|s| s.bg(ui::ca(ui::WASH_STRONG)))
                })
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.set_subtab(ix, cx));
                }),
        );
    }
    // 用实际排版宽度定位，兼容中文长标签、图标与 DPI 缩放。
    let weak = cx.weak_entity();
    if let Some((x, width)) = marker {
        bar = bar.child(
            div().id("tab-marker").absolute().bottom(px(-5.)).left(x).w(width)
                .h(px(2.)).rounded(px(1.)).bg(ui::c(ui::ACCENT))
                .transitions(|t| t.left(std::time::Duration::from_millis(180)).w(std::time::Duration::from_millis(180))),
        );
    }
    bar.on_children_prepainted(move |bounds, window, _| {
        let Some(tab) = bounds.get(active) else { return };
        let pos = (tab.origin.x - bounds[0].origin.x + px(10.), tab.size.width - px(20.));
        if marker != Some(pos) {
            let weak = weak.clone();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |me, cx| {
                    if me.mode == mode && me.region == region && me.subtab(mode) == active {
                        me.runs.tab_marker = Some(pos);
                        cx.notify();
                    }
                });
            });
        }
    })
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

/// 仅展示检查结果，下载和重启仍交给原有更新器。
pub fn update_dialog(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> gpui::AnyElement {
    let installed = app.installed_notes.as_ref();
    let done = installed.is_some();
    let info = app.pending_update.as_ref().filter(|_| !done);
    let checking = app.check_rx.is_some();
    let busy = app.update_busy;
    let mut repo = app.cfg(cx).Update.Repository.trim().to_owned();
    if repo.is_empty() {
        repo = bot_sys::update::DEFAULT_REPOSITORY.into();
    }
    let title = match info {
        _ if done => format!("Ebot-r {} 的更新内容", crate::APP_VERSION),
        Some(i) if busy => format!("正在更新 Ebot-r v{}", i.version),
        Some(i) => format!("Ebot-r v{} 可用", i.version),
        None => "Ebot-r 软件更新".into(),
    };
    let mut subtitle = match info.and_then(|i| i.prerelease) {
        Some(true) => "测试版",
        Some(false) => "稳定版",
        None => "版本信息",
    }
    .to_owned();
    if let Some(date) = info
        .and_then(|i| i.published_at.as_deref())
        .and_then(|s| s.get(..10))
    {
        subtitle.push_str(&format!("  ·  {date} 发布"));
    }
    if let Some(n) = installed {
        subtitle = n
            .date
            .as_deref()
            .and_then(|s| s.get(..10))
            .map(|s| format!("{s} 发布"))
            .unwrap_or_else(|| "更新已安装".into());
    }
    let tile = |label: &'static str, value: String, accent: bool| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(7.))
            .bg(ui::c(ui::BLOCK_BG))
            .border_1()
            .border_color(ui::c(if accent { ui::GREEN } else { ui::BORDER_CARD }))
            .child(ui::note(label))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::c(if accent { ui::GREEN } else { ui::TEXT_STRONG }))
                    .child(value),
            )
    };
    let next = info
        .map(|i| format!("v{}", i.version))
        .unwrap_or_else(|| if checking { "检查中…" } else { "—" }.to_owned());
    let mut header = v_flex()
        .flex_shrink_0()
        .gap(px(16.))
        .p(px(22.))
        .child(
            h_flex()
                .items_center()
                .gap(px(13.))
                .child(gpui::img(app_logo_image()).size(px(38.)))
                .child(
                    v_flex()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(19.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child(title),
                        )
                        .child(ui::note(subtitle)),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(12.))
                .child(tile(
                    if done { "更新前" } else { "当前版本" },
                    installed
                        .map(|n| n.from.clone().unwrap_or_else(|| "未记录".into()))
                        .unwrap_or_else(|| crate::APP_VERSION.into()),
                    false,
                ))
                .child("→")
                .child(tile(
                    if done { "当前版本" } else { "新版本" },
                    if done {
                        crate::APP_VERSION.into()
                    } else {
                        next
                    },
                    done || info.is_some(),
                )),
        );
    if let Some(i) = info {
        let mut size = if i.total_bytes > 0 {
            format!("完整包 {:.1} MB", i.total_bytes as f64 / 1048576.)
        } else {
            "大小未知".into()
        };
        if i.delta_bytes > 0 && !i.delta_urls.is_empty() {
            size.push_str(&format!(
                "  ·  差量 {:.1} MB",
                i.delta_bytes as f64 / 1048576.
            ));
        }
        header = header.child(
            h_flex()
                .flex_wrap()
                .gap(px(14.))
                .items_center()
                .child(ui::note(size))
                .child(ui::note(if i.expected_sha256.is_some() {
                    "SHA256 待校验"
                } else {
                    "未提供 SHA256"
                }))
                .child(ui::note(if i.from_github {
                    "来自 GitHub"
                } else {
                    "来自更新主源"
                })),
        );
    }
    let body = installed
        .map(|n| n.body.as_str())
        .or_else(|| info.and_then(|i| i.body.as_deref()));
    let notes = if done || info.is_some() {
        release_reader(body.unwrap_or_default(), app, cx)
    } else {
        v_flex()
            .text_size(px(14.))
            .child(app.update_status.clone())
            .into_any_element()
    };
    let tag = if done {
        Some(crate::APP_VERSION.to_string())
    } else {
        info.map(|i| format!("v{}", i.version))
    };
    let link = match tag {
        Some(v)
            if v.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c)) =>
        {
            format!("https://github.com/{repo}/releases/tag/{v}")
        }
        _ => format!("https://github.com/{repo}/releases"),
    };
    let weak = cx.weak_entity();
    let primary = if done {
        "关闭"
    } else if busy {
        "更新中…"
    } else if checking {
        "检查中…"
    } else if info.is_some() {
        "重启并更新"
    } else {
        "重新检查"
    };
    div()
        .id("update-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(gpui::rgba(0x000000a0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| {
                me.update_dialog = false;
                me.installed_notes = None;
                me.release_folds.clear();
                cx.notify();
            });
        })
        .child(
            v_flex()
                .id("update-card")
                .w(px(620.))
                .max_w(gpui::relative(0.94))
                .h(px(if done || info.is_some() { 616. } else { 330. }))
                .max_h(gpui::relative(0.90))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(ui::c(ui::BG_CARD))
                .border_1()
                .border_color(ui::c(ui::BORDER_CARD))
                .text_color(ui::c(ui::TEXT))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(header)
                .when(busy && !done, |card| {
                    card.child(
                        div().w_full().h(px(3.)).bg(ui::c(ui::BORDER_LINE)).child(
                            div()
                                .h_full()
                                .w(gpui::relative(app.update_progress as f32 / 100.))
                                .bg(ui::c(ui::ACCENT)),
                        ),
                    )
                })
                .child(
                    div()
                        .id(if done {
                            "installed-notes"
                        } else {
                            "release-notes"
                        })
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .border_t_1()
                        .border_color(ui::c(ui::BORDER_LINE))
                        .px(px(22.))
                        .py(px(16.))
                        .child(notes)
                        .when(!done && app.update_failed(), |el| {
                            el.child(div().mt(px(12.)).child(app.error_help(cx)))
                        }),
                )
                .when(
                    info.is_some()
                        && (busy
                            || checking
                            || app.update_status.starts_with('[')
                            || app.update_status.starts_with("检查更新失败")),
                    |d| {
                        d.child(
                            div()
                                .px(px(22.))
                                .pb(px(12.))
                                .text_size(px(13.))
                                .child(app.update_status.clone()),
                        )
                    },
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(10.))
                        .px(px(22.))
                        .py(px(15.))
                        .bg(ui::c(ui::BLOCK_BG))
                        .border_t_1()
                        .border_color(ui::c(ui::BORDER_LINE))
                        .child(ui::clickable(
                            div().text_size(px(13.)).child("↗  在 GitHub 上查看"),
                            "update-releases",
                            cx,
                            move |_, cx| cx.open_url(&link),
                        ))
                        .child(div().flex_1())
                        .child(ui::clickable(
                            ui::btn_primary(primary).min_w(px(96.)),
                            "update-confirm",
                            cx,
                            |me, cx| {
                                if me.installed_notes.take().is_some() {
                                    me.update_dialog = false;
                                    me.release_folds.clear();
                                    cx.notify();
                                    return;
                                }
                                if me.update_busy || me.check_rx.is_some() {
                                    return;
                                }
                                if me.pending_update.is_some() {
                                    me.apply_update(cx);
                                } else {
                                    me.check_update(cx);
                                }
                            },
                        ))
                        .when(!done, |d| {
                            d.child(ui::clickable(
                                ui::btn_outline(if busy { "后台运行" } else { "稍后" })
                                    .min_w(px(96.)),
                                "update-later",
                                cx,
                                |me, cx| {
                                    me.update_dialog = false;
                                    me.installed_notes = None;
                                    me.release_folds.clear();
                                    cx.notify();
                                },
                            ))
                        }),
                ),
        )
        .into_any_element()
}

fn release_reader(body: &str, app: &ConsoleApp, cx: &Context<ConsoleApp>) -> gpui::AnyElement {
    let releases = crate::release_notes::parse(body);
    let count = releases.len();
    let mut list = v_flex()
        .w_full()
        .gap(px(13.))
        .text_size(px(13.5))
        .line_height(px(21.));
    if count == 0 {
        return list
            .child("未附更新说明，可在 GitHub 查看发布记录。")
            .into_any_element();
    }
    // 第一版默认展开，其余默认收起。集合只记录与默认状态不同的项。
    let open = |index: usize| (index == 0) != app.release_folds.contains(&index);
    if count > 1 {
        let all = (0..count).all(open);
        let changes: usize = releases
            .iter()
            .flat_map(|r| &r.groups)
            .map(|g| g.count())
            .sum();
        list = list.child(
            h_flex()
                .w_full()
                .items_center()
                .child(ui::note(format!("{count} 个版本  ·  {changes} 项变更")))
                .child(div().flex_1())
                .child(ui::clickable(
                    ui::btn_small(if all { "全部收起" } else { "全部展开" }),
                    "release-toggle-all",
                    cx,
                    move |me, cx| {
                        me.release_folds = if all {
                            [0].into_iter().collect()
                        } else {
                            (1..count).collect()
                        };
                        cx.notify();
                    },
                )),
        );
    }
    for (index, release) in releases.into_iter().enumerate() {
        if count > 1 {
            let weak = cx.weak_entity();
            let n: usize = release.groups.iter().map(|g| g.count()).sum();
            list = list.child(
                h_flex()
                    .id(("release-fold", index))
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(9.))
                    .p(px(9.))
                    .rounded(px(6.))
                    .bg(ui::c(ui::BLOCK_BG))
                    .cursor_pointer()
                    .hover(|d| d.bg(ui::c(ui::BG_TILE)))
                    .child(if open(index) { "⌄" } else { "›" })
                    .child(release.version)
                    .child(div().flex_1())
                    .child(ui::note(format!("{n} 项变更")))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |me, cx| {
                            if !me.release_folds.remove(&index) {
                                me.release_folds.insert(index);
                            }
                            cx.notify();
                        });
                    }),
            );
            if !open(index) {
                continue;
            }
        }
        for group in release.groups {
            let n = group.count();
            let name = if group.name.is_empty() {
                "更新内容"
            } else {
                &group.name
            };
            let color = if name.contains("破坏") || name.contains("不兼容") {
                ui::DANGER
            } else if name.contains("提示") || name.contains("已知") {
                ui::WARN
            } else if name.contains("修复") {
                0x68acf5
            } else if name.contains("性能") {
                0xbb94ed
            } else {
                ui::GREEN
            };
            if n > 0 || !group.name.is_empty() {
                let tag = if n == 0 {
                    name.to_string()
                } else {
                    format!("●  {name}  {n}")
                };
                list = list.child(h_flex().child(ui::badge(tag, color)));
            }
            for (bullet, line) in group.items {
                let label = line
                    .strip_prefix("**")
                    .and_then(|s| s.split_once("**"))
                    .filter(|(_, rest)| rest.starts_with(['：', ':']) || rest.is_empty());
                let mut text = v_flex().flex_1().min_w_0().gap(px(2.));
                let detail = if let Some((title, detail)) = label {
                    text = text.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::c(ui::TEXT_STRONG))
                            .child(title.to_owned()),
                    );
                    detail.trim_start_matches(['：', ':']).trim()
                } else {
                    &line
                };
                if !detail.is_empty() {
                    text = text.child(
                        div()
                            .w_full()
                            .child(detail.replace("**", "").replace(char::from(96), "")),
                    );
                }
                list = list.child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .items_start()
                        .gap(px(8.))
                        .when(bullet, |d| {
                            d.child(div().text_color(ui::c(color)).child("•"))
                        })
                        .child(text),
                );
            }
        }
    }
    list.into_any_element()
}
