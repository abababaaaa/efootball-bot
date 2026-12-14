//! 手柄代理投放 —— 把 `xinput1_3.dll` / `xinput1_4.dll` + `xinput_proxy.ini` 写进游戏目录。
//!
//! 对应正式版 `Core/Input/PadProxyAssets.cs` + `MainWindow.Settings.cs::DeployProxyTo`。
//!
//! ## 为什么要两个 DLL
//!
//! 游戏本体是**静态导入** `xinput1_3.dll`，所以 `1_3` 能覆盖它的按键读取。
//! 但 SDL2 之类的中间件是运行时 `LoadLibrary("XInput1_4.dll")`，只投 `1_3`
//! 覆盖不到那条链 —— 两个都要投。
//!
//! ## ini 里那个反斜杠
//!
//! `SharedName=Local\EfootballBot.Pad.v1` —— 写 ini 时**必须只写一个反斜杠**。
//! 正式版在这里踩过坑：C# 逐字字符串 `@"...Local\\EfootballBot..."` 会让 ini 里出现
//! 两个反斜杠，代理与 Worker 的映射名对不上，永远读不到状态（2026-11-11 实机）。
//! Rust 这边是普通字符串，`\\` 正好等于一个反斜杠 —— 别改成 raw string。
//!
//! ## 游戏正在运行时怎么覆盖
//!
//! DLL 被映射进游戏进程后 `File::copy` 会失败（共享冲突）。这时先把旧文件改名成
//! `.bak` 让位，再写新的 —— 游戏进程继续用它已映射的旧映像，下次启动才用新的。
//!
//! ## 撤回要连带还原
//!
//! 投放时把原文件备份成了 `.bak`；撤回时删掉代理、再把 `.bak` 改回原名。
//! 只删不还原会把用户的原始 DLL 永久弄丢。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 历史官方 v1 代理 DLL 的 SHA-256（用于识别旧版官方代理，防止被误备份为 .bak 或撤回时还原旧版）。
const LEGACY_OFFICIAL_DLL_SHA256: [[u8; 32]; 2] = [
    // v1 xinput1_3.dll (8229cf864e7b165b402dd05074479b3824576022fcdabe58358858acc2218b0e)
    [
        0x82, 0x29, 0xcf, 0x86, 0x4e, 0x7b, 0x16, 0x5b, 0x40, 0x2d, 0xd0, 0x50, 0x74, 0x47, 0x9b,
        0x38, 0x24, 0x57, 0x60, 0x22, 0xfc, 0xda, 0xbe, 0x58, 0x35, 0x88, 0x58, 0xac, 0xc2, 0x21,
        0x8b, 0x0e,
    ],
    // v1 xinput1_4.dll (c40ff2bb04b2557854c183b937f39d8f66b75e6029adc173b2ea23e62f9a78fd)
    [
        0xc4, 0x0f, 0xf2, 0xbb, 0x04, 0xb2, 0x55, 0x78, 0x54, 0xc1, 0x83, 0xb9, 0x37, 0xf3, 0x9d,
        0x8f, 0x66, 0xb7, 0x5e, 0x60, 0x29, 0xad, 0xc1, 0x73, 0xb2, 0xea, 0x23, 0xe6, 0x2f, 0x9a,
        0x78, 0xfd,
    ],
];

/// 代理 DLL 名（游戏只从自己的 `Binaries\Win64` 加载同名 DLL）。
pub const DLL13: &str = "xinput1_3.dll";
/// 1.4 版代理 DLL 名（SDL2 走这条）。
pub const DLL14: &str = "xinput1_4.dll";
/// 代理配置文件名。
pub const INI_NAME: &str = "xinput_proxy.ini";
/// 共享内存名（与 Worker 侧一致）。
pub const SHARED_NAME: &str = "Local\\EfootballBot.Pad.v1";

/// 内嵌的 1.3 代理 DLL（来自 `tools/xinput-proxy`，随 exe 分发，无需外部文件）。
pub const EMBEDDED_DLL13: &[u8] = include_bytes!("../../../assets/proxy/xinput1_3.dll");
/// 内嵌的 1.4 代理 DLL。
pub const EMBEDDED_DLL14: &[u8] = include_bytes!("../../../assets/proxy/xinput1_4.dll");

/// 一次投放的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployReport {
    /// 投放到的目录。
    pub dir: PathBuf,
    /// 目标进程 exe 名（写进 ini 的 `TargetProcess`）。
    pub exe_name: String,
    /// 目标 id：1 = 国际服，2 = 国服。
    pub target_id: i32,
    /// 逐条过程说明（给运行日志用）。
    pub lines: Vec<String>,
}

impl DeployReport {
    /// 合并成一段可直接写日志的文本。
    pub fn summary(&self) -> String {
        self.lines.join("\n")
    }
}

/// 规范化写进 `xinput_proxy.ini` 的 `TargetProcess`（确保带 `.exe` 后缀）。
///
/// 代理 DLL 在游戏进程内用 `GetModuleFileName` 取当前进程文件名（含 `.exe`，
/// 如 `eFootballOnline.exe` / `eFootball.exe`）与 `TargetProcess` 做精确比对。
/// 若漏写 `.exe`（写成 `eFootballOnline`），代理会把游戏本体判成「非目标进程」
/// 并静默透传，导致共享内存握手超时。
pub fn normalize_target_process(exe_name: &str) -> String {
    let trimmed = exe_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.to_ascii_lowercase().ends_with(".exe") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.exe")
    }
}

/// `TargetId` 规则：exe 名含 `Online` → 2（国服），否则 1（国际服）。
pub fn target_id_for(exe_name: &str) -> i32 {
    if exe_name.to_ascii_lowercase().contains("online") {
        2
    } else {
        1
    }
}

/// 该目录里是否已经有代理 DLL。
pub fn has_proxy(dir: &Path) -> bool {
    dir.join(DLL13).is_file()
}

/// 游戏目录内代理文件的状态诊断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyStatus {
    /// 目录内无任何代理相关文件（未投放）。
    Missing,
    /// 两份 DLL 均为当前内嵌最新版且 `xinput_proxy.ini` 匹配目标服。
    Current,
    /// 明确检测到历史官方旧版代理 DLL（必须更新）。
    Outdated,
    /// 存在本软件代理文件（含 `xinput_proxy.ini` 或部分官方 DLL），但缺失其一或配置不匹配。
    Damaged,
    /// 存在非本软件的第三方 `xinput1_3.dll` / `xinput1_4.dll` 且无 `xinput_proxy.ini`。
    Unknown,
}

impl ProxyStatus {
    /// 是否需要弹窗提示用户更新/修复代理文件。
    pub fn needs_update(self) -> bool {
        matches!(self, Self::Outdated | Self::Damaged)
    }
}

/// 判断字节流是否属于**历史官方旧版**代理 DLL（不含当前内嵌最新版）。
pub fn is_legacy_official_proxy_bytes(bytes: &[u8]) -> bool {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    LEGACY_OFFICIAL_DLL_SHA256.iter().any(|h| h == &digest)
}

/// 判断字节流是否属于本项目的官方代理 DLL（当前内嵌版本或已知历史官方版本）。
///
/// 用于防止重复投放时把旧版官方代理误备份进 `.bak`，以及撤回时误将旧版官方代理还原回游戏目录。
pub fn is_known_official_proxy_bytes(bytes: &[u8]) -> bool {
    if bytes == EMBEDDED_DLL13 || bytes == EMBEDDED_DLL14 {
        return true;
    }
    is_legacy_official_proxy_bytes(bytes)
}

fn is_known_official_proxy_file(path: &Path) -> bool {
    std::fs::read(path)
        .map(|b| is_known_official_proxy_bytes(&b))
        .unwrap_or(false)
}

/// 综合诊断游戏目录内的代理部署状态（区分未投放 / 最新 / 官方旧版 / 损坏不完整 / 第三方未知 DLL）。
pub fn inspect_proxy(dir: &Path, expected_exe: &str) -> ProxyStatus {
    let dll13 = std::fs::read(dir.join(DLL13)).ok();
    let dll14 = std::fs::read(dir.join(DLL14)).ok();
    let has_ini = dir.join(INI_NAME).is_file();

    if dll13.is_none() && dll14.is_none() && !has_ini {
        return ProxyStatus::Missing;
    }
    if has_proxy_for(dir, expected_exe) {
        return ProxyStatus::Current;
    }
    let has_legacy = dll13
        .as_deref()
        .is_some_and(is_legacy_official_proxy_bytes)
        || dll14
            .as_deref()
            .is_some_and(is_legacy_official_proxy_bytes);
    if has_legacy {
        return ProxyStatus::Outdated;
    }
    let has_any_official = has_ini
        || dll13
            .as_deref()
            .is_some_and(is_known_official_proxy_bytes)
        || dll14
            .as_deref()
            .is_some_and(is_known_official_proxy_bytes);
    if has_any_official {
        ProxyStatus::Damaged
    } else {
        ProxyStatus::Unknown
    }
}

/// 严格校验该目录里不仅有**最新内嵌版本**的 `xinput1_3.dll` + `xinput1_4.dll`，
/// 且 `xinput_proxy.ini` 的 `TargetProcess` 与 `TargetId`
/// 也与目标服（如国服 `eFootballOnline.exe` / `2`、国际服 `eFootball.exe` / `1`）完全一致。
///
/// 防止国服目录被误写入国际服 `TargetId=1`、漏写 `.exe` 后缀、或升级主程序后
/// 游戏目录仍残留旧版代理 DLL 而界面误报「代理已投放」。
pub fn has_proxy_for(dir: &Path, expected_exe: &str) -> bool {
    let Ok(dll13) = std::fs::read(dir.join(DLL13)) else {
        return false;
    };
    if dll13 != EMBEDDED_DLL13 {
        return false;
    }
    let Ok(dll14) = std::fs::read(dir.join(DLL14)) else {
        return false;
    };
    if dll14 != EMBEDDED_DLL14 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(dir.join(INI_NAME)) else {
        return false;
    };
    let want_proc = normalize_target_process(expected_exe).to_ascii_lowercase();
    let want_id = target_id_for(expected_exe).to_string();
    let mut got_proc = None;
    let mut got_id = None;
    let mut enabled = true;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if k.eq_ignore_ascii_case("TargetProcess") {
                got_proc = Some(v.to_ascii_lowercase());
            } else if k.eq_ignore_ascii_case("TargetId") {
                got_id = Some(v.to_string());
            } else if k.eq_ignore_ascii_case("Enable") {
                enabled = v != "0";
            }
        }
    }
    enabled
        && got_proc.as_deref() == Some(want_proc.as_str())
        && got_id.as_deref() == Some(want_id.as_str())
}

/// 这个错误串是不是「权限不够」。
///
/// 为什么要单独认这个：游戏目录里的 `xinput1_3.dll` 往往是正式版以管理员身份写进去的，
/// 属主是 `Administrators`，普通权限改不动。这时唯一的正路是让用户授权提权重来一次，
/// 而不是把 `os error 5` 原样丢给用户看。
pub fn is_access_denied(err: &str) -> bool {
    err.contains("os error 5")
        || err.contains("拒绝访问")
        || err.contains("Access is denied")
        || err.contains("access denied")
}

/// 把代理 DLL + ini 投放进 `dir`。
///
/// `exe_name` 经 [`normalize_target_process`] 补全 `.exe` 后写进 ini 的 `TargetProcess`
/// （只对该进程生效，其它进程加载只是透传）。
pub fn deploy(dir: &Path, exe_name: &str) -> Result<DeployReport, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败：{} → {e}", dir.display()))?;

    let target_proc = normalize_target_process(exe_name);
    let target_id = target_id_for(&target_proc);
    let mut lines = Vec::new();

    write_dll(dir, DLL13, EMBEDDED_DLL13, &mut lines)?;
    write_dll(dir, DLL14, EMBEDDED_DLL14, &mut lines)?;

    // ini 内容逐行拼，最后用 CRLF —— 游戏是 Win32 程序，LF 也能读但别冒险
    let ini = [
        "[proxy]".to_string(),
        format!("TargetProcess={target_proc}"),
        format!("TargetId={target_id}"),
        // 只写一个反斜杠：写两个会让映射名对不上（见模块注释）
        format!("SharedName={SHARED_NAME}"),
        "Enable=1".to_string(),
        "Log=1".to_string(),
        "CounterHook=1".to_string(),
        "HeartbeatTimeoutMs=1500".to_string(),
        String::new(),
    ]
    .join("\r\n");

    let ini_path = dir.join(INI_NAME);
    std::fs::write(&ini_path, ini.as_bytes())
        .map_err(|e| format!("写 {} 失败：{e}", ini_path.display()))?;
    lines.push(format!(
        "已写入 {}（{}，TargetId={}）",
        ini_path.display(),
        target_proc,
        target_id
    ));

    Ok(DeployReport {
        dir: dir.to_path_buf(),
        exe_name: target_proc,
        target_id,
        lines,
    })
}

/// 一个 `.bak` 是否算「有效备份」。
///
/// 只看存在是不够的：备份动作本身可能失败（权限检查通过但复制到一半被拒），
/// 留下一个 **0 字节** 的 `.bak`。若把这种空文件当备份，下一次投放就会跳过备份，
/// 撤回时把 0 字节盖回原名 —— 用户的原始 DLL 就永久没了。
/// 实机踩过：`xinput1_3.dll.bak` 是 0 字节，而 `xinput1_3.dll` 已经是代理 DLL。
fn valid_backup(bak: &Path) -> bool {
    std::fs::metadata(bak).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

/// 有效的**游戏/第三方原件**备份：非空且不是本软件自己的官方代理 DLL。
fn valid_original_backup(bak: &Path) -> bool {
    valid_backup(bak) && !is_known_official_proxy_file(bak)
}

/// 把内嵌 DLL 写到 `dir/name`：先备份旧文件为 `.bak`，被占用则改名让位。
///
/// ## 为什么要 tmp + rename，而不是直接 `fs::write`
///
/// 游戏是**随时可能启动**的：用户在挂机中途关掉游戏重开、或者 steam 自动重启。
/// 直接 `fs::write` 会先把文件截断成 0 字节再往里灌内容 —— 这中间有几十毫秒窗口，
/// 窗口里游戏一旦 `LoadLibrary("xinput1_3.dll")` 就会拿到一个**半截的 PE**，
/// 结果是游戏启动即崩，或者在很晚的时候才因为某个函数地址不对而炸，现场极难判断。
/// 正确做法是写同目录的 `.tmp`（同卷同目录才能保证 rename 是原子的），
/// 落盘后再 `rename` 覆盖目标；rename 在同一卷上是原子的，游戏要么看到旧文件、
/// 要么看到完整的新文件，不存在中间态。
///
/// 失败的 tmp 要尽量清掉：投放通常是提权跑的，残留在游戏目录里的 `.tmp`
/// 会被 steam 的文件校验当成「多余文件」处理掉，也可能被用户当成病毒。
fn write_dll(dir: &Path, name: &str, bytes: &[u8], lines: &mut Vec<String>) -> Result<(), String> {
    let dst = dir.join(name);
    let bak = dir.join(format!("{name}.bak"));

    // 已有同名文件且**不是**本软件自己的官方代理时才备份为 .bak：
    // 1) 判据是 `valid_backup` 而不是「文件存在」—— 0 字节残壳必须当成没有；
    // 2) 若 `dst` 本身就是官方代理（重复投放或升级投放），绝不能把它写进 `.bak`，
    //    否则用户撤回代理时会把旧版代理当成「原件」还原回来。
    let dst_is_our_proxy = dst.is_file() && is_known_official_proxy_file(&dst);
    if dst.is_file() && !dst_is_our_proxy && !valid_original_backup(&bak) {
        if bak.is_file() {
            // 空壳或历史污染的官方代理 .bak 先清掉，确保能把真正的第三方原件备份下来
            let _ = std::fs::remove_file(&bak);
        }
        if let Err(e) = std::fs::copy(&dst, &bak) {
            lines.push(format!("备份 {} 失败（继续）：{e}", dst.display()));
        }
    }

    // 原子写：先落 .tmp，再 rename 覆盖。`sweep_tmp` 顺手清掉上次崩溃留下的残骸。
    let tmp = dir.join(format!("{name}.tmp"));
    sweep_tmp(dir, name, lines);
    let write_tmp = || -> std::io::Result<()> {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        // 让元数据（长度、时间戳）也落到盘上，否则断电后可能 rename 到一个空文件。
        f.sync_all()?;
        Ok(())
    };
    if let Err(e) = write_tmp() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写 {} 失败：{e}", tmp.display()));
    }

    match std::fs::rename(&tmp, &dst) {
        Ok(()) => {
            lines.push(format!("已投放 {}", dst.display()));
            Ok(())
        }
        Err(first) => {
            // 多半是游戏正在运行、DLL 已被映射 → 改名让位再写。
            // 但**不能覆盖已有的有效 .bak**，且官方代理本身让位时走 `.old` 不污染 `.bak`。
            if dst.is_file() {
                let aside = if dst_is_our_proxy || valid_original_backup(&bak) {
                    dir.join(format!("{name}.old"))
                } else {
                    bak.clone()
                };
                let _ = std::fs::rename(&dst, &aside);
                if std::fs::rename(&tmp, &dst).is_ok() {
                    lines.push(format!(
                        "已投放 {}（原文件被占用，已改名让位到 {}）",
                        dst.display(),
                        aside.display()
                    ));
                    return Ok(());
                }
            }
            let _ = std::fs::remove_file(&tmp);
            Err(format!("写 {} 失败：{first}", dst.display()))
        }
    }
}

/// 清掉上次崩溃/断电留下的 `name.tmp`（只清 1 小时以前的，正在写的别动）。
fn sweep_tmp(dir: &Path, name: &str, lines: &mut Vec<String>) {
    let tmp = dir.join(format!("{name}.tmp"));
    let Ok(meta) = std::fs::metadata(&tmp) else {
        return;
    };
    let stale = meta
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs() > 3600)
        .unwrap_or(false);
    if stale && std::fs::remove_file(&tmp).is_ok() {
        lines.push(format!("已清理残留的临时文件 {}", tmp.display()));
    }
}

/// 撤回：删掉两个 DLL + ini，有**有效** `.bak` 就还原。
pub fn remove(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for name in [DLL13, DLL14, INI_NAME] {
        let path = dir.join(name);
        if path.is_file() {
            match std::fs::remove_file(&path) {
                Ok(()) => lines.push(format!("已删除：{}", path.display())),
                Err(e) => lines.push(format!("删除失败：{} → {e}", path.display())),
            }
        }
        let bak = dir.join(format!("{name}.bak"));
        if bak.is_file() && !valid_backup(&bak) {
            // 0 字节备份不能还原：那会把「原件」换成一个空文件，比不还原更糟。
            let _ = std::fs::remove_file(&bak);
            lines.push(format!(
                "丢弃空的 {}（上次备份没写成功，不再回填）",
                bak.display()
            ));
            continue;
        }
        if valid_backup(&bak) {
            if is_known_official_proxy_file(&bak) {
                // 历史重复投放把旧版官方代理误写进 .bak 时，直接清理而绝不还原回去。
                let _ = std::fs::remove_file(&bak);
                lines.push(format!(
                    "丢弃旧版代理备份 {}（非游戏原件，不再回填）",
                    bak.display()
                ));
                continue;
            }
            match std::fs::rename(&bak, &path) {
                Ok(()) => lines.push(format!("已还原：{}", path.display())),
                Err(e) => lines.push(format!("还原失败：{} → {e}", path.display())),
            }
        }
    }
    if lines.is_empty() {
        lines.push("没有可撤回的文件。".to_string());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bot-sys-proxy-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn target_id_splits_by_executable_name() {
        assert_eq!(target_id_for("eFootball.exe"), 1);
        assert_eq!(target_id_for("eFootballOnline.exe"), 2);
        // 大小写不敏感
        assert_eq!(target_id_for("EFOOTBALLONLINE.EXE"), 2);
    }

    #[test]
    fn deploy_writes_both_dlls_and_ini() {
        let dir = temp_dir("deploy");
        let report = deploy(&dir, "eFootball.exe").unwrap();
        assert_eq!(report.target_id, 1);
        assert_eq!(report.exe_name, "eFootball.exe");

        assert_eq!(std::fs::read(dir.join(DLL13)).unwrap().len(), EMBEDDED_DLL13.len());
        assert_eq!(std::fs::read(dir.join(DLL14)).unwrap().len(), EMBEDDED_DLL14.len());

        let ini = std::fs::read_to_string(dir.join(INI_NAME)).unwrap();
        assert!(ini.contains("TargetProcess=eFootball.exe"));
        assert!(ini.contains("TargetId=1"));
        // 关键：只有一个反斜杠。两个会让映射名对不上。
        assert!(ini.contains(r"SharedName=Local\EfootballBot.Pad.v1"));
        assert!(!ini.contains(r"Local\\EfootballBot"));
        assert!(ini.contains("Enable=1"));
        assert!(ini.contains("HeartbeatTimeoutMs=1500"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_backs_up_existing_dll_and_remove_restores_it() {
        let dir = temp_dir("backup");
        std::fs::write(dir.join(DLL13), b"original-dll").unwrap();

        deploy(&dir, "eFootball.exe").unwrap();
        // 原文件被备份
        assert_eq!(std::fs::read(dir.join(format!("{DLL13}.bak"))).unwrap(), b"original-dll");

        let lines = remove(&dir);
        assert!(lines.iter().any(|l| l.contains("已还原")));
        // 撤回后原始内容回来
        assert_eq!(std::fs::read(dir.join(DLL13)).unwrap(), b"original-dll");
        assert!(!dir.join(INI_NAME).exists());
        assert!(!dir.join(DLL14).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_backup_is_not_treated_as_a_real_one() {
        // 真实事故：某次投放因权限失败，留下 0 字节的 `xinput1_3.dll.bak`。
        // 之后提权重投成功，但旧的「存在即跳过」判据让真正的原件再也没被备下来。
        // 若此时撤回，就会把 0 字节盖回原名 —— 用户的原版 DLL 永久丢失。
        let dir = temp_dir("emptybak");
        std::fs::write(dir.join(DLL13), b"the-original").unwrap();
        std::fs::write(dir.join(format!("{DLL13}.bak")), b"").unwrap(); // 0 字节残壳

        deploy(&dir, "eFootball.exe").unwrap();
        // 空壳被丢弃，原件被重新备份
        let bak = std::fs::read(dir.join(format!("{DLL13}.bak"))).unwrap();
        assert_eq!(bak, b"the-original", "0 字节 .bak 必须被当成没有备份");
        // 投放后 dst 是我们的 DLL
        assert_eq!(std::fs::read(dir.join(DLL13)).unwrap().len(), EMBEDDED_DLL13.len());

        remove(&dir);
        assert_eq!(std::fs::read(dir.join(DLL13)).unwrap(), b"the-original");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_drops_empty_backup_instead_of_restoring_it() {
        let dir = temp_dir("emptybak2");
        std::fs::write(dir.join(DLL13), EMBEDDED_DLL13).unwrap();
        std::fs::write(dir.join(format!("{DLL13}.bak")), b"").unwrap();

        let lines = remove(&dir);
        // 如实说明丢了一个空备份，不静默「还原」成空文件
        assert!(lines.iter().any(|l| l.contains("丢弃空的")), "lines={lines:?}");
        assert!(lines.iter().any(|l| l.contains("已删除")));
        assert!(!dir.join(DLL13).exists(), "不能留下 0 字节的 xinput1_3.dll");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_twice_does_not_clobber_first_backup() {
        let dir = temp_dir("twice");
        std::fs::write(dir.join(DLL13), b"original-dll").unwrap();
        deploy(&dir, "eFootball.exe").unwrap();
        // 第二次投放时 dst 已经是我们的 DLL，不该把 .bak 覆盖成自己的副本
        deploy(&dir, "eFootball.exe").unwrap();
        assert_eq!(std::fs::read(dir.join(format!("{DLL13}.bak"))).unwrap(), b"original-dll");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_on_clean_dir_reports_nothing_to_do() {
        let dir = temp_dir("clean");
        let lines = remove(&dir);
        assert_eq!(lines, vec!["没有可撤回的文件。".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_proxy_detects_deployed_state() {
        let dir = temp_dir("has");
        assert!(!has_proxy(&dir));
        deploy(&dir, "eFootballOnline.exe").unwrap();
        assert!(has_proxy(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn access_denied_is_recognised_in_both_locales() {
        // 同一件事有两种文案：Rust 的 io::Error 走系统语言，
        // 中文 Windows 给「拒绝访问。(os error 5)」，英文给 "Access is denied. (os error 5)"。
        // 只认其中一种会漏掉另一半用户，进而把「需要提权」误报成普通失败。
        assert!(is_access_denied(
            "写 D:\\x\\xinput1_3.dll 失败：拒绝访问。 (os error 5)"
        ));
        assert!(is_access_denied(
            "写 C:\\y\\xinput1_3.dll 失败：Access is denied. (os error 5)"
        ));
        assert!(is_access_denied("删除失败：... → os error 5"));
        // 别的错误不能误判成权限问题，否则会凭空弹 UAC
        assert!(!is_access_denied("写 x 失败：找不到路径。 (os error 3)"));
        assert!(!is_access_denied("没有可撤回的文件。"));
    }

    #[test]
    fn embedded_dlls_are_real_pe_files() {
        // MZ 头 —— 确认 include_bytes 拿到的是真 DLL 而不是空文件
        assert!(EMBEDDED_DLL13.starts_with(b"MZ"));
        assert!(EMBEDDED_DLL14.starts_with(b"MZ"));
        assert!(EMBEDDED_DLL13.len() > 50_000);
        assert!(EMBEDDED_DLL14.len() > 50_000);
    }

    #[test]
    fn deploy_normalizes_exe_suffix_and_has_proxy_for_rejects_missing_exe() {
        let dir = temp_dir("normalize-exe");
        // 传入不带 .exe 的进程名也必须写出带 .exe 的 TargetProcess
        let report = deploy(&dir, "eFootballOnline").unwrap();
        assert_eq!(report.exe_name, "eFootballOnline.exe");
        assert_eq!(report.target_id, 2);

        let ini = std::fs::read_to_string(dir.join(INI_NAME)).unwrap();
        assert!(ini.contains("TargetProcess=eFootballOnline.exe"));
        assert!(ini.contains("TargetId=2"));
        assert!(has_proxy_for(&dir, "eFootballOnline"));
        assert!(has_proxy_for(&dir, "eFootballOnline.exe"));
        assert!(!has_proxy_for(&dir, "eFootball"));

        // 若目录中残存旧版漏写 .exe 的 ini，has_proxy_for 必须判为不匹配，提醒重新投放
        let broken_ini = ini.replace("TargetProcess=eFootballOnline.exe", "TargetProcess=eFootballOnline");
        std::fs::write(dir.join(INI_NAME), broken_ini).unwrap();
        assert!(has_proxy(&dir));
        assert!(!has_proxy_for(&dir, "eFootballOnline"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_proxy_for_rejects_outdated_or_partial_dlls() {
        let dir = temp_dir("outdated-dll");
        deploy(&dir, "eFootball.exe").unwrap();
        assert!(has_proxy_for(&dir, "eFootball.exe"));

        // 模拟旧版 xinput1_3.dll 残留（内容与当前内嵌字节不同）
        std::fs::write(dir.join(DLL13), b"legacy-proxy-dll").unwrap();
        assert!(has_proxy(&dir));
        assert!(
            !has_proxy_for(&dir, "eFootball.exe"),
            "旧版代理 DLL 必须触发重新投放提示"
        );

        // 恢复 1_3 后删掉 1_4：缺少 1_4 也不应判为最新完整投放
        std::fs::write(dir.join(DLL13), EMBEDDED_DLL13).unwrap();
        std::fs::remove_file(dir.join(DLL14)).unwrap();
        assert!(!has_proxy_for(&dir, "eFootball.exe"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redeploy_without_original_does_not_create_proxy_backup() {
        let dir = temp_dir("redeploy-nobak");
        // 游戏目录原本无 xinput1_3.dll / xinput1_4.dll
        deploy(&dir, "eFootball.exe").unwrap();
        assert!(!dir.join(format!("{DLL13}.bak")).exists());

        // 再次投放（模拟升级或重复投放）：绝不能把我们自己的代理 DLL 备份成 .bak
        deploy(&dir, "eFootball.exe").unwrap();
        assert!(
            !dir.join(format!("{DLL13}.bak")).exists(),
            "重复投放不得将官方代理 DLL 备份为 .bak"
        );
        assert!(!dir.join(format!("{DLL14}.bak")).exists());

        // 撤回后目录应彻底干净
        remove(&dir);
        assert!(!dir.join(DLL13).exists());
        assert!(!dir.join(DLL14).exists());
        assert!(!dir.join(INI_NAME).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_discards_backup_that_is_our_own_proxy() {
        let dir = temp_dir("discard-proxy-bak");
        deploy(&dir, "eFootball.exe").unwrap();
        // 模拟旧版本重复投放留下的 .bak（里面是官方代理而非游戏原件）
        std::fs::write(dir.join(format!("{DLL13}.bak")), EMBEDDED_DLL13).unwrap();

        let lines = remove(&dir);
        assert!(lines.iter().any(|l| l.contains("丢弃旧版代理备份")), "lines={lines:?}");
        assert!(
            !dir.join(DLL13).exists(),
            "撤回时绝不能把旧版官方代理从 .bak 还原回去"
        );
        assert!(!dir.join(format!("{DLL13}.bak")).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_proxy_distinguishes_missing_current_damaged_and_unknown() {
        let dir = temp_dir("inspect-status");
        assert_eq!(inspect_proxy(&dir, "eFootball.exe"), ProxyStatus::Missing);
        assert!(!inspect_proxy(&dir, "eFootball.exe").needs_update());

        // 第三方未知 DLL 且无 ini：应判为 Unknown，不误弹「旧版官方代理」
        std::fs::write(dir.join(DLL13), b"third-party-mod-dll").unwrap();
        assert_eq!(inspect_proxy(&dir, "eFootball.exe"), ProxyStatus::Unknown);
        assert!(!inspect_proxy(&dir, "eFootball.exe").needs_update());

        // 正常投放后应为 Current
        deploy(&dir, "eFootball.exe").unwrap();
        assert_eq!(inspect_proxy(&dir, "eFootball.exe"), ProxyStatus::Current);
        assert!(!inspect_proxy(&dir, "eFootball.exe").needs_update());

        // 删除 xinput1_4.dll 或 ini 不匹配：应判为 Damaged 且 needs_update() == true
        std::fs::remove_file(dir.join(DLL14)).unwrap();
        assert_eq!(inspect_proxy(&dir, "eFootball.exe"), ProxyStatus::Damaged);
        assert!(inspect_proxy(&dir, "eFootball.exe").needs_update());

        // Enable=0 时 has_proxy_for 必须判为 false，且 inspect_proxy 判为 Damaged
        deploy(&dir, "eFootball.exe").unwrap();
        let ini = std::fs::read_to_string(dir.join(INI_NAME)).unwrap();
        std::fs::write(dir.join(INI_NAME), ini.replace("Enable=1", "Enable=0")).unwrap();
        assert!(!has_proxy_for(&dir, "eFootball.exe"));
        assert_eq!(inspect_proxy(&dir, "eFootball.exe"), ProxyStatus::Damaged);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_replaces_polluted_proxy_backup_when_backing_up_third_party_dll() {
        let dir = temp_dir("polluted-bak-thirdparty");
        // 目录里已有历史污染的官方代理 .bak，同时当前 DLL 是用户/游戏的新原件
        std::fs::write(dir.join(format!("{DLL13}.bak")), EMBEDDED_DLL13).unwrap();
        std::fs::write(dir.join(DLL13), b"new-original-dll").unwrap();

        deploy(&dir, "eFootball.exe").unwrap();
        assert_eq!(
            std::fs::read(dir.join(format!("{DLL13}.bak"))).unwrap(),
            b"new-original-dll",
            "历史污染的官方代理 .bak 不应阻止备份新的第三方原件"
        );

        remove(&dir);
        assert_eq!(
            std::fs::read(dir.join(DLL13)).unwrap(),
            b"new-original-dll"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
