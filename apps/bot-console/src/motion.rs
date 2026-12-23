//! One-shot GPUI animations. Stable IDs avoid restarting on engine heartbeats.
use super::*;
use gpui::{Animation, AnimationExt as _};

pub fn enter(
    id: impl Into<gpui::ElementId>,
    el: impl IntoElement,
    x: f32,
    y: f32,
    ms: u64,
) -> AnyElement {
    div()
        .relative()
        .min_w_0()
        .child(el)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(ms)).with_easing(moments::ease_out),
            move |d, t| {
                d.opacity(0.35 + 0.65 * t)
                    .left(px(x * (1. - t)))
                    .top(px(y * (1. - t)))
            },
        )
        .into_any_element()
}

pub fn overlay(id: &'static str, el: impl IntoElement) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .child(el)
        .with_animation(
            id,
            Animation::new(Duration::from_millis(200)).with_easing(moments::ease_out),
            |d, t| d.opacity(0.3 + 0.7 * t),
        )
        .into_any_element()
}

impl ConsoleApp {
    pub(super) fn page(&mut self, body: AnyElement) -> AnyElement {
        let key = self.mode.index() * 100
            + usize::from(self.region == ServerRegion::Intl) * 10
            + self.subtab(self.mode);
        if self.runs.previous_page != Some(key) {
            self.runs.direction = if self.runs.previous_page.is_some_and(|prev| prev > key) {
                -1.
            } else {
                1.
            };
            self.runs.previous_page = Some(key);
        }
        enter(
            ("page-motion", key),
            div().w_full().child(body),
            self.runs.direction * 10.,
            0.,
            220,
        )
    }
}
