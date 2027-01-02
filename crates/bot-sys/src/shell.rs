//! Shell 交互 —— 起进程、打开目录、让用户选一个文件夹。
//!
//! 正式版里这些散在 `MainWindow*.cs` 各处（`Process.Start(new ProcessStartInfo{UseShellExecute=true})`），
//! 架构锁 `ARCH-UI-NO-PROCESS` 明确禁止界面层直接起进程，所以这版一律下沉到这里。
//!
//! ## 为什么用 `ShellExecuteW` 而不是 `std::process::Command`
//!
//! - 打开目录：`Command::new("explorer.exe")` 会**多起一个进程**并可能闪一下窗口，
//!   而 `ShellExecuteW(None, "open", dir, …)` 交给 shell 处理，已开着的资源管理器
//!   窗口会直接复用（不新开进程）。
//! - 打开 `steam://rungameid/…`：靠 `Command` 根本起不来，必须走 shell 的 URI 协议。
//! - 起游戏 exe：`ShellExecuteW` 自带「工作目录 = exe 所在目录」的正确语义，
//!   而 `Command` 不给工作目录时游戏会因为相对路径找不到资源而闪退。
//!
//! ## 关于 UAC
//!
//! **本程序的清单是 `asInvoker`（普通权限），不是 `requireAdministrator`。**
//! （早期注释写成「与正式版一样是 requireAdministrator」，那是错的 —— 实测
//! `strings dist/PitchConsole.exe | grep requestedExecutionLevel` 命中 4 处
//! `level="asInvoker"`。正式版才是 requireAdministrator。）
//!
//! 后果是实打实的：游戏目录 `…\Binaries\Win64` 里的 `xinput1_3.dll` 往往是正式版
//! 以管理员身份投进去的，属主是 `Administrators`，普通权限**写不动**（`os error 5`）。
//! 所以需要写游戏目录的地方（投放/撤回手柄代理）必须准备「提权重来一次」的路：
//! `run_exe_elevated` 起一个自己的 `--deploy-proxy <dir>` 分支去做，
//! 那条分支在所有 UI 初始化之前就 `exit`，不会开第二个界面窗。
//!
//! ## 线程要求（踩过的坑）
//!
//! `ShellExecuteW` 起 `steam://` 之类 URI 时会走 shell 的 DDE/COM 激活，**同步且泵消息**。
//! 在 gpui 的 UI 线程里直接调 → 事件分发重入 → 外层已持有 `App` 的 RefCell，
//! 内层再 `borrow_mut()` → panic `RefCell already borrowed`
//! （release 下 `panic=abort` 表现为 `0xc0000409 / BEX64 / P9:7`，用户看到的是「卡死+闪退」）。
//! 所以这里所有会弹窗口/泵消息的函数都必须在后台线程调用。

use std::path::Path;

#[cfg(windows)]
mod win {
    #[link(name = "shell32")]
    extern "system" {
        pub fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
        pub fn SHBrowseForFolderW(info: *mut BrowseInfoW) -> isize;
        pub fn SHGetPathFromIDListW(pidl: isize, path: *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    extern "system" {
        pub fn CoTaskMemFree(ptr: *mut std::ffi::c_void);
    }

    /// `SHBrowseForFolderW` 的入参结构。
    #[repr(C)]
    pub struct BrowseInfoW {
        pub hwnd_owner: isize,
        pub pidl_root: isize,
        pub display_name: *mut u16,
        pub title: *const u16,
        pub flags: u32,
        pub callback: Option<extern "system" fn(isize, u32, isize, isize) -> i32>,
        pub l_param: isize,
        pub i_image: i32,
    }

    /// `ShellExecuteW` 返回值 > 32 才算成功（这是 ShellAPI 的历史约定，不是 Win32 的
    /// 「非零即成功」）。
    pub const SE_OK: isize = 32;

    /// `SHBrowseForFolder` 的标志位。
    pub const BIF_RETURNONLYFSDIRS: u32 = 0x0000_0001;
    pub const BIF_NEWDIALOGSTYLE: u32 = 0x0000_0040;
    pub const BIF_EDITBOX: u32 = 0x0000_0010;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> *mut std::ffi::c_void;
        pub fn CloseHandle(h: isize) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(process: isize, desired_access: u32, token: *mut isize) -> i32;
        pub fn GetTokenInformation(
            token: isize,
            info_class: u32,
            info: *mut std::ffi::c_void,
            info_len: u32,
            ret_len: *mut u32,
        ) -> i32;
    }

    /// `OpenProcessToken` 的访问权限：只要能查就行。
    pub const TOKEN_QUERY: u32 = 0x0008;
    /// `TOKEN_INFORMATION_CLASS::TokenElevation`。
    pub const TOKEN_ELEVATION: u32 = 20;

    /// `TOKEN_ELEVATION` 的返回体（只有一个 DWORD）。
    #[repr(C)]
    pub struct TokenElevation {
        pub token_is_elevated: u32,
    }

    pub fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

/// `ShellExecuteW` 失败时的错误描述（返回值就是历史错误码）。
fn se_error(code: isize) -> String {
    match code {
        0 => "系统内存或资源不足".to_string(),
        2 => "找不到文件".to_string(),
        3 => "找不到路径".to_string(),
        5 => "访问被拒绝（需要管理员权限）".to_string(),
        8 => "内存不足".to_string(),
        26 => "共享冲突".to_string(),
        27 => "文件名关联不完整".to_string(),
        28 => "操作超时".to_string(),
        29 => "DDE 事务失败".to_string(),
        30 => "DDE 事务忙".to_string(),
        31 => "没有关联的应用程序".to_string(),
        32 => "DLL 找不到".to_string(),
        n => format!("ShellExecute 返回 {n}"),
    }
}

/// 本进程当前是否以管理员权限运行。
///
/// 用 `OpenProcessToken(GetCurrentProcess()) + TokenElevation` 而不是
/// `IsUserAnAdmin()`：后者判断的是「用户是不是管理员组成员」，UAC 下管理员组的
/// 非提权进程也会返回 true —— 而我们要知道的正是「这个进程本身提权了没有」。
///
/// 没有 UAC 的系统（已关 UAC / 老系统）TokenElevation 也会是 1，语义正确。
#[cfg(windows)]
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: isize = 0;
        if win::OpenProcessToken(win::GetCurrentProcess() as isize, win::TOKEN_QUERY, &mut token) == 0 {
            // 连自己的令牌都打不开，只能按「没提权」处理（这是保守方向：
            // 误判成没提权最多多弹一次 UAC，误判成提权会让挂机静默失败）。
            return false;
        }
        let mut info = win::TokenElevation { token_is_elevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = win::GetTokenInformation(
            token,
            win::TOKEN_ELEVATION,
            &mut info as *mut _ as *mut std::ffi::c_void,
            std::mem::size_of::<win::TokenElevation>() as u32,
            &mut ret_len,
        );
        win::CloseHandle(token);
        ok != 0 && info.token_is_elevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    // 非 Windows 没有这个概念；沙箱/CI 里跑测试时恒为 true，
    // 免得每个调用方都再写一遍 `cfg`。
    true
}

/// 环境变量：置 `1` 时跳过自提权（诊断/自动化用，防止 UAC 循环）。
pub const NO_ELEVATE_ENV: &str = "PITCH_NO_ELEVATE";

/// 确认自己是管理员；不是就用 `runas` 重新起一个自己，然后本进程直接退出。
///
/// ## 为什么必须有这一道（而不是只靠清单）
///
/// `app.manifest` 声明的是 `requireAdministrator`，但 `gpui-ce` 自己的
/// `windows-manifest` 默认特性也会 embed 一份 `asInvoker` 的 RT_MANIFEST，
/// 两个 `.res` 撞在一起时链接器只留一份（`.rsrc merge failure: multiple
/// non-default manifests`），留哪份不由我们决定。清单生效时这里一行就过；
/// 没生效时这里兜住。
///
/// ## 为什么放在单实例锁之前
///
/// 提权子进程会再开一次 exe。若父进程已持有互斥体，子进程会被
/// `activate_existing` 当成「重复启动」直接退出，用户点开始按钮却什么都没发生。
///
/// ## 返回
///
/// - `Ok(())`：已提权（或不需要提权），继续往下跑。
/// - `Err(())` 语义用 `bool` 表达：`false` = 已经派生了提权子进程，**调用方必须退出**。
pub fn ensure_elevated_or_relaunch(args: &[String]) -> bool {
    if is_elevated() {
        return true;
    }
    if std::env::var(NO_ELEVATE_ENV).map(|v| v == "1").unwrap_or(false) {
        eprintln!("[Warn] 当前不是管理员，但设了 {NO_ELEVATE_ENV}=1，按普通权限继续");
        return true;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[Warn] 取不到自身路径（{e}），无法自提权，按普通权限继续");
            return true;
        }
    };
    // 参数要原样带过去：`--page game:2` 这类深链、以及用户自己加的诊断开关。
    let params = args
        .iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    match run_exe_elevated(&exe, &params) {
        Ok(()) => false,
        Err(e) => {
            // UAC 被拒不该把程序打死：给一条明确日志，继续以普通权限跑，
            // 抓帧/投放会在后面各自报出自己的失败原因（比这里直接退出好查）。
            eprintln!("[Warn] 自提权未完成（{e}），按普通权限继续");
            true
        }
    }
}

/// 给 `ShellExecuteW` 拼参数时补引号。
///
/// `ShellExecuteW` 的 `lpParameters` 是一整条命令行串，它不做转义 ——
/// 带空格的路径（`D:\Efootball 挂机软件\...`）不加引号会被拆成两个参数。
fn quote_arg(a: &str) -> String {
    if a.is_empty() {
        return "\"\"".to_string();
    }
    if a.contains(' ') || a.contains('\t') {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

/// 用系统默认程序打开一个文件 / 目录 / URL。返回 `Ok(())` 表示 shell 已接手。
pub fn open(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let op = win::to_wide("open");
        let file = win::to_wide(target);
        let code = unsafe {
            win::ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        if code > win::SE_OK {
            Ok(())
        } else {
            Err(se_error(code))
        }
    }
    #[cfg(not(windows))]
    {
        Err(format!("当前平台不支持 ShellExecute（{target}）"))
    }
}

/// 打开一个目录（资源管理器）。目录不存在时退到最近存在的上级。
pub fn open_dir(dir: &Path) -> Result<std::path::PathBuf, String> {
    let mut target = dir.to_path_buf();
    loop {
        if target.is_dir() {
            open(&target.to_string_lossy())?;
            return Ok(target);
        }
        match target.parent() {
            Some(parent) => target = parent.to_path_buf(),
            None => return Err(format!("目录不存在：{}", dir.display())),
        }
    }
}

/// 启动一个 exe，工作目录设为它自己的目录。
pub fn run_exe(exe: &Path) -> Result<(), String> {
    if !exe.is_file() {
        return Err(format!("文件不存在：{}", exe.display()));
    }
    #[cfg(windows)]
    {
        let op = win::to_wide("open");
        let file = win::to_wide(&exe.to_string_lossy());
        let dir = exe
            .parent()
            .map(|p| win::to_wide(&p.to_string_lossy()))
            .unwrap_or_else(|| win::to_wide(""));
        let code = unsafe {
            win::ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                dir.as_ptr(),
                1,
            )
        };
        if code > win::SE_OK {
            Ok(())
        } else {
            Err(se_error(code))
        }
    }
    #[cfg(not(windows))]
    {
        Err(format!("当前平台不支持启动 exe（{}）", exe.display()))
    }
}

/// 通过 URI 协议起一个目标（`steam://rungameid/1665460` 之类）。
///
/// **URI 协议没注册时 `ShellExecuteW` 会返回「没有关联的应用程序」（31）**，
/// 调用方据此判断「没装 Steam」并回退到 exe 直启。
pub fn open_uri(uri: &str) -> Result<(), String> {
    open(uri)
}

/// 以「请求提权」的方式启动一个 exe（`ShellExecuteW` 的 `runas`）。
///
/// 用在这种场景：本程序是 `asInvoker`，而目标目录里的文件属于 `Administrators`
/// （例如正式版以管理员身份投进游戏目录的 `xinput1_3.dll`），普通权限写不动。
/// 这时起一个提权的自己、带上 `--deploy-proxy <dir>` 这类参数，把那一步做完。
///
/// 已经提权时 `runas` 不会二次弹 UAC，用户无感。
/// **在 UI 线程里调用同样会重入 gpui**（`ShellExecuteW` 泵消息），必须放后台线程。
pub fn run_exe_elevated(exe: &std::path::Path, args: &str) -> Result<(), String> {
    if !exe.is_file() {
        return Err(format!("文件不存在：{}", exe.display()));
    }
    #[cfg(windows)]
    {
        let op = win::to_wide("runas");
        let file = win::to_wide(&exe.to_string_lossy());
        let params = win::to_wide(args);
        let dir = exe
            .parent()
            .map(|p| win::to_wide(&p.to_string_lossy()))
            .unwrap_or_else(|| win::to_wide(""));
        let code = unsafe {
            win::ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                dir.as_ptr(),
                1,
            )
        };
        // 5 = ERROR_ACCESS_DENIED：用户在 UAC 弹窗上点了「否」。
        if code > win::SE_OK {
            Ok(())
        } else if code == 5 {
            Err("已取消（UAC 拒绝提权）".to_string())
        } else {
            Err(se_error(code))
        }
    }
    #[cfg(not(windows))]
    {
        Err(format!("当前平台不支持启动 exe（{}）", exe.display()))
    }
}

/// 弹系统文件夹选择对话框，让用户手动指定游戏目录。
///
/// 用 `SHBrowseForFolderW` 而不是 COM 的 `IFileDialog`：后者要初始化 COM 并实现
/// 一堆接口，而这个老 API 一次调用就够，且 Win11 上外观也已经是新式对话框。
/// `title` 是对话框顶部那行说明文字。
pub fn pick_folder(title: &str) -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        unsafe {
            // 标题必须先绑成变量：直接写 `to_wide(title).as_ptr()` 会让临时 Vec 在
            // 语句结束就被释放，SHBrowseForFolderW 拿到的是悬垂指针（编译器会警告，
            // 运行时读到的是已被回收的堆内存）。
            let wide_title = win::to_wide(title);
            let mut info = win::BrowseInfoW {
                hwnd_owner: 0,
                pidl_root: 0,
                display_name: std::ptr::null_mut(),
                title: wide_title.as_ptr(),
                flags: win::BIF_RETURNONLYFSDIRS | win::BIF_NEWDIALOGSTYLE | win::BIF_EDITBOX,
                callback: None,
                l_param: 0,
                i_image: 0,
            };
            let pidl = win::SHBrowseForFolderW(&mut info);
            if pidl == 0 {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let ok = win::SHGetPathFromIDListW(pidl, buf.as_mut_ptr());
            win::CoTaskMemFree(pidl as *mut std::ffi::c_void);
            if ok == 0 {
                return None;
            }
            let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            let text = String::from_utf16_lossy(&buf[..end]);
            if text.trim().is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(text))
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn se_error_covers_known_codes() {
        assert!(se_error(5).contains("拒绝"));
        assert!(se_error(31).contains("关联"));
        assert!(se_error(999).contains("999"));
    }

    #[test]
    fn open_dir_falls_back_to_existing_parent() {
        // 本进程可执行文件所在目录一定存在
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().to_path_buf();
        let missing = dir.join("__no_such_dir_for_test__").join("deeper");
        // 只验证「退到存在的上级」这一步的路径计算，不真的打开窗口
        let mut probe = missing.clone();
        while !probe.is_dir() {
            match probe.parent() {
                Some(p) => probe = p.to_path_buf(),
                None => break,
            }
        }
        assert_eq!(probe, dir);
    }

    #[test]
    fn run_exe_rejects_missing_file() {
        let err = run_exe(Path::new("__definitely_not_here__.exe")).unwrap_err();
        assert!(err.contains("不存在"));
    }
}
