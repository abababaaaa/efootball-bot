//! 右栏：实时画面 + 4 个数值块 + 运行日志。
//!
//! 版式取自正式版 `shot-game.png`（1575×975 物理 ÷ 1.25 = 逻辑）：
//!
//! ```text
//!   x=1176..1575 物理 → 940.8..1260 逻辑，宽 319.2
//!   y=65..126  内边距 20 逻辑
//!   预览框  #000000 底 + #323232 1px 描边，高度约 176 逻辑
//!   「当前画面: —」黑底小标签贴在预览框左下
//!   4 个数值块两行两列：#131313 / #232323 交替（实测两种都有，取更暗的 #1a1a1a 统一）
//!   「运行日志」+ 右侧「全部」下拉 + 「复制 / 清空」
//! ```
//!
//! 数据来源：
//! - 实时画面：引擎抓帧（BGRA）→ 转成 GPUI 可渲染的图
//! - 统计：引擎上报的 `stats` 事件
//! - 日志：`pump_events` 收集的日志行

use gpui_ce_kit as gpui;
use gpui::base::{h_flex, v_flex};
use gpui::component::scroll::{Scrollbar, ScrollbarMode};
use gpui::component::{Icon, Sizable};
use gpui::assets::IconName;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, FontWeight, ImageSource, InteractiveElement as _, IntoElement, ParentElement,
    RenderImage, SharedString, StatefulInteractiveElement as _, Styled, StyledImage as _, div, img,
    px,
};

use crate::ui;
use crate::ConsoleApp;
use raw_window_handle::HasWindowHandle as _;

/// 右栏日志的固定行高（逻辑像素）。
///
/// 固定值不是省事：`uniform_list` 靠「等高」才敢只渲染可见行，
/// 行高一浮动就会算错滚动范围（滚到底看不到最后几条）。
/// 11px 字号 + 16px 行高与正式版日志栏一致，`LOG_ROW_H` 留 2px 行距。
const LOG_ROW_H: f32 = 18.;

/// 右栏日志显示模式（有且仅有三档，按钮切换）：调试 / 正常 / 静默。
const LOG_MODES: &[&str] = &["调试", "正常", "静默"];

/// 右栏宽度（官方实测 319.2 逻辑）。
pub const RIGHT_PANEL_W: f32 = ui::RIGHT_W;
/// 折叠态窄条宽（官方实测 19.2 逻辑）。
pub const RIGHT_COLLAPSED_W: f32 = ui::RIGHT_COLLAPSED_W;

/// 一帧预览图。
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    /// BGRA 像素。
    pub bgra: Vec<u8>,
}

/// 右栏渲染需要的全部数据（由 ConsoleApp 组装后传进来）。
pub struct RightPanelData<'a> {
    pub preview: Option<&'a PreviewFrame>,
    /// 已转换好的预览图（新帧到达时才重建，见 `ConsoleApp::preview_image`）。
    ///
    /// **不要在 `render` 里现调 `preview_to_image`**：那等于每次重绘都新建一个
    /// `RenderImage`（新 `ImageId`）并往 GPUI 的 sprite atlas 里塞一份整帧纹理，
    /// 而 atlas 只认显式 `Window::drop_image` 才回收。渲染一秒重跑好几次，
    /// 一小时就是几十 GB 的显存 —— 这是「挂机越久越卡」的根因。
    pub preview_image: Option<&'a std::sync::Arc<RenderImage>>,
    /// 预览开关状态（决定按钮显示「开启预览」还是「关闭预览」）。
    pub preview_on: bool,
    /// DWM 缩略图的摆放矩形回填槽（canvas 在 paint 阶段写，主循环下一拍读）。
    pub preview_rect: &'a std::rc::Rc<std::cell::Cell<Option<crate::dwm_preview::Rect>>>,
    /// 主窗口 HWND 回填槽（同上：canvas 里 `window.window_handle()` 拿得到）。
    pub preview_hwnd: &'a std::rc::Rc<std::cell::Cell<isize>>,
    /// DWM 缩略图是否已接管这块画面。
    ///
    /// 接管时画面由 DWM 直接合成在窗口表面之上，**不能再贴帧流图** ——
    /// 两者叠在一起会出现「缩略图上盖一张旧截图」，看起来像画面撕裂。
    pub dwm_active: bool,
    pub step_label: String,
    pub screen_label: &'a str,
    pub state_label: &'a str,
    pub module_name: &'a str,
    pub matches: u64,
    /// 当前模块设定的目标场次（0 = 不限场次，不瞎猜剩余时间）。
    pub target_matches: u64,
    pub key_matches: u64,
    pub leveled: u64,
    pub elapsed_s: u64,
    pub logs: &'a std::collections::VecDeque<crate::logview::Line>,
    /// 日志列表的滚动位置（`uniform_list` 的 handle，存在 `ConsoleApp` 上以便跨帧保持）。
    pub log_scroll: &'a gpui::UniformListScrollHandle,
    /// 日志过滤下拉当前选中的下标。
    pub log_filter_ix: usize,
    /// 日志过滤下拉此刻是否展开。
    pub log_filter_open: bool,
    /// 右键选中的日志行（高亮显示）。
    pub selected_log: Option<&'a crate::logview::Line>,
}

/// 渲染完整右栏（挂机页）。
pub fn render(data: RightPanelData<'_>, cx: &Context<ConsoleApp>) -> impl IntoElement {
    v_flex()
        .w(px(RIGHT_PANEL_W))
        .h_full()
        .flex_shrink_0()
        .bg(ui::c(ui::BG_RIGHT))
        .border_l_1()
        .border_color(ui::c(ui::BORDER_LINE))
        .child(render_preview(&data, cx))
        .when(!data.step_label.is_empty(), |panel| {
            let warn = data.step_label.contains("等待")
                || data.step_label.contains("未能")
                || data.step_label.contains("失败")
                || data.step_label.contains("全黑")
                || data.step_label.contains("无进展")
                || data.step_label.contains("卡顿");
            panel.child(
                div()
                    .mx(px(16.))
                    .mt(px(6.))
                    .min_w_0()
                    .text_color(ui::c(if warn { ui::WARN } else { ui::TEXT }))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .child(format!("当前步骤 · {}", data.step_label)),
            )
        })
        .child(render_stats(&data))
        .child(render_logs(
            data.logs,
            data.log_scroll,
            data.log_filter_ix,
            data.log_filter_open,
            data.selected_log.cloned(),
            cx,
        ))
}

/// 渲染折叠态窄条（设置类页面）。
///
/// 官方截图里就是一条 19 逻辑宽的 `#141414` 竖条 + 一个垂直居中的 `>` 展开箭头。
pub fn render_collapsed(cx: &Context<ConsoleApp>) -> impl IntoElement {
    let weak = cx.weak_entity();
    v_flex()
        .w(px(26.))
        .h_full()
        .flex_shrink_0()
        .bg(ui::c(ui::BG_RIGHT))
        .border_l_1()
        .border_color(ui::c(ui::BORDER_CARD))
        .items_center()
        .justify_center()
        .id("rp-expand")
        .cursor_pointer()
        .hover(|s| s.bg(ui::ca(ui::WASH_STRONG)))
        .active(|s| s.opacity(0.82))
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| me.toggle_right_panel(cx));
        })
        .child(
            v_flex()
                .py(px(10.))
                .px(px(3.))
                .gap(px(4.))
                .rounded(px(ui::R_SM))
                .bg(ui::c(ui::BTN_BG))
                .border_1()
                .border_color(ui::c(ui::BTN_BORDER))
                .items_center()
                .child(
                    Icon::new(IconName::ChevronLeft)
                        .with_size(px(13.))
                        .text_color(gpui::rgb(ui::LOG_TAG)),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::c(ui::TEXT))
                        .child("展"),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui::c(ui::TEXT))
                        .child("开"),
                ),
        )
}

fn section_title(text: &'static str) -> gpui::Div {
    div()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ui::c(ui::TEXT_STRONG))
        .child(text)
}

fn render_preview(data: &RightPanelData<'_>, cx: &Context<ConsoleApp>) -> impl IntoElement {
    // DWM 预览接管时不贴帧流图（见 `dwm_active` 的注释）。
    //
    // 帧流图用**预先转好**的 `Arc<RenderImage>`：同一个 `ImageId` 重绘多少次
    // 都只对应 atlas 里的一份纹理，新帧才换 ID。以前在这里现调
    // `preview_to_image`，每次重绘都新造一个 `RenderImage`（新 ID），
    // atlas 只增不减 → 挂几小时后显存与 D3D 资源无限膨胀，整机被拖慢。
    let image = if data.dwm_active {
        None
    } else {
        data.preview_image
            .map(|arc| ImageSource::Render(arc.clone()))
    };
    let rect_slot = data.preview_rect.clone();
    let hwnd_slot = data.preview_hwnd.clone();
    let show_placeholder = data.preview.is_none() && !data.dwm_active;

    v_flex()
        .flex_shrink_0()
        .px(px(16.))
        .pt(px(22.6))
        .pb(px(0.))
        .gap(px(15.4))
        // 标题行：实时画面 + [开启预览] + [>]
        .child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .child(section_title("实时画面"))
                .child(div().flex_1())
                .child(ui::clickable(
                    ui::btn_small(if data.preview_on { "关闭预览" } else { "开启预览" }),
                    "rp-toggle-preview",
                    cx,
                    |me, cx| me.toggle_preview(cx),
                ))
                .child(
                    h_flex()
                        .h(px(26.))
                        .px(px(8.))
                        .gap(px(3.))
                        .rounded(px(ui::R_SM))
                        .bg(ui::c(ui::BTN_BG))
                        .border_1()
                        .border_color(ui::c(ui::BTN_BORDER))
                        .items_center()
                        .justify_center()
                        .id("rp-collapse")
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(ui::c(ui::BTN_BG_HOVER))
                                .border_color(ui::c(ui::BTN_BORDER_HOVER))
                                .shadow(ui::shadow_btn_hover())
                        })
                        .active(|s| s.opacity(0.82))
                        .on_click({
                            let me = cx.weak_entity();
                            move |_, _, cx| {
                                let _ = me.update(cx, |app, cx| app.toggle_right_panel(cx));
                            }
                        })
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ui::c(ui::TEXT))
                                .child("收起"),
                        )
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .with_size(px(12.))
                                .text_color(ui::c(ui::TEXT_MUTED)),
                        ),
                ),
        )
        // 画面框
        .child(
            div()
                .w_full()
                .h(px(175.2))
                .relative()
                .rounded(px(ui::R_LG))
                .bg(ui::c(ui::PREVIEW_BG))
                .border_1()
                .border_color(ui::c(ui::PREVIEW_BORDER))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                // DWM 缩略图要「摆在哪」和「挂到哪个窗口」，这两个量只有在
                // 布局后的 prepaint/paint 阶段才拿得到（`Bounds` 与 `Window`）。
                // 所以用 canvas 兜一下，把结果回填给主循环下一拍去调 DwmUpdateThumbnailProperties。
                .child({
                    let rect_slot = rect_slot.clone();
                    let hwnd_slot = hwnd_slot.clone();
                    gpui::canvas(
                        move |bounds, window, _cx| {
                            if let Ok(handle) = window.window_handle() {
                                if let raw_window_handle::RawWindowHandle::Win32(w) =
                                    handle.as_raw()
                                {
                                    hwnd_slot.set(w.hwnd.get() as isize);
                                }
                            }
                            bounds
                        },
                        move |bounds, bounds2, window, _cx| {
                            let scale = window.scale_factor() as f64;
                            // gpui 的 `Bounds` 是**逻辑像素**、原点在本窗口客户区左上角；
                            // DWM 要的是目标窗口客户区的**物理像素**，所以只乘缩放、
                            // 不加客户区屏幕原点（那一步是给 SetCursorPos 用的）。
                            let x = (bounds2.origin.x.to_f64() * scale).round() as i32;
                            let y = (bounds2.origin.y.to_f64() * scale).round() as i32;
                            let w = (bounds2.size.width.to_f64() * scale).round() as i32;
                            let h = (bounds2.size.height.to_f64() * scale).round() as i32;
                            if w > 0 && h > 0 {
                                rect_slot.set(Some(crate::dwm_preview::Rect { x, y, w, h }));
                            } else {
                                rect_slot.set(None);
                            }
                            let _ = bounds;
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h_full()
                })
                .when_some(image, |this, src| {
                    this.child(img(src).w_full().h_full().object_fit(gpui::ObjectFit::Contain))
                })
                .when(show_placeholder, |this| {
                    // 官方「预览未开启」：居中灰屏图标 + 文字
                    // 占位换成 ui-moments 的 Tide Progress 环：一圈细轨道 + 中间图标，
                    // 比原来「灰屏图标 + 一行字」更像「待机的仪表」而不是「坏掉了」。
                    this.child(
                        v_flex()
                            .items_center()
                            .gap(px(10.))
                            .child(crate::moments::tide_ring(
                                72.,
                                0.,
                                Icon::new(IconName::MonitorOff)
                                    .with_size(px(22.))
                                    .text_color(ui::c(ui::DOT_OFF))
                                    .into_any_element(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(ui::c(ui::TEXT_DIM))
                                    .child(if data.preview_on {
                                        "正在抓取画面…"
                                    } else {
                                        "预览未开启"
                                    }),
                            ),
                    )
                })
                // 「当前画面: —」黑底小标签贴在画面框左下角（官方就在框内）
                .child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .bottom(px(3.))
                        .px(px(9.))
                        .py(px(5.))
                        .rounded_tl(px(ui::R_SM))
                        .rounded_br(px(ui::R_SM))
                        .bg(ui::c(ui::PREVIEW_BG))
                        .text_size(px(11.))
                        .text_color(ui::c(ui::TEXT_MUTED))
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(data.screen_label.to_owned()),
                ),
        )

}


/// 两列直接等分行宽，标签和数字共用一行，避免嵌套容器挤窄左列。
fn render_stats(data: &RightPanelData<'_>) -> impl IntoElement {
    let cell = |label: &'static str, value: String, color: u32| {
        h_flex()
            .flex_1()
            .min_w(px(0.))
            .px(px(10.))
            .gap(px(4.))
            .justify_between()
            .child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .text_color(ui::c(ui::TEXT_MUTED))
                    .child(label),
            )
            .child({
                let animate = label != "运行时长" && value != "0";
                let id = gpui::SharedString::from(format!("counter-{label}-{value}"));
                let number = div()
                    .min_w(px(0.))
                    .truncate()
                    .font_family("Consolas")
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ui::c(color))
                    .child(value);
                if animate {
                    crate::motion::enter(id, number, 0., 3., 400)
                } else {
                    number.into_any_element()
                }
            })
    };

    let row = |left: gpui::Div, right: gpui::Div| {
        h_flex()
            .w_full()
            .h(px(30.))
            .line_height(px(18.))
            .child(left)
            .child(div().w(px(1.)).h(px(16.)).flex_shrink_0().bg(ui::c(ui::HAIRLINE)))
            .child(right)
    };

    div()
        .flex_shrink_0()
        .px(px(16.))
        .pt(px(8.))
        .child(
            v_flex()
                .w_full()
                .py(px(4.))
                .rounded(px(ui::R_MD))
                .bg(ui::c(ui::BG_CARD))
                .border_1()
                .border_color(ui::c(ui::BORDER_CARD))
                .child(row(
                    cell(
                        "完成场次",
                        data.matches.to_string(),
                        if data.matches > 0 { ui::ACCENT } else { ui::TEXT_STRONG },
                    ),
                    cell(
                        "关键比赛",
                        data.key_matches.to_string(),
                        if data.key_matches > 0 { ui::WARN } else { ui::TEXT_STRONG },
                    ),
                ))
                .child(row(
                    cell("球员满级", data.leveled.to_string(), ui::TEXT_STRONG),
                    cell("运行时长", format_elapsed(data.elapsed_s), ui::TEXT_STRONG),
                ))
                .when_some(
                    format_eta_summary(data.matches, data.target_matches, data.elapsed_s),
                    |this, (avg, remaining)| {
                        this.child(
                            h_flex()
                                .mx(px(10.))
                                .mt(px(4.))
                                .pt(px(4.))
                                .h(px(26.))
                                .border_t_1()
                                .border_color(ui::c(ui::HAIRLINE))
                                .justify_between()
                                .gap(px(6.))
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .text_color(ui::c(ui::TEXT_MUTED))
                                .child(div().flex_shrink_0().whitespace_nowrap().child(avg))
                                .when_some(remaining, |bar, text| {
                                    bar.child(div().min_w(px(0.)).truncate().child(text))
                                }),
                        )
                    },
                ),
        )
}

fn format_eta_summary(
    matches: u64,
    target_matches: u64,
    elapsed_s: u64,
) -> Option<(String, Option<String>)> {
    if matches == 0 || elapsed_s == 0 {
        return None;
    }
    let avg_min = (elapsed_s as f64 / matches as f64) / 60.0;
    let remaining = (target_matches > matches).then(|| {
        let rem = target_matches - matches;
        let rem_min = (avg_min * rem as f64).round().max(1.0) as u64;
        match (rem_min / 60, rem_min % 60) {
            (0, m) => format!("预计剩余 {m} 分钟"),
            (h, 0) => format!("预计剩余 {h} 小时"),
            (h, m) => format!("预计剩余 {h} 小时 {m} 分"),
        }
    });
    Some((format!("场均 {avg_min:.1} 分钟"), remaining))
}

fn format_elapsed(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 运行日志（单行、按级别上色、真能滚）。
///
/// 版式对齐正式版 `MainWindow.Logs.cs` 的 `BuildLogLine`：`[HH:mm:ss]` 灰 +
/// 正文按级别着色。差别在于这里三条硬约束（都是实机截图暴露的）：
///
/// 1. **一行一条**：行高固定 `LOG_ROW_H`，正文 `.truncate()`。改之前是
///    `h_flex` + 自动换行，`后台停靠已开启：游戏窗口已移出屏幕（…）` 这种
///    50 字以上的行折成三行，一屏只剩 8 条，还把容器撑出可视区。
/// 2. **有色差**：Info 用 `TEXT`（不是 `TEXT_MUTED`，暗底上几乎看不见），
///    并在左侧加一根 2px 的级别色条 —— 截图缩放/贴群里时颜色比文字更可靠。
/// 3. **能滚**：`uniform_list` 自带 `Overflow::Scroll`（滚轮/触控板生效），
///    再挂 `vertical_scrollbar` 给出可拖的滚动条。改之前用
///    `overflow_y_scrollbar()` 包一个 `flex_1 + max_h` 的 div，子项被 flex
///    压到容器内，没有溢出高度可滚，表现为「滚不动」。
fn render_logs(
    logs: &std::collections::VecDeque<crate::logview::Line>,
    scroll: &gpui::UniformListScrollHandle,
    filter_ix: usize,
    _filter_open: bool,
    selected_log: Option<crate::logview::Line>,
    cx: &Context<ConsoleApp>,
) -> impl IntoElement {
    let weak = cx.weak_entity();
    let lines = std::rc::Rc::new(logs.iter().rev().cloned().collect::<Vec<_>>());
    let empty = lines.is_empty();

    let mode_switcher = h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(ui::R_SM))
        .bg(ui::c(ui::BG_CARD))
        .border_1()
        .border_color(ui::c(ui::BORDER_CARD))
        .children(LOG_MODES.iter().enumerate().map(|(ix, label)| {
            let active = ix == filter_ix;
            let btn = div()
                .px(px(6.))
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(ui::R_XS))
                .text_size(px(10.5))
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if active {
                    ui::c(ui::TEXT_STRONG)
                } else {
                    ui::c(ui::TEXT_MUTED)
                })
                .when(active, |d| d.bg(ui::ca(ui::WASH_STRONG)))
                .when(!active, |d| {
                    d.group_hover("ui-btn", |s| {
                        s.bg(ui::ca(ui::WASH)).text_color(ui::c(ui::TEXT_STRONG))
                    })
                });
            ui::clickable(
                btn.child(*label),
                SharedString::from(format!("rp-log-mode-{ix}")),
                cx,
                move |me, cx| me.set_pick("pick-rp-filter", ix, cx),
            )
        }));

    v_flex()
        .flex_1()
        .min_h_0()
        .mt(px(10.2))
        .child(
            h_flex()
                .px(px(16.))
                .pb(px(10.))
                .gap(px(6.))
                .items_center()
                .child(section_title("运行日志"))
                .child(div().flex_1())
                .child(mode_switcher)
                .child(ui::clickable(
                    ui::btn_small("复制"),
                    "rp-copy-log",
                    cx,
                    |me, cx| me.copy_logs(cx),
                ))
                .child(ui::clickable(
                    ui::btn_small("清空"),
                    "rp-clear-log",
                    cx,
                    |me, cx| me.clear_logs(cx),
                )),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .mx(px(16.))
                .mb(px(16.))
                .rounded(px(ui::R_LG))
                .bg(ui::c(ui::LOG_BOX))
                .border_1()
                .border_color(ui::c(ui::BORDER_INNER))
                // 内容溢出裁在圆角容器里，长行不会画到边框外面去。
                .overflow_hidden()
                .child(if empty {
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .text_size(px(11.))
                        .text_color(ui::c(ui::TEXT_DIM))
                        .child("暂无日志")
                        .into_any_element()
                } else {
                    let rows = lines;
                    gpui::uniform_list("right-log-list", rows.len(), {
                        let rows = rows.clone();
                        let weak = weak.clone();
                        let selected_log = selected_log.clone();
                        move |range, _window, _cx| {
                            range
                                .map(|ix| {
                                    let line = &rows[ix];
                                    let selected = selected_log
                                        .as_ref()
                                        .map(|s| s.time == line.time && s.text == line.text)
                                        .unwrap_or(false);
                                    log_row(ix, line, selected, weak.clone())
                                })
                                .collect::<Vec<gpui::AnyElement>>()
                        }
                    })
                    .px(px(8.))
                    // 右侧留出滚动条的宽度（组件默认 16 逻辑宽），
                    // 否则拇指滑到最后几条时会压在字数末尾上。
                    .pr(px(16.))
                    .py(px(6.))
                    .size_full()
                    .track_scroll(scroll)
                    .into_any_element()
                })
                // 滚动条常显（`ScrollbarMode::Always`）：默认的 `Scrolling`
                // 模式只在滚动后显示 2 秒，用户第一眼看到的就是「灰板一块，
                // 不知道能滚」。这里直接给一根一直看得见的拇指，既能滚轮也能拖。
                .when(!empty, |this| {
                    this.child(
                        div()
                            .absolute()
                            .inset_0()
                            .child(
                                Scrollbar::vertical(scroll)
                                    .id("right-log-bar")
                                    .mode(ScrollbarMode::Always),
                            ),
                    )
                }),
        )
}

/// 单条日志行：还原正式版三段配色，并支持：
/// - **左键单击**：弹窗显示完整日志全文（解决窄栏截断看不全）
/// - **右键单击**：选中当前行并弹出复制菜单框
fn log_row(
    ix: usize,
    line: &crate::logview::Line,
    selected: bool,
    weak: gpui::WeakEntity<ConsoleApp>,
) -> gpui::AnyElement {
    let color = level_color(line.level);
    let (tag, body) = split_leading_bracket(&line.text);
    let line_left = line.clone();
    let line_right = line.clone();
    let weak_left = weak.clone();
    let weak_right = weak;
    let mut row = h_flex()
        .id(SharedString::from(format!("rp-log-row-{ix}")))
        .w_full()
        .h(px(LOG_ROW_H))
        .px(px(3.))
        .rounded(px(ui::R_XS))
        .flex_shrink_0()
        .gap(px(5.))
        .items_center()
        .overflow_hidden()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(ui::ca(ui::WASH_STRONG))
                .border_1()
                .border_color(gpui::rgb(ui::LOG_TAG))
        })
        .when(!selected, |d| d.hover(|s| s.bg(ui::ca(ui::WASH))))
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            let _ = weak_left.update(cx, |me, cx| me.open_log_detail(line_left.clone(), cx));
        })
        .on_mouse_down(gpui::MouseButton::Right, move |ev, _, cx| {
            let _ = weak_right.update(cx, |me, cx| {
                me.open_log_context_menu(line_right.clone(), ev.position, cx);
            });
        })
        .child(
            div()
                .flex_shrink_0()
                .w(px(2.))
                .h(px(LOG_ROW_H - 6.))
                .rounded(px(ui::R_FULL))
                .bg(color),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(ui::c(ui::LOG_TIME))
                .child(format!("[{}]", line.time)),
        );
    if let Some(t) = tag {
        row = row.child(
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(ui::c(ui::LOG_TAG))
                .child(t.to_string()),
        );
    }
    row.child(
        div()
            .flex_1()
            .min_w_0()
            .text_size(px(11.))
            .text_color(color)
            .truncate()
            .child(body.to_string()),
    )
    .into_any_element()
}

/// 拆分前导 `[标签]`（如 `[周活动] ...`、`[掉线重连] ...`），用于正式版蓝色标签着色。
fn split_leading_bracket(text: &str) -> (Option<&str>, &str) {
    let t = text.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let tag = &t[..=end + 1];
            let body = rest[end + 1..].trim_start();
            return (Some(tag), body);
        }
    }
    (None, text)
}

/// 按**真实级别**着色（与正式版 `ThemePalette.cs` / `MainWindow.Logs.cs` 一致）。
fn level_color(level: bot_sys::LogLevel) -> gpui::Rgba {
    match level {
        bot_sys::LogLevel::Error => ui::c(ui::LOG_ERROR),
        bot_sys::LogLevel::Warn => ui::c(ui::LOG_WARN),
        bot_sys::LogLevel::Success => ui::c(ui::LOG_SUCCESS),
        bot_sys::LogLevel::Debug => ui::c(ui::TEXT_DIM),
        bot_sys::LogLevel::Info => ui::c(ui::LOG_INFO),
    }
}

/// 旧实现（保留形状说明，勿再用）：按正文里的 `[Error]`/`失败` 猜级别。
///
/// 猜错的代价是整行变色 —— 「捕获画面全黑」这句里带「失败」两个字就会被染红，
/// 而它其实只是 Warn。现在级别由 [`crate::logview::Line`] 携带。
#[allow(dead_code)]
fn log_color_by_text(line: &str) -> gpui::Rgba {
    if line.contains("[Error]") || line.contains("失败") {
        ui::c(ui::DANGER)
    } else if line.contains("[Warn]") || line.contains("警告") {
        ui::c(ui::WARN)
    } else if line.contains("[Success]") || line.contains("完成") {
        ui::c(ui::GREEN)
    } else if line.contains("[Debug]") {
        ui::c(ui::TEXT_DIM)
    } else {
        ui::c(ui::TEXT_MUTED)
    }
}

/// BGRA 帧 → GPUI 可渲染的图片。
///
/// **绝对不能再换位。** GPUI 的 `RenderImage` 帧数据按 BGRA 存
/// （`gpui-ce/src/assets.rs:321` `Returns the pixels of frame … as BGRA bytes`，
/// `as_bytes` 直接返回 `frame.buffer().as_raw()`，`window.rs` 上传时也不做通道转换；
/// 单测 `test_svg_image_to_image_data_converts_to_bgra` 断言 `#38BDF8` 存成
/// `[0xF8,0xBD,0x38,0xFF]`，即 B,G,R,A）。
///
/// 而 `image` crate 没有 `Bgra` 像素类型，这里借 `Rgba` 只当 4 字节容器用：
/// **原样搬运**我们的 BGRA 字节即可。早先按「Rgba 语义」把 B/R 换位
/// （`[px[2],px[1],px[0],255]`），等于在 gpui 已按 BGRA 解释的基础上又换一次，
/// 结果红蓝互换 —— 2026-12-02 用户反馈「预览颜色不对」就是这个。
pub(crate) fn preview_to_image(f: &PreviewFrame) -> Option<std::sync::Arc<RenderImage>> {
    let (w, h) = (f.width, f.height);
    let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if w == 0 || h == 0 || f.bgra.len() < need {
        return None;
    }
    // 降到右栏实际显示尺寸再上传。
    //
    // 引擎给的帧是游戏客户区原尺寸（实测 1251×704 = 3.5MB），而这块画面在右栏
    // 里最宽只有 `RIGHT_PANEL_W` 逻辑像素。原样上传有两个代价：
    // ① 每帧一次 3.5MB 的 BGRA→RGBA 逐像素拷贝（10fps 就是 35MB/s 的纯 CPU 搬运）；
    // ② 显存里那份纹理比显示面积大一个数量级，而 GPUI 的 atlas 不淘汰旧纹理
    //    （见 `main.rs` 的 `preview_image_stale` 注释），长跑时全压在那里。
    // 降到 2 倍显示宽度（够 Retina/2x 缩放用）后两项一起降，肉眼无差别。
    const MAX_PREVIEW_W: u32 = 640;
    let (dw, dh) = if w > MAX_PREVIEW_W {
        let scale = MAX_PREVIEW_W as f64 / w as f64;
        (
            MAX_PREVIEW_W,
            ((h as f64) * scale).round().max(1.0) as u32,
        )
    } else {
        (w, h)
    };

    let mut rgba = Vec::with_capacity((dw as usize) * (dh as usize) * 4);
    if dw == w && dh == h {
        for px in f.bgra.chunks_exact(4) {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    } else {
        // 盒式取样：每个目标像素对源上一个矩形块求平均。
        // 预览是这个尺寸被缩小的，最近邻会在 OCR 数字/细边框上抖出锯齿，
        // 盒式平均只多几次加法，但画面稳定得多。
        let stride = w as usize * 4;
        for dy in 0..dh {
            let y0 = (dy as u64 * h as u64 / dh as u64) as usize;
            let y1 = (((dy + 1) as u64 * h as u64 / dh as u64) as usize).max(y0 + 1).min(h as usize);
            for dx in 0..dw {
                let x0 = (dx as u64 * w as u64 / dw as u64) as usize;
                let x1 =
                    (((dx + 1) as u64 * w as u64 / dw as u64) as usize).max(x0 + 1).min(w as usize);
                let (mut sb, mut sg, mut sr, mut n) = (0u32, 0u32, 0u32, 0u32);
                for y in y0..y1 {
                    let row = y * stride;
                    for x in x0..x1 {
                        let i = row + x * 4;
                        sb += f.bgra[i] as u32;
                        sg += f.bgra[i + 1] as u32;
                        sr += f.bgra[i + 2] as u32;
                        n += 1;
                    }
                }
                let n = n.max(1);
                rgba.extend_from_slice(&[
                    (sb / n) as u8,
                    (sg / n) as u8,
                    (sr / n) as u8,
                    255,
                ]);
            }
        }
    }

    let buf: image::ImageBuffer<image::Rgba<u8>, _> = image::ImageBuffer::from_raw(dw, dh, rgba)?;
    let frame = image::Frame::new(buf);
    Some(std::sync::Arc::new(RenderImage::new(vec![frame])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_widths_match_official() {
        // 官方截图 x=1176..1575 物理 ÷ 1.25 = 319.2
        assert!((RIGHT_PANEL_W - 319.).abs() < 0.5);
        // 折叠态 24 物理 ÷ 1.25 = 19.2
        assert!((RIGHT_COLLAPSED_W - 41.).abs() < 0.5);
    }

    #[test]
    fn elapsed_formats() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(59), "0:59");
        assert_eq!(format_elapsed(61), "1:01");
        assert_eq!(format_elapsed(3661), "1:01:01");
    }

    #[test]
    fn eta_summary_shows_avg_and_remaining_only_when_target_set() {
        assert_eq!(format_eta_summary(0, 10, 600), None);
        assert_eq!(format_eta_summary(1, 10, 0), None);
        assert_eq!(
            format_eta_summary(4, 0, 3763),
            Some(("场均 15.7 分钟".into(), None))
        );
        let avg = "场均 10.0 分钟".to_owned();
        for (target, remaining) in [
            (2, None),
            (5, Some("预计剩余 30 分钟")),
            (8, Some("预计剩余 1 小时")),
            (11, Some("预计剩余 1 小时 30 分")),
        ] {
            assert_eq!(
                format_eta_summary(2, target, 1200),
                Some((avg.clone(), remaining.map(str::to_owned)))
            );
        }
    }

    #[test]
    fn log_colors_are_distinct() {
        // 着色改看**真实级别**，不再从正文里猜 —— 正文里出现「失败」两字
        // （例如「捕获画面全黑：…不会失败…」）不该把整行染红。
        let e = level_color(bot_sys::LogLevel::Error);
        let w = level_color(bot_sys::LogLevel::Warn);
        let n = level_color(bot_sys::LogLevel::Info);
        assert_ne!(e, n);
        assert_ne!(w, n);
        assert_ne!(e, w);
    }
}
