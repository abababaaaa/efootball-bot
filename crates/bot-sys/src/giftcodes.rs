//! 国服礼包码库：云端拉取、本地缓存与系统剪贴板写入。
//!
//! 远端拉取顺序（复用 `update.rs` 的公开 R2 主源与 GitHub 镜像）：
//! 1. 用户自定义 URL（若配置了非空 `RemoteUrl`）
//! 2. 内置公开 R2：`{BUILTIN_PRIMARY_BASE_URL}/gift-codes.json`（国内直连、`no-cache`）
//! 3. GitHub Raw 及加速镜像兜底
//! 4. 全部网络源失败时回退到本地缓存文件（或工作目录 `gift-codes.json`）

use std::collections::HashSet;
use std::path::Path;

use crate::{http, update};

/// 远端与仓库根目录中的礼包码库文件名。
pub const GIFT_CODES_FILENAME: &str = "gift-codes.json";

/// 单条礼包码记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiftCodeEntry {
    /// 发布/生效日期（建议 `YYYY-MM-DD`，按字符串倒序展示）。
    pub date: String,
    /// 礼包码正文（已去除首尾空白）。
    pub code: String,
    /// 奖励或来源说明（可选）。
    pub note: String,
}

/// 礼包码库快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GiftCodeLibrary {
    pub updated_at: String,
    pub codes: Vec<GiftCodeEntry>,
}

/// 一次拉取的结果。
#[derive(Debug, Clone)]
pub struct FetchResult {
    pub library: GiftCodeLibrary,
    /// 来源描述（用于 UI 状态提示）。
    pub source: String,
    /// 是否来自本地缓存/本地文件。
    pub from_cache: bool,
}

/// 构造候选远端 URL 列表（按优先级）。
pub fn candidate_urls(custom_url: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let custom = custom_url.trim();
    if !custom.is_empty() {
        out.push(("自定义源", custom.to_string()));
    }
    let r2 = format!(
        "{}/{}",
        update::BUILTIN_PRIMARY_BASE_URL.trim_end_matches('/'),
        GIFT_CODES_FILENAME
    );
    out.push(("主源 R2", r2));

    let raw_gh = format!(
        "https://raw.githubusercontent.com/{}/main/{}",
        update::DEFAULT_REPOSITORY,
        GIFT_CODES_FILENAME
    );
    out.push(("GitHub Raw", raw_gh.clone()));
    for prefix in update::MIRROR_PREFIXES {
        out.push(("GitHub 镜像", format!("{prefix}{raw_gh}")));
    }
    out
}

/// 解析 `gift-codes.json`（容错：兼容大小写字段名，按礼包码大小写不敏感去重，按日期倒序）。
pub fn parse_library(text: &str) -> Result<GiftCodeLibrary, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    let v: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("礼包码库 JSON 解析失败：{e}"))?;

    let updated_at = v
        .get("updatedAt")
        .or_else(|| v.get("UpdatedAt"))
        .or_else(|| v.get("updated_at"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let arr = v
        .get("codes")
        .or_else(|| v.get("Codes"))
        .and_then(|x| x.as_array())
        .ok_or_else(|| "礼包码库缺少 codes 数组".to_string())?;

    let mut seen = HashSet::new();
    let mut codes = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(code_raw) = item
            .get("code")
            .or_else(|| item.get("Code"))
            .and_then(|x| x.as_str())
        else {
            continue;
        };
        let code = code_raw.trim();
        if code.is_empty() {
            continue;
        }
        let key = code.to_ascii_uppercase();
        if !seen.insert(key) {
            continue;
        }
        let date = item
            .get("date")
            .or_else(|| item.get("Date"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let note = item
            .get("note")
            .or_else(|| item.get("Note"))
            .or_else(|| item.get("desc"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        codes.push(GiftCodeEntry {
            date,
            code: code.to_string(),
            note,
        });
    }

    // 按日期倒序，日期相同保持原顺序（sort_by 在 Rust 中是稳定排序）。
    codes.sort_by(|a, b| b.date.cmp(&a.date));

    Ok(GiftCodeLibrary { updated_at, codes })
}

/// 从本地文件读取礼包码库。
pub fn load_local_library(path: &Path) -> Result<GiftCodeLibrary, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("读取本地礼包码库失败：{e}"))?;
    parse_library(&text)
}

/// 同步拉取最新礼包码库（阻塞调用，UI 层应放后台线程）。
pub fn fetch_library(custom_url: &str, cache_path: Option<&Path>) -> Result<FetchResult, String> {
    let mut last_err = String::new();
    for (label, url) in candidate_urls(custom_url) {
        match http::get(&url, "Cache-Control: no-cache\r\n") {
            Ok(resp) if resp.ok() => match parse_library(&resp.body) {
                Ok(lib) => {
                    if let Some(cp) = cache_path {
                        if let Some(parent) = cp.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let _ = std::fs::write(cp, resp.body.as_bytes());
                    }
                    return Ok(FetchResult {
                        library: lib,
                        source: label.to_string(),
                        from_cache: false,
                    });
                }
                Err(e) => {
                    last_err = format!("{label} 内容无效：{e}");
                }
            },
            Ok(resp) => {
                last_err = format!("{label} 返回 HTTP {}", resp.status);
            }
            Err(e) => {
                last_err = format!("{label} 请求失败：{e}");
            }
        }
    }

    // 远端全部失败：优先读本地缓存，其次读当前目录 gift-codes.json（方便本地测试）。
    if let Some(cp) = cache_path {
        if let Ok(lib) = load_local_library(cp) {
            return Ok(FetchResult {
                library: lib,
                source: "本地缓存".to_string(),
                from_cache: true,
            });
        }
    }
    let cwd_file = Path::new(GIFT_CODES_FILENAME);
    if cwd_file.is_file() {
        if let Ok(lib) = load_local_library(cwd_file) {
            return Ok(FetchResult {
                library: lib,
                source: "本地文件".to_string(),
                from_cache: true,
            });
        }
    }

    Err(if last_err.is_empty() {
        "拉取礼包码库失败".to_string()
    } else {
        last_err
    })
}

// ===========================================================================
// 系统剪贴板写入（供国服礼包码弹窗按手柄 Y 粘贴）
// ===========================================================================

/// 将纯文本写入 Windows 系统剪贴板（UTF-16 `CF_UNICODETEXT`）。
///
/// 剪贴板可能被其它进程瞬间占用，因此对 `OpenClipboard` 做最多 8 次短重试。
#[cfg(windows)]
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use std::ptr;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: isize) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, hmem: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(0) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return Err(format!("打开系统剪贴板失败（Win32 {}）", GetLastError()));
        }

        if EmptyClipboard() == 0 {
            let err = GetLastError();
            CloseClipboard();
            return Err(format!("清空系统剪贴板失败（Win32 {err}）"));
        }

        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            let err = GetLastError();
            CloseClipboard();
            return Err(format!("分配剪贴板内存失败（Win32 {err}）"));
        }

        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let err = GetLastError();
            GlobalFree(hmem);
            CloseClipboard();
            return Err(format!("锁定剪贴板内存失败（Win32 {err}）"));
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        GlobalUnlock(hmem);

        let res = SetClipboardData(CF_UNICODETEXT, hmem);
        if res.is_null() {
            let err = GetLastError();
            GlobalFree(hmem);
            CloseClipboard();
            return Err(format!("写入系统剪贴板失败（Win32 {err}）"));
        }

        // SetClipboardData 成功后内存所有权移交系统，禁止 GlobalFree。
        CloseClipboard();
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn set_clipboard_text(_text: &str) -> Result<(), String> {
    Err("当前平台不支持写入系统剪贴板".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dedups_and_sorts_by_date_desc() {
        let raw = r#"{
            "updatedAt": "2026-12-17",
            "codes": [
                { "date": "2026-12-10", "code": "OLD100", "note": "旧码" },
                { "date": "2026-12-17", "code": "NEW200", "note": "今日福利" },
                { "date": "2026-12-17", "code": "new200", "note": "重复忽略" },
                { "date": "2026-12-15", "code": "MID150", "note": "" }
            ]
        }"#;
        let lib = parse_library(raw).unwrap();
        assert_eq!(lib.updated_at, "2026-12-17");
        let codes: Vec<&str> = lib.codes.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, vec!["NEW200", "MID150", "OLD100"]);
    }

    #[test]
    fn candidate_urls_prioritize_custom_then_r2_then_github() {
        let urls = candidate_urls("https://example.com/codes.json");
        assert_eq!(urls[0].0, "自定义源");
        assert_eq!(urls[1].0, "主源 R2");
        assert!(urls[1].1.ends_with("/gift-codes.json"));
        assert_eq!(urls[2].0, "GitHub Raw");
    }
}
