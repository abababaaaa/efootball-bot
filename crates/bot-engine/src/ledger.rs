//! 会话级确定性资源账本与任务级前瞻规划（优化 1 & 6）。
//!
//! # 设计原则
//!
//! * **像记牌/算圣水一样跨帧持续记账**：从 OCR 观察到的积分、GP 与道具「有效场数」
//!   写入轻量账本，每完成一场可信比赛确定性扣减剩余场次，避免无依据盲目进店；
//! * **只做保护性省流与异常对账，绝不放宽购买许可**：账本可以提前发现「已达目标场次」
//!   或「已知积分买不起任何目标道具」从而跳过进店，也可以在购买后核对扣费是否异常，
//!   但永远不会替用户绕过商品与付款确认核验。

use crate::{flow, navigation, OcrSnapshot, Screen};

/// 账本记录的一条生效中道具加成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedBoost {
    pub kind: String,
    pub level: String,
    pub remaining_matches: u32,
    pub cost: Option<u32>,
    pub updated_at_ms: u64,
}

/// 一次购买前后积分核对结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeductionAudit {
    /// 扣费与预期价格一致。
    Matched { spent: u32 },
    /// 积分未扣减（可能未真正成交或页面未刷新）。
    Unchanged,
    /// 扣费金额与预期价格不符（疑似误买了其他档位/物品，应立刻告警复核）。
    Mismatch { expected: u32, actual: u32 },
    /// 缺少前后余额证据，无法对账。
    InsufficientEvidence,
}

/// 计划购买的单件道具规格（用于任务级前瞻规划）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedItem {
    pub name: String,
    pub cost: u32,
    pub row_hint: u32,
    pub already_active: bool,
}

/// 任务级前瞻规划结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookaheadPlan {
    pub should_visit_shop: bool,
    pub reason: String,
    /// 按单趟最优顺序（行号升序）排列、预计当前积分买得起的待购清单。
    pub buy_order: Vec<String>,
    /// 已知积分不够买的项目（提前识别，避免白跑）。
    pub unaffordable: Vec<String>,
    pub total_estimated_cost: u32,
    /// 如已达本模块目标场次且配置了接力模块，提前给出安全切换路径。
    pub handoff_path: Option<Vec<Screen>>,
}

/// 跨帧确定性资源账本。
#[derive(Debug, Clone, Default)]
pub struct ResourceLedger {
    pub myleague_points: Option<(u32, u64)>,
    pub gp: Option<(u32, u64)>,
    pub boosts: Vec<TrackedBoost>,
    pub matches_completed: u64,
    pub purchases_recorded: u32,
}

impl ResourceLedger {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 显式记录我的联赛积分余额（仅接受合理范围，防止 OCR 乱码污染）。
    pub fn record_points(&mut self, points: u32, now_ms: u64) {
        if points <= 50_000_000 {
            self.myleague_points = Some((points, now_ms));
        }
    }

    /// 显式记录 GP 余额。
    pub fn record_gp(&mut self, gp: u32, now_ms: u64) {
        if gp <= 500_000_000 {
            self.gp = Some((gp, now_ms));
        }
    }

    /// 从任意 OCR 快照机会性提取「我的联赛积分」与「GP」数值（仅在带明确锚点词的行上提取）。
    pub fn observe_ocr(&mut self, ocr: &OcrSnapshot, now_ms: u64) {
        for w in &ocr.words {
            let norm = bot_vision::ocr::normalize(&w.text);
            if norm.contains("我的联赛积分") || norm.contains("联赛积分") {
                if let Some(val) = parse_labeled_number(&norm) {
                    self.record_points(val, now_ms);
                }
            } else if norm.ends_with("gp") && norm.len() <= 16 {
                if let Some(val) = parse_labeled_number(&norm) {
                    self.record_gp(val, now_ms);
                }
            }
        }
    }

    /// 记录或刷新一项已确认生效的加成道具及其剩余有效场次。
    pub fn record_boost(
        &mut self,
        kind: &str,
        level: &str,
        remaining_matches: u32,
        cost: Option<u32>,
        now_ms: u64,
    ) {
        if let Some(existing) = self
            .boosts
            .iter_mut()
            .find(|b| b.kind == kind && b.level == level)
        {
            existing.remaining_matches = remaining_matches;
            existing.cost = cost.or(existing.cost);
            existing.updated_at_ms = now_ms;
            return;
        }
        self.boosts.push(TrackedBoost {
            kind: kind.to_owned(),
            level: level.to_owned(),
            remaining_matches,
            cost,
            updated_at_ms: now_ms,
        });
    }

    /// 每完成一场可信比赛，确定性扣减全部追踪道具的剩余场次，并移除耗尽项。
    pub fn on_match_completed(&mut self) {
        self.matches_completed = self.matches_completed.saturating_add(1);
        for b in &mut self.boosts {
            b.remaining_matches = b.remaining_matches.saturating_sub(1);
        }
        self.boosts.retain(|b| b.remaining_matches > 0);
    }

    /// 校验某项道具在账本中是否仍有剩余有效场次。
    pub fn remaining_for(&self, kind: &str, level: &str) -> u32 {
        self.boosts
            .iter()
            .find(|b| b.kind == kind && (level.is_empty() || b.level == level))
            .map_or(0, |b| b.remaining_matches)
    }

    /// 返回给定有效期（毫秒）内的最新已知我的联赛积分。
    pub fn fresh_points(&self, now_ms: u64, max_age_ms: u64) -> Option<u32> {
        self.myleague_points
            .filter(|(_, ts)| now_ms.saturating_sub(*ts) <= max_age_ms)
            .map(|(pts, _)| pts)
    }

    /// 核对一次购买前后的积分扣减是否与目标商品价格一致。
    pub fn audit_deduction(
        &mut self,
        before_points: Option<u32>,
        after_points: Option<u32>,
        expected_cost: u32,
    ) -> DeductionAudit {
        let (Some(before), Some(after)) = (before_points, after_points) else {
            return DeductionAudit::InsufficientEvidence;
        };
        if after >= before {
            return DeductionAudit::Unchanged;
        }
        let spent = before - after;
        if spent == expected_cost {
            self.purchases_recorded = self.purchases_recorded.saturating_add(1);
            DeductionAudit::Matched { spent }
        } else {
            DeductionAudit::Mismatch {
                expected: expected_cost,
                actual: spent,
            }
        }
    }

    /// 任务级前瞻规划：结合剩余目标场次、当前已知积分、单趟行序与接力目标，
    /// 提前决定是否值得进店、单趟该按什么顺序买，以及到达场次上限后的接力路线。
    pub fn plan_task(
        &self,
        current_screen: Screen,
        remaining_matches: Option<u64>,
        now_ms: u64,
        items: &[PlannedItem],
        handoff_module: Option<&str>,
    ) -> LookaheadPlan {
        // 1) 已达目标场次：绝不进店消费，如有接力模块直接前瞻计算切页路线。
        if remaining_matches == Some(0) {
            let handoff_path = handoff_module.and_then(|next_mod| {
                let goal = navigation::target_for(next_mod);
                flow::plan(current_screen, goal).map(|p| p.path_screens())
            });
            return LookaheadPlan {
                should_visit_shop: false,
                reason: "已达目标场次上限，跳过道具购买".into(),
                buy_order: Vec::new(),
                unaffordable: Vec::new(),
                total_estimated_cost: 0,
                handoff_path,
            };
        }

        // 2) 过滤掉已生效项，并按物品页行序升序排列（单趟顺路买齐，不来回折返）。
        let mut needed: Vec<&PlannedItem> = items.iter().filter(|i| !i.already_active).collect();
        if needed.is_empty() {
            return LookaheadPlan {
                should_visit_shop: false,
                reason: "目标道具均在有效期内，无需进店".into(),
                buy_order: Vec::new(),
                unaffordable: Vec::new(),
                total_estimated_cost: 0,
                handoff_path: None,
            };
        }
        needed.sort_by_key(|i| i.row_hint);

        // 3) 若有最近 10 分钟内的积分读数，提前筛掉确定买不起的项，避免白跑一趟商店。
        let known_pts = self.fresh_points(now_ms, 10 * 60 * 1000);
        let mut budget = known_pts;
        let mut buy_order = Vec::new();
        let mut unaffordable = Vec::new();
        let mut total_cost = 0u32;

        for item in needed {
            match budget {
                Some(rem) if rem < item.cost => {
                    unaffordable.push(item.name.clone());
                }
                Some(rem) => {
                    budget = Some(rem - item.cost);
                    total_cost = total_cost.saturating_add(item.cost);
                    buy_order.push(item.name.clone());
                }
                None => {
                    total_cost = total_cost.saturating_add(item.cost);
                    buy_order.push(item.name.clone());
                }
            }
        }

        if buy_order.is_empty() {
            return LookaheadPlan {
                should_visit_shop: false,
                reason: format!(
                    "已知积分 {} 不足购买任何待购道具，跳过进店",
                    known_pts.unwrap_or(0)
                ),
                buy_order,
                unaffordable,
                total_estimated_cost: 0,
                handoff_path: None,
            };
        }

        LookaheadPlan {
            should_visit_shop: true,
            reason: format!(
                "单趟规划购买 {} 件（预计 {} 积分）",
                buy_order.len(),
                total_cost
            ),
            buy_order,
            unaffordable,
            total_estimated_cost: total_cost,
            handoff_path: None,
        }
    }
}

fn parse_labeled_number(norm: &str) -> Option<u32> {
    let mut best: Option<u32> = None;
    let mut cur = String::new();
    for ch in norm.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if matches!(ch, ',' | '，') && !cur.is_empty() {
            continue;
        } else if !cur.is_empty() {
            if let Ok(v) = cur.parse::<u32>() {
                best = Some(best.map_or(v, |b| b.max(v)));
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(v) = cur.parse::<u32>() {
            best = Some(best.map_or(v, |b| b.max(v)));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrSnapshotWord;

    #[test]
    fn deterministic_boost_countdown_and_deduction_audit() {
        let mut ledger = ResourceLedger::default();
        let snap = OcrSnapshot {
            words: vec![
                OcrSnapshotWord { text: "我的联赛积分 12,000".into(), x: 0.8, y: 0.1, w: 0.2, h: 0.04 },
                OcrSnapshotWord { text: "85,000 GP".into(), x: 0.6, y: 0.1, w: 0.12, h: 0.04 },
            ],
            width: 1280,
            height: 720,
        };
        ledger.observe_ocr(&snap, 1_000);
        assert_eq!(ledger.fresh_points(2_000, 60_000), Some(12_000));
        assert_eq!(ledger.gp, Some((85_000, 1_000)));

        // 正确扣费 9,000 积分
        assert_eq!(
            ledger.audit_deduction(Some(12_000), Some(3_000), 9_000),
            DeductionAudit::Matched { spent: 9_000 }
        );
        // 误买同价/错价 3,000 立即报警
        assert_eq!(
            ledger.audit_deduction(Some(12_000), Some(9_000), 9_000),
            DeductionAudit::Mismatch { expected: 9_000, actual: 3_000 }
        );
        // 有效 3 场的经验 4 倍按场次确定性扣减
        ledger.record_boost("exp", "4倍", 3, Some(9_000), 2_000);
        assert_eq!(ledger.remaining_for("exp", "4倍"), 3);
        ledger.on_match_completed();
        ledger.on_match_completed();
        assert_eq!(ledger.remaining_for("exp", "4倍"), 1);
        ledger.on_match_completed();
        assert_eq!(ledger.remaining_for("exp", "4倍"), 0);
    }

    #[test]
    fn task_lookahead_skips_shop_at_limit_and_orders_single_trip_batch() {
        let mut ledger = ResourceLedger::default();
        ledger.record_points(10_000, 1_000);
        let items = vec![
            PlannedItem { name: "教练加成".into(), cost: 3_000, row_hint: 13, already_active: false },
            PlannedItem { name: "经验4倍".into(), cost: 9_000, row_hint: 6, already_active: false },
            PlannedItem { name: "状态好+".into(), cost: 1_000, row_hint: 2, already_active: false },
        ];

        // 1) 10,000 积分单趟顺路买：行 2（状态 1000）+ 行 6（经验4倍 9000）= 10000，行 13 预算不足提前剔除
        let p = ledger.plan_task(Screen::LeaguePage, Some(5), 2_000, &items, None);
        assert!(p.should_visit_shop);
        assert_eq!(p.buy_order, vec!["状态好+", "经验4倍"]);
        assert_eq!(p.unaffordable, vec!["教练加成"]);
        assert_eq!(p.total_estimated_cost, 10_000);

        // 2) 积分 500 全部买不起：直接跳过进店
        ledger.record_points(500, 3_000);
        let p2 = ledger.plan_task(Screen::LeaguePage, Some(5), 4_000, &items, None);
        assert!(!p2.should_visit_shop);

        // 3) 剩余场次 0 且配置了接力模块：跳过商店并预演切页路径
        let p3 = ledger.plan_task(
            Screen::LeaguePage,
            Some(0),
            4_000,
            &items,
            Some(bot_core::catalog::ids::INTL_WEEKLY),
        );
        assert!(!p3.should_visit_shop);
        assert_eq!(p3.handoff_path, Some(vec![Screen::LeaguePage, Screen::MatchHub]));
    }
}
