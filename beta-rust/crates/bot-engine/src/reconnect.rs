//! 掉线重连弹窗的**判定状态机**（引擎侧）。
//!
//! 识别本身（像素版式 + 弹窗带文字）在 `bot_vision::reconnect` 里；这里只留两样东西：
//! 判定档位的三档状态机、以及「这一轮该按什么」的中性表达。这样拆的原因是
//! `bot-engine` 不依赖 `bot-vision`（引擎不该为了一次像素扫描拖进整条视觉链路），
//! 由上层 IO（`RealIo`）做识别、把结论塞进 [`ReconnectProbe`]。
//!
//! # 立论原文（正式版 `PopupBrain` / `BotEngine` 注释，逐字保留）
//!
//! 「掉线重连弹窗（系统级）：与服务器通讯中断时游戏自己弹出，盖在任何界面上
//! （实机 2026-11-20 11:10：天梯巅峰赛跑到一半弹出『要重新连接吗？』和『和 实况足球
//! 进行通讯时发生未知错误』/ 上＝取消（默认焦点）、下＝重试）。场景层对此页只有
//! 『Unknown → 盲按』，而盲按 A 正好落在『取消』上 = 放弃重连，游戏随后退回标题/黑屏，
//! 挂机整夜空转。统一在引擎层拦截：向下挪一格到『重试』再 A，场内场外、所有模块都逃不掉。
//! 识别不到就不碰（绝不盲按）。」
//!
//! 「文字证据（弹窗带里的标题整词 + 『重试』整词）一票通过；只有版式证据要连成两轮才动手；
//! 没证据就什么都不做。2026-11-20 15:23 实机：天梯活动页被老版『四周暗 + 中央亮』判成掉线
//! 弹窗，于是每 6 秒『下 + A』在活页面上乱点 —— 单帧版式证据从此一律不按键。」

/// 只有版式证据（读不出字）时要连续几轮都成立才动手。
///
/// 加载页/过场页会闪出同样的版式（黑底 + 居中浅灰面板），单帧就按会打偏。
pub const STRUCTURAL_CONFIRM_ROUNDS: u32 = 2;

/// 动手之后的冷却：与正式版 `HandleReconnectDialogAsync` 之后的 `Delay(2500)` 对齐。
///
/// 重连握手要用好几秒（服务器发现断线 → 重建会话 → 客户端收到结果），
/// 期间弹窗还在，但重复按键会让游戏把「重试」当连点、直接判失败。
pub const RECONNECT_ACT_COOLDOWN_MS: u64 = 2_500;

/// 只观察到版式证据时的告警节流（正式版 30 秒）。
pub const RECONNECT_PENDING_LOG_MS: u64 = 30_000;

/// 这一轮该怎么按（与 C# `PopupAction` 的三个重连分支同语义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectAction {
    /// 焦点已在「重试」→ 直接 A。
    PressConfirm,
    /// 上×1 挪到「重试」再 A（换皮版式把「重试」摆在上面）。
    UpThenConfirm,
    /// 下×1 挪到「重试」再 A（默认焦点在「取消」上，实机 2026-11-20 就是这一版）。
    DownThenConfirm,
}

impl ReconnectAction {
    /// 要不要先挪一格、往哪挪（`None` = 焦点已在「重试」上，直接 A）。
    pub fn direction(self) -> Option<bool> {
        match self {
            ReconnectAction::PressConfirm => None,
            ReconnectAction::UpThenConfirm => Some(true),
            ReconnectAction::DownThenConfirm => Some(false),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ReconnectAction::PressConfirm => "直接 A",
            ReconnectAction::UpThenConfirm => "上×1 → A",
            ReconnectAction::DownThenConfirm => "下×1 → A",
        }
    }
}

/// 上层 IO 每帧算出的识别结论（识别不到就给 `None`，引擎不会碰任何东西）。
#[derive(Debug, Clone, PartialEq)]
pub struct ReconnectProbe {
    /// 是否靠**画面文字**认出来的（`true` = 一票通过；`false` = 只有版式证据，要连两轮）。
    pub text_evidence: bool,
    /// 这一轮该按什么。
    pub action: ReconnectAction,
    /// 判定说明（写日志用，正式版 `out note` 的同位）。
    pub note: String,
}

/// 判定档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectVerdict {
    /// 不是掉线弹窗（或证据不足，本帧不动）。
    None,
    /// 版式像，但还没有文字证据：先观察一轮，暂不按键。
    Pending,
    /// 确认是掉线弹窗：动手。
    Act,
}

/// 三档判定器。
#[derive(Debug, Default, Clone)]
pub struct ReconnectWatch {
    structural_hits: u32,
}

impl ReconnectWatch {
    pub fn new() -> Self {
        Self { structural_hits: 0 }
    }

    pub fn structural_hits(&self) -> u32 {
        self.structural_hits
    }

    pub fn reset(&mut self) {
        self.structural_hits = 0;
    }

    /// 吃一帧识别结论。
    pub fn observe(&mut self, probe: Option<&ReconnectProbe>) -> ReconnectVerdict {
        let Some(probe) = probe else {
            self.structural_hits = 0;
            return ReconnectVerdict::None;
        };
        if probe.text_evidence {
            self.structural_hits = 0;
            return ReconnectVerdict::Act;
        }
        self.structural_hits = self.structural_hits.saturating_add(1);
        if self.structural_hits >= STRUCTURAL_CONFIRM_ROUNDS {
            ReconnectVerdict::Act
        } else {
            ReconnectVerdict::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(text: bool) -> ReconnectProbe {
        ReconnectProbe {
            text_evidence: text,
            action: ReconnectAction::DownThenConfirm,
            note: "焦点在「取消」".into(),
        }
    }

    #[test]
    fn no_probe_never_acts_and_clears_the_streak() {
        let mut w = ReconnectWatch::new();
        assert_eq!(w.observe(Some(&probe(false))), ReconnectVerdict::Pending);
        assert_eq!(w.observe(None), ReconnectVerdict::None);
        assert_eq!(w.structural_hits(), 0);
    }

    #[test]
    fn text_evidence_acts_on_the_first_frame() {
        let mut w = ReconnectWatch::new();
        assert_eq!(w.observe(Some(&probe(true))), ReconnectVerdict::Act);
        assert_eq!(w.structural_hits(), 0);
    }

    #[test]
    fn structural_evidence_needs_two_rounds() {
        let mut w = ReconnectWatch::new();
        assert_eq!(w.observe(Some(&probe(false))), ReconnectVerdict::Pending);
        assert_eq!(w.observe(Some(&probe(false))), ReconnectVerdict::Act);
    }

    #[test]
    fn text_evidence_resets_a_partial_structural_streak() {
        let mut w = ReconnectWatch::new();
        assert_eq!(w.observe(Some(&probe(false))), ReconnectVerdict::Pending);
        assert_eq!(w.observe(Some(&probe(true))), ReconnectVerdict::Act);
        assert_eq!(w.structural_hits(), 0);
    }

    #[test]
    fn action_labels_match_the_csharp_semantics() {
        assert_eq!(ReconnectAction::DownThenConfirm.label(), "下×1 → A");
        assert_eq!(ReconnectAction::UpThenConfirm.label(), "上×1 → A");
        assert_eq!(ReconnectAction::PressConfirm.label(), "直接 A");
    }
}
