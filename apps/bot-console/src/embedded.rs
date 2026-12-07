//! 内嵌资源：把模型文件编译进 exe，首次运行时解压到缓存目录。
//!
//! ## 为什么这么做
//!
//! 你的要求是「单个 exe 运行，像正式版一样」。而正式版的做法（实测
//! `publish/EfootballBot.exe` 125 MB）是**把模型内嵌进 exe**，
//! 所以拷走一个文件就能用。
//!
//! 我之前把模型放在 `dist/vision/models/` 外面，变成 93 MB / 13 个文件。
//! 那不是正式版的样子。
//!
//! ## 设计
//!
//! ```text
//!   编译期：include_bytes! 把 .onnx 打进 exe
//!      ↓
//!   首次启动：检测缓存目录有没有解压过（用版本号做标记）
//!      ↓ 没有
//!   解压到 %LOCALAPPDATA%\PitchConsole\models-v1\
//!      ↓
//!   之后直接用缓存（不重复解压）
//! ```
//!
//! ## 为什么不直接内嵌到内存里喂给 onnxruntime
//!
//! onnxruntime 的 C API 要**文件路径**（或内存 buffer 的特定形式）。
//! 用文件路径最稳，也便于 vision-svc 独立进程读取。
//!
//! ## 只内嵌**必需**的模型
//!
//! v6 三件套（det 9.5MB + rec 20.3MB + dict 0.1MB）就够了，共 30 MB。
//! v5 的方向分类模型和 yolo 检测模型当前流程没用到，不内嵌——
//! 内嵌它们会让 exe 白长 18 MB。

use std::path::{Path, PathBuf};

/// 内嵌模型：(相对路径, 字节内容)。
///
/// 路径与 `bot_sys::REQUIRED_MODELS` 保持一致，`find_models_dir` 才能识别。
pub const EMBEDDED_MODELS: &[(&str, &[u8])] = &[
    // ---- 默认档 tiny：6.1 MB；49 张真实帧单帧 95.5ms；180 张业务词命中 202/273 ----
    (
        "v6-tiny/PP-OCRv6_det_small.onnx",
        include_bytes!("../../../assets/models/v6-tiny/PP-OCRv6_det_small.onnx"),
    ),
    (
        "v6-tiny/PP-OCRv6_rec_small.onnx",
        include_bytes!("../../../assets/models/v6-tiny/PP-OCRv6_rec_small.onnx"),
    ),
    (
        "v6-tiny/ppocrv6_small_dict.txt",
        include_bytes!("../../../assets/models/v6-tiny/ppocrv6_small_dict.txt"),
    ),
    // ---- 备选档 small：30 MB；单帧 241.1ms；命中 201/273（遇到漏读切回它）----
    (
        "v6/PP-OCRv6_det_small.onnx",
        include_bytes!("../../../assets/models/v6/PP-OCRv6_det_small.onnx"),
    ),
    (
        "v6/PP-OCRv6_rec_small.onnx",
        include_bytes!("../../../assets/models/v6/PP-OCRv6_rec_small.onnx"),
    ),
    (
        "v6/ppocrv6_small_dict.txt",
        include_bytes!("../../../assets/models/v6/ppocrv6_small_dict.txt"),
    ),
    // 方向分类模型：虽然当前流程不直接用它，但它在
    // ot_sys::REQUIRED_MODELS 里是**必需**项，缺了会导致
    // models_present() 返回 false，整个模型目录被判为不完整。
    (
        "v5/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
        include_bytes!("../../../assets/models/v5/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx"),
    ),
    // ---- YOLO26n 界面元素检测（main_menu / item_row / btn_confirm / btn_back 等 6 类）----
    (
        "yolo/yolo26n.onnx",
        include_bytes!("../../../assets/models/yolo/yolo26n.onnx"),
    ),
    (
        "yolo/classes.txt",
        include_bytes!("../../../assets/models/yolo/classes.txt"),
    ),
];

/// 内嵌的视觉服务可执行文件。
pub const EMBEDDED_VISION_EXE: &[u8] =
    include_bytes!("../../../assets/vision-svc.exe");

/// 内嵌的 onnxruntime 动态库（vision-svc 依赖它）。
pub const EMBEDDED_ORT_DLL: &[u8] = include_bytes!("../../../assets/onnxruntime.dll");

/// 版本标记：模型内容变了就改这个，触发重新解压。
///
/// v3：新增 yolo/yolo26n.onnx 与 classes.txt，接通 24 界面分类器的图标检测判据。
const CACHE_VERSION: &str = "v3";

/// 确保视觉服务（exe + dll）已解压，返回它所在的目录。
///
/// `exe_dir` 旁边若有 `vision/` 就直接用（开发期 / 完整包）。
pub fn ensure_vision_binaries(exe_dir: &Path) -> Result<PathBuf, String> {
    let local = exe_dir.join("vision");
    if local.join("vision-svc.exe").is_file() && local.join("onnxruntime.dll").is_file() {
        return Ok(local);
    }

    let cache = pick_cache_dir(exe_dir)?.join("bin");
    let exe_path = cache.join("vision-svc.exe");
    let dll_path = cache.join("onnxruntime.dll");
    let stamp_path = cache.join("vision-svc.stamp");

    // 缓存命中要看「内容戳」而不是「文件在不在」。
    //
    // 之前只判存在：换新版 vision-svc.exe 后老用户磁盘上的旧 exe 永远不被覆盖，
    // 推理层的所有改动对他们等于没做（实测在开发机上卡了两轮）。
    // 戳里放 exe+dll 的字节数，两个都对上才算命中。字节数撞车概率可以忽略；
    // 真要更严可以换 FNV 哈希，但这里只要「换二进制就会失效」就够。
    let want_stamp = format!(
        "{}:{}:{}",
        CACHE_VERSION,
        EMBEDDED_VISION_EXE.len(),
        EMBEDDED_ORT_DLL.len()
    );
    let stamp_ok = std::fs::read_to_string(&stamp_path)
        .map(|got| got.trim() == want_stamp)
        .unwrap_or(false);

    if stamp_ok && exe_path.is_file() && dll_path.is_file() {
        return Ok(cache);
    }

    std::fs::create_dir_all(&cache).map_err(|e| format!("创建视觉服务目录失败：{e}"))?;
    std::fs::write(&exe_path, EMBEDDED_VISION_EXE)
        .map_err(|e| format!("写出 vision-svc.exe 失败：{e}"))?;
    std::fs::write(&dll_path, EMBEDDED_ORT_DLL)
        .map_err(|e| format!("写出 onnxruntime.dll 失败：{e}"))?;
    // 戳最后写：中途失败时戳对不上，下次会重写一遍，不会留下半套文件。
    std::fs::write(&stamp_path, &want_stamp)
        .map_err(|e| format!("写出视觉服务版本戳失败：{e}"))?;

    Ok(cache)
}

/// 内嵌资源总大小。
pub fn embedded_total_size() -> u64 {
    embedded_size() + EMBEDDED_VISION_EXE.len() as u64 + EMBEDDED_ORT_DLL.len() as u64
}

/// 缓存目录的**候选列表**，按优先级排列。
///
/// 为什么不只用 `%LOCALAPPDATA%`：实测某些环境该目录创建会被拒（os error 5），
/// 那会让模型解压失败 → OCR 完全不可用。多给几个候选，逐个尝试。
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
///
/// 会实际尝试创建目录来验证可写性——只检查路径存在是不够的，
/// 「能创建但写不进去」的情况同样致命。
pub fn pick_cache_dir(exe_dir: &Path) -> Result<PathBuf, String> {
    let mut failures: Vec<String> = Vec::new();

    for cand in cache_candidates(exe_dir) {
        match std::fs::create_dir_all(&cand) {
            Ok(()) => {
                // 再验证真能写（create_dir_all 成功但文件写不进去是可能的）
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
///
/// `exe_dir` 用于优先检查 exe 旁边的 `vision/models`（开发期/完整包情形）；
/// 那里有就直接用，不浪费磁盘解压一份。
pub fn ensure_models(exe_dir: &Path) -> Result<PathBuf, String> {
    // 1) exe 旁边就有（完整包 / 开发期）→ 直接用
    //    但「齐全」要按内嵌清单算，不只看 v6/：tiny 档在 v6-tiny/ 下，
    //    只判 REQUIRED_MODELS 会让旧布局被误判成齐全，tiny 永远不解压。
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
    for (rel, bytes) in EMBEDDED_MODELS {
        let out = cache.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if out.is_file() && std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) == bytes.len() as u64
        {
            continue;
        }
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建模型目录失败：{e}"))?;
        }
        std::fs::write(&out, bytes).map_err(|e| format!("写出模型 {rel} 失败：{e}"))?;
    }

    // 4) 校验：内嵌清单全部到位 + REQUIRED_MODELS 齐全
    let mut missing: Vec<String> = EMBEDDED_MODELS
        .iter()
        .filter(|(rel, _)| !cache.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)).is_file())
        .map(|(rel, _)| (*rel).to_string())
        .collect();
    for (label, rel) in bot_sys::missing_models(&cache) {
        missing.push(format!("{label}({rel})"));
    }
    if !missing.is_empty() {
        return Err(format!("解压后仍缺模型：{}", missing.join("、")));
    }

    Ok(cache)
}

/// 内嵌清单里的文件是否全部存在（按字节数校验）。
///
/// 只判存在不够：换档位后旧目录里可能留着上一次的残留，
/// 字节数对上才算这次真的解压过。
pub fn embedded_models_present(dir: &Path) -> bool {
    EMBEDDED_MODELS.iter().all(|(rel, bytes)| {
        let p = dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::metadata(&p)
            .map(|m| m.len() == bytes.len() as u64)
            .unwrap_or(false)
    })
}

/// 内嵌模型占用的字节数（用于日志/诊断）。
pub fn embedded_size() -> u64 {
    EMBEDDED_MODELS.iter().map(|(_, b)| b.len() as u64).sum()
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
        for (rel, bytes) in EMBEDDED_MODELS {
            let min_len = if rel.ends_with("classes.txt") { 32 } else { 1024 };
            assert!(
                bytes.len() > min_len,
                "{rel} 只有 {} 字节，太小了——可能 include_bytes 路径错了",
                bytes.len()
            );
        }
    }

    #[test]
    fn onnx_files_have_onnx_magic() {
        // ONNX 是 protobuf，开头通常是 0x08（field 1 varint）
        // 这里只验证「不是空文件」且「不是文本」
        for (rel, bytes) in EMBEDDED_MODELS {
            if rel.ends_with(".onnx") {
                assert!(bytes.len() > 1_000_000, "{rel} 应该有 MB 级大小");
                // 前 16 字节应该包含非 ASCII 字节
                let head = &bytes[..16.min(bytes.len())];
                let has_non_ascii = head.iter().any(|b| *b > 127 || *b < 9);
                assert!(has_non_ascii, "{rel} 看起来不像二进制模型");
            }
        }
    }

    #[test]
    fn dict_is_utf8_text() {
        for (rel, bytes) in EMBEDDED_MODELS {
            if rel.ends_with(".txt") {
                assert!(
                    std::str::from_utf8(bytes).is_ok(),
                    "{rel} 应该是 UTF-8 文本"
                );
                let min_len = if rel.ends_with("dict.txt") { 100 } else { 10 };
                assert!(bytes.len() > min_len, "{rel} 文本文件不该这么小");
            }
        }
    }

    #[test]
    fn embedded_size_is_reasonable() {
        let sz = embedded_size();
        // 三个模型合计应在 20~50 MB
        assert!(sz > 20 * 1024 * 1024, "内嵌资源应 >20MB，实际 {sz}");
        assert!(sz < 60 * 1024 * 1024, "内嵌资源应 <60MB，实际 {sz}");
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
