//! 旧版 C#（`EfootballBotBeta.exe`）残留清理。
//!
//! ## 背景
//!
//! 旧版 C# 曾创建登录触发的 Windows 计划任务：
//! - `EfootballBotPadHide` -> `wscript.exe "%LOCALAPPDATA%\EfootballBot\pad-pad-hide.vbs"`
//! - `EfootballBotPadRestore` -> `wscript.exe "%LOCALAPPDATA%\EfootballBot\pad-pad-restore.vbs"`
//! - 以及可能残留的 `EfootballBot-ChildSession-*` 计划任务
//!
//! 用户升级到 Rust 正式版（`Ebot-r`）并删除旧版 C# 后，每次登录 Windows 都会弹出
//! Windows Script Host `80070002`（系统找不到指定的文件）报错弹窗。
//! Rust 版已完全改为进程内 `bot-padctl` 直接接管与恢复手柄，不再使用计划任务或 `.vbs`。
//!
//! ## 安全约束
//!
//! - 仅在管理员权限下执行（`Ebot-r` 正常 GUI 模式已自提权），避免半清理；
//! - 计划任务仅匹配根路径 `\` 下的精确任务名及 `EfootballBot-ChildSession-` 前缀，不碰子目录任务；
//! - 本地目录仅删除已知的两个 `.vbs` 垫片文件，且仅在目录已空时尝试删除目录，绝不递归误删其他文件；
//! - 建议在后台线程调用，零首屏阻塞。

use std::path::Path;

/// 旧版 C# 固定名称的计划任务与其对应的 `.vbs` 启动垫片（根路径 `\` 下）。
const LEGACY_TASK_VBS_PAIRS: &[(&str, &str)] = &[
    ("EfootballBotPadHide", "pad-pad-hide.vbs"),
    ("EfootballBotPadRestore", "pad-pad-restore.vbs"),
];

/// 旧版 C# 动态命名的子会话计划任务前缀（根路径 `\` 下）。
const LEGACY_CHILD_SESSION_PREFIX: &str = "EfootballBot-ChildSession-";

/// 清理结果汇总。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LegacyCleanupReport {
    /// 成功删除的旧版计划任务名（不含前导 `\`）。
    pub deleted_tasks: Vec<String>,
    /// 成功删除的旧版 `.vbs` 文件名。
    pub deleted_files: Vec<String>,
    /// `%LOCALAPPDATA%\EfootballBot` 空目录是否已移除。
    pub removed_dir: bool,
}

impl LegacyCleanupReport {
    pub fn is_empty(&self) -> bool {
        self.deleted_tasks.is_empty() && self.deleted_files.is_empty() && !self.removed_dir
    }
}

/// 从 `schtasks /query /fo CSV /nh` 的输出中筛选属于旧版 C# 的根级计划任务名。
///
/// CSV 首列格式在各语言 Windows 上均为 `"\TaskName"` 或 `"\SubDir\TaskName"`。
/// 仅匹配根级任务（剥掉前导 `\` 后不含 `\`），避免触碰任何子目录任务。
pub(crate) fn parse_legacy_tasks_from_csv(csv: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen_lower = Vec::new();

    for raw_line in csv.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let first_col = if let Some(rest) = line.strip_prefix('"') {
            match rest.find('"') {
                Some(end) => &rest[..end],
                None => continue,
            }
        } else {
            line.split(',').next().unwrap_or("")
        };

        let task_name = first_col.trim().trim_start_matches('\\');
        if task_name.is_empty() || task_name.contains('\\') {
            continue;
        }

        let is_legacy = LEGACY_TASK_VBS_PAIRS
            .iter()
            .any(|(fixed, _)| task_name.eq_ignore_ascii_case(fixed))
            || task_name
                .get(..LEGACY_CHILD_SESSION_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(LEGACY_CHILD_SESSION_PREFIX));

        if !is_legacy {
            continue;
        }

        let lower = task_name.to_ascii_lowercase();
        if !seen_lower.contains(&lower) {
            seen_lower.push(lower);
            found.push(task_name.to_string());
        }
    }

    found
}

/// 根据计划任务删除失败清单，返回允许安全删除的 `.vbs` 文件名列表。
///
/// 若某固定登录任务删除失败，必须保留它引用的 `.vbs` 文件，避免活动任务指向缺失脚本反而制造报错。
pub(crate) fn safe_vbs_files_to_remove(failed_tasks: &[String]) -> Vec<&'static str> {
    LEGACY_TASK_VBS_PAIRS
        .iter()
        .filter(|(task, _)| !failed_tasks.iter().any(|f| f.eq_ignore_ascii_case(task)))
        .map(|(_, vbs)| *vbs)
        .collect()
}

/// 清理指定目录中允许删除的旧版 `.vbs` 垫片；若目录随后为空则一并移除目录。
pub(crate) fn cleanup_legacy_vbs_in_dir(dir: &Path, allowed_files: &[&str]) -> (Vec<String>, bool) {
    if !dir.is_dir() {
        return (Vec::new(), false);
    }

    let mut deleted_files = Vec::new();
    for file_name in allowed_files {
        let path = dir.join(file_name);
        if path.is_file() && std::fs::remove_file(&path).is_ok() {
            deleted_files.push((*file_name).to_string());
        }
    }

    // `remove_dir` 仅在目录完全为空时成功，绝不会误删用户或其他程序留下的文件。
    let removed_dir = std::fs::remove_dir(dir).is_ok();
    (deleted_files, removed_dir)
}

/// 检测并静默清理旧版 C# 残留的计划任务与 `.vbs` 垫片。
///
/// 幂等、静默失败：任何系统命令失败都不会影响主程序正常启动。
#[cfg(windows)]
pub fn cleanup_legacy_artifacts() -> LegacyCleanupReport {
    use std::time::Duration;

    if !crate::shell::is_elevated() {
        return LegacyCleanupReport::default();
    }

    let mut report = LegacyCleanupReport::default();

    // 1. 先查后删计划任务：单次 `schtasks /query` 即可覆盖固定名与 `ChildSession-*`，
    //    在干净机器上不会额外派生任何 `/delete` 子进程。
    //    若查询超时或失败，直接返回并保留 `.vbs`，避免留下指向缺失脚本的活动登录任务。
    let query = crate::exec::run(
        "schtasks",
        &["/query", "/fo", "CSV", "/nh"],
        Duration::from_secs(10),
    );
    if query.timed_out || query.status != 0 {
        return report;
    }

    let mut failed_tasks = Vec::new();
    let tasks = parse_legacy_tasks_from_csv(&query.text);
    for task in tasks {
        let del = crate::exec::run(
            "schtasks",
            &["/delete", "/tn", &task, "/f"],
            Duration::from_secs(5),
        );
        if !del.timed_out && del.status == 0 {
            report.deleted_tasks.push(task);
        } else {
            failed_tasks.push(task);
        }
    }

    // 2. 仅删除「对应计划任务已不存在或已成功删除」的 `.vbs` 垫片与空目录。
    let safe_vbs = safe_vbs_files_to_remove(&failed_tasks);
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let legacy_dir = Path::new(&local_app_data).join("EfootballBot");
        let (deleted_files, removed_dir) = cleanup_legacy_vbs_in_dir(&legacy_dir, &safe_vbs);
        report.deleted_files = deleted_files;
        report.removed_dir = removed_dir;
    }

    report
}

#[cfg(not(windows))]
pub fn cleanup_legacy_artifacts() -> LegacyCleanupReport {
    LegacyCleanupReport::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_legacy_tasks_matches_fixed_and_child_session_root_only() {
        let csv = concat!(
            "\"\\EfootballBotPadHide\",\"N/A\",\"Ready\"\n",
            "\"\\EfootballBotPadRestore\",\"N/A\",\"Ready\"\n",
            "\"\\EfootballBot-ChildSession-14860-072544\",\"N/A\",\"Ready\"\n",
            "\"\\Microsoft\\Windows\\EfootballBotPadHide\",\"N/A\",\"Ready\"\n",
            "\"\\OtherTask\",\"N/A\",\"Ready\"\n",
        );

        let tasks = parse_legacy_tasks_from_csv(csv);
        assert_eq!(
            tasks,
            vec![
                "EfootballBotPadHide",
                "EfootballBotPadRestore",
                "EfootballBot-ChildSession-14860-072544",
            ]
        );
    }

    #[test]
    fn parse_legacy_tasks_dedupes_case_insensitively_and_ignores_garbage() {
        let csv = concat!(
            "\n",
            "\"unterminated\n",
            "\"\\efootballbotpadhide\",\"N/A\",\"Ready\"\n",
            "\"\\EfootballBotPadHide\",\"N/A\",\"Ready\"\n",
            "\\efootballbot-childsession-99,N/A,Ready\n",
        );

        let tasks = parse_legacy_tasks_from_csv(csv);
        assert_eq!(
            tasks,
            vec!["efootballbotpadhide", "efootballbot-childsession-99"]
        );
    }

    #[test]
    fn cleanup_legacy_vbs_removes_known_files_and_empty_dir() {
        let dir = std::env::temp_dir().join(format!("ebot-legacy-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pad-pad-hide.vbs"), "test").unwrap();
        std::fs::write(dir.join("pad-pad-restore.vbs"), "test").unwrap();

        let allowed = safe_vbs_files_to_remove(&[]);
        let (deleted, removed_dir) = cleanup_legacy_vbs_in_dir(&dir, &allowed);
        assert_eq!(deleted, vec!["pad-pad-hide.vbs", "pad-pad-restore.vbs"]);
        assert!(removed_dir);
        assert!(!dir.exists());
    }

    #[test]
    fn cleanup_legacy_vbs_preserves_dir_when_other_files_exist() {
        let dir = std::env::temp_dir().join(format!("ebot-legacy-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pad-pad-hide.vbs"), "test").unwrap();
        std::fs::write(dir.join("user-note.txt"), "keep").unwrap();

        let allowed = safe_vbs_files_to_remove(&[]);
        let (deleted, removed_dir) = cleanup_legacy_vbs_in_dir(&dir, &allowed);
        assert_eq!(deleted, vec!["pad-pad-hide.vbs"]);
        assert!(!removed_dir);
        assert!(dir.join("user-note.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_legacy_vbs_preserves_script_when_task_delete_failed() {
        let dir = std::env::temp_dir().join(format!("ebot-legacy-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pad-pad-hide.vbs"), "keep-hide").unwrap();
        std::fs::write(dir.join("pad-pad-restore.vbs"), "del-restore").unwrap();

        let allowed = safe_vbs_files_to_remove(&["EfootballBotPadHide".to_string()]);
        assert_eq!(allowed, vec!["pad-pad-restore.vbs"]);

        let (deleted, removed_dir) = cleanup_legacy_vbs_in_dir(&dir, &allowed);
        assert_eq!(deleted, vec!["pad-pad-restore.vbs"]);
        assert!(!removed_dir);
        assert!(dir.join("pad-pad-hide.vbs").exists());
        assert!(!dir.join("pad-pad-restore.vbs").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
