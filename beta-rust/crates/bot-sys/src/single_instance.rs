//! 单实例锁 —— 保证本程序同一时刻只有一个界面在跑。
//!
//! ## 为什么必须做
//!
//! 这程序会**接管手柄**（禁用真实手柄 + 创建 ViGEm 虚拟手柄），还会把游戏窗口
//! 移出屏幕。两份同时跑会互相打架：
//!
//! - 第二份启动时把第一份已经禁用的手柄再禁一次，记录被覆盖；
//! - 第一份退出时 `restore_all` 只恢复它自己记的那批，第二份记的那批留在禁用态
//!   → 用户的手柄彻底用不了，且重启程序也救不回来（记录已被覆盖）；
//! - 两份同时往同一个 `config.json` 写，配置会互相冲掉。
//!
//! 所以「只能开一个」不是体验问题，是数据安全和设备安全的问题。
//!
//! ## 怎么做的
//!
//! 命名互斥体（`CreateMutexW`）+ `ERROR_ALREADY_EXISTS`。用 `Local\` 前缀而不是
//! `Global\`：`Global\` 需要额外权限，而本程序的两次启动必然在同一个登录会话里，
//! `Local\` 已经足够，也不会因为权限不足静默失败。
//!
//! 撞锁时不是简单退出，而是**把已有窗口叫到前台**——用户双击图标的本意是
//! 「我要用这个程序」，那已经开着的那个就是他要的。叫不起来（窗口被隐藏/最小化
//! 到托盘以外的异常态）也直接退出，不要弹第二个空窗口。

/// 互斥体名字。带上程序标识，避免和别的软件撞名。
pub const MUTEX_NAME: &str = "Local\\eFootball-Bot-Rust-single-instance";

/// 已持有的单实例锁。
///
/// 掉落即释放（`Drop` 里 `CloseHandle`）。因为持有者通常是 `main` 的整个生命周期，
/// 实际上等价于「进程活着就占着」。
pub struct SingleInstance {
    handle: isize,
}

impl SingleInstance {
    /// 句柄值（0 表示无效）。给测试与诊断用。
    pub fn handle(&self) -> isize {
        self.handle
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.handle != 0 {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(handle: isize) -> i32;
            }
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

/// 尝试拿锁。成功返回 `Ok`，已有实例在跑返回 `Err`。
#[cfg(windows)]
pub fn acquire(name: &str) -> Result<SingleInstance, String> {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const MUTEX_ALL_ACCESS: u32 = 0x001F_0001;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *mut u8, initial_owner: i32, name: *const u16) -> isize;
        fn GetLastError() -> u32;
        fn SetLastError(code: u32);
        fn CloseHandle(handle: isize) -> i32;
    }

    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0);

    unsafe {
        // 上一次成功调用留下的 GetLastError 会让下面的判断假阳性，先清掉。
        SetLastError(0);
        let handle = CreateMutexW(std::ptr::null_mut(), 0, wide.as_ptr());
        let err = GetLastError();
        let _ = (SYNCHRONIZE, MUTEX_ALL_ACCESS); // 仅作文档用途，CreateMutexW 用默认访问权

        if handle == 0 {
            return Err(format!("CreateMutexW 失败（GetLastError={err}）"));
        }
        if err == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return Err("已有实例在运行".into());
        }
        Ok(SingleInstance { handle })
    }
}

/// 非 Windows 平台不做限制（本程序只在 Windows 上跑，这里只为编译通过）。
#[cfg(not(windows))]
pub fn acquire(_name: &str) -> Result<SingleInstance, String> {
    Ok(SingleInstance { handle: 0 })
}

/// 把已经开着的那一份叫到前台。
///
/// `title_markers` 是本程序窗口标题里必然出现的片段（用于认出「自己」）。
/// 返回是否真的找到并唤起了窗口。
#[cfg(windows)]
pub fn activate_existing(title_markers: &[&str]) -> bool {
    const SW_RESTORE: i32 = 9;

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowTextLengthW(hwnd: isize) -> i32;
        fn GetWindowTextW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
    }

    struct Ctx {
        markers: Vec<Vec<u16>>,
        found: isize,
    }

    extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut Ctx);
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 || len > 512 {
                return 1; // 继续
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
            if got <= 0 {
                return 1;
            }
            buf.truncate(got as usize);

            let hit = ctx.markers.iter().any(|m| {
                let ml = m.len();
                if ml == 0 || buf.len() < ml {
                    return false;
                }
                buf.windows(ml).any(|w| w == m.as_slice())
            });
            if !hit {
                return 1;
            }

            // 过滤掉尺寸异常的小窗（隐藏的宿主窗口、提示窗等）
            let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut r) == 0 {
                return 1;
            }
            if r.right - r.left < 600 || r.bottom - r.top < 400 {
                return 1;
            }

            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
            ctx.found = hwnd;
            0 // 找到就停
        }
    }

    let markers: Vec<Vec<u16>> = title_markers
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.encode_utf16().collect())
        .collect();
    if markers.is_empty() {
        return false;
    }

    let mut ctx = Ctx { markers, found: 0 };
    unsafe {
        EnumWindows(enum_proc, &mut ctx as *mut Ctx as isize);
        let _ = IsWindowVisible; // 保留 extern 声明：某些窗口需要先判可见性，见上
    }
    ctx.found != 0
}

/// 非 Windows 平台：什么都不做。
#[cfg(not(windows))]
pub fn activate_existing(_title_markers: &[&str]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_name_is_under_local_namespace() {
        // `Global\` 要额外权限，撞权限时 CreateMutexW 会失败 → 单实例保护直接失效。
        assert!(MUTEX_NAME.starts_with("Local\\"));
        assert!(MUTEX_NAME.contains("eFootball"));
    }

    #[cfg(windows)]
    #[test]
    fn second_acquire_in_same_process_is_rejected() {
        // 同一进程重复 CreateMutexW 同名对象也会返回 ERROR_ALREADY_EXISTS，
        // 这正是「第二份进程」在系统层面的等价行为，可以直接在单测里验证。
        let name = "Local\\eFootball-Bot-Rust-test-mutex-1";
        let first = acquire(name).expect("第一次应当拿到锁");
        assert!(first.handle() != 0);
        assert!(acquire(name).is_err(), "同名第二次必须被拒");
        drop(first);
    }

    #[test]
    fn empty_markers_never_activate() {
        assert!(!activate_existing(&[]));
    }
}
