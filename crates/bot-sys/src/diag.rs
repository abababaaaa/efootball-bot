//! 一键诊断报告（对齐正式版 `Core/System/DiagReporter.cs` 的采集项）。
//!
//! 定位：用户反馈「挂机不动 / 抓不到画面 / 手柄没反应」时，让他点一下按钮，
//! 把系统信息、驱动状态、日志、配置打包成一个 zip 发过来。全部只读，
//! 除了自己的输出目录外不改系统任何东西。
//!
//! 与正式版的差异（如实标注，不假装等价）：
//!  - 不跑 `dxdiag`（它要单独起进程写文件、最慢一步，且 Rust 版暂时用不上显卡细节）；
//!  - 不解析崩溃 dump（Rust 侧没有 ClrMD 等价物，`.dmp` 只按原样打包）；
//!  - 事件日志用 `wevtutil` 取，比 PowerShell 的 `Get-WinEvent` 快，但输出是英文 XML 片段。

use crate::{exec, filelog, zipw};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 当前进程的工作集和峰值工作集，单位为 MiB。
#[cfg(windows)]
pub fn process_memory_mb() -> Option<(f64, f64)> {
    use std::ffi::c_void;
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        // 分页池、非分页池、页面文件各有两个 SIZE_T 计数器。
        remaining: [usize; 6],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
    }
    #[link(name = "psapi")]
    extern "system" {
        fn GetProcessMemoryInfo(process: *mut c_void, out: *mut ProcessMemoryCounters, cb: u32) -> i32;
    }
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    let mut counters = ProcessMemoryCounters { cb, ..Default::default() };
    // 当前进程伪句柄无需关闭，输出缓冲区在调用期间有效。
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb) };
    const MB: f64 = 1024.0 * 1024.0;
    (ok != 0).then_some((
        counters.working_set_size as f64 / MB,
        counters.peak_working_set_size as f64 / MB,
    ))
}

#[cfg(not(windows))]
pub fn process_memory_mb() -> Option<(f64, f64)> {
    None
}

#[cfg(all(test, windows))]
#[test]
fn current_memory_is_within_peak() {
    let (current, peak) = process_memory_mb().unwrap();
    assert!(current > 0.0 && peak >= current);
}

/// 采集进度回调（给界面写状态行）。参数是当前步骤文案。
pub type Progress<'a> = &'a mut dyn FnMut(&str);

/// 采集结果。
pub struct Report {
    /// 打包好的 zip 路径（打包失败时是报告目录）
    pub path: PathBuf,
    /// 是否真的打成了 zip
    pub zipped: bool,
    /// 报告正文里记了几条「失败/跳过」，便于界面提示
    pub warnings: Vec<String>,
}

/// 收集并打包。`data_dir` 通常是 `exe_dir/data-beta`，`log_dir` 是 `exe_dir/logs`。
pub fn collect(
    exe_dir: &Path,
    data_dir: &Path,
    log_dir: &Path,
    version: &str,
    user_note: &str,
    mut progress: impl FnMut(&str),
) -> Result<Report, String> {
    let ts = stamp();
    let root = data_dir.join("DiagReport");
    let dir = root.join(format!("报告_{ts}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("建目录失败 {}：{e}", dir.display()))?;

    let mut report = String::new();
    let mut warnings: Vec<String> = Vec::new();

    let head = |report: &mut String, title: &str| {
        report.push('\n');
        report.push_str("============================================================\n");
        report.push_str(&format!(" {title}\n"));
        report.push_str("============================================================\n");
    };

    report.push_str("eFootball Bot diagnostic report (Rust)\n");
    report.push_str(&format!("Generated   : {}\n", human_stamp()));
    report.push_str(&format!("App version : {version}\n"));
    report.push_str(&format!("App dir     : {}\n", exe_dir.display()));
    report.push_str(&format!("Data dir    : {}\n", data_dir.display()));
    report.push_str("note: 本报告只读采集，除输出目录外未改动系统任何内容。\n");

    if !user_note.trim().is_empty() {
        report.push_str("\n============ USER NOTE (用户对问题的描述) ============\n");
        report.push_str(user_note.trim());
        report.push('\n');
        let _ = std::fs::write(dir.join("user_note.txt"), user_note.trim().as_bytes());
    }

    // ---- 1. 运行环境 ----
    progress("收集运行环境…");
    head(&mut report, "SECTION 1 - RUN ENVIRONMENT");
    if let Some((current, peak)) = process_memory_mb() {
        report.push_str(&format!("memory_working_set_mb = {current:.2}\nmemory_peak_mb = {peak:.2}\n"));
    }
    report.push_str(&format!("exe            = {}\n", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()));
    report.push_str(&format!("arch           = {}\n", std::env::consts::ARCH));
    report.push_str(&format!("os             = {}\n", filelog::os_version_string()));
    report.push_str(&format!("cwd            = {}\n", std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default()));
    report.push_str(&format!("process id     = {}\n", std::process::id()));
    report.push_str(&format!("log dir        = {}\n", log_dir.display()));
    report.push_str(&format!("log enabled    = {}\n", log_dir.is_dir()));

    // ---- 2. 系统信息 ----
    progress("收集系统信息（systeminfo，约 20 秒）…");
    head(&mut report, "SECTION 2 - SYSTEMINFO");
    push_cmd(&mut report, &mut warnings, "systeminfo", &[], Duration::from_secs(90));

    // ---- 3. 显卡 ----
    progress("收集显卡信息…");
    head(&mut report, "SECTION 3 - GPU");
    push_ps(
        &mut report,
        &mut warnings,
        "Get-CimInstance Win32_VideoController | Sort-Object Name | ForEach-Object { \
         '{0} | driver={1} | {2} | {3}x{4}@{5}' -f $_.Name, $_.DriverVersion, $_.Status, \
         $_.CurrentHorizontalResolution, $_.CurrentVerticalResolution, $_.CurrentRefreshRate }",
    );

    // ---- 4. 显示器与 DPI ----
    progress("收集显示器与 DPI…");
    head(&mut report, "SECTION 4 - DISPLAYS & DPI");
    push_ps(
        &mut report,
        &mut warnings,
        "Add-Type -AssemblyName System.Windows.Forms; \
         [System.Windows.Forms.Screen]::AllScreens | ForEach-Object { \
         '{0} | primary={1} | bounds={2} | work={3}' -f $_.DeviceName, $_.Primary, $_.Bounds, $_.WorkingArea }",
    );
    let dpi = screen_dpi();
    report.push_str(&format!("dpi            = {dpi}（{}%）\n", dpi * 100 / 96));

    // ---- 5. 虚拟手柄栈 ----
    progress("收集虚拟手柄驱动状态…");
    head(&mut report, "SECTION 5 - VIGEMBUS / PAD STACK");
    push_cmd(&mut report, &mut warnings, "sc", &["query", "ViGEmBus"], Duration::from_secs(20));
    push_cmd(&mut report, &mut warnings, "sc", &["qc", "ViGEmBus"], Duration::from_secs(20));
    if let Some(path) = driver_path("ViGEmBus.sys") {
        report.push_str(&format!("ViGEmBus.sys    = {}\n", path.display()));
    } else {
        report.push_str("ViGEmBus.sys    = NOT FOUND\n");
        warnings.push("ViGEmBus.sys 不在 System32\\drivers，虚拟手柄不可用".into());
    }
    push_ps(
        &mut report,
        &mut warnings,
        "Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object { \
         $_.Class -in @('HIDClass','USB','XboxPeripherals') } | Sort-Object Class | ForEach-Object { \
         '{0} | {1} | {2}' -f $_.Class, $_.Status, $_.FriendlyName }",
    );

    // ---- 6. 进程 ----
    head(&mut report, "SECTION 6 - RUNNING PROCESSES (efootball / steam / bot)");
    push_cmd_filtered(
        &mut report,
        &mut warnings,
        "tasklist",
        &["/fo", "csv"],
        Duration::from_secs(40),
        &["efootball", "steam", "pitchconsole"],
    );

    // ---- 7. 杀软 ----
    head(&mut report, "SECTION 7 - ANTIVIRUS (may interfere with capture / HID)");
    push_ps(
        &mut report,
        &mut warnings,
        "Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct \
         -ErrorAction SilentlyContinue | ForEach-Object { \
         '{0} | state={1} | {2}' -f $_.displayName, $_.productState, $_.pathToSignedProductExe }",
    );

    // ---- 8. 最近错误事件 ----
    progress("收集最近系统错误事件…");
    head(&mut report, "SECTION 8 - RECENT ERRORS (7 days)");
    push_cmd(
        &mut report,
        &mut warnings,
        "wevtutil",
        &[
            "qe",
            "System",
            "/q:*[System[(Level=2) and TimeCreated[timediff(@SystemTime)<=604800000]]]",
            "/c:15",
            "/rd:true",
            "/f:text",
        ],
        Duration::from_secs(60),
    );

    // ---- 9. Steam 与游戏位置 ----
    progress("定位 Steam 与游戏目录…");
    head(&mut report, "SECTION 9 - STEAM & GAME LOCATION");
    for p in [crate::gamepath::INTL, crate::gamepath::CN] {
        report.push_str(&format!("[{}]\n", p.label));
        report.push_str(&format!("  running        = {}\n", crate::gamepath::running_count(p)));
        match crate::gamepath::locate_settings(p, "") {
            Some(s) => report.push_str(&format!("  Settings.exe   = {}\n", s.display())),
            None => report.push_str("  Settings.exe   = 未定位\n"),
        }
        match crate::gamepath::locate_game_exe(p, None) {
            Some(e) => report.push_str(&format!("  game exe       = {}\n", e.display())),
            None => report.push_str("  game exe       = 未定位\n"),
        }
        if let Some(bin_dir) = crate::gamepath::game_bin_dir(p) {
            let tag = if p.label.contains("国服") { "cn" } else { "intl" };
            report.push_str(&collect_proxy_diag(
                &bin_dir,
                p.game_exe_name,
                tag,
                &dir.join("proxy_logs").join(tag),
                &mut warnings,
            ));
        }
    }
    report.push_str("[steam libraries]\n");
    let libs = crate::gamepath::steam_libraries();
    if libs.is_empty() {
        report.push_str("  (none)\n");
    }
    for lib in &libs {
        report.push_str(&format!("  {}\n", lib.display()));
    }

    // ---- 10. 本程序文件 ----
    progress("打包本程序日志与配置…");
    head(&mut report, "SECTION 10 - APP FILES");
    let n_logs = copy_tree(log_dir, &dir.join("app_logs"), &["yml", "log", "txt"], 7 * 24 * 3600);
    let n_data = copy_tree(data_dir, &dir.join("app_data"), &["json", "log", "txt"], 0);
    report.push_str(&format!("logs copied    = {n_logs}（{} 天内）\n", 7));
    report.push_str(&format!("data copied    = {n_data}\n"));
    if n_logs == 0 {
        warnings.push("没有可打包的日志文件".into());
    }

    report.push_str("[onnx / vigem dll in app dir]\n");
    for name in [
        "onnxruntime.dll",
        "onnxruntime_providers_shared.dll",
        "DirectML.dll",
        "ViGEmClient.dll",
    ] {
        let f = exe_dir.join(name);
        match std::fs::metadata(&f) {
            Ok(m) => report.push_str(&format!("  {name} | {} bytes\n", m.len())),
            Err(_) => report.push_str(&format!("  {name} | not present\n")),
        }
    }

    // ---- 11. 认不出的界面帧 ----
    head(&mut report, "SECTION 11 - LIVE FRAMES (data/dump)");
    report.push_str(&copy_frames(data_dir, &dir));

    // ---- 12. 崩溃 dump ----
    head(&mut report, "SECTION 12 - CRASH DUMPS");
    report.push_str(&copy_dumps(data_dir, &dir, &mut warnings));

    report.push_str("\nEnd of report.\n");
    let report_path = dir.join("report.txt");
    std::fs::write(&report_path, report.as_bytes())
        .map_err(|e| format!("写报告失败 {}：{e}", report_path.display()))?;

    // ---- 打包 ----
    progress("创建 zip 压缩包…");
    // 版本号在界面上是 `v7.5.4`，文件名里再拼一次 `v` 会变成 `vv7.5.4`。
    let bare_version = version.trim_start_matches('v');
    match zip_dir(&dir, &root.join(format!("反馈包_v{bare_version}_{ts}.zip"))) {
        Ok(zip) => Ok(Report { path: zip, zipped: true, warnings }),
        Err(e) => {
            warnings.push(format!("打包失败（报告目录仍然可用）：{e}"));
            Ok(Report { path: dir, zipped: false, warnings })
        }
    }
}

// ---------- 内部工具 ----------

fn push_cmd(report: &mut String, warnings: &mut Vec<String>, program: &str, args: &[&str], timeout: Duration) {
    let o = exec::run(program, args, timeout);
    report.push_str(&format!("$ {program} {}\n", args.join(" ")));
    if o.timed_out {
        let msg = format!("{program} 超时（{}s），已跳过剩余输出", timeout.as_secs());
        report.push_str(&format!("({msg})\n"));
        warnings.push(msg);
    }
    report.push_str(&o.text);
    if !o.text.ends_with('\n') {
        report.push('\n');
    }
}

fn push_cmd_filtered(
    report: &mut String,
    warnings: &mut Vec<String>,
    program: &str,
    args: &[&str],
    timeout: Duration,
    needles: &[&str],
) {
    let o = exec::run(program, args, timeout);
    report.push_str(&format!("$ {program} {}（已过滤）\n", args.join(" ")));
    if o.timed_out {
        warnings.push(format!("{program} 超时"));
    }
    for line in o.text.lines() {
        let low = line.to_ascii_lowercase();
        if needles.iter().any(|n| low.contains(n)) {
            report.push_str(line);
            report.push('\n');
        }
    }
}

fn push_ps(report: &mut String, warnings: &mut Vec<String>, script: &str) {
    let o = exec::run(
        "powershell",
        &[
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {script}"),
        ],
        Duration::from_secs(60),
    );
    if o.timed_out {
        warnings.push("一条 PowerShell 采集超时".into());
    }
    if o.text.trim().is_empty() {
        report.push_str("(no output)\n");
    } else {
        report.push_str(&o.text);
        if !o.text.ends_with('\n') {
            report.push('\n');
        }
    }
}

/// 拷贝一棵目录里指定后缀、指定时间窗内的文件。返回拷贝条数。
fn copy_tree(src: &Path, dst: &Path, exts: &[&str], max_age_s: u64) -> usize {
    if !src.is_dir() {
        return 0;
    }
    let now = std::time::SystemTime::now();
    let mut copied = 0;
    let mut stack = vec![src.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                // captures / tmp / DiagReport 自己：体积大且无分析价值
                if matches!(name.as_str(), "captures" | "tmp" | "diagreport" | "dump") {
                    continue;
                }
                stack.push(p);
                continue;
            }
            // 单文件 1 字节 ~ 20 MB：空的没内容，超大的不该进包
            if meta.len() == 0 || meta.len() > 20 * 1024 * 1024 {
                continue;
            }
            if max_age_s > 0 {
                if let Ok(modified) = meta.modified() {
                    if let Ok(age) = now.duration_since(modified) {
                        if age.as_secs() > max_age_s {
                            continue;
                        }
                    }
                }
            }
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !exts.contains(&ext.as_str()) {
                continue;
            }
            let Ok(rel) = p.strip_prefix(src) else { continue };
            let target = dst.join(rel);
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::copy(&p, &target).is_ok() {
                copied += 1;
            }
        }
    }
    copied
}

/// 附带最近「认不出的界面」实机帧：最多 12 张、单张 ≤6 MB、总量 ≤40 MB。
fn copy_frames(data_dir: &Path, dir: &Path) -> String {
    let dump = data_dir.join("dump");
    if !dump.is_dir() {
        return "(no live frames — 还没有转存过认不出的界面)\n".into();
    }
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dump) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x.eq_ignore_ascii_case("png")) != Some(true) {
                continue;
            }
            if let Ok(m) = e.metadata() {
                files.push((p, m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
            }
        }
    }
    if files.is_empty() {
        return "(no live frames)\n".into();
    }
    files.sort_by(|a, b| b.2.cmp(&a.2));
    let dst = dir.join("app_frames");
    let mut total = 0u64;
    let mut copied = 0;
    for (p, len, _) in files.iter().take(12) {
        if *len > 6 * 1024 * 1024 || total + len > 40 * 1024 * 1024 {
            continue;
        }
        let _ = std::fs::create_dir_all(&dst);
        let name = p.file_name().unwrap_or_default();
        if std::fs::copy(p, dst.join(name)).is_ok() {
            total += len;
            copied += 1;
        }
    }
    format!("live frames copied: {copied} -> app_frames\\\n")
}

/// 附带最近崩溃 dump（最多 2 份，单份 ≤100 MB）。
fn copy_dumps(data_dir: &Path, dir: &Path, warnings: &mut Vec<String>) -> String {
    let crash = data_dir.join("crash");
    if !crash.is_dir() {
        return "(no crash folder — 还没有崩溃记录)\n".into();
    }
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&crash) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x.eq_ignore_ascii_case("dmp")) != Some(true) {
                continue;
            }
            if let Ok(m) = e.metadata() {
                files.push((p, m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
            }
        }
    }
    if files.is_empty() {
        return "(no crash dumps)\n".into();
    }
    files.sort_by(|a, b| b.2.cmp(&a.2));
    let dst = dir.join("app_crash");
    let mut copied = 0;
    let mut out = String::new();
    for (p, len, _) in files.iter().take(2) {
        if *len > 100 * 1024 * 1024 {
            out.push_str(&format!("{} 跳过（超过 100 MB）\n", p.display()));
            warnings.push(format!("{} 超过 100 MB 未打包", p.file_name().unwrap_or_default().to_string_lossy()));
            continue;
        }
        let _ = std::fs::create_dir_all(&dst);
        let name = p.file_name().unwrap_or_default();
        if std::fs::copy(p, dst.join(name)).is_ok() {
            copied += 1;
        }
    }
    out.push_str(&format!("crash dumps copied: {copied} -> app_crash\\\n"));
    out
}

/// 把整个目录按 store 方式打进 zip。
fn zip_dir(dir: &Path, zip_path: &Path) -> Result<PathBuf, String> {
    let file = std::fs::File::create(zip_path).map_err(|e| format!("{}：{e}", zip_path.display()))?;
    let mut z = zipw::ZipWriter::new(std::io::BufWriter::new(file));
    let base = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "report".into());
    z.add_dir(&base).map_err(|e| e.to_string())?;

    let mut stack = vec![(dir.to_path_buf(), base.clone())];
    while let Some((d, prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = format!("{prefix}/{name}");
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                z.add_dir(&rel).map_err(|e| e.to_string())?;
                stack.push((p, rel));
            } else if meta.is_file() {
                let data = std::fs::read(&p).map_err(|e| format!("读 {}：{e}", p.display()))?;
                z.add_file(&rel, &data).map_err(|e| e.to_string())?;
            }
        }
    }
    let mut w = z.finish().map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())?;
    Ok(zip_path.to_path_buf())
}

fn stamp() -> String {
    let (y, mo, d, h, mi, s) = filelog::now_parts6();
    format!("{y:04}{mo:02}{d:02}_{h:02}{mi:02}{s:02}")
}

fn human_stamp() -> String {
    let (y, mo, d, h, mi, s) = filelog::now_parts6();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 系统 DPI（96 = 100%）。用户报「界面糊 / 点击偏」时这个数是第一现场证据。
fn screen_dpi() -> i32 {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetDpiForSystem() -> u32;
        }
        let dpi = unsafe { GetDpiForSystem() };
        if dpi > 0 {
            return dpi as i32;
        }
        // Win10 1607 之前没有 GetDpiForSystem，退回 96。
        96
    }
    #[cfg(not(windows))]
    {
        96
    }
}

/// 采集游戏目录的代理 DLL 状态、脱敏 INI 与有上限的 `xinput_proxy.log` 末尾。
const PROXY_LOG_TAIL_BYTES: usize = 512 * 1024;

fn sha256_prefix(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).ok()?;
    let hex = format!("{:x}", Sha256::digest(&bytes));
    Some(hex.chars().take(16).collect())
}

fn sanitize_proxy_ini(raw: &str) -> String {
    let mut out = String::from("[proxy]\n");
    let mut in_proxy = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_proxy = trimmed[1..trimmed.len() - 1]
                .trim()
                .eq_ignore_ascii_case("proxy");
            continue;
        }
        if !in_proxy {
            continue;
        }
        let Some((k, raw_v)) = trimmed.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = raw_v
            .split([';', '#'])
            .next()
            .unwrap_or("")
            .trim();
        let valid_pair = match k.to_ascii_lowercase().as_str() {
            "targetprocess" => {
                !v.is_empty()
                    && v.len() <= 128
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._- ,".contains(&b))
            }
            "targetid" | "heartbeattimeoutms" => {
                !v.is_empty() && v.len() <= 10 && v.bytes().all(|b| b.is_ascii_digit())
            }
            "enable" | "log" | "counterhook" | "callerscope" => matches!(v, "0" | "1"),
            "sharedname" => {
                !v.is_empty()
                    && v.len() <= 128
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"\\._-".contains(&b))
            }
            _ => false,
        };
        if valid_pair {
            out.push_str(&format!("{k}={v}\n"));
        }
    }
    out
}

fn copy_file_tail(src: &Path, dst: &Path, max_bytes: usize) -> std::io::Result<(usize, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(src)?;
    let len = f.metadata()?.len();
    let truncated = len > max_bytes as u64;
    if truncated {
        f.seek(SeekFrom::Start(len - max_bytes as u64))?;
    }
    let mut buf = Vec::with_capacity((len.min(max_bytes as u64)) as usize);
    f.take(max_bytes as u64).read_to_end(&mut buf)?;
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dst, &buf)?;
    Ok((buf.len(), truncated))
}

fn collect_proxy_diag(
    bin_dir: &Path,
    expected_exe: &str,
    tag: &str,
    out_dir: &Path,
    warnings: &mut Vec<String>,
) -> String {
    let mut out = String::new();
    let status = crate::proxy::inspect_proxy(bin_dir, expected_exe);
    out.push_str(&format!("  proxy status   = {status:?}\n"));
    for name in [
        "xinput1_3.dll",
        "xinput1_3.dll.bak",
        "xinput1_3.dll.old",
        "xinput1_4.dll",
        "xinput1_4.dll.bak",
        "xinput1_4.dll.old",
        "xinput_proxy.ini",
        "xinput_proxy.log",
    ] {
        let f = bin_dir.join(name);
        if let Ok(m) = std::fs::metadata(&f) {
            if name.ends_with(".dll") || name.ends_with(".bak") || name.ends_with(".old") {
                let h = sha256_prefix(&f).unwrap_or_else(|| "read-err".into());
                out.push_str(&format!("  {name:<18} = {} bytes, sha256={h}...\n", m.len()));
            } else {
                out.push_str(&format!("  {name:<18} = {} bytes\n", m.len()));
            }
        }
    }
    let ini_path = bin_dir.join("xinput_proxy.ini");
    if ini_path.is_file() {
        match std::fs::read_to_string(&ini_path) {
            Ok(raw) => {
                let _ = std::fs::create_dir_all(out_dir);
                let safe = sanitize_proxy_ini(&raw);
                if let Err(e) = std::fs::write(out_dir.join("xinput_proxy.ini"), safe.as_bytes()) {
                    warnings.push(format!("复制 {tag} xinput_proxy.ini 失败：{e}"));
                }
            }
            Err(e) => warnings.push(format!("读取 {tag} xinput_proxy.ini 失败：{e}")),
        }
    }
    let log_path = bin_dir.join("xinput_proxy.log");
    if log_path.is_file() {
        match copy_file_tail(&log_path, &out_dir.join("xinput_proxy.log"), PROXY_LOG_TAIL_BYTES) {
            Ok((n, trunc)) => out.push_str(&format!(
                "  proxy log copy = {n} bytes -> proxy_logs\\{tag}\\xinput_proxy.log{}\n",
                if trunc { " (tail truncated)" } else { "" }
            )),
            Err(e) => warnings.push(format!("复制 {tag} xinput_proxy.log 失败：{e}")),
        }
    }
    out
}

/// `%windir%\System32\drivers\<name>` 是否存在。
fn driver_path(name: &str) -> Option<PathBuf> {
    let root = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let p = Path::new(&root).join("System32").join("drivers").join(name);
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_is_deterministic_shape() {
        let s = stamp();
        assert_eq!(s.len(), 15, "yyyyMMdd_HHmmss 应为 15 位：{s}");
        assert_eq!(s.as_bytes()[8], b'_');
    }

    #[test]
    fn copy_tree_respects_extension_and_age() {
        let root = std::env::temp_dir().join(format!("diagtree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.json"), b"{}").unwrap();
        std::fs::write(src.join("b.png"), b"xx").unwrap();
        std::fs::write(src.join("empty.txt"), b"").unwrap();
        let n = copy_tree(&src, &dst, &["json", "txt"], 0);
        // a.json 进，b.png 后缀不符，empty.txt 零字节跳过
        assert_eq!(n, 1);
        assert!(dst.join("a.json").is_file());
        assert!(!dst.join("b.png").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_dir_round_trips_names() {
        let root = std::env::temp_dir().join(format!("diagzip_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let d = root.join("报告_x");
        std::fs::create_dir_all(d.join("app_logs")).unwrap();
        std::fs::write(d.join("report.txt"), b"hello").unwrap();
        std::fs::write(d.join("app_logs/bot-1.yml"), b"x").unwrap();
        let zip = zip_dir(&d, &root.join("out.zip")).unwrap();
        let bytes = std::fs::read(&zip).unwrap();
        assert_eq!(&bytes[0..4], &0x0403_4B50u32.to_le_bytes());
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.contains("report.txt"));
        assert!(s.contains("app_logs/bot-1.yml"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_proxy_ini_keeps_only_allowlisted_keys() {
        let raw = "[proxy]\nTargetProcess=eFootball.exe\nTargetId=1 ; inline\nSecretToken=xyz\nEnable=1 ; SecretToken=abc\n[other]\nEnable=0\n";
        let out = sanitize_proxy_ini(raw);
        assert!(out.contains("TargetProcess=eFootball.exe\n"));
        assert!(out.contains("TargetId=1\n"));
        assert!(out.contains("Enable=1\n"));
        assert!(!out.contains("SecretToken"));
        assert!(!out.contains("inline"));
        assert!(!out.contains("Enable=0"));
    }

    #[test]
    fn copy_file_tail_caps_large_files() {
        let root = std::env::temp_dir().join(format!("diagtail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("xinput_proxy.log");
        let dst = root.join("out.log");
        std::fs::write(&src, b"0123456789abcdef").unwrap();
        let (n, trunc) = copy_file_tail(&src, &dst, 6).unwrap();
        assert_eq!(n, 6);
        assert!(trunc);
        assert_eq!(std::fs::read(&dst).unwrap(), b"abcdef");
        let (n2, trunc2) = copy_file_tail(&src, &dst, 64).unwrap();
        assert_eq!(n2, 16);
        assert!(!trunc2);
        assert_eq!(std::fs::read(&dst).unwrap(), b"0123456789abcdef");
        let _ = std::fs::remove_dir_all(&root);
    }
}
