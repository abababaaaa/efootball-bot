//! 流程定位器 + 页面拓扑图 + 路径规划器（P2：智能识别流程位置 / 操作步骤）。
//!
//! 全部是**纯函数 / 纯数据**，不碰 IO，可单测。三件事：
//!
//! 1. [`FlowLocator`]：对逐帧分类结果做**时序平滑**。单帧误判（进球 CG 像主页、过场黑帧像加载页）
//!    不会直接改写「当前流程位置」——除非这次跳转在拓扑图上是合法后继，或是必须立刻响应的覆盖层
//!    （弹窗 / 掉线 / 暂停菜单）。
//! 2. [`EDGES`]：声明式页面拓扑图（`from --action--> to`），每条边带风险等级与代价。
//! 3. [`plan`]：在拓扑图上做最短安全路径搜索（Dijkstra），**永远不经过 `Destructive` 边**
//!    （付款确认 / 抽卡消费）——任意界面接管时，直接得到「当前位置 → 目标」的下一步动作序列。

use crate::decide::{ActionKind, Screen};

/// 边的风险等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    /// 只改页面，不产生消耗。
    Safe,
    /// 会产生不可逆消耗（金币 / 抽卡）。规划器**绝不**经过。
    Destructive,
}

/// 拓扑图里的一条边：在 `from` 页面做 `action`，预期进入 `to`。
#[derive(Debug, Clone, Copy)]
pub struct FlowEdge {
    pub from: Screen,
    pub to: Screen,
    pub action: ActionKind,
    pub risk: Risk,
    /// 代价（毫秒量级的预估耗时），规划器据此选最短路径。
    pub cost: u32,
}

const fn e(from: Screen, to: Screen, action: ActionKind, cost: u32) -> FlowEdge {
    FlowEdge {
        from,
        to,
        action,
        risk: Risk::Safe,
        cost,
    }
}

const fn danger(from: Screen, to: Screen, action: ActionKind, cost: u32) -> FlowEdge {
    FlowEdge {
        from,
        to,
        action,
        risk: Risk::Destructive,
        cost,
    }
}

/// 通用页面拓扑（与 `decide` 的处置分组一致；模块私有页面由模块自己的大脑处理）。
pub const EDGES: &[FlowEdge] = &[
    // —— 登录 / 启动链 ——
    e(Screen::TitleScreen, Screen::MainMenu, ActionKind::X, 1500),
    e(Screen::BootSplash, Screen::MainMenu, ActionKind::LoginNav, 1500),
    e(Screen::NotLoggedIn, Screen::MainMenu, ActionKind::LoginNav, 1500),
    e(Screen::AnnouncementPage, Screen::MainMenu, ActionKind::Back, 400),
    // —— 主菜单 → 比赛 / 联赛 ——
    e(Screen::MainMenu, Screen::MatchHub, ActionKind::Confirm, 600),
    e(Screen::MatchHub, Screen::MainMenu, ActionKind::Back, 600),
    e(Screen::LeaguePage, Screen::MatchHub, ActionKind::Back, 800),
    e(Screen::MatchHub, Screen::LeaguePage, ActionKind::Confirm, 600),
    e(Screen::LeaguePage, Screen::DifficultyPage, ActionKind::StartMatch, 600),
    e(Screen::LeaguePage, Screen::MatchStartPage, ActionKind::StartMatch, 800),
    e(Screen::LeaguePage, Screen::PointsPage, ActionKind::Right, 500),
    e(Screen::PointsPage, Screen::ItemList, ActionKind::Confirm, 500),
    e(Screen::LeaguePage, Screen::MatchHistory, ActionKind::Right, 700),
    e(Screen::LeaguePage, Screen::LeagueSquadPage, ActionKind::Right, 700),
    // —— 开赛 / 比赛 / 结算 ——
    e(Screen::DifficultyPage, Screen::MatchStartPage, ActionKind::Confirm, 600),
    e(Screen::KeyMatchDialog, Screen::MatchStartPage, ActionKind::UpConfirm, 800),
    e(Screen::MatchStartPage, Screen::InMatch, ActionKind::Next, 3000),
    e(Screen::InMatch, Screen::FullTime, ActionKind::None, 600_000),
    e(Screen::InMatch, Screen::CnMatchPause, ActionKind::Start, 400),
    e(Screen::CnMatchPause, Screen::InMatch, ActionKind::Back, 400),
    e(Screen::FullTime, Screen::LeaguePage, ActionKind::AdvanceResult, 1500),
    e(Screen::FullTime, Screen::MainMenu, ActionKind::AdvanceResult, 2500),
    // 周活动内的返回可能先到另一个子页，每次按键后以真实落点重算。
    e(Screen::CnWeeklyPage, Screen::MatchHub, ActionKind::Back, 900),
    // —— 退出 / 返回链（B）——
    e(Screen::PointsPage, Screen::LeaguePage, ActionKind::Back, 400),
    e(Screen::ItemList, Screen::PointsPage, ActionKind::Back, 400),
    e(Screen::MatchHistory, Screen::LeaguePage, ActionKind::Back, 400),
    e(Screen::LeagueInfoPage, Screen::LeaguePage, ActionKind::Back, 400),
    e(Screen::LeagueSquadPage, Screen::LeaguePage, ActionKind::Back, 400),
    e(Screen::GachaPage, Screen::MainMenu, ActionKind::Back, 400),
    e(Screen::CampaignGridPage, Screen::MainMenu, ActionKind::Confirm, 600),
    // —— 弹窗：安全出口只有 B；确认键属于消耗边，规划器不会走 ——
    e(Screen::PurchaseDialog, Screen::ItemList, ActionKind::Back, 400),
    e(Screen::PaymentConfirmDialog, Screen::GachaPage, ActionKind::Back, 400),
    e(Screen::PaymentConfirmDialog, Screen::ItemList, ActionKind::Back, 400),
    danger(Screen::PurchaseDialog, Screen::ItemList, ActionKind::Confirm, 800),
    danger(Screen::PaymentConfirmDialog, Screen::ItemList, ActionKind::UpConfirm, 800),
    // 确认页的目标取决于按钮文字，不能把通用 A 当作导航捷径。
];

/// 找一个页面的所有出边。
pub fn edges_from(from: Screen) -> impl Iterator<Item = &'static FlowEdge> {
    EDGES.iter().filter(move |ed| ed.from == from)
}

/// `from → to` 是否是拓扑图上的直接合法跳转（任意风险等级）。
pub fn is_edge(from: Screen, to: Screen) -> bool {
    EDGES.iter().any(|ed| ed.from == from && ed.to == to)
}

/// 规划结果：下一步动作序列与总代价。
#[derive(Debug, Clone, PartialEq)]
pub struct FlowPlan {
    pub steps: Vec<(Screen, ActionKind, Screen)>,
    pub total_cost: u32,
}

impl FlowPlan {
    /// 下一步该做的动作（路径为空 = 已在目标）。
    pub fn next_action(&self) -> Option<ActionKind> {
        self.steps.first().map(|(_, a, _)| *a)
    }

    /// 完整页面节点序列（含起点与终点；已在目标时为空）。
    pub fn path_screens(&self) -> Vec<Screen> {
        let mut out = Vec::with_capacity(self.steps.len() + 1);
        if let Some((from, _, _)) = self.steps.first() {
            out.push(*from);
        }
        for (_, _, to) in &self.steps {
            out.push(*to);
        }
        out
    }

    /// 供诊断与日志展示的单行路径说明。
    pub fn describe(&self) -> String {
        if self.steps.is_empty() {
            return "已在目标页面".into();
        }
        let chain = self
            .path_screens()
            .into_iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join(" → ");
        format!("{chain}（{} 步，预计 {}ms）", self.steps.len(), self.total_cost)
    }
}

/// 在拓扑图上规划 `from → to` 的最短**安全**路径（Dijkstra，绝不经过 `Destructive` 边）。
///
/// - `from == to` 返回空路径；
/// - 不可达返回 `None`（调用方应退回通用决策，而不是瞎按）。
pub fn plan(from: Screen, to: Screen) -> Option<FlowPlan> {
    plan_with(from, to, |ed| Some(ed.cost))
}

/// 支持动态边权与死边避让的安全最短路径搜索。
///
/// `edge_cost` 返回 `None` 表示本轮临时禁用该边；任何 `Risk::Destructive` 边都会被
/// 硬编码忽略，外部代价函数无法解锁消耗型动作。
pub fn plan_with(
    from: Screen,
    to: Screen,
    edge_cost: impl Fn(&FlowEdge) -> Option<u32>,
) -> Option<FlowPlan> {
    if from == to {
        return Some(FlowPlan {
            steps: Vec::new(),
            total_cost: 0,
        });
    }
    // 节点集合 = 出现在边里的页面，线性表即可（< 40 个）。
    let mut nodes: Vec<Screen> = Vec::new();
    for ed in EDGES {
        for s in [ed.from, ed.to] {
            if !nodes.contains(&s) {
                nodes.push(s);
            }
        }
    }
    let idx = |s: Screen| nodes.iter().position(|n| *n == s);
    let (src, dst) = (idx(from)?, idx(to)?);

    let n = nodes.len();
    let mut dist = vec![u32::MAX; n];
    let mut prev: Vec<Option<usize>> = vec![None; n]; // 指向 EDGES 下标
    let mut done = vec![false; n];
    dist[src] = 0;

    for _ in 0..n {
        let Some(u) = (0..n)
            .filter(|&i| !done[i] && dist[i] != u32::MAX)
            .min_by_key(|&i| dist[i])
        else {
            break;
        };
        done[u] = true;
        if u == dst {
            break;
        }
        for (ei, ed) in EDGES.iter().enumerate() {
            if ed.risk != Risk::Safe || ed.from != nodes[u] {
                continue;
            }
            let Some(cost) = edge_cost(ed) else { continue };
            let Some(v) = idx(ed.to) else { continue };
            let nd = dist[u].saturating_add(cost.max(1));
            if nd < dist[v] {
                dist[v] = nd;
                prev[v] = Some(ei);
            }
        }
    }
    if dist[dst] == u32::MAX {
        return None;
    }
    let mut steps = Vec::new();
    let mut cur = dst;
    while let Some(ei) = prev[cur] {
        let ed = &EDGES[ei];
        steps.push((ed.from, ed.action, ed.to));
        cur = idx(ed.from)?;
    }
    steps.reverse();
    Some(FlowPlan {
        steps,
        total_cost: dist[dst],
    })
}

/// 必须立刻响应的覆盖层：不做平滑，看到就算（延迟一拍就可能盲按到弹窗上）。
fn is_urgent_overlay(s: Screen) -> bool {
    s.is_popup_like()
        || matches!(
            s,
            Screen::NotLoggedIn
                | Screen::BootSplash
                | Screen::TitleScreen
                | Screen::CnMatchPause
                | Screen::FullTime
                | Screen::GachaPage
                | Screen::AnnouncementPage
                | Screen::Loading
                | Screen::InMatch
        )
}

/// 一次观察后的定位结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowUpdate {
    /// 平滑后的「当前流程位置」。
    pub position: Screen,
    /// 这一帧是否改变了位置。
    pub changed: bool,
    /// 这一帧的原始分类被当作单帧误判压住了。
    pub suppressed: bool,
}

/// 非拓扑跳转候选的有效期（毫秒）：覆盖慢机 15s OCR 宽限与调度余量，
/// 超时未拿到连续确认则过期重计，防止跨长时间孤立误判拼接。
const CANDIDATE_EXPIRE_MS: u64 = 20_000;

/// 时序平滑定位器。
#[derive(Debug, Clone)]
pub struct FlowLocator {
    position: Screen,
    since_ms: u64,
    /// `(候选页面, 连续命中次数, 最近一次命中时间戳)`
    candidate: Option<(Screen, u32, u64)>,
    /// 累计被压住的单帧误判次数（诊断）。
    suppressed_total: u64,
}

impl Default for FlowLocator {
    fn default() -> Self {
        Self::new()
    }
}

impl FlowLocator {
    pub fn new() -> Self {
        Self {
            position: Screen::Unknown,
            since_ms: 0,
            candidate: None,
            suppressed_total: 0,
        }
    }

    pub fn position(&self) -> Screen {
        self.position
    }

    pub fn since_ms(&self) -> u64 {
        self.since_ms
    }

    pub fn suppressed_total(&self) -> u64 {
        self.suppressed_total
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn awaiting_confirmation(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn interrupt(&mut self) {
        self.candidate = None;
    }

    /// 需要连续多少帧才承认一次**非拓扑内**的跳转。
    fn confirm_needed(&self, now_ms: u64) -> u32 {
        // 比赛进行了一阵之后，别的页面一闪而过多半是进球 CG / 回放 / 解说镜头。
        if self.position == Screen::InMatch && now_ms.saturating_sub(self.since_ms) >= 20_000 {
            3
        } else {
            2
        }
    }

    /// 喂一帧分类结果，返回平滑后的位置。
    pub fn observe(&mut self, raw: Screen, now_ms: u64) -> FlowUpdate {
        self.observe_structured(raw, false, now_ms)
    }

    /// 兼容旧接口：从文字证据推导是否弱兜底并转调 [`FlowTracker::observe_structured`]。
    pub fn observe_evidence(&mut self, raw: Screen, evidence: &str, now_ms: u64) -> FlowUpdate {
        let weak = (raw == Screen::InMatch && evidence.contains("角区兜底"))
            || (raw == Screen::LeaguePage && evidence.contains("btn_back 兜底"));
        self.observe_structured(raw, weak, now_ms)
    }

    /// 结构化位置平滑：直接接收分类器产出的 `weak_fallback` 标志，不解析中文日志文案。
    pub fn observe_structured(
        &mut self,
        raw: Screen,
        weak_fallback: bool,
        now_ms: u64,
    ) -> FlowUpdate {
        if raw == self.position {
            self.candidate = None;
            return FlowUpdate {
                position: self.position,
                changed: false,
                suppressed: false,
            };
        }

        // 立即接受：冷启动 / 加载过渡 / 拓扑合法后继 / 紧急覆盖层（弱兜底必须经连续确认）。
        let immediate = matches!(self.position, Screen::Unknown | Screen::Loading)
            || is_edge(self.position, raw)
            || is_urgent_overlay(raw);
        if immediate && !weak_fallback {
            return self.commit(raw, now_ms);
        }

        // 其余跳转：需要连续确认（超时未续上的旧候选过期重计）。
        let need = self.confirm_needed(now_ms);
        let count = match self.candidate {
            Some((c, n, last_ms))
                if c == raw && now_ms.saturating_sub(last_ms) <= CANDIDATE_EXPIRE_MS =>
            {
                n + 1
            }
            _ => 1,
        };
        if count >= need {
            return self.commit(raw, now_ms);
        }
        self.candidate = Some((raw, count, now_ms));
        self.suppressed_total = self.suppressed_total.saturating_add(1);
        FlowUpdate {
            position: self.position,
            changed: false,
            suppressed: true,
        }
    }

    fn commit(&mut self, raw: Screen, now_ms: u64) -> FlowUpdate {
        self.position = raw;
        self.since_ms = now_ms;
        self.candidate = None;
        FlowUpdate {
            position: raw,
            changed: true,
            suppressed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_from_title_to_in_match_is_safe_and_ordered() {
        let p = plan(Screen::TitleScreen, Screen::InMatch).expect("可达");
        let actions: Vec<_> = p.steps.iter().map(|s| s.1).collect();
        assert_eq!(actions.first(), Some(&ActionKind::X));
        assert_eq!(p.steps.last().map(|s| s.2), Some(Screen::InMatch));
        assert!(p.total_cost > 0);
    }

    #[test]
    fn plan_never_uses_destructive_edges() {
        // 付款确认弹窗只能 B 退出，不能走「确认」。
        let p = plan(Screen::PaymentConfirmDialog, Screen::ItemList).expect("可达");
        assert_eq!(p.next_action(), Some(ActionKind::Back));
        let p = plan(Screen::PurchaseDialog, Screen::ItemList).expect("可达");
        assert_eq!(p.next_action(), Some(ActionKind::Back));
    }

    #[test]
    fn plan_same_screen_is_empty() {
        let p = plan(Screen::MainMenu, Screen::MainMenu).unwrap();
        assert!(p.steps.is_empty());
        assert_eq!(p.next_action(), None);
    }

    #[test]
    fn plan_unreachable_returns_none() {
        // 没有任何边通向 Unknown。
        assert!(plan(Screen::MainMenu, Screen::Unknown).is_none());
    }

    #[test]
    fn wrong_page_recovers_via_back_chain() {
        // 误入物品列表：先 B 回积分页，再 B 回联赛主页。
        let p = plan(Screen::ItemList, Screen::LeaguePage).expect("可达");
        assert_eq!(
            p.steps.iter().map(|s| s.1).collect::<Vec<_>>(),
            vec![ActionKind::Back, ActionKind::Back]
        );
    }

    #[test]
    fn single_frame_glitch_in_long_match_is_suppressed() {
        let mut f = FlowLocator::new();
        f.observe(Screen::MatchStartPage, 0);
        f.observe(Screen::InMatch, 1_000);
        // 比赛 30 秒后，进球 CG 单帧像「比赛页」。
        let u = f.observe(Screen::MatchHub, 31_000);
        assert!(u.suppressed);
        assert_eq!(u.position, Screen::InMatch);
        // 下一帧恢复比赛 → 候选被清掉。
        let u = f.observe(Screen::InMatch, 31_500);
        assert!(!u.changed && !u.suppressed);
        assert_eq!(f.suppressed_total(), 1);
    }

    #[test]
    fn real_transition_is_confirmed_after_enough_frames() {
        let mut f = FlowLocator::new();
        f.observe(Screen::MatchStartPage, 0);
        f.observe(Screen::InMatch, 1_000);
        assert!(f.observe(Screen::MatchHub, 31_000).suppressed);
        assert!(f.observe(Screen::MatchHub, 31_900).suppressed);
        let u = f.observe(Screen::MatchHub, 32_800);
        assert!(u.changed);
        assert_eq!(u.position, Screen::MatchHub);
    }

    #[test]
    fn urgent_overlays_are_never_delayed() {
        let mut f = FlowLocator::new();
        f.observe(Screen::MatchStartPage, 0);
        f.observe(Screen::InMatch, 1_000);
        let u = f.observe(Screen::PaymentConfirmDialog, 40_000);
        assert!(u.changed);
        assert_eq!(u.position, Screen::PaymentConfirmDialog);
        let u = f.observe(Screen::NotLoggedIn, 41_000);
        assert!(u.changed);
    }

    #[test]
    fn legal_successor_is_accepted_immediately() {
        let mut f = FlowLocator::new();
        f.observe(Screen::MainMenu, 0);
        let u = f.observe(Screen::MatchHub, 500);
        assert!(u.changed, "主菜单→比赛页是拓扑合法跳转");
    }

    #[test]
    fn cold_start_takes_first_frame_directly() {
        let mut f = FlowLocator::new();
        let u = f.observe(Screen::LeaguePage, 0);
        assert!(u.changed);
        assert_eq!(f.position(), Screen::LeaguePage);
    }

    #[test]
    fn every_edge_endpoint_is_distinct_and_costed() {
        for ed in EDGES {
            assert_ne!(ed.from, ed.to);
            assert!(ed.cost > 0);
        }
    }

    #[test]
    fn points_page_to_item_list_is_legal_edge() {
        let mut f = FlowLocator::new();
        f.observe(Screen::PointsPage, 0);
        let u = f.observe(Screen::ItemList, 500);
        assert!(u.changed && !u.suppressed, "联赛积分页→物品列表应为合法拓扑跳转");
        assert_eq!(f.position(), Screen::ItemList);
    }

    #[test]
    fn candidate_expires_after_window() {
        let mut f = FlowLocator::new();
        f.observe(Screen::HasConfirm, 0);
        assert!(f.observe(Screen::ItemList, 1_000).suppressed);
        // 间隔超过 20 秒，旧候选过期，重新记为第 1 次
        assert!(f.observe(Screen::ItemList, 22_000).suppressed);
        // 窗口内再命中第 2 次 → 正常提交
        let u = f.observe(Screen::ItemList, 23_000);
        assert!(u.changed && !u.suppressed);
        assert_eq!(f.position(), Screen::ItemList);
    }

    #[test]
    fn dynamic_plan_avoids_penalized_or_blocked_edges_and_never_uses_destructive_ones() {
        // PaymentConfirmDialog → MatchHub 有两条安全路径：经 GachaPage→MainMenu→MatchHub，或经 ItemList→PointsPage→LeaguePage→MatchHub。
        let normal = plan(Screen::PaymentConfirmDialog, Screen::MatchHub).unwrap();
        assert_eq!(normal.steps[0].2, Screen::GachaPage);

        // 当 GachaPage 这条边被临时禁用或大幅加权时，自动改走 ItemList 备选安全路径。
        let rerouted = plan_with(Screen::PaymentConfirmDialog, Screen::MatchHub, |ed| {
            if ed.from == Screen::PaymentConfirmDialog && ed.to == Screen::GachaPage {
                Some(ed.cost + 8_000)
            } else {
                Some(ed.cost)
            }
        })
        .unwrap();
        assert_eq!(rerouted.steps[0].2, Screen::ItemList);
        assert!(rerouted.steps.iter().all(|(_, a, _)| *a == ActionKind::Back));

        // 即使把全部安全返回边禁用，也绝不会退而求其次选择 Destructive 边。
        let blocked = plan_with(Screen::PaymentConfirmDialog, Screen::ItemList, |ed| {
            if ed.action == ActionKind::Back { None } else { Some(1) }
        });
        assert!(blocked.is_none());
    }
}
