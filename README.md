# Ebot-r —— eFootball 全量 Rust 正式版

> 界面：**GPUI CE 0.3 + gpui-component**（原生 GPU 渲染）
> 引擎：**纯 Rust 进程内多线程引擎**（零子进程、单文件部署）
> 原 C# 历史版本代码已归档至 `_archive/legacy-csharp-backup-20261207.7z`。

## 交付物

| 文件 | 说明 |
|---|---|
| `dist\Ebot-r.exe` | **主程序**（单文件 Release 构建） |
| `dist\data-beta\config.json` | 配置文件（首次启动自动生成） |
| `tools\make-delta.ps1` | 差量化更新补丁（`.ebdp`）与清单生成脚本 |

启动方式：双击 `dist\Ebot-r.exe`（建议管理员运行以确保 WGC 抓帧与虚拟手柄正常）。

## 目录结构

```
.
├─ apps/bot-console/        # GPUI 主界面与宿主机桥接（Ebot-r）
├─ crates/
│  ├─ bot-core/             # 12 模块注册表 / 配置 / 状态机
│  ├─ bot-ipc/              # 协议类型定义
│  ├─ bot-engine/           # 核心引擎循环 / 分类 / 决策 / 会话记账
│  ├─ bot-capture/          # WGC / BitBlt / DXGI 窗口捕获
│  ├─ bot-vision/           # OCR 匹配 / 弹窗识别 / 像素特征探针
│  ├─ bot-input/            # ViGEm / XInput / 键鼠投放
│  ├─ bot-modules/          # 国服 / 国际服 12 个业务场景状态机
│  ├─ bot-padctl/           # 手柄接管与恢复
│  └─ bot-sys/              # 进程 / 窗口停靠 / 游戏目录定位 / 差量更新
├─ assets/                  # 图标、字体、内嵌视觉组件
├─ tools/                   # 发布与差量补丁脚本
├─ vendor/                  # 本地 vendored gpui-component
└─ _archive/                # 旧 C# 版本 7z 完整源码备份
```

## 构建与测试

```bat
build.bat           :: Release 构建并部署至 dist\Ebot-r.exe
build.bat test      :: 运行工作区单元测试
```
