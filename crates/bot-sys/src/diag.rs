//! 一键诊断报告（对齐正式版 `Core/System/DiagReporter.cs` 的采集项）。
//!
//! 定位：用户反馈「挂机不动 / 抓不到画面 / 手柄没反应」时，让他点一下按钮，
//! 把系统信息、驱动状态、日志、配置打包成一个 zip 发过来。全部只读，
//! 除了自己的输出目录外不改系统任何东西。
//!
//! 日志与现场快照优先采集，截图可选，崩溃转储只记录文件名与大小。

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

/// 反馈包默认只附带已有的近期异常画面，不会启动新的截图采集。
pub const DEFAULT_INCLUDE_FRAMES: bool = true;

/// 收集并打包。`data_dir` 通常是 `exe_dir/data-beta`，`log_dir` 是 `exe_dir/logs`。
pub fn collect(
    exe_dir: &Path,
    data_dir: &Path,
    log_dir: &Path,
    version: &str,
    user_note: &str,
    progress: impl FnMut(&str),
) -> Result<Report, String> {
    collect_with_context(
        exe_dir,
        data_dir,
        log_dir,
        version,
        user_note,
        Context {
            snapshot: "",
            include_frames: DEFAULT_INCLUDE_FRAMES,
            trace: Default::default(),
        },
        progress,
    )
}

#[derive(Default)]
pub struct TraceBundle {
    pub timeline: serde_json::Value,
    pub frames: Vec<(serde_json::Value, Vec<u8>)>,
}

pub struct Context<'a> {
    pub snapshot: &'a str,
    pub include_frames: bool,
    pub trace: TraceBundle,
}

pub fn collect_with_context(
    exe_dir: &Path,
    data_dir: &Path,
    log_dir: &Path,
    version: &str,
    user_note: &str,
    ctx: Context<'_>,
    mut progress: impl FnMut(&str),
) -> Result<Report, String> {
    let ts = stamp();
    let root = data_dir.join("DiagReport");
    let dir = root.join(format!("报告_{ts}"));
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    std::fs::create_dir(&dir).map_err(|e| format!("建目录失败 {}：{e}", dir.display()))?;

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

    progress("保存运行现场与最近日志…");
    let index = snapshot_files(exe_dir, data_dir, log_dir, &dir, ctx.include_frames, ctx.trace, &mut warnings);
    let summary = format!("Ebot-r {version} · {}\n问题描述：{}\n\n{}\n{}\n", human_stamp(), user_note.trim(), ctx.snapshot, index);
    std::fs::write(dir.join("summary.txt"), summary).map_err(|e| format!("写摘要失败：{e}"))?;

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
    progress("收集系统版本与内存信息…");
    head(&mut report, "SECTION 2 - OS");
    push_ps(&mut report, &mut warnings,
        "Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber,OSArchitecture,TotalVisibleMemorySize,FreePhysicalMemory | Format-List");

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
        &["efootball", "steam", "pitchconsole", "ebot-r"],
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
    head(&mut report, "SECTION 10 - APP FILES");
    report.push_str(&index);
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

    for warning in &warnings {
        report.push_str(&format!("Warning: {warning}\n"));
    }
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

const MIB: usize = 1024 * 1024;

fn regular(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !linked(&m))
}

fn linked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

// Only walk the specified sources and their date subdirectories, never prior reports.
fn recent(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut files = vec![];
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        if !std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir() && !linked(&m)) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if linked(&m) {
                continue;
            }
            if m.is_dir() && d == root {
                dirs.push(e.path());
            } else if m.is_file()
                && m.len() > 0
                && e.path()
                    .extension()
                    .is_some_and(|ext| exts.iter().any(|x| ext.eq_ignore_ascii_case(x)))
            {
                let Ok(t) = m.modified() else { continue };
                if t.elapsed().unwrap_or_default().as_secs() <= 7 * 86400 {
                    files.push((t, e.path()));
                }
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    files.into_iter().map(|(_, p)| p).collect()
}

fn redact(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Array(v) => v.iter_mut().for_each(redact),
        Value::Object(map) => {
            for (k, v) in map {
                let name = k.to_ascii_lowercase();
                if [
                    "password",
                    "token",
                    "webhook",
                    "secret",
                    "cookie",
                    "apikey",
                    "api_key",
                    "url",
                    "authorization",
                    "steam_user",
                ]
                .iter()
                .any(|key| name.contains(key))
                {
                    *v = Value::String("[redacted]".into());
                } else {
                    redact(v);
                }
            }
        }
        _ => {}
    }
}

const MAX_INCIDENT_SEQ_BYTES: u64 = 512 * 1024;
const MAX_INCIDENT_SEQ_COUNT: usize = 3;

fn is_safe_seq_filename(name: &str) -> bool {
    if name.len() <= ".seq.json".len() || !name.to_ascii_lowercase().ends_with(".seq.json") {
        return false;
    }
    if name.contains(['/', '\\', ':', '\0']) || name.contains("..") {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

fn copy_incident_seqs(data: &Path, dest: &Path, index: &mut String, warnings: &mut Vec<String>) {
    use std::fmt::Write as _;
    use std::io::Read as _;
    let src = data.join("incidents");
    if !std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_dir() && !linked(&m)) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&src) else {
        return;
    };
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || linked(&meta) || meta.len() == 0 || meta.len() > MAX_INCIDENT_SEQ_BYTES {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_safe_seq_filename(name) {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        files.push((modified, name.to_owned(), path));
    }
    if files.is_empty() {
        return;
    }
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    files.truncate(MAX_INCIDENT_SEQ_COUNT);
    let out_dir = dest.join("incidents");
    for (_, name, path) in files {
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_INCIDENT_SEQ_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.is_empty()
            || bytes.len() as u64 > MAX_INCIDENT_SEQ_BYTES
        {
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(&out_dir)
            .and_then(|_| std::fs::write(out_dir.join(&name), &bytes))
        {
            warnings.push(format!("时序事故现场 {name} 写入失败：{e}"));
            continue;
        }
        let fault_reason = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("fault_reason").and_then(|r| r.as_str()).map(|s| {
                    s.chars()
                        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                        .collect::<String>()
                })
            })
            .filter(|s| !s.is_empty());
        match fault_reason {
            Some(reason) => {
                let _ = writeln!(
                    index,
                    "时序事故现场 incidents/{name} ({} bytes, fault_reason={reason})",
                    bytes.len()
                );
            }
            None => {
                let _ = writeln!(
                    index,
                    "时序事故现场 incidents/{name} ({} bytes)",
                    bytes.len()
                );
            }
        }
    }
}

fn snapshot_files(
    exe: &Path,
    data: &Path,
    logs: &Path,
    dest: &Path,
    images: bool,
    trace: TraceBundle,
    warnings: &mut Vec<String>,
) -> String {
    use std::fmt::Write as _;
    let mut index = String::from("近期文件（日志优先保留末尾，截图仅在勾选后附带）\n");
    for (root, folder, limit, mut budget, count) in [
        (logs.to_owned(), "app_logs", 2 * MIB, 5 * MIB, 12),
        (data.join("crash"), "crash", 128 * 1024, 256 * 1024, 3),
    ] {
        let mut copied = 0;
        let mut files = recent(&root, &["log", "txt", "yml", "yaml"]);
        files.truncate(count);
        let mut files = files.into_iter();
        while let Some(p) = files.next() {
            if budget == 0 {
                break;
            }
            let rel = p.strip_prefix(&root).unwrap();
            // Keep some evidence from every session even if the newest log is huge.
            let reserve = files.len() * (limit / 8);
            let allowance = limit.min(budget.saturating_sub(reserve));
            match copy_file_tail(&p, &dest.join(folder).join(rel), allowance) {
                Ok((n, cut)) => {
                    budget -= n;
                    copied += 1;
                    let _ = writeln!(
                        index,
                        "{folder}/{} {n} bytes truncated={cut}",
                        rel.display()
                    );
                }
                Err(e) => warnings.push(format!("{} 读取失败：{e}", rel.display())),
            }
        }
        if folder == "app_logs" && copied == 0 {
            warnings.push("未找到近 7 天的程序日志".into());
        }
    }
    for file in [
        "config.json",
        "runs.json",
        "checkpoint.json",
        "capture-backend.json",
    ] {
        let path = data.join(file);
        if !regular(&path) {
            continue;
        }
        let save = || -> std::io::Result<()> {
            use std::io::Read;
            let f = std::fs::File::open(&path)?;
            if f.metadata()?.len() > (2 * MIB) as u64 {
                return Err(std::io::Error::other("文件超过 2 MiB"));
            }
            let mut value = serde_json::from_reader(f.take((2 * MIB) as u64))?;
            redact(&mut value);
            let dst = dest.join("app_data");
            std::fs::create_dir_all(&dst)?;
            std::fs::write(dst.join(file), serde_json::to_vec(&value)?)
        };
        match save() {
            Ok(()) => {
                let _ = writeln!(index, "app_data/{file}");
            }
            Err(e) => warnings.push(format!("跳过 {file}：{e}")),
        }
    }
    for p in recent(&data.join("crash"), &["dmp"]).into_iter().take(3) {
        let _ = writeln!(
            index,
            "崩溃转储（仅记录大小）{} {} bytes",
            p.file_name().unwrap().to_string_lossy(),
            p.metadata().map_or(0, |m| m.len())
        );
    }
    if !trace.timeline.is_null() {
        if let Err(e) = std::fs::write(dest.join("timeline.json"), trace.timeline.to_string()) {
            warnings.push(format!("操作时间线写入失败：{e}"));
        } else {
            let cur = trace.timeline.get("current").unwrap_or(&trace.timeline);
            let count = cur
                .get("events")
                .and_then(|v| v.as_array())
                .map_or(0, Vec::len);
            let fault_label = cur
                .get("fault_label")
                .and_then(|v| v.as_str())
                .unwrap_or("无");
            let has_prev = trace
                .timeline
                .get("previous_failure")
                .is_some_and(|v| !v.is_null());
            let _ = writeln!(
                index,
                "操作时间线 timeline.json（事件 {count} 条，故障分类：{fault_label}，上次失败记录：{}）",
                if has_prev { "已附带" } else { "无" }
            );
        }
    }
    copy_incident_seqs(data, dest, &mut index, warnings);
    if !images {
        index.push_str("未勾选截图\n");
        return index;
    }
    let mut manifest=Vec::new();
    let mut remaining = 4 * MIB;
    // 先给本次操作对应的图片留出空间，保留至少一半预算给原始故障图。
    for (i,(meta,png)) in trace.frames.into_iter().enumerate() {
        if png.is_empty() || png.len() > remaining.saturating_sub(2*MIB) { continue; }
        let rel=format!("frames/trace/{i}.png");
        if let Err(e)=std::fs::create_dir_all(dest.join("frames/trace"))
            .and_then(|_|std::fs::write(dest.join(&rel), &png)) {
            warnings.push(format!("操作帧写入失败：{e}"));
            continue;
        }
        remaining-=png.len();
        manifest.push(serde_json::json!({"file":rel,"observation":meta}));
        let _=writeln!(index,"{rel} {} bytes",png.len());
    }
    let mut seen = std::collections::HashSet::new();
    for (src, label) in [
        (exe.join("trainingframes"), "faults"),
        (data.join("abnormal-stops"), "abnormal-stops"),
        (exe.join("suspicious"), "suspicious"),
        (data.join("dump"), "dump"),
    ] {
        let mut saved = 0;
        for path in recent(&src, &["png", "jpg", "jpeg"]).into_iter()
            .filter(|p| label != "faults" || fault_frame(p)).take(12) {
            use sha2::Digest;
            use std::io::Read;
            if saved == 2 || remaining == 0 {
                break;
            }
            let Ok(f) = std::fs::File::open(&path) else {
                continue;
            };
            if f.metadata().is_ok_and(|m| m.len() > remaining as u64) {
                continue;
            }
            let mut bytes = Vec::new();
            if f.take(remaining as u64 + 1)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > remaining
                || bytes.is_empty()
            {
                continue;
            }
            let hash = sha2::Sha256::digest(&bytes);
            if seen.contains(&hash) {
                continue;
            }
            let rel = Path::new("frames")
                .join(label)
                .join(path.strip_prefix(&src).unwrap());
            let dst = dest.join(&rel);
            if let Err(e) = std::fs::create_dir_all(dst.parent().unwrap())
                .and_then(|_| std::fs::write(&dst, &bytes))
            {
                warnings.push(format!("截图写入失败：{e}"));
                continue;
            }
            remaining -= bytes.len();
            manifest.push(serde_json::json!({"file":rel.to_string_lossy().replace('\\',"/"),"source":label}));
            seen.insert(hash);
            saved += 1;
            let _ = writeln!(index, "{} {} bytes", rel.display(), bytes.len());
            let side = path.with_extension("txt");
            if regular(&side) {
                let _ = copy_file_tail(&side, &dst.with_extension("txt"), 8192);
            }
        }
        let _ = writeln!(index, "{label} 附带 {saved} 张");
    }
    if let Err(e)=std::fs::write(dest.join("evidence.json"),serde_json::Value::Array(manifest).to_string()) {
        warnings.push(format!("截图索引写入失败：{e}"));
    }
    index
}

fn fault_frame(path: &Path) -> bool {
    let Some((time,tag))=path.file_stem().and_then(|s|s.to_str()).and_then(|s|s.split_once('_')) else {return false};
    time.len()==6 && time.bytes().all(|b|b.is_ascii_digit()) && matches!(tag,
        "challenge-missing"|"challenge-focus"|"challenge-occluded"|"challenge-conflict"|
        "challenge-wrong-landing"|"perception-timeout"|"loop-recover"|"loop-halt"|
        "nav-unstable"|"nav-loop"|"nav-review"|"nav-stall"|"input-stall"|"event-nav"|
        "home_guide_stuck"|"exp-check")
}

fn zip_dir(dir: &Path, zip_path: &Path) -> Result<PathBuf, String> {
    let file = std::fs::File::create_new(zip_path).map_err(|e| format!("{}：{e}", zip_path.display()))?;
    let mut z = zipw::ZipWriter::new(std::io::BufWriter::new(file));
    let base = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "report".into());
    z.add_dir(&base).map_err(|e| e.to_string())?;

    let mut stack = vec![(dir.to_path_buf(), base.clone())];
    while let Some((d, prefix)) = stack.pop() {
        for item in std::fs::read_dir(&d).map_err(|e| e.to_string())? {
            let entry = item.map_err(|e| e.to_string())?;
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = format!("{prefix}/{name}");
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            if linked(&meta) { continue; }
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
    // Start at a complete record where possible. A single long line still gets its tail.
    let start = if truncated {
        buf.iter()
            .position(|&b| b == b'\n')
            .filter(|i| *i + 1 < buf.len())
            .map_or_else(
                || buf.iter().take_while(|&&b| b & 0xc0 == 0x80).count(),
                |i| i + 1,
            )
    } else {
        0
    };
    std::fs::write(dst, &buf[start..])?;
    Ok((buf.len() - start, truncated))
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
    fn snapshot_limits_files_and_redacts_config() {
        let root = std::env::temp_dir().join(format!("diagtree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("logs");
        let data = root.join("data");
        let frames = data.join("abnormal-stops");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&frames).unwrap();
        std::fs::write(
            data.join("config.json"),
            br#"{"Notify":{"WebhookUrl":"PRIVATE"},"Enabled":true}"#,
        )
        .unwrap();
        std::fs::write(data.join("other.json"), b"private").unwrap();
        let mut log = vec![b'a'; 21 * MIB];
        log.extend_from_slice(b"\nLAST");
        std::fs::write(logs.join("large.log"), log).unwrap();
        for name in ["a.png", "b.png"] {
            std::fs::write(frames.join(name), b"img").unwrap();
        }
        let samples = root.join("trainingframes/20270101");
        std::fs::create_dir_all(&samples).unwrap();
        std::fs::write(samples.join("133455_challenge-missing.png"),b"fault").unwrap();
        std::fs::write(samples.join("133455_challenge-missing.txt"),b"reason=test").unwrap();
        std::fs::write(samples.join("133456_train_main_menu.png"),b"private").unwrap();
        for include in [false, true] {
            let dst = root.join(include.to_string());
            let mut warnings = vec![];
            let trace=TraceBundle { timeline:serde_json::json!({"session":1}),
                frames:vec![(serde_json::json!({"frame":3}),b"trace".to_vec())]};
            let index = snapshot_files(&root, &data, &logs, &dst, include, trace, &mut warnings);
            assert!(dst.join("timeline.json").exists());
            assert_eq!(dst.join("evidence.json").exists(),include);
            assert_eq!(dst.join("frames/faults/20270101/133455_challenge-missing.txt").exists(),include);
            assert!(!index.contains("train_main_menu"));
            assert!(warnings.is_empty());
            assert_eq!(index.matches(".png").count(), 3*usize::from(include));
            assert_eq!(dst.join("frames").exists(), include);
            assert!(!dst.join("app_data/other.json").exists());
            let cfg = std::fs::read_to_string(dst.join("app_data/config.json")).unwrap();
            assert!(!cfg.contains("PRIVATE") && cfg.contains("Enabled"));
            let tail = std::fs::read(dst.join("app_logs/large.log")).unwrap();
            assert_eq!(tail, b"LAST");
        }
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
        std::fs::write(&src, "首条\n最新").unwrap();
        copy_file_tail(&src, &dst, 8).unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "最新");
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

    #[test]
    fn snapshot_copies_latest_incident_seqs_without_images() {
        let root = std::env::temp_dir().join(format!("diagseq_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("logs");
        let data = root.join("data");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(logs.join("app.log"), b"ok").unwrap();

        // 缺少 incidents 目录时静默跳过
        let empty_dst = root.join("empty");
        let mut warnings = vec![];
        let empty_idx = snapshot_files(
            &root,
            &data,
            &logs,
            &empty_dst,
            false,
            TraceBundle::default(),
            &mut warnings,
        );
        assert!(warnings.is_empty());
        assert!(!empty_dst.join("incidents").exists());
        assert!(!empty_idx.contains("时序事故现场"));

        let incidents = data.join("incidents");
        std::fs::create_dir_all(&incidents).unwrap();
        let base = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let write_timed = |name: &str, body: &[u8], offset_secs: u64| {
            let path = incidents.join(name);
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(body).unwrap();
            f.set_modified(base + Duration::from_secs(offset_secs)).unwrap();
        };

        let s4 = br#"{"fault_reason":"stuck_timeout\nretry","frames":[]}"#;
        let s3 = br#"{"frames":[]}"#;
        let s2 = br#"not-json"#;
        let s1 = br#"{"fault_reason":"too_old"}"#;
        let oversized = vec![b'x'; MAX_INCIDENT_SEQ_BYTES as usize + 1];

        write_timed("1_old.seq.json", s1, 10);
        write_timed("2_mid1.seq.json", s2, 20);
        write_timed("3_mid2.seq.json", s3, 30);
        write_timed("4_new.seq.json", s4, 40);
        write_timed("5_oversized.seq.json", &oversized, 50);
        write_timed("6_ignore.json", br#"{"frames":[]}"#, 60);
        write_timed("7_notes.txt", b"ignored", 70);
        write_timed(".seq.json", br#"{"frames":[]}"#, 80);

        let dst = root.join("report");
        let mut warnings = vec![];
        let index = snapshot_files(
            &root,
            &data,
            &logs,
            &dst,
            false,
            TraceBundle::default(),
            &mut warnings,
        );
        assert!(warnings.is_empty());
        assert!(index.contains("未勾选截图"));
        for (name, expected) in [
            ("4_new.seq.json", s4.as_slice()),
            ("3_mid2.seq.json", s3.as_slice()),
            ("2_mid1.seq.json", s2.as_slice()),
        ] {
            let copied = dst.join("incidents").join(name);
            assert!(copied.exists(), "应复制 {name}");
            assert_eq!(std::fs::read(&copied).unwrap(), expected);
            assert!(index.contains(&format!("时序事故现场 incidents/{name} ({} bytes", expected.len())));
        }
        assert!(index.contains("fault_reason=stuck_timeout retry"));
        for skipped in ["1_old.seq.json", "5_oversized.seq.json", "6_ignore.json", "7_notes.txt", ".seq.json"] {
            assert!(!dst.join("incidents").join(skipped).exists(), "不应复制 {skipped}");
            assert!(!index.contains(&format!("incidents/{skipped}")), "index 不应包含 {skipped}");
        }
        assert_eq!(index.matches("时序事故现场 ").count(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }
}
