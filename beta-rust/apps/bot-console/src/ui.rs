//! 界面基调 —— 全部数值与颜色都是**从正式版截图逐像素量出来的**。
//!
//! ## 为什么硬编码颜色，而不是改 `Theme` JSON
//!
//! 官方界面是深色定调（`#1e1e1e` 底 + `#313131` 卡片 + `#2563eb` 强调）。
//! 改 `default-theme.json` 会连带影响 gpui-component 里所有组件的观感，
//! 想「只让这几块变」就得再写一堆覆盖规则。
//! 直接在元素上写色值最直白，也最容易对着截图逐个校正。
//!
//! ## 像素口径（重要）
//!
//! 官方截图 1575×975 是**物理像素**（`--shot-size 1260x780` × 1.25 DPI）。
//! 布局用逻辑像素，所以所有量到的值都要 **除以 1.25**：
//!
//! | 量到的物理值 | 逻辑值 | 用途 |
//! |---|---|---|
//! | 64 | 51.2 | 顶栏高 |
//! | 244 | 195.2 | 左栏宽 |
//! | 1176 | 940.8 | 挂机页右栏起点 |
//! | 399 | 319.2 | 挂机页右栏宽 |
//! | 24 | 19.2 | 设置类页面右栏折叠态宽 |

use gpui_ce_kit as gpui;
use gpui::component::{Icon, Sizable};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled, div, px, rgb,
};

/// 给任意控件套一层「真的能点」的容器。
///
/// ## 为什么需要这一层（踩过的坑）
///
/// gpui 的命中判定只认**最上层**那个 hitbox：内层元素一旦自己带 `cursor_pointer()`
/// （或任何 cursor 样式 / 监听），它就会插一个 hitbox 盖在外层之上，
/// 于是外层 `is_hovered()` 永远为 false —— 外层的 `on_click` 一次都不会触发。
///
/// 之前的写法正是：外层 `div().id().cursor_pointer().on_click(...)` 包着
/// `ui::btn_outline(...)`，而按钮自己也带 `cursor_pointer()`。
/// 结果就是「只有开关能点，其他全无反应」——开关内部是纯 `div()`，不插 hitbox。
///
/// 所以约定：**按钮外观函数一律不带 cursor，也不带 id；点击由本函数添加。**
pub fn clickable<E>(
    el: E,
    id: impl Into<ElementId>,
    cx: &gpui::Context<crate::ConsoleApp>,
    f: impl Fn(&mut crate::ConsoleApp, &mut gpui::Context<crate::ConsoleApp>) + 'static,
) -> gpui::AnyElement
where
    E: IntoElement,
{
    let weak = cx.weak_entity();
    div()
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| f(me, cx));
        })
        .child(el)
        .into_any_element()
}

// MARK: 颜色（取自 shot-*.png）

/// 应用底色 / 中栏底色。
pub const BG_APP: u32 = 0x1e1e1e;
/// 左栏底色（比中栏更暗一档）。
pub const BG_RAIL: u32 = 0x111111;
/// 右栏底色。
pub const BG_RIGHT: u32 = 0x141414;
/// 卡片底色。
pub const BG_CARD: u32 = 0x313131;
/// 卡片描边。
pub const BORDER_CARD: u32 = 0x3a3a3a;
/// 面板之间的 1px 分隔线。
pub const BORDER_LINE: u32 = 0x333333;
/// 卡片内部分隔线。
pub const BORDER_INNER: u32 = 0x3d3d3d;
/// 左栏导航选中块。
pub const BG_RAIL_SEL: u32 = 0x202020;
/// 顶栏页签选中块。
pub const BG_TAB_SEL: u32 = 0x2c2c2c;
/// 三级页签选中块。
pub const BG_SUBTAB_SEL: u32 = 0x3a3a3a;
/// 强调蓝（主按钮、左栏选中竖条、卡片标题竖条）。
pub const ACCENT: u32 = 0x2563eb;
/// 正文。
pub const TEXT: u32 = 0xc7c7c7;
/// 次级文字。
pub const TEXT_MUTED: u32 = 0x9a9a9a;
/// 更暗的说明文字。
pub const TEXT_DIM: u32 = 0x7a7a7a;
/// 白（标题、页签选中态）。
pub const TEXT_STRONG: u32 = 0xffffff;
/// 黄色警示。
pub const WARN: u32 = 0xfce100;
/// 蓝色说明 / 链接。
pub const INFO: u32 = 0x60cdff;
/// 开关轨道（开）。官方实测 `#60cdff` 浅蓝——与 `INFO` 同色但语义独立，
/// 主题表里要能单独调（浅色底上要压深，否则白钮看不见）。
pub const PILL_ON: u32 = 0x60cdff;
/// 开关轨道（关）。官方实测 `#5b5b5b` 中灰。
pub const PILL_OFF: u32 = 0x5b5b5b;
/// 开关圆钮。两种状态都是纯白（深色主题下也如此，官方原件如此）。
pub const PILL_KNOB: u32 = 0xffffff;
/// 绿点（环境就绪）。
pub const GREEN: u32 = 0x6ccb5f;
/// 浅蓝（hero 蓝点、卡片图标）。
pub const BLUE_ICON: u32 = 0x60a5fa;
/// 首页卡片图标块底色。
pub const ICON_TILE: u32 = 0x26343a;
/// 描边按钮底色 / 边框。
pub const BTN_BG: u32 = 0x2c2c2c;
pub const BTN_BORDER: u32 = 0x414141;
/// 代码块 / 只读框底色。
pub const BG_CODE: u32 = 0x232323;
/// 右栏数值块底。
pub const BG_TILE: u32 = 0x1a1a1a;
/// 输入框 / 下拉框填充。
pub const FIELD_BG: u32 = 0x3d3d3d;
/// 输入框 / 下拉框描边。
pub const FIELD_BORDER: u32 = 0x515151;
/// 卡片内的 1px 细分隔线（比 BORDER_INNER 更淡）。
pub const HAIRLINE: u32 = 0x434343;
/// 只读信息块底色（更新页版本块、反馈页 textarea）。
pub const BLOCK_BG: u32 = 0x4b4b4b;
/// 未就绪状态圆点。
pub const DOT_OFF: u32 = 0x5a5a5a;
/// 表格表头。
pub const TABLE_HEAD: u32 = 0x616161;
/// 日志正文框底色。
pub const LOG_BG: u32 = 0x2d2d2d;
/// 关于页子块底色。
pub const SUB_BLOCK: u32 = 0x2b2b2b;
/// 首页模块卡 hover 底色。
pub const CARD_HOVER: u32 = 0x232323;
/// 首页模块卡选中底色。
pub const CARD_ACTIVE: u32 = 0x262626;
/// 预览画面框描边。
pub const PREVIEW_BORDER: u32 = 0x323232;
/// 右栏日志框底色。
pub const LOG_BOX: u32 = 0x131313;
/// 顶栏页签 hover 底色。
pub const TAB_HOVER: u32 = 0x2a2a2a;

// MARK: 双 token 表（深色 / 浅色）
//
// 界面颜色全部硬编码成常量（见上），是为了对着正式版截图逐像素校正。
// 但这样「主题与外观」切换只能改 gpui 组件库自己的 Theme，看不出任何变化。
//
// 这里的做法：常量仍然只写一份（深色值，即官方基准），另配一张「深色值 → 浅色值」
// 对照表；渲染时把所有颜色过一遍 `t()`，深浅两套就都有了。
//
// - `dark` 开关是进程级，由 `set_dark()` 写入。
// - 单个窗口、单线程渲染，切换后 `cx.notify()` 重绘即生效，无需把 `dark`
//   一路穿过 `card()` / `note()` / `btn_*()` 的参数表（那会改近百个签名）。
// - 表里查不到的值原样返回，所以临时色（如 `#d9534f` 删除红）不受主题影响。

use std::sync::atomic::{AtomicBool, Ordering};

static DARK_MODE: AtomicBool = AtomicBool::new(true);

/// 当前是否深色。
pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

/// 切换深浅色。渲染函数在下一次重绘时读到新值。
pub fn set_dark(dark: bool) {
    DARK_MODE.store(dark, Ordering::Relaxed);
}

/// 深色值 → 当前主题下的实际色值。
///
/// 同时支持两种位宽：
/// - `0xRRGGBB`（不透明）→ 查浅色表
/// - `0xRRGGBBAA`（带 alpha，`moments` 的轨道/描边色）→ 只翻转 RGB、保留 alpha
pub fn t(dark_value: u32) -> u32 {
    if is_dark() {
        return dark_value;
    }
    if dark_value > 0x00ff_ffff {
        let alpha = dark_value & 0xff;
        let rgb_part = dark_value >> 8;
        let mapped = light_of(rgb_part);
        return (mapped << 8) | alpha;
    }
    light_of(dark_value)
}

/// `rgb()` 的主题感知版本：写深色值，深浅两套都能用。
pub fn c(dark_value: u32) -> gpui::Rgba {
    rgb(t(dark_value))
}

/// `rgba()` 的主题感知版本（参数是 `0xRRGGBBAA`）。
pub fn ca(dark_value: u32) -> gpui::Rgba {
    gpui::rgba(t(dark_value))
}

/// 浅色表：语义一一对应，只是把明度关系反过来。
fn light_of(dark_value: u32) -> u32 {
    const PAIRS: [(u32, u32); 45] = [
        (BG_APP, 0xf4f4f4),
        (BG_RAIL, 0xe8e8e8),
        (BG_RIGHT, 0xededed),
        (BG_CARD, 0xffffff),
        (BORDER_CARD, 0xdedede),
        (BORDER_LINE, 0xd6d6d6),
        (BORDER_INNER, 0xe2e2e2),
        (BG_RAIL_SEL, 0xdadada),
        (BG_TAB_SEL, 0xdcdcdc),
        (BG_SUBTAB_SEL, 0xdcdcdc),
        (TEXT, 0x2b2b2b),
        (TEXT_MUTED, 0x5f5f5f),
        (TEXT_DIM, 0x8a8a8a),
        (TEXT_STRONG, 0x111111),
        (WARN, 0x8a5d00),
        (INFO, 0x0a6ca6),
        (GREEN, 0x2e8b28),
        (BLUE_ICON, 0x2563eb),
        (ICON_TILE, 0xdbe7ec),
        (BTN_BG, 0xefefef),
        (BTN_BORDER, 0xcfcfcf),
        (BG_CODE, 0xf7f7f7),
        (BG_TILE, 0xeaeaea),
        (FIELD_BG, 0xf7f7f7),
        (FIELD_BORDER, 0xc9c9c9),
        (HAIRLINE, 0xe4e4e4),
        (BLOCK_BG, 0xe8e8e8),
        (DOT_OFF, 0xb0b0b0),
        (TABLE_HEAD, 0xe0e0e0),
        (LOG_BG, 0xf7f7f7),
        (SUB_BLOCK, 0xf4f4f4),
        (CARD_HOVER, 0xeaeaea),
        (CARD_ACTIVE, 0xe4e4e4),
        (PREVIEW_BORDER, 0xd0d0d0),
        (LOG_BOX, 0xfafafa),
        (TAB_HOVER, 0xe0e0e0),
        // 强调蓝在浅色底上需要压深一档，否则白字对比不足。
        (ACCENT, 0x1d4ed8),
        // 开关：白底上亮蓝会发飘，压深一档；关态灰在浅色底上也要提亮，
        // 否则看起来像一道黑边。圆钮保持白色（浅色底上改用更白的近白，避免糊在卡片上）。
        (PILL_ON, 0x0f7fc4),
        (PILL_OFF, 0xc4c4c4),
        (PILL_KNOB, 0xffffff),
        // ui-moments（moments.rs）那套 token。
        (crate::moments::SURFACE, 0xf6f6f7),
        (crate::moments::RAISED, 0xffffff),
        (crate::moments::INK, 0x111112),
        (crate::moments::MUTED, 0x6b6b70),
        (crate::moments::ON_ACCENT, 0xfafafa),
    ];
    for (dark, light) in PAIRS {
        if dark == dark_value {
            return light;
        }
    }
    dark_value
}

// MARK: 尺寸（逻辑像素）

/// 顶栏高。
pub const TOPBAR_H: f32 = 51.;
/// 左栏宽。
pub const RAIL_W: f32 = 195.;
/// 挂机页右栏宽。
pub const RIGHT_W: f32 = 319.;
/// 设置类页面的右栏折叠条宽。
pub const RIGHT_COLLAPSED_W: f32 = 41.;
/// 中栏左右内边距（卡片左描边距左栏 20 逻辑）。
pub const CONTENT_PAD: f32 = 20.;
/// 首页额外的左右缩进：官方内容从 x=348 物理（278.4 逻辑）起，
/// 左栏到 244（195.2）→ 首页左内边距 83 逻辑，比其它页多 63。
pub const HOME_EXTRA_PAD: f32 = 63.;
/// 首页两列之间的列间距（实测 54.4 逻辑）。
pub const HOME_COL_GAP: f32 = 28.8;
/// 首页模块卡图标块边长（实测 40 物理 = 32 逻辑）。
pub const ICON_TILE_S: f32 = 32.;
/// 卡片圆角。
pub const CARD_RADIUS: f32 = 8.;

// MARK: 小构件

/// 一张卡片：`#313131` 底 + `#3a3a3a` 1px 描边 + 8 圆角 + 内边距 18。
pub fn card() -> gpui::Div {
    gpui::base::v_flex()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(c(BG_CARD))
        .border_1()
        .border_color(c(BORDER_CARD))
        .p(px(16.))
}

/// 卡片标题：左侧 3px 蓝色竖条 + 15px 白色半粗字。
///
/// 正式版每张卡片标题都是这个样子（`x=295` 处量到 `#2563eb`）。
pub fn card_title(title: &'static str) -> gpui::Div {
    gpui::base::h_flex()
        .gap(px(9.))
        .items_center()
        .child(
            div()
                .w(px(3.))
                .h(px(15.))
                .rounded(px(1.5))
                .bg(c(ACCENT))
                .flex_shrink_0(),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(TEXT_STRONG))
                .child(title),
        )
}

/// 卡片内的分节小标题（无蓝色竖条，`本模块运行环境` 这类）。
pub fn card_subtitle(title: &'static str) -> gpui::Div {
    div()
        .text_size(px(12.5))
        .text_color(c(TEXT))
        .child(title)
}

/// 一行项目符号说明（`· 文字`）。
pub fn bullet(text: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .gap(px(6.))
        .items_start()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(c(TEXT))
                .flex_shrink_0()
                .child("·"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(c(TEXT))
                .child(text.into()),
        )
}

/// 普通说明文字（次级色，12px）。
pub fn note(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.5))
        .line_height(px(17.))
        .text_color(c(TEXT))
        .child(text.into())
}

/// 黄色警示文字。
pub fn warn(text: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .gap(px(6.))
        .items_start()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(c(WARN))
                .flex_shrink_0()
                .child("·"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(c(WARN))
                .child(text.into()),
        )
}

/// 蓝色项目符号说明（与 `bullet` 同构，只是换成 `#60cdff`）。
pub fn bullet_info(text: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .gap(px(6.))
        .items_start()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(c(INFO))
                .flex_shrink_0()
                .child("·"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(c(INFO))
                .child(text.into()),
        )
}

/// 开关药丸（自绘，36×19.2 圆角 9.6 + 16 圆钮）。
///
/// **配色取自官方原件的实测像素**（1575×975 截图取值）：
/// - 开：轨道 `#60cdff`（浅蓝），圆钮纯白，靠右；
/// - 关：轨道 `#5b5b5b`（中灰），圆钮纯白，靠左。
///
/// 之前的实现借了 moments 的「注墨开关」（注满时是**白**轨道 + 深色钮），
/// 与官方的「浅蓝 = 开」语义相反：同一份配置在两版界面里读出来的状态是反的，
/// 会让人以为开关没生效。现在按官方原件来，尺寸 45×24 物理 ÷ 1.25 = 36×19.2
/// 逻辑，圆钮 16 逻辑。
/// 行为（点击切换）仍由调用方挂 `on_click`。
pub fn pill(on: bool) -> gpui::Div {
    const W: f32 = 36.;
    const H: f32 = 19.2;
    const KNOB: f32 = 16.;
    const PAD: f32 = (H - KNOB) / 2.;
    // 用 `c()` 而不是 `rgb()`：浅色主题下轨道要跟着 token 表走，
    // 否则白底上会留一条刺眼的亮蓝/中灰深色条。
    let track = if on { c(PILL_ON) } else { c(PILL_OFF) };
    div()
        .w(px(W))
        .h(px(H))
        .rounded(px(H / 2.))
        .bg(track)
        .flex_shrink_0()
        .relative()
        .child(
            div()
                .absolute()
                .top(px(PAD))
                .left(px(if on { W - KNOB - PAD } else { PAD }))
                .size(px(KNOB))
                .rounded(px(KNOB / 2.))
                .bg(c(PILL_KNOB)),
        )
}

/// 就绪 / 未就绪圆点（环境检测面板用）。
pub fn dot(ready: bool) -> gpui::Div {
    div()
        .size(px(7.))
        .rounded(px(3.5))
        .flex_shrink_0()
        .bg(rgb(if ready { GREEN } else { 0x5a5a5a }))
}

/// 实心主按钮（蓝底白字，圆角 6，高 34）。
pub fn btn_primary(label: &'static str) -> gpui::Div {
    div()
        .h(px(34.))
        .px(px(20.))
        .rounded(px(6.))
        .bg(c(ACCENT))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .text_color(c(TEXT_STRONG))
        .child(label)
}

/// 小号主按钮（官方「一键测试换人」实测 36 物理高 = 28.8 逻辑，宽 92.8 逻辑）。
pub fn btn_primary_sm(label: &'static str) -> gpui::Div {
    div()
        .h(px(28.8))
        .px(px(14.))
        .rounded(px(4.8))
        .bg(c(ACCENT))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .text_color(c(TEXT_STRONG))
        .child(label)
}

/// 小号描边按钮（官方网络监测工具行按钮实测 34 物理高 = 27.2 逻辑）。
pub fn btn_sm_outline(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(27.2))
        .px(px(12.))
        .rounded(px(4.8))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .child(label.into())
}

/// 描边按钮（`#2c2c2c` 底 + `#414141` 边 + 白字，高 34）。
pub fn btn_outline(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(34.))
        .px(px(18.))
        .rounded(px(6.))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.))
        .text_color(c(TEXT_STRONG))
        .child(label.into())
}

/// 小号描边按钮（页内的「刷新 / 清空」这类，高 28）。
pub fn btn_outline_dim(label: &'static str) -> gpui::Div {
    gpui::base::h_flex()
        .h(px(34.))
        .px(px(18.))
        .rounded(px(6.))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(13.))
        .text_color(c(TEXT_DIM))
        .child(label)
}

pub fn btn_small(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(6.))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .child(label.into())
}

/// 下拉框外观（只读展示当前值，右侧 `chevrons-up-down`）。
/// 能点开的下拉选择器。
///
/// ## 为什么之前「点了没反应」
///
/// `dropdown()` 只是画了个长得像下拉的 `Div`：底色、描边、右端一个
/// `ChevronDown`，**没有任何点击逻辑**。33 个调用点全部如此，
/// 所以用户看到的是「所有下拉都点不开」。
///
/// ## 为什么用 `gpui::base::Popover` 而不是自己拼绝对定位
///
/// 下拉要浮在滚动容器之上、要自动避开窗口边缘、点外面要自动收起 ——
/// 这三件事 `Popover` 已经做对了（`Popup` + `deferred(POPUP_PRIORITY)` +
/// `on_mouse_down_out`）。自己拼要么被父级 `overflow` 裁掉，要么层叠顺序错。
///
/// ## `open` 为什么由调用方传入
///
/// `Popover` 内部的 open 存在 element state 里，选中某一项之后需要
/// **从内容层反过来关掉它**，而那条路径上只有 `&mut App`，拿不到
/// `Entity<PopoverState>`。所以「哪个下拉是开的」提升成应用级唯一状态
/// `ConsoleApp::select_open`：调用方把「我是不是那个开着的」传进来，
/// 选中/点外面都由 `on_open_change` 写回该状态，下一帧重新渲染即同步。
/// 下拉选择。`options` 与 `selected` 由调用方给出，`open` 是应用级展开状态。
///
/// **不要给 trigger 或选项再加 `on_click`/`cursor_pointer`**：`Popover` 自己处理展开
/// 与收起（内部 `on_mouse_down` + `stop_propagation`），外面再挂会把它的命中盖掉。
pub fn select(
    key: &'static str,
    value: impl Into<gpui::SharedString>,
    options: &'static [&'static str],
    selected: usize,
    width: f32,
    open: bool,
    cx: &gpui::Context<crate::ConsoleApp>,
    on_pick: impl Fn(&mut crate::ConsoleApp, usize, &mut gpui::Context<crate::ConsoleApp>)
        + 'static,
) -> gpui::AnyElement {
    // `&'static [&'static str]` 版本转成动态版本，避免同一条渲染逻辑写两遍。
    let owned: Vec<gpui::SharedString> = options.iter().map(|s| gpui::SharedString::from(*s)).collect();
    select_owned(key, value, owned, selected, width, open, cx, on_pick)
}

/// 动态选项版下拉（日志文件列表这类「选项随时间变」的地方用）。
pub fn select_owned(
    key: &'static str,
    value: impl Into<gpui::SharedString>,
    options: Vec<gpui::SharedString>,
    selected: usize,
    width: f32,
    open: bool,
    cx: &gpui::Context<crate::ConsoleApp>,
    on_pick: impl Fn(&mut crate::ConsoleApp, usize, &mut gpui::Context<crate::ConsoleApp>)
        + 'static,
) -> gpui::AnyElement {
    let me = cx.weak_entity();
    let trigger_value = value.into();
    let on_pick = std::rc::Rc::new(on_pick);
    let state_key = gpui::SharedString::from(key);

    gpui::base::Popover::new(key)
        .anchor(gpui::Anchor::TopLeft)
        .offset(px(4.))
        .open(open)
        .overlay_closable(true)
        .on_open_change({
            let me = me.clone();
            let state_key = state_key.clone();
            move |is_open, _window, cx| {
                let opening = *is_open;
                let state_key = state_key.clone();
                let _ = me.update(cx, |app, cx| {
                    app.select_open = if opening { Some(state_key) } else { None };
                    cx.notify();
                });
            }
        })
        .trigger_with(move |_open, _window, _cx| {
            dropdown(trigger_value.clone()).w(px(width)).into_any_element()
        })
        .content({
            let me = me.clone();
            let on_pick = on_pick.clone();
            // 选项列表要被 `content` 闭包持有（Popover 每次展开都会调它），
            // 所以这里 clone 一份进去，别指望借用外层。
            let options = options.clone();
            move |_state, _window, _cx| {
                let mut list = gpui::base::v_flex()
                    .min_w(px(width))
                    .py(px(4.))
                    .rounded(px(4.8))
                    .bg(c(BG_CARD))
                    .border_1()
                    .border_color(c(0x515151));
                for (ix, label) in options.iter().enumerate() {
                    let on = ix == selected;
                    let me = me.clone();
                    let on_pick = on_pick.clone();
                    let item_id = gpui::SharedString::from(format!("{key}-opt-{ix}"));
                    list = list.child(
                        div()
                            .id(item_id)
                            .h(px(26.4))
                            .px(px(10.))
                            .gap(px(6.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .rounded(px(3.6))
                            .when(on, |d| d.bg(c(BG_TAB_SEL)))
                            .hover(|s| s.bg(c(TAB_HOVER)))
                            .on_click(move |_, _window, cx| {
                                let _ = me.update(cx, |app, cx| {
                                    on_pick(app, ix, cx);
                                    // 选中即收起：清空应用级状态，下一帧传给
                                    // `Popover::open(false)`，由它 sync 内部状态。
                                    app.select_open = None;
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.8))
                                    .text_color(c(TEXT_STRONG))
                                    .child(label.clone()),
                            )
                            .when(on, |d| {
                                d.child(
                                    Icon::new(gpui::assets::IconName::Check)
                                        .with_size(px(12.))
                                        .text_color(c(ACCENT)),
                                )
                            }),
                    );
                }
                list.into_any_element()
            }
        })
        .into_any_element()
}

/// 日志级别标签 → 颜色（日志历史页与右栏共用一套）。
///
/// 返回 `None` 表示「不需要特殊色」，调用方用自己的默认前景色。
pub fn level_color(tag: &str) -> Option<gpui::Rgba> {
    match tag.trim().to_ascii_uppercase().as_str() {
        "ERROR" | "FATAL" => Some(c(0xf1707a)),
        "WARN" | "WARNING" => Some(c(WARN)),
        "OK" | "SUCCESS" => Some(c(GREEN)),
        "DEBUG" => Some(c(TEXT_DIM)),
        _ => None,
    }
}

pub fn dropdown(value: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .h(px(28.8))
        .px(px(12.))
        .gap(px(8.))
        .rounded(px(4.8))
        .bg(c(0x3d3d3d))
        .border_1()
        .border_color(c(0x515151))
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.8))
                .text_color(c(TEXT_STRONG))
                .child(value.into()),
        )
        .child(
            Icon::new(gpui::assets::IconName::ChevronDown)
                .with_size(px(14.))
                .text_color(c(TEXT)),
        )
}

/// 只读文本框（纯展示）。**能输入的地方不要用它**，用 [`text_input`]。
pub fn text_field(value: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(28.8))
        .px(px(10.))
        .rounded(px(6.))
        .bg(c(0x3d3d3d))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .child(value.into())
}

/// 可编辑文本框 —— 真正能打字的那种。
///
/// 外观复刻官方输入框（填 `#3d3d3d`、描边 `#515151`、圆角 4.8、高 28.8、字 12px），
/// 但内部是 `gpui_component` 的 `Input`，所以有光标、能选中、能粘贴、能 Tab 切换。
///
/// `width` 传 `None` 表示占满父容器（官方「输入 IP 或域名」那种 `flex_1`）。
///
/// ## 为什么 `Input` 自己的外观全关掉
///
/// `Input` 默认会画主题背景 + 主题描边 + focus ring，主题是 gpui-component 的
/// 通用观感（比官方深、圆角也大）。这里把它压成透明，外层用官方的配色套一层
/// 壳，视觉才和截图逐像素对得上。
pub fn text_input(
    state: &gpui::Entity<gpui::component::input::InputState>,
    width: Option<f32>,
) -> gpui::Div {
    let mut frame = div()
        .h(px(28.8))
        .px(px(8.))
        .rounded(px(4.8))
        .bg(c(0x3d3d3d))
        .border_1()
        .border_color(c(FIELD_BORDER))
        .flex()
        .items_center()
        .overflow_hidden();
    frame = match width {
        Some(w) => frame.w(px(w)).flex_shrink_0(),
        None => frame.w_full(),
    };
    frame.child(
        gpui::component::input::Input::new(state)
            .appearance(false)
            .bordered(false)
            .cleanable(false)
            .with_size(px(28.8))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(c(TEXT))
            .w_full(),
    )
}

/// 一行开关：左侧标题（+ 可选说明/黄字），右侧药丸。
pub fn switch_row(
    title: impl Into<gpui::SharedString>,
    on: bool,
    id: impl Into<ElementId>,
) -> gpui::Stateful<gpui::Div> {
    gpui::base::h_flex()
        .id(id)
        .w_full()
        .gap(px(12.))
        .items_center()
        .child(pill(on))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.8))
                .text_color(c(TEXT))
                .child(title.into()),
        )
}

/// 图标注图标块（首页模块卡的 40×40 深青灰方块）。
/// 卡片图标块：深青灰底 + 蓝色图标。官方 32×32 逻辑（40 物理）。
pub fn icon_tile(icon: gpui::assets::IconName) -> gpui::Div {
    div()
        .size(px(ICON_TILE_S))
        .rounded(px(8.))
        .bg(c(ICON_TILE))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            Icon::new(icon)
                .with_size(px(16.))
                .text_color(c(BLUE_ICON)),
        )
}

/// 首页 hero 的实心主按钮：官方 130×34.4 逻辑（162×43 物理），文字 12.8px。
pub fn btn_hero_primary(label: &'static str) -> gpui::Div {
    div()
        .w(px(130.))
        .h(px(34.4))
        .rounded(px(6.))
        .bg(c(ACCENT))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.8))
        .text_color(c(TEXT_STRONG))
        .child(label)
}

/// 首页 hero 的描边按钮：官方 117.6×35.2 逻辑（147×44 物理）。
pub fn btn_hero_outline(label: &'static str) -> gpui::Div {
    div()
        .w(px(117.6))
        .h(px(34.4))
        .rounded(px(6.))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.8))
        .text_color(c(TEXT_STRONG))
        .child(label)
}
