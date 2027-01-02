//! GitHub 加速内核（FastGithub）的下载与安装。
//!
//! 对齐正式版 `src/EfootballBot/Core/System/FastGithubKernel.cs` 的下载段：
//! 镜像链逐个试 → 校验是 zip（防镜像返回 HTML 错误页被当成安装包）→ 解包取
//! `FastGithub.exe` → 先写 `.new` 再原子替换（失败不留半个 exe）。
//!
//! 只做「下载并装好」这一件事。hosts 改写 / 一键加速 / 还原 / 自愈是另一套逻辑，
//! 需要管理员写 hosts 与节点探测，那是独立一轮的活，这里不假装已经做了。

use std::path::{Path, PathBuf};
use std::time::Duration;

pub const REPO: &str = "Yoolk233/FastGithub";
pub const RELEASE_TAG: &str = "fast";
pub const VERSION: &str = "1.2.0";
pub const ASSET_NAME: &str = "FastGithub1.2.0_Windows.zip";
pub const EXE_NAME: &str = "FastGithub.exe";
pub const INNER_DIR: &str = "FastGithub_Light";
pub const DOC_NAME: &str = "FastGithub 使用说明.txt";

/// 起止标记与正式版一致，后面做 hosts 改写时要靠它定位自己那段。
pub const MARK_BEGIN: &str = "# ==== FastGithub BEGIN (auto generated) ====";
pub const MARK_END: &str = "# ==== FastGithub END ====";

/// 安装包最小合理体积。低于这个数基本就是镜像返回的错误页。
const MIN_ZIP_BYTES: u64 = 5_000_000;

/// 体积下限。默认 5 MB（真包约 38 MB）；`PITCH_KERNEL_MIN_BYTES` 可放低，
/// 让桩用小 zip 走完整条安装链，否则验一次要下 38 MB。
fn min_zip_bytes() -> u64 {
    std::env::var("PITCH_KERNEL_MIN_BYTES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(MIN_ZIP_BYTES)
}

/// 预期的 FastGithub 1.2.0 安装包 SHA256。
///
/// **待人工补齐**：在拿到官方核准的 `FastGithub1.2.0_Windows.zip` SHA256 之前保持 `None`
/// （跳过强校验，行为与历史一致）。填入后，下载的 ZIP 摘要不符即拒绝并保留已有安装。
/// 环境变量 `PITCH_KERNEL_SHA256` 可在调试 / 自建镜像时覆盖。
pub const PINNED_ZIP_SHA256: Option<&str> = None;

/// 取本次期望的 ZIP SHA256：环境变量优先，其次内置常量。均无则返回 `None`。
fn expected_zip_sha256() -> Option<String> {
    if let Ok(v) = std::env::var("PITCH_KERNEL_SHA256") {
        let v = v.trim().to_ascii_lowercase();
        if v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Some(v);
        }
    }
    PINNED_ZIP_SHA256
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// 校验 ZIP 的 SHA256 是否等于期望值，不符返回错误（拒绝安装、保留已有内核）。
fn verify_zip_sha256(path: &Path, want: &str) -> Result<(), String> {
    if crate::applier::sha256_file(path).ok().as_deref() == Some(want) {
        Ok(())
    } else {
        Err("内核包 SHA256 不符，已拒绝（保留现有内核）".to_string())
    }
}

pub fn release_asset_url() -> String {
    // PITCH_KERNEL_URL 允许指到自建镜像/本地桩：企业内网拿不到 GitHub 时用得上，
    // 也是唯一能在不真下 38 MB 的前提下验证「校验 + 解包 + 安装」这条链的办法。
    if let Ok(u) = std::env::var("PITCH_KERNEL_URL") {
        if u.starts_with("http://") || u.starts_with("https://") {
            return u;
        }
    }
    format!("https://github.com/{REPO}/releases/download/{RELEASE_TAG}/{ASSET_NAME}")
}

/// 内核目录：`<data>/fastgithub/`。
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("fastgithub")
}

pub fn exe_path(data_dir: &Path) -> PathBuf {
    dir(data_dir).join(EXE_NAME)
}

pub fn is_installed(data_dir: &Path) -> bool {
    exe_path(data_dir).is_file()
}

/// 用系统 `tar.exe`（Windows 10 1803+ 自带 bsdtar，认 zip）解包。
///
/// 自己写 deflate 是能写，但那是几百行没人测过的位操作，只在「装内核 / 装老 zip 更新包」
/// 这两条冷路径上跑；一旦有 bug 就是把坏文件装到用户机器上。libarchive 更可靠。
pub fn extract_zip(zip: &Path, out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("建解包目录失败：{e}"))?;
    let o = crate::exec::run(
        "tar.exe",
        &["-xf", &zip.to_string_lossy(), "-C", &out.to_string_lossy()],
        Duration::from_secs(180),
    );
    if o.status != 0 || o.timed_out {
        return Err(format!("解包失败（tar 退出码 {}）：{}", o.status, o.text.trim()));
    }
    Ok(())
}

/// 在解包目录里找内核 exe：先按正式版的内层目录，再全目录搜同名文件。
fn find_kernel_exe(root: &Path) -> Option<PathBuf> {
    let prefer = root.join(INNER_DIR).join(EXE_NAME);
    if prefer.is_file() {
        return Some(prefer);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = std::fs::read_dir(&d).ok()?;
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .map(|n| n.eq_ignore_ascii_case(EXE_NAME))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
    }
    None
}

/// 校验：够大 + 头两字节是 `PK`（只读前 4 字节魔数，不整包读进内存）。
fn validate_zip(path: &Path) -> Result<u64, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("读不到安装包：{e}"))?.len();
    if size < min_zip_bytes() {
        return Err(format!("安装包不完整（{size} 字节，正常约 38 MB）"));
    }
    if size < 4 {
        return Err(format!("安装包不完整（{size} 字节，正常约 38 MB）"));
    }
    // 只读前 4 字节验 PK 魔数，不再把整份 38 MB 读进内存。
    let is_zip = crate::applier::file_starts_with(path, b"PK")
        .map_err(|e| format!("读不到安装包：{e}"))?;
    if !is_zip {
        return Err("下载内容不是 ZIP（镜像返回了错误页）".to_string());
    }
    Ok(size)
}

/// 对归档条目做安全预检（纯函数，便于单测）。
///
/// 拒绝：空归档、`..` 路径穿越、盘符 / 绝对路径、缺失 `FastGithub.exe`。
fn validate_zip_entries(entries: &[String]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("归档为空".to_string());
    }
    let has_exe = entries.iter().any(|e| {
        e.rsplit(['/', '\\'])
            .next()
            .map(|n| n.eq_ignore_ascii_case(EXE_NAME))
            .unwrap_or(false)
    });
    if !has_exe {
        return Err("安装包里找不到 FastGithub.exe".to_string());
    }
    for e in entries {
        let drive = e.as_bytes().get(1) == Some(&b':');
        let absolute = e.starts_with('/') || e.starts_with('\\');
        let traversal = e.split(['/', '\\']).any(|c| c == "..");
        if drive || absolute || traversal {
            return Err(format!("归档条目路径不安全：{e}"));
        }
    }
    Ok(())
}

/// 解包前用 `tar.exe -tf` 列条目做安全预检。返回校验后的条目（调用方其实只关心成败）。
fn preflight_zip_entries(zip: &Path) -> Result<(), String> {
    let o = crate::exec::run(
        "tar.exe",
        &["-tf", &zip.to_string_lossy()],
        Duration::from_secs(60),
    );
    if o.status != 0 || o.timed_out {
        return Err(format!(
            "读取归档条目失败（tar 退出码 {}）：{}",
            o.status,
            o.text.trim()
        ));
    }
    let entries: Vec<String> = o
        .text
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    validate_zip_entries(&entries)
}

/// 下载并安装内核。逐个镜像试，任一成功即返回。
///
/// `progress` 收到的是给人看的行，界面直接显示。
pub fn download(
    data_dir: &Path,
    default_mirror: Option<&str>,
    progress: &mut dyn FnMut(String),
) -> Result<PathBuf, String> {
    let target_dir = dir(data_dir);
    std::fs::create_dir_all(&target_dir).map_err(|e| format!("建内核目录失败：{e}"))?;

    let tmp_zip = std::env::temp_dir().join(format!(
        "fastgithub-{}.zip",
        std::process::id()
    ));
    let candidates = crate::update::with_mirrors(&release_asset_url(), default_mirror);
    let mut last = String::from("没有可用的下载通道");

    for (i, url) in candidates.iter().enumerate() {
        let host = crate::http::host_of(url).unwrap_or_else(|| "?".into());
        progress(format!("正在下载内核（{}/{}）{host}…", i + 1, candidates.len()));
        let mut reported = 0u64;
        let r = crate::http::download_to(url, &tmp_zip, &mut |done, total| {
            // 每 2 MB 报一次：38 MB 的包，界面刷新不会刷成刷屏。
            if done - reported >= 2 * 1024 * 1024 || done == total {
                reported = done;
                progress(format!(
                    "已下载 {:.1} / {:.1} MB（{host}）",
                    done as f64 / 1_048_576.0,
                    total as f64 / 1_048_576.0
                ));
            }
        });
        if let Err(e) = r {
            last = format!("{host}：{e}");
            let _ = std::fs::remove_file(&tmp_zip);
            continue;
        }
        match validate_zip(&tmp_zip) {
            Ok(bytes) => {
                // 有期望摘要时先校验 ZIP 的 SHA256，不符即拒绝并保留已有安装（不删旧内核）。
                if let Some(want) = expected_zip_sha256() {
                    if let Err(e) = verify_zip_sha256(&tmp_zip, &want) {
                        last = format!("{host}：{e}");
                        let _ = std::fs::remove_file(&tmp_zip);
                        continue;
                    }
                }
                // 解包前安全预检：空归档 / `..` 穿越 / 盘符绝对路径 / 缺 FastGithub.exe。
                if let Err(e) = preflight_zip_entries(&tmp_zip) {
                    last = format!("{host}：{e}");
                    let _ = std::fs::remove_file(&tmp_zip);
                    continue;
                }
                progress(format!("正在解包（{:.1} MB）…", bytes as f64 / 1_048_576.0));
                let work = std::env::temp_dir().join(format!("fastgithub-x-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&work);
                let step = extract_zip(&tmp_zip, &work).and_then(|_| -> Result<(), String> {
                    let exe = find_kernel_exe(&work)
                        .ok_or_else(|| "安装包里找不到 FastGithub.exe".to_string())?;
                    // 解包后再验一次 MZ 魔数：拿不到合法 PE 就放弃，保持原有内核不变。
                    if !crate::applier::file_starts_with(&exe, b"MZ").unwrap_or(false) {
                        return Err("FastGithub.exe 不是 PE 可执行文件（MZ 魔数校验失败）".to_string());
                    }
                    let staged = exe_path(data_dir).with_extension("exe.new");
                    std::fs::copy(&exe, &staged).map_err(|e| format!("复制内核失败：{e}"))?;
                    // 先写 .new 再替换：中途失败不会在目标位置留下半个 exe。
                    std::fs::rename(&staged, exe_path(data_dir))
                        .map_err(|e| format!("安装内核失败：{e}"))?;
                    // 使用说明跟着一起放，用户出问题时能照着关代理。
                    let doc = work.join(INNER_DIR).join(DOC_NAME);
                    if doc.is_file() {
                        let _ = std::fs::copy(&doc, target_dir.join(DOC_NAME));
                    }
                    Ok(())
                });
                let _ = std::fs::remove_dir_all(&work);
                let _ = std::fs::remove_file(&tmp_zip);
                match step {
                    Ok(()) => {
                        progress(format!("内核已就绪（FastGithub {VERSION}）"));
                        return Ok(exe_path(data_dir));
                    }
                    Err(e) => {
                        last = format!("{host}：{e}");
                        continue;
                    }
                }
            }
            Err(e) => {
                last = format!("{host}：{e}");
                let _ = std::fs::remove_file(&tmp_zip);
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_zip);
    Err(format!("所有下载通道均失败（最后一条：{last}）"))
}

/// 本地内核文件的体积（未安装返回 None）。不读 PE 版本信息——那要把整个文件
/// 映射进来解析资源段，只为显示一个版本号不值得。
pub fn installed_bytes(data_dir: &Path) -> Option<u64> {
    std::fs::metadata(exe_path(data_dir)).ok().map(|m| m.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_url_matches_release_layout() {
        assert_eq!(
            release_asset_url(),
            "https://github.com/Yoolk233/FastGithub/releases/download/fast/FastGithub1.2.0_Windows.zip"
        );
    }

    #[test]
    fn paths_live_under_data_dir() {
        let d = Path::new("D:\\x\\data-beta");
        assert!(exe_path(d).ends_with("fastgithub\\FastGithub.exe") || exe_path(d).ends_with("fastgithub/FastGithub.exe"));
        assert!(!is_installed(d));
        assert_eq!(installed_bytes(d), None);
    }

    #[test]
    fn tiny_or_non_zip_file_is_rejected() {
        let p = std::env::temp_dir().join("fg-validate-test.zip");
        std::fs::write(&p, b"<html>error</html>").unwrap();
        let e = validate_zip(&p).unwrap_err();
        assert!(e.contains("不完整"), "实际：{e}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn html_error_page_with_big_size_is_rejected() {
        // 镜像有时会返回一个 6 MB 的 HTML 错误页，靠体积放过它就会解包失败。
        let p = std::env::temp_dir().join("fg-validate-big.zip");
        let mut body = vec![b'<'; 6_000_000];
        body.extend_from_slice(b"html>");
        std::fs::write(&p, &body).unwrap();
        let e = validate_zip(&p).unwrap_err();
        assert!(e.contains("不是 ZIP"), "实际：{e}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn zip_entry_preflight_rejects_traversal_and_missing_exe() {
        // 缺 FastGithub.exe
        let e = validate_zip_entries(&["README.txt".to_string()]).unwrap_err();
        assert!(e.contains("FastGithub.exe"), "实际：{e}");
        // 空归档
        assert!(validate_zip_entries(&[]).unwrap_err().contains("为空"));
        // 路径穿越
        let e = validate_zip_entries(&["../evil.exe".into(), "FastGithub.exe".into()]).unwrap_err();
        assert!(e.contains("不安全"), "实际：{e}");
        // 盘符 / 绝对路径
        let e = validate_zip_entries(&["C:/evil.exe".into(), "FastGithub.exe".into()]).unwrap_err();
        assert!(e.contains("不安全"), "实际：{e}");
        let e = validate_zip_entries(&["/abs/FastGithub.exe".into()]).unwrap_err();
        assert!(e.contains("不安全"), "实际：{e}");
        // 正常：内层目录 + exe（注意条目首尾空白要能容忍）
        assert!(validate_zip_entries(&[
            "FastGithub_Light/FastGithub.exe".into(),
            "FastGithub_Light/FastGithub 使用说明.txt".into(),
        ])
        .is_ok());
    }

    #[test]
    fn sha256_mismatch_is_rejected() {
        let p = std::env::temp_dir().join("fg-sha-test.zip");
        std::fs::write(&p, b"PK\x03\x04payload").unwrap();
        let want = "f".repeat(64);
        let e = verify_zip_sha256(&p, &want).unwrap_err();
        assert!(e.contains("SHA256 不符"), "实际：{e}");
        // 正确摘要应当通过（拿真实值复算一遍）
        let real = crate::applier::sha256_file(&p).unwrap();
        assert!(verify_zip_sha256(&p, &real).is_ok());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn pinned_sha256_is_none_until_officially_filled() {
        // 官方核准摘要尚未拿到，常量必须保持 None，不得捏造假值。
        assert_eq!(PINNED_ZIP_SHA256, None);
    }
}
