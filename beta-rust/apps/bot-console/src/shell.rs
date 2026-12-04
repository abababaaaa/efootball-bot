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

/// 顶栏高 51 + 左栏宽 195 的出处见 [`ui`] 模块文档。
pub fn render_top_bar(
    app: &ConsoleApp,
    _window: &mut Window,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let current_section = app.mode().section();

    // 3 个一级页签（官方：选中块 bg #2c2c2c + 白字，未选中透明 + #c7c7c7）
    let mut tabs = h_flex().gap(px(4.)).items_center();
    for section in TopSection::ALL {
        let weak = cx.weak_entity();
        let active = section == current_section;
        tabs = tabs.child(
            div()
                .id(SharedString::from(format!("top-tab-{section:?}")))
                .h(px(26.))
                .px(px(14.))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(13.))
                .when(active, |d| {
                    d.bg(ui::c(ui::BG_TAB_SEL))
                        .text_color(ui::c(ui::TEXT_STRONG))
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| d.text_color(ui::c(ui::TEXT)))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.goto_section(section, cx));
                })
                .child(section.label()),
        );
    }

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
                    div()
                        .size(px(26.4))
                        .rounded(px(7.))
                        .bg(ui::c(ui::ACCENT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Gamepad2)
                                .with_size(px(16.))
                                .text_color(ui::c(0xffffff)),
                        ),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ui::c(ui::TEXT_STRONG))
                                .child("eFootball 挂机助手"),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child("自动化控制台"),
                        ),
                ),
        )
        .child(tabs)
        // 中间空白：这才是主要拖动区（页签右侧一直到窗控左侧）
        .child(
            div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag),
        )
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
        .hover(|s| s.bg(ui::c(0x2a2a2a)))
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
                .rounded(px(6.))
                .relative()
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(active, |d| d.bg(ui::c(ui::BG_RAIL_SEL)))
                .when(!active, |d| d.hover(|s| s.bg(ui::c(0x1a1a1a))))
                .when(active, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.2))
                            .rounded(px(2.))
                            .bg(ui::c(ui::ACCENT)),
                    )
                })
                .child(
                    Icon::new(item.icon)
                        .with_size(px(16.))
                        .text_color(rgb(if active { ui::TEXT_STRONG } else { ui::TEXT_MUTED })),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(0.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(if active { ui::TEXT_STRONG } else { ui::TEXT }))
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

/// 环境检测面板（4 个状态项 + 重新检测）。
fn render_env_panel(app: &ConsoleApp, cx: &Context<ConsoleApp>) -> impl IntoElement {
    let env = app.env_status();
    let weak = cx.weak_entity();

    let row = |ready: bool, title: &'static str, sub: Option<gpui::SharedString>| {
        h_flex()
            .w_full()
            .pt(px(3.))
            .gap(px(7.))
            .items_start()
            .child(div().pt(px(5.)).child(ui::dot(ready)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(0.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(if ready { ui::TEXT } else { ui::TEXT_DIM }))
                            .child(title),
                    )
                    .when_some(sub, |this, s| {
                        this.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ui::c(ui::TEXT_DIM))
                                .child(s),
                        )
                    }),
            )
    };

    v_flex()
        .w_full()
        .mt(px(18.))
        .pt(px(14.))
        .border_t_1()
        .border_color(ui::c(0x4b4b4b))
        .child(
            div()
                .px(px(4.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ui::c(ui::TEXT_DIM))
                .child("环境检测"),
        )
        .child(row(env.pad_ready, "虚拟手柄驱动", env.pad_note.map(gpui::SharedString::from)))
        .child(row(true, "后台画面捕获", None))
        .child(row(
            env.ocr_ready,
            "OCR 引擎",
            Some(gpui::SharedString::from(
                if !env.ocr_ready {
                    "（未就绪）"
                } else {
                    // 跟着「OCR 识别档」走：tiny 是默认，small 是用户手动切的备选档。
                    match app.cfg(cx).VisionSidecar.Tier.trim().to_ascii_lowercase().as_str() {
                        "small" => "（PP-OCRv6 Small）",
                        _ => "（PP-OCRv6 Tiny）",
                    }
                },
            )),
        ))
        .child(row(
            env.game_found,
            if app.region() == ServerRegion::Cn {
                "游戏窗口（国服）"
            } else {
                "游戏窗口（国际服）"
            },
            None,
        ))
        .child(
            div()
                .id("env-recheck")
                .mt(px(9.))
                .px(px(4.))
                .text_size(px(11.5))
                .text_color(ui::c(ui::TEXT_MUTED))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |me, cx| me.recheck_env(cx));
                })
                .child("重新检测"),
        )
}

/// 中栏顶部三级页签条（无底色，选中项圆角块 `#3a3a3a`）。
pub fn render_subtabs(
    mode: NavMode,
    region: crate::ServerRegion,
    active: usize,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let mut bar = h_flex().gap(px(2.)).items_center();
    for (ix, label) in mode.subtabs_for(region).iter().enumerate() {
        let weak = cx.weak_entity();
        let on = ix == active;
        bar = bar.child(
            // 页签视觉换成 ui-moments 的 Leaf Tabs：选中项是「浮在轨道上的一片叶」
            // （raised 底 + 1px 投影），未选中是 muted 字，hover 转白。
            // 页签视觉换成 ui-moments 的 Leaf Tabs：选中项是「浮在轨道上的一片叶」
            // （raised 底 + 1px 投影），未选中是 muted 字，hover 转白。
            //
            // hover 必须挂在这一层（和 `on_click` 同一层）。挂在 `leaf_tab` 内部会让
            // 内层自己插 hitbox，把点击全吃掉 —— 见 `moments::leaf_tab` 的注释。
            crate::moments::leaf_tab(*label, on)
                .id(SharedString::from(format!("subtab-{ix}")))
                .cursor_pointer()
                .when(!on, |d| d.hover(|s| s.text_color(rgb(crate::moments::INK))))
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
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(ui::CONTENT_PAD))
                .py(px(ui::CONTENT_PAD))
                .child(body),
        )
        .into_any_element()
}
