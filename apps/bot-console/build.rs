//! 把 `app.manifest` 以 **数值类型 24（RT_MANIFEST）** 塞进 exe。
//!
//! ## 为什么这里必须写数值 24 而不是 `RT_MANIFEST` 这个名字（2026-12-05 事故）
//!
//! 本机 `windres`（GNU binutils 2.44，来自 rust 的 self-contained sysroot）
//! **没有真正的 gcc 预处理**（`cc1` 不在，windres 只好把预处理交给伪 gcc，
//! 结果 `#define` 不生效、注释也不剥）。于是 `.rc` 里的标识符 `RT_MANIFEST`
//! 不会被替换成 24，windres 把它当成**字符串资源类型**写进 .rsrc：
//!
//!     资源类型 = STR "RT_MANIFEST"（而不是整数 24）
//!
//! Windows 加载器只认**整数类型 24 + 名字 1** 的清单，字符串类型的那份被完全
//! 忽略。表现为：清单一份都没生效 → `comctl32.dll` 还是 System32 里的 v5
//! （v5 只有 119 个导出，没有 `TaskDialogIndirect`）→ 进程启动即
//! `exit 0xC0000139 STATUS_ENTRYPOINT_NOT_FOUND`，弹「无法定位程序输入点
//! TaskDialogIndirect」。
//!
//! gpui-ce 自己嵌的那份清单也是同一个毛病（它的 `gpui.rc` 同样写
//! `1 RT_MANIFEST ...`），所以它既不生效、也不会和我们这份「撞车」——
//! 类型不同（字符串 vs 整数 24），链接器的 `duplicate leaf` 检查不会报。
//!
//! ## 为什么仍然嵌 requireAdministrator
//!
//! 见 `app.manifest` 里的三条硬约束（WGC 抓管理员游戏窗口、写游戏目录的
//! `xinput1_3.dll`）。清单这次真能生效了，双击就带 UAC 提权起来。
//! 运行期 `bot_sys::shell::ensure_elevated_or_relaunch`（main 第一段）保留作兜底：
//! 清单被剥离或以 `PITCH_NO_ELEVATE=1` 跑时它接管。

fn compress_embedded_assets() {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let assets_root = manifest_dir.join("../../assets");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let out_emb = out_dir.join("embedded");
    std::fs::create_dir_all(&out_emb).expect("create OUT_DIR/embedded");

    let models: &[(&str, &str)] = &[
        ("v6-tiny/PP-OCRv6_det_small.onnx", "models/v6-tiny/PP-OCRv6_det_small.onnx"),
        ("v6-tiny/PP-OCRv6_rec_small.onnx", "models/v6-tiny/PP-OCRv6_rec_small.onnx"),
        ("v6-tiny/ppocrv6_small_dict.txt", "models/v6-tiny/ppocrv6_small_dict.txt"),
        ("v6/PP-OCRv6_det_small.onnx", "models/v6/PP-OCRv6_det_small.onnx"),
        ("v6/PP-OCRv6_rec_small.onnx", "models/v6/PP-OCRv6_rec_small.onnx"),
        ("v6/ppocrv6_small_dict.txt", "models/v6/ppocrv6_small_dict.txt"),
        (
            "v5/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
            "models/v5/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
        ),
        ("yolo/yolo26n.onnx", "models/yolo/yolo26n.onnx"),
        ("yolo/classes.txt", "models/yolo/classes.txt"),
    ];

    let pack = |src_rel: &str, out_name: &str| -> (u64, String) {
        let src_path = assets_root.join(src_rel);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let dst_path = out_emb.join(format!("{out_name}.deflate"));
        let stamp_path = out_emb.join(format!("{out_name}.stamp"));

        let meta = std::fs::metadata(&src_path)
            .unwrap_or_else(|e| panic!("missing embedded asset {}: {e}", src_path.display()));
        let raw_len = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let want_stamp = format!("{raw_len}:{mtime}");

        let up_to_date = dst_path.is_file()
            && std::fs::read_to_string(&stamp_path)
                .map(|s| s.trim() == want_stamp)
                .unwrap_or(false);

        if !up_to_date {
            let raw = std::fs::read(&src_path)
                .unwrap_or_else(|e| panic!("read {}: {e}", src_path.display()));
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).expect("deflate write");
            let compressed = enc.finish().expect("deflate finish");
            std::fs::write(&dst_path, &compressed).expect("write compressed asset");
            std::fs::write(&stamp_path, &want_stamp).expect("write asset stamp");
        }
        (raw_len, format!("{out_name}.deflate"))
    };

    let mut code = String::new();
    code.push_str("pub struct EmbeddedAsset {\n");
    code.push_str("    pub rel: &'static str,\n");
    code.push_str("    pub raw_len: u64,\n");
    code.push_str("    pub compressed: &'static [u8],\n");
    code.push_str("}\n\n");

    code.push_str("pub const EMBEDDED_MODELS: &[EmbeddedAsset] = &[\n");
    for (idx, (rel, src_rel)) in models.iter().enumerate() {
        let (raw_len, file) = pack(src_rel, &format!("model_{idx}"));
        code.push_str(&format!(
            "    EmbeddedAsset {{ rel: {rel:?}, raw_len: {raw_len}u64, compressed: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded/{file}\")) }},\n"
        ));
    }
    code.push_str("];\n\n");

    let (vision_len, vision_file) = pack("vision-svc.exe", "vision_svc");
    code.push_str(&format!(
        "pub const EMBEDDED_VISION_EXE: EmbeddedAsset = EmbeddedAsset {{ rel: \"vision-svc.exe\", raw_len: {vision_len}u64, compressed: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded/{vision_file}\")) }};\n\n"
    ));

    let (ort_len, ort_file) = pack("onnxruntime.dll", "onnxruntime_dll");
    code.push_str(&format!(
        "pub const EMBEDDED_ORT_DLL: EmbeddedAsset = EmbeddedAsset {{ rel: \"onnxruntime.dll\", raw_len: {ort_len}u64, compressed: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded/{ort_file}\")) }};\n"
    ));

    let manifest_path = out_dir.join("embedded_manifest.rs");
    if !Path::new(&manifest_path).is_file()
        || std::fs::read_to_string(&manifest_path).ok().as_deref() != Some(code.as_str())
    {
        std::fs::write(&manifest_path, code).expect("write embedded_manifest.rs");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app_msvc.rc");

    compress_embedded_assets();

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    // MSVC 下 gpui-ce 已通过 rc.exe 嵌入了标准整型清单 (type:MANIFEST, name:1)，
    // 再嵌 app.manifest 会触发 CVTRES CVT1100 重复资源错误；因此 MSVC 仅嵌入图标，
    // 提权由 main.rs 开头的 ensure_elevated_or_relaunch 自动接管。
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let rc_file = if target_env == "msvc" {
        "app_msvc.rc"
    } else {
        "app.rc"
    };

    // `manifest_optional`：windres/rc 缺失时不该打掉整个构建，运行期自提权兜底。
    match embed_resource::compile(rc_file, embed_resource::NONE).manifest_optional() {
        Ok(()) => {}
        Err(e) => println!("cargo:warning=嵌入 {rc_file} 失败（{e}），改由运行时自提权兜底"),
    }
}
