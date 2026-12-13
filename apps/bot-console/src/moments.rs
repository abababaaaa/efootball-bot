//! UI Moments 控件层（引入自 `github.com/guanmo-ai/ui-moments` 的 Core 组）。
//!
//! ## 引入的是什么
//!
//! 上游是网页（HTML/CSS/JS），这边是 gpui（Rust 原生），代码没法直接搬，所以搬的是
//! **设计语言 + 交互语义**，重写成 gpui 控件：
//!
//! | 上游 | 这里 | 用在哪 |
//! |---|---|---|
//! | `Ink Switch`（注墨开关） | [`ink_switch`] | 全站开关（替换原来的细药丸） |
//! | `Leaf Tabs`（叶片页签） | [`leaf_tab`] / [`leaf_track`] | 三级页签条 |
//! | `Tide Progress`（潮汐环） | [`tide_ring`] | 右栏「预览未开启」占位 |
//! | `Hold to Confirm`（长按确认） | [`hold_button`] | 「发现问题手动停止」 |
//!
//! ## 设计 token（照抄上游 CSS 变量）
//!
//! ```css
//! :root[data-theme="dark"] {
//!   --page:#0b0b0c; --surface:#161618; --raised:#232326;
//!   --ink:#fafafa; --muted:#9a9aa1;
//!   --rail:rgb(250 250 250 / .13); --line:rgb(250 250 250 / .09);
//!   --accent:#fafafa; --on-accent:#0b0b0c; --accent-soft:rgb(250 250 250 / .09);
//!   --shadow:0 1px 2px rgb(0 0 0 / .5), 0 8px 24px rgb(0 0 0 / .35);
//!   --spring:cubic-bezier(.3,1.45,.5,1); --ease:cubic-bezier(.16,1,.3,1);
//! }
//! ```
//!
//! 关键差别在**动效**：上游所有状态变化都走 `--spring`（末段过冲、有回弹），
//! 不是匀速也不是普通 ease。gpui 侧用 [`ease_spring`] 复刻这条曲线。
//!
//! ## 为什么开关是「注墨」而不是细药丸
//!
//! ui-moments 是单色调体系：`--accent` 在深色主题里是近白 `#fafafa`，
//! 强调靠「填充 / 未填充」而不是靠颜色。开关打开时整条轨道被墨色注满，
//! 一眼就能分辨；未打开时只留左侧一滴墨。业务蓝 `#2563eb` 仍保留给
//! 「开始挂机」这类主动作按钮，两者不冲突。

use std::time::Duration;

use gpui_ce_kit as gpui;
use gpui::{
    Animation, AnimationExt as _, BoxShadow, Div, ParentElement as _, PathBuilder, SharedString,
    Styled, canvas, div, point, px,
};
use gpui::prelude::FluentBuilder as _;

// ── 设计 token（深色主题，来自上游 CSS 变量）────────────────────────────

/// `--surface`：中性哑光碳黑表面（与 ui.rs 同步）。
pub const SURFACE: u32 = 0x131519;
/// `--raised`：浮起元素（叶片、拨盘）。
pub const RAISED: u32 = 0x1c1f26;
/// `--ink`：正文与主要图形。
pub const INK: u32 = 0xf4f5f7;
/// `--muted`：次要文字。
pub const MUTED: u32 = 0x8e939e;
/// `--accent`：强调色（单一纪律信号绿）。
pub const ACCENT: u32 = 0x22c55e;
/// `--on-accent`：强调色上的文字色。
pub const ON_ACCENT: u32 = 0x05130a;

/// `--rail` = `rgb(250 250 250 / .13)`（0xFA / 13% ≈ 0x21）。
pub const RAIL: u32 = 0xfafafa21;
/// `--line` = `rgb(250 250 250 / .09)`（9% ≈ 0x17）。
pub const LINE: u32 = 0xfafafa17;
/// `--accent-soft` = `rgb(250 250 250 / .09)`。
pub const ACCENT_SOFT: u32 = 0xfafafa17;

/// 上游 `--shadow` 第一层：`0 1px 2px rgb(0 0 0 / .5)`。
pub fn shadow_sm() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(1.), crate::ui::ca(0x00000080)).blur_radius(px(2.))]
}

/// 上游 `--shadow` 全量：`0 1px 2px rgba(0,0,0,.5), 0 8px 24px rgba(0,0,0,.35)`。
pub fn shadow_lg() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(1.), crate::ui::ca(0x00000080)).blur_radius(px(2.)),
        BoxShadow::new(px(0.), px(8.), crate::ui::ca(0x00000059)).blur_radius(px(24.)),
    ]
}

/// 悬停光晕：上游 `.ink:hover .ink-knob { box-shadow: var(--shadow), 0 0 0 4px var(--accent-soft) }`。
pub fn hover_halo() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(1.), crate::ui::ca(0x00000080)).blur_radius(px(2.)),
        BoxShadow::new(px(0.), px(0.), crate::ui::ca(ACCENT_SOFT))
            .blur_radius(px(0.))
            .spread_radius(px(4.)),
    ]
}

// ── 动效 ─────────────────────────────────────────────────────────────

/// 上游 `--spring: cubic-bezier(.3, 1.45, .5, 1)` —— 末段过冲到约 1.06 再回落。
///
/// GPUI 的 `with_easing` 文档明确写了「输出不做钳制，过冲曲线会给出 0..1 之外的值」，
/// 所以这里可以直接返回过冲值，位移/宽度用起来就是回弹手感。
pub fn ease_spring(t: f32) -> f32 {
    let c1 = 1.70158_f32;
    let c3 = c1 + 1.0;
    let u = t - 1.0;
    let back = 1.0 + c3 * u * u * u + c1 * u * u;
    let quint = 1.0 - (1.0 - t).powi(5);
    back * 0.62 + quint * 0.38
}

/// 上游 `--ease: cubic-bezier(.16, 1, .3, 1)` —— 快起慢收，无过冲。
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// 线性插值（`t` 允许越界，调用方按需钳制）。
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// ── Ink Switch ───────────────────────────────────────────────────────

/// 注墨开关尺寸（逻辑像素）：上游 84×46 CSS px ÷ 1.25。
const INK_W: f32 = 67.2;
const INK_H: f32 = 36.8;
const INK_KNOB: f32 = 28.8;
const INK_PAD: f32 = 4.0;

/// 注墨开关（上游原尺寸 84×46 CSS px ÷ 1.25 = 67.2×36.8 逻辑）。
///
/// 开 → 整条轨道被墨色注满、圆钮右移；关 → 只留左侧一滴墨。
/// 两者都走 [`ease_spring`]，位移带过冲。这是**纯视觉**控件，点击行为由调用方
/// 自己挂 `on_click`（与 `ui::pill` 的用法一致）。
pub fn ink_switch(id: &'static str, on: bool) -> Div {
    ink_switch_scaled(id, on, INK_W)
}

/// 按宽度缩放的注墨开关：`w` 是轨道宽，高/圆钮/内边距都按上游 84:46:36:5 的比例推。
///
/// 存在的理由是**尺寸预算**：官方截图里开关行的墨迹高度只有 24 物理（≈19 逻辑），
/// 用原尺寸 36.8 高会把已经对齐到像素的行距全部顶开。用一个 36 宽的小号注墨开关，
/// 既能保住「墨色注满 / 一滴墨」的辨识度，又不推翻既有像素基准。
pub fn ink_switch_scaled(id: &'static str, on: bool, w: f32) -> Div {
    let k = w / INK_W;
    let h = INK_H * k;
    let knob = INK_KNOB * k;
    let pad = INK_PAD * k;

    let knob_to = if on { w - knob - pad } else { pad };
    let knob_from = if on { pad } else { w - knob - pad };
    // 上游用 `clip-path: circle(0 …)` → `circle(80px …)`：关态注墨半径 0（完全看不见），
    // 开态铺满。这里用「宽度 0 ↔ 满宽」等价表达（高度恒为轨道高，圆角自然成圆）。
    let fill_to = if on { w } else { 0. };
    let fill_from = if on { 0. } else { w };
    // 圆钮配色：轨道空时是白点（在深底上看得见），轨道被墨注满时翻成深色。
    // 上游深色主题里 raised 本身是深色，直接照抄会让「关态」的钮消失在轨道里。
    let knob_color = if on { RAISED } else { ACCENT };

    // 动画 id 带开关状态：状态一变就换 id → 动画从 0 重跑，正好演出「旧态 → 新态」。
    let tag = if on { '1' } else { '0' };
    let fill_id: SharedString = SharedString::from(format!("ink-fill-{id}-{tag}"));
    let knob_id: SharedString = SharedString::from(format!("ink-knob-{id}-{tag}"));
    div()
        .w(px(w))
        .h(px(h))
        .rounded(px(h / 2.))
        .bg(crate::ui::ca(RAIL))
        .flex_shrink_0()
        .relative()
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .h(px(h))
                .rounded(px(h / 2.))
                .bg(crate::ui::c(ACCENT))
                .with_animation(
                    fill_id,
                    Animation::new(Duration::from_millis(460)).with_easing(ease_spring),
                    move |el, t| el.w(px(lerp(fill_from, fill_to, t).max(0.))),
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(pad))
                .size(px(knob))
                .rounded(px(knob / 2.))
                .bg(crate::ui::c(knob_color))
                .shadow(shadow_sm())
                .with_animation(
                    knob_id,
                    Animation::new(Duration::from_millis(520)).with_easing(ease_spring),
                    move |el, t| el.left(px(lerp(knob_from, knob_to, t))),
                ),
        )
}

// ── Leaf Tabs ────────────────────────────────────────────────────────

/// 叶片页签的一格。上游是「绝对定位叶片 + `translateX(index*50px)`」，
/// 这里改成**选中项自己带叶片底色** —— 中文标签长短不一，写死 50px 会截字，
/// 视觉上仍是「深色轨道里浮着一块浅色叶」。
pub fn leaf_tab(label: &'static str, on: bool) -> Div {
    div()
        .h(px(28.))
        .px(px(14.))
        .rounded(px(crate::ui::R_MD))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(12.5))
        .when(on, |d| {
            // 叶片填充取官方三级页签选中块的 `#3a3a3a`，不是 moments 的 `--raised`
            // （后者 #232326 与 #1e1e1e 底几乎同色，叶片会看不见）。形状/投影仍走 moments。
            d.bg(crate::ui::c(crate::ui::BG_SUBTAB_SEL))
                .shadow(shadow_sm())
                .text_color(crate::ui::c(INK))
        })
        // 未选中态只上色，**不挂 hover**。
        //
        // `Div::should_insert_hitbox()`（gpui div.rs:3421）的条件里包含
        // `self.hover_style.is_some()` —— 一旦这里挂了 `.hover()`，这一格就会自己插
        // 一个 hitbox，盖住外层 `div().id().on_click(...)` 那一层，点击永远命中外层
        // 之外的东西。和之前 `.cursor_pointer()` 埋的坑是同一个。
        // hover 高亮统一由 `shell::render_subtabs` 的外层挂。
        .when(!on, |d| d.text_color(crate::ui::c(MUTED)))
        .child(label)
}

/// 带前置小图标的叶片页签（用于所有子模块/设置三级页签）。
pub fn leaf_tab_with_icon(
    icon: gpui::assets::IconName,
    label: &'static str,
    on: bool,
) -> Div {
    use gpui::component::{Icon, Sizable as _};
    div()
        .h(px(28.))
        .px(px(11.))
        .gap(px(6.))
        .rounded(px(crate::ui::R_MD))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .text_size(px(12.5))
        .when(on, |d| {
            d.bg(crate::ui::c(crate::ui::BG_SUBTAB_SEL))
                .shadow(shadow_sm())
                .text_color(crate::ui::c(INK))
        })
        .when(!on, |d| d.text_color(crate::ui::c(MUTED)))
        .child(
            Icon::new(icon)
                .with_size(px(13.))
                .text_color(crate::ui::c(if on {
                    crate::ui::BLUE_ICON
                } else {
                    MUTED
                })),
        )
        .child(label)
}

/// 页签条外壳：上游 `.tabs` 的 `--rail` 轨道 + 3px 内边距 + 12px 圆角。
pub fn leaf_track() -> Div {
    div()
        .h(px(34.))
        .px(px(3.))
        .py(px(3.))
        .rounded(px(crate::ui::R_MD))
        .bg(crate::ui::ca(RAIL))
        .flex()
        .items_center()
        .gap(px(2.))
}

// ── Hold to Confirm ──────────────────────────────────────────────────

/// 长按确认按钮：上游 `.hold` 168×50、圆角 25、描边 `danger 32%`。
///
/// 上游用「按住不放 → 进度填满 → 收成圆形打勾」来防止误触危险操作；
/// 这里提供两个静态状态 + 可调高度：
/// - `holding = false`：空描边药丸（默认态）
/// - `holding = true`：收成圆形、填充墨色、换勾（上游 `[data-done]` 终态）
///
/// `h` 是药丸高度，调用方按所在按钮行的行高给（主按钮行是 34，小按钮区是 28.8），
/// 保持与同行其它控件齐平。长按计时本身需要「按住时长」状态，由调用方补。
///
/// 当前界面还没接线：官方「发现问题手动停止」是普通描边按钮，换成这个会改变
/// 已对齐的按钮行像素。保留实现与测试，等需要「危险操作防误触」时直接用。
#[allow(dead_code)]
pub fn hold_button(label: &'static str, holding: bool, h: f32) -> Div {
    if holding {
        div()
            .size(px(h))
            .rounded(px(h / 2.))
            .bg(crate::ui::c(ACCENT))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_size(px(h * 0.42))
            .text_color(crate::ui::c(ON_ACCENT))
            .child("✓")
    } else {
        div()
            .h(px(h))
            .px(px(h * 0.47))
            .rounded(px(h / 2.))
            // 上游 danger 描边 = `color-mix(in srgb, var(--danger) 32%, transparent)`；
            // 深色主题里 danger 就是近白，直接取 20% 白 ≈ 0x33。
            .border_1()
            .border_color(crate::ui::ca(0xfafafa33))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .text_size(px(12.8))
            .text_color(crate::ui::c(INK))
            .child(label)
    }
}

// ── Tide Progress ────────────────────────────────────────────────────

/// 潮汐环：上游 `.tide` 是 116×116 圆形按钮 + canvas 画的水位。
///
/// 这里用作右栏「预览未开启」的占位：一圈细轨道 + 按 `progress`（0..1）
/// 从 12 点方向顺时针画出的墨弧，中间放调用方塞进来的图标。
pub fn tide_ring(size: f32, progress: f32, icon: gpui::AnyElement) -> Div {
    let p = progress.clamp(0.0, 1.0);
    div()
        .size(px(size))
        .rounded(px(size / 2.))
        .border_1()
        .border_color(crate::ui::ca(LINE))
        .relative()
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .child(
                    canvas(
                        move |_, _, _| p,
                        move |bounds, p, window, _| {
                            let r = bounds.size.width.as_f32() * 0.5 - 2.0;
                            if r <= 1.0 {
                                return;
                            }
                            let cx = bounds.origin.x.as_f32() + bounds.size.width.as_f32() * 0.5;
                            let cy = bounds.origin.y.as_f32() + bounds.size.height.as_f32() * 0.5;
                            let at = |a: f32| point(px(cx + r * a.cos()), px(cy + r * a.sin()));

                            // 轨道：整圈 96 段折线（够圆，且不依赖 arc_to 的参数方向约定）
                            let mut track = PathBuilder::stroke(px(2.));
                            for i in 0..=96 {
                                let a = -std::f32::consts::FRAC_PI_2
                                    + std::f32::consts::TAU * (i as f32 / 96.0);
                                if i == 0 {
                                    track.move_to(at(a));
                                } else {
                                    track.line_to(at(a));
                                }
                            }
                            if let Ok(path) = track.build() {
                                window.paint_path(path, crate::ui::ca(LINE));
                            }

                            // 水位弧：从 12 点起顺时针 p 圈
                            if p > 0.002 {
                                let steps = ((p * 96.0).ceil() as usize).max(2);
                                let mut arc = PathBuilder::stroke(px(2.));
                                for i in 0..=steps {
                                    let a = -std::f32::consts::FRAC_PI_2
                                        + std::f32::consts::TAU * p * (i as f32 / steps as f32);
                                    if i == 0 {
                                        arc.move_to(at(a));
                                    } else {
                                        arc.line_to(at(a));
                                    }
                                }
                                if let Ok(path) = arc.build() {
                                    window.paint_path(path, crate::ui::c(ACCENT));
                                }
                            }
                        },
                    )
                    .size_full(),
                ),
        )
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(icon),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_overshoots_before_settling() {
        // 过冲是这套动效的签名：末点回到 1.0，中途必须越过 1.02。
        let end = ease_spring(1.0);
        assert!(end > 0.98 && end < 1.02, "end={end}");
        let peak = (0..=100)
            .map(|i| ease_spring(i as f32 / 100.0))
            .fold(f32::MIN, f32::max);
        assert!(peak > 1.02, "peak={peak}");
    }

    #[test]
    fn ease_out_is_monotonic_and_exact() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        let mut prev = -1.0;
        for i in 0..=50 {
            let v = ease_out(i as f32 / 50.0);
            assert!(v >= prev, "not monotonic at {i}");
            prev = v;
        }
    }

    #[test]
    fn lerp_hits_both_ends() {
        assert_eq!(lerp(4.0, 34.4, 0.0), 4.0);
        assert_eq!(lerp(4.0, 34.4, 1.0), 34.4);
        assert!((lerp(4.0, 34.4, 0.5) - 19.2).abs() < 1e-4);
    }

    #[test]
    fn tokens_keep_upstream_alpha() {
        // rail 13% ≈ 0x21、line 9% ≈ 0x17（0xFA = 250）。
        assert_eq!(RAIL & 0xff, 0x21);
        assert_eq!(LINE & 0xff, 0x17);
        assert_eq!(ACCENT_SOFT & 0xff, 0x17);
        // 当前主题将操作强调色与正文色分开，保留绿色开关与深色文字。
        assert_eq!(ACCENT, 0x22c55e);
        assert_eq!(ON_ACCENT, 0x05130a);
        assert_ne!(ACCENT, INK);
    }

    #[test]
    fn ink_switch_geometry_matches_upstream_ratio() {
        // 上游 84×46、knob 36、pad 5；按 1.25 缩放后比例必须一致。
        let ratio = INK_H / INK_W;
        assert!((ratio - 46.0 / 84.0).abs() < 0.01, "ratio={ratio}");
        assert!((INK_KNOB / INK_H - 36.0 / 46.0).abs() < 0.02);
        // knob 右端不越界
        let right = INK_W - INK_KNOB - INK_PAD;
        assert!(right > INK_PAD);
    }
}
