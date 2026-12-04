//! 本地日期 / 时刻读取 —— 给作息调度器用。
//!
//! 对应正式版 `SessionScheduler` 里的 `DateTime.Now`：它要的是一个「今天是第几天」
//! 和一个「现在是当天第几分钟」，两者都必须是**本地时间**（用户设的 09:00 是墙上的
//! 09:00，不是 UTC）。
//!
//! ## 为什么自己写日期换算
//!
//! 只需要「从 1970-01-01 起数了多少天」，不需要时区库、不需要夏令时数据库 ——
//! Win32 的 `GetLocalTime` 已经把系统时区、夏令时全部处理完了，这里拿到的就是
//! 墙上时间。剩下的只是把「年月日」折算成连续的天序号。

/// 本地时间：`(从 1970-01-01 起的天数, 当天第几分钟 0..1440)`。
///
/// 天序号只要「每天 +1」即可（不要求真与 UTC 对齐），作息调度只用它判跨天。
#[cfg(windows)]
pub fn local_day_and_minute() -> Option<(i64, u32)> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(t: *mut SystemTime);
    }

    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    if st.year < 1970 || !(1..=12).contains(&st.month) || st.day == 0 || st.hour > 23 || st.minute > 59
    {
        // 读出来是垃圾（极罕见，通常是模拟器/钩子环境），交给调用方兜底：
        // 调度器看到 `None` 就整段放行，绝不因为读不到时间停掉会话。
        return None;
    }
    let days = days_from_civil(st.year as i64, st.month as i64, st.day as i64);
    Some((days, st.hour as u32 * 60 + st.minute as u32))
}

#[cfg(not(windows))]
pub fn local_day_and_minute() -> Option<(i64, u32)> {
    None
}

/// 公历日期 → 从 1970-01-01 起的天数（Howard Hinnant 的 `days_from_civil`）。
///
/// 纯整数运算，无查表、无闰年特判分支：把 3 月当作一年的起点，闰年多出来的那天
/// 自然落在年末，于是 `y/4 - y/100 + y/400` 三行就够。
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // 3 月 → 0
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_is_day_zero() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn consecutive_days_differ_by_one() {
        // 跨月、跨闰年 2 月 28 → 29 → 3 月 1 都必须严格 +1。
        assert_eq!(days_from_civil(2024, 2, 28) + 1, days_from_civil(2024, 2, 29));
        assert_eq!(days_from_civil(2024, 2, 29) + 1, days_from_civil(2024, 3, 1));
        assert_eq!(days_from_civil(2024, 12, 31) + 1, days_from_civil(2025, 1, 1));
    }

    #[test]
    fn leap_years_are_not_off_by_one() {
        // 2023 不是闰年：2/28 的次日是 3/1。
        assert_eq!(days_from_civil(2023, 2, 28) + 1, days_from_civil(2023, 3, 1));
        // 2000 是闰年（能被 400 整除），1900 不是。
        assert_eq!(days_from_civil(2000, 2, 28) + 1, days_from_civil(2000, 2, 29));
        assert_eq!(days_from_civil(1900, 2, 28) + 1, days_from_civil(1900, 3, 1));
    }

    #[test]
    fn a_known_date_matches() {
        // 2000-01-01 距 1970-01-01 是 10957 天（常识值，用来钉住整体偏移）。
        assert_eq!(days_from_civil(2000, 1, 1), 10_957);
    }

    #[cfg(windows)]
    #[test]
    fn the_system_clock_is_sane() {
        let (day, minute) = local_day_and_minute().expect("本机时钟应当可读");
        assert!(day > 19_000, "天序号看起来不对：{day}");
        assert!(minute < 1440, "分钟数越界：{minute}");
    }
}
