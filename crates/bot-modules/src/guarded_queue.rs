//! 带「页面通行证 + 回执确认」的动作队列（PR-01 + PR-02）。
//!
//! 解决两类反复出现的自动化串台问题：
//! 1. **按键被节流吞掉**：旧代码在 `step()` 里直接 `pop_front()`，如果引擎因为
//!    防连点窗口未到（`Deferred`）或底层发送失败（`Failed`）没把按键送出去，
//!    这步操作就被永久丢弃。现在改为 `peek_for()` 偷看队头，等引擎回执 `Sent`
//!    才真正弹出；收到 `Deferred`/`Failed` 时保留队头等待下一拍重发。
//! 2. **切页/弹窗后继续盲按**：队列生成时绑定允许生效的页面集合（页面通行证）。
//!    只要当前画面切走或突然弹出未授权的弹窗，队列立即作废清空，绝不把旧页面的
//!    剩余按键打在新页面上。
//!
//! 同时向后兼容直接调用 `scenario.step()` 而不走 `Engine` 的单元测试：
//! 若上一拍发出的 `in_flight` 动作在下一拍 `peek_for()` 时还没收到回执
//! （说明调用方没有运行引擎回执循环），会自动将其视为已发出并弹出后再取下一步。

use std::collections::VecDeque;

use bot_engine::decide::{ActionKind, Screen};
use bot_engine::ActionReceipt;

/// 带页面通行证和动作回执确认的动作队列。
#[derive(Debug, Clone, Default)]
pub struct GuardedQueue {
    actions: VecDeque<ActionKind>,
    /// 本批动作允许继续执行的页面集合；为空表示无有效计划。
    allowed_screens: Vec<Screen>,
    /// 上一拍刚刚提交、等待引擎回执的队头动作。
    in_flight: Option<ActionKind>,
}

impl GuardedQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空队列、通行证与在途标记。
    pub fn clear(&mut self) {
        self.actions.clear();
        self.allowed_screens.clear();
        self.in_flight = None;
    }

    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    pub(crate) fn permits(&self, screen: Screen) -> bool {
        !self.is_empty() && self.allowed_screens.contains(&screen)
    }

    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// 装入一批只允许在 `allowed` 指定页面集合内执行的动作（会覆盖旧计划）。
    pub fn replace<I>(&mut self, allowed: &[Screen], actions: I)
    where
        I: IntoIterator<Item = ActionKind>,
    {
        self.clear();
        self.actions.extend(actions);
        if !self.actions.is_empty() {
            self.allowed_screens.extend_from_slice(allowed);
        }
    }

    /// 装入一批只允许在单个页面 `screen` 执行的动作（会覆盖旧计划）。
    pub fn replace_on<I>(&mut self, screen: Screen, actions: I)
    where
        I: IntoIterator<Item = ActionKind>,
    {
        self.replace(&[screen], actions);
    }

    /// 若当前页面持有合法通行证，偷看队头动作并标记为在途；
    /// 若页面已不在允许集合中（切页或突发弹窗），立即作废整个队列并返回 `None`。
    pub fn peek_for(&mut self, current: Screen) -> Option<ActionKind> {
        if self.actions.is_empty() {
            self.allowed_screens.clear();
            self.in_flight = None;
            return None;
        }
        if !self.allowed_screens.contains(&current) {
            self.clear();
            return None;
        }
        // 兼容直接调 `Scenario::step()` 的无引擎单测：
        // 真实引擎在同一拍内必定调用 `on_action_receipt()` 把 `in_flight` 置回 `None`。
        // 若进入下一拍时 `in_flight` 仍有值，说明调用方未跑回执循环，默认上一拍已消费。
        if let Some(prev) = self.in_flight.take() {
            if self.actions.front().copied() == Some(prev) {
                self.actions.pop_front();
            }
        }
        let next = self.actions.front().copied();
        if let Some(act) = next {
            self.in_flight = Some(act);
        } else {
            self.allowed_screens.clear();
        }
        next
    }

    pub(crate) fn awaiting(&self, action: ActionKind) -> bool {
        self.in_flight == Some(action) && self.actions.front().copied() == Some(action)
    }

    /// 接收引擎动作回执：
    /// - `Sent`：真正弹出队头；
    /// - `Deferred` / `Failed`：保留队头，清掉在途标记以便下一拍重试；
    /// - `Invalidated`：作废整条队列。
    pub fn on_receipt(&mut self, action: ActionKind, receipt: ActionReceipt) {
        if !self.awaiting(action) {
            return;
        }
        self.in_flight = None;
        match receipt {
            ActionReceipt::Sent => {
                self.actions.pop_front();
                if self.actions.is_empty() {
                    self.allowed_screens.clear();
                }
            }
            ActionReceipt::Deferred | ActionReceipt::Failed => {}
            ActionReceipt::Invalidated => self.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_keeps_front_action_until_sent() {
        let mut q = GuardedQueue::new();
        q.replace_on(Screen::LeaguePage, [ActionKind::Back, ActionKind::Back]);

        assert_eq!(q.peek_for(Screen::LeaguePage), Some(ActionKind::Back));
        q.on_receipt(ActionKind::Back, ActionReceipt::Deferred);
        assert_eq!(q.len(), 2);

        assert_eq!(q.peek_for(Screen::LeaguePage), Some(ActionKind::Back));
        q.on_receipt(ActionKind::Back, ActionReceipt::Sent);
        assert_eq!(q.len(), 1);

        assert_eq!(q.peek_for(Screen::LeaguePage), Some(ActionKind::Back));
        q.on_receipt(ActionKind::Back, ActionReceipt::Sent);
        assert!(q.is_empty());
        assert_eq!(q.peek_for(Screen::LeaguePage), None);
    }

    #[test]
    fn failed_keeps_front_action_for_retry() {
        let mut q = GuardedQueue::new();
        q.replace_on(Screen::MainMenu, [ActionKind::Right, ActionKind::Confirm]);

        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Right));
        q.on_receipt(ActionKind::Right, ActionReceipt::Failed);
        assert_eq!(q.len(), 2);
        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Right));
    }

    #[test]
    fn popup_or_page_change_clears_remaining_queue() {
        let mut q = GuardedQueue::new();
        q.replace(
            &[Screen::MainMenu, Screen::MatchHub],
            [ActionKind::Right, ActionKind::Confirm],
        );

        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Right));
        q.on_receipt(ActionKind::Right, ActionReceipt::Sent);
        assert_eq!(q.len(), 1);

        // 突然弹出确认框，剩余的 Confirm 必须立刻作废，不能穿透打在弹窗上。
        assert_eq!(q.peek_for(Screen::HasConfirm), None);
        assert!(q.is_empty());
        // 即使之后回到 MainMenu，旧队列也已彻底失效。
        assert_eq!(q.peek_for(Screen::MainMenu), None);
    }

    #[test]
    fn invalidated_receipt_clears_entire_queue() {
        let mut q = GuardedQueue::new();
        q.replace_on(Screen::MainMenu, [ActionKind::Right, ActionKind::Confirm]);

        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Right));
        q.on_receipt(ActionKind::Right, ActionReceipt::Invalidated);
        assert!(q.is_empty());
    }

    #[test]
    fn late_receipt_does_not_detach_new_in_flight_action() {
        let mut q = GuardedQueue::new();
        q.replace_on(Screen::MainMenu, [ActionKind::Down]);
        q.peek_for(Screen::MainMenu);
        q.clear();
        q.replace_on(Screen::MainMenu, [ActionKind::Right, ActionKind::Confirm]);
        q.peek_for(Screen::MainMenu);
        q.on_receipt(ActionKind::Down, ActionReceipt::Sent);
        q.on_receipt(ActionKind::Right, ActionReceipt::Invalidated);
        assert!(q.is_empty());
    }

    #[test]
    fn standalone_step_without_receipt_still_advances() {
        let mut q = GuardedQueue::new();
        q.replace_on(Screen::MainMenu, [ActionKind::Right, ActionKind::Confirm]);

        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Right));
        // 未调 on_receipt，模拟无引擎直调 step 的单测
        assert_eq!(q.peek_for(Screen::MainMenu), Some(ActionKind::Confirm));
        assert_eq!(q.peek_for(Screen::MainMenu), None);
    }
}
