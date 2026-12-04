//! 孤儿进程清理：父进程已经死了的子进程。
//!
//! ## 为什么需要
//!
//! [`crate::jobguard`] 只能守住**以后**起的子进程（作业成员身份由父进程继承）。
//! 但用户机器上可能已经躺着上一版留下的孤儿 —— 2026-12-01 那次
//! 「软件没开，游戏还在被接管」里就有一个 `vision-svc.exe` 在后台抓帧。
//!
//! `vision-svc.exe` 是内嵌的预编译产物，它自己不检查父进程，
//! 于是父进程被任务管理器结束后，它就一直在那儿把显存和 CPU 占着，
//! 还可能往共享内存帧环里写（用户看到「预览还能开」）。
//!
//! ## 判定条件（保守，宁可漏杀不可误杀）
//!
//! 只杀**同时满足**这三条的进程：
//!
//! 1. 映像名精确等于给定名字（`vision-svc.exe`）；
//! 2. 有父 pid，且 `OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject(0)`
//!    证明父进程**已经退出**（不是「打不开」——权限不足不等于死了）；
//! 3. 父进程不是本进程（本进程的子进程由作业守护负责）。
//!
//! 打不开目标进程句柄（`access denied`）时不杀：那可能是别人的管理员进程，
//! 误杀比漏杀代价高得多。

/// 一条进程信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
}

/// 被杀掉的孤儿。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Killed {
    pub pid: u32,
    pub ppid: u32,
}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        pub fn Process32FirstW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        pub fn Process32NextW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
        pub fn TerminateProcess(handle: isize, code: u32) -> i32;
        pub fn CloseHandle(handle: isize) -> i32;
        pub fn GetCurrentProcessId() -> u32;
    }

    /// `PROCESSENTRY32W`
    #[repr(C)]
    pub struct ProcessEntry32W {
        pub dw_size: u32,
        pub cnt_usage: u32,
        pub th32_process_id: u32,
        pub th32_default_heap_id: usize,
        pub th32_module_id: u32,
        pub cnt_threads: u32,
        pub th32_parent_process_id: u32,
        pub pc_pri_class_base: i32,
        pub dw_flags: u32,
        pub sz_exe_file: [u16; 260],
    }

    impl Default for ProcessEntry32W {
        fn default() -> Self {
            Self {
                dw_size: std::mem::size_of::<Self>() as u32,
                cnt_usage: 0,
                th32_process_id: 0,
                th32_default_heap_id: 0,
                th32_module_id: 0,
                cnt_threads: 0,
                th32_parent_process_id: 0,
                pc_pri_class_base: 0,
                dw_flags: 0,
                sz_exe_file: [0; 260],
            }
        }
    }

    pub const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    pub const SYNCHRONIZE: u32 = 0x0010_0000;
    pub const PROCESS_TERMINATE: u32 = 0x0001;
    pub const WAIT_OBJECT_0: u32 = 0;
    pub const WAIT_TIMEOUT: u32 = 258;
}

/// 列出所有进程（pid + ppid + 映像名）。
#[cfg(windows)]
pub fn list() -> Vec<(ProcInfo, String)> {
    let mut out = Vec::new();
    unsafe {
        let snap = win::CreateToolhelp32Snapshot(win::TH32CS_SNAPPROCESS, 0);
        if snap == -1 || snap == 0 {
            return out;
        }
        let mut e = win::ProcessEntry32W::default();
        if win::Process32FirstW(snap, &mut e) != 0 {
            loop {
                let name = String::from_utf16_lossy(
                    &e.sz_exe_file[..e
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(e.sz_exe_file.len())],
                );
                out.push((
                    ProcInfo {
                        pid: e.th32_process_id,
                        ppid: e.th32_parent_process_id,
                    },
                    name,
                ));
                e.dw_size = std::mem::size_of::<win::ProcessEntry32W>() as u32;
                if win::Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        win::CloseHandle(snap);
    }
    out
}

#[cfg(not(windows))]
pub fn list() -> Vec<(ProcInfo, String)> {
    Vec::new()
}

/// 父进程是否**确定**已经退出。
///
/// 注意区分三种结果：`Some(true)` = 已退出；`Some(false)` = 还活着；
/// `None` = 打不开句柄，无法判断（调用方应按「活着」处理，不杀）。
#[cfg(windows)]
pub fn parent_exited(ppid: u32) -> Option<bool> {
    if ppid == 0 {
        return Some(true);
    }
    unsafe {
        let h = win::OpenProcess(win::SYNCHRONIZE, 0, ppid);
        if h == 0 {
            return None;
        }
        let r = win::WaitForSingleObject(h, 0);
        win::CloseHandle(h);
        match r {
            win::WAIT_OBJECT_0 => Some(true),
            win::WAIT_TIMEOUT => Some(false),
            _ => None,
        }
    }
}

#[cfg(not(windows))]
pub fn parent_exited(_ppid: u32) -> Option<bool> {
    None
}

/// 杀掉映像名为 `image_name`、且父进程已退出的进程。返回实际杀掉的。
///
/// `image_name` 大小写不敏感（`Process32FirstW` 给的大小写不固定）。
pub fn kill_orphans_named(image_name: &str) -> Vec<Killed> {
    let me = unsafe {
        #[cfg(windows)]
        {
            win::GetCurrentProcessId()
        }
        #[cfg(not(windows))]
        {
            0
        }
    };
    let want = image_name.to_ascii_lowercase();
    let mut killed = Vec::new();
    for (info, name) in list() {
        if name.to_ascii_lowercase() != want {
            continue;
        }
        if info.pid == me || info.ppid == me {
            // 自己、以及自己的直接子进程都不归这里管（子进程由作业守护负责，
            // 主动杀掉会让正常运行中的视觉服务消失）。
            continue;
        }
        if parent_exited(info.ppid) != Some(true) {
            continue;
        }
        if kill_pid(info.pid) {
            killed.push(Killed {
                pid: info.pid,
                ppid: info.ppid,
            });
        }
    }
    killed
}

/// 按 pid 强杀。成功返回 true。
#[cfg(windows)]
pub fn kill_pid(pid: u32) -> bool {
    unsafe {
        let h = win::OpenProcess(win::PROCESS_TERMINATE, 0, pid);
        if h == 0 {
            return false;
        }
        let ok = win::TerminateProcess(h, 1) != 0;
        win::CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
pub fn kill_pid(_pid: u32) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn list_contains_current_process() {
        let me = std::process::id();
        let all = list();
        assert!(!all.is_empty(), "进程列表不该为空");
        assert!(
            all.iter().any(|(p, _)| p.pid == me),
            "列表里必须有当前进程（pid={me}）"
        );
    }

    #[test]
    fn dead_pid_parent_is_exited() {
        // 一个必然不存在的 pid：系统不会复用这么高的号段来当我们父进程。
        assert_eq!(parent_exited(0xFFFF_FFF0), None, "打不开应返回 None 而不是误判死亡");
        assert_eq!(parent_exited(0), Some(true), "ppid=0（System）视为已退出");
    }

    #[test]
    fn kill_nonexistent_image_is_noop() {
        let r = kill_orphans_named("definitely-not-a-real-image-9f3a.exe");
        assert!(r.is_empty());
    }
}
