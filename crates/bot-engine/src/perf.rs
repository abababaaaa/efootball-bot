//! 观察循环分段耗时统计。
//!
//! 对应正式版 `src/EfootballBot/Core/Bot/PerfTrace.cs`（P1-14）。
//!
//! # 为什么要有它
//!
//! 这一版的性能优化（哈希只算一次、模型复用、检测降采样）如果没有量化口径，
//! 改完只能靠「感觉快了」。这里用 EWMA（α=0.2）做滚动平均，每 60 秒打一条
//! 日志并同步到侧栏，让「谁慢」一眼可见 —— 旧实现日志里只有「OCR N 词」，
//! 看不出单项耗时。
//!
//! # 口径（与正式版逐项对齐）
//!
//! - 取帧 = 抓一帧并做感知分类的等待
//! - 指纹 = 静帧去重的全帧哈希
//! - OCR = 真正跑推理的时间（命中缓存记 0）
//! - YOLO = 目标检测（未启用模型时恒 0）
//! - 动作 = 场景在一轮里花在 Pad（手柄提交）上的累计时间
//! - 整轮 = 从开始观察到场景返回下一轮延时
//! - 其余 = 整轮 − 以上各项（场景自身判定 + 场景内的固定等待）
//!
//! 前三项只有具体 IO 知道（引擎看不到抓帧内部），所以由 `EngineIo::last_timing`
//! 报上来；后三项引擎自己测。

/// 一次观察的细项耗时（毫秒）。由具体 IO 在 `observe()` 里填。
///
/// 默认 IO（测试 / 演练）不实现，引擎就只统计「整轮」和「动作」两段。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IoTiming {
    /// 取帧（含捕获陈旧时的重建等待）。
    pub frame_ms: f64,
    /// 静帧去重的全帧哈希。
    pub hash_ms: f64,
    /// 真正跑推理的时间（命中缓存记 0）。
    pub ocr_ms: f64,
    /// 目标检测（未启用模型时恒 0）。
    pub yolo_ms: f64,
}

/// EWMA 系数：取 0.2 相当于「最近 5 轮」的权重。
const ALPHA: f64 = 0.2;

/// 观察循环分段耗时统计。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PerfTrace {
    pub frame_ms: f64,
    pub hash_ms: f64,
    pub ocr_ms: f64,
    pub yolo_ms: f64,
    pub action_ms: f64,
    pub round_ms: f64,
    pub idle_ms: f64,
    /// 累计采样轮数（0 = 尚无数据）。
    pub rounds: u64,
    /// 会话初期真实 OCR 累计耗时与次数（用于长挂性能趋势基线）。
    early_ocr_sum: f64,
    early_ocr_count: u64,
}

impl PerfTrace {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一轮。`timing` 为 `None` 时前三项按 0 计（测试 IO 不报细项）。
    pub fn record(&mut self, timing: Option<IoTiming>, action_ms: f64, round_ms: f64) {
        let t = timing.unwrap_or_default();
        // 各项由不同计时器取整，理论上可能轻微超出，钳到 0。
        let idle = (round_ms - t.frame_ms - t.hash_ms - t.ocr_ms - t.yolo_ms - action_ms).max(0.0);
        if self.rounds == 0 {
            // 首轮直接取值：EWMA 从 0 起步会让前几条日志数字小一半，
            // 用户看到「轮 40ms」会以为变快了，其实是平均还没收敛。
            self.frame_ms = t.frame_ms;
            self.hash_ms = t.hash_ms;
            self.ocr_ms = t.ocr_ms;
            self.yolo_ms = t.yolo_ms;
            self.action_ms = action_ms;
            self.round_ms = round_ms;
            self.idle_ms = idle;
        } else {
            self.frame_ms = mix(self.frame_ms, t.frame_ms);
            self.hash_ms = mix(self.hash_ms, t.hash_ms);
            self.ocr_ms = mix(self.ocr_ms, t.ocr_ms);
            self.yolo_ms = mix(self.yolo_ms, t.yolo_ms);
            self.action_ms = mix(self.action_ms, action_ms);
            self.round_ms = mix(self.round_ms, round_ms);
            self.idle_ms = mix(self.idle_ms, idle);
        }
        if t.ocr_ms > 0.0 && self.early_ocr_count < 30 {
            self.early_ocr_sum += t.ocr_ms;
            self.early_ocr_count += 1;
        }
        self.rounds = self.rounds.saturating_add(1);
    }

    /// 清空（每次开始挂机重置，避免上一场的数据混进来）。
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 长时间运行 OCR 趋势摘要（初期基线 vs 当前滚动均值）；样本不足返回 `None`。
    pub fn trend_summary(&self) -> Option<String> {
        if self.rounds < 60 || self.early_ocr_count < 5 || self.ocr_ms <= 0.0 {
            return None;
        }
        let early = self.early_ocr_sum / self.early_ocr_count as f64;
        Some(format!("OCR趋势 初期{:.0}ms→近期{:.0}ms", early, self.ocr_ms))
    }

    /// 一行可读摘要（日志与侧栏共用）。
    pub fn describe(&self) -> String {
        if self.rounds == 0 {
            return "尚无数据".to_string();
        }
        let mut s = format!(
            "轮 {:.0}ms｜取帧 {:.0} / 指纹 {:.0} / OCR {:.0} / YOLO {:.0} / 动作 {:.0} / 其余 {:.0}",
            self.round_ms,
            self.frame_ms,
            self.hash_ms,
            self.ocr_ms,
            self.yolo_ms,
            self.action_ms,
            self.idle_ms
        );
        if let Some(trend) = self.trend_summary() {
            s.push_str("｜");
            s.push_str(&trend);
        }
        s
    }
}

fn mix(avg: f64, sample: f64) -> f64 {
    avg + ALPHA * (sample - avg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_trace_says_so() {
        let p = PerfTrace::new();
        assert_eq!(p.describe(), "尚无数据");
        assert_eq!(p.rounds, 0);
    }

    #[test]
    fn the_first_round_is_taken_at_face_value() {
        let mut p = PerfTrace::new();
        p.record(
            Some(IoTiming {
                frame_ms: 30.0,
                hash_ms: 2.0,
                ocr_ms: 60.0,
                yolo_ms: 0.0,
            }),
            5.0,
            100.0,
        );
        assert_eq!(p.round_ms, 100.0, "首轮不缩水");
        assert_eq!(p.ocr_ms, 60.0);
        assert_eq!(p.idle_ms, 3.0, "100 - 30 - 2 - 60 - 0 - 5");
        assert_eq!(p.rounds, 1);
    }

    #[test]
    fn later_rounds_blend_with_the_running_average() {
        let mut p = PerfTrace::new();
        p.record(None, 0.0, 100.0);
        p.record(None, 0.0, 200.0);
        // EWMA(α=0.2)：100 + 0.2*(200-100) = 120。
        assert_eq!(p.round_ms, 120.0);
    }

    #[test]
    fn an_idle_budget_never_goes_negative() {
        let mut p = PerfTrace::new();
        // 细项加起来比整轮还大（两个计时器各取整后的正常现象）。
        p.record(
            Some(IoTiming {
                frame_ms: 80.0,
                hash_ms: 30.0,
                ocr_ms: 0.0,
                yolo_ms: 0.0,
            }),
            10.0,
            100.0,
        );
        assert_eq!(p.idle_ms, 0.0, "钳到 0，不能出现负的「其余」");
    }

    #[test]
    fn describe_lists_every_segment() {
        let mut p = PerfTrace::new();
        p.record(
            Some(IoTiming {
                frame_ms: 12.0,
                hash_ms: 1.0,
                ocr_ms: 34.0,
                yolo_ms: 5.0,
            }),
            7.0,
            60.0,
        );
        let s = p.describe();
        assert!(s.starts_with("轮 60ms｜"), "实际：{s}");
        for part in ["取帧 12", "指纹 1", "OCR 34", "YOLO 5", "动作 7"] {
            assert!(s.contains(part), "缺 {part}：{s}");
        }
    }

    #[test]
    fn reset_clears_every_segment() {
        let mut p = PerfTrace::new();
        p.record(None, 5.0, 50.0);
        p.reset();
        assert_eq!(p.rounds, 0);
        assert_eq!(p.round_ms, 0.0);
        assert_eq!(p.describe(), "尚无数据");
    }
}
