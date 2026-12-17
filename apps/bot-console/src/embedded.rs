//! 内嵌资源：把模型与视觉服务文件在编译期 deflate 压缩打进 exe，首次运行时解压到缓存目录。
//!
//! ## 设计
//!
//! ```text
//!   编译期（build.rs）：deflate 压缩 .onnx / vision-svc.exe / onnxruntime.dll → include_bytes!
//!      ↓
//!   首次启动：检测缓存目录有没有解压过（按版本号与解压后字节数校验）
//!      ↓ 没有
//!   解压到 %LOCALAPPDATA%\PitchConsole\models-v3\
//!      ↓
//!   之后直接命中磁盘缓存（0ms，不重复解压）
//! ```

use std::io::Read;
use std::path::{Path, PathBuf};

// 由 build.rs 在编译期对模型 / vision-svc.exe / onnxruntime.dll 做 deflate 压缩后生成，
// 显著减小单文件 exe 体积，首次启动时按需解压到缓存目录。
include!(concat!(env!("OUT_DIR"), "/embedded_manifest.rs"));

/// 解压编译期 deflate 压缩的内嵌资源。
fn inflate_asset(asset: &EmbeddedAsset) -> Result<Vec<u8>, String> {
    let mut decoder = flate2::read::DeflateDecoder::new(asset.compressed);
    let mut out = Vec::with_capacity(asset.raw_len as usize);
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("解压内嵌资源 {} 失败：{e}", asset.rel))?;
    if out.len() as u64 != asset.raw_len {
        return Err(format!(
            "解压内嵌资源 {} 大小不匹配：期望 {} 字节，实际 {} 字节",
            asset.rel,
            asset.raw_len,
            out.len()
        ));
    }
    Ok(out)
}

/// 版本标记：模型内容变了就改这个，触发重新解压。
///
/// v4：升级为基于 1085 张实机图重训的 12 类 yolo26n.onnx（新增居中弹窗 dialog_box、
/// 选中高亮卡 focus_ring、已完成绿勾 check_mark、提醒红点 red_dot、手柄按键提示 key_prompt）。
const CACHE_VERSION: &str = "v4";

/// 内嵌资源总大小（解压后原始字节数）。
pub fn embedded_total_size() -> u64 {
    embedded_size()
}

/// 缓存目录的**候选列表**，按优先级排列。
pub fn cache_candidates(exe_dir: &Path) -> Vec<PathBuf> {
    let suffix = format!("models-{CACHE_VERSION}");
    let mut out: Vec<PathBuf> = Vec::new();

    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        out.push(PathBuf::from(base).join("PitchConsole").join(&suffix));
    }
    // 便携版：exe 旁边的 data-cache（不需要任何系统目录权限）
    out.push(exe_dir.join("data-cache").join(&suffix));
    if let Some(base) = std::env::var_os("TEMP") {
        out.push(PathBuf::from(base).join("PitchConsole").join(&suffix));
    }
    if let Some(base) = std::env::var_os("TMP") {
        out.push(PathBuf::from(base).join("PitchConsole").join(&suffix));
    }

    out
}

/// 选一个**可写**的缓存目录。
pub fn pick_cache_dir(exe_dir: &Path) -> Result<PathBuf, String> {
    let mut failures: Vec<String> = Vec::new();

    for cand in cache_candidates(exe_dir) {
        match std::fs::create_dir_all(&cand) {
            Ok(()) => {
                let probe = cand.join(".write-probe");
                match std::fs::write(&probe, b"ok") {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&probe);
                        return Ok(cand);
                    }
                    Err(e) => failures.push(format!("{}：写入失败（{e}）", cand.display())),
                }
            }
            Err(e) => failures.push(format!("{}：创建失败（{e}）", cand.display())),
        }
    }

    Err(format!(
        "没有可写的缓存目录，已尝试：\n  {}",
        failures.join("\n  ")
    ))
}

/// 缓存目录（保留旧签名，内部走 `pick_cache_dir` 的候选 1）。
pub fn cache_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    pick_cache_dir(&exe_dir).ok()
}

/// 确保模型已解压，返回模型目录。
pub fn ensure_models(exe_dir: &Path) -> Result<PathBuf, String> {
    // 1) exe 旁边就有（完整包 / 开发期）→ 直接用
    let local = exe_dir.join("vision").join("models");
    if embedded_models_present(&local) {
        return Ok(local);
    }

    // 2) 缓存里已有 → 直接用
    let cache = pick_cache_dir(exe_dir)?;
    if embedded_models_present(&cache) {
        return Ok(cache);
    }

    // 3) 逐个补齐缺的文件（不整包重写：已有文件不动，只填缺的）
    for asset in EMBEDDED_MODELS {
        let out = cache.join(asset.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if out.is_file() && std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) == asset.raw_len {
            continue;
        }
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建模型目录失败：{e}"))?;
        }
        let raw = inflate_asset(asset)?;
        std::fs::write(&out, &raw).map_err(|e| format!("写出模型 {} 失败：{e}", asset.rel))?;
    }

    // 4) 校验：内嵌清单全部到位 + REQUIRED_MODELS 齐全
    let mut missing: Vec<String> = EMBEDDED_MODELS
        .iter()
        .filter(|a| !cache.join(a.rel.replace('/', std::path::MAIN_SEPARATOR_STR)).is_file())
        .map(|a| a.rel.to_string())
        .collect();
    for (label, rel) in bot_sys::missing_models(&cache) {
        missing.push(format!("{label}({rel})"));
    }
    if !missing.is_empty() {
        return Err(format!("解压后仍缺模型：{}", missing.join("、")));
    }

    Ok(cache)
}

/// 内嵌清单里的文件是否全部存在（按解压后字节数校验）。
pub fn embedded_models_present(dir: &Path) -> bool {
    EMBEDDED_MODELS.iter().all(|asset| {
        let p = dir.join(asset.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::metadata(&p)
            .map(|m| m.len() == asset.raw_len)
            .unwrap_or(false)
    })
}

/// 确保进程内 ONNX Runtime 动态库 (`onnxruntime.dll`) 已就位，返回其绝对路径。
///
/// 查找顺序：exe 同级 → `assets/`（开发期）→ 缓存目录（首次启动从内嵌 deflate 解压，后续 0ms 复用）。
pub fn ensure_ort_dll(exe_dir: &Path) -> Result<PathBuf, String> {
    let local = exe_dir.join("onnxruntime.dll");
    if local.is_file() {
        return Ok(local);
    }
    if let Some(up) = exe_dir.parent() {
        let dev = up.join("assets").join("onnxruntime.dll");
        if dev.is_file() {
            return Ok(dev);
        }
    }
    let cache = pick_cache_dir(exe_dir)?;
    let out = cache.join("onnxruntime.dll");
    if out.is_file()
        && std::fs::metadata(&out)
            .map(|m| m.len())
            .unwrap_or(0)
            == EMBEDDED_ORT_DLL.raw_len
    {
        return Ok(out);
    }
    let raw = inflate_asset(&EMBEDDED_ORT_DLL)?;
    std::fs::write(&out, &raw).map_err(|e| format!("写出 onnxruntime.dll 失败：{e}"))?;
    Ok(out)
}

/// 内嵌模型占用的字节数（解压后原始字节数，用于日志/诊断）。
pub fn embedded_size() -> u64 {
    EMBEDDED_MODELS.iter().map(|a| a.raw_len).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_is_not_empty() {
        assert!(!EMBEDDED_MODELS.is_empty(), "应该内嵌了模型");
    }

    #[test]
    fn all_embedded_files_are_non_trivial() {
        for asset in EMBEDDED_MODELS {
            let min_len = if asset.rel.ends_with("classes.txt") { 32 } else { 1024 };
            assert!(
                asset.raw_len > min_len,
                "{} 只有 {} 字节，太小了——可能资源路径错了",
                asset.rel,
                asset.raw_len
            );
            assert!(!asset.compressed.is_empty(), "{} 压缩字节为空", asset.rel);
        }
    }

    #[test]
    fn onnx_files_have_onnx_magic() {
        for asset in EMBEDDED_MODELS {
            if asset.rel.ends_with(".onnx") {
                assert!(asset.raw_len > 1_000_000, "{} 应该有 MB 级大小", asset.rel);
                let raw = inflate_asset(asset).expect("deflate 解压应成功");
                let head = &raw[..16.min(raw.len())];
                let has_non_ascii = head.iter().any(|b| *b > 127 || *b < 9);
                assert!(has_non_ascii, "{} 看起来不像二进制模型", asset.rel);
            }
        }
    }

    #[test]
    fn dict_is_utf8_text() {
        for asset in EMBEDDED_MODELS {
            if asset.rel.ends_with(".txt") {
                let raw = inflate_asset(asset).expect("deflate 解压应成功");
                assert!(
                    std::str::from_utf8(&raw).is_ok(),
                    "{} 应该是 UTF-8 文本",
                    asset.rel
                );
                let min_len = if asset.rel.ends_with("dict.txt") { 100 } else { 10 };
                assert!(raw.len() > min_len, "{} 文本文件不该这么小", asset.rel);
            }
        }
    }

    #[test]
    fn embedded_size_is_reasonable() {
        let sz = embedded_size();
        assert!(sz > 15 * 1024 * 1024, "内嵌资源应 >15MB，实际 {sz}");
        assert!(sz < 25 * 1024 * 1024, "内嵌资源应 <25MB，实际 {sz}");
    }

    #[test]
    fn cache_dir_has_version() {
        if let Some(d) = cache_dir() {
            let s = d.to_string_lossy();
            assert!(s.contains("PitchConsole"), "缓存目录应可识别：{s}");
            assert!(s.contains(CACHE_VERSION), "缓存目录应带版本：{s}");
        }
    }
}
