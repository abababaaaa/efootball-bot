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

/// 动态规划输出：单步导航指令 + 完整多跳路径与预估总代价。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRoute {
    pub route: Route,
    pub path: Vec<Screen>,
    pub total_cost: u32,
}

impl PlannedRoute {
    pub fn scenario() -> Self {
        Self { route: Route::Scenario, path: Vec::new(), total_cost: 0 }
    }

    pub fn observe() -> Self {
        Self { route: Route::Observe, path: Vec::new(), total_cost: 0 }
    }

    /// 供引擎日志输出的人类可读多跳路线说明。
    pub fn describe(&self) -> Option<String> {
        if self.path.len() < 2 {
            return None;
        }
        let chain = self
            .path
            .iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join(" → ");
        Some(format!(
            "{chain}（{} 步，预计 {}ms）",
            self.path.len() - 1,
            self.total_cost
        ))
    }
}

/// 每个模块的主锚点页面（任意页启动/异常恢复/多任务切换时的目标参考）。
pub fn target_for(module: &str) -> Screen {
    match module {
        ids::CN_MY_LEAGUE | ids::INTL_LEAGUE => Screen::LeaguePage,
        ids::CN_WEEKLY => Screen::CnWeeklyPage,
        ids::INTL_SWAP_TEST | ids::CN_SWAP_TEST | ids::INTL_STUD_TRAIN => Screen::LeagueSquadPage,
        ids::INTL_STUD_BUY => Screen::GachaPage,
        _ => Screen::MatchHub,
    }
}

fn route_goal(module: &str, page: Screen, empty: bool, has_brain: bool) -> Result<Screen, Route> {
    use Screen::*;
    if matches!(module, ids::INTL_TRAIN_FRAMES | ids::CN_GIFT_CODE) {
        return Err(Route::Scenario);
    }
    let league = matches!(module, ids::CN_MY_LEAGUE | ids::CN_SWAP_TEST | ids::INTL_LEAGUE);
    let goal = match page {
        Loading => return Err(Route::Observe),
        CnWeeklyPage if module == ids::CN_MY_LEAGUE => MatchHub,
        Unknown if empty => return Err(Route::Observe),
        // 未知形态可能是模块专属活动页，不能只根据共享分类器盲按返回。
        Unknown | MainMenu | MatchHub | LeaguePage | InMatch | FullTime
        | CnMatchPause | MatchStartPage | KeyMatchDialog | DifficultyPage
        | CampaignGridPage | CnWeeklyPage | HasConfirm => return Err(Route::Scenario),
        // 国服登录可能需要后台鼠标，交给原有登录链。
        TitleScreen | BootSplash | NotLoggedIn if module.starts_with("cn") => return Err(Route::Scenario),
        TitleScreen | BootSplash | NotLoggedIn | AnnouncementPage | GachaPage => MainMenu,
        // 种马购买由模块核对 GP 金额及交易状态，不能先按 B 退出付款框。
        PaymentConfirmDialog if module == ids::INTL_STUD_BUY && has_brain => return Err(Route::Scenario),
        PaymentConfirmDialog => GachaPage,
        PurchaseDialog | ItemList | PointsPage if league && has_brain => return Err(Route::Scenario),
        PurchaseDialog | ItemList | PointsPage => MatchHub,
        LeagueSquadPage if matches!(module, ids::INTL_SWAP_TEST | ids::CN_SWAP_TEST | ids::INTL_STUD_TRAIN | ids::INTL_STUD_BUY) => return Err(Route::Scenario),
        LeagueSquadPage | MatchHistory | LeagueInfoPage => if league { LeaguePage } else { MatchHub },
    };
    Ok(goal)
}

pub fn route(module: &str, page: Screen, empty: bool, has_brain: bool) -> Route {
    let goal = match route_goal(module, page, empty, has_brain) {
        Ok(g) => g,
        Err(r) => return r,
    };
    let Some(path) = flow::plan(page, goal) else { return Route::Observe };
    // 避免把最短路径上的「确认」等占位动作当作可直接执行的步骤。
    match path.steps.first().copied() {
        Some((_, action @ (ActionKind::Back | ActionKind::X | ActionKind::LoginNav), next)) =>
            Route::Move { action, next, goal },
        _ => Route::Scenario,
    }
}

/// 目标驱动的动态路径规划：结合历史边延迟/成功率与本会话失败边惩罚，
/// 在安全菜单状态图上实时求最优路径，随时因页面偏离或边失败重新规划。
pub fn route_dynamic(
    module: &str,
    page: Screen,
    empty: bool,
    has_brain: bool,
    history: &crate::history::History,
    failed_edges: &[(Screen, Screen, u8)],
) -> PlannedRoute {
    let goal = match route_goal(module, page, empty, has_brain) {
        Ok(g) => g,
        Err(Route::Scenario) => return PlannedRoute::scenario(),
        Err(_) => return PlannedRoute::observe(),
    };
    let plan = flow::plan_with(page, goal, |ed| {
        let (score, p75) = history.estimate(module, ed.from.label(), ed.to.label());
        let hist_penalty = if score < 0 { (-score) as u32 * 120 } else { 0 };
        let hist_bonus = if score > 0 { (score as u32 * 15).min(ed.cost / 3) } else { 0 };
        let blended = ((ed.cost + p75 as u32) / 2).saturating_sub(hist_bonus);
        let misses = failed_edges
            .iter()
            .find(|(f, t, _)| *f == ed.from && *t == ed.to)
            .map_or(0, |(_, _, c)| *c);
        let miss_penalty = u32::from(misses).saturating_mul(2_500);
        Some(blended.saturating_add(hist_penalty).saturating_add(miss_penalty).max(1))
    });
    let Some(plan) = plan else { return PlannedRoute::observe() };
    match plan.steps.first().copied() {
        Some((_, action @ (ActionKind::Back | ActionKind::X | ActionKind::LoginNav), next)) => {
            PlannedRoute {
                route: Route::Move { action, next, goal },
                path: plan.path_screens(),
                total_cost: plan.total_cost,
            }
        }
        _ => PlannedRoute::scenario(),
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
    // 本会话中未按预期推进的边，用于动态路径规划自动降权避让。
    failed_edges: Vec<(Screen, Screen, u8)>,
    // 当前正在执行的多跳路径快照（用于检测重规划与诊断展示）。
    active_plan: Vec<Screen>,
    pub replan_count: u32,
}

impl Progress {
    pub fn record(&mut self, from: Screen, input: &str, now: u64) {
        self.pending.push((from, input.to_owned(), now));
    }

    pub fn failed_edges(&self) -> &[(Screen, Screen, u8)] {
        &self.failed_edges
    }

    pub fn note_edge_miss(&mut self, from: Screen, to: Screen) {
        if let Some((_, _, count)) = self.failed_edges.iter_mut().find(|(f, t, _)| *f == from && *t == to) {
            *count = count.saturating_add(1);
            return;
        }
        if self.failed_edges.len() >= 16 {
            self.failed_edges.remove(0);
        }
        self.failed_edges.push((from, to, 1));
    }

    /// 更新当前多跳路径；当路径发生变化且非空时返回 `true`（触发重规划日志）。
    pub fn update_plan(&mut self, path: &[Screen]) -> bool {
        if path.is_empty() {
            self.active_plan.clear();
            return false;
        }
        // 沿原计划推进了一步（新路径是旧路径的后缀）不算“偏离重规划”。
        let is_expected_suffix = !self.active_plan.is_empty()
            && self.active_plan.len() > path.len()
            && self.active_plan[self.active_plan.len() - path.len()..] == *path;
        if self.active_plan == path || is_expected_suffix {
            self.active_plan = path.to_vec();
            return false;
        }
        if !self.active_plan.is_empty() {
            self.replan_count = self.replan_count.saturating_add(1);
        }
        self.active_plan = path.to_vec();
        true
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
        let hit = self.expected.take().map(|next| next == page);
        if hit == Some(true) {
            self.failed_edges.retain(|(_, to, _)| *to != page);
        }
        hit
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

    #[test]
    fn dynamic_planner_tracks_multi_hop_escape_and_replans_on_deviation() {
        let hist = crate::history::History::default();
        let mut p = Progress::default();
        let r1 = route_dynamic(ids::CN_WEEKLY, ItemList, false, true, &hist, p.failed_edges());
        assert_eq!(
            r1.path,
            vec![ItemList, PointsPage, LeaguePage, MatchHub]
        );
        assert!(p.update_plan(&r1.path));
        assert_eq!(p.replan_count, 0);

        // 沿计划正常前进到 PointsPage：不算偏离重规划。
        let r2 = route_dynamic(ids::CN_WEEKLY, PointsPage, false, true, &hist, p.failed_edges());
        assert_eq!(r2.path, vec![PointsPage, LeaguePage, MatchHub]);
        assert!(!p.update_plan(&r2.path));
        assert_eq!(p.replan_count, 0);

        // 意外跳回 AnnouncementPage：立即重新规划并递增 replan_count。
        let r3 = route_dynamic(ids::CN_WEEKLY, AnnouncementPage, false, true, &hist, p.failed_edges());
        assert_eq!(r3.path, vec![AnnouncementPage, MainMenu]);
        assert!(p.update_plan(&r3.path));
        assert_eq!(p.replan_count, 1);
    }

    #[test]
    fn target_for_covers_primary_module_anchors() {
        assert_eq!(target_for(ids::CN_MY_LEAGUE), LeaguePage);
        assert_eq!(target_for(ids::INTL_LEAGUE), LeaguePage);
        assert_eq!(target_for(ids::CN_WEEKLY), CnWeeklyPage);
        assert_eq!(target_for(ids::INTL_STUD_BUY), GachaPage);
        assert_eq!(target_for(ids::INTL_SWAP_TEST), LeagueSquadPage);
        assert_eq!(target_for(ids::INTL_WEEKLY), MatchHub);
    }
}
