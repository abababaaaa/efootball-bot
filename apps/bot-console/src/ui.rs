//! 界面基调 —— 「圆角控制台」视觉语言。
//!
//! ## 这一版改了什么（v7.6 视觉重做）
//!
//! 旧版是照着正式版截图逐像素量的平直风格：8px 卡片圆角、6px 按钮圆角、
//! 灰底灰卡、几乎没有层次。新版按 Arke（文件管理器）+ Argus（任务管理器）
//! 的做法重做，核心四条：
//!
//! 1. 圆角分级（Arke 的 r_4 / r_8 / r_12 + R_FULL）：
//!    小控件 6、常规控件 8、卡片 12、浮动层 12、药丸 999。
//!    口号 outer minus padding equals inner：内层圆角永远比外层小一个内边距。
//! 2. 语义色从 ink 派生：不再到处硬编码「比底色亮一点」的灰，
//!    而是用 ink + alpha 派生 wash / line（见 WASH / WASH_STRONG）。
//! 3. 层次靠三层底色：ground（舞台）/ surface（卡片）/ overlay（浮层），
//!    侧栏比舞台再暗一档，卡片比舞台亮一档。
//! 4. 填充型控件不靠透明度表示状态：悬停/按下换成派生色（ACCENT_HOVER）。
//!
//! ## 为什么仍然硬编码颜色，而不是改 Theme JSON
//!
//! 改 default-theme.json 会连带影响 gpui-component 里所有组件的观感，
//! 想「只让这几块变」就得再写一堆覆盖规则。直接在元素上写色值最直白。
//!
//! ## 像素口径（重要）
//!
//! 历史截图 1575x975 是物理像素（--shot-size 1260x780 乘 1.25 DPI）。
//! 布局用逻辑像素，所以所有量到的值都要除以 1.25。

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
/// gpui 的命中判定只认最上层那个 hitbox：内层元素一旦自己带 cursor_pointer()
/// （或任何 cursor 样式 / 监听），它就会插一个 hitbox 盖在外层之上，
/// 于是外层 is_hovered() 永远为 false —— 外层的 on_click 一次都不会触发。
///
/// 所以约定：按钮外观函数一律不带 cursor，也不带 id；点击由本函数添加。
///
/// ## 悬停反馈也放在这一层
///
/// 外观函数返回的是普通 Div（没有 id），挂不了 .hover()。
/// 所以由本函数统一加一层 ink 淡洗（Arke 的 wash）：
/// 容器 rounded(R_MD) + overflow_hidden，悬停时在子元素下面铺一层
/// 4.5% 的 ink —— 描边按钮、图标钮、页签都能立刻有反馈，且不改动任何调用点。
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
        .group("ui-btn")
        .transitions(|t| t.bg(std::time::Duration::from_millis(100)).opacity(std::time::Duration::from_millis(80)))
        .flex_shrink_0()
        .rounded(px(R_MD))
        .cursor_pointer()
        .hover(|s| s.bg(ca(WASH)))
        .active(|s| s.opacity(0.82))
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| f(me, cx));
        })
        .child(el)
        .into_any_element()
}

// MARK: 颜色（Taste Skill + Impeccable：中性哑光碳黑 + 骨白文字 + 单一信号绿强调，零紫蓝渐变/零毛玻璃）

/// 舞台底色（中栏、顶栏）—— 纯中性深碳灰，去掉泛蓝 AI 模板底色。
pub const BG_APP: u32 = 0x0d0e11;
/// 左栏底色（比舞台沉一档）。
pub const BG_RAIL: u32 = 0x090a0c;
/// 右栏底色（遥测停靠区）。
pub const BG_RIGHT: u32 = 0x0a0b0e;
/// 主控制面 / 卡片底色。
pub const BG_CARD: u32 = 0x131519;
/// 卡片描边（克制 1px 建筑发丝线）。
pub const BORDER_CARD: u32 = 0x22252c;
/// 面板之间的 1px 分隔线。
pub const BORDER_LINE: u32 = 0x1b1d23;
/// 内部分隔线。
pub const BORDER_INNER: u32 = 0x20232a;
/// 左栏导航选中块。
pub const BG_RAIL_SEL: u32 = 0x181a20;
/// 顶栏页签选中块。
pub const BG_TAB_SEL: u32 = 0x181a20;
/// 三级页签选中块。
pub const BG_SUBTAB_SEL: u32 = 0x1c1f26;
/// 单一纪律强调色：球场信号绿（仅用于主操作按钮、运行中态与当前选中指示）。
pub const ACCENT: u32 = 0x22c55e;
/// 强调色悬停（微提亮，提供直观的浮起反馈）。
pub const ACCENT_HOVER: u32 = 0x34d46e;
/// 强调色按下。
pub const ACCENT_PRESSED: u32 = 0x15803d;
/// 强调色上的文字（深墨黑，在亮绿按钮上达 WCAG AAA 对比度）。
pub const ON_ACCENT: u32 = 0x05130a;
/// 正文（温润浅灰白）。
pub const TEXT: u32 = 0xd4d6dc;
/// 次级文字。
pub const TEXT_MUTED: u32 = 0x8e939e;
/// 三级元数据文字。
pub const TEXT_DIM: u32 = 0x626773;
/// 亮白（标题、关键数字、选中态）。
pub const TEXT_STRONG: u32 = 0xf4f5f7;
/// 琥珀警示黄（仅警告/暂停/关键比赛）。
pub const WARN: u32 = 0xf59e0b;
/// 信息辅助色（克制冷钢灰，不再用扎眼霓虹青抢主色）。
pub const INFO: u32 = 0x94a3b8;
/// 警示红（仅停止按钮、窗口关闭悬停与错误）。
pub const DANGER: u32 = 0xef4444;
/// 警示红悬停（略压深以保证白字高对比度）。
pub const DANGER_HOVER: u32 = 0xdc2626;
/// 警示红按下。
pub const DANGER_PRESSED: u32 = 0xb91c1c;
/// 开关轨道（开）。
pub const PILL_ON: u32 = 0x22c55e;
/// 开关轨道（关）。
pub const PILL_OFF: u32 = 0x2b2f38;
/// 开关圆钮。两种状态都是纯白。
pub const PILL_KNOB: u32 = 0xffffff;
/// 信号绿圆点（运行中 / 环境就绪）。
pub const GREEN: u32 = 0x22c55e;
/// 活跃图标色（柔和信号绿）。
pub const BLUE_ICON: u32 = 0x4ade80;
/// 图标块底色（低饱和中性面，避免廉价荧光发光）。
pub const ICON_TILE: u32 = 0x1a1d24;
/// 描边按钮底色 / 边框及悬停态。
pub const BTN_BG: u32 = 0x16181e;
pub const BTN_BG_HOVER: u32 = 0x20242d;
pub const BTN_BORDER: u32 = 0x282c35;
pub const BTN_BORDER_HOVER: u32 = 0x434a59;
/// 代码块 / 分段槽底色。
pub const BG_CODE: u32 = 0x0b0c0f;
/// 右栏数值块 / 徽章底色。
pub const BG_TILE: u32 = 0x111318;
/// 输入框 / 下拉框填充。
pub const FIELD_BG: u32 = 0x0f1115;
/// 输入框 / 下拉框描边。
pub const FIELD_BORDER: u32 = 0x282c35;
/// 1px 细分隔线。
pub const HAIRLINE: u32 = 0x1d2027;
/// 浮层 / 只读信息块底色。
pub const BLOCK_BG: u32 = 0x171920;
/// 未就绪状态圆点。
pub const DOT_OFF: u32 = 0x4b505c;
/// 表格表头。
pub const TABLE_HEAD: u32 = 0x16181e;
/// 日志正文框底色。
pub const LOG_BG: u32 = 0x0b0c0f;
/// 正式版日志三段配色（对齐 C# `MainWindow.Logs.cs` / `ThemePalette.cs`）：
/// - 时间戳 `[HH:mm:ss]`：固定暖橙 `#FFB86C`
/// - 前缀标签 `[模块]`：固定天蓝 `#6CB6FF`
/// - 正文：Info `#D6D6D6` / Success `#9BEBFF` / Warn `#FCE100` / Error `#FF99A4`
pub const LOG_TIME: u32 = 0xffb86c;
pub const LOG_TAG: u32 = 0x6cb6ff;
pub const LOG_INFO: u32 = 0xd6d6d6;
pub const LOG_SUCCESS: u32 = 0x9bebff;
pub const LOG_WARN: u32 = 0xfce100;
pub const LOG_ERROR: u32 = 0xff99a4;
/// 关于页子块底色。
pub const SUB_BLOCK: u32 = 0x13151a;
/// 首页模块卡 hover 底色。
pub const CARD_HOVER: u32 = 0x181b21;
/// 首页模块卡选中底色。
pub const CARD_ACTIVE: u32 = 0x1d2028;
/// 预览画面框描边。
pub const PREVIEW_BORDER: u32 = 0x242730;
/// 预览画面框的底色。
pub const PREVIEW_BG: u32 = 0x050608;
/// 右栏日志框底色。
pub const LOG_BOX: u32 = 0x08090c;
/// 顶栏页签 hover 底色。
pub const TAB_HOVER: u32 = 0x16181e;

/// ink 淡洗（悬停）：深色主题 = 亮 ink @4.5%，浅色主题下由 t() 翻成黑 @4.5%。
/// RGB 部分取 0xfdfdfd（任何其它 token 都不用的值），这样浅色表才能单独翻它。
pub const WASH: u32 = 0xfdfdfd0c;
/// ink 浓洗（按下 / 选中行）。
pub const WASH_STRONG: u32 = 0xfdfdfd17;

// MARK: 双 token 表（深色 / 浅色）
//
// 界面颜色全部硬编码成常量，是为了对着截图逐像素校正。
// 但这样「主题与外观」切换只能改 gpui 组件库自己的 Theme，看不出任何变化。
//
// 这里的做法：常量仍然只写一份（深色值），另配一张「深色值 -> 浅色值」
// 对照表；渲染时把所有颜色过一遍 t()，深浅两套就都有了。
//
// - dark 开关是进程级，由 set_dark() 写入。
// - 单个窗口、单线程渲染，切换后 cx.notify() 重绘即生效。
// - 表里查不到的值原样返回，所以临时色不受主题影响。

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

/// 深色值 -> 当前主题下的实际色值。
///
/// 同时支持两种位宽：
/// - 0xRRGGBB（不透明）-> 查浅色表
/// - 0xRRGGBBAA（带 alpha）-> 只翻转 RGB、保留 alpha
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

/// rgb() 的主题感知版本：写深色值，深浅两套都能用。
pub fn c(dark_value: u32) -> gpui::Rgba {
    rgb(t(dark_value))
}

/// rgba() 的主题感知版本（参数是 0xRRGGBBAA）。
pub fn ca(dark_value: u32) -> gpui::Rgba {
    gpui::rgba(t(dark_value))
}

/// 浅色表：语义一一对应，把明度关系反过来。
///
/// 用切片而不是定长数组：新增 token 时不用再数格子改 [..; N]。
fn light_of(dark_value: u32) -> u32 {
    const PAIRS: &[(u32, u32)] = &[
        (BG_APP, 0xf3f3f3),
        (BG_RAIL, 0xe9e9ea),
        (BG_RIGHT, 0xededee),
        (BG_CARD, 0xfbfbfb),
        (BORDER_CARD, 0xdedede),
        (BORDER_LINE, 0xdcdcdc),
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
        (DANGER, 0xc4314b),
        (DANGER_HOVER, 0xa8243d),
        (DANGER_PRESSED, 0x881b31),
        (GREEN, 0x2e8b28),
        (BLUE_ICON, 0x2563eb),
        (ICON_TILE, 0xdbe7ec),
        (BTN_BG, 0xefefef),
        (BTN_BG_HOVER, 0xe4e6eb),
        (BTN_BORDER, 0xcfcfcf),
        (BTN_BORDER_HOVER, 0xa3a9b5),
        (BG_CODE, 0xf7f7f7),
        (BG_TILE, 0xeaeaea),
        (FIELD_BG, 0xf7f7f7),
        (FIELD_BORDER, 0xc9c9c9),
        (HAIRLINE, 0xe4e4e4),
        (BLOCK_BG, 0xe8e8e8),
        (DOT_OFF, 0xb0b0b0),
        (TABLE_HEAD, 0xe0e0e0),
        (LOG_BG, 0xf7f7f7),
        (LOG_TIME, 0xc86400),
        (LOG_TAG, 0x0f6cbd),
        (LOG_INFO, 0x1a1a1a),
        (LOG_SUCCESS, 0x0f6cbd),
        (LOG_WARN, 0x9d5d00),
        (LOG_ERROR, 0xc42b1c),
        (SUB_BLOCK, 0xf4f4f4),
        (CARD_HOVER, 0xeaeaea),
        (CARD_ACTIVE, 0xe4e4e4),
        (PREVIEW_BORDER, 0xd0d0d0),
        (PREVIEW_BG, 0x000000),
        (LOG_BOX, 0xfafafa),
        (TAB_HOVER, 0xe0e0e0),
        // 浅色模式球场翠绿强调色压深一档，悬停进一步压深保证白字高对比度。
        (ACCENT, 0x059669),
        (ACCENT_HOVER, 0x047857),
        (ACCENT_PRESSED, 0x065f46),
        (PILL_ON, 0x059669),
        (PILL_OFF, 0xc4c4c4),
        (PILL_KNOB, 0xffffff),
        (ON_ACCENT, 0xffffff),
        // ui-moments（moments.rs）那套 token。
        (crate::moments::SURFACE, 0xf6f6f7),
        (crate::moments::RAISED, 0xffffff),
        (crate::moments::INK, 0x111112),
        (crate::moments::MUTED, 0x6b6b70),
        (crate::moments::ON_ACCENT, 0xfafafa),
        // ink 淡洗 / 浓洗在浅色主题下要变成黑@alpha：翻转它们的 RGB 部分。
        (0xfdfdfd, 0x000000),
    ];
    for &(dark, light) in PAIRS {
        if dark == dark_value {
            return light;
        }
    }
    dark_value
}

// MARK: 尺寸（逻辑像素）

/// 顶栏高（Arke h_bar = 48）。
pub const TOPBAR_H: f32 = 48.;
/// 左栏宽。
pub const RAIL_W: f32 = 195.;
/// 挂机页右栏宽。
pub const RIGHT_W: f32 = 319.;
/// 设置类页面的右栏折叠条宽。
pub const RIGHT_COLLAPSED_W: f32 = 41.;
/// 中栏左右内边距。
pub const CONTENT_PAD: f32 = 20.;
/// 首页额外的左右缩进。
pub const HOME_EXTRA_PAD: f32 = 63.;
/// 首页两列之间的列间距。
pub const HOME_COL_GAP: f32 = 28.8;
/// 首页模块卡图标块边长。
pub const ICON_TILE_S: f32 = 32.;
/// 卡片圆角（工业仪器克制圆角 8px，去泡沫 SaaS 大圆角）。
pub const CARD_RADIUS: f32 = 8.;

// MARK: 圆角分级（工业精密尺度：3 / 5 / 6 / 8）

/// 24px 以内的小控件：chip、徽章、keycap、缩略图。
pub const R_XS: f32 = 3.;
/// 26-30px 的小按钮、选项行。
pub const R_SM: f32 = 5.;
/// 30-36px 的常规控件：按钮、文本框、行、菜单行。
pub const R_MD: f32 = 6.;
/// 卡片、面板、预览框。
pub const R_LG: f32 = 8.;
/// 浮动层：下拉列表、对话框、toast。
pub const R_FLOAT: f32 = 8.;
/// 药丸 / 进度条。
pub const R_FULL: f32 = 999.;

// MARK: 阴影（GPUI 的 blur_radius 是高斯 sigma，不是 CSS blur）

/// 浮层阴影（下拉、弹出层）：贴地一层 + 悬空一层。
pub fn shadow_float() -> Vec<gpui::BoxShadow> {
    vec![
        gpui::BoxShadow::new(px(0.), px(1.), ca(0x00000059)).blur_radius(px(2.)),
        gpui::BoxShadow::new(px(0.), px(8.), ca(0x0000004d)).blur_radius(px(24.)),
    ]
}

/// 抬起的纸面（选中卡片、hero）。
pub fn shadow_raised() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow::new(px(0.), px(2.), ca(0x00000066)).blur_radius(px(8.))]
}

/// 按钮默认态克制微阴影（1px 贴地层次）。
pub fn shadow_btn() -> Vec<gpui::BoxShadow> {
    let alpha = if is_dark() { 0x00000033 } else { 0x0000001a };
    vec![gpui::BoxShadow::new(px(0.), px(1.), gpui::rgba(alpha)).blur_radius(px(2.))]
}

/// 按钮悬停态浮起微阴影（中性深影，无廉价彩色霓虹晕）。
pub fn shadow_btn_hover() -> Vec<gpui::BoxShadow> {
    let alpha = if is_dark() { 0x0000004d } else { 0x00000026 };
    vec![gpui::BoxShadow::new(px(0.), px(2.), gpui::rgba(alpha)).blur_radius(px(6.))]
}

/// Switch 白色滑块立体阴影。
pub fn shadow_knob() -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow::new(px(0.), px(1.), gpui::rgba(0x00000048)).blur_radius(px(3.))]
}

// MARK: 小构件

/// 一张卡片：surface 底 + 1px 描边 + 12 圆角 + 内边距 16（带 min_w_0 防溢出）。
pub fn card() -> gpui::Div {
    gpui::base::v_flex()
        .w_full()
        .min_w_0()
        .rounded(px(CARD_RADIUS))
        .bg(c(BG_CARD))
        .border_1()
        .border_color(c(BORDER_CARD))
        .p(px(16.))
}

/// 卡片标题（Impeccable 规范：去掉重复装饰竖条 `side-tab`，靠纯净字重与对比度立层级）。
pub fn card_title(title: &'static str) -> gpui::Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(TEXT_STRONG))
        .child(title)
}

/// Arke / Argus 风格状态徽章（胶囊圆角、微底色 + 细描边）。
pub fn badge(label: impl Into<gpui::SharedString>, accent_hex: u32) -> gpui::Div {
    div()
        .h(px(20.))
        .px(px(8.))
        .rounded(px(R_FULL))
        .bg(c(BG_TILE))
        .border_1()
        .border_color(c(BORDER_INNER))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(c(accent_hex))
        .child(label.into())
}

/// Argus 风格状态胶囊（圆点 + 运行态微光环 + 文本，用于顶栏与模块头运行态指示）。
pub fn status_pill(dot_hex: u32, label: impl Into<gpui::SharedString>) -> gpui::Div {
    let glowing = dot_hex == GREEN || dot_hex == WARN || dot_hex == DANGER;
    let ring_alpha = if is_dark() { 0x26 } else { 0x22 };
    let ring_color = gpui::rgba((t(dot_hex) << 8) | ring_alpha);
    gpui::base::h_flex()
        .h(px(22.))
        .px(px(9.))
        .gap(px(6.))
        .rounded(px(R_FULL))
        .bg(c(BG_TILE))
        .border_1()
        .border_color(if dot_hex == GREEN {
            gpui::rgba((t(GREEN) << 8) | 0x55)
        } else {
            c(BORDER_CARD)
        })
        .items_center()
        .flex_shrink_0()
        .child(
            div()
                .size(px(11.))
                .rounded(px(R_FULL))
                .when(glowing, |d| d.bg(ring_color))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    div()
                        .size(px(6.5))
                        .rounded(px(R_FULL))
                        .bg(c(dot_hex)),
                ),
        )
        .child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if dot_hex == GREEN {
                    c(TEXT_STRONG)
                } else {
                    c(TEXT)
                })
                .child(label.into()),
        )
}

/// 危险/停止态实心按钮（运行中翻转停止时高辨识度；配合 `clickable` 的 `ui-btn` 组提供悬停提亮与微阴影）。
pub fn btn_danger(label: &'static str) -> gpui::Div {
    div()
        .h(px(32.))
        .px(px(16.))
        .rounded(px(R_MD))
        .bg(c(DANGER))
        .shadow(shadow_btn())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xffffff))
        .group_hover("ui-btn", |s| {
            s.bg(c(DANGER_HOVER)).shadow(shadow_btn_hover())
        })
        .child(label)
}

/// 卡片内细分隔线。
pub fn divider() -> gpui::Div {
    div()
        .h(px(1.))
        .w_full()
        .flex_shrink_0()
        .bg(c(HAIRLINE))
}

pub fn switch_row_layout() -> gpui::Div {
    gpui::base::h_flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(8.))
        .min_h(px(30.))
}

/// 同行多项开关+关联控件的轻量内联组（无外框，避免卡片内“框套框”）。
pub fn switch_group() -> gpui::Div {
    gpui::base::h_flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(8.))
        .min_h(px(30.))
}

/// 同行多个 `switch_group` 之间的竖向发丝分隔线。
pub fn switch_sep() -> gpui::Div {
    div()
        .w(px(1.))
        .h(px(16.))
        .flex_shrink_0()
        .bg(c(HAIRLINE))
}

/// 可折叠的模块设置卡片。
pub fn accordion_card(
    key: &'static str,
    title: &'static str,
    summary: impl Into<gpui::SharedString>,
    expanded: bool,
    cx: &gpui::Context<crate::ConsoleApp>,
    content: impl IntoElement,
) -> gpui::AnyElement {
    let weak = cx.weak_entity();
    let primary = key == "mod-specific";
    let tone = match key {
        "mod-specific" => ACCENT,
        "mod-swap" | "mod-cn-extra" => WARN,
        _ => LOG_TAG,
    };
    let flat = key == "mod-cn-hints";
    let header = div()
        .id(gpui::SharedString::from(format!("acc-{key}")))
        .group("ui-acc")
        .w_full()
        .min_h(px(36.))
        .px(px(14.))
        .py(px(6.))
        .flex()
        .items_center()
        .gap(px(9.))
        .cursor_pointer()
        .rounded(px(R_SM))
        .hover(|s| s.bg(ca(WASH)))
        .active(|s| s.bg(ca(WASH_STRONG)))
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |me, cx| me.toggle_section(key, cx));
        })
        .when(!flat, |d| d.child(div().w(px(3.)).h(px(15.)).rounded(px(2.))
            .bg(c(tone))))
        .child(card_title(title).flex_shrink_0()
            .when(primary, |d| d.text_size(px(14.)).font_weight(FontWeight::BOLD))
            .when(!primary, |d| d.text_size(px(13.))).text_color(c(tone)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .text_color(c(TEXT_MUTED))
                .truncate()
                .child(summary.into()),
        )
        .child(
            gpui::base::h_flex()
                .flex_shrink_0()
                .h(px(24.))
                .px(px(8.))
                .gap(px(4.))
                .rounded(px(R_SM))
                .bg(c(BTN_BG))
                .border_1()
                .border_color(c(BTN_BORDER))
                .items_center()
                .group_hover("ui-acc", |s| {
                    s.bg(c(BTN_BG_HOVER)).border_color(c(BTN_BORDER_HOVER))
                })
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if expanded { c(TEXT) } else { rgb(LOG_TAG) })
                        .child(if expanded { "收起" } else { "展开" }),
                )
                .child(
                    Icon::new(if expanded {
                        gpui::assets::IconName::ChevronUp
                    } else {
                        gpui::assets::IconName::ChevronDown
                    })
                    .with_size(px(12.))
                    .text_color(if expanded { c(TEXT_MUTED) } else { rgb(LOG_TAG) }),
                ),
        );

    let mut box_el = gpui::base::v_flex()
        .w_full()
        .min_w_0()
        .when(flat, |d| d.border_t_1().border_color(c(BORDER_LINE)))
        .when(!flat, |d| d.rounded(px(CARD_RADIUS)).bg(c(BG_CARD)).border_1()
            .border_color(c(if primary && expanded { BTN_BORDER_HOVER } else { BORDER_CARD })))
        .child(header);

    box_el = box_el.child(
        div()
            .id(gpui::SharedString::from(format!("acc-body-{key}")))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when(!expanded, |d| d.h(px(0.)).opacity(0.))
            .transitions(|t| {
                t.h(std::time::Duration::from_millis(240))
                    .opacity(std::time::Duration::from_millis(160))
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(!flat, |d| {
                        d.px(px(16.))
                            .border_t_1()
                            .border_color(c(BORDER_CARD))
                            .py(px(10.))
                    })
                    .when(flat, |d| d.px(px(4.)).pt(px(6.)).pb(px(14.)))
                    .child(content),
            ),
    );

    box_el.into_any_element()
}

/// 卡片内的分节小标题（无竖条）。
pub fn card_subtitle(title: &'static str) -> gpui::Div {
    div()
        .text_size(px(12.5))
        .text_color(c(TEXT))
        .child(title)
}

/// 一行项目符号说明（点 + 文字）。
pub fn bullet(text: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .gap(px(6.))
        .items_start()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(c(TEXT_DIM))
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

/// 普通说明文字（次级色，11.5px）。
pub fn note(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.5))
        .line_height(px(17.))
        .text_color(c(TEXT_MUTED))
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

/// 蓝色项目符号说明。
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

/// 开关药丸（自绘，36x19.2 全圆角 + 16 圆钮）。
///
/// 配色语义：开 = 强调蓝轨道，关 = 中灰轨道，圆钮恒为纯白。
/// 行为（点击切换）仍由调用方挂 on_click。
pub fn pill(on: bool) -> gpui::Div {
    const W: f32 = 36.;
    const H: f32 = 19.2;
    const KNOB: f32 = 16.;
    const PAD: f32 = (H - KNOB) / 2.;
    let track = if on { c(PILL_ON) } else { c(PILL_OFF) };
    div()
        .w(px(W))
        .h(px(H))
        .rounded(px(H / 2.))
        .bg(track)
        .transitions(|t| t.bg(std::time::Duration::from_millis(160)))
        .border_1()
        .border_color(if on {
            c(PILL_ON)
        } else {
            c(BTN_BORDER)
        })
        .flex_shrink_0()
        .relative()
        .group_hover("ui-switch", |s| {
            s.border_color(if on {
                c(ACCENT_HOVER)
            } else {
                c(BTN_BORDER_HOVER)
            })
        })
        .child(
            div()
                .absolute()
                .top(px(PAD - 1.))
                .left(px(if on { W - KNOB - PAD - 1. } else { PAD - 1. }))
                .transitions(|t| t.left(std::time::Duration::from_millis(160)))
                .size(px(KNOB))
                .rounded(px(KNOB / 2.))
                .bg(c(PILL_KNOB))
                .shadow(shadow_knob()),
        )
}

/// 就绪 / 未就绪圆点（环境检测面板用；就绪态带微弱绿色外环）。
pub fn dot(ready: bool) -> gpui::Div {
    let ring = gpui::rgba((t(GREEN) << 8) | 0x26);
    div()
        .size(px(11.))
        .rounded(px(R_FULL))
        .when(ready, |d| d.bg(ring))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(
            div()
                .size(px(6.5))
                .rounded(px(R_FULL))
                .bg(c(if ready { GREEN } else { DOT_OFF })),
        )
}

/// 实心主按钮（球场翠绿底 + 高对比深翠字，圆角 6，高 32）。
pub fn btn_primary(label: &'static str) -> gpui::Div {
    div()
        .h(px(32.))
        .px(px(16.))
        .rounded(px(R_MD))
        .bg(c(ACCENT))
        .shadow(shadow_btn())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(ON_ACCENT))
        .group_hover("ui-btn", |s| {
            s.bg(c(ACCENT_HOVER)).shadow(shadow_btn_hover())
        })
        .child(label)
}

/// 小号主按钮（高 28，圆角 5）。
pub fn btn_primary_sm(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(R_SM))
        .bg(c(ACCENT))
        .shadow(shadow_btn())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(ON_ACCENT))
        .group_hover("ui-btn", |s| {
            s.bg(c(ACCENT_HOVER)).shadow(shadow_btn_hover())
        })
        .child(label.into())
}

/// 小号描边按钮（高 27.2，圆角 5）。
pub fn btn_sm_outline(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(27.2))
        .px(px(12.))
        .rounded(px(R_SM))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .group_hover("ui-btn", |s| {
            s.bg(c(BTN_BG_HOVER))
                .border_color(c(BTN_BORDER_HOVER))
                .text_color(c(TEXT_STRONG))
                .shadow(shadow_btn_hover())
        })
        .child(label.into())
}

/// 描边按钮（石板底 + 细描边 + 亮字，高 32，圆角 6）。
pub fn btn_outline(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(32.))
        .px(px(13.))
        .rounded(px(R_MD))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.5))
        .text_color(c(TEXT_STRONG))
        .group_hover("ui-btn", |s| {
            s.bg(c(BTN_BG_HOVER))
                .border_color(c(BTN_BORDER_HOVER))
                .shadow(shadow_btn_hover())
        })
        .child(label.into())
}

/// 次要描边按钮（字用 TEXT_MUTED，高 32）。
pub fn btn_outline_dim(label: &'static str) -> gpui::Div {
    gpui::base::h_flex()
        .h(px(32.))
        .px(px(13.))
        .rounded(px(R_MD))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(12.5))
        .text_color(c(TEXT_MUTED))
        .group_hover("ui-btn", |s| {
            s.bg(c(BTN_BG_HOVER))
                .border_color(c(BTN_BORDER_HOVER))
                .text_color(c(TEXT_STRONG))
                .shadow(shadow_btn_hover())
        })
        .child(label)
}

/// 小号描边按钮（高 28，圆角 5）。
pub fn btn_small(label: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(R_SM))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .group_hover("ui-btn", |s| {
            s.bg(c(BTN_BG_HOVER))
                .border_color(c(BTN_BORDER_HOVER))
                .text_color(c(TEXT_STRONG))
                .shadow(shadow_btn_hover())
        })
        .child(label.into())
}

/// 下拉选择。options 与 selected 由调用方给出，open 是应用级展开状态。
///
/// 不要给 trigger 或选项再加 on_click / cursor_pointer：Popover 自己处理展开
/// 与收起（内部 on_mouse_down + stop_propagation），外面再挂会把它的命中盖掉。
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
        .trigger_with(move |is_open, _window, _cx| {
            dropdown(trigger_value.clone())
                .w(px(width))
                .when(is_open, |d| d.border_color(c(ACCENT)))
                .into_any_element()
        })
        .content({
            let me = me.clone();
            let on_pick = on_pick.clone();
            let options = options.clone();
            move |_state, _window, _cx| {
                let mut list = gpui::base::v_flex()
                    .min_w(px(width))
                    .p(px(4.))
                    .rounded(px(R_FLOAT))
                    .bg(c(BLOCK_BG))
                    .border_1()
                    .border_color(c(BTN_BORDER))
                    .shadow(shadow_float());
                for (ix, label) in options.iter().enumerate() {
                    let on = ix == selected;
                    let me = me.clone();
                    let on_pick = on_pick.clone();
                    let item_id = gpui::SharedString::from(format!("{key}-opt-{ix}"));
                    list = list.child(
                        div()
                            .id(item_id)
                            .h(px(28.))
                            .px(px(10.))
                            .gap(px(6.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .rounded(px(R_SM))
                            .when(on, |d| d.bg(c(BG_SUBTAB_SEL)))
                            .hover(|s| s.bg(c(TAB_HOVER)))
                            .active(|s| s.bg(ca(WASH_STRONG)))
                            .on_click(move |_, _window, cx| {
                                let _ = me.update(cx, |app, cx| {
                                    on_pick(app, ix, cx);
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

/// 日志级别标签 -> 颜色（日志历史页与右栏共用一套）。
///
/// 返回 None 表示「不需要特殊色」，调用方用自己的默认前景色。
pub fn level_color(tag: &str) -> Option<gpui::Rgba> {
    match tag.trim().to_ascii_uppercase().as_str() {
        "ERROR" | "FATAL" => Some(c(DANGER)),
        "WARN" | "WARNING" => Some(c(WARN)),
        "OK" | "SUCCESS" => Some(c(GREEN)),
        "DEBUG" => Some(c(TEXT_DIM)),
        _ => None,
    }
}

/// 下拉框外观（只读展示当前值，右侧 ChevronDown）。
pub fn dropdown(value: impl Into<gpui::SharedString>) -> gpui::Div {
    gpui::base::h_flex()
        .h(px(28.8))
        .px(px(12.))
        .gap(px(8.))
        .rounded(px(R_MD))
        .bg(c(FIELD_BG))
        .border_1()
        .border_color(c(FIELD_BORDER))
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
                .text_color(c(TEXT_MUTED)),
        )
}

/// 只读文本框（纯展示）。能输入的地方不要用它，用 text_input。
pub fn text_field(value: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .h(px(28.8))
        .px(px(10.))
        .rounded(px(R_MD))
        .bg(c(FIELD_BG))
        .border_1()
        .border_color(c(FIELD_BORDER))
        .flex()
        .items_center()
        .text_size(px(12.))
        .text_color(c(TEXT))
        .child(value.into())
}

/// 可编辑文本框 —— 真正能打字的那种。
///
/// 内部是 gpui_component 的 Input（有光标、能选中、能粘贴、能 Tab 切换），
/// Input 自己的外观全关掉，外层套一层我们的壳。
///
/// width 传 None 表示占满父容器。
pub fn text_input(
    state: &gpui::Entity<gpui::component::input::InputState>,
    width: Option<f32>,
) -> gpui::Div {
    let mut frame = div()
        .h(px(28.8))
        .px(px(8.))
        .rounded(px(R_MD))
        .bg(c(FIELD_BG))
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

/// 国服 / 国际服高对比度服区徽章（珊瑚红 vs 青绿，全局搜索联想 / 任务编排 / 执行记录复用）。
pub fn region_pill(cn: bool) -> gpui::Div {
    div()
        .h(px(18.))
        .px(px(6.))
        .flex_shrink_0()
        .rounded(px(R_FULL))
        .border_1()
        .bg(if cn { rgb(0x3a151e) } else { rgb(0x0c2d27) })
        .border_color(if cn { rgb(0xa33349) } else { rgb(0x1f7360) })
        .text_color(if cn { rgb(0xfda4af) } else { rgb(0x5eead4) })
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .items_center()
        .justify_center()
        .child(if cn { "国服" } else { "国际服" })
}

/// 通用类别徽章（设置 / 工具 / 页面）。
pub fn category_pill(label: &'static str) -> gpui::Div {
    div()
        .h(px(18.))
        .px(px(6.))
        .flex_shrink_0()
        .rounded(px(R_FULL))
        .border_1()
        .bg(rgb(0x162235))
        .border_color(rgb(0x2e4c78))
        .text_color(rgb(0x93c5fd))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .flex()
        .items_center()
        .justify_center()
        .child(label)
}

/// 一行开关：左侧药丸，右侧标题（自带整行悬停与按压反馈）。
pub fn switch_row(
    title: impl Into<gpui::SharedString>,
    on: bool,
    id: impl Into<ElementId>,
) -> gpui::Stateful<gpui::Div> {
    gpui::base::h_flex()
        .id(id)
        .group("ui-switch")
        .w_full()
        .px(px(4.))
        .py(px(1.5))
        .rounded(px(R_SM))
        .gap(px(12.))
        .items_center()
        .cursor_pointer()
        .hover(|s| s.bg(ca(WASH)))
        .active(|s| s.bg(ca(WASH_STRONG)))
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

/// 卡片图标块：强调淡洗底 + 绿色图标，32x32 圆角 10。
pub fn icon_tile(icon: gpui::assets::IconName) -> gpui::Div {
    div()
        .size(px(ICON_TILE_S))
        .rounded(px(10.))
        .bg(c(ICON_TILE))
        .border_1()
        .border_color(c(BORDER_INNER))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(icon).with_size(px(16.)).text_color(c(BLUE_ICON)))
}

/// 首页 hero 的实心主按钮：130x34.4 逻辑，圆角 6。
pub fn btn_hero_primary(label: &'static str) -> gpui::Div {
    div()
        .w(px(130.))
        .h(px(34.4))
        .rounded(px(R_MD))
        .bg(c(ACCENT))
        .shadow(shadow_btn())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.8))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(ON_ACCENT))
        .group_hover("ui-btn", |s| {
            s.bg(c(ACCENT_HOVER)).shadow(shadow_btn_hover())
        })
        .child(label)
}

/// 首页 hero 的描边按钮：117.6x34.4 逻辑，圆角 6。
pub fn btn_hero_outline(label: &'static str) -> gpui::Div {
    div()
        .w(px(117.6))
        .h(px(34.4))
        .rounded(px(R_MD))
        .bg(c(BTN_BG))
        .border_1()
        .border_color(c(BTN_BORDER))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.8))
        .text_color(c(TEXT_STRONG))
        .group_hover("ui-btn", |s| {
            s.bg(c(BTN_BG_HOVER))
                .border_color(c(BTN_BORDER_HOVER))
                .shadow(shadow_btn_hover())
        })
        .child(label)
}

// MARK: 对比色语义标签与提示框（对齐日志配色体系：前缀/状态/风险一眼可辨）

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warn,
    Danger,
    Accent,
}

impl Tone {
    fn fg(self) -> u32 {
        match self {
            Self::Info => LOG_TAG,
            Self::Success => GREEN,
            Self::Warn => LOG_TIME,
            Self::Danger => LOG_ERROR,
            Self::Accent => LOG_SUCCESS,
        }
    }

    fn bg(self) -> u32 {
        if is_dark() {
            match self {
                Self::Info => 0x132030,
                Self::Success => 0x0f2418,
                Self::Warn => 0x261c0d,
                Self::Danger => 0x281318,
                Self::Accent => 0x10232b,
            }
        } else {
            match self {
                Self::Info => 0xe6f1fc,
                Self::Success => 0xe4f7ec,
                Self::Warn => 0xfdf3df,
                Self::Danger => 0xfde8ec,
                Self::Accent => 0xe6f7fb,
            }
        }
    }

    fn border(self) -> u32 {
        if is_dark() {
            match self {
                Self::Info => 0x244266,
                Self::Success => 0x1d5034,
                Self::Warn => 0x5c3f14,
                Self::Danger => 0x622634,
                Self::Accent => 0x1e4c5e,
            }
        } else {
            match self {
                Self::Info => 0x9cc5f0,
                Self::Success => 0x8ad9ab,
                Self::Warn => 0xe9c47c,
                Self::Danger => 0xeba1ae,
                Self::Accent => 0x8ed4e6,
            }
        }
    }

    fn fg_color(self) -> gpui::Rgba {
        if is_dark() {
            rgb(self.fg())
        } else {
            rgb(match self {
                Self::Info => 0x1d5fa7,
                Self::Success => 0x15803d,
                Self::Warn => 0xb45309,
                Self::Danger => 0xb91c1c,
                Self::Accent => 0x0e7490,
            })
        }
    }
}

/// 紧凑语义徽章（用于前缀、状态、风险、推荐标签）。
pub fn tag_pill(label: impl Into<gpui::SharedString>, tone: Tone) -> gpui::Div {
    div()
        .px(px(6.5))
        .py(px(1.5))
        .rounded(px(R_XS))
        .bg(rgb(tone.bg()))
        .border_1()
        .border_color(rgb(tone.border()))
        .flex_shrink_0()
        .text_size(px(10.5))
        .line_height(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(tone.fg_color())
        .child(label.into())
}

/// 单行带对比色前缀标签的说明条（`[作用]` / `[操作提示]` / `[注意]`）。
pub fn tip_row(
    prefix: &'static str,
    tone: Tone,
    text: impl Into<gpui::SharedString>,
) -> gpui::Div {
    gpui::base::h_flex()
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .items_start()
        .child(div().pt(px(1.)).flex_shrink_0().child(tag_pill(prefix, tone)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.8))
                .line_height(px(17.5))
                .text_color(c(TEXT))
                .child(text.into()),
        )
}

/// 醒目对比色提示框（左 3px 语义色条 + 标签 + 标题 + 正文）。
pub fn callout_box(
    prefix: &'static str,
    tone: Tone,
    title: impl Into<gpui::SharedString>,
    body: impl Into<gpui::SharedString>,
) -> gpui::Div {
    gpui::base::v_flex()
        .w_full()
        .min_w_0()
        .px(px(12.))
        .py(px(9.))
        .gap(px(4.))
        .rounded(px(R_MD))
        .bg(rgb(tone.bg()))
        .border_1()
        .border_color(rgb(tone.border()))
        .border_l_3()
        .child(
            gpui::base::h_flex()
                .w_full()
                .min_w_0()
                .gap(px(7.))
                .items_center()
                .flex_wrap()
                .child(tag_pill(prefix, tone))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone.fg_color())
                        .child(title.into()),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(11.5))
                .line_height(px(17.5))
                .text_color(c(TEXT))
                .child(body.into()),
        )
}

/// 带彩色前缀和彩色状态徽章的结构化状态行（用于手柄后端等状态展示）。
pub fn status_kv_row(
    prefix: &'static str,
    status_label: impl Into<gpui::SharedString>,
    tone: Tone,
    detail: impl Into<gpui::SharedString>,
) -> gpui::Div {
    gpui::base::h_flex()
        .w_full()
        .min_w_0()
        .py(px(3.))
        .gap(px(8.))
        .items_center()
        .flex_wrap()
        .child(
            div()
                .w(px(62.))
                .flex_shrink_0()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(TEXT_MUTED))
                .child(prefix),
        )
        .child(tag_pill(status_label, tone))
        .child(
            div()
                .flex_1()
                .min_w(px(120.))
                .text_size(px(11.2))
                .line_height(px(16.))
                .text_color(c(TEXT_DIM))
                .child(detail.into()),
        )
}
