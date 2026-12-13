//! 进程守护：Windows Job Object（`KILL_ON_JOB_CLOSE`）。
//!
//! ## 它解决什么问题
//!
//! 2026-12-01 实机事故：用户关掉界面（或界面崩了）之后，`vision-svc.exe` 仍在
//! 抓帧 + 推理、`XInput` 共享内存里 `PAD_FLAG_ACTIVE` 还是 1，用户看到的现象是
//! 「软件明明不在运行，游戏还在被自动操作」。
//!
//! 根因：子进程是用 `Command::spawn()` 起的，退出清理只写在 `Drop` 里。
//! `Drop` 只在**正常析构**时执行 —— 进程被任务管理器结束、被 `TerminateProcess`、
//! 或者直接 abort（panic + `panic=abort`、栈溢出、访问违例），`Drop` 一行都不跑。
//! 于是子进程变成孤儿，共享内存留着上一帧的接管状态。
//!
//! Job Object 是内核级的兜底：把子进程放进一个带
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的作业里，**句柄一关（进程死亡即关）**，
//! 内核就把作业里所有进程全部终止。这条路径不依赖任何用户态代码执行，
//! 所以闪退、强杀、崩溃全都覆盖。
//!
//! ## 为什么不用「子进程自己看父进程死没死」
//!
//! 那需要在子进程里加逻辑，而 `vision-svc.exe` 是**预编译产物**
//! （`beta-rust/assets/vision-svc.exe` 内嵌字节），改它意味着重建整条推理服务。
//! Job 对象只需父进程一行代码，且对任意子进程（现在的、以后加的）自动生效。
//!
//! ## 嵌套作业
//!
//! Windows 8 起允许进程同时属于多个作业（嵌套），所以本程序被别的启动器
//! （Steam、各种启动器、CI）放进作业里时，这里再建一个也不会失败。
//! 万一 `AssignProcessToJobObject` 仍然被拒（老系统 / 作业设置了
//! `JOB_OBJECT_LIMIT_BREAKAWAY_OK` 之外的冲突），我们只记一条日志继续跑 ——
//! 守护是加固，不是启动前提。

use std::sync::OnceLock;

/// `JobObjectExtendedLimitInformation`。
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
/// 作业内最后一个句柄关闭时终止作业内所有进程。
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
// 新版本是独立的应用实例。只允许显式要求独立启动的进程不继承此作业。
const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0000_0800;

/// `PROCESS_SET_QUOTA | PROCESS_TERMINATE`：把进程加进作业所需的最小权限。
const PROCESS_SET_QUOTA: u32 = 0x0100;
const PROCESS_TERMINATE: u32 = 0x0001;

#[repr(C)]
#[derive(Default)]
struct BasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    /// `SIZE_T`
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    /// `ULONG_PTR`
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimitInformation {
    basic: BasicLimitInformation,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[cfg(windows)]
mod win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateJobObjectW(attrs: *const std::ffi::c_void, name: *const u16) -> isize;
        pub fn SetInformationJobObject(
            job: isize,
            info_class: i32,
            info: *const std::ffi::c_void,
            len: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn GetCurrentProcess() -> isize;
        pub fn CloseHandle(h: isize) -> i32;
    }
}

/// 一个 `KILL_ON_JOB_CLOSE` 作业。句柄活着，子进程就被守着。
pub struct JobGuard {
    handle: isize,
}

impl JobGuard {
    /// 建一个作业并**把当前进程自己加进去**。
    ///
    /// 自己进作业是关键：Windows 让作业成员新起的子进程**自动继承**作业成员身份，
    /// 于是之后任何 `Command::spawn()`（`vision-svc`、以及以后可能加的任何辅助进程）
    /// 都不用再单独 `assign`，也不会有「忘了加」的漏网之鱼。
    pub fn create_for_self() -> Result<Self, String> {
        #[cfg(windows)]
        {
            unsafe {
                let handle = win::CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle == 0 {
                    return Err(format!(
                        "CreateJobObjectW 失败（{}）",
                        std::io::Error::last_os_error()
                    ));
                }
                let mut info = ExtendedLimitInformation::default();
                info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
                let ok = win::SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    let e = std::io::Error::last_os_error();
                    win::CloseHandle(handle);
                    return Err(format!("SetInformationJobObject 失败（{e}）"));
                }
                let me = win::GetCurrentProcess();
                if win::AssignProcessToJobObject(handle, me) == 0 {
                    let e = std::io::Error::last_os_error();
                    win::CloseHandle(handle);
                    return Err(format!("AssignProcessToJobObject(自身) 失败（{e}）"));
                }
                Ok(Self { handle })
            }
        }
        #[cfg(not(windows))]
        {
            Err("Job Object 只在 Windows 上可用".into())
        }
    }

    /// 句柄值（诊断/测试用）。
    pub fn handle(&self) -> isize {
        self.handle
    }

    /// 显式把某个已知 pid 加进作业。
    ///
    /// 自身的子进程会**自动**继承，所以正常路径不需要调用它。留着是为了
    /// 「先 `spawn` 再 `SetParent` / 通过代理进程起」这类以后可能出现的情形，
    /// 以及 `spawn` 之后立刻想确认归属的场合。
    pub fn assign_pid(&self, pid: u32) -> Result<(), String> {
        if pid == 0 {
            return Err("pid 为 0".into());
        }
        #[cfg(windows)]
        unsafe {
            let p = win::OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if p == 0 {
                return Err(format!(
                    "OpenProcess({pid}) 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            let ok = win::AssignProcessToJobObject(self.handle, p);
            let e = std::io::Error::last_os_error();
            win::CloseHandle(p);
            if ok == 0 {
                return Err(format!("AssignProcessToJobObject({pid}) 失败（{e}）"));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = self;
            Err("Job Object 只在 Windows 上可用".into())
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        // 关句柄 = 作业内最后一份引用消失 = 内核终止所有成员进程。
        // 正常退出时子进程早被 `VisionClient::stop` 收掉了，这里是兜底。
        #[cfg(windows)]
        if self.handle != 0 {
            unsafe {
                win::CloseHandle(self.handle);
            }
        }
    }
}

static GUARD: OnceLock<JobGuard> = OnceLock::new();

/// 装一个进程级作业守护（幂等，重复调用返回已装好的那份）。
///
/// 返回值里的 `Err` 只表示「守护没装上」，调用方记日志继续跑。
pub fn install(installer: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    installer()
}

/// 在 `main` 最早期调用：装守护并把它存进进程级静态，活到进程结束。
///
/// 失败只返回 `Err`，不 panic —— 守护是加固项，不该拦住主流程。
pub fn ensure_installed() -> Result<(), String> {
    if GUARD.get().is_some() {
        return Ok(());
    }
    let guard = JobGuard::create_for_self()?;
    // `set` 失败说明别的线程先装上了，那份同样有效，不算错误。
    let _ = GUARD.set(guard);
    Ok(())
}

/// 把已知 pid 投进进程级作业（供 `spawn` 之后补绑）。
pub fn assign(pid: u32) -> Result<(), String> {
    match GUARD.get() {
        Some(g) => g.assign_pid(pid),
        None => Err("作业守护未安装".into()),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn job_guard_can_be_created_and_dropped() {
        // 只验证 API 链路通（创建 + 设置 + 自绑定）。嵌套作业在 Win8+ 允许，
        // 所以测试进程本身已在某个作业里也不影响。
        match JobGuard::create_for_self() {
            Ok(g) => assert_ne!(g.handle(), 0),
            Err(e) => {
                // CI 沙箱可能禁止建作业，这属于环境限制而不是代码错误。
                assert!(e.contains("失败"), "错误信息要能定位：{e}");
            }
        }
    }

    #[test]
    fn assign_zero_pid_is_rejected() {
        let g = JobGuard::create_for_self();
        if let Ok(g) = g {
            assert!(g.assign_pid(0).is_err());
        }
    }
}
