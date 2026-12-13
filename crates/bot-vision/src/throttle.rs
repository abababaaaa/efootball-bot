//! OCR 节流与静帧退避。对应正式版 `ObservationService` 的三层节流。
//!
//! 规则（MODULES.md §4.1）：
//! - 菜单/决策页基准间隔 `ocrIntervalMs`（默认 900ms）；
//! - 比赛态 ≥2500ms；
//! - 上轮零词零框再 ×3 封顶 5s；
//! - 静帧命中时有效间隔 ×1/2/4/8（封顶 8 倍），画面一变立刻清零；
//! - `force`（按键后要读新画面）间隔归零并复位退避。
//!
//! 这些是**唯一**允许算 OCR 节奏的地方；模块里不许自己传特殊间隔。

/// 一次「该不该读」的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleDecision {
    /// 本轮是否真的要跑 OCR。
    pub should_read: bool,
    /// 本轮使用的有效间隔（诊断用）。
    pub effective_interval_ms: u64,
}

/// 尚未读过任何帧时的指纹哨兵（与真实指纹不会相等，因为真实指纹是画面哈希）。
const FINGERPRINT_UNKNOWN: u64 = u64::MAX;

#[derive(Debug, Clone)]
pub struct OcrThrottle {
    base_interval_ms: u64,
    in_match_interval_ms: u64,
    /// 静帧退避倍数：1 / 2 / 4 / 8。
    backoff: u32,
    /// 上次真正读帧的时刻。
    last_read_ms: u64,
    /// 上次读到的画面指纹（用于判断静帧）。
    last_fingerprint: u64,
    /// 连续零词零框的轮数（触发 ×3 封顶 5s）。
    empty_rounds: u32,
    /// 是否已经读过至少一帧（决定首帧无条件读）。
    ever_read: bool,
}

impl Default for OcrThrottle {
    fn default() -> Self {
        Self::new(900, 2500)
    }
}

impl OcrThrottle {
    pub fn new(base_interval_ms: u64, in_match_interval_ms: u64) -> Self {
        Self {
            base_interval_ms,
            in_match_interval_ms,
            backoff: 1,
            last_read_ms: 0,
            last_fingerprint: FINGERPRINT_UNKNOWN,
            empty_rounds: 0,
            ever_read: false,
        }
    }

    /// 当前退避倍数（诊断/单测用）。
    pub fn backoff(&self) -> u32 {
        self.backoff
    }

    /// 计算本轮要不要读。
    ///
    /// - `now_ms`：当前时刻
    /// - `in_match`：是否在比赛内（决定基准间隔）
    /// - `fingerprint`：画面指纹（同一帧重复出现 = 静帧）
    /// - `force`：按键后强制读新帧
    pub fn decide(
        &mut self,
        now_ms: u64,
        in_match: bool,
        fingerprint: u64,
        force: bool,
    ) -> ThrottleDecision {
        // 首帧（从未读过）无条件读：否则启动后要空等到第一个基准间隔才出画面，
        // 而比赛态基准是 2500ms，用户会看到「点了开始却两秒半没反应」。
        let never_read = !self.ever_read;

        // 静帧判定：指纹没变就退避加倍（封顶 8），变了立刻清零
        let still = fingerprint == self.last_fingerprint;
        if still && self.ever_read {
            self.backoff = (self.backoff * 2).min(8);
        } else {
            self.backoff = 1;
        }
        self.last_fingerprint = fingerprint;

        if force || never_read {
            // 强制读 / 首帧：间隔归零 + 复位退避，保证立刻拿到画面
            self.backoff = 1;
            self.last_read_ms = now_ms;
            self.ever_read = true;
            return ThrottleDecision {
                should_read: true,
                effective_interval_ms: 0,
            };
        }

        let base = if in_match {
            self.in_match_interval_ms
        } else {
            self.base_interval_ms
        };

        // 连续零结果：×3，封顶 5 秒
        let with_empty = if self.empty_rounds >= 1 {
            (base * 3).min(5000)
        } else {
            base
        };

        let effective = with_empty.saturating_mul(self.backoff as u64);

        if now_ms.saturating_sub(self.last_read_ms) < effective {
            return ThrottleDecision {
                should_read: false,
                effective_interval_ms: effective,
            };
        }

        self.last_read_ms = now_ms;
        ThrottleDecision {
            should_read: true,
            effective_interval_ms: effective,
        }
    }

    /// 本轮读到了词/框就把 empty_rounds 清零，否则 +1。
    ///
    /// 读到内容说明「画面里有可读的东西」，静帧退避也应该复位——
    /// 否则一张内容稳定的菜单页会被退避到 8 倍间隔，按键后也要等很久才刷新。
    ///
    /// 同时把 `last_fingerprint` 清成哨兵值：下次 `decide` 时不会因为
    /// 「指纹与上次相同」而立刻重新翻倍——读到内容本身就证明画面不是静帧。
    pub fn note_result(&mut self, had_text_or_box: bool) {
        if had_text_or_box {
            self.empty_rounds = 0;
            self.backoff = 1;
            self.last_fingerprint = FINGERPRINT_UNKNOWN;
        } else {
            self.empty_rounds = self.empty_rounds.saturating_add(1);
        }
    }

    /// 使用感知哈希（dHash）汉明距离判静帧：允许背景微弱流光（`dist <= max_still_dist`）
    /// 仍视为静帧并触发指数退避，同时页面/按钮一变化立即归零复位。
    pub fn decide_dhash(
        &mut self,
        now_ms: u64,
        in_match: bool,
        dhash: u64,
        max_still_dist: u32,
        force: bool,
    ) -> ThrottleDecision {
        let never_read = !self.ever_read;
        let still = self.ever_read
            && self.last_fingerprint != FINGERPRINT_UNKNOWN
            && (dhash ^ self.last_fingerprint).count_ones() <= max_still_dist;

        if still {
            self.backoff = (self.backoff * 2).min(8);
        } else {
            self.backoff = 1;
            self.last_fingerprint = dhash;
        }

        if force || never_read {
            self.backoff = 1;
            self.last_read_ms = now_ms;
            self.last_fingerprint = dhash;
            self.ever_read = true;
            return ThrottleDecision {
                should_read: true,
                effective_interval_ms: 0,
            };
        }

        let base = if in_match {
            self.in_match_interval_ms
        } else {
            self.base_interval_ms
        };
        let with_empty = if self.empty_rounds >= 1 {
            (base * 3).min(5000)
        } else {
            base
        };
        let effective = with_empty.saturating_mul(self.backoff as u64);

        if now_ms.saturating_sub(self.last_read_ms) < effective {
            return ThrottleDecision {
                should_read: false,
                effective_interval_ms: effective,
            };
        }

        self.last_read_ms = now_ms;
        ThrottleDecision {
            should_read: true,
            effective_interval_ms: effective,
        }
    }

    /// 仅更新 `empty_rounds`，保留 `last_fingerprint` 与静帧退避状态：
    /// 静态菜单读出文字后不应立即清空指纹，否则静帧退避永远不会生效。
    pub fn note_result_keep_still(&mut self, had_text_or_box: bool) {
        if had_text_or_box {
            self.empty_rounds = 0;
        } else {
            self.empty_rounds = self.empty_rounds.saturating_add(1);
        }
    }

    /// 复位（切模块 / 手动重置时用）。
    pub fn reset(&mut self) {
        self.backoff = 1;
        self.last_read_ms = 0;
        self.last_fingerprint = FINGERPRINT_UNKNOWN;
        self.empty_rounds = 0;
        self.ever_read = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_when_interval_elapsed() {
        let mut t = OcrThrottle::new(900, 2500);
        // 首帧：last_read_ms=0，now=1000 > 900 → 读
        let d = t.decide(1000, false, 1, false);
        assert!(d.should_read);
    }

    #[test]
    fn skips_when_too_soon() {
        let mut t = OcrThrottle::new(900, 2500);
        assert!(t.decide(1000, false, 1, false).should_read);
        // 只过 100ms，不该读
        assert!(!t.decide(1100, false, 2, false).should_read);
    }

    #[test]
    fn match_interval_is_wider() {
        let mut t = OcrThrottle::new(900, 2500);
        let first = t.decide(1000, true, 1, false);
        assert!(first.should_read, "首帧必须读");

        // 比赛态：距上次读只过 1500ms，仍小于 2500 基准 → 不该读
        let d = t.decide(2500, true, 1, false); // 同一帧，退避会加倍但更不该读
        assert!(!d.should_read, "比赛态必须用 2500ms 基准，实际 {d:?}");
        assert!(d.effective_interval_ms >= 2500, "实际 {}", d.effective_interval_ms);
    }

    #[test]
    fn still_frame_backs_off_then_caps() {
        let mut t = OcrThrottle::new(100, 2500);
        let mut now = 1000;
        // 连续同一帧：首帧相对初值算「变化」→1，之后 2→4→8→8
        let mut seen = Vec::new();
        for _ in 0..6 {
            t.decide(now, false, 42, false);
            seen.push(t.backoff());
            now += 100_000; // 时间大步推，保证每次都读
        }
        assert_eq!(&seen[..], &[1, 2, 4, 8, 8, 8], "退避必须封顶 8");
    }

    #[test]
    fn frame_change_resets_backoff() {
        let mut t = OcrThrottle::new(100, 2500);
        t.decide(1000, false, 42, false);
        t.decide(2000, false, 42, false);
        assert!(t.backoff() >= 2);
        t.decide(3000, false, 99, false); // 画面变了
        assert_eq!(t.backoff(), 1, "画面一变退避必须清零");
    }

    #[test]
    fn force_reads_immediately_and_resets() {
        let mut t = OcrThrottle::new(900, 2500);
        t.decide(1000, false, 1, false);
        t.decide(1100, false, 1, false);
        assert!(t.backoff() >= 2);

        let d = t.decide(1150, false, 1, true);
        assert!(d.should_read, "force 必须立刻读");
        assert_eq!(d.effective_interval_ms, 0);
        assert_eq!(t.backoff(), 1, "force 必须复位退避");
    }

    #[test]
    fn empty_rounds_triples_interval_capped_at_5s() {
        let mut t = OcrThrottle::new(2000, 2500);
        t.decide(1000, false, 1, false);
        t.note_result(false); // 零结果
        let d = t.decide(9_000_000, false, 2, false);
        assert_eq!(d.effective_interval_ms, 5000, "零结果 ×3 但封顶 5s");
    }

    #[test]
    fn note_result_clears_empty_rounds() {
        let mut t = OcrThrottle::new(900, 2500);
        // 先消费掉首帧（首帧无条件读，会掩盖间隔判定）
        t.decide(1000, false, 1, false);

        t.note_result(false);
        t.note_result(false);
        t.note_result(true);

        let d = t.decide(9_000_000, false, 1, false);
        assert_eq!(d.effective_interval_ms, 900, "有结果就该回到基准间隔");
    }

    #[test]
    fn reset_clears_everything() {
        let mut t = OcrThrottle::new(900, 2500);
        t.decide(1000, false, 1, false);
        t.decide(2000, false, 1, false);
        t.reset();
        assert_eq!(t.backoff(), 1);
    }
}
