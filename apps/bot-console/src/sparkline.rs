//! 迷你折线图。模仿 Argus 指标卡里的 sparkline。
//!
//! ## 为什么值得做
//!
//! 看 Argus 的真实界面（`docs/argus-ui.png`）时注意到它的指标卡都有一个
//! **迷你折线图**——CPU 折线、内存折线、磁盘折线。那不是装饰：
//! 单看「22%」你不知道是刚涨上来还是稳在这里，加一条曲线就一眼看出趋势。
//!
//! ## 实现方式
//!
//! GPUI 的 `canvas(prepaint, paint)` 两段式：
//! `prepaint` 返回一个值（这里是要画的归一化点序列），`paint` 拿着它画。
//! 用 `PathBuilder` 描出折线路径，再 `paint_path` 上色。

use std::sync::Arc;

use gpui_ce_kit as gpui;
use gpui::base::{h_flex, v_flex};
use gpui::component::{ActiveTheme, Colorize as _};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, FontWeight, IntoElement, ParentElement, PathBuilder, SharedString, Styled,
    canvas, div, point, px,
};

/// 一个环形缓冲：保存最近 N 个采样点。
#[derive(Debug, Clone)]
pub struct Sparkline {
    samples: Vec<f64>,
    cap: usize,
    /// 显示上限（用于归一化；0 表示自动）。
    fixed_max: f64,
}

impl Sparkline {
    pub fn new(cap: usize) -> Self {
        Self {
            samples: Vec::with_capacity(cap),
            cap: cap.max(2),
            fixed_max: 0.0,
        }
    }

    /// 固定归一化上限（比如 CPU 固定 100%）。
    pub fn with_max(mut self, max: f64) -> Self {
        self.fixed_max = max;
        self
    }

    pub fn push(&mut self, v: f64) {
        if self.samples.len() >= self.cap {
            self.samples.remove(0);
        }
        self.samples.push(if v.is_finite() { v } else { 0.0 });
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn last(&self) -> Option<f64> {
        self.samples.last().copied()
    }

    /// 归一化到 0~1 的点序列。
    ///
    /// 为什么需要归一化：canvas 只知道像素坐标，不知道业务单位。
    /// 归一化后画线就与数据单位无关——场次/耗时/百分比都能共用同一套画法。
    pub fn normalized(&self) -> Vec<f64> {
        if self.samples.is_empty() {
            return Vec::new();
        }
        let max = if self.fixed_max > 0.0 {
            self.fixed_max
        } else {
            let m = self.samples.iter().cloned().fold(f64::MIN, f64::max);
            if m <= 0.0 { 1.0 } else { m }
        };

        self.samples
            .iter()
            .map(|v| (v / max).clamp(0.0, 1.0))
            .collect()
    }
}

impl Default for Sparkline {
    fn default() -> Self {
        Self::new(40)
    }
}

/// 画一个 sparkline。
pub fn render(
    spark: &Sparkline,
    height: f32,
    accent: gpui::Hsla,
    fill: bool,
    cx: &App,
) -> impl IntoElement {
    let pts = spark.normalized();
    let has_data = pts.len() >= 2;
    let pts = Arc::new(pts);
    let border = cx.theme().border;

    div()
        .h(px(height))
        .w_full()
        .when(!has_data, |this| {
            // 没有数据时画一条淡的基准线，避免卡片高度塌陷
            this.child(
                v_flex().h_full().w_full().justify_end().child(
                    div().h(px(1.)).w_full().bg(border.opacity(0.4)),
                ),
            )
        })
        .when(has_data, |this| {
            this.child(
                canvas(
                    // prepaint：把点序列交出去（这里不做耗时计算）
                    move |bounds, _window, _cx| (bounds, pts),
                    // paint：真正画线
                    move |_, (bounds, pts), window, _cx| {
                        let n = pts.len();
                        if n < 2 {
                            return;
                        }

                        let w = bounds.size.width.as_f32();
                        let h = bounds.size.height.as_f32();
                        let ox = bounds.origin.x.as_f32();
                        let oy = bounds.origin.y.as_f32();
                        let pad = 5.0f32;

                        let to_point = |i: usize| {
                            let x = ox + (i as f32 / (n - 1) as f32) * w;
                            // 0 值也要可见：把归一化值映射到 [0.12, 1.0] 的绘制区间，
                            // 否则全 0 时线会贴在边框上跟背景混在一起
                            let v = 0.12 + (pts[i] as f32) * 0.88;
                            let y = oy + h - pad - v * (h - pad * 2.0);
                            point(px(x), px(y))
                        };

                        if fill {
                            // 曲线下方填充（Argus 的样式）
                            let mut area = PathBuilder::stroke(px(1.));
                            area.move_to(point(px(ox), px(oy + h)));
                            for i in 0..n {
                                area.line_to(to_point(i));
                            }
                            area.line_to(point(px(ox + w), px(oy + h)));
                            area.close();
                            if let Ok(path) = area.build() {
                                window.paint_path(path, accent.opacity(0.12));
                            }
                        }

                        // 折线
                        let mut line = PathBuilder::stroke(px(1.5));
                        line.move_to(to_point(0));
                        for i in 1..n {
                            line.line_to(to_point(i));
                        }
                        if let Ok(path) = line.build() {
                            window.paint_path(path, accent);
                        }
                    },
                )
                .size_full(),
            )
        })
}

/// 指标卡：大数字 + 单位 + sparkline。
///
/// 这是 Argus 指标卡的结构（见 `docs/argus-ui.png` 的 CPU/内存/磁盘三卡）。
pub struct MetricCard<'a> {
    pub label: &'a str,
    pub value: SharedString,
    pub unit: Option<SharedString>,
    pub sub: Option<SharedString>,
    pub spark: Option<&'a Sparkline>,
}

impl<'a> MetricCard<'a> {
    pub fn new(label: &'a str, value: impl Into<SharedString>) -> Self {
        Self {
            label,
            value: value.into(),
            unit: None,
            sub: None,
            spark: None,
        }
    }

    pub fn unit(mut self, u: impl Into<SharedString>) -> Self {
        self.unit = Some(u.into());
        self
    }

    pub fn sub(mut self, s: impl Into<SharedString>) -> Self {
        self.sub = Some(s.into());
        self
    }

    pub fn sparkline(mut self, s: &'a Sparkline) -> Self {
        self.spark = Some(s);
        self
    }

    pub fn render(self, cx: &App) -> impl IntoElement {
        let accent = cx.theme().accent;

        v_flex()
            .flex_1()
            .min_w(px(0.))
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .p_3()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.label.to_string()),
            )
            .child(
                h_flex()
                    .items_baseline()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.value.clone()),
                    )
                    .when_some(self.unit.clone(), |this, u| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(u),
                        )
                    }),
            )
            .when_some(self.spark, |this, sp| {
                this.child(render(sp, 34., accent, true, cx))
            })
            .when_some(self.sub.clone(), |this, s| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(s),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_keeps_capacity() {
        let mut s = Sparkline::new(3);
        for i in 0..5 {
            s.push(i as f64);
        }
        assert_eq!(s.len(), 3, "超过容量应丢掉最旧的");
        assert_eq!(s.last(), Some(4.0));
    }

    #[test]
    fn normalized_uses_auto_max() {
        let mut s = Sparkline::new(10);
        s.push(0.0);
        s.push(5.0);
        s.push(10.0);
        let n = s.normalized();
        assert_eq!(n.len(), 3);
        assert!((n[0] - 0.0).abs() < 1e-9);
        assert!((n[1] - 0.5).abs() < 1e-9);
        assert!((n[2] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn normalized_uses_fixed_max() {
        let mut s = Sparkline::new(10).with_max(100.0);
        s.push(50.0);
        assert!((s.normalized()[0] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn all_zero_does_not_divide_by_zero() {
        let mut s = Sparkline::new(10);
        s.push(0.0);
        s.push(0.0);
        let n = s.normalized();
        assert!(n.iter().all(|v| v.is_finite()), "全 0 也必须是有限值");
    }

    #[test]
    fn nan_is_coerced_to_zero() {
        let mut s = Sparkline::new(10);
        s.push(f64::NAN);
        assert_eq!(s.last(), Some(0.0), "NaN 应被转成 0，不能污染绘图");
    }

    #[test]
    fn empty_normalized_is_empty() {
        let s = Sparkline::new(10);
        assert!(s.normalized().is_empty());
    }

    #[test]
    fn values_clamped_to_unit_range() {
        let mut s = Sparkline::new(10).with_max(10.0);
        s.push(30.0);
        assert!((s.normalized()[0] - 1.0).abs() < 1e-9, "应钳到 1.0");
    }

    #[test]
    fn capacity_min_is_two() {
        let mut s = Sparkline::new(0);
        assert_eq!(s.len(), 0);
        s.push(1.0);
        s.push(2.0);
        s.push(3.0);
        assert_eq!(s.len(), 2);
    }
}
