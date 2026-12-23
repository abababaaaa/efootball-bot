# AGENTS.md —— Ebot-r (Rust 正式版) 工程约定

## 项目现状
- 本仓库正式版已全面切换为 **Rust (`Ebot-r`)** 工作区（`Cargo.toml` 位于仓库根目录）。
- 旧 C# 正式版源码及历史工具已校验并归档至 `_archive/legacy-csharp-backup-20261207.7z`。

## 目录结构
- `apps/bot-console/`：GPUI 主界面与引擎宿主
- `crates/bot-core/`：模块目录、配置读写（`data-beta/config.json`）、运行状态机
- `crates/bot-engine/`：主循环、画面分类、通用决策、会话场次记账
- `crates/bot-modules/`：国服（我的联赛、周活动、晋级之路、天梯等）与国际服业务场景
- `crates/bot-vision/`：OCR 解析、弹窗识别、像素探针
- `crates/bot-capture/`：WGC / BitBlt 窗口抓取
- `crates/bot-input/`：虚拟手柄与键鼠输入
- `crates/bot-sys/`：游戏路径发现、窗口停靠、自更新与 `.ebdp` 差量补丁
- `tools/make-delta.ps1`：差量补丁包生成脚本

## 构建与部署约定
- **每次修改代码后必须执行 Release 构建，并将产物部署至 `dist\Ebot-r.exe`。**
- **强制使用 Windows x64 MSVC + LLVM LLD（rust-lld.exe）+ Rust 增量编译**，适用于本地开发、测试和正式发布。禁止切回 GNU、link.exe 或关闭增量编译。配置见 rust-toolchain.toml、.cargo/config.toml 和 Cargo.toml。
- 在仓库根目录执行 ` .\build.bat ` 构建并部署，离线时先设置 `$env:CARGO_NET_OFFLINE="true"`。保留 target-msvc 缓存。
- 测试执行 ` .\build.bat test `。

## 工作目录约定
- 默认直接在主仓库 `B:\Efootball挂机软件` 修改、构建和部署，产物统一放在主仓库的 `dist\Ebot-r.exe`。
- 默认不创建独立工作树或副仓库。如确需拆分，仅在主仓库目录下划分子目录。
