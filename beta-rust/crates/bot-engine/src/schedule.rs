//! 作息调度器（对应 C# `Core/Bot/SessionScheduler.cs`）。
//!
//! ## 为什么要它
//!
//! 服务端行为检测最强的信号是「7×24 在线 + 恒定节奏」：每天都在同一秒上线、
//! 每天挂满同样的小时数、从不停顿。这个调度器就是消除这些信号：
//!
//! - 每天只在**活跃时段**内运行（支持跨午夜窗口，如 22:00–02:00）；
//! - 启停时间每日随机漂移 ±`DriftMinutes`（真人不会每天同一秒上线）；
//! - 每日累计挂机时长到达上限后休息到次日（`DailyCapHours`，0 = 不限）；
//! - 运行中偶尔「短暂离开」2~5 分钟（每 30~70 分钟一次），模拟被现实打断；
//! - 按 `RestDayChancePercent` 概率整日休息（用「日期 + 启动盐」做确定性哈希，
//!   当天内多次判定结果一致，跨天重新抽 —— 不会挂到一半突然变休息日）。
//!
//! ## 为什么不直接用 `now_ms`
//!
//! 判定需要**本地日历时间**（几点、几号），而引擎的 `now_ms` 是相对会话开始的
//! 单调计数。时间由 `EngineIo::local_now()` 提供（`RealIo` 用 Win32 `GetLocalTime`，
//! 测试用脚本化的假时间）。

/// 从 `ScheduleConfig` 摘出来的、判定真正需要的字段。
///
/// 为什么不直接依赖 `bot_core::config::ScheduleConfig`：那边的字段名是 C# 的
/// PascalCase（要与正式版 JSON 互读），引擎内部用 snake_case 更顺手；
/// 转换只在 `EngineConfig` 装配处做一次。
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleOptions {
    pub enabled: bool,
    /// 活跃时段开始（当日分钟数，0..1440）。
    pub start_minute: u32,
    /// 活跃时段结束（当日分钟数）。`start > end` 视为跨午夜窗口。
    pub end_minute: u32,
    /// 每日累计挂机时长上限（秒，0 = 不限制）。
    pub daily_cap_secs: u64,
    /// 启停时间每日随机漂移幅度（分钟）。
    pub drift_minutes: i32,
    /// 随机整日休息概率（0~100）。
    pub rest_day_chance: i32,
}

impl Default for ScheduleOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            start_minute: 9 * 60,
            end_minute: 23 * 60 + 30,
            daily_cap_secs: 6 * 3600,
            drift_minutes: 20,
            rest_day_chance: 0,
        }
    }
}

impl ScheduleOptions {
    /// 解析 `"HH:mm"`；非法输入退回 `fallback`（与正式版 `ParseTime` 同口径）。
    pub fn parse_hhmm(text: &str, fallback: u32) -> u32 {
        let t = text.trim();
        let Some((h, m)) = t.split_once(':') else {
            return fallback;
        };
        let (Ok(h), Ok(m)) = (h.parse::<u32>(), m.parse::<u32>()) else {
            return fallback;
        };
        if h >= 24 || m >= 60 {
            return fallback;
        }
        h * 60 + m
    }
}

/// 一次判定的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleVerdict {
    /// 该继续挂机。
    Run,
    /// 不该运行，附带给用户看的说明。
    Rest(String),
}

/// 调度器状态。
#[derive(Debug)]
pub struct SessionScheduler {
    opts: ScheduleOptions,
    /// 今日的日期序号（`None` = 还没跑过一天）。
    day: Option<i64>,
    /// 今日活跃窗口的漂移量（分钟，可负）。
    drift: i32,
    /// 今日累计运行时长（秒）。
    acc_secs: u64,
    /// 上一拍的日期 + 分钟（用来累计 `acc_secs`）。
    last_minute: Option<(i64, u32)>,
    /// 今日是否整日休息。
    rest_day: bool,
    /// 启动盐：同一天内固定，跨天重新抽。
    salt: u64,
    /// 下一次「短暂离开」的日期 + 分钟。
    next_break: Option<(i64, u32)>,
    /// 「短暂离开」要持续到哪一刻（日期 + 分钟；`None` = 不在离开中）。
    break_until: Option<(i64, u32)>,
    /// 上一次判定的结果（用于只在状态变化时打日志）。
    running: bool,
    /// 本次判定是否刚从运行转入休息（引擎据此复位手柄残留按键）。
    pub pause_just_began: bool,
}

impl SessionScheduler {
    pub fn new(opts: ScheduleOptions, salt: u64) -> Self {
        Self {
            opts,
            day: None,
            drift: 0,
            acc_secs: 0,
            last_minute: None,
            rest_day: false,
            salt,
            next_break: None,
            break_until: None,
            running: true,
            pause_just_began: false,
        }
    }

    /// 当日累计运行时长（秒）。
    pub fn accumulated_secs(&self) -> u64 {
        self.acc_secs
    }

    /// 今天是不是随机整日休息（测试与日志用）。
    pub fn is_rest_day(&self) -> bool {
        self.rest_day
    }

    /// 评估当前时刻该不该挂机。
    ///
    /// `day` 是本地日期序号（`SystemTime` 的 `as_secs / 86400` 之类都行，只要每天 +1），
    /// `minute` 是本地当日的分钟数（0..1440）。
    pub fn should_run(&mut self, day: i64, minute: u32) -> ScheduleVerdict {
        if !self.opts.enabled {
            self.pause_just_began = false;
            return ScheduleVerdict::Run;
        }
        self.roll_day_if_needed(day);

        if self.running {
            if let Some((ld, lm)) = self.last_minute {
                let prev = ld * 1440 + lm as i64;
                let cur = day * 1440 + minute as i64;
                if cur > prev {
                    self.acc_secs = self.acc_secs.saturating_add(((cur - prev) as u64) * 60);
                }
            }
        }
        self.last_minute = Some((day, minute));

        let mut should = !self.rest_day
            && self.in_window(minute)
            && !self.cap_reached()
            && !self.in_break(day, minute);

        // 运行中偶尔短暂离开（真实感停顿，不打断流程状态）。
        if should && self.break_due(day, minute) {
            let break_min = 2 + (self.pseudo(day, 7) % 4) as u32; // 2..=5
            self.break_until = Some(shift(day, minute, break_min));
            let gap = 30 + (self.pseudo(day, 11) % 41) as u32; // 30..=70
            self.next_break = Some(shift(day, minute, gap));
            self.log_break(break_min);
            should = false;
        }

        if should != self.running {
            self.pause_just_began = !should;
            self.running = should;
            if should {
                self.next_break = Some(shift(day, minute, 30 + (self.pseudo(day, 13) % 41) as u32));
                self.break_until = None;
            }
        } else {
            self.pause_just_began = false;
        }

        // 与正式版的一处**刻意差异**：正式版 `_nextBreakAt` 初值是 `MaxValue`，只有
        // 第一次「休息 → 运行」的转换才排程。于是引擎一开始就跑在活跃时段里时，
        // 第一次短暂离开永远不发生 —— 功能在首次上线的那一整段里等于没有。
        // 这里补一刀：只要该跑而还没排过，就排上。
        if should && self.next_break.is_none() {
            self.next_break = Some(shift(day, minute, 30 + (self.pseudo(day, 17) % 41) as u32));
        }

        if should {
            ScheduleVerdict::Run
        } else {
            ScheduleVerdict::Rest(self.describe(day, minute))
        }
    }

    /// 给用户看的当前状态说明（与正式版 `Note` 同口径）。
    pub fn note(&self) -> String {
        let (s, e) = self.window();
        if self.running {
            format!(
                "运行中（今日已挂机 {:.1}/{:.1}h）",
                self.acc_secs as f64 / 3600.0,
                self.opts.daily_cap_secs as f64 / 3600.0
            )
        } else {
            format!(
                "作息休息中（今日 {}–{}，已挂机 {:.1}h）",
                hhmm(s),
                hhmm(e),
                self.acc_secs as f64 / 3600.0
            )
        }
    }

    fn describe(&self, day: i64, minute: u32) -> String {
        let (s, e) = self.window();
        if self.cap_reached() {
            format!(
                "今日挂机已达上限 {:.1} 小时，休息至明天 {} 自动恢复",
                self.opts.daily_cap_secs as f64 / 3600.0,
                hhmm(s)
            )
        } else if self.rest_day {
            format!("今日随机整日休息，明天 {} 自动恢复", hhmm(s))
        } else if self.in_break(day, minute) {
            let until = self.break_until.map(|(_, m)| hhmm(m)).unwrap_or_else(|| "--:--".into());
            format!("短暂离开至 {until}")
        } else {
            format!(
                "超出活跃时段（今日 {}–{}），明天 {} 自动恢复",
                hhmm(s),
                hhmm(e),
                hhmm(s)
            )
        }
    }

    fn log_break(&mut self, break_min: u32) {
        // 日志由引擎在收到 `Rest` 时统一打；这里只推进排程。
        let _ = break_min;
    }

    fn roll_day_if_needed(&mut self, day: i64) {
        if self.day == Some(day) {
            return;
        }
        self.day = Some(day);
        self.acc_secs = 0;
        self.break_until = None;
        self.last_minute = None;
        let drift_cap = self.opts.drift_minutes.clamp(0, 120);
        if drift_cap > 0 {
            // -cap..=cap 的伪随机漂移（同一天内固定）
            let r = (self.pseudo(day, 3) % (drift_cap as u64 * 2 + 1)) as i32 - drift_cap;
            self.drift = r;
        } else {
            self.drift = 0;
        }
        let chance = self.opts.rest_day_chance.clamp(0, 100) as u64;
        self.rest_day = if chance == 0 {
            false
        } else {
            // 「日期 + 启动盐」做确定性哈希：当天内结果稳定，跨天重新抽。
            let mut h = (day.max(0) as u64).wrapping_mul(2_654_435_761) ^ self.salt;
            h ^= h >> 13;
            h = h.wrapping_mul(0x5bd1_e995);
            h ^= h >> 15;
            h % 100 < chance
        };
        self.next_break = None;
    }

    fn cap_reached(&self) -> bool {
        self.opts.daily_cap_secs > 0 && self.acc_secs >= self.opts.daily_cap_secs
    }

    /// 漂移后的活跃窗口（当日分钟数，各自 0..1440）。
    fn window(&self) -> (u32, u32) {
        let s = wrap_minute(self.opts.start_minute as i32 + self.drift);
        let e = wrap_minute(self.opts.end_minute as i32 + self.drift);
        (s, e)
    }

    fn in_window(&self, minute: u32) -> bool {
        let (s, e) = self.window();
        if s <= e {
            (s..e).contains(&minute)
        } else {
            minute >= s || minute < e
        }
    }

    fn in_break(&self, day: i64, minute: u32) -> bool {
        let Some((bd, bm)) = self.break_until else {
            return false;
        };
        (day, minute) < (bd, bm)
    }

    fn break_due(&self, day: i64, minute: u32) -> bool {
        match self.next_break {
            Some((d, m)) => (day, minute) >= (d, m),
            None => false,
        }
    }

    /// 确定性伪随机（SplitMix64 风格，不引 rand 依赖）。
    fn pseudo(&self, day: i64, salt: u64) -> u64 {
        let mut x = (day.max(0) as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(self.salt ^ salt.wrapping_mul(0xD1B5_4A32_D192_ED03));
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }
}

/// 把分钟数折回 0..1440。
fn wrap_minute(m: i32) -> u32 {
    let d = 24 * 60;
    (((m % d) + d) % d) as u32
}

/// 日期 + 分钟向前推 `add` 分钟。
fn shift(day: i64, minute: u32, add: u32) -> (i64, u32) {
    let total = minute + add;
    (day + (total / 1440) as i64, total % 1440)
}

fn hhmm(minute: u32) -> String {
    let m = wrap_minute(minute as i32);
    format!("{:02}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> ScheduleOptions {
        ScheduleOptions {
            enabled: true,
            start_minute: 9 * 60,
            end_minute: 23 * 60 + 30,
            daily_cap_secs: 0,
            drift_minutes: 0,
            rest_day_chance: 0,
        }
    }

    #[test]
    fn disabled_schedule_always_runs() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                enabled: false,
                ..opts()
            },
            1,
        );
        assert_eq!(s.should_run(100, 3 * 60), ScheduleVerdict::Run);
    }

    #[test]
    fn inside_the_window_runs_and_outside_rests() {
        let mut s = SessionScheduler::new(opts(), 1);
        assert_eq!(s.should_run(100, 12 * 60), ScheduleVerdict::Run);
        match s.should_run(100, 8 * 60) {
            ScheduleVerdict::Rest(msg) => assert!(msg.contains("超出活跃时段"), "{msg}"),
            other => panic!("期望休息，得到 {other:?}"),
        }
    }

    #[test]
    fn a_cross_midnight_window_wraps_around() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                start_minute: 22 * 60,
                end_minute: 2 * 60,
                ..opts()
            },
            1,
        );
        assert_eq!(s.should_run(100, 23 * 60), ScheduleVerdict::Run);
        assert_eq!(s.should_run(100, 1 * 60), ScheduleVerdict::Run);
        assert!(matches!(
            s.should_run(100, 12 * 60),
            ScheduleVerdict::Rest(_)
        ));
    }

    #[test]
    fn the_daily_cap_stops_the_session() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                daily_cap_secs: 3600,
                ..opts()
            },
            1,
        );
        // 09:00 起每 10 分钟一拍，跑满 1 小时
        assert_eq!(s.should_run(100, 9 * 60), ScheduleVerdict::Run);
        for i in 1..=6u32 {
            s.should_run(100, 9 * 60 + i * 10);
        }
        assert!(s.accumulated_secs() >= 3600, "{}", s.accumulated_secs());
        match s.should_run(100, 10 * 60 + 5) {
            ScheduleVerdict::Rest(msg) => assert!(msg.contains("已达上限"), "{msg}"),
            other => panic!("期望达上限休息，得到 {other:?}"),
        }
    }

    #[test]
    fn a_new_day_resets_the_accumulator_and_the_break_schedule() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                daily_cap_secs: 3600,
                ..opts()
            },
            1,
        );
        for i in 0..=6u32 {
            s.should_run(100, 9 * 60 + i * 10);
        }
        assert!(s.accumulated_secs() > 0);
        assert_eq!(s.should_run(101, 9 * 60), ScheduleVerdict::Run);
        assert_eq!(s.accumulated_secs(), 0, "跨天必须清零");
    }

    #[test]
    fn a_rest_day_never_runs_on_the_same_day() {
        // 100% 休息概率：一定整日休息，且同一天多次判定结果稳定。
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                rest_day_chance: 100,
                ..opts()
            },
            42,
        );
        for _ in 0..5 {
            match s.should_run(100, 12 * 60) {
                ScheduleVerdict::Rest(msg) => assert!(msg.contains("整日休息"), "{msg}"),
                other => panic!("100% 概率必须休息，得到 {other:?}"),
            }
        }
        assert!(s.is_rest_day());
    }

    #[test]
    fn zero_rest_chance_never_rests() {
        let mut s = SessionScheduler::new(opts(), 42);
        for day in 100..140 {
            assert_eq!(s.should_run(day, 12 * 60), ScheduleVerdict::Run);
            assert!(!s.is_rest_day());
        }
    }

    #[test]
    fn a_short_break_kicks_in_and_ends() {
        let mut s = SessionScheduler::new(opts(), 7);
        // 先进入运行态，排程会在 30~70 分钟后排一次离开。
        assert_eq!(s.should_run(100, 10 * 60), ScheduleVerdict::Run);
        // 一直跑到离开窗口：最多 71 分钟内必然命中
        let mut hit = false;
        for i in 1..=80u32 {
            if let ScheduleVerdict::Rest(msg) = s.should_run(100, 10 * 60 + i) {
                assert!(msg.contains("短暂离开"), "{msg}");
                assert!(s.pause_just_began, "进入休息时 pause_just_began 必须为真");
                hit = true;
                break;
            }
        }
        assert!(hit, "80 分钟内必须出现一次短暂离开");
        // 离开结束后自动恢复（最多 5 分钟）
        let mut back = false;
        for i in 81..=95u32 {
            if s.should_run(100, 10 * 60 + i) == ScheduleVerdict::Run {
                back = true;
                break;
            }
        }
        assert!(back, "短暂离开结束后必须自动恢复");
    }

    #[test]
    fn drift_shifts_the_window_boundaries() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                start_minute: 9 * 60,
                end_minute: 20 * 60,
                drift_minutes: 120,
                ..opts()
            },
            12345,
        );
        s.should_run(100, 12 * 60);
        let (start, _) = s.window();
        assert!(
            (7 * 60..=11 * 60).contains(&start),
            "漂移必须落在 ±120 分钟内：{start}"
        );
    }

    #[test]
    fn parse_hhmm_falls_back_on_garbage() {
        assert_eq!(ScheduleOptions::parse_hhmm("09:30", 0), 570);
        assert_eq!(ScheduleOptions::parse_hhmm("22:00", 0), 1320);
        assert_eq!(ScheduleOptions::parse_hhmm("25:00", 60), 60);
        assert_eq!(ScheduleOptions::parse_hhmm("9点半", 60), 60);
        assert_eq!(ScheduleOptions::parse_hhmm("", 60), 60);
    }

    #[test]
    fn note_reflects_the_daily_accumulator() {
        let mut s = SessionScheduler::new(
            ScheduleOptions {
                daily_cap_secs: 6 * 3600,
                ..opts()
            },
            1,
        );
        s.should_run(100, 9 * 60);
        // 间隔必须短于最短的短暂离开排程（30 分钟），否则这一拍会落进休息期，
        // `note()` 就不是「运行中」了 —— 那测的就不是累加器。
        s.should_run(100, 9 * 60 + 25);
        assert!(s.note().contains("运行中"), "{}", s.note());
        assert!(s.note().contains("0.4"), "{}", s.note());
    }
}
