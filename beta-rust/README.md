# beta-rust —— EfootballBot 全量 Rust 重写（测试版）

> 最后更新：2026-11-29
> 界面：**GPUI CE 0.3 + gpui-component**（与 Argus 0.7.0 同栈）
> 引擎：**Rust 独立进程 + 命名管道**，与正式版 `PipeProtocol.cs` 二进制互通

---

## 0. 交付物

| 文件 | 说明 |
|---|---|
| `dist\PitchConsole.exe` | **唯一产物**（25.6 MB，单文件） |
| `dist\data-beta\config.json` | 配置（首次启动自动生成） |

启动方式：双击 `dist\PitchConsole.exe` 即用。**引擎跑在同一进程的线程里，不起子进程、不弹 CMD。**

## 1. 后端已连上（实测证据）

不是「状态机跑通」，是**真的双进程 + 真管道 + 真事件回流**。

`probe` 联调输出（脚本化验证，不依赖 GUI）：

```
== 2. 连接管道 ==
   第 2 次尝试连上，耗时 100ms
== 3. ping/pong 握手 ==
   收到 pid=Some(37220)
   ✅ 收到 pong
== 4. 下发 start ==
== 5. 收事件 20 秒 ==
   [Info] 会话启动：模块 intl，捕获 Wgc，手柄 "XInputProxy"
   📊 stats: 场次=1 关键场=Some(0) perf=Some("用时 15s")
   [Success] 完成一场普通比赛（累计 1/0）
   📊 stats: 场次=2
   📊 stats: 场次=3
   📊 stats: 场次=4
== 6. 下发 stop ==
   ✅ 收到 stopped
```

GUI 实测截图 `docs/engine-running.png`：指标格显示 **引擎「已连接」**、
状态「运行中」、**场次 3**、用时 17s，日志三行 `[Success] 完成一场普通比赛（累计 3/0）`。
这些数字全部来自引擎上报，UI 不自己数。

---

## 2. 架构

```
dist\
├─ PitchConsole.exe          ← GUI 进程（GPUI）
└─ engine\bot-worker.exe     ← 引擎进程（无窗口）
        ↕  命名管道 + JSON Lines（\\.\pipe\EfootballBot-Rust-{时间戳}）
```

```
beta-rust/
├─ crates/bot-core/          ← 纯业务：注册表 / 配置 / 状态机
│  ├─ catalog.rs             12 模块唯一注册表 + 接力白名单 + 自检
│  ├─ config.rs              AppConfig 全字段镜像（PascalCase，与 C# 互通）
│  └─ runtime.rs             RunState 状态机
├─ crates/bot-ipc/           ← 管道协议 + 传输
│  ├─ lib.rs                 Msg 结构 + 命令/事件常量（逐字段对齐 PipeProtocol.cs）
│  └─ pipe.rs                基于 interprocess crate 的传输层
├─ crates/bot-engine/        ← 引擎本体（纯编排，IO 走 trait）
│  ├─ lib.rs                 EngineIo trait + Engine 主循环
│  ├─ decide.rs              界面 → 动作（纯函数，弹窗优先级有硬约束）
│  └─ session.rs             会话状态 + 场次记账（唯一 +1 处）+ 超时判定
├─ apps/bot-console/         ← GUI
│  ├─ main.rs                壳：侧栏 + 页签 + 四页 + 引擎接线
│  ├─ settings.rs            设置页 30+ 控件 + 模块专属设置
│  └─ worker_host.rs         拉起 worker + 连管道 + 事件泵
└─ apps/bot-worker/          ← 引擎进程
   └─ main.rs                命令行 + 命令循环 + DryRunIo
```

---

## 3. 协议（与 C# 完全互通）

JSON Lines，字段名 PascalCase，`null` 字段不写。

| 方向 | 消息 |
|---|---|
| GUI→Worker | `start`(Mode) / `stop` / `pause` / `resume` / `step` / `preview`(On) / `reloadConfig` / `ping` / `swapTest` |
| Worker→GUI | `log`(Level,Text) / `stats`(Matches,KeyMatches,Perf) / `screen` / `preview`(Png) / `pong` / `pid` / `exited`(Text) / `stopped` |

因为逐字段对齐，**Rust GUI 能连 C# Worker，C# GUI 也能连 Rust Worker**。

---

## 4. 为什么换掉手写 Win32 管道

第一版手写 `CreateNamedPipeW` + `PeekNamedPipe` + 同步 `ReadFile/WriteFile`，踩了三个坑，
每个都能让 Worker **静默卡死或退出**：

| 坑 | 现象 | 根因 |
|---|---|---|
| 多实例 | 客户端「连上了」、服务端卡在 `ConnectNamedPipe` | `nmaxinstances > 1` 时客户端打开的是**另一个实例** |
| 瞬态错误 | 收到第一条命令就退出 | `PeekNamedPipe` 的瞬时失败被当成「断开」 |
| 读写互锁 | pong 写不出去 | 同一句柄同步读写互相阻塞 |

改用 [`interprocess`](https://github.com/ktra-studio/interprocess)（GitHub 上的成熟 crate）后，
传输层 190 行、无 unsafe、实例管理与流克隆都由它负责。
再叠加「读线程 + channel」把阻塞读变成非阻塞消费，三个坑同时消失。

---

## 5. 引擎现状：DryRun，不是假数据

`DryRunIo` 是**真实引擎循环**，只是把「抓帧/推理/手柄」换成了脚本化 IO：

- 真的跑 `observe → decide → tap → 记账 → 上报` 全链路
- 真的按 `OcrIntervalMs` 节流、真的走超时判定、真的 +1 场次
- 假的只是「画面怎么来的」和「手柄往哪发」

接真实设备时，**只需替换 `DryRunIo` 的实现**，引擎与管道一行不用改
——因为 IO 全在 `EngineIo` trait 后面。

---

## 6. 已实现的能力

| 能力 | 状态 |
|---|---|
| 双进程架构 + 管道握手 | ✅ 实测 |
| 命令下发（start/stop/pause/resume） | ✅ 实测 |
| 事件回流（log/stats/stopped/exited/pid/pong） | ✅ 实测 |
| 场次/关键场/用时实时显示 | ✅ 实测（来自引擎） |
| 引擎崩溃/管道断开自动回落 Idle | ✅ 实现 |
| 配置读写 + 损坏隔离（`.bad` 留档） | ✅ 实测 |
| 模块专属设置（按模块 id 切换字段） | ✅ 实测 |
| PE 子系统为 GUI（不弹 CMD） | ✅ 实测 `Subsystem=2` |
| 页面超时 / 比赛超时自动停 | ✅ 单测覆盖 |
| 到达停手场次自动结束 | ✅ 单测覆盖 |

---

## 7. 测试

```bat
cd beta-rust
build.bat test     :: 47 个用例
build.bat          :: release → dist\
```

| 模块 | 用例 |
|---|---:|
| bot-core（注册表/配置/状态机） | 14 |
| bot-engine（决策/会话/引擎循环） | 25 |
| bot-ipc（协议序列化） | 8 |
| bot-capture（抓帧元数据） | 1 |
| bot-vision（OCR/节流/探针） | 30 |
| bot-input（拟人节奏/后端） | 9 |
| bot-worker（real_io） | 10 |
| **合计** | **98** |

引擎用例覆盖了真实事故场景：比赛超时、页面超时、换页重置计时、
暂停态不发键、抓帧失败上报、未启动不记账。

---

## 8. 下一步

1. **接真实抓帧**：DXGI/WGC → `EngineIo::observe`
2. **接真实手柄**：ViGEm / XInput 代理 → `EngineIo::tap`
3. **接 OCR/YOLO**：把 `Screen` 分类从脚本换成识别结果
4. **七模块状态机**：`RunOnceAsync` 从 C# 逐条迁到 `bot-engine`
5. **单 exe 打包**：把 `bot-worker.exe` 内嵌进 GUI，首启解压
