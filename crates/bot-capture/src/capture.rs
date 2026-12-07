//! 窗口捕获统一入口：默认只走 WGC（Windows Graphics Capture），无硬件/虚拟环境时保留 GDI 兜底。
//!
//! DXGI 桌面复制已整体移除：WGC 支持后台遮挡捕获且与后台停靠完全兼容。

use std::io;

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// 一帧 BGRA（紧密排列，stride = w*4）。
#[derive(Clone)]
pub struct GrabResult {
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub bgra: Vec<u8>,
    /// 诊断信息（--selftest 会打印）
    pub dbg: String,
}

/// 返回 `(off_x, off_y, w, h)`：客户区左上角在窗口内的物理像素位置。
pub fn client_box_of(hwnd: HWND) -> io::Result<(u32, u32, u32, u32)> {
    unsafe {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc)
            .map_err(|e| io::Error::other(format!("GetClientRect 失败: {e}")))?;
        let w = (rc.right - rc.left).max(0) as u32;
        let h = (rc.bottom - rc.top).max(0) as u32;

        let mut pt = POINT { x: 0, y: 0 };
        if !ClientToScreen(hwnd, &mut pt).as_bool() {
            return Err(io::Error::other("ClientToScreen 失败"));
        }

        #[link(name = "user32")]
        extern "system" {
            fn GetWindowRect(hwnd: isize, rect: *mut RECT) -> i32;
        }
        #[link(name = "dwmapi")]
        extern "system" {
            fn DwmGetWindowAttribute(
                hwnd: isize,
                dw_attribute: u32,
                pv_attribute: *mut RECT,
                cb_attribute: u32,
            ) -> i32;
        }

        // Win10/11 下 WGC 捕获的帧原点是 DWMWA_EXTENDED_FRAME_BOUNDS (9)，
        // 而不是带 7px 透明阴影边框的 GetWindowRect。优先用前者算客户区偏移，
        // 彻底消除预览与 OCR/YOLO 帧左右黑边和顶部白条。
        let mut wr = RECT::default();
        let hr = DwmGetWindowAttribute(
            hwnd.0 as isize,
            9, // DWMWA_EXTENDED_FRAME_BOUNDS
            &mut wr,
            std::mem::size_of::<RECT>() as u32,
        );
        if hr != 0 && GetWindowRect(hwnd.0 as isize, &mut wr) == 0 {
            return Err(io::Error::other("GetWindowRect 失败"));
        }
        let off_x = (pt.x - wr.left).max(0) as u32;
        let off_y = (pt.y - wr.top).max(0) as u32;
        Ok((off_x, off_y, w, h))
    }
}

/// 采样判断是否接近全黑（RGB 均 < 8 的采样点 ≥ 99%），与 C# `BotEngine.IsMostlyBlack` 逐字同口径。
pub fn mostly_black(f: &GrabResult) -> bool {
    if f.bgra.len() < 4 {
        return true;
    }
    const STEP_PX: usize = 97;
    let step = STEP_PX * 4;
    let mut total: u64 = 0;
    let mut dark: u64 = 0;
    let mut i = 0usize;
    while i + 3 < f.bgra.len() {
        total += 1;
        if f.bgra[i] < 8 && f.bgra[i + 1] < 8 && f.bgra[i + 2] < 8 {
            dark += 1;
        }
        i += step;
    }
    total == 0 || dark * 100 / total >= 99
}

/// 捕获后端统一入口：WGC（主后端，后台/遮挡可用）与 GDI（PrintWindow 兜底）。
pub enum Capturer {
    Wgc(crate::capture_wgc::WgcCapturer),
    Gdi(crate::capture_gdi::GdiCapturer),
}

impl Capturer {
    /// backend: "wgc"（默认）| "gdi"（兜底）
    pub fn new(backend: &str, hwnd: isize) -> io::Result<Capturer> {
        Self::new_with_warp(backend, hwnd, false)
    }

    /// `force_warp` 只对 `wgc` 生效：上次运行判定本机必须走 WARP 兼容模式时直连。
    pub fn new_with_warp(backend: &str, hwnd: isize, force_warp: bool) -> io::Result<Capturer> {
        match backend {
            "gdi" => Ok(Capturer::Gdi(crate::capture_gdi::GdiCapturer::new(hwnd)?)),
            _ => Ok(Capturer::Wgc(
                crate::capture_wgc::WgcCapturer::new_with_warp(hwnd, force_warp)?,
            )),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Capturer::Wgc(_) => "wgc",
            Capturer::Gdi(_) => "gdi",
        }
    }

    pub fn next_frame(&mut self, timeout_ms: u32) -> io::Result<Option<GrabResult>> {
        match self {
            Capturer::Wgc(c) => c.next_frame(timeout_ms),
            Capturer::Gdi(c) => c.next_frame(timeout_ms),
        }
    }

    pub fn set_crop_from_window(&mut self, hwnd: isize) -> io::Result<()> {
        match self {
            Capturer::Wgc(_) => Ok(()),
            Capturer::Gdi(c) => c.set_window(hwnd),
        }
    }

    pub fn last_gdi_error(&self) -> Option<&str> {
        match self {
            Capturer::Gdi(c) => c.last_error.as_deref(),
            _ => None,
        }
    }

    pub fn stale_streak(&self) -> u32 {
        match self {
            Capturer::Gdi(c) => c.stale_streak(),
            _ => 0,
        }
    }
}
