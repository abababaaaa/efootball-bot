//! 运行日志写盘（对齐正式版 `Core/Logging/FileLogger.cs`）。
//!
//! 为什么要有：界面上那 200 行滚动日志一关程序就没了，用户报「跑了一夜出问题」
//! 时无从查证。正式版把每一条日志同时写进 `logs\bot-YYYYMMDD-HHmmss-PID.yml`，
//! 反馈包里带的就是这些文件。
//!
//! 格式刻意与正式版逐字一致（YAML flow mapping，一行一条）：
//! ```text
//! - {time: "2026-12-01 12:24:28.412", level: "INFO", msg: "=== 日志会话开始：... ==="}
//! ```
//! 这样用户拿正式版的日志查看器/脚本也能读 Rust 版写出来的文件，反馈包混着收也不用分别处理。
//!
//! 几条与正式版对齐的硬规则：
//! 1. **Debug 也写**（正式版 `_minLevel` 默认 Debug）——现场排障全靠它；
//! 2. `Warn`/`Error` **立即落盘**，其余攒到下一次 flush，崩溃最多丢 2 秒；
//! 3. 单段 32 MB 滚动到 `-r1/-r2…`，同一次会话不切断；
//! 4. 启动时按「保留天数 + 保留数量」双重清理，**只动 `bot-` 开头的文件**；
//! 5. 任何 IO 失败都静默降级为「不写文件」——日志问题绝不允许拖垮挂机。

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// 单段日志大小上限（正式版 `RotateAtBytes = 32 MB`）。
/// Debug 级 8 小时能写十几 MB，不滚动记事本打不开。
const ROTATE_AT_BYTES: u64 = 32 * 1024 * 1024;

/// 日志级别。顺序即严重度（`Debug` 最轻），与正式版 `LogLevel` 枚举数值顺序不同，
/// 所以判级别一律走 [`Severity`] 而不是比较枚举本身。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Debug,
    Info,
    Success,
    Warn,
    Error,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Success => "OK",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }

    /// 从配置里的字符串解析（`FileLogLevel`），不认识的一律 Debug（宁多不少）。
    pub fn parse(name: &str) -> Level {
        match name.trim().to_ascii_lowercase().as_str() {
            "info" => Level::Info,
            "warn" | "warning" => Level::Warn,
            "error" => Level::Error,
            _ => Level::Debug,
        }
    }
}

/// 严重度：数字越大越严重。过滤用 `severity(level) < severity(min)` 跳过。
pub fn severity(level: Level) -> u8 {
    match level {
        Level::Debug => 0,
        Level::Info | Level::Success => 1,
        Level::Warn => 2,
        Level::Error => 3,
    }
}

/// `logs` 目录：固定在 exe 旁，拷走整个文件夹时日志跟着走。
pub fn log_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("logs")
}

/// 一个日志文件在列表里的一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFileInfo {
    pub name: String,
    pub path: PathBuf,
    /// 创建时间（排序用）。拿不到时退化成 `0`，会被排到最后。
    pub created: u64,
    pub bytes: u64,
}

/// 扫描日志目录，按创建时间倒序（新的在前）。
///
/// 只认 `bot-` 开头的 `.yml`/`.log`/`.txt`——正式版同样只碰自己的文件，
/// `logs` 目录里用户自己放的东西一律不动。
pub fn list_files(dir: &Path) -> Vec<LogFileInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()).map(str::to_string) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("bot-") {
            continue;
        }
        if !(lower.ends_with(".yml") || lower.ends_with(".log") || lower.ends_with(".txt")) {
            continue;
        }
        let meta = entry.metadata().ok();
        let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        // Rust 标准库没有稳定的「创建时间」；用修改时间兜底——
        // 日志只在写的时候被改，两者对本场景等价。
        let created = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push(LogFileInfo { name, path, created, bytes });
    }
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));
    out
}

/// 双重清理：早于 `retention_days` 的删掉；其余按创建时间倒序只留 `max_files` 个。
///
/// 两个下限都夹到 1：配置里填 0 的本意通常是「别删」，而不是「全删」。
pub fn cleanup(dir: &Path, max_files: i32, retention_days: i32) -> usize {
    let keep_max = max_files.max(1) as usize;
    let days = retention_days.max(1) as u64;
    let cutoff = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .saturating_sub(days * 24 * 3600);

    let mut removed = 0;
    let mut fresh = 0usize;
    for f in list_files(dir) {
        let expired = f.created != 0 && f.created < cutoff;
        let overflow = fresh >= keep_max;
        if expired || overflow {
            if std::fs::remove_file(&f.path).is_ok() {
                removed += 1;
            }
        } else {
            fresh += 1;
        }
    }
    removed
}

/// 当前会话的日志写入器。`Drop` 时 flush + 关闭。
pub struct FileLogger {
    path: PathBuf,
    /// `bot-YYYYMMDD-HHmmss-PID`（滚动段共用前缀）
    base: String,
    writer: Option<File>,
    bytes: u64,
    rotate_index: u32,
    min_level: Level,
}

impl FileLogger {
    /// 开一次会话：清理旧日志 + 建文件 + 写头。
    ///
    /// 失败返回 `None`（调用方照常跑，只是没有落盘日志），不返回 `Err`——
    /// 日志是辅助功能，为它中断启动不值得。
    pub fn start(
        exe_dir: &Path,
        version: &str,
        enabled: bool,
        min_level: Level,
        max_files: i32,
        retention_days: i32,
    ) -> Option<FileLogger> {
        if !enabled {
            return None;
        }
        let dir = log_dir(exe_dir);
        std::fs::create_dir_all(&dir).ok()?;
        cleanup(&dir, max_files, retention_days);

        let (stamp, pid) = now_parts();
        let name = format!("bot-{stamp}-{pid}.yml");
        let base = format!("bot-{stamp}-{pid}");
        let path = dir.join(&name);
        let mut logger = FileLogger {
            path,
            base,
            writer: None,
            bytes: 0,
            rotate_index: 0,
            min_level,
        };
        logger.writer = open_new(&logger.path);
        // 头部与正式版逐字对齐：用户回传日志时一眼能看出跑的哪个版本、哪个系统、什么命令行。
        let mut head = String::new();
        head.push_str("# eFootball 挂机助手运行日志（YAML / UTF-8，记事本可直接打开）\r\n");
        head.push_str(&format!("session: \"{name}\"\r\n"));
        head.push_str(&format!("pid: {pid}\r\n"));
        head.push_str(&format!("started: \"{}\"\r\n", now_datetime()));
        head.push_str(&format!("version: \"{version}\"\r\n"));
        head.push_str(&format!("os: \"{}\"\r\n", os_version()));
        head.push_str(&format!(
            "exe: \"{}\"\r\n",
            escape(&std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default())
        ));
        head.push_str(&format!(
            "cmd: \"{}\"\r\n",
            escape(&std::env::args().collect::<Vec<_>>().join(" "))
        ));
        head.push_str("logs:\r\n");
        if let Some(w) = logger.writer.as_mut() {
            let _ = w.write_all(head.as_bytes());
        }
        logger.write_line(Level::Info, &format!("=== 日志会话开始：{name} ==="));
        logger.flush();
        Some(logger)
    }

    /// 当前正在写的文件（界面上「当前」标记 + 禁止删除判断）。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 写一条。级别低于 `min_level` 的直接丢弃。
    pub fn write(&mut self, level: Level, msg: &str) {
        if severity(level) < severity(self.min_level) {
            return;
        }
        // 调用方传进来的文案可能已带 `[HH:mm:ss]` 前缀（界面日志就是这么攒的），
        // 文件里另有 time 字段，重复的时间戳只会碍眼。
        let clean = strip_time_prefix(msg);
        self.write_line(level, &clean);
        // Warn/Error 立即落盘：崩溃前最后几条关键信息不能停在缓冲里。
        if severity(level) >= 2 {
            self.flush();
        }
    }

    fn write_line(&mut self, level: Level, msg: &str) {
        let line = format!(
            "- {{time: \"{}\", level: \"{}\", msg: \"{}\"}}\r\n",
            now_datetime_ms(),
            level.tag(),
            escape(msg)
        );
        let Some(w) = self.writer.as_mut() else {
            return;
        };
        if w.write_all(line.as_bytes()).is_err() {
            // 磁盘满 / 句柄失效：降级成不写文件，绝不 panic。
            self.writer = None;
            return;
        }
        self.bytes += line.len() as u64;
        if self.bytes >= ROTATE_AT_BYTES {
            self.rotate();
        }
    }

    /// 滚动到 `-rN` 续段。只换「写到哪」，不改过滤与内容。
    fn rotate(&mut self) {
        self.flush();
        self.writer = None;
        self.rotate_index += 1;
        let name = format!("{}-r{}.yml", self.base, self.rotate_index);
        // 续段与首段同目录（`path` 一直是 `logs\<file>`，取一层父目录即可）
        let Some(dir) = self.path.parent().map(Path::to_path_buf) else {
            return;
        };
        let path = dir.join(&name);
        let Some(mut f) = open_new(&path) else {
            return;
        };
        let head = format!(
            "# eFootball 挂机助手运行日志（同会话续段，达到单段大小上限后滚动）\r\n\
             session: \"{name}\"\r\ncontinued_from: \"{}\"\r\nlogs:\r\n",
            self.base
        );
        let _ = f.write_all(head.as_bytes());
        self.path = path;
        self.bytes = 0;
        self.writer = Some(f);
    }

    pub fn flush(&mut self) {
        if let Some(w) = self.writer.as_mut() {
            let _ = w.flush();
        }
    }

    /// 编码后的字节数（诊断用）。
    pub fn bytes_written(&self) -> u64 {
        self.bytes
    }
}

impl Drop for FileLogger {
    fn drop(&mut self) {
        self.flush();
        self.writer = None;
    }
}

fn open_new(path: &Path) -> Option<File> {
    // 覆盖写：同名几乎不可能（文件名带 PID + 秒），但重跑同一秒时宁可重来。
    OpenOptions::new().write(true).create(true).truncate(true).open(path).ok()
}

/// YAML 双引号标量转义：反斜杠、引号必转，换行压成空格（flow mapping 不能断行）。
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], " ")
}

/// 去掉开头的 `[HH:mm:ss]`（界面日志的格式）。
fn strip_time_prefix(msg: &str) -> String {
    let b = msg.as_bytes();
    if b.len() > 11 && b[0] == b'[' && b[9] == b']' {
        return msg[11..].trim_start().to_string();
    }
    msg.to_string()
}

/// 从 YAML 行里取 (time, level, msg)。非 YAML 行返回 `None`（旧版 txt/log 兜底）。
pub fn parse_line(line: &str) -> Option<(String, String, String)> {
    let rest = line.trim_start().strip_prefix("- {")?;
    let body = rest.strip_suffix('}')?;
    let mut time = String::new();
    let mut level = String::new();
    let mut msg = String::new();
    // 严格按 `key: "value"` 三段的顺序解析：msg 里可能含 `", ` 这种近似分隔符，
    // 所以用「找下一个 `", level: "`」的方式切而不是 split。
    let t_start = body.find("time: \"")? + 7;
    let t_end = body[t_start..].find('"')? + t_start;
    time.push_str(&body[t_start..t_end]);

    let after_t = &body[t_end..];
    let l_start = after_t.find("level: \"")? + 8;
    let l_end = after_t[l_start..].find('"')? + l_start;
    level.push_str(&after_t[l_start..l_end]);

    let after_l = &after_t[l_end..];
    let m_start = after_l.find("msg: \"")? + 6;
    msg.push_str(&after_l[m_start..]);
    // msg 到行尾只剩一个收尾引号（`parse_line` 已剥掉 `}`）
    if msg.ends_with('"') {
        msg.pop();
    }
    let msg = msg.replace("\\\"", "\"").replace("\\\\", "\\");
    Some((time, level, msg))
}

/// YAML 级别标签 → [`Level`]。
pub fn level_from_tag(tag: &str) -> Level {
    match tag.trim().to_ascii_uppercase().as_str() {
        "OK" => Level::Success,
        "WARN" | "WARNING" => Level::Warn,
        "ERROR" | "FATAL" => Level::Error,
        "DEBUG" => Level::Debug,
        _ => Level::Info,
    }
}

/// 单遍读文件尾部，只留最后 `max_lines` 行，返回 (行, 总行数)。
///
/// 为什么不是「先数行再回读」：Debug 级 8 小时能写几十万行，两遍全扫在
/// 用户点开日志页时会明显卡住——而那正是最需要它响应的时候。
pub fn read_tail(path: &Path, max_lines: usize) -> std::io::Result<(Vec<String>, u64)> {
    use std::io::BufRead;
    let cap = max_lines.max(1);
    let f = File::open(path)?;
    let reader = std::io::BufReader::with_capacity(64 * 1024, f);
    let mut ring: std::collections::VecDeque<String> = std::collections::VecDeque::with_capacity(cap);
    let mut total = 0u64;
    for line in reader.split(b'\n') {
        let raw = line?;
        total += 1;
        if ring.len() == cap {
            ring.pop_front();
        }
        // 去掉行尾 `\r`（文件是 CRLF 写的）
        let mut s = String::from_utf8_lossy(&raw).into_owned();
        if s.ends_with('\r') {
            s.pop();
        }
        ring.push_back(s);
    }
    Ok((ring.into_iter().collect(), total))
}

/// 倒序分块读文件尾部，只留最后 `max_lines` 行。
///
/// 与 [`read_tail`] 的差异：不从头到尾整读一遍，而是从文件末尾按固定块（64 KiB）
/// 倒着 `seek`，只把末尾 `max_lines` 行读进内存。行顺序、去尾 `\r`、无尾换行、
/// 超长跨块单行、UTF-8 多字节跨块边界都与 [`read_tail`] 逐字对齐。
///
/// 代价是**不返回总行数**——精确总行数用 [`count_lines`] 单独按字节流统计，
/// 避免「先数行再回读」的两遍全扫卡住界面。
pub fn read_tail_chunks(path: &Path, max_lines: usize) -> std::io::Result<Vec<String>> {
    const CHUNK: u64 = 64 * 1024;
    let cap = max_lines.max(1);
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(Vec::new());
    }

    // 文件是否以换行结尾：决定「最后 cap 行」的起点要跳过几个换行。
    let ends_with_newline = {
        let mut last = [0u8; 1];
        f.seek(SeekFrom::Start(len - 1))?;
        f.read_exact(&mut last)?;
        last[0] == b'\n'
    };
    // 以换行结尾时，最后一行是「最后一个换行之前」的那段，起点要再多跳一个换行。
    let needed = if ends_with_newline {
        cap.saturating_add(1) as u64
    } else {
        cap as u64
    };

    // 从末尾倒着数换行，定位「最后 cap 行」的起始偏移。
    let mut start = 0u64;
    let mut seen = 0u64;
    let mut pos = len;
    while pos > 0 {
        let s = pos.saturating_sub(CHUNK);
        let n = (pos - s) as usize;
        f.seek(SeekFrom::Start(s))?;
        let mut chunk = vec![0u8; n];
        f.read_exact(&mut chunk)?;
        let mut hit = None;
        for (i, &b) in chunk.iter().enumerate().rev() {
            if b == b'\n' {
                seen += 1;
                if seen == needed {
                    hit = Some(s + i as u64);
                    break;
                }
            }
        }
        if let Some(nl) = hit {
            start = nl + 1;
            break;
        }
        pos = s;
    }

    // 读 [start, len)：start 要么是 0、要么正好在某换行之后，都是合法 UTF-8 边界。
    // 这里一次性连续读入再解码，任何跨块的多字节字符都不会被拦腰切断。
    let want = (len - start) as usize;
    let mut buf = vec![0u8; want];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut buf)?;
    Ok(decode_tail_lines(&buf, cap))
}

/// 把一段「从行边界开始、到文件末尾结束」的字节，按 [`read_tail`] 的语义切成行。
///
/// 语义与 `BufRead::split(b'\n')` 一致：末尾换行不产生一条空行，但「无尾换行」时
/// 末尾那半段仍算一行；每行去尾 `\r`。
fn decode_tail_lines(buf: &[u8], cap: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(cap.min(buf.len()));
    let mut line_start = 0usize;
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            out.push(decode_line(&buf[line_start..i]));
            line_start = i + 1;
        }
    }
    if line_start < buf.len() {
        out.push(decode_line(&buf[line_start..]));
    }
    if out.len() > cap {
        out.drain(..out.len() - cap);
    }
    out
}

/// 把一行的原始字节解码成 `String` 并去尾 `\r`（文件是 CRLF 写的）。
fn decode_line(bytes: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(bytes).into_owned();
    if s.ends_with('\r') {
        s.pop();
    }
    s
}

/// 零 `String` 分配地数一个文件的行数（按字节流统计 `\n`，末尾非空行 +1）。
///
/// 与 [`read_tail`] 返回的 `total` 完全一致：换行数 + （末尾无换行且有内容 ? 1 : 0）。
/// 空文件返回 `0`。供后台线程紧接着 [`read_tail_chunks`] 补算精确总行数。
pub fn count_lines(path: &Path) -> std::io::Result<u64> {
    let mut f = File::open(path)?;
    let mut total = 0u64;
    let mut last = 0u8;
    let mut any = false;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        any = true;
        total += buf[..n].iter().filter(|&&b| b == b'\n').count() as u64;
        last = buf[n - 1];
    }
    if !any {
        return Ok(0);
    }
    if last != b'\n' {
        total += 1;
    }
    Ok(total)
}

/// 文件名去掉 `.yml` 后缀（下拉框里显示用）。
pub fn display_name(name: &str) -> String {
    name.to_string()
}

/// 本地时间的年月日时分秒，给诊断包拼时间戳用。
pub fn now_parts6() -> (u16, u16, u16, u16, u16, u16) {
    local_parts()
}

/// 与正式版 `Environment.OSVersion.VersionString` 同形状的系统版本串。
pub fn os_version_string() -> String {
    os_version()
}

fn now_parts() -> (String, u32) {
    let (y, mo, d, h, mi, s) = local_parts();
    (
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}"),
        std::process::id(),
    )
}

fn now_datetime() -> String {
    let (y, mo, d, h, mi, s) = local_parts();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

fn now_datetime_ms() -> String {
    let (y, mo, d, h, mi, s) = local_parts();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{:03}", local_ms())
}

fn os_version() -> String {
    // 正式版用 `Environment.OSVersion.VersionString`（"Microsoft Windows NT 10.0.22631.0"）。
    // 这里拼同样形状的串，省得为一行头信息引 windows crate。
    #[cfg(windows)]
    {
        let (major, minor, build) = win_build();
        return format!("Microsoft Windows NT {major}.{minor}.{build}");
    }
    #[allow(unreachable_code)]
    "unknown".to_string()
}

#[cfg(windows)]
#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
#[repr(C)]
struct OsVersionInfoW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(t: *mut SystemTime);
    fn GetVersionExW(info: *mut OsVersionInfoW) -> i32;
}

#[cfg(windows)]
fn local_parts() -> (u16, u16, u16, u16, u16, u16) {
    let mut st = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    (st.year, st.month, st.day, st.hour, st.minute, st.second)
}

#[cfg(windows)]
fn local_ms() -> u16 {
    let mut st = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    st.milliseconds
}

#[cfg(windows)]
fn win_build() -> (u32, u32, u32) {
    let mut info = OsVersionInfoW {
        os_version_info_size: std::mem::size_of::<OsVersionInfoW>() as u32,
        major_version: 0,
        minor_version: 0,
        build_number: 0,
        platform_id: 0,
        csd_version: [0; 128],
    };
    unsafe { GetVersionExW(&mut info) };
    (info.major_version, info.minor_version, info.build_number)
}

#[cfg(not(windows))]
fn local_parts() -> (u16, u16, u16, u16, u16, u16) {
    (1970, 1, 1, 0, 0, 0)
}

#[cfg(not(windows))]
fn local_ms() -> u16 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_order_matches_reality() {
        // 过滤靠这个顺序：Info 级必须放行 Warn/Error（旧版把 WARN 一起过滤掉过）
        assert!(severity(Level::Debug) < severity(Level::Info));
        assert!(severity(Level::Info) < severity(Level::Warn));
        assert!(severity(Level::Warn) < severity(Level::Error));
        assert_eq!(severity(Level::Success), severity(Level::Info));
    }

    #[test]
    fn level_tag_round_trips() {
        for lv in [Level::Debug, Level::Info, Level::Success, Level::Warn, Level::Error] {
            assert_eq!(level_from_tag(lv.tag()), lv);
        }
        assert_eq!(level_from_tag("warning"), Level::Warn);
        assert_eq!(level_from_tag("???"), Level::Info);
    }

    #[test]
    fn parse_line_extracts_three_fields() {
        let line = r#"- {time: "2026-12-01 12:24:28.412", level: "INFO", msg: "=== 日志会话开始：bot-1.yml ==="}"#;
        let (t, l, m) = parse_line(line).expect("必须解析成功");
        assert_eq!(t, "2026-12-01 12:24:28.412");
        assert_eq!(l, "INFO");
        assert_eq!(m, "=== 日志会话开始：bot-1.yml ===");
    }

    #[test]
    fn parse_line_handles_quotes_and_backslashes() {
        // msg 里带引号与反斜杠（路径）是最常见的情况
        let line = r#"- {time: "2026-12-01 12:00:00.000", level: "WARN", msg: "路径 D:\\a\\b 打开失败 \"x\""}"#;
        let (_, l, m) = parse_line(line).unwrap();
        assert_eq!(l, "WARN");
        assert_eq!(m, r#"路径 D:\a\b 打开失败 "x""#);
    }

    #[test]
    fn parse_line_rejects_non_yaml() {
        assert!(parse_line("plain text").is_none());
        assert!(parse_line("[12:00:01] [Info] 旧格式").is_none());
    }

    #[test]
    fn escape_flattens_newlines() {
        assert_eq!(escape("a\nb\r\nc"), "a b  c");
        assert_eq!(escape(r#"D:\x"y"#), r#"D:\\x\"y"#);
    }

    #[test]
    fn strip_time_prefix_only_when_shaped_like_one() {
        assert_eq!(strip_time_prefix("[12:00:01] hello"), "hello");
        assert_eq!(strip_time_prefix("hello"), "hello");
        // 短于 12 字节不处理，避免把 `[abc]` 这种当真时间戳
        assert_eq!(strip_time_prefix("[1] x"), "[1] x");
    }

    #[test]
    fn write_then_read_tail_round_trips() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lg = FileLogger::start(&dir, "9.9.9", true, Level::Debug, 10, 7).expect("建档");
        lg.write(Level::Info, "[12:00:01] 第一条");
        lg.write(Level::Error, "第二条 带 \"引号\"");
        lg.flush();
        let path = lg.path().to_path_buf();
        drop(lg);

        let (lines, total) = read_tail(&path, 5000).unwrap();
        assert!(total >= 2, "至少写了头部 + 2 条");
        let hit = lines.iter().find(|l| l.contains("第一条")).expect("第一条应在");
        let (_, lv, msg) = parse_line(hit).unwrap();
        assert_eq!(lv, "INFO");
        assert_eq!(msg, "第一条");
        assert!(lines.iter().any(|l| l.contains(r#"第二条 带 \"引号\"""#)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_keeps_only_last_lines() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bot-x.yml");
        let mut s = String::new();
        for i in 0..100 {
            s.push_str(&format!("line{i}\r\n"));
        }
        std::fs::write(&path, s).unwrap();
        let (lines, total) = read_tail(&path, 10).unwrap();
        assert_eq!(total, 100);
        assert_eq!(lines.len(), 10);
        assert_eq!(lines[9], "line99");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_files_ignores_foreign_files() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bot-a.yml"), b"x").unwrap();
        std::fs::write(dir.join("bot-b.log"), b"x").unwrap();
        std::fs::write(dir.join("readme.txt"), b"x").unwrap();
        std::fs::write(dir.join("notes.md"), b"x").unwrap();
        let files = list_files(&dir);
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"bot-a.yml"));
        assert!(names.contains(&"bot-b.log"));
        assert!(!names.contains(&"readme.txt"), "非 bot- 前缀不列");
        assert!(!names.contains(&"notes.md"), "非日志扩展名不列");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_keeps_newest_and_skips_zero_as_keep_all() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            let p = dir.join(format!("bot-{i}.yml"));
            std::fs::write(&p, b"x").unwrap();
            // 拉开修改时间，否则排序不稳定
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        let removed = cleanup(&dir, 2, 3650);
        assert_eq!(removed, 3, "5 个只留 2 个");
        assert_eq!(list_files(&dir).len(), 2);
        // 0 视为「至少留 1 个」，不是「全删」
        let removed2 = cleanup(&dir, 0, 3650);
        assert_eq!(removed2, 1);
        assert_eq!(list_files(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_logger_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(FileLogger::start(&dir, "1", false, Level::Debug, 10, 7).is_none());
        assert!(list_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn min_level_filters_verbose_lines() {
        let dir = std::env::temp_dir().join(format!("bot-filelog-lv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut lg = FileLogger::start(&dir, "1", true, Level::Warn, 10, 7).unwrap();
        lg.write(Level::Debug, "这条不该出现");
        lg.write(Level::Info, "这条也不该出现");
        lg.write(Level::Error, "这条必须出现");
        lg.flush();
        let path = lg.path().to_path_buf();
        drop(lg);
        let (lines, _) = read_tail(&path, 100).unwrap();
        assert!(!lines.iter().any(|l| l.contains("不该出现")));
        assert!(lines.iter().any(|l| l.contains("必须出现")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 建一个独立临时目录，避免测试之间互相踩。
    fn tmp_log_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bot-filelog-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_tail_chunks_matches_read_tail() {
        let dir = tmp_log_dir("chunks-match");
        let fixtures: Vec<(&str, &str)> = vec![
            ("empty", ""),
            ("single-no-nl", "hello"),
            ("single-crlf", "hello\r\n"),
            ("crlf-mixed", "a\r\nb\nc\r\nd\n"),
            ("lf-only", "1\n2\n3\n4\n"),
            ("no-trailing-nl", "x\ny\nz"),
            ("trailing-emptyish", "\n"),
        ];
        for (tag, content) in fixtures {
            let p = dir.join(format!("{tag}.txt"));
            std::fs::write(&p, content).unwrap();
            for cap in [1usize, 2, 3, 5, 100] {
                let expect = read_tail(&p, cap).unwrap();
                let got = read_tail_chunks(&p, cap).unwrap();
                assert_eq!(got, expect.0, "fixture {tag} cap {cap} 逐行不一致");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_chunks_handles_long_line_crossing_blocks() {
        let dir = tmp_log_dir("chunks-long");
        let path = dir.join("bot-long.yml");
        // 一条 200 KiB 的超长单行夹在短行之间：倒读必须跨过多个 64 KiB 块把它完整拼回来。
        let long = "L".repeat(200 * 1024);
        let mut content = String::new();
        for i in 0..50 {
            content.push_str(&format!("short{i}\n"));
        }
        content.push_str(&long);
        content.push('\n');
        content.push_str("tail-after-long\n");
        std::fs::write(&path, content).unwrap();

        for cap in [1usize, 5, 10] {
            let expect = read_tail(&path, cap).unwrap();
            let got = read_tail_chunks(&path, cap).unwrap();
            assert_eq!(got, expect.0, "cap {cap} 与 read_tail 不一致");
        }
        let lines = read_tail_chunks(&path, 10).unwrap();
        assert!(lines.iter().any(|l| *l == long), "超长行必须一字不差地出现");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_chunks_multibyte_across_block_boundary() {
        let dir = tmp_log_dir("chunks-utf8");
        let path = dir.join("bot-utf8.yml");
        // 构造让 3 字节中文「中」的第二个字节正好落在 64 KiB 块边界上：
        // 从末尾倒读时第一块覆盖 [len-65536, len)，边界即 len-65536。
        // 令「中」占 [k, k+3)，要求 k+1 == len-65536，即「中」之后还有 65534 字节到 EOF。
        let mut content = String::from("前置行\n"); // 10 字节，让「中」自成一行
        let k = content.len() as u64;
        content.push('中');
        content.push_str(&"B".repeat(65533)); // 与「中」共同组成一条跨边界、长于 64 KiB 的单行
        content.push('\n');
        let len = content.len() as u64;
        let boundary = len - 65536;
        assert!(
            boundary > k && boundary < k + 3,
            "构造错误：块边界 {boundary} 未落在「中」({k}..{}) 内",
            k + 3
        );
        std::fs::write(&path, content.as_bytes()).unwrap();

        let expect = read_tail(&path, 10).unwrap();
        let got = read_tail_chunks(&path, 10).unwrap();
        assert_eq!(got, expect.0);
        let joined = got.join("\n");
        assert!(joined.contains('中'), "中文行必须完整出现");
        assert!(!joined.contains('\u{FFFD}'), "不得出现替换字符（多字节被拦腰切断）");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn count_lines_matches_read_tail_total() {
        let dir = tmp_log_dir("count-lines");
        let path = dir.join("bot-count.yml");
        for content in [
            "",
            "a",
            "a\n",
            "a\nb\nc\n",
            "a\nb\nc",
            "\n",
            "x\r\ny\r\n",
            "line0\nline1\nline2",
        ] {
            std::fs::write(&path, content.as_bytes()).unwrap();
            let (_, total) = read_tail(&path, 10).unwrap();
            let counted = count_lines(&path).unwrap();
            assert_eq!(counted, total, "content: {content:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_chunks_missing_file_errors() {
        let dir = tmp_log_dir("chunks-missing");
        let path = dir.join("does-not-exist.yml");
        assert!(read_tail_chunks(&path, 10).is_err());
        assert!(count_lines(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_chunks_matches_read_tail_on_1mib_synthetic() {
        let dir = tmp_log_dir("chunks-1mib");
        let path = dir.join("bot-1mib.yml");
        let mut content = String::with_capacity(1024 * 1024);
        let mut i = 0u64;
        while content.len() < 1024 * 1024 {
            // 混入中文与超长行，逼倒读路径覆盖跨块与多字节拼接。
            if i % 17 == 0 {
                content.push_str(&format!("长行{} {}", i, "中".repeat(64)));
            } else {
                content.push_str(&format!("普通行{i} 日志内容"));
            }
            content.push_str("\r\n");
            i += 1;
        }
        std::fs::write(&path, content).unwrap();

        for cap in [1usize, 500, 5000, 20000] {
            let expect = read_tail(&path, cap).unwrap();
            let got = read_tail_chunks(&path, cap).unwrap();
            assert_eq!(got, expect.0, "cap {cap} 与 read_tail 不一致");
        }
        let counted = count_lines(&path).unwrap();
        let (_, total) = read_tail(&path, 1).unwrap();
        assert_eq!(counted, total, "count_lines 与 read_tail total 不一致");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 32 MiB 级合成日志上的慢速全量比对（默认忽略，跑通性能也可直接看数值）。
    #[test]
    #[ignore]
    fn read_tail_chunks_matches_read_tail_on_32mib_synthetic() {
        let dir = tmp_log_dir("chunks-32mib");
        let path = dir.join("bot-32mib.yml");
        let mut content = String::with_capacity(32 * 1024 * 1024);
        let mut i = 0u64;
        while content.len() < 32 * 1024 * 1024 {
            content.push_str(&format!("- {{time: \"2026-12-01 12:00:00.000\", level: \"INFO\", msg: \"第 {i} 条日志内容，中文混合 测试\"}}\r\n"));
            i += 1;
        }
        std::fs::write(&path, content).unwrap();

        let t0 = std::time::Instant::now();
        let (tail_lines, tail_total) = read_tail(&path, 5000).unwrap();
        let t1 = std::time::Instant::now();
        let chunk_lines = read_tail_chunks(&path, 5000).unwrap();
        let t2 = std::time::Instant::now();
        let counted = count_lines(&path).unwrap();
        let t3 = std::time::Instant::now();

        assert_eq!(chunk_lines, tail_lines, "32 MiB 上倒序分块与整读逐行一致");
        assert_eq!(counted, tail_total, "count_lines 与 read_tail total 一致");
        eprintln!(
            "32MiB: read_tail={:?} read_tail_chunks={:?} count_lines={:?} total={counted}",
            t1 - t0,
            t2 - t1,
            t3 - t2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
