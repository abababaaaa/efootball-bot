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

## 差量更新

使用 `tools\make-delta.ps1`，传入上次发布的原始程序、这次的 Release 程序和各自版本号。脚本根据**来源版本**选格式，合成新版并核对整包 SHA256 后才输出补丁。线上清单由发布工作流签名。

- 来源版本低于 8.7.3 时生成 EBDP1，旧客户端能直接应用。8.7.3 是首个支持两种格式的版本。
- 从 8.7.3 起使用 EBDP2，对齐新旧程序中的相似片段，按字节计算差值并用 zlib 压缩。常规补丁目标为 5,000,000 字节以内。超标时脚本会告警，补丁不小于整包时只发布整包。
- 手动对比算法时，`Ebot-r.exe --make-delta old.exe new.exe test.ebdp` 默认生成 EBDP2，追加 `--legacy` 可测旧格式。用 `Ebot-r.exe --apply-delta old.exe test.ebdp replay.exe` 回放。跨编译环境或更换内嵌模型可能明显增大差量。
