//! bot-capture —— 屏幕抓帧（DXGI Desktop Duplication / WGC / GDI 兜底）。
//!
//! 这三个文件是从本仓库 git HEAD 的 `rust/vision-svc` 恢复的**实测可用**实现，
//! 不是重写的：DXGI 515 行、WGC 270 行都是跑过实机的（见
//! `docs/PERF-TUNING.md` 的实测口径）。C# 侧 `Core/Capture` 2050 行与本层同源算法。
//!
//! 对外只暴露 [`Capturer`]：按 `backend` 字符串选后端，`next_frame(timeout)` 取一帧 BGRA。

#[cfg(windows)]
mod backend_memory;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod capture_gdi;
#[cfg(windows)]
mod capture_wgc;
#[cfg(windows)]
mod imgio;

#[cfg(windows)]
pub use backend_memory::{
    load as load_backend_memory, note_hit as note_backend_hit, now_secs as backend_now_secs,
    save as save_backend_memory, should_reprobe as backend_should_reprobe, CaptureBackendKind,
    Entry as BackendMemoryEntry, MAX_HITS as BACKEND_MAX_HITS,
    REPROBE_AFTER_SECS as BACKEND_REPROBE_AFTER_SECS,
};
#[cfg(windows)]
pub use capture::{desktop_size, list_outputs, mostly_black, Capturer, DxgiCapturer, GrabResult};
#[cfg(windows)]
pub use capture_gdi::GdiCapturer;
#[cfg(windows)]
pub use capture_wgc::WgcCapturer;
#[cfg(windows)]
pub use imgio::load_png_bgra;

/// 一帧抓取结果的最小索引描述（跨平台占位，Windows 下由 `GrabResult` 实现）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
}

/// 后端名（写日志/落配置用）。
pub const BACKENDS: [&str; 3] = ["dxgi", "wgc", "gdi"];

#[cfg(not(windows))]
pub struct Capturer;

#[cfg(not(windows))]
impl Capturer {
    pub fn new(_backend: &str, _hwnd: isize) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "抓帧只在 Windows 上可用",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backends_listed() {
        assert_eq!(BACKENDS.len(), 3);
        assert!(BACKENDS.contains(&"wgc"));
        assert!(BACKENDS.contains(&"gdi"));
    }

    /// `"gdi"` 曾经静默落进 `_` 自动分支变成 DXGI —— 用户选了兜底后端，
    /// 实际跑的却是主后端，`backend_name()` 还理直气壮写 `dxgi`。
    #[cfg(windows)]
    #[test]
    fn gdi_backend_is_not_silently_turned_into_dxgi() {
        // 句柄无效时 GDI 应当自己报错，而不是被替换成别的后端。
        let e = match Capturer::new("gdi", 0x10) {
            Ok(c) => panic!("无效窗口句柄不该造出 {:?} 后端", c.backend_name()),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("句柄") || e.contains("失效"), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn auto_fallback_still_works_for_unknown_names() {
        // 未知名字（含旧配置里的空串）继续走自动协商，别把兼容性搞坏。
        // DXGI 在无桌面会话的测试环境下可能失败，这里只要求「不是 gdi」。
        match Capturer::new("totally-unknown", 0) {
            Ok(c) => assert_ne!(c.backend_name(), "gdi"),
            Err(_) => {} // 无桌面会话时允许失败
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_reports_unsupported() {
        assert!(Capturer::new("wgc", 0).is_err());
    }
}
