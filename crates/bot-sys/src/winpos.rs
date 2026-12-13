//! 窗口位置校正 —— 「窗口防卡死」工具的实现。
//!
//! 对应正式版 `Core/System/GameWindowMode.cs` 里的窗口纠偏部分。
//!
//! ## 为什么需要它
//!
//! 游戏在后台挂机时，如果窗口被拖到屏幕外（或分辨率切换后跑到负坐标），
//! 捕获（DXGI/WGC）会拿不到有效画面，用户也点不到窗口把它拖回来。
//! 这里做两件事：
//!
//! 1. `move_onscreen`：把窗口左上角夹回可见区域；
//! 2. `ensure_windowed`：如果窗口是全屏/最大化，取消掉（全屏时后台停靠无效）。
//!
//! 两者都是**幂等**的：已经正常就什么都不做，不会每次调用都抖动窗口。

/// 把窗口左上角夹回主屏可见范围内。返回最终的 `(x, y)`。
///
/// 只动位置、不动尺寸：改尺寸会让游戏重排 UI，容易把已经对齐的页面弄乱。
#[cfg(windows)]
pub fn move_onscreen(hwnd: isize) -> Result<(i32, i32), String> {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut Rect, win_ini: u32) -> i32;
    }

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    // 工作区（排除任务栏）
    const SPI_GETWORKAREA: u32 = 0x0030;

    if hwnd == 0 {
        return Err("窗口句柄为空".into());
    }

    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok = unsafe { GetWindowRect(hwnd, &mut r) };
    if ok == 0 {
        return Err("GetWindowRect 失败（窗口可能已关闭）".into());
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(hmon: isize, info: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    let mut work = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut have_work = false;
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if hmon != 0 {
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            rc_work: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            dw_flags: 0,
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) } != 0 {
            work = mi.rc_work;
            have_work = true;
        }
    }
    if !have_work {
        have_work = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work, 0) } != 0;
    }
    if !have_work {
        work = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
    }

    let w = r.right - r.left;
    // 至少留 120×120 在屏幕里，否则用户抓不到标题栏。
    let min_x = work.left - w + 120;
    let max_x = work.right - 120;
    let min_y = work.top;
    let max_y = work.bottom - 120;

    let x = r.left.clamp(min_x, max_x.max(min_x));
    let y = r.top.clamp(min_y, max_y.max(min_y));

    if x == r.left && y == r.top {
        return Ok((x, y));
    }

    let ok = unsafe {
        SetWindowPos(
            hwnd,
            0,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if ok == 0 {
        return Err("SetWindowPos 失败".into());
    }
    Ok((x, y))
}

#[cfg(not(windows))]
pub fn move_onscreen(_hwnd: isize) -> Result<(i32, i32), String> {
    Err("仅 Windows 支持".into())
}

/// 是否是「贴满整屏」的状态（全屏 / 最大化）。
///
/// 全屏时后台停靠（把窗口移出屏幕）无效——游戏自己会顶回来。
#[cfg(windows)]
pub fn is_fullscreen(hwnd: isize) -> bool {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(hmon: isize, info: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    if hwnd == 0 {
        return false;
    }
    let mut wr = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(hwnd, &mut wr) } == 0 {
        return false;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if hmon != 0 {
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            rc_work: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            dw_flags: 0,
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) } != 0 {
            let m = mi.rc_monitor;
            return wr.left <= m.left
                && wr.top <= m.top
                && wr.right >= m.right
                && wr.bottom >= m.bottom;
        }
    }
    let sw = unsafe { GetSystemMetrics(0) };
    let sh = unsafe { GetSystemMetrics(1) };
    wr.left <= 0 && wr.top <= 0 && (wr.right - wr.left) >= sw && (wr.bottom - wr.top) >= sh
}

#[cfg(not(windows))]
pub fn is_fullscreen(_hwnd: isize) -> bool {
    false
}

/// 若窗口处于最小化状态，调用 `SW_RESTORE` 将其扶正（返回 `true` 表示实际执行了还原）。
///
/// 开跑前若游戏窗口被最小化，WGC/GDI 抓到的客户区会缩小为 0 或黑帧，扶正后再停靠最稳妥。
#[cfg(windows)]
pub fn restore_if_minimized(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsIconic(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    const SW_RESTORE: i32 = 9;
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            return true;
        }
    }
    false
}

#[cfg(not(windows))]
pub fn restore_if_minimized(_hwnd: isize) -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn clamp_keeps_margin_inside_work_area() {
        // 纯逻辑复刻：夹取后必须至少留 120px 可见
        let (work_left, work_right) = (0i32, 1920i32);
        let w = 1280i32;
        let min_x = work_left - w + 120; // -1160
        let max_x = work_right - 120; // 1800
        for raw in [-5000i32, -1161, -1160, 0, 900, 5000] {
            let x = raw.clamp(min_x, max_x.max(min_x));
            assert!(x >= min_x, "{raw} 夹取后不应小于下界");
            assert!(x <= max_x.max(min_x), "{raw} 夹取后不应大于上界");
            // 窗口右侧至少压住工作面右侧 120px，或左侧已进入工作面
            let visible = (x + w).min(work_right) - x.max(work_left);
            assert!(visible >= 120, "{raw} 夹取后可见宽度 {visible} 不足 120");
        }
    }

    #[test]
    fn zero_handle_is_rejected() {
        assert!(super::move_onscreen(0).is_err());
        assert!(!super::is_fullscreen(0));
    }
}
