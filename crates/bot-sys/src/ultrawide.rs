//! 超宽屏模拟 + 游戏进程提优先级 + 禁用 Windows MPO（对应 ETK `5.eFootball_launcher_as_ultrawide`）。

use std::process::Command;

/// 超宽屏比例档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectPreset {
    /// 21:9 超宽视野（普通 16:9 屏上下留黑边，球场横向视野更广）
    Ratio21x9,
    /// 32:9 极限超宽视野
    Ratio32x9,
    /// 还原为显示器原生无边框全屏 (16:9)
    Native,
}

impl AspectPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ratio21x9 => "21:9 超宽屏",
            Self::Ratio32x9 => "32:9 极宽屏",
            Self::Native => "恢复原生全屏",
        }
    }
}

/// 对运行中的游戏窗口应用超宽屏尺寸 + 提升进程优先级为 `HIGH_PRIORITY_CLASS`。
pub fn apply_ultrawide(hwnd: isize, preset: AspectPreset) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        if hwnd == 0 {
            return Err("未找到运行中的游戏窗口，请先启动游戏。".into());
        }
        unsafe {
            let h = hwnd as *mut core::ffi::c_void;
            let mon = ffi::MonitorFromWindow(h, 2);
            let mut mi = ffi::MONITORINFO {
                cb_size: std::mem::size_of::<ffi::MONITORINFO>() as u32,
                rc_monitor: ffi::RECT::default(),
                rc_work: ffi::RECT::default(),
                dw_flags: 0,
            };
            if ffi::GetMonitorInfoW(mon, &mut mi) == 0 {
                return Err("获取显示器分辨率失败。".into());
            }
            let mon_w = mi.rc_monitor.right - mi.rc_monitor.left;
            let mon_h = mi.rc_monitor.bottom - mi.rc_monitor.top;

            let target_h = match preset {
                AspectPreset::Ratio21x9 => ((mon_w as f64) * 9.0 / 21.0).round() as i32,
                AspectPreset::Ratio32x9 => ((mon_w as f64) * 9.0 / 32.0).round() as i32,
                AspectPreset::Native => mon_h,
            }
            .clamp(360, mon_h);

            let y = mi.rc_monitor.top + (mon_h - target_h) / 2;

            // 去边框并居中缩放
            let style = ffi::GetWindowLongPtrW(h, -16);
            let stripped = style & !(0x00C0_0000 | 0x0004_0000 | 0x0002_0000 | 0x0001_0000 | 0x0008_0000) as isize;
            ffi::SetWindowLongPtrW(h, -16, stripped);
            ffi::SetWindowPos(
                hwnd,
                -2isize,
                mi.rc_monitor.left,
                y,
                mon_w,
                target_h,
                0x0020 | 0x0040 | 0x0010,
            );

            // 提升游戏进程优先级
            let mut pid: u32 = 0;
            ffi::GetWindowThreadProcessId(hwnd, &mut pid);
            let mut prio_note = "";
            if pid != 0 {
                let proc_h = ffi::OpenProcess(0x0200, 0, pid); // PROCESS_SET_INFORMATION
                if proc_h != 0 {
                    if ffi::SetPriorityClass(proc_h, 0x0000_0080) != 0 {
                        prio_note = " · 已提升进程优先级为高";
                    }
                    ffi::CloseHandle(proc_h);
                }
            }

            Ok(format!(
                "已应用 {}（{mon_w}×{target_h}，垂直居中）{prio_note}。",
                preset.label()
            ))
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, preset);
        Err("仅支持 Windows。".into())
    }
}

/// 查询当前注册表 `HKLM\SOFTWARE\Microsoft\Windows\Dwm\OverlayTestMode` 是否已禁用 MPO。
pub fn is_mpo_disabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        let out = Command::new("reg.exe")
            .args([
                "query",
                r"HKLM\SOFTWARE\Microsoft\Windows\Dwm",
                "/v",
                "OverlayTestMode",
            ])
            .creation_flags(0x0800_0000)
            .output();
        if let Ok(o) = out {
            let s = String::from_utf8_lossy(&o.stdout);
            return o.status.success() && s.contains("0x5");
        }
    }
    false
}

/// 禁用或还原 Windows MPO（减少全屏/无边框掉帧与画面撕裂，重启生效）。
pub fn set_mpo_disabled(disable: bool) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        let args: &[&str] = if disable {
            &[
                "add",
                r"HKLM\SOFTWARE\Microsoft\Windows\Dwm",
                "/v",
                "OverlayTestMode",
                "/t",
                "REG_DWORD",
                "/d",
                "5",
                "/f",
            ]
        } else {
            &[
                "delete",
                r"HKLM\SOFTWARE\Microsoft\Windows\Dwm",
                "/v",
                "OverlayTestMode",
                "/f",
            ]
        };
        let out = Command::new("reg.exe")
            .args(args)
            .creation_flags(0x0800_0000)
            .output()
            .map_err(|e| format!("调用 reg.exe 失败：{e}"))?;
        if out.status.success() || !disable {
            if disable {
                Ok("已写入 OverlayTestMode=5（禁用 MPO），重启系统后生效。".into())
            } else {
                Ok("已还原 Windows 默认 MPO 设置，重启系统后生效。".into())
            }
        } else {
            Err("修改注册表失败（请确认以管理员身份运行）。".into())
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = disable;
        Err("仅支持 Windows。".into())
    }
}

#[cfg(target_os = "windows")]
mod ffi {
    use core::ffi::c_void;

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

    #[link(name = "user32")]
    extern "system" {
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
        pub fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn SetPriorityClass(process: isize, class: u32) -> i32;
        pub fn CloseHandle(handle: isize) -> i32;
    }
}
