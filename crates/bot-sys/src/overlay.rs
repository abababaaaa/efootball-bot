//! 透明置顶悬浮窗（Pitch Tactical 风格 HUD）+ 独占全屏自动切无边框兼容。
//!
//! 纯 Win32 Layered Window + 双缓冲 GDI 绘制，零额外 crate 依赖：
//! - 置顶 (`WS_EX_TOPMOST`)、不抢游戏焦点 (`WS_EX_NOACTIVATE`)、不占任务栏 (`WS_EX_TOOLWINDOW`)
//! - 左键按住任意位置可直接拖动摆放
//! - 自动按延迟切换翠绿 / 琥珀 / 警示红指示灯

use std::sync::{Arc, Mutex};

/// 传给悬浮窗绘制的轻量快照。
#[derive(Debug, Clone)]
pub struct HudSnapshot {
    pub delay_ms: i32,
    pub delay_source: String,
    pub loss_pct: f32,
    pub region: String,
    pub up_pps: u32,
    pub down_pps: u32,
    pub state: String,
}

impl Default for HudSnapshot {
    fn default() -> Self {
        Self {
            delay_ms: -1,
            delay_source: String::new(),
            loss_pct: -1.0,
            region: "等待进比赛…".into(),
            up_pps: 0,
            down_pps: 0,
            state: "监控已就绪".into(),
        }
    }
}

/// 把独占全屏的游戏窗口切为无边框全屏，确保置顶悬浮窗不被独占全屏遮挡。
pub fn force_borderless(hwnd: isize) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        if hwnd == 0 {
            return Err("未找到游戏窗口，请先启动游戏。".into());
        }
        unsafe {
            let h = hwnd;
            let mon = win::MonitorFromWindow(h as *mut core::ffi::c_void, win::MONITOR_DEFAULTTONEAREST);
            let mut mi = win::MONITORINFO {
                cb_size: std::mem::size_of::<win::MONITORINFO>() as u32,
                rc_monitor: win::RECT::default(),
                rc_work: win::RECT::default(),
                dw_flags: 0,
            };
            if win::GetMonitorInfoW(mon, &mut mi) == 0 {
                return Err("读取显示器区域失败。".into());
            }
            let style = win::GetWindowLongPtrW(h as *mut core::ffi::c_void, win::GWL_STYLE);
            let new_style = style
                & !(win::WS_CAPTION
                    | win::WS_THICKFRAME
                    | win::WS_MINIMIZEBOX
                    | win::WS_MAXIMIZEBOX
                    | win::WS_SYSMENU) as isize;
            win::SetWindowLongPtrW(h as *mut core::ffi::c_void, win::GWL_STYLE, new_style);
            let ex_style = win::GetWindowLongPtrW(h as *mut core::ffi::c_void, win::GWL_EXSTYLE);
            if (ex_style & (win::WS_EX_TOPMOST as isize)) != 0 {
                win::SetWindowLongPtrW(
                    h as *mut core::ffi::c_void,
                    win::GWL_EXSTYLE,
                    ex_style & !(win::WS_EX_TOPMOST as isize),
                );
            }
            let w = mi.rc_monitor.right - mi.rc_monitor.left;
            let ht = mi.rc_monitor.bottom - mi.rc_monitor.top;
            win::SetWindowPos(
                h,
                -2isize,
                mi.rc_monitor.left,
                mi.rc_monitor.top,
                w,
                ht,
                win::SWP_FRAMECHANGED | win::SWP_SHOWWINDOW | win::SWP_NOACTIVATE,
            );
            Ok(format!("已将游戏窗口切换为无边框全屏（{w}×{ht}）。"))
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd;
        Err("仅支持 Windows。".into())
    }
}

/// 悬浮窗控制器（跨线程安全，可随时 show / hide / update）。
pub struct OverlayHost {
    shared: Arc<Mutex<HudSnapshot>>,
    #[cfg(target_os = "windows")]
    hwnd: Arc<std::sync::atomic::AtomicIsize>,
    #[cfg(target_os = "windows")]
    started: Arc<std::sync::atomic::AtomicBool>,
    visible: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for OverlayHost {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayHost {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(HudSnapshot::default())),
            #[cfg(target_os = "windows")]
            hwnd: Arc::new(std::sync::atomic::AtomicIsize::new(0)),
            #[cfg(target_os = "windows")]
            started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            visible: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(target_os = "windows")]
    fn post_sync(&self) {
        let h = self.hwnd.load(std::sync::atomic::Ordering::Acquire);
        if h != 0 {
            unsafe {
                win::PostMessageW(h as *mut core::ffi::c_void, win::WM_APP_SYNC, 0, 0);
            }
        }
    }

    pub fn update(&self, snap: HudSnapshot) {
        if let Ok(mut g) = self.shared.lock() {
            *g = snap;
        }
        #[cfg(target_os = "windows")]
        if self.is_visible() {
            self.post_sync();
        }
    }

    pub fn show(&self) {
        self.visible.store(true, std::sync::atomic::Ordering::Release);
        #[cfg(target_os = "windows")]
        {
            if self
                .started
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok()
            {
                let shared = self.shared.clone();
                let hwnd_slot = self.hwnd.clone();
                let started_slot = self.started.clone();
                let vis = self.visible.clone();
                std::thread::spawn(move || {
                    run_overlay_thread(shared, hwnd_slot, started_slot, vis);
                });
            } else {
                self.post_sync();
            }
        }
    }

    pub fn hide(&self) {
        self.visible.store(false, std::sync::atomic::Ordering::Release);
        #[cfg(target_os = "windows")]
        self.post_sync();
    }
}

#[cfg(target_os = "windows")]
static GLOBAL_HUD: std::sync::OnceLock<Arc<Mutex<HudSnapshot>>> = std::sync::OnceLock::new();
#[cfg(target_os = "windows")]
static GLOBAL_HUD_VISIBLE: std::sync::OnceLock<Arc<std::sync::atomic::AtomicBool>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "windows")]
fn run_overlay_thread(
    shared: Arc<Mutex<HudSnapshot>>,
    hwnd_slot: Arc<std::sync::atomic::AtomicIsize>,
    started_slot: Arc<std::sync::atomic::AtomicBool>,
    vis: Arc<std::sync::atomic::AtomicBool>,
) {
    let _ = GLOBAL_HUD.set(shared);
    let _ = GLOBAL_HUD_VISIBLE.set(vis.clone());
    unsafe {
        let hinst = win::GetModuleHandleW(std::ptr::null()) as *mut core::ffi::c_void;
        let cls: Vec<u16> = "EbotRTacticalHudClass\0".encode_utf16().collect();
        let wc = win::WNDCLASSW {
            style: 0x0003, // CS_HREDRAW | CS_VREDRAW
            lpfn_wnd_proc: hud_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: std::ptr::null_mut(),
            h_cursor: win::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbr_background: std::ptr::null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: cls.as_ptr(),
        };
        win::RegisterClassW(&wc);

        let title: Vec<u16> = "ebot-r HUD\0".encode_utf16().collect();
        let ex_style = win::WS_EX_TOPMOST
            | win::WS_EX_LAYERED
            | win::WS_EX_TOOLWINDOW
            | win::WS_EX_NOACTIVATE;
        let hwnd = win::CreateWindowExW(
            ex_style,
            cls.as_ptr(),
            title.as_ptr(),
            win::WS_POPUP,
            32,
            32,
            268,
            76,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            vis.store(false, std::sync::atomic::Ordering::Release);
            started_slot.store(false, std::sync::atomic::Ordering::Release);
            return;
        }
        win::SetLayeredWindowAttributes(hwnd, 0, 224, win::LWA_ALPHA);
        win::SetTimer(hwnd, 1, 500, std::ptr::null_mut());
        hwnd_slot.store(hwnd as isize, std::sync::atomic::Ordering::Release);
        win::PostMessageW(hwnd, win::WM_APP_SYNC, 0, 0);
        let mut msg = win::MSG::default();
        while win::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            win::TranslateMessage(&msg);
            win::DispatchMessageW(&msg);
        }
        hwnd_slot.store(0, std::sync::atomic::Ordering::Release);
        vis.store(false, std::sync::atomic::Ordering::Release);
        started_slot.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn hud_wnd_proc(
    hwnd: *mut core::ffi::c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        win::WM_NCHITTEST => win::HTCAPTION, // 允许直接拖动悬浮窗
        win::WM_APP_SYNC => {
            let visible = GLOBAL_HUD_VISIBLE
                .get()
                .map(|v| v.load(std::sync::atomic::Ordering::Acquire))
                .unwrap_or(false);
            if visible {
                win::ShowWindow(hwnd as isize, win::SW_SHOWNOACTIVATE);
                win::SetWindowPos(
                    hwnd as isize,
                    win::HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    win::SWP_NOMOVE | win::SWP_NOSIZE | win::SWP_NOACTIVATE | win::SWP_SHOWWINDOW,
                );
                win::InvalidateRect(hwnd, std::ptr::null(), 0);
            } else {
                win::ShowWindow(hwnd as isize, win::SW_HIDE);
            }
            0
        }
        win::WM_TIMER => {
            // 每 500ms 重申 HWND_TOPMOST，防止无边框全屏游戏切焦点后把悬浮窗压下去
            let visible = GLOBAL_HUD_VISIBLE
                .get()
                .map(|v| v.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(false);
            if visible {
                win::SetWindowPos(
                    hwnd as isize,
                    win::HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    win::SWP_NOMOVE | win::SWP_NOSIZE | win::SWP_NOACTIVATE,
                );
            }
            0
        }
        win::WM_ERASEBKGND => 1,
        win::WM_PAINT => {
            let mut ps = win::PAINTSTRUCT::default();
            let hdc = win::BeginPaint(hwnd, &mut ps);
            let mut rc = win::RECT::default();
            win::GetClientRect(hwnd as isize, &mut rc);
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);

            let mem_dc = win::CreateCompatibleDC(hdc);
            let bmp = win::CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = win::SelectObject(mem_dc, bmp);

            // Pitch Tactical 深石板底 (#0b1017 -> COLORREF 0x0017100b) + 翠绿边框 (#10b981 -> 0x0081b910)
            let bg_brush = win::CreateSolidBrush(0x0017_100b);
            win::FillRect(mem_dc, &rc, bg_brush);
            win::DeleteObject(bg_brush);

            let border_brush = win::CreateSolidBrush(0x0081_b910);
            win::FrameRect(mem_dc, &rc, border_brush);
            win::DeleteObject(border_brush);

            let snap = GLOBAL_HUD
                .get()
                .and_then(|m| m.lock().ok())
                .map(|g| g.clone())
                .unwrap_or_default();

            let dot_color: u32 = if snap.delay_ms < 0 {
                0x0069_5547 // 灰
            } else if snap.delay_ms < 60 {
                0x005e_c522 // 翠绿
            } else if snap.delay_ms < 120 {
                0x000b_9ef5 // 琥珀
            } else {
                0x0044_44ef // 红
            };

            let dot_brush = win::CreateSolidBrush(dot_color);
            let dot_pen = win::CreatePen(0, 1, dot_color);
            let old_b = win::SelectObject(mem_dc, dot_brush);
            let old_p = win::SelectObject(mem_dc, dot_pen);
            win::Ellipse(mem_dc, 12, 16, 22, 26);
            win::SelectObject(mem_dc, old_b);
            win::SelectObject(mem_dc, old_p);
            win::DeleteObject(dot_brush);
            win::DeleteObject(dot_pen);

            win::SetBkMode(mem_dc, 1); // TRANSPARENT

            // 第一行：大号 RTT + 丢包 + 标签
            let font_big = make_font("Consolas", -20, 700);
            let old_f = win::SelectObject(mem_dc, font_big);
            win::SetTextColor(mem_dc, dot_color);
            let rtt_str = if snap.delay_ms < 0 {
                "-- ms".to_string()
            } else {
                format!("{} ms", snap.delay_ms)
            };
            draw_text(mem_dc, &rtt_str, 30, 10, 130, 34);

            let font_sm = make_font("Segoe UI", -13, 500);
            win::SelectObject(mem_dc, font_sm);
            win::SetTextColor(mem_dc, 0x00b3_9c8b); // TEXT_MUTED
            let loss_str = if snap.loss_pct < 0.0 {
                "丢包 —".to_string()
            } else {
                format!("丢包 {:.1}%", snap.loss_pct)
            };
            draw_text(mem_dc, &loss_str, 138, 14, w - 10, 32);

            // 第二行：区服 + 上下行包率
            win::SetTextColor(mem_dc, 0x00f9_f5f1); // TEXT_STRONG
            let line2 = if snap.up_pps + snap.down_pps > 0 {
                format!("{}  ↑{}/↓{} pps", snap.region, snap.up_pps, snap.down_pps)
            } else {
                snap.region.clone()
            };
            draw_text(mem_dc, &line2, 12, 42, w - 10, 66);

            win::SelectObject(mem_dc, old_f);
            win::DeleteObject(font_big);
            win::DeleteObject(font_sm);

            win::BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, 0x00CC_0020); // SRCCOPY
            win::SelectObject(mem_dc, old_bmp);
            win::DeleteObject(bmp);
            win::DeleteDC(mem_dc);
            win::EndPaint(hwnd, &ps);
            0
        }
        _ => win::DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(target_os = "windows")]
unsafe fn make_font(face: &str, height: i32, weight: i32) -> *mut core::ffi::c_void {
    let mut name = [0u16; 32];
    for (i, u) in face.encode_utf16().take(31).enumerate() {
        name[i] = u;
    }
    win::CreateFontW(height, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, name.as_ptr())
}

#[cfg(target_os = "windows")]
unsafe fn draw_text(hdc: *mut core::ffi::c_void, s: &str, l: i32, t: i32, r: i32, b: i32) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    let mut rc = win::RECT { left: l, top: t, right: r, bottom: b };
    win::DrawTextW(hdc, wide.as_ptr(), wide.len() as i32, &mut rc, 0x0000_8020); // DT_SINGLELINE | DT_END_ELLIPSIS
}

#[cfg(target_os = "windows")]
#[allow(non_snake_case, dead_code)]
mod win {
    use core::ffi::c_void;

    pub const WS_POPUP: u32 = 0x8000_0000;
    pub const WS_CAPTION: u32 = 0x00C0_0000;
    pub const WS_THICKFRAME: u32 = 0x0004_0000;
    pub const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    pub const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
    pub const WS_SYSMENU: u32 = 0x0008_0000;
    pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
    pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    pub const WS_EX_LAYERED: u32 = 0x0008_0000;
    pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    pub const GWL_STYLE: i32 = -16;
    pub const GWL_EXSTYLE: i32 = -20;
    pub const LWA_ALPHA: u32 = 0x0000_0002;
    pub const SW_HIDE: i32 = 0;
    pub const SW_SHOWNOACTIVATE: i32 = 4;
    pub const SWP_NOSIZE: u32 = 0x0001;
    pub const SWP_NOMOVE: u32 = 0x0002;
    pub const SWP_FRAMECHANGED: u32 = 0x0020;
    pub const SWP_SHOWWINDOW: u32 = 0x0040;
    pub const SWP_NOACTIVATE: u32 = 0x0010;
    pub const HWND_TOPMOST: isize = -1;
    pub const HWND_NOTOPMOST: *mut c_void = -2isize as *mut c_void;
    pub const MONITOR_DEFAULTTONEAREST: u32 = 2;
    pub const WM_PAINT: u32 = 0x000F;
    pub const WM_ERASEBKGND: u32 = 0x0014;
    pub const WM_NCHITTEST: u32 = 0x0084;
    pub const WM_TIMER: u32 = 0x0113;
    pub const WM_APP_SYNC: u32 = 0x8001;
    pub const HTCAPTION: isize = 2;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct RECT {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    pub struct MONITORINFO {
        pub cb_size: u32,
        pub rc_monitor: RECT,
        pub rc_work: RECT,
        pub dw_flags: u32,
    }

    #[repr(C)]
    pub struct WNDCLASSW {
        pub style: u32,
        pub lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
        pub cb_cls_extra: i32,
        pub cb_wnd_extra: i32,
        pub h_instance: *mut c_void,
        pub h_icon: *mut c_void,
        pub h_cursor: *mut c_void,
        pub hbr_background: *mut c_void,
        pub lpsz_menu_name: *const u16,
        pub lpsz_class_name: *const u16,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct MSG {
        pub hwnd: *mut c_void,
        pub message: u32,
        pub wparam: usize,
        pub lparam: isize,
        pub time: u32,
        pub pt_x: i32,
        pub pt_y: i32,
    }

    #[repr(C)]
    pub struct PAINTSTRUCT {
        pub hdc: *mut c_void,
        pub f_erase: i32,
        pub rc_paint: RECT,
        pub f_restore: i32,
        pub f_inc_update: i32,
        pub rgb_reserved: [u8; 32],
    }

    impl Default for PAINTSTRUCT {
        fn default() -> Self {
            Self {
                hdc: std::ptr::null_mut(),
                f_erase: 0,
                rc_paint: RECT::default(),
                f_restore: 0,
                f_inc_update: 0,
                rgb_reserved: [0; 32],
            }
        }
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetModuleHandleW(name: *const u16) -> isize;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn RegisterClassW(wc: *const WNDCLASSW) -> u16;
        pub fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            inst: *mut c_void,
            param: *mut c_void,
        ) -> *mut c_void;
        pub fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        pub fn SetTimer(hwnd: *mut c_void, id: usize, elapse: u32, func: *mut c_void) -> usize;
        pub fn SetLayeredWindowAttributes(hwnd: *mut c_void, cr_key: u32, alpha: u8, flags: u32) -> i32;
        pub fn InvalidateRect(hwnd: *mut c_void, rect: *const RECT, erase: i32) -> i32;
        pub fn PostMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
        pub fn GetMessageW(msg: *mut MSG, hwnd: *mut c_void, min: u32, max: u32) -> i32;
        pub fn TranslateMessage(msg: *const MSG) -> i32;
        pub fn DispatchMessageW(msg: *const MSG) -> isize;
        pub fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        pub fn BeginPaint(hwnd: *mut c_void, ps: *mut PAINTSTRUCT) -> *mut c_void;
        pub fn EndPaint(hwnd: *mut c_void, ps: *const PAINTSTRUCT) -> i32;
        pub fn GetClientRect(hwnd: isize, rc: *mut RECT) -> i32;
        pub fn FillRect(hdc: *mut c_void, rc: *const RECT, brush: *mut c_void) -> i32;
        pub fn FrameRect(hdc: *mut c_void, rc: *const RECT, brush: *mut c_void) -> i32;
        pub fn DrawTextW(hdc: *mut c_void, text: *const u16, len: i32, rc: *mut RECT, fmt: u32) -> i32;
        pub fn LoadCursorW(inst: *mut c_void, name: *const u16) -> *mut c_void;
        pub fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
        pub fn GetMonitorInfoW(mon: *mut c_void, info: *mut MONITORINFO) -> i32;
        pub fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        pub fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_val: isize) -> isize;
        pub fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        pub fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        pub fn CreateCompatibleBitmap(hdc: *mut c_void, w: i32, h: i32) -> *mut c_void;
        pub fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
        pub fn DeleteObject(obj: *mut c_void) -> i32;
        pub fn DeleteDC(hdc: *mut c_void) -> i32;
        pub fn CreateSolidBrush(color: u32) -> *mut c_void;
        pub fn CreatePen(style: i32, width: i32, color: u32) -> *mut c_void;
        pub fn Ellipse(hdc: *mut c_void, l: i32, t: i32, r: i32, b: i32) -> i32;
        pub fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
        pub fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
        pub fn CreateFontW(
            h: i32,
            w: i32,
            esc: i32,
            ori: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike: u32,
            charset: u32,
            out_prec: u32,
            clip_prec: u32,
            quality: u32,
            pitch: u32,
            face: *const u16,
        ) -> *mut c_void;
        pub fn BitBlt(
            dst: *mut c_void,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            src: *mut c_void,
            sx: i32,
            sy: i32,
            rop: u32,
        ) -> i32;
    }
}
