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

/// 校验：够大 + 头两字节是 `PK`。
fn validate_zip(path: &Path) -> Result<u64, String> {
    let size = std::fs::metadata(path).map_err(|e| format!("读不到安装包：{e}"))?.len();
    if size < min_zip_bytes() {
        return Err(format!("安装包不完整（{size} 字节，正常约 38 MB）"));
    }
    let head = std::fs::read(path).map_err(|e| format!("读不到安装包：{e}"))?;
    if head.len() < 4 || head[0] != 0x50 || head[1] != 0x4B {
        return Err("下载内容不是 ZIP（镜像返回了错误页）".to_string());
    }
    Ok(size)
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
                progress(format!("正在解包（{:.1} MB）…", bytes as f64 / 1_048_576.0));
                let work = std::env::temp_dir().join(format!("fastgithub-x-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&work);
                let step = extract_zip(&tmp_zip, &work).and_then(|_| {
                    let exe = find_kernel_exe(&work)
                        .ok_or_else(|| "安装包里找不到 FastGithub.exe".to_string())?;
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
}
