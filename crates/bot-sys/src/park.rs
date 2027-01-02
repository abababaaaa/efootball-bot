//! 后台停靠 —— 挂机时把游戏窗口移出屏幕（并顺手看住它别跑回来）。
//!
//! 对应正式版 `Core/System/BackgroundParker.cs`（482 行）。C# 那版的实测结论
//! 全部照搬，理由写在这里，改之前先读完：
//!
//! ## 为什么要停靠
//!
//! 挂机时窗口留在主屏上，用户点别的软件很容易把游戏挡成后台/遮挡，
//! 服务端行为检测也容易看出「窗口一直摆在那个位置」。把窗口移到
//! 虚拟屏幕右边界外 64px：物理屏幕上完全看不见，但窗口仍是「显示中」状态，
//! 渲染不停、WGC 照常抓得到 —— 这是 WGC 相对 DXGI 的核心优势
//! （DXGI 抓的是桌面合成结果，窗口移出屏幕就全黑，所以**停靠时必须跳过 DXGI**）。
//!
//! ## 三件必须做对的事
//!
//! 1. **游戏被移出屏幕后会自己缩窗**：2026-10-20 实测 eFootball 缩到 70×39、
//!    客户区清零，渲染死、WGC 冻帧、手柄失效。所以看门狗首拍（600ms 后）先查尺寸，
//!    `window_shrunk` 命中就地在停靠点恢复原尺寸。
//! 2. **游戏会自己把窗口搬回来**：每 `watchdog_ms` 查一次位置，漂了重新停靠并计数。
//! 3. **窗口全屏/最大化时无法移出**：`IsZoomed` 直接跳过并提示用户改无边框窗口。
//!
//! ## 失败原因要分得清
//!
//! - `SetWindowPos` 返回 `ERROR_ACCESS_DENIED(5)`：游戏以管理员权限运行而本程序没提权，
//!   UIPI 禁止低完整性进程移动高完整性进程的窗口。提示用户提权运行。
//! - API 返回成功但 `GetWindowRect` 显示位置没变：独占全屏下游戏强制还原，提示改无边框。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// 停靠点：虚拟屏幕右边界外多少像素。
pub const PARK_GAP_PX: i32 = 64;

/// 位置校验容差（Win11 隐形边框 + DPI 取整）。
pub const PARK_TOLERANCE_PX: i32 = 16;

/// 看门狗首拍延迟：留给游戏自行缩窗的时间。
pub const FIRST_CHECK_DELAY_MS: u64 = 600;

/// 输入端完整性校验失败时 Windows 的错误码。
const ERROR_ACCESS_DENIED: i32 = 5;

const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
#[allow(dead_code)]
const SWP_SHOWWINDOW: u32 = 0x0040;
const HWND_TOP: isize = 0;
const HWND_BOTTOM: isize = 1;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TRANSPARENT: isize = 0x0000_0020;
const WS_EX_LAYERED: isize = 0x0008_0000;
const LWA_ALPHA: u32 = 0x0000_0002;

const SM_XVIRTUALSCREEN: i32 = 76;
const SM_CXVIRTUALSCREEN: i32 = 78;

// ---------------------------------------------------------------------------
// 纯函数（可单测）
// ---------------------------------------------------------------------------

/// 停靠点 X 坐标：虚拟屏幕右边界外 64px。
pub fn compute_park_x(virtual_screen_x: i32, virtual_screen_width: i32) -> i32 {
    virtual_screen_x + virtual_screen_width + PARK_GAP_PX
}

/// 窗口尺寸是否被系统/DPI 缩放意外改写（超过 16px 偏差即认为分辨率已漂移）。
pub fn window_resized(orig_w: i32, orig_h: i32, cur_w: i32, cur_h: i32) -> bool {
    orig_w >= 320
        && orig_h >= 200
        && ((orig_w - cur_w).abs() > PARK_TOLERANCE_PX
            || (orig_h - cur_h).abs() > PARK_TOLERANCE_PX)
}

/// 两个矩形的重叠面积（像素²）。
fn overlap_area(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let w = (a.2.min(b.2) - a.0.max(b.0)).max(0) as i64;
    let h = (a.3.min(b.3) - a.1.max(b.1)).max(0) as i64;
    w * h
}

/// 点到矩形的平方距离（点在矩形内为 0）。
fn point_rect_dist2(px: i64, py: i64, r: (i32, i32, i32, i32)) -> i64 {
    let dx = if px < r.0 as i64 {
        r.0 as i64 - px
    } else if px > r.2 as i64 {
        px - r.2 as i64
    } else {
        0
    };
    let dy = if py < r.1 as i64 {
        r.1 as i64 - py
    } else if py > r.3 as i64 {
        py - r.3 as i64
    } else {
        0
    };
    dx * dx + dy * dy
}

/// 在多屏（特别是混合 DPI，如主屏 150% + 副屏 100%）下，优先挑选**紧邻游戏当前所在显示器**
/// 且不与任何显示器相交的停靠点 `(park_x, park_y)`：
/// 这样最近显示器始终是原显示器，Windows 不会触发 `WM_DPICHANGED`，游戏分辨率不会变、不会出黑边！
pub fn choose_same_dpi_park_pos(
    orig: (i32, i32, i32, i32),
    monitors: &[(i32, i32, i32, i32)],
    fallback_x: i32,
) -> (i32, i32) {
    let (ox, oy, ow, oh) = orig;
    if monitors.is_empty() || ow <= 0 || oh <= 0 {
        return (fallback_x, oy);
    }
    let win_rect = (ox, oy, ox + ow, oy + oh);
    // 找与当前窗口重叠面积最大的显示器（若已在屏外则找最近的）
    let cur_idx = monitors
        .iter()
        .enumerate()
        .max_by_key(|(_, &m)| overlap_area(win_rect, m))
        .filter(|(_, &m)| overlap_area(win_rect, m) > 0)
        .map(|(i, _)| i)
        .unwrap_or_else(|| {
            let cx = ox as i64 + (ow as i64) / 2;
            let cy = oy as i64 + (oh as i64) / 2;
            monitors
                .iter()
                .enumerate()
                .min_by_key(|(_, &m)| point_rect_dist2(cx, cy, m))
                .map(|(i, _)| i)
                .unwrap_or(0)
        });

    let (ml, mt, mr, mb) = monitors[cur_idx];
    // 依次试当前显示器的右/左/下/上外侧 64px，要求不与任何屏幕相交且最近屏仍是 cur_idx
    let candidates = [
        (mr + PARK_GAP_PX, oy),
        (ml - ow - PARK_GAP_PX, oy),
        (ox, mb + PARK_GAP_PX),
        (ox, mt - oh - PARK_GAP_PX),
    ];
    for (px, py) in candidates {
        let pr = (px, py, px + ow, py + oh);
        let hits_any = monitors
            .iter()
            .any(|&(l, t, r, b)| pr.0 < r && pr.2 > l && pr.1 < b && pr.3 > t);
        if hits_any {
            continue;
        }
        let cx = px as i64 + (ow as i64) / 2;
        let cy = py as i64 + (oh as i64) / 2;
        let nearest = monitors
            .iter()
            .enumerate()
            .min_by_key(|(_, &m)| point_rect_dist2(cx, cy, m))
            .map(|(i, _)| i);
        if nearest == Some(cur_idx) {
            return (px, py);
        }
    }
    (fallback_x, oy)
}

/// 窗口是否被游戏自行缩小：原宽 ≥ 800 且当前宽不到原宽一半。
///
/// 2026-10-20 实测：eFootball 被移出屏幕后会缩到 70×39、客户区清零，
/// 渲染与手柄交互全死。缩窗是「移出屏幕」这个动作触发的，恢复一次尺寸即可，
/// 不会反复触发（所以只在看门狗里判，不在 `Start` 里同步等）。
pub fn window_shrunk(original_width: i32, current_width: i32) -> bool {
    original_width >= 800 && current_width * 2 < original_width
}

/// 窗口是否已经在停靠点（容差内的模糊比较）。
///
/// `check_top == false` 时只比 X：Y 沿用原窗口的 Top，游戏有时会微调 Top，
/// 不值得为此反复移动窗口。
pub fn is_at_park_position(
    actual_left: i32,
    actual_top: i32,
    expected_left: i32,
    expected_top: i32,
    check_top: bool,
) -> bool {
    (actual_left - expected_left).abs() <= PARK_TOLERANCE_PX
        && (!check_top || (actual_top - expected_top).abs() <= PARK_TOLERANCE_PX)
}

/// 停靠失败原因归类（纯函数便于单测）。
pub fn describe_failure(park_api_error: i32) -> String {
    if park_api_error == ERROR_ACCESS_DENIED {
        "后台停靠失败：游戏正以管理员权限运行，而本程序未提权，系统(UIPI)禁止移动提权进程的窗口。\
         请右键本程序选「以管理员身份运行」重启后再挂机，或到游戏/Steam 的 属性→兼容性 \
         取消「以管理员身份运行此程序」"
            .to_string()
    } else {
        "后台停靠失败：SetWindowPos 被拒绝或窗口位置被强制还原\
         （独占全屏模式下无法移出，请在游戏内改为无边框窗口模式）"
            .to_string()
    }
}

/// 停靠成功后落盘的记录：进程名 + **移出前**的原矩形。
///
/// 必须存移出前的矩形 —— 那一刻窗口已经在屏幕外，读当前坐标会把屏幕外坐标
/// 当原位置存下来，之后所有还原路径都等于没还原（游戏永远回不来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkRecord {
    pub process_name: String,
    pub hwnd: isize,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub parked_at: String,
}

impl ParkRecord {
    pub fn file_name() -> &'static str {
        "parked-window.json"
    }

    /// 极简 JSON（不引 serde：bot-sys 只依赖 sha2 + serde_json，
    /// 但这里字段固定，手写比加 derive 更省事且不增加依赖面）。
    pub fn to_json(&self) -> String {
        format!(
            "{{\n  \"processName\": \"{}\",\n  \"hwnd\": {},\n  \"left\": {},\n  \"top\": {},\n  \"width\": {},\n  \"height\": {},\n  \"parkedAt\": \"{}\"\n}}",
            self.process_name, self.hwnd, self.left, self.top, self.width, self.height, self.parked_at
        )
    }

    /// 解析 `to_json` 的产物。字段缺失/格式不符时返回 None（记录损坏按「无记录」处理）。
    pub fn from_json(text: &str) -> Option<ParkRecord> {
        fn num(text: &str, key: &str) -> Option<i64> {
            let pat = format!("\"{key}\"");
            let at = text.find(&pat)?;
            let rest = &text[at + pat.len()..];
            let colon = rest.find(':')?;
            let tail = rest[colon + 1..].trim_start();
            let end = tail
                .find(|c: char| !(c.is_ascii_digit() || c == '-'))
                .unwrap_or(tail.len());
            tail[..end].parse().ok()
        }
        fn string(text: &str, key: &str) -> Option<String> {
            let pat = format!("\"{key}\"");
            let at = text.find(&pat)?;
            let rest = &text[at + pat.len()..];
            let colon = rest.find(':')?;
            let tail = rest[colon + 1..].trim_start();
            let tail = tail.strip_prefix('"')?;
            let end = tail.find('"')?;
            Some(tail[..end].to_string())
        }

        Some(ParkRecord {
            process_name: string(text, "processName").unwrap_or_default(),
            hwnd: num(text, "hwnd")? as isize,
            left: num(text, "left")? as i32,
            top: num(text, "top")? as i32,
            width: num(text, "width")? as i32,
            height: num(text, "height")? as i32,
            parked_at: string(text, "parkedAt").unwrap_or_default(),
        })
    }
}

// ---------------------------------------------------------------------------
// Win32
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        pub fn IsWindow(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn IsZoomed(hwnd: isize) -> i32;
        pub fn GetSystemMetrics(index: i32) -> i32;
        pub fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        pub fn SetLastError(code: u32);
        pub fn EnumDisplayMonitors(
            hdc: isize,
            clip: *const Rect,
            callback: unsafe extern "system" fn(isize, isize, *mut Rect, isize) -> i32,
            data: isize,
        ) -> i32;
        pub fn GetWindowLongPtrW(hwnd: *mut std::ffi::c_void, index: i32) -> isize;
        pub fn SetWindowLongPtrW(hwnd: *mut std::ffi::c_void, index: i32, new_long: isize) -> isize;
        pub fn SetLayeredWindowAttributes(hwnd: *mut std::ffi::c_void, cr_key: u32, alpha: u8, flags: u32) -> i32;
        pub fn GetLayeredWindowAttributes(hwnd: isize, cr_key: *mut u32, alpha: *mut u8, flags: *mut u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetLastError() -> u32;
    }
}

fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    unsafe {
        let mut r = win::Rect::default();
        if win::GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

/// 窗口是否有真实的非零客户区渲染尺寸（避免停靠隐藏消息窗或未完成初始化的空壳窗）。
fn has_rendered_client_area(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        let mut r = win::Rect::default();
        if win::GetClientRect(hwnd, &mut r) == 0 {
            return false;
        }
        (r.right - r.left) >= 320 && (r.bottom - r.top) >= 200
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        true
    }
}

/// 枚举所有物理显示器矩形 `(left, top, right, bottom)`，解决多屏 / 混合 DPI 下
/// `SM_CXVIRTUALSCREEN` 偏小导致停靠落进副屏的问题。
fn all_monitor_rects() -> Vec<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    unsafe {
        unsafe extern "system" fn cb(
            _hmon: isize,
            _hdc: isize,
            rect: *mut win::Rect,
            data: isize,
        ) -> i32 {
            if !rect.is_null() && data != 0 {
                let list = &mut *(data as *mut Vec<(i32, i32, i32, i32)>);
                let r = *rect;
                list.push((r.left, r.top, r.right, r.bottom));
            }
            1
        }
        let mut list: Vec<(i32, i32, i32, i32)> = Vec::new();
        let ptr = &mut list as *mut Vec<(i32, i32, i32, i32)> as isize;
        win::EnumDisplayMonitors(0, std::ptr::null(), cb, ptr);
        list
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 计算保证不与**任何物理屏幕（含副屏）**相交的停靠 X 坐标：
/// 取 `max(虚拟屏右边界, 所有物理显示器最大 right) + PARK_GAP_PX`。
fn compute_safe_park_x() -> i32 {
    let sm_right = system_metric(SM_XVIRTUALSCREEN) + system_metric(SM_CXVIRTUALSCREEN);
    let mon_right = all_monitor_rects()
        .into_iter()
        .map(|(_, _, r, _)| r)
        .max()
        .unwrap_or(sm_right);
    sm_right.max(mon_right) + PARK_GAP_PX
}

/// 矩形 `(x, y, w, h)` 是否与任一物理显示器相交（用于判断窗口当前是否在真实屏幕内）。
fn intersects_any_monitor(x: i32, y: i32, w: i32, h: i32) -> bool {
    let monitors = all_monitor_rects();
    if monitors.is_empty() {
        return true;
    }
    let r = x + w;
    let b = y + h;
    monitors
        .into_iter()
        .any(|(ml, mt, mr, mb)| x < mr && r > ml && y < mb && b > mt)
}

fn is_window(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsWindow(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn is_iconic(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsIconic(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn is_zoomed(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsZoomed(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn system_metric(index: i32) -> i32 {
    #[cfg(windows)]
    unsafe {
        win::GetSystemMetrics(index)
    }
    #[cfg(not(windows))]
    {
        let _ = index;
        0
    }
}

fn process_name_of(hwnd: isize) -> String {
    #[cfg(windows)]
    unsafe {
        let mut pid: u32 = 0;
        win::GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return String::new();
        }
        crate::gamepath::process_image_path(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        String::new()
    }
}

/// 移动窗口（保留尺寸）。返回 `Ok(())` 表示 API 成功，失败带上 Win32 错误码。
fn set_pos_nosize(hwnd: isize, x: i32, y: i32) -> Result<(), i32> {
    #[cfg(windows)]
    unsafe {
        win::SetLastError(0); // 丢弃陈旧错误码，保证下面读到的是本次调用的
        let ok = win::SetWindowPos(
            hwnd,
            0,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if ok == 0 {
            return Err(win::GetLastError() as i32);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x, y);
        Err(0)
    }
}

/// 零位移幽灵隐藏：不移动、不缩放游戏窗口，仅叠加 `WS_EX_LAYERED | WS_EX_TRANSPARENT`
/// 并置 `LWA_ALPHA = 0` + `HWND_BOTTOM`。
///
/// 为什么彻底放弃「移出屏幕外」：Windows 11 + Unreal/DXGI 窗口移出物理屏外后，
/// DWM 会裁剪/重建重定向表面，还原时必然出现白边、黑边或杂色边；而零位移透明穿透
/// 让窗口始终留在原位、尺寸像素零变化，WGC 照常抓 100% 不透明帧、后台 `PostMessage`
/// 与 `XInputProxy` 照常输入、用户鼠标完全穿透桌面且还原瞬间 0 瑕疵。
fn ghost_hide(hwnd: isize) -> Result<isize, i32> {
    #[cfg(windows)]
    unsafe {
        win::SetLastError(0);
        let orig_ex = win::GetWindowLongPtrW(hwnd as *mut std::ffi::c_void, GWL_EXSTYLE);
        let new_ex = orig_ex | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        win::SetLastError(0);
        let prev = win::SetWindowLongPtrW(hwnd as *mut std::ffi::c_void, GWL_EXSTYLE, new_ex);
        if prev == 0 {
            let err = win::GetLastError() as i32;
            if err != 0 {
                return Err(err);
            }
        }
        if win::SetLayeredWindowAttributes(hwnd as *mut std::ffi::c_void, 0, 0, LWA_ALPHA) == 0 {
            let err = win::GetLastError() as i32;
            let _ = win::SetWindowLongPtrW(hwnd as *mut std::ffi::c_void, GWL_EXSTYLE, orig_ex);
            return Err(err);
        }
        let _ = win::SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        Ok(orig_ex)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err(0)
    }
}

/// 零位移幽灵还原：恢复 `LWA_ALPHA = 255`、仅清除 `WS_EX_TRANSPARENT`（不剥离
/// `WS_EX_LAYERED`）并置回顶层 Z 序。
///
/// ## 为什么绝不剥离 `WS_EX_LAYERED`
///
/// 对运行中的 Unreal Engine / DXGI 窗口动态清除 `WS_EX_LAYERED` 会迫使 DWM 同步销毁并重建
/// 分层重定向表面；在流程终止瞬间（与 WGC 捕获关闭、DWM 缩略图注销并发）极易引发游戏侧
/// `dxgi.dll` / `d3d11.dll` `DXGI_ERROR_DEVICE_REMOVED` 或直接闪退。保留 `WS_EX_LAYERED`
/// 并将 `LWA_ALPHA` 置回 255、仅去掉 `WS_EX_TRANSPARENT` 即可 100% 恢复不透明与鼠标交互，
/// 且全程不触发重定向表面拆建。
fn ghost_restore(hwnd: isize, orig_ex: Option<isize>) -> bool {
    if !is_window(hwnd) {
        return false;
    }
    #[cfg(windows)]
    unsafe {
        let cur_ex = win::GetWindowLongPtrW(hwnd as *mut std::ffi::c_void, GWL_EXSTYLE);
        let layered = (cur_ex & WS_EX_LAYERED) != 0;
        if layered {
            let _ = win::SetLayeredWindowAttributes(hwnd as *mut std::ffi::c_void, 0, 255, LWA_ALPHA);
        }
        let mut target_ex = match orig_ex {
            Some(ex) => ex & !WS_EX_TRANSPARENT,
            None => cur_ex & !WS_EX_TRANSPARENT,
        };
        if layered {
            target_ex |= WS_EX_LAYERED;
        }
        if target_ex != cur_ex {
            let _ = win::SetWindowLongPtrW(hwnd as *mut std::ffi::c_void, GWL_EXSTYLE, target_ex);
        }
        win::SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        ) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, orig_ex);
        false
    }
}

/// 移动 + 改尺寸（仅兼容旧版移出屏外记录的崩溃恢复）。
fn set_pos_size(hwnd: isize, x: i32, y: i32, w: i32, h: i32) -> bool {
    #[cfg(windows)]
    unsafe {
        win::SetWindowPos(hwnd, 0, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x, y, w, h);
        false
    }
}

#[cfg(windows)]
fn now_stamp() -> String {
    // 只需要一个可读时间戳用于排查，不引 chrono：用系统时间换算成本地时区太麻烦，
    // 直接给 Unix 秒 + 提示以 UTC 计。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

#[cfg(not(windows))]
fn now_stamp() -> String {
    String::new()
}

// ---------------------------------------------------------------------------
// BackgroundParker
// ---------------------------------------------------------------------------

type LogFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 后台停靠器。一个实例管一个窗口，`stop()` 幂等。
pub struct BackgroundParker {
    inner: Arc<Mutex<Inner>>,
    stop_flag: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

struct Inner {
    hwnd: isize,
    original: (i32, i32, i32, i32),
    orig_exstyle: Option<isize>,
    had_original: bool,
    parked: bool,
    corrections: u32,
    record_path: Option<std::path::PathBuf>,
    log: LogFn,
}

impl BackgroundParker {
    /// `data_dir` 用于落盘 `parked-window.json`；`None` 表示不落盘
    /// （非正常退出后无法自动还原，其余功能不受影响）。
    pub fn new(data_dir: Option<std::path::PathBuf>, log: LogFn) -> Self {
        let record_path = data_dir.map(|d| d.join(ParkRecord::file_name()));
        Self {
            inner: Arc::new(Mutex::new(Inner {
                hwnd: 0,
                original: (0, 0, 0, 0),
                orig_exstyle: None,
                had_original: false,
                parked: false,
                corrections: 0,
                record_path,
                log,
            })),
            stop_flag: Arc::new(AtomicBool::new(false)),
            watcher: None,
        }
    }

    pub fn is_parked(&self) -> bool {
        self.inner.lock().map(|g| g.parked).unwrap_or(false)
    }

    pub fn corrections(&self) -> u32 {
        self.inner.lock().map(|g| g.corrections).unwrap_or(0)
    }

    /// 开始停靠并启动看门狗。重复调用会先还原再重新停靠。
    ///
    /// 返回 `false` 表示没停靠成功（原因已写进日志），调用方继续挂机即可 ——
    /// 停靠失败不影响抓帧与发键，只是窗口留在屏幕上。
    pub fn start(&mut self, hwnd: isize, watchdog_ms: u64) -> bool {
        self.stop();
        if hwnd == 0 {
            return false;
        }

        let (ok, note) = {
            let Ok(mut g) = self.inner.lock() else {
                return false;
            };
            g.hwnd = hwnd;
            g.corrections = 0;
            g.had_original = match window_rect(hwnd) {
                Some(r) => {
                    g.original = r;
                    true
                }
                None => false,
            };

            if is_iconic(hwnd) {
                let msg = "后台停靠跳过：游戏窗口当前处于最小化状态".to_string();
                (false, Some(("Warn", msg)))
            } else if !has_rendered_client_area(hwnd) {
                let msg = "后台停靠跳过：未检测到真实渲染输出窗口（客户区尺寸过小或未就绪）".to_string();
                (false, Some(("Warn", msg)))
            } else if is_zoomed(hwnd) {
                // 全屏（最大化）窗口被系统钉在显示器上，移出会被强制还原。
                (false, Some((
                    "Warn",
                    "后台停靠跳过：全屏（最大化）状态下无法移出窗口，请退出全屏后再启用后台停靠"
                        .to_string(),
                )))
            } else if g.had_original
                && !intersects_any_monitor(g.original.0, g.original.1, g.original.2, g.original.3)
            {
                let msg = "后台停靠跳过：窗口已在全部物理屏幕外，保留当前位置不动".to_string();
                (false, Some(("Info", msg)))
            } else {
                match park_locked(&mut g) {
                    Ok(()) => {
                        g.parked = true;
                        save_record(&g);
                        (true, Some(("Info", success_message())))
                    }
                    Err(code) => (false, Some(("Warn", describe_failure(code)))),
                }
            }
        };

        if let Some((level, msg)) = note {
            let log = self.inner.lock().map(|g| g.log.clone()).ok();
            if let Some(log) = log {
                log(level, &msg);
            }
        }
        if !ok {
            return false;
        }

        // 看门狗：首拍 600ms（查缩窗），之后每 watchdog_ms 查漂移。
        let stop_flag = self.stop_flag.clone();
        stop_flag.store(false, Ordering::SeqCst);
        let inner = self.inner.clone();
        let interval = watchdog_ms.clamp(500, 60_000);
        self.watcher = std::thread::Builder::new()
            .name("park-watchdog".into())
            .spawn(move || {
                // 首拍：只查尺寸（此时游戏可能正在缩窗）
                sleep_interruptible(&stop_flag, FIRST_CHECK_DELAY_MS);
                if stop_flag.load(Ordering::SeqCst) {
                    return;
                }
                if !check_and_correct(&inner, false) {
                    return;
                }
                while !stop_flag.load(Ordering::SeqCst) {
                    sleep_interruptible(&stop_flag, interval);
                    if stop_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if !check_and_correct(&inner, true) {
                        return;
                    }
                }
            })
            .ok();
        true
    }

    /// 停看门狗并还原窗口（幂等）。
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.watcher.take() {
            let _ = h.join();
        }

        let mut done: Option<(u32, LogFn)> = None;
        if let Ok(mut g) = self.inner.lock() {
            if !g.parked {
                return;
            }
            g.parked = false;
            let corrections = g.corrections;
            if g.hwnd != 0 && is_window(g.hwnd) {
                ghost_restore(g.hwnd, g.orig_exstyle.take());
            } else {
                g.orig_exstyle = None;
            }
            delete_record(&g);
            done = Some((corrections, g.log.clone()));
        }
        if let Some((corrections, log)) = done {
            log(
                "Info",
                &format!("后台停靠已还原窗口位置（校正 {corrections} 次）"),
            );
        }
    }
}

impl Drop for BackgroundParker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_interruptible(stop: &AtomicBool, ms: u64) {
    // 分片睡：stop() 里要 join 看门狗线程，不能让它睡满 2.5 秒才醒。
    let step = 50u64;
    let mut left = ms;
    while left > 0 && !stop.load(Ordering::SeqCst) {
        let s = step.min(left);
        std::thread::sleep(Duration::from_millis(s));
        left -= s;
    }
}

fn success_message() -> String {
    "后台停靠已开启（窗口透明穿透置底，停止后无损还原）".to_string()
}

/// 执行零位移幽灵停靠（调用方已持锁）。失败返回 Win32 错误码。
fn park_locked(g: &mut Inner) -> Result<(), i32> {
    let orig_ex = ghost_hide(g.hwnd)?;
    g.orig_exstyle = Some(orig_ex);
    Ok(())
}

/// 看门狗一拍：仅检查游戏是否自行清掉了透明穿透样式，绝不挪动或缩放窗口。
fn check_and_correct(inner: &Arc<Mutex<Inner>>, _check_drift: bool) -> bool {
    let mut info: Option<String> = None;
    let log: LogFn;
    {
        let Ok(mut g) = inner.lock() else {
            return false;
        };
        log = g.log.clone();
        if !g.parked || !is_window(g.hwnd) {
            return false;
        }
        if is_iconic(g.hwnd) {
            return true;
        }
        #[cfg(windows)]
        unsafe {
            let cur_ex = win::GetWindowLongPtrW(g.hwnd as *mut std::ffi::c_void, GWL_EXSTYLE);
            let want = WS_EX_LAYERED | WS_EX_TRANSPARENT;
            let mut alpha: u8 = 0;
            let mut flags: u32 = 0;
            let alpha_reset = (cur_ex & WS_EX_LAYERED) != 0
                && win::GetLayeredWindowAttributes(g.hwnd, std::ptr::null_mut(), &mut alpha, &mut flags) != 0
                && ((flags & LWA_ALPHA) == 0 || alpha != 0);
            if (cur_ex & want) != want || alpha_reset {
                let _ = win::SetWindowLongPtrW(g.hwnd as *mut std::ffi::c_void, GWL_EXSTYLE, cur_ex | want);
                let _ = win::SetLayeredWindowAttributes(g.hwnd as *mut std::ffi::c_void, 0, 0, LWA_ALPHA);
                let _ = win::SetWindowPos(
                    g.hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                g.corrections += 1;
                info = Some(format!(
                    "看门狗：游戏重置了窗口样式或透明度，已恢复后台透明穿透（第 {} 次）",
                    g.corrections
                ));
            }
        }
    }
    if let Some(m) = info {
        log("Info", &m);
    }
    true
}

fn save_record(g: &Inner) {
    let Some(path) = g.record_path.as_ref() else {
        return;
    };
    let (left, top, width, height) = g.original;
    let rec = ParkRecord {
        process_name: process_name_of(g.hwnd),
        hwnd: g.hwnd,
        left,
        top,
        width,
        height,
        parked_at: now_stamp(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 落盘失败只影响「异常退出后的自动还原」，不影响本次停靠。
    let _ = std::fs::write(path, rec.to_json());
}

fn delete_record(g: &Inner) {
    if let Some(path) = g.record_path.as_ref() {
        let _ = std::fs::remove_file(path);
    }
}

// ---------------------------------------------------------------------------
// 非正常退出后的还原
// ---------------------------------------------------------------------------

/// 是否存在未还原的停靠记录。
pub fn has_park_record(data_dir: &std::path::Path) -> bool {
    data_dir.join(ParkRecord::file_name()).is_file()
}

/// 按落盘记录把窗口还原（启动时调用，处理「上次是崩溃/强杀」的情况）。
///
/// ① 记录里的 hwnd 仍有效直接还原；
/// ② 否则按记录里的进程名找主窗口还原；
/// ③ 游戏已关闭 → 删记录并返回 false。
///
/// 返回 `Some(说明)` 表示做了动作，`None` 表示没有记录。
pub fn try_restore_from_record(data_dir: &std::path::Path) -> Option<String> {
    let path = data_dir.join(ParkRecord::file_name());
    let text = std::fs::read_to_string(&path).ok()?;
    let Some(rec) = ParkRecord::from_json(&text) else {
        let _ = std::fs::remove_file(&path);
        return Some("停靠记录损坏，已清除".to_string());
    };

    let mut hwnd = rec.hwnd;
    if !is_window(hwnd) {
        hwnd = find_main_window_by_process(&rec.process_name).unwrap_or(0);
    }
    if hwnd == 0 {
        let _ = std::fs::remove_file(&path);
        return Some("上次停靠的游戏窗口已关闭，无需还原".to_string());
    }

    // 先恢复透明穿透样式；若窗口仍来自旧版停靠留在屏幕外，再挪回原位。
    ghost_restore(hwnd, None);
    if let Some((cur_x, cur_y, cur_w, cur_h)) = window_rect(hwnd) {
        if !intersects_any_monitor(cur_x, cur_y, cur_w, cur_h) {
            set_pos_size(hwnd, rec.left, rec.top, rec.width, rec.height);
        }
    }
    let _ = std::fs::remove_file(&path);
    Some("已按上次的停靠记录恢复游戏窗口可见".to_string())
}

fn find_main_window_by_process(exe_name: &str) -> Option<isize> {
    if exe_name.is_empty() {
        return None;
    }
    let stem = exe_name.trim_end_matches(".exe").trim_end_matches(".EXE");
    for pid in crate::gamepath::pids_of(stem) {
        if let Some(h) = main_window_of_pid(pid) {
            return Some(h);
        }
    }
    None
}

fn main_window_of_pid(pid: u32) -> Option<isize> {
    #[cfg(windows)]
    unsafe {
        #[repr(C)]
        struct Ctx {
            want_pid: u32,
            found: isize,
        }

        #[link(name = "user32")]
        extern "system" {
            // 与 single_instance.rs 里同一份声明保持逐字一致（否则会触发
            // clashing_extern_declarations 警告）。
            fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
            fn IsWindowVisible(hwnd: isize) -> i32;
            fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        }

        extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
            unsafe {
                let ctx = &mut *(lparam as *mut Ctx);
                let mut p: u32 = 0;
                GetWindowThreadProcessId(hwnd, &mut p);
                if p == ctx.want_pid && IsWindowVisible(hwnd) != 0 {
                    ctx.found = hwnd;
                    return 0; // 找到就停
                }
                1
            }
        }

        let mut ctx = Ctx {
            want_pid: pid,
            found: 0,
        };
        EnumWindows(enum_proc, &mut ctx as *mut Ctx as isize);
        if ctx.found == 0 {
            None
        } else {
            Some(ctx.found)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn park_x_is_gap_right_of_virtual_screen() {
        // 单屏 1920x1080、虚拟屏原点 0
        assert_eq!(compute_park_x(0, 1920), 1984);
        // 副屏在左侧（虚拟屏原点为负）
        assert_eq!(compute_park_x(-1920, 3840), 1984);
    }

    #[test]
    fn shrink_threshold_needs_big_original() {
        // 原宽 800 起判；缩到一半以下才算被缩
        assert!(window_shrunk(1280, 70));
        assert!(window_shrunk(800, 399));
        assert!(!window_shrunk(800, 400));
        // 小窗口不管（工具窗口会合法地变小）
        assert!(!window_shrunk(700, 20));
    }

    #[test]
    fn park_position_uses_pixel_tolerance() {
        assert!(is_at_park_position(1984, 100, 1984, 100, true));
        assert!(is_at_park_position(1990, 108, 1984, 100, true));
        assert!(!is_at_park_position(2005, 100, 1984, 100, true));
        // check_top=false 时不管 Y
        assert!(is_at_park_position(1984, 500, 1984, 100, false));
    }

    #[test]
    fn access_denied_mentions_uipi_and_elevation() {
        let msg = describe_failure(ERROR_ACCESS_DENIED);
        assert!(msg.contains("UIPI"), "实际：{msg}");
        assert!(msg.contains("管理员"), "实际：{msg}");
    }

    #[test]
    fn other_errors_mention_exclusive_fullscreen() {
        let msg = describe_failure(0);
        assert!(msg.contains("独占全屏"), "实际：{msg}");
        assert!(msg.contains("无边框"), "实际：{msg}");
    }

    #[test]
    fn park_record_round_trips() {
        let rec = ParkRecord {
            process_name: "eFootballOnline.exe".into(),
            hwnd: 10357372,
            left: 40,
            top: 40,
            width: 1280,
            height: 760,
            parked_at: "unix:1700000000".into(),
        };
        let text = rec.to_json();
        assert_eq!(ParkRecord::from_json(&text), Some(rec));
    }

    #[test]
    fn broken_park_record_returns_none() {
        assert_eq!(ParkRecord::from_json("not json"), None);
        assert_eq!(ParkRecord::from_json("{}"), None);
    }
}
