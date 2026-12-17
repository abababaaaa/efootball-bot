//! 模型包检查。对应 C# `Core/System/ModelPack.cs`（82 行）。
//!
//! ## 为什么需要这个
//!
//! OCR 依赖几个模型文件（det / rec / dict）。如果它们缺失，
//! 视觉服务会启动失败——但**失败信息是「加载失败」**，用户看不懂。
//!
//! 所以在启动视觉服务**之前**先检查文件齐全性，缺什么就明确说缺什么。
//!
//! ## 两个部署形态
//!
//! | 形态 | 模型位置 |
//! |---|---|
//! | 完整包 | `dist/vision/models/` |
//! | 瘦身包 | 首次运行下载到同一位置 |
//!
//! 检查逻辑两者通用：只看文件在不在。

use std::path::{Path, PathBuf};

/// 一个必需模型文件。
pub struct RequiredModel {
    /// 相对 `models/` 的子路径，例如 `v6-tiny/PP-OCRv6_det_small.onnx`。
    pub rel: &'static str,
    /// 人话描述（错误信息里用）。
    pub label: &'static str,
}

/// OCR 必需文件（任一缺失即视为模型不完整）。
pub const REQUIRED_MODELS: &[RequiredModel] = &[
    RequiredModel {
        rel: "v6-tiny/PP-OCRv6_det_small.onnx",
        label: "检测模型",
    },
    RequiredModel {
        rel: "v6-tiny/PP-OCRv6_rec_small.onnx",
        label: "识别模型",
    },
    RequiredModel {
        rel: "v5/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
        label: "方向分类模型",
    },
    RequiredModel {
        rel: "v6-tiny/ppocrv6_small_dict.txt",
        label: "字典",
    },
    RequiredModel {
        rel: "yolo/yolo26n.onnx",
        label: "YOLO 目标检测模型",
    },
    RequiredModel {
        rel: "yolo/classes.txt",
        label: "YOLO 类别表",
    },
];

/// 在候选模型目录里找齐所有必需文件。
///
/// `candidates` 按优先级排列（exe 同目录的 `vision/models` → 仓库的 `models` …）。
/// 返回第一个齐全的目录。
pub fn find_complete_models_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|d| models_present(d))
        .cloned()
}

/// 目录里的模型是否齐全。
pub fn models_present(models_dir: &Path) -> bool {
    missing_models(models_dir).is_empty()
}

/// 列出缺失的文件（描述 + 相对路径）。空表示齐全。
pub fn missing_models(models_dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for m in REQUIRED_MODELS {
        let p = models_dir.join(m.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !p.is_file() {
            out.push((m.label.to_string(), m.rel.to_string()));
        }
    }
    out
}

/// 缺失清单转成人话（日志/UI 用）。
pub fn describe_missing(missing: &[(String, String)]) -> String {
    if missing.is_empty() {
        return "模型齐全".into();
    }
    let names: Vec<&str> = missing.iter().map(|(l, _)| l.as_str()).collect();
    format!("缺少 {} 个模型文件：{}", missing.len(), names.join("、"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("modelpack-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// 造出全部必需文件。
    fn populate(dir: &Path) {
        for m in REQUIRED_MODELS {
            let p = dir.join(m.rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"fake model").unwrap();
        }
    }

    #[test]
    fn empty_dir_reports_all_missing() {
        let d = tmpdir("empty");
        let m = missing_models(&d);
        assert_eq!(m.len(), REQUIRED_MODELS.len(), "空目录应全部缺失");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn complete_dir_is_present() {
        let d = tmpdir("full");
        populate(&d);
        assert!(models_present(&d));
        assert!(missing_models(&d).is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn one_missing_detected() {
        let d = tmpdir("one");
        populate(&d);
        // 删掉检测模型
        fs::remove_file(d.join("v6-tiny").join("PP-OCRv6_det_small.onnx")).unwrap();

        let m = missing_models(&d);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].0, "检测模型");
        assert!(!models_present(&d));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn find_picks_first_complete() {
        let empty = tmpdir("c1");
        let full = tmpdir("c2");
        populate(&full);

        let found = find_complete_models_dir(&[empty.clone(), full.clone()]);
        assert_eq!(found, Some(full.clone()), "应跳过不完整的目录");

        let _ = fs::remove_dir_all(&empty);
        let _ = fs::remove_dir_all(&full);
    }

    #[test]
    fn find_returns_none_when_all_incomplete() {
        let a = tmpdir("n1");
        let found = find_complete_models_dir(&[a.clone()]);
        assert!(found.is_none());
        let _ = fs::remove_dir_all(&a);
    }

    #[test]
    fn describe_lists_names() {
        let missing = vec![
            ("检测模型".to_string(), "v6/x".to_string()),
            ("字典".to_string(), "v6/y".to_string()),
        ];
        let s = describe_missing(&missing);
        assert!(s.contains("2 个"));
        assert!(s.contains("检测模型"));
        assert!(s.contains("字典"));
    }

    #[test]
    fn describe_ok_when_empty() {
        assert_eq!(describe_missing(&[]), "模型齐全");
    }
}
