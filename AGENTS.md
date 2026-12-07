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
- 本机离线构建示例（Windows PowerShell 5.1）：
  ```powershell
  $env:CARGO_HOME = "C:\Users\lzx02\AppData\Local\Temp\ef-cargo-official"
  $sysroot = (rustc --print sysroot).Trim()
  $env:PATH = "$sysroot\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$env:PATH"
  $env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\EfootballBeta\target"
  cargo build --offline -p bot-console --profile release
  Copy-Item -Force "$env:CARGO_TARGET_DIR\release\bot-console.exe" "dist\Ebot-r.exe"
  ```
- 单元测试：
  ```powershell
  cargo test --offline -p bot-sys -p bot-vision -p bot-engine -p bot-modules
  ```
