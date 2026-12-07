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

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app_msvc.rc");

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
