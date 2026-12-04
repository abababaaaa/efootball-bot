//! 把 `app.manifest` 塞进 exe 资源（RT_MANIFEST, id=1）。
//!
//! ## 为什么需要它
//!
//! 本程序必须 `requireAdministrator`：
//! - WGC `CreateForWindow` 抓不到**完整性级别更高**的窗口（游戏以管理员跑时直接
//!   `0x80070005`），抓不到帧 → OCR 全空 → 模块永远 Wait → 「在跑但一动不动」；
//! - 游戏目录里的 `xinput1_3.dll` 属主是 Administrators，普通权限写不动（os error 5）。
//!
//! `gpui-ce` 的默认特性 `windows-manifest` 会自己 embed 一个 `asInvoker` 的清单
//! （它的 `resources/windows/gpui.rc`），所以不能只写个 .manifest 文件就完事 ——
//! 必须自己编译 .rc 并链接，产物里才有我们这一份。
//!
//! ## 为什么还要 `main.rs` 里的运行时自提权
//!
//! 链接器对多份 RT_MANIFEST 的处理是 `.rsrc merge failure: multiple non-default
//! manifests`，**保留哪一份不由我们决定**。实测产物里可能仍是 gpui 的 asInvoker。
//! 所以这里只是「尽力而为」，真正的保证在 `ensure_elevated()`：启动时检测自己
//! 是否已提权，不是就用 `runas` 再起一次自己。两道保险互不影响 —— 清单生效时
//! 那个函数直接放行。

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo::rustc-check-cfg=cfg(gles)");

    // 只在 Windows 目标上编译资源；其它平台（包括 `cargo test` 在 WSL 里跑）
    // 直接跳过，不然 windres/rc.exe 找不到会直接把构建打掉。
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    // `manifest_optional` 而不是 `manifest_required`：rustc 版本 / windres 缺失
    // 时不该让整个构建失败 —— 运行时那道 `ensure_elevated()` 才是保证。
    let r = embed_resource::compile("app.rc", embed_resource::NONE);
    match r.manifest_optional() {
        Ok(()) => {}
        Err(e) => println!("cargo:warning=嵌入 app.manifest 失败（{e}），改由运行时自提权兜底"),
    }
}
