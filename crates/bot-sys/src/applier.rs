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

/// 把一个字节序列的 SHA256 算成小写十六进制。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let data = std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    let digest = Sha256::digest(&data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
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

/// 新实例启动收尾：按四象限处理 `.old`，删备份延迟 10 秒。
///
/// 返回一句给日志用的话（`None` 表示什么都没做）。
pub fn finalize_after_update(exe_path: &Path) -> Option<String> {
    let old = old_path_for(exe_path);
    let action = decide_finalize(exe_path.is_file(), old.is_file());
    match action {
        FinalizeAction::DeleteOld => {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(10));
                let _ = std::fs::remove_file(&old);
            });
            Some("新版本启动成功，10 秒后清理旧版备份".to_string())
        }
        FinalizeAction::RestoreOld => match std::fs::rename(&old, exe_path) {
            Ok(()) => Some(format!(
                "检测到上次更新中断，已从 {OLD_SUFFIX} 还原程序本体"
            )),
            Err(e) => Some(format!("还原备份失败：{e}")),
        },
        FinalizeAction::None => None,
    }
}

/// 清理历史更新残留（启动时后台调用，失败静默）：
/// - 临时下载目录超过 24 小时的；
/// - exe 旁 `.old` 备份超过 24 小时的（正常由新实例启动 10 秒后清）。
pub fn cleanup_stale(temp_root: &Path, exe_path: &Path) -> usize {
    let mut removed = 0;
    let day = std::time::Duration::from_secs(24 * 3600);
    if temp_root.is_dir() {
        if let Ok(rd) = std::fs::read_dir(temp_root) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|age| age > day)
                    .unwrap_or(false);
                if old && std::fs::remove_dir_all(&p).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    let old = old_path_for(exe_path);
    if old.is_file() {
        let stale = std::fs::metadata(&old)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|age| age > day)
            .unwrap_or(false);
        if stale && std::fs::remove_file(&old).is_ok() {
            removed += 1;
        }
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
}
