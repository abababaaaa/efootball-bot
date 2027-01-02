//! 更新应用器：下载新版 → 校验 → 原子交换 → 重启。
//!
//! ## 为什么是「改名交换」而不是复制覆盖
//!
//! Windows 允许**重命名正在运行的 exe**（只禁止删除和覆盖）。所以先把当前 exe
//! 改名成 `*.old`，再把新 exe 移到原路径 —— 两步各自瞬时完成，任何一步失败都能把
//! `.old` 移回来，本进程始终在内存里跑着、用户无感。
//!
//! 而 `copy /Y` 覆盖一旦失败或截断，旧版已经被毁了，只能靠批处理死循环赌杀软放手
//! ——「更新完旧版复活」那类事故就是这么来的。
//!
//! ## 为什么不用 taskkill
//!
//! 按映像名强杀会连坐用户开的同名便携副本，而且是硬中断（引擎可能正写着配置）。
//! 这里的流程是：本进程自己走正常退出（存配置 → 停引擎 → 恢复手柄），新实例带
//! `--updated` 参数启动并轮询等单实例锁释放。
//!
//! ## 备份的处置
//!
//! 旧实例释放单例锁后观察新实例首次界面心跳。过早退出则还原，超时保留备份。

use std::path::{Path, PathBuf};

/// 更新重启的新实例参数（新进程据此等待旧实例退出并做收尾）。
pub const UPDATED_ARG: &str = "--updated";
/// 旧版本备份后缀（跟随原文件名，如 `PitchConsole.exe.old`）。
pub const OLD_SUFFIX: &str = ".old";

/// 新实例启动时该对备份做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizeAction {
    /// 都在 —— 新版本已经在跑，延迟删备份。
    DeleteOld,
    /// 只有备份 —— 上次交换被打断（掉电等），还原备份救命。
    RestoreOld,
    /// 其余无事可做。
    None,
}

/// 按 exe / 备份的存在性决定启动收尾（四象限里的三格，`(false, false)` 归 None）。
pub fn decide_finalize(exe_exists: bool, old_exists: bool) -> FinalizeAction {
    match (exe_exists, old_exists) {
        (true, true) => FinalizeAction::DeleteOld,
        (false, true) => FinalizeAction::RestoreOld,
        _ => FinalizeAction::None,
    }
}

/// `PitchConsole.exe` → `PitchConsole.exe.old`。
pub fn old_path_for(exe: &Path) -> PathBuf {
    let mut s = exe.as_os_str().to_os_string();
    s.push(OLD_SUFFIX);
    PathBuf::from(s)
}

/// 判断一个文件名是不是 `exe_path` 的备份名。
///
/// 识别两种（都必须是「exe 名 + 固定后缀」，其余文件一律不算，避免误删）：
/// - `<exe_name>.old`（默认后缀）；
/// - `<exe_name>.<数字PID>.old`（`swap_exe` 在默认名被占用时顺延的 PID 后缀名）。
pub fn is_backup_for(exe_path: &Path, candidate_name: &str) -> bool {
    let Some(name) = exe_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(rest) = candidate_name.strip_prefix(name) else {
        return false;
    };
    if rest == OLD_SUFFIX {
        return true;
    }
    let Some(pid_part) = rest
        .strip_prefix('.')
        .and_then(|s| s.strip_suffix(OLD_SUFFIX))
    else {
        return false;
    };
    !pid_part.is_empty() && pid_part.bytes().all(|b| b.is_ascii_digit())
}

/// 流式计算一个文件的 SHA256（小写十六进制）。
///
/// 更新包动辄几十 MB，`std::fs::read` 会把整份一次读进内存；这里用 64 KiB 缓冲分块
/// 喂给 hasher，内存占用与文件大小无关。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// 只读文件前 `prefix.len()` 字节，判断是否以 `prefix` 开头；不足返回 `Ok(false)`。
///
/// 供「验 MZ / 验 PK」这类只关心魔数、不关心体积的场合使用，避免把整份大文件读进内存。
pub fn file_starts_with(path: &Path, prefix: &[u8]) -> std::io::Result<bool> {
    use std::io::Read;
    if prefix.is_empty() {
        return Ok(true);
    }
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; prefix.len()];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled == buf.len() && buf.as_slice() == prefix)
}

/// 原子交换：当前 exe → `*.old`，新 exe → 原路径。
///
/// 第二步失败会把 `*.old` 移回原位（本进程在内存里跑着，磁盘状态复原，用户无感）。
/// 连回滚都失败时返回错误并说明「原路径已缺失」—— 那种情况只能靠下次启动的
/// `RestoreOld` 分支救命。
pub fn swap_exe(exe_path: &Path, new_exe: &Path) -> Result<PathBuf, String> {
    let default_old = old_path_for(exe_path);
    // 上一轮的备份若还在（新版本启动即崩没删掉、或正被旧进程/杀软短暂占用），先尝试清理；
    // 若默认 `.old` 无法删除，则顺延使用带 PID 的备份名，避免 `rename` 因目标被占而报 os error 5。
    let old = if default_old.exists() && std::fs::remove_file(&default_old).is_err() {
        let mut s = exe_path.as_os_str().to_os_string();
        s.push(format!(".{}{OLD_SUFFIX}", std::process::id()));
        let alt = PathBuf::from(s);
        let _ = std::fs::remove_file(&alt);
        alt
    } else {
        default_old
    };

    rename_retry(exe_path, &old).map_err(|e| format!("把当前版本改名为备份失败：{e}"))?;

    if let Err(e) = rename_retry(new_exe, exe_path) {
        // 回滚
        return match rename_retry(&old, exe_path) {
            Ok(()) => Err(format!(
                "新版本移入原路径失败（{e}），已回滚，当前版本继续运行"
            )),
            Err(re) => Err(format!(
                "新版本移入原路径失败（{e}），回滚也失败（{re}），请从 {} 还原",
                old.display()
            )),
        };
    }
    Ok(old)
}

fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for _ in 0..8 {
        match std::fs::rename(from, to) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            r => return r,
        }
    }
    std::fs::rename(from, to)
}

pub fn update_log(exe: &Path, message: &str) {
    use std::io::Write;
    let path = exe.with_file_name("data-beta").join("last-update.log");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{:?} {message}", std::time::SystemTime::now());
    }
}

fn restore(exe: &Path, old: &Path) -> Result<(), String> {
    // 只还原本次交换返回的备份，避免误拿上一轮的 .old。
    if !old.is_file() {
        return Err("本次更新的备份已不存在".into());
    }
    rename_retry(old, exe).map_err(|e| format!("恢复失败：{e}，备份在 {}", old.display()))
}

struct Pending {
    child: std::process::Child,
    exe: PathBuf,
    old: PathBuf,
    ready: PathBuf,
    expected: String,
    backup_hash: String,
}

static PENDING: std::sync::Mutex<Option<Pending>> = std::sync::Mutex::new(None);

fn ready_path(exe: &Path, pid: u32) -> PathBuf {
    exe.with_file_name("data-beta")
        .join(format!("update-ready-{pid}"))
}

// ---- 备份记录（data-beta/update-backup.json） ----
//
// 只记录「本轮更新精确交换出去的备份路径 + 状态 + 时间戳」，供启动收尾 / 延迟回收
// 精确认到该删哪一个、该还原哪一个，避免误拿别的 `.old` 或 PID 后缀备份。

fn backup_record_path(exe: &Path) -> PathBuf {
    exe.with_file_name("data-beta").join("update-backup.json")
}

fn read_backup_records(exe: &Path) -> serde_json::Map<String, serde_json::Value> {
    let text = std::fs::read_to_string(backup_record_path(exe)).unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_backup_records(exe: &Path, records: &serde_json::Map<String, serde_json::Value>) {
    let path = backup_record_path(exe);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, serde_json::to_string_pretty(records).unwrap_or_default());
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn record_backup(exe: &Path, backup: &Path, status: &str) {
    let mut records = read_backup_records(exe);
    records.insert(
        backup.to_string_lossy().into_owned(),
        serde_json::json!({ "status": status, "timestamp": now_secs() }),
    );
    write_backup_records(exe, &records);
}

fn forget_backup(exe: &Path, backup: &Path) {
    let mut records = read_backup_records(exe);
    records.remove(&backup.to_string_lossy().into_owned());
    write_backup_records(exe, &records);
}

/// 记录里状态为 `"pending"` 的备份绝对路径集合（`cleanup_stale` 据此跳过它们）。
fn pending_backup_paths(exe: &Path) -> std::collections::HashSet<PathBuf> {
    let mut set = std::collections::HashSet::new();
    for (key, entry) in read_backup_records(exe) {
        if entry.get("status").and_then(|s| s.as_str()) == Some("pending") {
            set.insert(PathBuf::from(key));
        }
    }
    set
}

/// 找出本次该处置的备份：优先记录里的精确路径，其次默认 `.old`，再其次 PID 后缀备份。
fn find_backup_candidate(exe_path: &Path) -> Option<PathBuf> {
    for key in read_backup_records(exe_path).keys() {
        let p = PathBuf::from(key);
        if p.is_file() {
            return Some(p);
        }
    }
    let default = old_path_for(exe_path);
    if default.is_file() {
        return Some(default);
    }
    if let Some(dir) = exe_path.parent() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_backup_for(exe_path, &name) && entry.path().is_file() {
                    return Some(entry.path());
                }
            }
        }
    }
    None
}

pub fn launch_new_version(exe: &Path, old: PathBuf, expected: &str) -> Result<(), String> {
    let digest = sha256_file(&old);
    if digest.is_err() || sha256_file(exe).as_deref() != Ok(expected) {
        restore(exe, &old)?;
        return Err("启动前复核失败，已还原旧版".into());
    }
    let ready = ready_path(exe, std::process::id());
    let _ = std::fs::remove_file(&ready);
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(UPDATED_ARG)
        .env("EBOT_UPDATE_PARENT", std::process::id().to_string());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    // GUI 已经完成提权，使用子进程句柄监测早退。主程序使用分离式 Job。
    match cmd.spawn() {
        Ok(child) => {
            record_backup(exe, &old, "pending");
            *PENDING.lock().unwrap() = Some(Pending {
                child,
                old,
                ready,
                exe: exe.to_owned(),
                expected: expected.to_owned(),
                backup_hash: digest?,
            });
            Ok(())
        }
        Err(e) => {
            restore(exe, &old)?;
            Err(format!("新版本启动失败，已恢复旧版：{e}"))
        }
    }
}

pub fn monitoring() -> bool {
    PENDING.lock().unwrap().is_some()
}

pub fn acknowledge_startup() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Some(pid) = std::env::var("EBOT_UPDATE_PARENT")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        let _ = std::fs::write(ready_path(&exe, pid), std::process::id().to_string());
    } else {
        // 兼容没有启动监测的旧版本。
        let _ = finalize_after_update(&exe);
    }
}

/// GPUI 事件循环结束且单例锁释放后调用。只处理已退出子进程，超时不杀进程。
pub fn finish_handoff() {
    let Some(p) = PENDING.lock().unwrap().take() else {
        return;
    };
    watch(p, |exe| std::process::Command::new(exe).spawn().map(|_| ()));
}

fn watch(mut p: Pending, relaunch: impl FnOnce(&Path) -> std::io::Result<()>) {
    let child_id = p.child.id().to_string();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(35);
    while std::time::Instant::now() < until {
        let exited = p.child.try_wait();
        if std::fs::read_to_string(&p.ready).ok().as_ref() == Some(&child_id) {
            let _ = std::fs::remove_file(&p.ready);
            record_backup(&p.exe, &p.old, "ready");
            update_log(&p.exe, "新版界面已就绪");
            return;
        }
        match exited {
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(150)),
            Ok(Some(_)) => {
                if sha256_file(&p.exe).as_deref() != Ok(p.expected.as_str())
                    || sha256_file(&p.old).as_deref() != Ok(p.backup_hash.as_str())
                {
                    update_log(&p.exe, "程序文件已变化，停止自动回滚");
                    return;
                }
                match restore(&p.exe, &p.old) {
                    Ok(()) => {
                        forget_backup(&p.exe, &p.old);
                        update_log(&p.exe, "新版启动早退，已还原并尝试重启旧版");
                        if let Err(e) = relaunch(&p.exe) {
                            update_log(&p.exe, &format!("旧版重启失败：{e}"));
                        }
                    }
                    Err(e) => update_log(&p.exe, &e),
                }
                return;
            }
            Err(_) => break,
        }
    }
    update_log(&p.exe, "未取得新版启动确认，保留备份");
}

/// 新实例启动收尾：优先用记录里的精确备份，其次默认 `.old`，再其次 PID 后缀备份。
///
/// 返回一句给日志用的话（`None` 表示什么都没做）。
pub fn finalize_after_update(exe_path: &Path) -> Option<String> {
    let backup = find_backup_candidate(exe_path)?;
    if exe_path.is_file() {
        let exe = exe_path.to_path_buf();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(10));
            if std::fs::remove_file(&backup).is_ok() {
                forget_backup(&exe, &backup);
            }
        });
        Some("新版本启动成功，10 秒后清理旧版备份".to_string())
    } else {
        match std::fs::rename(&backup, exe_path) {
            Ok(()) => {
                forget_backup(exe_path, &backup);
                Some(format!(
                    "检测到上次更新中断，已从 {} 还原程序本体",
                    backup.display()
                ))
            }
            Err(e) => Some(format!("还原备份失败：{e}")),
        }
    }
}

/// 清理历史更新残留（启动时后台调用，失败静默）：
/// - `temp_root` 下**仅**以 `staging-` 开头且超过 24 小时的目录（绝不碰通用临时目录下
///   的无关目录）；
/// - exe 旁满足 `is_backup_for` 且超过 24 小时的备份（跳过记录里 `pending` 的）。
pub fn cleanup_stale(temp_root: &Path, exe_path: &Path) -> usize {
    cleanup_stale_with_age(temp_root, exe_path, std::time::Duration::from_secs(24 * 3600))
}

fn cleanup_stale_with_age(
    temp_root: &Path,
    exe_path: &Path,
    max_age: std::time::Duration,
) -> usize {
    let mut removed = 0;

    if temp_root.is_dir() {
        if let Ok(rd) = std::fs::read_dir(temp_root) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let is_staging = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("staging-"))
                    .unwrap_or(false);
                if !is_staging {
                    continue;
                }
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|age| age > max_age)
                    .unwrap_or(false);
                if stale && std::fs::remove_dir_all(&p).is_ok() {
                    removed += 1;
                }
            }
        }
    }

    let pending = pending_backup_paths(exe_path);
    if let Some(dir) = exe_path.parent() {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_backup_for(exe_path, &name) {
                    continue;
                }
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|age| age > max_age)
                    .unwrap_or(false);
                if !stale {
                    continue;
                }
                if pending.contains(&p) {
                    continue;
                }
                if std::fs::remove_file(&p).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// 延迟回收记录里 `status == "ready"` 的精确备份。
///
/// - 只删记录里精确指向的文件，绝不删 `pending`；
/// - 本机 exe 不在时不动（那可能是要还原的现场）；
/// - 距标记 `ready` 超过保留期（默认 10 秒，可用 `EBOT_BACKUP_RETENTION_SECS` 调）才删，
///   给「刚确认 ready、父进程还在收尾」留出窗口。
pub fn reclaim_ready_backup(exe_path: &Path) -> usize {
    let retention = std::env::var("EBOT_BACKUP_RETENTION_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(10);
    reclaim_ready_backup_with_retention(exe_path, retention)
}

fn reclaim_ready_backup_with_retention(exe_path: &Path, retention_secs: u64) -> usize {
    let records = read_backup_records(exe_path);
    if records.is_empty() {
        return 0;
    }
    let now = now_secs();
    let mut removed = 0usize;
    let mut keep = serde_json::Map::new();
    for (key, entry) in records {
        if entry.get("status").and_then(|s| s.as_str()) != Some("ready") {
            keep.insert(key, entry);
            continue;
        }
        if !exe_path.is_file() {
            keep.insert(key, entry);
            continue;
        }
        let backup = PathBuf::from(&key);
        if !backup.exists() {
            removed += 1; // 文件已被别的清理路径删掉，只剩空记录
            continue;
        }
        let ts = entry.get("timestamp").and_then(|t| t.as_u64()).unwrap_or(0);
        if now.saturating_sub(ts) >= retention_secs && std::fs::remove_file(&backup).is_ok() {
            removed += 1;
            continue;
        }
        keep.insert(key, entry);
    }
    if removed > 0 {
        write_backup_records(exe_path, &keep);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finalize_decision_covers_four_quadrants() {
        assert_eq!(decide_finalize(true, true), FinalizeAction::DeleteOld);
        assert_eq!(decide_finalize(false, true), FinalizeAction::RestoreOld);
        assert_eq!(decide_finalize(true, false), FinalizeAction::None);
        assert_eq!(decide_finalize(false, false), FinalizeAction::None);
    }

    #[test]
    fn old_path_appends_suffix_after_extension() {
        // 注意是 `PitchConsole.exe.old` 而不是 `PitchConsole.old`：用户可能开多个
        // 带括号的副本，后缀必须在最后才能保证一对一。
        assert_eq!(
            old_path_for(Path::new("D:/x/PitchConsole.exe")),
            PathBuf::from("D:/x/PitchConsole.exe.old")
        );
        assert_eq!(
            old_path_for(Path::new("D:/x/PitchConsole (8).exe")),
            PathBuf::from("D:/x/PitchConsole (8).exe.old")
        );
    }

    #[test]
    fn sha256_matches_known_value() {
        let dir = std::env::temp_dir().join(format!("applier-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"abc").unwrap();
        // echo -n abc | sha256sum
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_moves_old_aside_and_rolls_back_on_failure() {
        let dir = std::env::temp_dir().join(format!("applier-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, b"old").unwrap();

        // 新文件不存在 → 第二步失败 → 必须回滚，原路径仍然可读且内容未变
        let missing = dir.join("nope.exe");
        let err = swap_exe(&exe, &missing).unwrap_err();
        assert!(err.contains("已回滚"), "实际：{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");

        // 正常交换
        let new = dir.join("new.exe");
        std::fs::write(&new, b"new").unwrap();
        swap_exe(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path_for(&exe)).unwrap(), b"old");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn child_exit_before_ack_restores_exact_backup() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("handoff-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("demo.exe");
        let old = dir.join("demo.exe.123.old");
        let ready = dir.join("ack");
        for ack in [false, true] {
            fs::write(&exe, b"new").unwrap();
            fs::write(&old, b"old").unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--list")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            child.wait().unwrap();
            if ack {
                fs::write(&ready, child.id().to_string()).unwrap();
            }
            let mut restarted = false;
            watch(
                Pending {
                    child,
                    exe: exe.clone(),
                    old: old.clone(),
                    ready: ready.clone(),
                    expected: sha256_file(&exe).unwrap(),
                    backup_hash: sha256_file(&old).unwrap(),
                },
                |_| {
                    restarted = true;
                    Ok(())
                },
            );
            assert_eq!(restarted, !ack);
            assert_eq!(fs::read(&exe).unwrap(), if ack { b"new" } else { b"old" });
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_branch_puts_backup_in_place() {
        let dir = std::env::temp_dir().join(format!("applier-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        // 只留备份、原路径缺失 → 上次交换被打断的现场
        std::fs::write(old_path_for(&exe), b"backup").unwrap();
        let note = finalize_after_update(&exe).unwrap();
        assert!(note.contains("还原"), "实际：{note}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"backup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_starts_with_reads_only_prefix() {
        let dir = std::env::temp_dir().join(format!("applier-prefix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let empty = dir.join("empty.bin");
        std::fs::write(&empty, b"").unwrap();
        assert!(!file_starts_with(&empty, b"MZ").unwrap());

        let truncated = dir.join("trunc.bin");
        std::fs::write(&truncated, b"M").unwrap();
        assert!(!file_starts_with(&truncated, b"MZ").unwrap());

        let mz = dir.join("pe.exe");
        std::fs::write(&mz, b"MZ\x90\x00rest").unwrap();
        assert!(file_starts_with(&mz, b"MZ").unwrap());

        let pk = dir.join("zip.zip");
        std::fs::write(&pk, b"PK\x03\x04").unwrap();
        assert!(!file_starts_with(&pk, b"MZ").unwrap());
        assert!(file_starts_with(&pk, b"PK").unwrap());

        // 空前缀恒真（不做无谓的读）
        assert!(file_starts_with(&empty, b"").unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_backup_for_recognises_default_and_pid_suffix() {
        let exe = Path::new("D:/x/PitchConsole.exe");
        assert!(is_backup_for(exe, "PitchConsole.exe.old"));
        assert!(is_backup_for(exe, "PitchConsole.exe.12345.old"));
        // 无关文件 / 前缀撞名但后缀不对 / 非数字 PID / exe 自身都不算
        assert!(!is_backup_for(exe, "PitchConsole.exe"));
        assert!(!is_backup_for(exe, "Other.exe.old"));
        assert!(!is_backup_for(exe, "PitchConsole.exe.old.bak"));
        assert!(!is_backup_for(exe, "PitchConsole.exe.abc.old"));
        assert!(!is_backup_for(exe, "PitchConsole.exe.12"));
    }

    #[test]
    fn cleanup_stale_targets_only_staging_dirs_and_backups() {
        let dir = std::env::temp_dir().join(format!("applier-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let temp_root = dir.join("tmp");
        std::fs::create_dir_all(&temp_root).unwrap();
        let staging = temp_root.join("staging-old");
        std::fs::create_dir_all(&staging).unwrap();
        let unrelated = temp_root.join("unrelated-keep");
        std::fs::create_dir_all(&unrelated).unwrap();

        let exe = dir.join("demo.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let pid_backup = dir.join("demo.exe.999.old");
        std::fs::write(&pid_backup, b"stale").unwrap();
        let pending_backup = dir.join("demo.exe.888.old");
        std::fs::write(&pending_backup, b"pending").unwrap();
        record_backup(&exe, &pending_backup, "pending");

        // 用零保留期把「年龄判断」整体绕过，专门验证「筛选范围」对不对。
        let removed = cleanup_stale_with_age(&temp_root, &exe, std::time::Duration::ZERO);
        assert!(removed >= 2, "实际移除 {removed}");
        assert!(!staging.exists(), "staging-* 目录应被清理");
        assert!(unrelated.exists(), "无关临时目录绝不能被删");
        assert!(!pid_backup.exists(), "超期 PID 后缀备份应被清理");
        assert!(pending_backup.exists(), "pending 备份绝不能删");
        assert!(exe.exists(), "程序本体不能动");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reclaim_ready_backup_removes_exact_record_only() {
        let dir = std::env::temp_dir().join(format!("applier-reclaim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("demo.exe");
        std::fs::write(&exe, b"exe").unwrap();

        let ready = dir.join("demo.exe.777.old");
        std::fs::write(&ready, b"ready").unwrap();
        let pending = dir.join("demo.exe.666.old");
        std::fs::write(&pending, b"pending").unwrap();
        record_backup(&exe, &ready, "ready");
        record_backup(&exe, &pending, "pending");

        let removed = reclaim_ready_backup_with_retention(&exe, 0);
        assert_eq!(removed, 1);
        assert!(!ready.exists(), "ready 精确备份应被回收");
        assert!(pending.exists(), "pending 备份绝不能删");
        let records = read_backup_records(&exe);
        assert!(records.contains_key(&pending.to_string_lossy().into_owned()));
        assert!(!records.contains_key(&ready.to_string_lossy().into_owned()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_ack_records_backup_as_ready() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("applier-ready-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("demo.exe");
        let old = dir.join("demo.exe.42.old");
        let ready = dir.join("ack");
        fs::write(&exe, b"new").unwrap();
        fs::write(&old, b"old").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        fs::write(&ready, child.id().to_string()).unwrap();
        watch(
            Pending {
                child,
                exe: exe.clone(),
                old: old.clone(),
                ready: ready.clone(),
                expected: sha256_file(&exe).unwrap(),
                backup_hash: sha256_file(&old).unwrap(),
            },
            |_| Ok(()),
        );
        // 备份仍在（watch 确认 ready 后不删，交由延迟回收），但记录已标为 ready。
        assert!(old.exists());
        let records = read_backup_records(&exe);
        let entry = records
            .get(&old.to_string_lossy().into_owned())
            .expect("应有备份记录");
        assert_eq!(entry.get("status").and_then(|s| s.as_str()), Some("ready"));
        fs::remove_dir_all(dir).unwrap();
    }
}
