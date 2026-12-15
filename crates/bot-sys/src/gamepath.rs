//! 两服游戏路径定位 —— 「赛前快捷设置」与「投放手柄代理」的地基。
//!
//! 对应正式版：
//! - `Core/System/GameSettingsLocator.cs`（393 行）
//! - `Core/Tools/ToolPaths.cs`（82 行）
//!
//! ## 为什么需要这么复杂的定位
//!
//! 两服安装位置完全不同，而且都不固定：
//!
//! - **国际服**（Steam 版）：`{Steam库}\steamapps\common\eFootball\Settings.exe`。
//!   但实际嵌套层级不统一，本机实测是
//!   `{库}\steamapps\common\eFootball\eFootball\eFootball\Binaries\Win64\eFootball.exe`
//!   —— 比文档里的常规布局多两层，所以必须靠候选表 + 限深递归兜底。
//! - **国服**：`{安装目录}\SettingTool\Settings.exe`，
//!   本体在 `{安装目录}\eFootball\Binaries\Win64\eFootballOnline.exe`。
//!
//! ## 三级回退（正式版同款，顺序不能改）
//!
//! ① **运行中的游戏进程**（最可靠）：读进程映像路径，从 exe 目录向上逐级找
//!    `Settings.exe` / `SettingTool\Settings.exe`，最多 6 级。Steam / 国服任何
//!    安装位置都覆盖，且跨提权可读（用 `QueryFullProcessImageNameW` 而不是
//!    `MainModule` —— 后者对提权进程抛拒绝访问，2026-10-13 实机踩到）。
//! ② **Steam 库**：注册表 `HKCU\Software\Valve\Steam\SteamPath` + 解析
//!    `libraryfolders.vdf` 拿全部库目录，逐库找。
//! ③ **Steam 默认路径**：`Program Files (x86)\Steam`。
//!
//! ## 分区隔离（硬规则）
//!
//! **国服绝不走 ②③**：Steam 库里是国际服安装，国服游戏未启动时跌进去会打开
//! **国际服**的设置工具（2026-10-13 实机用户报告）。所以 `allow_steam_fallback`
//! 只在国际服为 `true`。
//!
//! ## 路径记忆
//!
//! 定位成功一次后写进 `cfg.GamePaths.{Intl,Cn}SettingsTool`，之后游戏不开也能用。
//! 下次定位时「进程锚定失败 → 记忆兜底」这一级就是为此存在的。

use std::path::{Path, PathBuf};

/// 游戏本体 exe 名（不带扩展名；进程名与 exe 同名）。
pub const INTL_GAME_EXE: &str = "eFootball";
/// 国服游戏本体 exe 名（不带扩展名）。
pub const CN_GAME_EXE: &str = "eFootballOnline";
/// 国际服 Steam 应用 ID（`steam://rungameid/1665460` 正规拉起用）。
pub const INTL_STEAM_APP_ID: &str = "1665460";
/// 游戏自带设置工具的文件名。
pub const SETTINGS_EXE: &str = "Settings.exe";
/// 国服设置工具所在的子目录名。
pub const SETTINGS_SUB_DIR: &str = "SettingTool";
/// 从起始目录向上找的最大层数。
const MAX_UPWARD_LEVELS: usize = 6;
/// 国际服游戏根目录名。
const INTL_GAME_DIR: &str = "eFootball";

/// 一个分区的游戏画像。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// 是不是国际服（国服 = false）。
    pub intl: bool,
    /// 界面用简称（「国际服」/「国服」）。
    pub label: &'static str,
    /// 运行时进程名（判断是否已在运行）。
    pub process_name: &'static str,
    /// Steam AppId（仅国际服有；`None` = 不许走 Steam）。
    pub steam_app_id: Option<&'static str>,
    /// 游戏本体 exe 名（不带扩展名）。
    pub game_exe_name: &'static str,
}

/// 国际服画像。
pub const INTL: Profile = Profile {
    intl: true,
    label: "国际服",
    process_name: INTL_GAME_EXE,
    steam_app_id: Some(INTL_STEAM_APP_ID),
    game_exe_name: INTL_GAME_EXE,
};

/// 国服画像。
pub const CN: Profile = Profile {
    intl: false,
    label: "国服",
    process_name: CN_GAME_EXE,
    steam_app_id: None,
    game_exe_name: CN_GAME_EXE,
};

/// 按 `intl` 取画像。`intl == true` → 国际服，否则国服。
pub fn profile(intl: bool) -> Profile {
    if intl {
        INTL
    } else {
        CN
    }
}

// ===========================================================================
// 公开 API
// ===========================================================================

/// 该分区的游戏是否已在运行。
pub fn is_running(p: Profile) -> bool {
    #[cfg(windows)]
    {
        !running_image_dirs(p.process_name).is_empty()
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        false
    }
}

/// 该分区游戏当前被禁用的进程数量（0 = 没在跑）。
pub fn running_count(p: Profile) -> usize {
    #[cfg(windows)]
    {
        running_pids(p.process_name).len()
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        0
    }
}

/// 定位该分区的 `Settings.exe`。`saved` 是上次记下的路径（可为空）。
///
/// 顺序：进程锚定 → Steam 库/默认路径（仅国际服）→ `saved` 兜底。
/// 返回的路径**不保证存在**的只有 `saved` 那一路会先做 `is_file()` 校验，
/// 所以调用方拿到 `Some` 就可以直接用。
pub fn locate_settings(p: Profile, saved: &str) -> Option<PathBuf> {
    // ① 运行中的游戏进程锚定（最可靠）
    if let Some(found) = locate_settings_from_process(p) {
        return Some(found);
    }

    // ②③ Steam 两条回退（仅国际服；国服跌进 Steam 会打开国际服的设置工具）
    if p.steam_app_id.is_some() {
        if let Some(found) = locate_settings_from_steam() {
            return Some(found);
        }
    } else {
        // 国服离线探测：FeverGames 安装目录 / 各盘符常见目录 / FeverGamesInstaller 日志
        if let Some(found) = locate_settings_from_cn_install() {
            return Some(found);
        }
    }

    // 路径记忆兜底：定位成功过一次之后，游戏不开也能用
    if !saved.trim().is_empty() {
        let path = PathBuf::from(saved.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// 定位该分区的游戏本体 exe。
///
/// 国际服候选池按分数排序：运行中进程(3000) > Steam 库(1000+库分) > 提示目录(800)
/// > Steam 默认路径(500)。**必须打分**：本机实测 C 盘库有活的 `appmanifest`
/// （StateFlags=4），D 盘库只剩 2024 年的死副本，只看「先枚举到哪个」会把代理
/// 投给死副本。
///
/// 国服没有 Steam 回退，`hint_dir` 通常是上次定位的 `Settings.exe` 所在目录。
pub fn locate_game_exe(p: Profile, hint_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<(PathBuf, i32)> = Vec::new();

    if p.intl {
        if let Some(running) = locate_game_exe_from_process() {
            candidates.push((running, 3000));
        }
        for library in steam_libraries() {
            let root = library.join("steamapps").join("common").join(INTL_GAME_DIR);
            if let Some(found) = find_game_exe_near(&root, p) {
                candidates.push((found, 1000 + score_steam_library(&library)));
            }
        }
    } else {
        // 国服同样优先认运行中的 eFootballOnline.exe 进程
        if let Some(dir) = running_image_dirs(CN_GAME_EXE).into_iter().next() {
            let exe = dir.join(format!("{CN_GAME_EXE}.exe"));
            if exe.is_file() {
                candidates.push((exe, 3000));
            }
        }
        // 国服离线安装目录（FeverApps\FOOTBALL 等）
        for root in cn_install_roots() {
            if let Some(found) = find_game_exe_near(&root, p) {
                candidates.push((found, 1200));
            }
        }
    }

    if let Some(dir) = hint_dir {
        if let Some(found) = find_game_exe_near(dir, p) {
            candidates.push((found, 800));
        }
    }

    if p.intl {
        if let Some(root) = default_steam_root() {
            let dir = root.join("steamapps").join("common").join(INTL_GAME_DIR);
            if let Some(found) = find_game_exe_near(&dir, p) {
                candidates.push((found, 500));
            }
        }
    }

    candidates
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| file_time(&a.0).cmp(&file_time(&b.0))))
        .map(|(exe, _)| exe)
}

/// 游戏根目录（国服 `SettingTool\Settings.exe` 自动退回上一级安装根目录；无 `Settings.exe` 时由本体 exe 反推）。
pub fn game_directory(p: Profile, saved: &str) -> Option<PathBuf> {
    if let Some(exe) = locate_settings(p, saved) {
        if let Some(parent) = exe.parent() {
            if !p.intl
                && parent
                    .file_name()
                    .map(|n| n.eq_ignore_ascii_case(SETTINGS_SUB_DIR))
                    .unwrap_or(false)
            {
                if let Some(root) = parent.parent() {
                    return Some(root.to_path_buf());
                }
            }
            return Some(parent.to_path_buf());
        }
    }
    // 兜底：即使找不到 Settings.exe，只要能找到本体 exe 也能定位目录
    locate_game_exe(p, None).and_then(|exe| {
        let mut cur = exe.parent();
        for _ in 0..3 {
            let dir = cur?;
            if dir.join(SETTINGS_SUB_DIR).is_dir() || dir.join("eFootball").is_dir() {
                return Some(dir.to_path_buf());
            }
            cur = dir.parent();
        }
        exe.parent().map(|d| d.to_path_buf())
    })
}

/// 游戏真正加载 DLL 的目录（国际服/国服都是 `...\Binaries\Win64`）。
///
/// 反馈包需要它：代理没被游戏读取时要能明确指出「哪个目录里缺 xinput1_3.dll」，
/// 否则用户无从核对，只能反复试。
pub fn game_bin_dir(p: Profile) -> Option<PathBuf> {
    // ① 运行中的进程：读映像路径。这才是 DLL 真被加载的地方。
    if let Some(dir) = running_image_dirs(p.process_name).into_iter().next() {
        return Some(dir);
    }
    // ② 游戏没开：走本体定位链
    locate_game_exe(p, None).and_then(|exe| exe.parent().map(|d| d.to_path_buf()))
}

/// 从 `start_dir` 起向上逐级找 `Settings.exe` / `SettingTool\Settings.exe`。
pub fn find_settings_near(start_dir: &Path) -> Option<PathBuf> {
    let mut dir: Option<&Path> = Some(start_dir);
    for _ in 0..MAX_UPWARD_LEVELS {
        let Some(cur) = dir else { break };
        let plain = cur.join(SETTINGS_EXE);
        if plain.is_file() {
            return Some(plain);
        }
        let in_sub = cur.join(SETTINGS_SUB_DIR).join(SETTINGS_EXE);
        if in_sub.is_file() {
            return Some(in_sub);
        }
        dir = cur.parent();
    }
    None
}

/// 从 `start_dir` 起向上逐级找游戏本体 exe。
pub fn find_game_exe_near(start_dir: &Path, p: Profile) -> Option<PathBuf> {
    // 国际服的嵌套层级不统一，按候选表逐个试
    let relatives: &[&str] = if p.intl {
        &[
            "eFootball.exe",
            "Binaries\\Win64\\eFootball.exe",
            "eFootball\\Binaries\\Win64\\eFootball.exe",
            "eFootball\\eFootball\\Binaries\\Win64\\eFootball.exe",
        ]
    } else {
        &[
            "eFootball\\Binaries\\Win64\\eFootballOnline.exe",
            "Binaries\\Win64\\eFootballOnline.exe",
        ]
    };

    let mut dir: Option<&Path> = Some(start_dir);
    for depth in 0..MAX_UPWARD_LEVELS {
        let Some(cur) = dir else { break };
        for rel in relatives {
            let candidate = cur.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        // 候选表全落空时（非常规嵌套）：在「像游戏根目录」的一级做限深递归
        if p.intl
            && depth == 0
            && cur.is_dir()
            && (cur
                .file_name()
                .map(|n| n.eq_ignore_ascii_case(INTL_GAME_DIR))
                .unwrap_or(false)
                || cur.join("LauncherPatcher.exe").is_file())
        {
            if let Some(deep) = search_exe_bounded(cur, "eFootball.exe", 5) {
                return Some(deep);
            }
        }
        dir = cur.parent();
    }
    None
}

/// Steam 主目录 + `libraryfolders.vdf` 里登记的全部库目录（主目录总是最先）。
pub fn steam_libraries() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let Some(main) = steam_root() else {
        return out;
    };
    let push = |out: &mut Vec<PathBuf>, p: PathBuf| {
        // vdf 里主库自己也有一条 path 记录，大小写还可能不同（本机实测
        // `c:\program files (x86)\steam` 与 `C:\Program Files (x86)\Steam` 同时出现）。
        // Windows 路径不分大小写，去重必须按小写比。
        let key = p.to_string_lossy().to_ascii_lowercase();
        if out
            .iter()
            .any(|q| q.to_string_lossy().to_ascii_lowercase() == key)
        {
            return;
        }
        out.push(p);
    };
    push(&mut out, main.clone());

    let vdf = main.join("steamapps").join("libraryfolders.vdf");
    let Ok(text) = std::fs::read_to_string(&vdf) else {
        return out;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.to_ascii_lowercase().starts_with("\"path\"") {
            continue;
        }
        // 形如 `"path"		"D:\\SteamLibrary"` —— 一行里有**两个**带引号的串：
        // 前面是键名 `path`，后面才是值。早先取「首引号到末引号」会把键名一起
        // 吃进去，拼出 `path"\t\t"D:\SteamLibrary` 这种不存在的路径，于是多库
        // 机器上永远只认主库（本机 D:\SteamLibrary 就这样被漏掉）。
        let Some(value) = second_quoted(trimmed) else {
            continue;
        };
        let path = PathBuf::from(value.replace("\\\\", "\\"));
        if path.is_dir() {
            push(&mut out, path);
        }
    }
    out
}

/// 取一行里第二个被双引号包住的片段（vdf 的 `"key"  "value"` 结构）。
fn second_quoted(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut marks = Vec::new();
    for (i, c) in chars.iter().enumerate() {
        if *c == '"' {
            marks.push(i);
        }
    }
    if marks.len() < 4 {
        return None;
    }
    // marks[2]..marks[3] 就是值
    let (lo, hi) = (marks[2], marks[3]);
    if hi <= lo + 1 {
        return None;
    }
    Some(chars[lo + 1..hi].iter().collect())
}

// ===========================================================================
// 内部：Steam
// ===========================================================================

/// 注册表 `HKCU\Software\Valve\Steam` 的 `SteamPath`（正斜杠会转成反斜杠）。
fn steam_root() -> Option<PathBuf> {
    let raw = read_hkcu_string("Software\\Valve\\Steam", "SteamPath")?;
    let cleaned = raw.replace('/', "\\");
    let path = PathBuf::from(cleaned.trim());
    if path.is_dir() {
        Some(path)
    } else {
        None
    }
}

fn default_steam_root() -> Option<PathBuf> {
    let pf86 = std::env::var("ProgramFiles(x86)").ok()?;
    let path = PathBuf::from(pf86).join("Steam");
    if path.is_dir() {
        Some(path)
    } else {
        None
    }
}

/// Steam 库打分：有 eFootball 的 appmanifest 且 StateFlags=4/6 → 900；有 acf 但状态不对 → 200。
fn score_steam_library(library: &Path) -> i32 {
    let acf = library
        .join("steamapps")
        .join(format!("appmanifest_{INTL_STEAM_APP_ID}.acf"));
    let Ok(text) = std::fs::read_to_string(&acf) else {
        return 0;
    };
    // StateFlags=4 表示「已安装完整」，6 = 已安装+需要更新；两者都是活副本
    if text.contains("\"StateFlags\"\t\t\"4\"") || text.contains("\"StateFlags\"\t\t\"6\"") {
        900
    } else {
        200
    }
}

fn locate_settings_from_steam() -> Option<PathBuf> {
    // 按 Steam 库活度打分（与 locate_game_exe 一致），避免多库机器上命中旧死副本。
    let mut candidates: Vec<(PathBuf, i32)> = Vec::new();
    for library in steam_libraries() {
        let root = library.join("steamapps").join("common").join(INTL_GAME_DIR);
        let found = find_settings_near(&root).or_else(|| {
            let nested = root.join(INTL_GAME_DIR).join(SETTINGS_EXE);
            if nested.is_file() {
                Some(nested)
            } else {
                None
            }
        });
        if let Some(exe) = found {
            candidates.push((exe, 1000 + score_steam_library(&library)));
        }
    }
    if let Some(root) = default_steam_root() {
        let dir = root.join("steamapps").join("common").join(INTL_GAME_DIR);
        if let Some(exe) = find_settings_near(&dir) {
            candidates.push((exe, 500));
        }
    }
    candidates
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| file_time(&a.0).cmp(&file_time(&b.0))))
        .map(|(exe, _)| exe)
}

// ===========================================================================
// 内部：国服离线安装目录探测（网易发烧游戏 FeverGames / 常见盘符目录）
// ===========================================================================

/// 枚举国服可能的安装根目录（绝不碰 Steam 目录，严守分区隔离）：
/// 1. 网易 FeverGamesInstaller 日志里记录的 `eFootballOnline.exe` 真实路径（覆盖任意自定义盘符/目录）；
/// 2. 所有现有盘符下的常见国服目录（`FeverApps\FOOTBALL`、`FeverGames\FOOTBALL`、`eFootballOnline` 等）。
fn cn_install_roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.is_dir() {
            return;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if !out
            .iter()
            .any(|q| q.to_string_lossy().to_ascii_lowercase() == key)
        {
            out.push(p);
        }
    };

    // ① 从 FeverGamesInstaller 日志反推最近一次真实安装根目录（支持任意自定义路径）
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let log_dir = PathBuf::from(local_app)
            .join("FeverGames")
            .join("FeverGamesInstaller")
            .join("logs");
        for name in [
            "FeverGamesInstallerLog.txt",
            "FeverGamesInstallerLog.1.txt",
        ] {
            let log_path = log_dir.join(name);
            if let Ok(text) = std::fs::read_to_string(&log_path) {
                for line in text.lines().rev() {
                    if let Some(root) = extract_cn_root_from_log_line(line) {
                        push_unique(root);
                        break;
                    }
                }
            }
        }
    }

    // ② 遍历本机盘符常见国服安装目录（每个 is_dir() 耗时极低）
    const REL_DIRS: &[&str] = &[
        "FeverApps\\FOOTBALL",
        "FeverGames\\FOOTBALL",
        "NetEase\\FOOTBALL",
        "eFootballOnline",
        "Games\\FeverApps\\FOOTBALL",
        "Games\\FOOTBALL",
        "Games\\eFootballOnline",
        "Program Files\\FeverApps\\FOOTBALL",
        "Program Files (x86)\\FeverApps\\FOOTBALL",
    ];
    for drive in b'B'..=b'Z' {
        let root_str = format!("{}:\\", drive as char);
        let drive_root = PathBuf::from(&root_str);
        if !drive_root.exists() {
            continue;
        }
        for rel in REL_DIRS {
            push_unique(drive_root.join(rel));
        }
    }
    out
}

/// 从 FeverGames 日志行中提取 `X:\...\eFootballOnline.exe` 的安装根目录。
fn extract_cn_root_from_log_line(line: &str) -> Option<PathBuf> {
    let lower = line.to_ascii_lowercase();
    let end_rel = lower.find("efootballonline.exe")?;
    let end = end_rel + "efootballonline.exe".len();
    let prefix = &line[..end];
    // 向前找盘符 `X:\`
    let bytes = prefix.as_bytes();
    let mut start = None;
    for i in (0..bytes.len().saturating_sub(2)).rev() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            start = Some(i);
            break;
        }
    }
    let exe_path = PathBuf::from(prefix[start?..].trim());
    if !exe_path.is_file() {
        return None;
    }
    // `...\FOOTBALL\eFootball\Binaries\Win64\eFootballOnline.exe` → 往上 4 级即 `...\FOOTBALL`
    let mut cur = exe_path.parent();
    for _ in 0..4 {
        let dir = cur?;
        if dir.join(SETTINGS_SUB_DIR).is_dir() || dir.join(SETTINGS_EXE).is_file() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    exe_path.parent().map(|d| d.to_path_buf())
}

fn locate_settings_from_cn_install() -> Option<PathBuf> {
    for root in cn_install_roots() {
        if let Some(found) = find_settings_near(&root) {
            return Some(found);
        }
    }
    None
}

// ===========================================================================
// 内部：进程
// ===========================================================================

fn locate_settings_from_process(p: Profile) -> Option<PathBuf> {
    for dir in running_image_dirs(p.process_name) {
        if let Some(found) = find_settings_near(&dir) {
            return Some(found);
        }
    }
    None
}

fn locate_game_exe_from_process() -> Option<PathBuf> {
    // 国际服在不同版本里进程名不一样，三个都试
    for name in [INTL_GAME_EXE, "eFootball2024", "efootballsteam"] {
        for dir in running_image_dirs(name) {
            let exe = dir.join(format!("{INTL_GAME_EXE}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

/// 限深广度搜索 exe（跳过 pak/cpk 资源目录）。Steam 库布局怪异时的最后兜底。
fn search_exe_bounded(root: &Path, exe_name: &str, max_depth: usize) -> Option<PathBuf> {
    let mut queue: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut head = 0usize;
    while head < queue.len() {
        let (dir, depth) = queue[head].clone();
        head += 1;
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if depth >= max_depth {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            // 资源目录里不可能有 exe，跳掉能省大量 IO
            if matches!(name.as_str(), "pak" | "cpk" | "paks" | "content") {
                continue;
            }
            queue.push((path, depth + 1));
        }
    }
    None
}

fn file_time(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ===========================================================================
// Windows FFI
// ===========================================================================

#[cfg(windows)]
mod win {
    use super::PathBuf;

    pub const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    pub const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    #[derive(Clone, Copy)]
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

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        pub fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
        pub fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn CloseHandle(handle: isize) -> i32;
        pub fn QueryFullProcessImageNameW(
            process: isize,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    /// 枚举所有同名进程的 pid（大小写不敏感，入参与系统进程名均统一去掉 `.exe` 后缀比较）。
    pub fn pids_of(process_name: &str) -> Vec<u32> {
        let mut out = Vec::new();
        let want = super::normalize_process_stem(process_name);
        if want.is_empty() {
            return out;
        }
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == 0 || snapshot == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut ok = Process32FirstW(snapshot, &mut entry);
            while ok != 0 {
                let name = wide_to_string(&entry.sz_exe_file);
                if super::normalize_process_stem(&name) == want {
                    out.push(entry.th32_process_id);
                }
                ok = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        out
    }

    /// 读某个 pid 的完整映像路径。
    pub fn image_path(pid: u32) -> Option<PathBuf> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle == 0 {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
            CloseHandle(handle);
            if ok == 0 || size == 0 {
                return None;
            }
            let text = String::from_utf16_lossy(&buf[..size as usize]);
            let path = PathBuf::from(text);
            if path.is_file() {
                Some(path)
            } else {
                None
            }
        }
    }

    fn wide_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// 注册表读一个字符串值（`HKEY_CURRENT_USER`）。空值/失败返回 None。
    pub fn read_hkcu_string(sub_key: &str, value_name: &str) -> Option<String> {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "advapi32")]
        extern "system" {
            fn RegOpenKeyExW(
                key: isize,
                sub_key: *const u16,
                options: u32,
                sam: u32,
                result: *mut isize,
            ) -> i32;
            fn RegQueryValueExW(
                key: isize,
                value: *const u16,
                reserved: *mut u32,
                kind: *mut u32,
                data: *mut u8,
                size: *mut u32,
            ) -> i32;
            fn RegCloseKey(key: isize) -> i32;
        }

        const HKEY_CURRENT_USER: isize = 0x8000_0001u64 as isize;
        const KEY_READ: u32 = 0x2_0019;

        let wide = |s: &str| -> Vec<u16> {
            std::ffi::OsStr::new(s)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };

        unsafe {
            let mut key: isize = 0;
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(sub_key).as_ptr(),
                0,
                KEY_READ,
                &mut key,
            ) != 0
            {
                return None;
            }
            let mut size: u32 = 0;
            let mut kind: u32 = 0;
            let probe = RegQueryValueExW(
                key,
                wide(value_name).as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut size,
            );
            if probe != 0 || size == 0 {
                RegCloseKey(key);
                return None;
            }
            let mut data = vec![0u8; size as usize];
            let read = RegQueryValueExW(
                key,
                wide(value_name).as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                data.as_mut_ptr(),
                &mut size,
            );
            RegCloseKey(key);
            if read != 0 {
                return None;
            }
            // REG_SZ / REG_EXPAND_SZ 都是 UTF-16LE
            let units: Vec<u16> = data
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let text = wide_to_string(&units);
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        }
    }
}

/// 读某个 pid 的完整映像路径（公开包装：给「按 pid 反查进程名」的调用方用）。
pub fn process_image_path(pid: u32) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win::image_path(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// 规范化进程名用于比较：去首尾空白、转小写、去掉末尾 `.exe`（兼容带与不带扩展名的调用方）。
pub(crate) fn normalize_process_stem(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// 按进程名（带或不带 `.exe` 扩展名均可）列出所有 pid。
pub fn pids_of(process_name: &str) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::pids_of(process_name)
    }
    #[cfg(not(windows))]
    {
        let _ = process_name;
        Vec::new()
    }
}

#[cfg(windows)]
fn running_pids(process_name: &str) -> Vec<u32> {
    win::pids_of(process_name)
}

#[cfg(windows)]
fn running_image_dirs(process_name: &str) -> Vec<PathBuf> {
    win::pids_of(process_name)
        .into_iter()
        .filter_map(win::image_path)
        .filter_map(|p| p.parent().map(|d| d.to_path_buf()))
        .collect()
}

#[cfg(windows)]
fn read_hkcu_string(key: &str, value: &str) -> Option<String> {
    win::read_hkcu_string(key, value)
}

#[cfg(not(windows))]
fn running_pids(_process_name: &str) -> Vec<u32> {
    Vec::new()
}

#[cfg(not(windows))]
fn running_image_dirs(_process_name: &str) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(not(windows))]
fn read_hkcu_string(_key: &str, _value: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_match_server_regions() {
        assert!(INTL.intl);
        assert_eq!(INTL.process_name, "eFootball");
        assert_eq!(INTL.steam_app_id, Some("1665460"));
        assert_eq!(INTL.game_exe_name, "eFootball");
        assert!(!CN.intl);
        assert_eq!(CN.process_name, "eFootballOnline");
        // 国服不许走 Steam —— 跌进 Steam 库会打开国际服的设置工具
        assert_eq!(CN.steam_app_id, None);
        assert_eq!(CN.game_exe_name, "eFootballOnline");
        assert_eq!(profile(true).label, "国际服");
        assert_eq!(profile(false).label, "国服");
    }

    #[test]
    fn find_settings_walks_up_and_tries_sub_dir() {
        let root = std::env::temp_dir().join("bot-sys-gamepath-settings");
        let _ = std::fs::remove_dir_all(&root);
        let deep = root.join("Binaries").join("Win64");
        std::fs::create_dir_all(&deep).unwrap();
        // Settings.exe 在两层之上的 SettingTool 子目录里
        let tool_dir = root.join(SETTINGS_SUB_DIR);
        std::fs::create_dir_all(&tool_dir).unwrap();
        let exe = tool_dir.join(SETTINGS_EXE);
        std::fs::write(&exe, b"stub").unwrap();

        let found = find_settings_near(&deep);
        assert_eq!(found.as_deref(), Some(exe.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_settings_returns_none_when_absent() {
        let root = std::env::temp_dir().join("bot-sys-gamepath-empty");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        assert!(find_settings_near(&root.join("a").join("b")).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_game_exe_uses_intl_candidate_table() {
        let root = std::env::temp_dir().join("bot-sys-gamepath-intl");
        let _ = std::fs::remove_dir_all(&root);
        // 本机实测的怪布局：多两层 eFootball
        let bin = root
            .join("eFootball")
            .join("eFootball")
            .join("Binaries")
            .join("Win64");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("eFootball.exe");
        std::fs::write(&exe, b"stub").unwrap();

        let found = find_game_exe_near(&root, INTL);
        assert_eq!(found.as_deref(), Some(exe.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_game_exe_uses_cn_layout() {
        let root = std::env::temp_dir().join("bot-sys-gamepath-cn");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("eFootball").join("Binaries").join("Win64");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("eFootballOnline.exe");
        std::fs::write(&exe, b"stub").unwrap();

        let found = find_game_exe_near(&root, CN);
        assert_eq!(found.as_deref(), Some(exe.as_path()));
        // 带国际服候选表去同一个目录找不到 eFootball.exe
        assert!(find_game_exe_near(&root, INTL).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bounded_search_skips_resource_dirs() {
        let root = std::env::temp_dir().join("bot-sys-gamepath-bounded");
        let _ = std::fs::remove_dir_all(&root);
        let pak = root.join("pak");
        std::fs::create_dir_all(&pak).unwrap();
        std::fs::write(pak.join("eFootball.exe"), b"decoy").unwrap();
        let real = root.join("bin").join("win64");
        std::fs::create_dir_all(&real).unwrap();
        let exe = real.join("eFootball.exe");
        std::fs::write(&exe, b"real").unwrap();

        let found = search_exe_bounded(&root, "eFootball.exe", 5);
        // 根目录自己没有 exe，pak 被跳过 → 找到 bin/win64 里的
        assert_eq!(found.as_deref(), Some(exe.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn second_quoted_extracts_value_not_key() {
        // 回归：早先取「首引号到末引号」，把键名一起吃进去，
        // 多库机器上 D:\SteamLibrary 永远解析不出来（本机实测）。
        assert_eq!(
            second_quoted("\"path\"\t\t\"D:\\\\SteamLibrary\"").as_deref(),
            Some("D:\\\\SteamLibrary")
        );
        assert_eq!(
            second_quoted("\"path\"    \"C:\\\\Program Files (x86)\\\\Steam\"").as_deref(),
            Some("C:\\\\Program Files (x86)\\\\Steam")
        );
        // 只有两个引号的（键没有值）不能当成路径
        assert_eq!(second_quoted("\"path\""), None);
        assert_eq!(second_quoted("\"0\""), None);
    }

    #[test]
    fn normalize_process_stem_strips_exe_case_insensitively() {
        assert_eq!(normalize_process_stem("eFootball.exe"), "efootball");
        assert_eq!(normalize_process_stem("eFootball.EXE"), "efootball");
        assert_eq!(normalize_process_stem("eFootball"), "efootball");
        assert_eq!(normalize_process_stem("  uu.Exe "), "uu");
        assert_eq!(normalize_process_stem("eFootballOnline.exe"), "efootballonline");
    }
}
