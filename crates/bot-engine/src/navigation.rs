//! 共享导航只执行当前页上含义确定的一步。需要选择具体磁贴、难度、
//! 物品或确认按钮时，把控制权留给能看见 OCR 和焦点的业务模块。
use crate::{flow, ActionKind, Screen};
use bot_core::catalog::ids;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Scenario,
    Observe,
    Move { action: ActionKind, next: Screen, goal: Screen },
}

pub fn route(module: &str, page: Screen, empty: bool, has_brain: bool) -> Route {
    use Screen::*;
    if matches!(module, ids::INTL_TRAIN_FRAMES | ids::CN_GIFT_CODE) {
        return Route::Scenario;
    }
    let league = matches!(module, ids::CN_MY_LEAGUE | ids::CN_SWAP_TEST | ids::INTL_LEAGUE);
    let goal = match page {
        Loading => return Route::Observe,
        CnWeeklyPage if module == ids::CN_MY_LEAGUE => MatchHub,
        Unknown if empty => return Route::Observe,
        // 未知形态可能是模块专属活动页，不能只根据共享分类器盲按返回。
        Unknown | MainMenu | MatchHub | LeaguePage | InMatch | FullTime
        | CnMatchPause | MatchStartPage | KeyMatchDialog | DifficultyPage
        | CampaignGridPage | CnWeeklyPage | HasConfirm => return Route::Scenario,
        // 国服登录可能需要后台鼠标，交给原有登录链。
        TitleScreen | BootSplash | NotLoggedIn if module.starts_with("cn") => return Route::Scenario,
        TitleScreen | BootSplash | NotLoggedIn | AnnouncementPage | GachaPage => MainMenu,
        // 种马购买由模块核对 GP 金额及交易状态，不能先按 B 退出付款框。
        PaymentConfirmDialog if module == ids::INTL_STUD_BUY && has_brain => return Route::Scenario,
        PaymentConfirmDialog => GachaPage,
        PurchaseDialog | ItemList | PointsPage if league && has_brain => return Route::Scenario,
        PurchaseDialog | ItemList | PointsPage => MatchHub,
        LeagueSquadPage if matches!(module, ids::INTL_SWAP_TEST | ids::CN_SWAP_TEST | ids::INTL_STUD_TRAIN | ids::INTL_STUD_BUY) => return Route::Scenario,
        LeagueSquadPage | MatchHistory | LeagueInfoPage => if league { LeaguePage } else { MatchHub },
    };
    let Some(path) = flow::plan(page, goal) else { return Route::Observe };
    // 避免把最短路径上的「确认」等占位动作当作可直接执行的步骤。
    match path.steps.first().copied() {
        Some((_, action @ (ActionKind::Back | ActionKind::X | ActionKind::LoginNav), next)) =>
            Route::Move { action, next, goal },
        _ => Route::Scenario,
    }
}

/// 同一导航预期已送出 3 次仍无跳转时，允许的强制整屏复核次数。
/// 复核仍无法确认落点就停机，避免无限重读或继续盲按。
pub const STALL_REVIEW_LIMIT: u8 = 1;

/// 只对真正送出的导航键计数。页面变了就废弃旧路线，重新求下一步。
#[derive(Default)]
pub struct Progress {
    pub expected: Option<Screen>,
    // 只跟踪公共导航，避免把正常重复比赛当成循环。
    exits: Vec<Screen>,
    pub sent: u8,
    pub uncertain_since: Option<u64>,
    // 已经用掉的强制复核次数；到达/重新规划后清零。
    stall_reviews: u8,
    // 同一拍可能有多个输入，共用下一次通过定位检查的观测。
    pending: Vec<(Screen, String, u64)>,
}

impl Progress {
    pub fn record(&mut self, from: Screen, input: &str, now: u64) {
        self.pending.push((from, input.to_owned(), now));
    }

    pub fn in_loop(&mut self, page: Screen, moving: bool) -> bool {
        if !moving {
            self.exits.clear();
            return false;
        }
        if self.exits.last() != Some(&page) {
            if self.exits.len() == 12 { self.exits.remove(0); }
            self.exits.push(page);
        }
        let n = self.exits.len();
        (2..=4).any(|k| n >= 3 * k && self.exits[n-3*k..n-k] == self.exits[n-2*k..])
    }

    pub fn readback(&mut self, page: Screen, now: u64) -> impl Iterator<Item = String> + '_ {
        let expected = self.expected;
        let count = if expected.is_some() && matches!(page, Screen::Unknown | Screen::Loading) {
            0
        } else { self.pending.len() };
        self.pending.drain(..count).map(move |(from, input, at)| {
            let result = match expected {
                Some(next) if next == page => "已到达",
                Some(_) if from == page => "未跳转",
                Some(_) => "落点偏离",
                None if from == page => "同页，焦点待核实",
                None => "页面变化",
            };
            format!("[导航回读] 「{}」 {} → 「{}」 {result} {}ms",
                from.label(), input, page.label(), now.saturating_sub(at))
        })
    }

    pub fn arrived(&mut self, page: Screen) -> Option<bool> {
        self.sent = 0;
        self.stall_reviews = 0;
        self.expected.take().map(|next| next == page)
    }

    pub fn sent(&mut self, next: Screen) {
        self.sent = self.sent.saturating_add(1);
        self.expected = Some(next);
    }

    /// 导航停滞时是否还允许发起一次强制整屏复核。
    pub fn allow_stall_review(&mut self) -> bool {
        if self.stall_reviews >= STALL_REVIEW_LIMIT {
            return false;
        }
        self.stall_reviews = self.stall_reviews.saturating_add(1);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Screen::*;

    #[test]
    fn loading_does_not_consume_exit_verification() {
        let mut p = Progress::default();
        p.sent(PointsPage);
        p.record(ItemList, "B", 100);
        assert_eq!(p.readback(Loading, 200).count(), 0);
        assert_eq!(p.readback(Unknown, 300).count(), 0);
        assert!(p.readback(PointsPage, 400).next().unwrap().contains("已到达"));
    }

    #[test]
    fn repeated_exit_cycle_requires_three_complete_rounds() {
        let mut p = Progress::default();
        for page in [PointsPage, ItemList, PointsPage, ItemList, PointsPage] {
            assert!(!p.in_loop(page, true));
        }
        assert!(p.in_loop(ItemList, true));
        assert!(!p.in_loop(MatchHub, false));
        assert!(!p.in_loop(PointsPage, true));
    }

    #[test]
    fn readback_consumes_each_action_once_including_unchanged_page() {
        let mut p = Progress::default();
        p.record(MainMenu, "Left", 100);
        p.record(MainMenu, "A", 110);
        let logs: Vec<_> = p.readback(MainMenu, 300).collect();
        assert_eq!(logs.len(), 2);
        assert!(logs[0].ends_with("200ms"));
        assert!(logs[1].ends_with("190ms"));
        assert_eq!(p.readback(MatchHub, 400).count(), 0);
    }

    #[test]
    fn exits_replan_from_actual_page_not_predicted_destination() {
        let step = |s| route(ids::CN_WEEKLY, s, false, true);
        assert_eq!(step(ItemList), Route::Move { action: ActionKind::Back, next: PointsPage, goal: MatchHub });
        let mut progress = Progress::default();
        progress.sent(PointsPage);
        assert_eq!(progress.arrived(PaymentConfirmDialog), Some(false));
        assert_eq!(progress.sent, 0);
        assert!(matches!(step(PaymentConfirmDialog), Route::Move { action: ActionKind::Back, .. }));
        assert_eq!(step(MatchHub), Route::Scenario);
    }

    #[test]
    fn only_stud_buyer_with_brain_owns_payment() {
        assert_eq!(route(ids::INTL_STUD_BUY, PaymentConfirmDialog, false, true), Route::Scenario);
        for (module, brain) in [(ids::INTL_STUD_TRAIN, true), (ids::INTL_STUD_BUY, false), (ids::CN_WEEKLY, true)] {
            assert!(matches!(route(module, PaymentConfirmDialog, false, brain),
                Route::Move { action: ActionKind::Back, .. }));
        }
    }

    #[test]
    fn stall_review_is_limited_and_reset_after_arrival() {
        let mut p = Progress::default();
        p.sent(PointsPage);
        p.sent(PointsPage);
        p.sent(PointsPage);
        assert!(p.allow_stall_review(), "第 3 次送出后应允许一次强制复核");
        assert!(!p.allow_stall_review(), "复核额度必须有限");
        assert_eq!(p.arrived(PointsPage), Some(true));
        assert!(p.allow_stall_review(), "到达后应重新获得复核额度");
    }

    #[test]
    fn league_can_exit_weekly_but_weekly_owns_its_own_page() {
        assert_eq!(route(ids::CN_MY_LEAGUE, CnWeeklyPage, false, true),
            Route::Move { action: ActionKind::Back, next: MatchHub, goal: MatchHub });
        assert_eq!(route(ids::CN_WEEKLY, CnWeeklyPage, false, true), Route::Scenario);
        assert_eq!(route(ids::INTL_TRAIN_FRAMES, CnWeeklyPage, false, true), Route::Scenario);
    }

    #[test]
    fn never_hijack_league_items_or_swap_or_training() {
        for s in [ItemList, PointsPage, PurchaseDialog] {
            assert_eq!(route(ids::INTL_LEAGUE, s, false, true), Route::Scenario);
        }
        assert_eq!(route(ids::INTL_SWAP_TEST, LeagueSquadPage, false, true), Route::Scenario);
        assert_eq!(route(ids::INTL_TRAIN_FRAMES, GachaPage, false, true), Route::Scenario);
    }
}
