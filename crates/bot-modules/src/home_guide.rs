//! 启动引导：挂机启动时若游戏停在其他模块的页面（不是主菜单、也不是本模块界面），
//! 先连续按 B 收敛回主菜单，再交给模块自己的主页导航流程。
//!
//! 对应正式版 `src/EfootballBot/Core/Bot/Match/ReturnToHomeGuide.cs`（逐行照抄）。
//!
//! ## 为什么需要
//!
//! 各模块原本只有「从主菜单出发」这一条导航链（主菜单 → 比赛页 → 磁贴定位 →
//! 目标模块）。若启动时停在别的模块页（例如在我的联赛页启动周活动），共享分类
//! 会把该页当成「前往比赛」类页面直接开赛，结果是**互相都去不了，只有从主页
//! 这条路才通**。
//!
//! ## 分工
//!
//! 「当前是不是主菜单 / 是不是本模块页 / 是不是别的模块残留页」由调用方判定
//! （模块自己最清楚），本 helper 只负责「连续 B 退 + 预算 + 日志」这一段。
//! 这样它不需要引用任何模块类型，放在共享层也不会破坏模块互不引用的约定。
//!
//! ## 预算为什么是 6 次
//!
//! 正式版原注释：「残留页多次未退出，暂停 8s 后重试（若反复出现请回报日志）」。
//! 6 次足够穿过「比赛页 → 板块页 → 子页 → 弹窗 → 主页」这种最深的残留叠层；
//! 再多的 B 只会在主页上把光标退出比赛入口，反而要重新导航。

use bot_engine::decide::ActionKind;
use bot_engine::SideEffect;

/// 引导失败时的退避时间（毫秒）。正式版 `return 8000`。
pub const STUCK_PAUSE_MS: u32 = 8000;
/// 每按一次 B 之后的等待（毫秒）。正式版 `return 2400`。
pub const BACK_WAIT_MS: u32 = 2400;
/// 连续 B 的预算。超过就暂停而不是继续按。
pub const MAX_ESCAPE_ATTEMPTS: u32 = 6;

/// 一轮引导的结论。
#[derive(Debug, Clone, PartialEq)]
pub enum GuideStep {
    /// 不接管：调用方继续自己的正常流程。
    Skip,
    /// 不接管，但有话要说（例如「已收敛回主页」）。
    ///
    /// 为什么要单独一个变体而不是给 `Skip` 加字段：`Skip` 是「什么都没发生」，
    /// 调用方可以直接 `if step == Skip { 继续 }`；有日志的一轮必须让调用方
    /// **先转出发日志**再继续，否则「已收敛回主页」这条唯一的成功信号就丢了。
    Notify { effects: Vec<SideEffect> },
    /// 按 B 退回主页。
    Back { wait_ms: u32, effects: Vec<SideEffect> },
    /// 退不动了：暂停一会儿重试。
    Pause { wait_ms: u32, effects: Vec<SideEffect> },
}

impl GuideStep {
    /// 本轮该等多久（`Skip` / `Notify` 为 0，表示立刻交还调用方）。
    pub fn wait_ms(&self) -> u32 {
        match self {
            Self::Skip | Self::Notify { .. } => 0,
            Self::Back { wait_ms, .. } | Self::Pause { wait_ms, .. } => *wait_ms,
        }
    }

    /// 本轮要发出去的日志（交给模块层统一转出去）。
    pub fn into_effects(self) -> Vec<SideEffect> {
        match self {
            Self::Skip => Vec::new(),
            Self::Notify { effects }
            | Self::Back { effects, .. }
            | Self::Pause { effects, .. } => effects,
        }
    }
}

/// 启动引导器。
#[derive(Debug, Default)]
pub struct ReturnToHomeGuide {
    /// 是否正在引导中（用于「收敛回主页」那条一次性日志）。
    guiding: bool,
    /// 已经按了几次 B。
    escape_attempts: u32,
    /// 本 helper 自己的日志缓冲（模块 `take_effects` 时一起吐出去）。
    effects: Vec<SideEffect>,
}

impl ReturnToHomeGuide {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_guiding(&self) -> bool {
        self.guiding
    }

    /// 每轮在模块 `step` 的入口调用。
    ///
    /// - `is_main_menu`：当前是否主菜单（含各服主页）——到主页即结束引导；
    /// - `is_own_page`：当前是否本模块自己的界面——命中就跳过引导（半途续接）；
    /// - `is_other_page`：当前是否其他模块的残留页——命中就进入/继续引导。
    pub fn step(&mut self, is_main_menu: bool, is_own_page: bool, is_other_page: bool) -> GuideStep {
        if is_main_menu {
            if self.guiding {
                self.guiding = false;
                self.effects.push(SideEffect::Log {
                    level: "Success",
                    text: "已收敛回主页，开始正常导航".to_string(),
                });
            }
            self.escape_attempts = 0;
            return self.drain(GuideStep::Skip);
        }
        if is_own_page {
            // 半途启动落在自己模块页：保留既有续接能力，不踢回主页。
            if self.guiding {
                self.guiding = false;
                self.escape_attempts = 0;
            }
            return self.drain(GuideStep::Skip);
        }
        if !is_other_page && !self.guiding {
            // 既非主页也非残留页（例如比赛中 / 加载页）：不接管。
            return self.drain(GuideStep::Skip);
        }

        self.guiding = true;
        self.escape_attempts += 1;
        if self.escape_attempts > MAX_ESCAPE_ATTEMPTS {
            self.effects.push(SideEffect::Log {
                level: "Error",
                text: format!(
                    "残留页多次未退出，暂停 {}s 后重试（若反复出现请回报日志）",
                    STUCK_PAUSE_MS / 1000
                ),
            });
            // 「6 次仍未离开」在本仓库没有可疑帧收集器，日志里已经写明，
            // 不再单独发 Capture —— 否则每 8 秒存一张图，一晚上把磁盘写满。
            self.effects.push(SideEffect::Capture {
                tag: "home_guide_stuck".to_string(),
                reason: "残留页 B 退主页 6 次仍未离开".to_string(),
            });
            self.escape_attempts = 0;
            return self.drain(GuideStep::Pause {
                wait_ms: STUCK_PAUSE_MS,
                effects: Vec::new(),
            });
        }

        self.effects.push(SideEffect::Log {
            level: "Info",
            text: format!(
                "其他模块残留页面，B 退回主页（{}/{MAX_ESCAPE_ATTEMPTS}）",
                self.escape_attempts
            ),
        });
        self.drain(GuideStep::Back {
            wait_ms: BACK_WAIT_MS,
            effects: Vec::new(),
        })
    }

    /// 复位（换会话 / 换模块时）。
    pub fn reset(&mut self) {
        self.guiding = false;
        self.escape_attempts = 0;
        self.effects.clear();
    }

    /// 取出日志（模块 `take_effects` 里调用）。
    pub fn take_effects(&mut self) -> Vec<SideEffect> {
        std::mem::take(&mut self.effects)
    }

    /// 把本轮日志并进结论里，保证调用方「一个返回值就能拿到全部副作用」。
    fn drain(&mut self, mut step: GuideStep) -> GuideStep {
        let pending = std::mem::take(&mut self.effects);
        if pending.is_empty() {
            return step;
        }
        match &mut step {
            GuideStep::Skip => GuideStep::Notify { effects: pending },
            GuideStep::Notify { effects }
            | GuideStep::Back { effects, .. }
            | GuideStep::Pause { effects, .. } => {
                effects.splice(0..0, pending);
                step
            }
        }
    }

    /// 引导给出的动作（调用方映射成自己的 `StepOutcome`）。
    pub fn action_of(step: &GuideStep) -> Option<ActionKind> {
        match step {
            GuideStep::Back { .. } => Some(ActionKind::Back),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_main_menu_never_takes_over() {
        let mut g = ReturnToHomeGuide::new();
        assert_eq!(g.step(true, false, false), GuideStep::Skip);
        assert!(!g.is_guiding());
    }

    #[test]
    fn the_own_module_page_is_left_alone() {
        let mut g = ReturnToHomeGuide::new();
        assert_eq!(g.step(false, true, true), GuideStep::Skip);
        assert!(!g.is_guiding());
    }

    #[test]
    fn a_page_that_is_neither_home_nor_residual_is_left_alone() {
        let mut g = ReturnToHomeGuide::new();
        assert_eq!(g.step(false, false, false), GuideStep::Skip);
    }

    #[test]
    fn a_residual_page_is_backed_out_of() {
        let mut g = ReturnToHomeGuide::new();
        let step = g.step(false, false, true);
        assert_eq!(ReturnToHomeGuide::action_of(&step), Some(ActionKind::Back));
        assert_eq!(step.wait_ms(), BACK_WAIT_MS);
        assert!(g.is_guiding());
        let effects = step.into_effects();
        assert!(effects.iter().any(|e| matches!(
            e,
            SideEffect::Log { text, .. } if text.contains("B 退回主页（1/6）")
        )));
    }

    #[test]
    fn guiding_continues_while_the_page_stays_wrong() {
        let mut g = ReturnToHomeGuide::new();
        g.step(false, false, true);
        // 第二拍 `is_other_page` 已经不成立，但 `guiding` 为真仍要继续退。
        let step = g.step(false, false, false);
        assert_eq!(ReturnToHomeGuide::action_of(&step), Some(ActionKind::Back));
    }

    #[test]
    fn reaching_the_home_page_ends_the_guide() {
        let mut g = ReturnToHomeGuide::new();
        g.step(false, false, true);
        let step = g.step(true, false, false);
        assert_eq!(ReturnToHomeGuide::action_of(&step), None);
        assert!(!g.is_guiding());
        assert!(step.into_effects().iter().any(|e| matches!(
            e,
            SideEffect::Log { text, .. } if text.contains("已收敛回主页")
        )));
    }

    #[test]
    fn the_own_page_also_ends_an_in_progress_guide() {
        let mut g = ReturnToHomeGuide::new();
        g.step(false, false, true);
        g.step(false, true, false);
        assert!(!g.is_guiding());
    }

    #[test]
    fn six_failed_backs_pause_instead_of_spamming() {
        let mut g = ReturnToHomeGuide::new();
        for _ in 0..MAX_ESCAPE_ATTEMPTS {
            let step = g.step(false, false, true);
            assert_eq!(ReturnToHomeGuide::action_of(&step), Some(ActionKind::Back));
        }
        let step = g.step(false, false, true);
        assert_eq!(ReturnToHomeGuide::action_of(&step), None);
        assert_eq!(step.wait_ms(), STUCK_PAUSE_MS);
        let effects = step.into_effects();
        assert!(effects
            .iter()
            .any(|e| matches!(e, SideEffect::Capture { tag, .. } if tag == "home_guide_stuck")));
    }

    #[test]
    fn the_budget_resets_after_a_pause() {
        let mut g = ReturnToHomeGuide::new();
        for _ in 0..=MAX_ESCAPE_ATTEMPTS {
            g.step(false, false, true);
        }
        // 退避之后是从 1 重新数，不是继续累加。
        let step = g.step(false, false, true);
        assert_eq!(ReturnToHomeGuide::action_of(&step), Some(ActionKind::Back));
        assert!(step.into_effects().iter().any(|e| matches!(
            e,
            SideEffect::Log { text, .. } if text.contains("（1/6）")
        )));
    }

    #[test]
    fn reset_forgets_everything() {
        let mut g = ReturnToHomeGuide::new();
        g.step(false, false, true);
        g.reset();
        assert!(!g.is_guiding());
        assert_eq!(g.step(false, false, false), GuideStep::Skip);
    }
}
