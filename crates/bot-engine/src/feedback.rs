//! Menu input feedback. Never infer success from the transport receipt.
//! Only explicit low-risk advances and public navigation edges can train history.
use crate::{history::History, ActionKind, Observation, Screen};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advance {
    Trigger,
    Confirm,
    Button,
}

#[derive(Clone, Copy, Debug)]
pub struct Advice {
    pub failures: u8,
    scores: [i32; 3],
}

impl Advice {
    /// A mouse candidate needs fresh, local evidence on this exact frame.
    /// No score can authorize a blind click or change a payment decision.
    pub fn choose(self, button_verified: bool) -> (Advance, i32) {
        let [rt, a, click] = self.scores;
        let mut choice = if rt >= a {
            (Advance::Trigger, rt)
        } else {
            (Advance::Confirm, a)
        };
        if self.failures > 0 && button_verified && click > choice.1 {
            choice = (Advance::Button, click);
        }
        choice
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Input {
    Key(ActionKind),
    Click,
    Other,
}

impl Input {
    fn advance(self) -> Option<usize> {
        match self {
            Self::Key(ActionKind::Next) => Some(0),
            Self::Key(ActionKind::Confirm | ActionKind::AdvanceResult) => Some(1),
            Self::Click => Some(2),
            _ => None,
        }
    }
}

const NAMES: [&str; 3] = ["RT", "A", "button"];
const SETTLE_KEY: &str = "@settle";
const MAX_PRE_SETTLE_MS: u64 = 600;
#[derive(Clone, Copy, Debug)]
enum Goal {
    Advance(usize),
    Route(Screen),
    Settle,
}

#[derive(Debug)]
struct Pending {
    page: Screen,
    goal: Goal,
    released: u64,
    pre_delay: u64,
    wait: u64,
    before: u64,
    transition: bool,
    reviewed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ready,
    Wait,
    Changed,
    Advanced,
    Missed,
    Review,
    Stop,
}

#[derive(Default)]
pub(crate) struct Feedback {
    last_seq: u64,
    last_stamp: Option<u64>,
    pending: Option<Pending>,
    recent: VecDeque<(u64, u64, Option<u64>)>,
    origin: Option<Screen>,
    entered_at: u64,
    misses: [u8; 3],
    current: u64,
}

fn advance_page(page: Screen) -> bool {
    matches!(page, Screen::FullTime | Screen::MatchStartPage)
}

fn settle_page(page: Screen) -> bool {
    matches!(
        page,
        Screen::FullTime
            | Screen::MatchStartPage
            | Screen::HasConfirm
            | Screen::DifficultyPage
    )
}

impl Feedback {
    pub fn left_page(&self, page: Screen) -> bool {
        self.origin.is_some_and(|previous| previous != page)
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub fn reset_plan(&mut self) {
        self.pending = None;
        self.recent.clear();
        self.origin = None;
        self.entered_at = 0;
        self.misses = [0; 3];
    }

    /// 按历史早按被吞键的经验估算进页起手静默窗（0..=600ms）。
    /// 默认 0ms（零额外拖延），仅当该页面出现过早按失效时才自适应拉长。
    pub fn pre_action_settle_ms(history: &History, module: &str, page: Screen) -> u64 {
        let (score, _) = history.estimate(module, page.label(), SETTLE_KEY);
        if score >= 0 {
            0
        } else {
            ((-score) as u64 * 40).min(MAX_PRE_SETTLE_MS)
        }
    }

    // A repeated OCR string on a newer capture is useful evidence. A repeated
    // capture or an image taken before key-up can never confirm an operation.
    pub fn accept(&mut self, seq: u64, stamp: Option<u64>) -> bool {
        if seq == 0 && stamp.is_none() {
            return self.last_seq == 0 && self.last_stamp.is_none();
        }
        if (seq > 0 && seq <= self.last_seq)
            || stamp
                .zip(self.last_stamp)
                .is_some_and(|(t, last)| t <= last)
            || stamp.is_some_and(|t| self.pending.as_ref().is_some_and(|p| t <= p.released))
        {
            return false;
        }
        self.last_seq = seq;
        self.last_stamp = stamp;
        true
    }

    pub fn advice(&self, history: &History, module: &str, page: Screen) -> Option<Advice> {
        if !module.starts_with("cn")
            || !advance_page(page)
            || self.origin != Some(page)
            || (self.last_seq == 0 && self.last_stamp.is_none())
        {
            return None;
        }
        let scores = std::array::from_fn(|i| {
            let (adjust, _) = history.estimate(module, page.label(), NAMES[i]);
            [96, 83, 76][i] + adjust - 48 * i32::from(self.misses[i])
        });
        Some(Advice {
            failures: self.misses.iter().sum(),
            scores,
        })
    }

    pub fn submitted(
        &mut self,
        history: &History,
        module: &str,
        input: Input,
        expected: Option<Screen>,
        released: u64,
    ) {
        let Some(page) = self.origin else { return };
        if matches!(
            page,
            Screen::Loading | Screen::InMatch | Screen::CnMatchPause
        ) || matches!(input, Input::Key(a) if a.is_direction() || a.is_flick())
            || matches!(
                module,
                bot_core::catalog::ids::INTL_TRAIN_FRAMES | bot_core::catalog::ids::CN_GIFT_CODE
            )
        {
            return;
        }
        // Unsequenced dry-run backends have no way to prove a new frame.
        if self.last_seq == 0 && self.last_stamp.is_none() {
            return;
        }
        let (goal, wait) = if let Some(next) = expected {
            (
                Goal::Route(next),
                history.estimate(module, page.label(), next.label()).1,
            )
        } else if let Some(i) = input.advance().filter(|_| advance_page(page)) {
            (
                Goal::Advance(i),
                history.estimate(module, page.label(), NAMES[i]).1,
            )
        } else {
            // Business-specific actions retain their own outcome checks, especially
            // the purchase ledger. Only wait for a new settled view.
            (Goal::Settle, 300)
        };
        self.pending = Some(Pending {
            page,
            goal,
            released,
            pre_delay: released.saturating_sub(self.entered_at),
            wait,
            before: self.current,
            transition: false,
            reviewed: false,
        });
        self.recent.clear();
    }

    pub fn observe(
        &mut self,
        history: &mut History,
        module: &str,
        obs: &Observation,
        signature: Option<&str>,
        now: u64,
    ) -> Verdict {
        use std::hash::{Hash, Hasher};
        let page = obs.screen;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        signature.unwrap_or(&obs.evidence).hash(&mut h);
        self.current = h.finish();
        if self.origin != Some(page) {
            self.misses = [0; 3];
            self.origin = Some(page);
            self.entered_at = self.last_stamp.unwrap_or(now);
        }
        let Some(p) = self.pending.as_mut() else {
            let stamp = self.last_stamp.unwrap_or(now);
            let settle = Self::pre_action_settle_ms(history, module, page);
            if settle > 0
                && settle_page(page)
                && (self.last_seq > 0 || self.last_stamp.is_some())
                && stamp.saturating_sub(self.entered_at) < settle
            {
                return Verdict::Wait;
            }
            return Verdict::Ready;
        };
        let stamp = self.last_stamp.unwrap_or(now);
        let age = stamp.saturating_sub(p.released);
        if matches!(page, Screen::Unknown | Screen::Loading) && page != p.page {
            p.transition = true;
            self.recent.clear();
            if age < 3000 {
                return Verdict::Wait;
            }
            self.reset_plan();
            return Verdict::Changed;
        }
        if page != p.page {
            let target = match p.goal {
                Goal::Route(next) if page == next => Some(next.label()),
                Goal::Advance(i)
                    if matches!(
                        (p.page, page),
                        (
                            Screen::FullTime,
                            Screen::MainMenu
                                | Screen::LeaguePage
                                | Screen::MatchHub
                                | Screen::CnWeeklyPage
                        ) | (Screen::MatchStartPage, Screen::InMatch)
                    ) =>
                {
                    Some(NAMES[i])
                }
                _ => None,
            };
            if let Some(key) = target.filter(|_| !obs.weak_fallback && age <= 5000) {
                history.record(module, p.page.label(), key, true, age);
                if settle_page(p.page) && p.pre_delay <= MAX_PRE_SETTLE_MS * 2 {
                    history.record(module, p.page.label(), SETTLE_KEY, true, p.pre_delay);
                }
            } else if matches!(p.goal, Goal::Settle)
                && settle_page(p.page)
                && !obs.weak_fallback
                && !page.is_popup_like()
                && age <= 5000
                && p.pre_delay <= MAX_PRE_SETTLE_MS * 2
            {
                history.record(module, p.page.label(), SETTLE_KEY, true, p.pre_delay);
            }
            let outcome = if target.is_some() {
                Verdict::Advanced
            } else {
                Verdict::Changed
            };
            self.pending = None;
            return outcome;
        }
        if self.recent.len() == 6 {
            self.recent.pop_front();
        }
        self.recent.push_back((stamp, self.current, obs.ui_hash));
        let stable = self
            .recent
            .iter()
            .rev()
            .take_while(|(_, sig, hash)| {
                *sig == self.current
                    && hash.zip(obs.ui_hash).is_none_or(|(a, b)| {
                        bot_vision::dhash_distance(a, b) <= bot_vision::UI_DHASH_STILL_MAX_DIST
                    })
            })
            .any(|(t, _, _)| stamp.saturating_sub(*t) >= 120);
        if !stable || obs.weak_fallback {
            if age < 3000 {
                return Verdict::Wait;
            }
            if !p.reviewed {
                p.reviewed = true;
                self.recent.clear();
                return Verdict::Review;
            }
            return if age < 8000 {
                Verdict::Wait
            } else {
                Verdict::Stop
            };
        }
        if self.current != p.before || p.transition {
            // A sub-page or focus changed. Do not award a win, and never
            // carry the previous page's escalation over to the new controls.
            self.pending = None;
            self.misses = [0; 3];
            return Verdict::Changed;
        }
        if age < p.wait {
            return Verdict::Wait;
        }
        let goal = p.goal;
        let pre_delay = p.pre_delay;
        self.pending = None;
        let key = match goal {
            Goal::Settle => return Verdict::Ready,
            Goal::Route(next) => next.label(),
            Goal::Advance(i) => {
                self.misses[i] += 1;
                NAMES[i]
            }
        };
        history.record(module, page.label(), key, false, age);
        if matches!(goal, Goal::Advance(_) | Goal::Route(_))
            && settle_page(page)
            && pre_delay < MAX_PRE_SETTLE_MS
        {
            history.record(module, page.label(), SETTLE_KEY, false, pre_delay);
        }
        match self.misses.iter().sum::<u8>() {
            6.. => Verdict::Stop,
            3 => Verdict::Review,
            _ => Verdict::Missed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Screen::*;
    const CN: &str = bot_core::catalog::ids::CN_MY_LEAGUE;

    #[derive(Default)]
    struct Case {
        f: Feedback,
        h: History,
    }
    impl Case {
        fn frame(&mut self, ms: u64, page: Screen, hash: u64) -> Verdict {
            assert!(self.f.accept(ms, Some(ms)));
            let obs = Observation {
                screen: page,
                frame_seq: ms,
                ui_hash: Some(hash),
                ..Default::default()
            };
            self.f.observe(&mut self.h, CN, &obs, Some("same"), ms)
        }
        fn press(&mut self, action: ActionKind, at: u64) {
            self.f.submitted(&self.h, CN, Input::Key(action), None, at);
        }
        fn advice(&self) -> Advice {
            self.f.advice(&self.h, CN, FullTime).unwrap()
        }
    }

    #[test]
    fn stale_and_pre_release_frames_cannot_spend_a_retry() {
        let mut c = Case::default();
        c.frame(10, FullTime, 0);
        c.press(ActionKind::Next, 200);
        assert!(!c.f.accept(10, Some(300)));
        assert!(!c.f.accept(11, Some(200)));
        assert_eq!(c.frame(400, FullTime, 0), Verdict::Wait);
        assert!(!c.f.accept(401, Some(400)));
        assert_eq!(c.frame(800, FullTime, 0), Verdict::Wait);
        assert_eq!(c.advice().failures, 0);
        assert_eq!(c.frame(1100, FullTime, 0), Verdict::Missed);
        assert_eq!(c.frame(1200, FullTime, 0), Verdict::Ready);
        assert_eq!(c.advice().failures, 1);
    }

    #[test]
    fn animation_with_constant_text_does_not_advance_the_ladder() {
        let mut c = Case::default();
        c.frame(1, FullTime, 0);
        c.press(ActionKind::Next, 100);
        for (ms, hash) in [(600, 0), (1100, 255), (1500, 65535)] {
            assert_eq!(c.frame(ms, FullTime, hash), Verdict::Wait);
        }
        assert_eq!(c.frame(1700, Loading, 0), Verdict::Wait);
        assert_eq!(c.frame(2000, LeaguePage, 0), Verdict::Advanced);
        assert!(c.h.estimate(CN, FullTime.label(), "RT").0 > 0);
        assert!(!c.f.waiting());
    }

    #[test]
    fn unstable_input_reviews_once_then_stops_without_training() {
        let mut c = Case::default();
        c.frame(1, FullTime, 0);
        c.press(ActionKind::Next, 10);
        assert_eq!(c.frame(3200, FullTime, 255), Verdict::Review);
        assert_eq!(c.frame(4500, FullTime, 0), Verdict::Wait);
        assert_eq!(c.frame(8200, FullTime, 255), Verdict::Stop);
        assert_eq!(c.h.estimate(CN, FullTime.label(), "RT"), (0, 900));
    }

    #[test]
    fn action_scores_require_evidence_and_respect_risk_boundaries() {
        let mut c = Case::default();
        c.frame(1, FullTime, 0);
        assert_eq!(c.advice().choose(true).0, Advance::Trigger);
        for _ in 0..32 {
            c.h.record(CN, FullTime.label(), "button", true, 350);
            c.h.record(CN, FullTime.label(), "RT", false, 900);
        }
        assert_eq!(c.advice().choose(true).0, Advance::Confirm);
        c.press(ActionKind::Confirm, 100);
        c.frame(300, FullTime, 0);
        assert_eq!(c.frame(1200, FullTime, 0), Verdict::Missed);
        assert_eq!(c.advice().choose(true).0, Advance::Button);
        assert_eq!(c.advice().choose(false).0, Advance::Trigger);
        assert!(c.f.advice(&c.h, "intl", FullTime).is_none());
        for page in [
            PurchaseDialog,
            PaymentConfirmDialog,
            ItemList,
            GachaPage,
            HasConfirm,
            Unknown,
        ] {
            c.frame(c.f.last_seq + 1, page, 0);
            assert!(c.f.advice(&c.h, CN, page).is_none());
        }
    }

    #[test]
    fn unexpected_dialog_cancels_without_positive_feedback() {
        let mut c = Case::default();
        c.frame(1, FullTime, 0);
        c.press(ActionKind::Next, 100);
        assert_eq!(c.frame(200, PaymentConfirmDialog, 0), Verdict::Changed);
        assert!(!c.f.waiting());
        assert_eq!(c.h.estimate(CN, FullTime.label(), "RT"), (0, 900));
        c.frame(300, FullTime, 0);
        assert_eq!(c.advice().failures, 0);
    }

    #[test]
    fn same_page_content_change_is_neither_a_win_nor_a_failure() {
        let mut c = Case::default();
        c.frame(1, FullTime, 0);
        c.press(ActionKind::Next, 100);
        let obs = Observation {
            screen: FullTime,
            ..Default::default()
        };
        for (ms, expect) in [(400, Verdict::Wait), (700, Verdict::Changed)] {
            assert!(c.f.accept(ms, Some(ms)));
            assert_eq!(
                c.f.observe(&mut c.h, CN, &obs, Some("different"), ms),
                expect
            );
        }
        assert_eq!(c.h.estimate(CN, FullTime.label(), "RT"), (0, 900));
    }

    #[test]
    fn slow_success_extends_wait_and_a_different_page_cannot_borrow_that_history() {
        let mut c = Case::default();
        for _ in 0..16 {
            c.h.record(CN, FullTime.label(), "RT", true, 1800);
        }
        c.frame(1, FullTime, 0);
        c.press(ActionKind::Next, 100);
        c.frame(400, FullTime, 0);
        assert_eq!(c.frame(1300, FullTime, 0), Verdict::Wait);
        assert_eq!(c.frame(2100, FullTime, 0), Verdict::Missed);
        assert_eq!(c.h.estimate(CN, MatchStartPage.label(), "RT"), (0, 900));
    }

    #[test]
    fn early_swallowed_first_press_learns_pre_action_settle_window() {
        let mut c = Case::default();
        // 默认无历史失败时，进页零额外等待。
        assert_eq!(Feedback::pre_action_settle_ms(&c.h, CN, FullTime), 0);
        // 连续模拟多次“刚进页 50ms 就按被动画吞掉”的经历。
        for _ in 0..8 {
            c.h.record(CN, FullTime.label(), SETTLE_KEY, false, 50);
        }
        let learned = Feedback::pre_action_settle_ms(&c.h, CN, FullTime);
        assert!(learned >= 200 && learned <= MAX_PRE_SETTLE_MS, "learned={learned}");

        // 新进 FullTime 页面：在静默窗内返回 Wait，过静默窗后放行 Ready。
        assert_eq!(c.frame(1000, FullTime, 0), Verdict::Wait);
        assert_eq!(c.frame(1000 + learned - 10, FullTime, 0), Verdict::Wait);
        assert_eq!(c.frame(1000 + learned, FullTime, 0), Verdict::Ready);
    }

    #[test]
    fn settle_window_applies_to_has_confirm_and_difficulty_page() {
        for page in [HasConfirm, DifficultyPage] {
            let mut c = Case::default();
            // 默认无历史失败时，进页零等待直接放行。
            assert_eq!(Feedback::pre_action_settle_ms(&c.h, CN, page), 0);
            assert_eq!(c.frame(100, page, 0), Verdict::Ready);

            // 通过早按 Route 失败自动学习 @settle（模拟刚进弹窗/难度页 50ms 按键被吞）。
            for i in 0..8u64 {
                let base = 1000 + i * 2000;
                assert_eq!(c.frame(base, MainMenu, 0), Verdict::Ready);
                c.frame(base + 100, page, 0);
                c.f.submitted(
                    &c.h,
                    CN,
                    Input::Key(ActionKind::Confirm),
                    Some(MatchStartPage),
                    base + 150,
                );
                assert_eq!(c.frame(base + 400, page, 0), Verdict::Wait);
                assert_eq!(c.frame(base + 1400, page, 0), Verdict::Missed);
            }
            let learned = Feedback::pre_action_settle_ms(&c.h, CN, page);
            assert!(
                learned >= 200 && learned <= MAX_PRE_SETTLE_MS,
                "{page:?} learned={learned}"
            );

            // 新进该页面：静默窗内返回 Wait，过窗后放行 Ready。
            let enter = 20_000;
            assert_eq!(c.frame(enter, MainMenu, 0), Verdict::Ready);
            assert_eq!(c.frame(enter + 100, page, 0), Verdict::Wait);
            assert_eq!(c.frame(enter + 100 + learned - 10, page, 0), Verdict::Wait);
            assert_eq!(c.frame(enter + 100 + learned, page, 0), Verdict::Ready);
        }
    }
}
