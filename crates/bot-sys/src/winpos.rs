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
        fn MonitorFromWindow(hwnd: *mut std::ffi::c_void, flags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(hmon: *mut std::ffi::c_void, info: *mut MonitorInfo) -> i32;
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    let mut work = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut have_work = false;
    let hmon = unsafe { MonitorFromWindow(hwnd as *mut std::ffi::c_void, MONITOR_DEFAULTTONEAREST) };
    if !hmon.is_null() {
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
        fn MonitorFromWindow(hwnd: *mut std::ffi::c_void, flags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(hmon: *mut std::ffi::c_void, info: *mut MonitorInfo) -> i32;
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
    let hmon = unsafe { MonitorFromWindow(hwnd as *mut std::ffi::c_void, MONITOR_DEFAULTTONEAREST) };
    if !hmon.is_null() {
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

/// 将当前进程的主窗口（Bot 界面）从最小化恢复并前置到前台。
///
/// 在挂机流程非正常结束时调用，确保用户能立即返回 Bot 查看异常截图与简易判断。
/// 通过 `AttachThreadInput` 临时关联前台线程，避免 Windows 前台锁拦住 `SetForegroundWindow`。
#[cfg(windows)]
pub fn bring_current_process_window_to_front() -> bool {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn GetWindow(hwnd: isize, cmd: u32) -> isize;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn GetForegroundWindow() -> isize;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, attach: i32) -> i32;
        fn BringWindowToTop(hwnd: isize) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }

    const GW_OWNER: u32 = 4;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

    struct Ctx {
        pid: u32,
        best_hwnd: isize,
        best_area: i64,
    }

    extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut Ctx);
            let mut win_pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut win_pid);
            if win_pid != ctx.pid {
                return 1;
            }
            // 排除子属工具窗 / 隐藏窗（最小化的主窗口 IsIconic != 0 仍需纳入）
            if GetWindow(hwnd, GW_OWNER) != 0 {
                return 1;
            }
            let iconic = IsIconic(hwnd) != 0;
            if !iconic && IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut r = Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let area = if iconic {
                // 最小化窗口的 GetWindowRect 在屏幕外且很小，给一个合理保底权重
                600 * 400
            } else if GetWindowRect(hwnd, &mut r) != 0 {
                let w = (r.right - r.left).max(0) as i64;
                let h = (r.bottom - r.top).max(0) as i64;
                if w < 400 || h < 300 {
                    return 1;
                }
                w * h
            } else {
                return 1;
            };
            if area > ctx.best_area {
                ctx.best_area = area;
                ctx.best_hwnd = hwnd;
            }
            1
        }
    }

    let pid = unsafe { GetCurrentProcessId() };
    let mut ctx = Ctx {
        pid,
        best_hwnd: 0,
        best_area: 0,
    };
    unsafe {
        EnumWindows(enum_proc, (&mut ctx as *mut Ctx) as isize);
    }
    let hwnd = ctx.best_hwnd;
    if hwnd == 0 {
        return false;
    }

    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let fg = GetForegroundWindow();
        let fg_tid = if fg != 0 {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd) != 0;
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, 0);
        }
        ok
    }
}

#[cfg(not(windows))]
pub fn bring_current_process_window_to_front() -> bool {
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
