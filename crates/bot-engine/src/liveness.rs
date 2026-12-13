//! 手柄输入活性判据（对应 C# `InputLivenessProbe` 的判定部分）。
//!
//! ## 判什么
//!
//! 同一段**可读文字**连续 45 秒一字不差、期间还按过 3 次键 —— 这不是「正在玩游戏」，
//! 是「卡住了」。此时依次按下 / A / B 并各重读一次页面文字：任何一次变了说明游戏
//! 确实收到输入，判活；三次都没变才判死。
//!
//! ## 为什么在引擎层
//!
//! 这是**全局**问题：所有模块共用同一条输入链路，某一个模块自己判死没有意义
//! （换模块照样按不进去）。正式版也放在 `BotEngine` 主循环里，判死后直接停会话。
//!
//! ## 为什么不用像素
//!
//! 菜单背景有动画，像素永远在变 —— 用它判「画面有没有反应」恒为真，等于不判。
//! 比赛中比分 / 计时每秒都在变，所以比赛里天然不会触发（不会误判）。
//!
//! 识别与指纹计算在 `bot_vision::liveness`（要读 OCR 结果），这里只留纯判定。

/// 同屏文字保持不变多久才值得探测（毫秒）。
/// 设为 38 秒，确保在默认 45 秒页面超时强停前优先触发活性自救探针。
pub const STUCK_MS: u64 = 38_000;

/// 这期间至少要按下这么多次键，才说明「我们确实在操作但它没反应」。
pub const MIN_ACTIONS_DURING_STUCK: u32 = 3;

/// 每次探测按键之后等多久再重读页面（毫秒）。
///
/// 从 700ms 放宽到 1200ms：网络或系统瞬时卡顿时画面刷新偏慢，避免读到按键前的缓存帧。
pub const PROBE_STEP_DELAY_MS: u64 = 1200;

/// 首次探测无响应后的安静冷却时长（毫秒）：3 分钟（对齐正式版 `v7.3.2` `LivenessRetryCooldownMs`）。
///
/// 慢机器加载、长过场或服务器瞬时卡顿都可能让首轮探测「没反应」；首次只记告警并冷却 3 分钟，
/// 冷却到期后在同一类死页面上再次确认无响应（两振出局）才真正停机。
pub const RETRY_COOLDOWN_MS: u64 = 180_000;

/// 判死时给用户的提示（与正式版同一口径：说清楚「下一步做什么」，不打堆栈）。
pub const DEAD_MESSAGE: &str =
    "游戏没有收到任何手柄输入：同一页面文字卡住超过 60 秒，期间按了方向键 / A / B 都没有任何反应。\
     挂机已停止，避免继续盲按。\n\
     常见原因：掌机 / 笔记本睡眠唤醒后 Steam Input 转发层卡死，或 XInputProxy 代理未生效。\n\
     处理办法：完全退出 Steam（托盘右键→退出）后重新打开游戏再试，必要时重启电脑；\
     也可在 Steam 库右键 eFootball → 属性 → 控制器，停用 Steam Input。";

/// 这一拍该做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessVerdict {
    /// 页面不参与判定（空页 / 太短 / 水印页）或刚换过页：什么都不做。
    Idle,
    /// 同屏时间还不够长，或按键次数不够：继续观察。
    Watching,
    /// 条件齐了：该跑探测序列（下 / A / B，每次之后重读页面）。
    Probe,
}

/// 输入活性的状态机。
#[derive(Debug, Default)]
pub struct LivenessWatch {
    /// 上一拍的页面指纹（`None` = 这一拍不参与判定）。
    signature: Option<String>,
    /// 这段指纹是从什么时刻开始的。
    since_ms: u64,
    /// 这段指纹期间按过几次键。
    actions: u32,
    /// 已经探测过一次而没结论时，避免每拍都重跑探测（一次探测要 2.1 秒）。
    probed: bool,
    /// 连续多少轮探测判定无响应（两振出局：`< 2` 进入 3 分钟冷却，`>= 2` 停会话）。
    dead_streak: u32,
    /// 首次判死后的冷却截止时刻（毫秒）；未到期前不再触发探测。
    retry_at_ms: u64,
}

impl LivenessWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// 复位（会话启停、判活之后都要调）。
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 这段时间里按过几次键（供引擎在发键后自增）。
    pub fn actions(&self) -> u32 {
        self.actions
    }

    /// 记一次按键（引擎每 `tap` 成功一次就调）。
    pub fn note_action(&mut self) {
        self.actions = self.actions.saturating_add(1);
    }

    /// 喂这一拍的指纹，拿该做什么。
    ///
    /// `signature` 为 `None` 表示这一拍不参与判定（识别层已排掉水印页/短页/球场）。
    pub fn observe(&mut self, signature: Option<&str>, now_ms: u64) -> LivenessVerdict {
        let Some(sig) = signature else {
            // 不参与判定的页面（加载页、水印页、球场、黑屏）：清空当前页面驻留计时。
            self.signature = None;
            self.actions = 0;
            self.probed = false;
            return LivenessVerdict::Idle;
        };
        if let Some(prev) = self.signature.as_deref() {
            if prev != sig {
                // 页面文字变了：说明游戏还在动，此前累计的「疑似失活」次数一并作废。
                self.signature = Some(sig.to_string());
                self.since_ms = now_ms;
                self.actions = 0;
                self.probed = false;
                self.dead_streak = 0;
                self.retry_at_ms = 0;
                return LivenessVerdict::Watching;
            }
        } else {
            if now_ms < self.retry_at_ms {
                return LivenessVerdict::Watching;
            }
            self.signature = Some(sig.to_string());
            self.since_ms = now_ms;
            self.actions = 0;
            self.probed = false;
            return LivenessVerdict::Watching;
        }

        if now_ms < self.retry_at_ms {
            return LivenessVerdict::Watching;
        }
        if self.probed {
            // 本轮已经探过：等页面变化或指纹换掉再说，别每拍重跑探测序列。
            return LivenessVerdict::Watching;
        }
        let stuck = now_ms.saturating_sub(self.since_ms) >= STUCK_MS;
        if stuck && self.actions >= MIN_ACTIONS_DURING_STUCK {
            self.probed = true;
            return LivenessVerdict::Probe;
        }
        LivenessVerdict::Watching
    }

    /// 记录一次探测无响应结论（对齐正式版 `v7.3.2` 两振出局）。
    ///
    /// 返回 `true` = 已连续两次确认无响应，应当停机；
    /// 返回 `false` = 首次无响应，已进入 [`RETRY_COOLDOWN_MS`] 冷却等待二次复核。
    pub fn note_probe_dead(&mut self, now_ms: u64) -> bool {
        self.dead_streak = self.dead_streak.saturating_add(1);
        if self.dead_streak < 2 {
            self.retry_at_ms = now_ms.saturating_add(RETRY_COOLDOWN_MS);
            self.signature = None;
            self.actions = 0;
            self.probed = false;
            false
        } else {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changing_page_never_triggers() {
        let mut w = LivenessWatch::new();
        for i in 0..40u64 {
            w.note_action();
            let sig = format!("比赛 {i} 分钟 比分 1:0");
            assert_eq!(
                w.observe(Some(&sig), i * 5_000),
                LivenessVerdict::Watching
            );
        }
    }

    #[test]
    fn an_inactive_page_triggers_after_the_stuck_window() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛 赛季"), 0);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS - 1),
            LivenessVerdict::Watching,
            "不到 45 秒不能探"
        );
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS),
            LivenessVerdict::Probe
        );
    }

    #[test]
    fn a_single_action_is_not_enough() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛 赛季"), 0);
        w.note_action();
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS * 2),
            LivenessVerdict::Watching,
            "只按过一次说明不了「一直在操作」"
        );
    }

    #[test]
    fn a_non_participating_page_resets_everything() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛 赛季"), 0);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        // 加载页：不参与判定
        assert_eq!(w.observe(None, STUCK_MS), LivenessVerdict::Idle);
        assert_eq!(w.actions(), 0, "换到不参与判定的页面必须清零");
        // 回到同一张可读页：计时重新开始，不能立刻探
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS + 1),
            LivenessVerdict::Watching
        );
    }

    #[test]
    fn probing_happens_once_per_signature() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛 赛季"), 0);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS),
            LivenessVerdict::Probe
        );
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS + 10_000),
            LivenessVerdict::Watching,
            "第一轮已经探过，等页面变化再探"
        );
    }

    #[test]
    fn a_page_change_rearms_the_probe() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛"), 0);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛"), STUCK_MS),
            LivenessVerdict::Probe
        );
        // 页面变了（探测判活之后上层会 reset；这里也验证指纹换了能重新计）
        assert_eq!(
            w.observe(Some("我的联赛 比赛记录"), STUCK_MS + 1_000),
            LivenessVerdict::Watching
        );
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(
            w.observe(Some("我的联赛 比赛记录"), STUCK_MS + 1_000 + STUCK_MS),
            LivenessVerdict::Probe
        );
    }

    #[test]
    fn two_strike_cooldown_waits_three_minutes_before_declaring_dead() {
        let mut w = LivenessWatch::new();
        w.observe(Some("我的联赛 开始比赛 赛季"), 0);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(w.observe(Some("我的联赛 开始比赛 赛季"), STUCK_MS), LivenessVerdict::Probe);
        assert!(!w.note_probe_dead(STUCK_MS), "首轮无响应只进 3 分钟冷却，不能直接判死");

        // 冷却期内不应再次触发探测
        let mid = STUCK_MS + RETRY_COOLDOWN_MS - 1_000;
        assert_eq!(w.observe(Some("我的联赛 开始比赛 赛季"), mid), LivenessVerdict::Watching);

        // 冷却结束后重新观察满 45 秒 + 3 次按键，触发第二轮探测并最终判死
        let t_rearm = STUCK_MS + RETRY_COOLDOWN_MS;
        assert_eq!(w.observe(Some("我的联赛 开始比赛 赛季"), t_rearm), LivenessVerdict::Watching);
        for _ in 0..MIN_ACTIONS_DURING_STUCK {
            w.note_action();
        }
        assert_eq!(
            w.observe(Some("我的联赛 开始比赛 赛季"), t_rearm + STUCK_MS),
            LivenessVerdict::Probe
        );
        assert!(w.note_probe_dead(t_rearm + STUCK_MS), "第二轮仍无响应必须判死");
    }
}
