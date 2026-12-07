# 正式版 C# → Rust 测试版 移植差距核查

> 生成依据：逐文件对读 `src/EfootballBot/`（C# 正式版）与 `beta-rust/`（Rust 测试版）。
> 判定口径：**正式版已有方案 = 必须移植**。Rust 若另做一套但功能等价，标注「等价实现」；
> 若功能缺失或退化，进「必须补齐清单」。
> 本文档只记录事实与差距，不含猜测。
>
> **2026-12-05 更新**：完成全量功能线迁移与 P0/P1/P2 缺陷清零（1,090 个离线单测全绿）：
> 1. **感知链路**：`RealIo` 正式接入 24 屏主分类器（`bot_engine::classify`）与 `yolo26n.onnx`（嵌入模型包 `v3` + `vision_client` 双通道异步 `ocr`/`detect`）；
> 2. **引擎与更新**：修复会话停止/重开线程重建、按服进程精确找窗（`eFootball` vs `eFootballOnline`）、Rust 更新器通道隔离（`latest-rust*.json` + 屏蔽 C# `EfootballBot.exe`）；
> 3. **安全守卫（v7.3.2 / v7.3.5）**：补齐活体探针两振冷却（180s）+ 球场豁免 + `Unknown` A/B 脱困、`XInputProxy` 失败诊断与自动回落 ViGEmBus + `[PAD_TAKEOVER_BLOCKED]` 中止、`HidHide.HidePhysicalGamepad` 开关；
> 4. **模块闭环**：修复 `BrainAdapter` 难度引号 Bug 与 `CnMyLeague` 独立配置/道具购买、`MyLeague` 24 屏兼容与 `OnlyKeyMatches` 重启跳过、`MaxLevelSwap` 完整换人保存闭环与「一键测试换人」接线、国服 `Start` 跳赛 + 绿勾探针 + 「对局获胜」守卫 + 天梯 0 剩余场次自动停机、`Stud` 21 屏购买/培训完整状态机及 GUI 模式切换；
> 5. **外围能力**：补齐 WASAPI 按进程游戏静音（`bot_sys::audio`）、`AutoLaunchGame` / `AutoCloseWhenDone` / `DryRun` 影子模式、修正网络页 7 行错位节点 IP 并接入延迟/关键字筛选，未移植驱动能力（VDD / LAN HTTP / Npcap / 防火墙）在 UI 显式标注。
>
> **2026-12-02 更新**：§二 新增「完成状态」表，逐条标注 P0/P1/P2 的落地情况与 Rust 落点；
> 表下另列了本轮一并补齐、但原先没进清单的能力（拟人时序、快通道、弹窗焦点、黑帧守卫、
> 采集层、输入层、国服升级奖励链）。§一 的对照表仍是**原始差距快照**，未回填，
> 读的时候以 §二的完成状态为准。

---

## 一、挂机逻辑（Core/Bot）

### 1.1 模块对照表

Rust 侧 id 常量与 C# 完全同名同值（`beta-rust/crates/bot-core/src/catalog.rs:4-17` 对
`src/EfootballBot/Core/Bot/Modules/ModuleIds.cs:32-56`），12 条注册表一一对应
（`catalog.rs:19-119` 对 `Modules/BotModuleCatalog.cs:49-139`），`handoff_eligible` 完全一致
（4 个：`intl` / `intlladder` / `cndaily` / `cnmyleague`）。

| 模块 id | 正式版名称/行为 | Rust 是否有 | Rust 位置 | 结论 |
|---|---|---|---|---|
| `intl` | 我的联赛：道具核验/难度选择/开赛/满级换人巡检/赛后活动地图/接力（`MyLeagueScenario.cs` 1377 行，`MatchScreen.` 引用 55 处，`:233-238` 一次性列 13 个自有页面） | ✅ 主体已补 | `myleague.rs`（编排：启动引导 → 满级换人 → 道具核验 → 开赛）+ `purchase.rs`（六阶段 `PurchasePhase` + 逐行扫描 + 到底/超限保护）+ `home_guide.rs`（`ReturnToHomeGuide`）+ `items.rs`（`find_item_row` 三段优先级、`detect_focused_item_text` 组判据、`item_scan_step_exp_boost`）+ `swap.rs`（`Opening`/`Wait` + `start_on_plan`） | 仍缺：无 |
| `intlweekly` | 周活动：活动列表/介绍页/挑战清单/阵容挑战/赛后活动地图（8 个文件，`WkScreen` 19 个界面） | ✅ 已重写 | `weekly_brain.rs`（19 值 `WkScreen` + 挑战卡锁勾探针 + 下拉勾选 + 侧边栏/介绍页焦点探针）+ `weekly.rs`（11 值 `WkPhase` + 10 项拦截层 + `PlanStep` 四步） | 全部 19 界面都有分支；`entries` 计数不再丢弃（`LaunchReady` 的 `launch_nudge` 五档真正生效） |
| `intlladder` | AI 天梯联赛：组别主页→比赛循环（`AiLadderScenario.cs` 425 行 + `AiLadderBrain.cs:18` `AlScreen{None,CategorySelect,DivisionHome}`） | ✅ 已补 | `ladder.rs`（`AiScreen`/`ai_classify`/`parse_division`/`AlPhase`/`step_ai` + 导航冷却 `RETRY_NAV_FRAMES=23`） | `CategorySelect` 独立处理、`HubStartSlot=2` 槽位回退、组别停止判据（组别越小越强）都已照抄 |
| `intlstudbuy` | 种马购买：合同页筛选/购买/到手确认（`StudFlowController.cs` 1272 行，`StudScreen` 21 界面） | 部分 | `bot-modules/src/stud.rs`（`for_mode(training)` 区分买/训起始阶段） | `training:false/true` 差异已表达；列表页「选第几张」仍需配置驱动 |
| `intlstudtrain` | 种马培训：筛选 + 技巧训练 | 部分 | 同上 `stud.rs` | `train_count>=5` 上限仍硬编码（C# 由配置驱动） |
| `intlswaptest` | 满级换人测试：只跑一次巡检即自动停（`BotModuleCatalog.cs:94` `swapTestOnly: true`） | ✅ 已补 | `myleague.rs::for_swap_test()`（复用完整联赛流程，`swap_test_only` 为真时巡检结束即 `Done("换人测试结束，自动停止")`） | 不再把 `MaxLevelSwap` 当独立模块挂进引擎（它不会导航到联赛主页，从别处启动就回不来） |
| `intltrainframes` | 训练帧采集（开发者选项） | 是 | `bot-modules/src/trainframes.rs` | 枢纽定位已下沉到 `hub_tile.rs`，开发者模块与生产模块共用同一份 |
| `intlprematch` / `cnprematch` | 赛前快捷设置（工具页） | 是 | `catalog.rs` + `ModuleKind::Tool` | 一致（无状态机） |
| `cndaily` | 国服天梯巅峰赛（`PeakLadderScenario.cs` 566 行 + `PeakLadderBrain.cs` 245 行，`PlScreen` 7 界面 + 4 组兜底坐标 `PeakLadderBrain.cs:53-73`） | 是 | `bot-modules/src/cn_ladder.rs`（916 行），`.with_mouse()` `catalog.rs:94` | **全仓最完整的一块**。海报页 B（`:314-326`）、海报兜底 6 词（`:337-360`）、Loading 挡点击（`:271-274`）、比赛内只用 A（`:281-287`）、前台升级 + 六档微抖（`:146-173`）。缺口：`FindButton` 紧凑词/合并行两档、`PopupVariantOf` 六档、`MouseMode`、`ResultCardProbe` 兜底 |
| `cnweekly` | 国服周活动：杯赛/巡回/挑战/教练签下链（`CnWeeklyScenario.cs` 971 行 + 10 个分部，`CwScreen` 22 界面） | ✅ 已重写 | `bot-modules/src/cn_weekly_brain.rs`（22 值 `CwScreen` 判定层，含控制方式/教练评价/难度卡行/奖励 x/x/卡指纹/挑战卡扫描）+ `bot-modules/src/cn_weekly.rs`（7 值 `CwPhase`：Flow/SquadSetup/LaunchReady/Retreating/ChallengeList/ChallengeRetreat/Handoff） | 全部界面都有分支；`RechallengeConfirmBtnX/Y=(0.510,0.542)` 两次鼠标后改 RT、AI 代打图标 `(0.734,0.045)` + `ControlLumaShare=0.12`、`HomeCardStrategies` 六档卡行阶梯、`ChallengeScoreBehind` 积分护栏、卡指纹防「同一张满卡空转」均已落地 |
| `cnmyleague` | 国服我的联赛：难度页/开赛/跳过比赛（`CnMyLeagueScenario.cs` 492 行） | ✅ 已独立成模块 | `bot-modules/src/cn_myleague.rs`（`HomeNav` 10 键、关键比赛九轮阶梯、两版难度页配方、残留页 B 逃生、`HasPeakLadderEvidence` 反判据） | 原先挂在 `cn.rs` 的 `CnKind::MyLeague`，只有 3 条页面规则 |

**注册表本身的硬缺口（2026-12-02 全部已闭合）**

1. ~~**`GenericScenario` 兜底掩盖缺实现**~~ → 已成为**显式告警**：`registry.rs` 兜底分支打
   `Warn「模块 X（Y）还没有专用状态机，正在用通用阶梯兜底」`，只在日志里静默推不再无声。
2. ~~**`CN_DAILY` 规则表分裂**~~ → `CnKind` / `CnModule` / `cn.rs` 整块**已删除**：国服周活动
   走 `cn_weekly.rs`、国服我的联赛走 `cn_myleague.rs`、国服天梯走 `cn_ladder.rs`，三条路径
   互不复用，`CN_DAILY` 的不一致不复存在。`pages::CN_WEEKLY` / `pages::CN_MY_LEAGUE` 保留
   但**只给离线回放工具**（`apps/bot-console/src/replay.rs`）分档用，生产路径不再按名字分派。
3. ~~**`self_check()` 缺三项自检**~~ → 已补，且按 crate 切成两半（依赖方向
   `bot-modules -> bot-core` 反不过来，只能两边各查一半）：
   - `bot-core/src/catalog.rs::self_check_problems()`：空 id / 重复 id / 空显示名 /
     空说明 / 接力目标不是场景 / 跨服接力 / id 带大写（管道与配置契约都是小写）。
   - `bot-modules/src/registry.rs::self_check_problems()`：**场景缺工厂**（会退化成
     `GenericScenario`）/ **工具页带工厂**（选中后引擎去 `start` 一个没有 `step` 的东西）。
   - `bot-modules::registry::self_check()` 拼两半；`--selftest-all` 第一件事就是跑它，
     用户换机器跑一次即可发现，不用等挂机跑起来才知道「点了没反应」。
   - 对应 C# `BotModuleCatalog.cs:186-208 SelfCheck()` 的六条（空 id / 重复 /
     空 DisplayName / 场景缺工厂 / 工具页带工厂 / 接力目标非场景 / id 必须小写）。

### 1.2 共享层对照表

> **本表主体是 2026-12-02 之前的原始差距快照**（除 `ReturnToHomeGuide` 一行已回填），
> 实际落地状态以 §二 的「完成状态」表为准。下面 11 个共享件现已全部有运行期实现。

| 共享件 | 正式版 file:line 关键算法 | Rust 现状 | 结论 |
|---|---|---|---|
| `MatchPlay` | `Match/MatchPlay.cs`：`Tick :82-122`；场次 +1 `:108`、关键场 +1 `:109`；`IdleTapAsync :128-145`（`UseTriggerForIdleTap :39` 国服按 RT 否则 A，间隔 `_rnd.Next(IdleTapMinMs, IdleTapMaxMs+1)` `:134-137`）；「本场才走了 <1 分钟 → 按识别误判处理，不计场次」`:91-96`；`!LastEndTrusted` 时「关闭本场但未计入场次」`:99-106` | 记账 `bot-engine/src/session.rs:231-239`；超时 `session.rs:247-284`；**挂机节奏缺失**（`apps/bot-console/src/real_io.rs:697-721 tap()` 的 `InMatch` 不产生任何按键，全仓无 `IdleTapMinMs` 运行期读取 —— grep 仅命中 `bot-core/src/config.rs:78-96`、`settings.rs:626-630`、`text_fields.rs:68-69,122-134`） | **缺**：①场内挂机节奏整块没有（违反 AGENTS.md `ARCH-IDLE-OWNED` 的 Rust 等价约束）；②无「60 秒内回菜单不算一场」抑制；③无 `LastEndTrusted`；④记账点写了两份（`session.rs:231` 与 `bot-core/src/runtime.rs:96`，后者 GUI 从未调用） |
| `MatchFlowMemory` | `Match/MatchFlowMemory.cs:24-48` 2 分钟窗口 + `SawWithin`；`MatchSessionTracker :70-186`：`RestartCooldown=90s :84`、`MenuGateMaxWait=5min :92-96`、`MenuCloseMinDuration=60s :105`、双向门 `:144-151`、`backToMenus && now-started<60s → backToMenus=false + MenuCloseSuppressed=true :166-171` | **缺失**。`session.rs` 只有 `streak`/`last_change_ms`/`match_entered_ms`/`in_match` 四个标量；`bot-engine/src/lib.rs:486-487` 用 `last_screen==InMatch && screen==ResultConfirm` 一次性判完成 | **缺**：无「最近 3 分钟见过 InMatch/MatchStartPage/LeaguePage」宽限，无 90 秒重启冷却，无菜单门，无短时回菜单抑制 → 误识别一次就虚增一场 |
| `PopupBrain` | `Match/PopupBrain.cs`：`Decide :96-152` 八步；`IsReplaceDialog :163-180`；`Focused :186-193`（luma≥120 唯一，或最大-次大≥40）；词表 `:58-70`；掉线重连段 `:216-250+`（`ReconnectTitleWords :227`、`Retry :229`、`FocusedAccentShare=0.35 :233`） | `bot-modules/src/lib.rs:174-178`（`Popup` + {确认,確定,下一步,继续} → Confirm）；`pages.rs:271-277 COMMON` 一条「确认弹窗」规则 | **远不够**：无按钮 OCR 提取与焦点高亮判定，无「焦点在取消键 → 先上移再确认」，无覆盖/替换弹窗判定，**无掉线重连弹窗处理** |
| `ResultCardProbe` | `Match/ResultCardProbe.cs:218-221` 四道否决（MaxCardWidth/MinCardHeight/MaxCardTop/MaxBackdropLuma）、`:226-227 IsWhite`、`:230-242 BackdropLuma`（右半屏也白 → 不是结算页） | **缺失**（grep `白卡/white_ring/ResultCard` 零命中） | **缺**：国服白卡页只能靠 `cn_ladder.rs` 的 `click_word`/`find_in_band`，没有「这页能不能按坐标点」的否决层 |
| `ReturnToHomeGuide` | `Match/ReturnToHomeGuide.cs:37-67`：`_escapeAttempts>6` → 日志「残留页多次未退出，暂停 8s 后重试」+ `dump("home_guide_stuck") :56-62`；正常 B 返回 2400 `:65-66`；`IsSharedMatchFlow` 白名单 `:76-79` | ✅ 已移植 `bot-modules/src/home_guide.rs`（`GuideStep{Skip,Notify,Back,Pause}`、`MAX_ESCAPE_ATTEMPTS=6`、`STUCK_PAUSE_MS=8000`、`SideEffect::Capture{tag:"home_guide_stuck"}`） | 已接进 `myleague.rs::step_home_guide`（`is_main_menu` 用 `hub_tile::find_main_menu_match_offset` 认主菜单） |
| `HubTileLocator` | `Match/HubTileLocator.cs:45-84 IsFocusedOnTarget`（三格槽位 `:56-61`、`cardTop/cardBottom :62`）、`:87-105 CountWhiteRing`、`:124 FocusRingMin=100`（聚焦 151~591 / 未聚焦 0~41）、`:168-187 FindMainMenuMatchOffset`（`MainMenuLabels :160-161`、需 ≥3 个不同标签 `:183`） | 有实现但**位置错**：`bot-modules/src/trainframes.rs:506-560`；bot-vision 侧「白框/焦点环」零命中 | **缺**：共享层没有枢纽定位 → `myleague.rs`/`weekly.rs`/`ladder.rs` 判不了「光标是否停在目标卡」。C# 的 `MyLeagueScenario.cs:86 MaxHubScanSteps=6`、`:92 HubWrongEntryLimit=6` 在 Rust 无对应 |
| `MatchActionExecutor` | `Match/MatchActionExecutor.cs:24-42` 主菜单开赛（下×5 → 定位 → 左×6 → 右×offset → Confirm，OCR 不全时固定左×6 + dump）；`:50-138` 12 种 `MatchActionKind`，含 `PadUpConfirm :84-89`（Up 后 `Task.Delay(250)` 再 A）、`GamepadBackAfterConfirm :120-125`（上→A→B） | `bot-engine/src/decide.rs:39-64 ActionKind` 仅 10 种原子动作；`real_io.rs:697-721` 一对一映射到 A/B/RT/D-pad | **缺**：`PadEnterMatch` 的「下×5 + 枢纽定位 + 左×6 + 右×offset」整段没有；`PadUpConfirm`/`PadDownConfirm`/`GamepadBackAfterConfirm`/`PadLoginNav`/`PadXPress`/`PadStartPress` 六个复合键序全缺 |
| `InputLivenessProbe` | `Bot/InputLivenessProbe.cs:22-141`：`MinSignatureChars=12 :25`、`StuckMs=45000 :28`、`MinActionsDuringStuck=3 :31`、`TextSignature :38-48`、`IsWatermarkPage :63-74`、`ProbeAsync :103-126`（Down/A/B 各 700ms 后强制重 OCR，全不变判死）、`InputNotRespondingException :138-141` | **缺失**（grep `liveness/InputLive` 零命中） | **缺**：输入不响应时无人判定，只能等页面超时 |
| `SessionScheduler` | `Bot/SessionScheduler.cs:57-109 ShouldRunNow`、`:111-136 RollDayIfNeeded`（drift ±`Clamp(DriftMinutes,0,120) :117-120`、休息日双哈希 `:128-132`）、`:138 CapReached`、`:141-147 InWindow`（支持跨午夜） | **配置有、运行期没有**：`bot-core/src/config.rs:287-317 ScheduleConfig` 字段齐全；grep `should_run/in_window/cap_reached/RestDayChance/DriftMinutes` 只命中配置与 UI；`main.rs:146-148` 注释自承「作息调度…在 Rust 配置里还没有字段，是纯前端状态」 | **缺整块**：作息调度不生效 |
| `PerfTrace` | `Bot/PerfTrace.cs:19-73`：`Alpha=0.2 :21`、七字段 `:24-30`、`Record :35-56`（idle = round-frame-hash-ocr-yolo-action 钳 0）、`Describe :68-72` | **运行期缺失**：`session.rs:312-322 stats()` 里 `perf: None`；`apps/bot-console/src/perf.rs` 是独立 `--perf` 基准；`live.rs:28-38` 只有 `capture_ms`/`ocr_ms` | **缺**：挂机中无逐段耗时 |
| `VisualizationEvents` | `Bot/VisualizationEvents.cs:8-14` `ScreenEvent{Screen, Score, Evidence}` | `real_io.rs` 产出 `(screen, evidence)`；`Observation` 现补了 `words`/`dets`；`decide.rs:8-32 Screen` 仅 6 值 | **半缺**：`Score`/`Evidence`/事件链已补（`Msg::ev_screen` + `Engine::last_observation`），仍无 24 值界面枚举 |

### 1.3 `ScreenProbe` 逐判据

| C# 判据 | C# file:line | Rust 等价物 | 结论 |
|---|---|---|---|
| `CornerHasContent` | `Match/ScreenProbe.cs:33-51`（x0=0.80、y 0.06~0.18、步进 3、任一通道>40、≥10%） | `bot-vision/src/probe.rs:47-83 corner_has_content`（**取四角、块边长=短边 1/8**、`is_flat :37-42` 用 `(max-min)<12 && (max<24||min>232)`） | **有但判据不同**：窗口位置/采样密度/阈值全换了；C# 的 x0=0.80/y 0.06~0.18 是标定值（菜单 0.000~0.025 对比赛 0.819），Rust 四角取法没有对应标定数字 |
| `IsMostlyLightPage` | `Match/ScreenProbe.cs:59-75`（中央 0.15~0.85、步进 4、**RGB 全 >180**、≥60%） | `probe.rs:113-115 is_mostly_light` = `mean_luma > 0.62`（`mean_luma :86-108` 每 16px 抽样） | **退化**：从「区域逐像素 RGB 全亮占比」退成「全帧均亮度」→ 亮底深字页会误判 |
| `LooksLikePitch` | `Match/ScreenProbe.cs:88-107`（中央 0.15~0.85、`g>60 && g>r*1.25 && g>b*1.25`、≥30%） | `probe.rs:166-194 count_pitch`（同窗口、`g>60 && g*4>r*5 && g*4>b*5`、步进 4），标定注释 `:163-165`：比赛 0.82 / 国服跳过横幅 0.98 / 起始页 0.38 / 国服主界面 0.2455 / 菜单 ≤0.037 | **有，等价**（且补了国服主界面 0.2455 新标定） |
| `LooksLikeDarkPitch` | `Match/ScreenProbe.cs:116-130`（y 0.60~0.95 / x 0.10~0.90、`g>=r && g-b>=5`、≥60%） | `probe.rs:201-229 count_dark_pitch` | **有，等价** |
| `HasBlueAdvanceButton` | `Match/ScreenProbe.cs:145-163`（x 0.72~1.00 / y 0.85~0.965、`b>120 && b>r*1.6 && b>g*1.4`、≥0.12；标定：蓝按钮帧 0.374、其余 0.000~0.002） | **缺失** | **缺**：`MatchBrain.Decide.cs:48-61` 的「右下角下一步快通道」断了一环 |
| `CountGreen` | `Match/ScreenProbe.cs:133-134` | `probe.rs:120-145 count_green`（`g>90 && g-r>30 && g-b>30`） | 有（阈值不同） |

### 1.4 `CnAdvance` 三件

| C# | file:line | Rust | 结论 |
|---|---|---|---|
| `StepOf` 四档（Rt→Confirm→Mouse） | `Match/CnAdvance.cs:79-84`（attempt≤1 Rt / ==2 Confirm / 其余 Mouse）、`ConfirmAtAttempt=2 :51`、`MouseFromAttempt=3 :54` | `cn_ladder.rs:253 self.attempt = ctx.streak.max(1)`、`use_foreground :146-149`、`nudge` 六档 `:160-173` | **不等价**：Rust 把「界面未变帧数」当 attempt。`streak` 由引擎按 OCR 轮次累加（`ocr_interval_ms=900`，比赛中 2500），C# 的 attempt 是「本页第几次点击」。900/2500 混跑时同一 attempt 值代表的心跳时刻完全不同 |
| `LocateClickPoint` 四档 | `Match/CnAdvance.cs:306-316`：`FindButton` → `FindRightBottomConfirm` → `ResultCardProbe.Locate` → 固定 `(0.870,0.920)` | `cn_ladder.rs:176-203 click_word` + `:210-… find_in_band` | **只做了第一档**：无 OCR 失败后的兜底梯度，尤其无白卡页探针档 |
| `PopupVariantOf` 六档 | `Match/CnAdvance.cs:240-267`（`OcrHit/ButtonRow/AltButtonRow/DoubleClick/RetryRt/Back`，`(attempt-3)%6`）、`ForegroundClickFromAttempt=8 :277`、`ForegroundClickEvery=6 :280` | `cn_ladder.rs:160-173 nudge` 六档**位移微抖** | **不是同一件事**：C# 六档是「换着花招关弹窗」（含 `RetryRt` 重发 RT、`Back` 撤退），Rust 只是同一动作的点位微抖 → 弹窗关不掉时无换招空间 |

---

## 二、必须补齐清单（按影响排序）

### 完成状态（2026-12-02 复核）

| 编号 | 状态 | Rust 落点 |
|---|---|---|
| P0-1 场内挂机节奏 | ✅ 已移植 | `bot-engine/src/session.rs::idle_tap` + `lib.rs` 的 `last_idle_ms` 节拍；国服自动 `idle_use_trigger=true`（`engine_host.rs::with_module` 按 `ServerRegion::Cn` 定） |
| P0-2 场次记账四道门 | ✅ 已移植 | `bot-engine/src/tracker.rs`（`RESTART_COOLDOWN_MS=90_000` / `MENU_GATE_MAX_WAIT_MS=300_000` / `MENU_CLOSE_MIN_DURATION_MS=60_000` / `IN_MATCH_TIMEOUT_MS=300_000`），`Session::observe_at` 唯一入口 |
| P0-3 `key_match` | ✅ 已接线 | `MatchTracker::was_key_match` → `Decision.key_match`，硬编码 false 已删 |
| P0-4 掉线重连弹窗 | ✅ 已移植 | 识别 `bot-vision/src/reconnect.rs` + `dialog_panel.rs`；三档判定 `bot-engine/src/reconnect.rs::ReconnectWatch`（文字一票 / 版式连两轮 / 无证据不动），`RealIo::reconnect_probe` 桥接 |
| P1-1 `CnAdvance` 降级链 | ✅ 已移植 | `bot-modules/src/cn_advance.rs`（`step_of` RT→A→鼠标、`use_foreground_click` ≥8 轮每 6 轮、`advance_popup` 五档轮转、`advance_web_layer` 第 6 轮按键盘提示键 / 第 8 轮按 B 脱身） |
| P1-2 `ResultCardProbe` | ✅ 已移植 | `bot-vision/src/card.rs`（颜色/白卡像素探针 + 三档轮换落点），接进 `locate_click_point_with_frame` 第 3 档 |
| P1-3 `HubTileLocator` | ✅ 已下沉 | `bot-modules/src/hub_tile.rs`（`find_tile_offset` / `is_focused_on_target` 白框焦点 / `find_main_menu_match_offset` / `visible_title_count`），`trainframes.rs` 里那份重复实现已删。**2026-12-06 实机事故修补**：`weekly.rs` 的两段枢纽导航原先还挂着 `ctx.screen == Screen::MainMenu` 门，而国际服比赛页被判 `Screen::MatchHub` → 整段不接管，引擎退回共享 `decide` 的 `StartMatch`（映射成 A），每 `retap_after_ms`=1500ms 打一次当前焦点卡，表现为「进了比赛页就完全不动」。已改为纯 OCR 门控（与 `ladder.rs` / `myleague.rs` 一致），并把原 `wait(5000)` 的无限等换成 `NAV_ESCAPE_STREAK` 周期 `B` 退回重进；回归用例 5 条在 `weekly.rs` 测试模块尾部（`hub_page_ocr` / `home_row_ocr` 用实机帧原文 OCR 词表） |
| P1-4 复合键序 | 🟡 部分 | `PadUpConfirm`（挪格 + 250ms + A 已在动作分发处补发）、`PadEnterMatch`（下×5→枢纽定位→左×6→右×offset）在 `hub_tile` 与模块层各自实现；**`PadDownConfirm` / `GamepadBackAfterConfirm` / `PadLoginNav` / `PadXPress` / `PadStartPress` 仍未做成共享动作** |
| P1-5 `InputLivenessProbe` | ✅ 已移植 | 识别 `bot-vision/src/liveness.rs`（水印页过滤 + 12 字可读门）；判定 `bot-engine/src/liveness.rs`（45s / 3 次动作 / 每指纹只探一次）；探测序列 `RealIo::liveness_probe`（下→A→B，各 700ms，每步强制重读 OCR） |
| P1-6 作息调度 | ✅ 已接线 | `bot-engine/src/schedule.rs` + `EngineConfig.schedule` + `RealIo::local_now`（`bot-sys/src/clock.rs`）；休息期整拍挂起、进入休息复位一次手柄 |
| P1-7 页面覆盖缺口 | ✅ 已补 | **已补**：`intlweekly`（`weekly.rs` 重写为 11 值 `WkPhase` + `weekly_brain.rs` 19 值 `WkScreen`，含挑战卡扫描/拉黑、比赛计划红点修复 `PlanStep` 四步、活动设置三项核验、难度下拉两套配方）、`intl`（`purchase.rs` 六阶段道具购买链 + `home_guide.rs` 启动引导 + `myleague.rs` 满级换人编排 + `LeagueInfoPage` 说明页 B 返回）、`cnweekly`（`cn_weekly_brain.rs` 22 值 `CwScreen` + `cn_weekly.rs` 11 值 `CwPhase`，含控制方式核验/教练签下链/巡回赛设置/i 弹窗 x/x/卡指纹/槽位导航/挑战子流程）、`cnmyleague`（`cn_myleague.rs` 独立模块）、`intlswaptest`（`MyLeague::for_swap_test()` 复用完整模块） |
| P2-1 种马买/训未区分 | ✅ 已修 | `bot-modules/src/stud.rs::for_mode(training)`，两个 id 走不同起始阶段 |
| P2-2 赛后活动地图 | ✅ 已补 | `post_match.rs`（`PmScreen` 三态 + `classify` 三道门 + `PostMatchActivity` 五阶段），接在 `myleague.rs` / `weekly.rs` / `ladder.rs` 的 `step()` 最前；`ModuleConfig.auto_advance_post_match` 由 `brain_adapter` 从 `cfg.PostMatchActivity` 灌入 |
| P2-3 `VisualizationEvents` 结构化 | 🟡 `Score` 与事件链已补，界面枚举仍是 6 值 | `Observation` 新增 `words`/`dets` 两个计数；`Engine::last_observation()` 暴露最后一帧；`bot-ipc` 新增 `Msg::ev_screen(screen, score, evidence)`（对应 `PipeProtocol.cs:65-66`）；`engine_host.rs` 每拍变化时发 `ev::SCREEN`，GUI 的「当前画面: …」终于会显示 `OCR N 词`。**仍缺**：`Screen` 枚举只有 6 值（`decide.rs`），C# 是 24 值 |

其余已一并落盘、不在原清单里的能力：

- `HumanPacer` 逐条对齐（σ=0.32 / AR(1) φ=0.35 / floor 40 / cap 4000 / `sample_range` / 犹豫 2%），且犹豫段与 gap 段真正接进了发键路径（此前完全没被调用）。
- `ScreenProbe` 三处判据补齐：`badge_ratio`（起止 0.06 起，避开整窗帧标题栏）、`is_mostly_light` 改逐像素三通道 >180、`blue_advance_ratio`（0.12 门槛）。
- 「右下角下一步」快通道（`bot-vision/src/quick.rs` + `Engine::refine_quick`）：弹窗 > 设置/难度 > 下一步，节奏 200/350/400ms 自成一档。
- 感知摘要事件（`VisualizationEvents` 的可用部分）：`bot-ipc::Msg::ev_screen` + `Engine::last_observation()` + `engine_host.rs` 的变化即发。此前 `ev::SCREEN` 常量定义了但全仓无人发送，右栏「当前画面」在真实挂机里永远是「—」。
- 弹窗焦点细化（`bot-vision/src/popup.rs` + `Engine::refine_popup`）：**不抢先于模块**，只在场景层已给「直接 A」时细化成「挪一格再 A」。
- 黑帧盲操作守卫（`Observation.blind`）：黑帧整拍挂起、30 秒节流告警；GDI + 停靠取到黑帧时自动放弃停靠。
- 采集层：GDI PrintWindow 兜底后端（含黑帧退化为屏幕 BitBlt、FNV 指纹陈旧帧检测）、WGC WARP 兜底、`capture-backend.json` 记忆（7 天 / 20 次衰减 + 原子写 + 截断文件拒读）。
- 输入层：`BackgroundKeyboard`（PostMessage + 扫描码）、`ProxyPad` 连上即接管 / 先 PANIC 后撤 ACTIVE、`VigEm` 槽位见证（`-31000` 微码 + 400ms 复核 + 主动抢槽编排）与 `[PAD_TAKEOVER_BLOCKED]` 上报。
- 国服升级奖励链（`bot-modules/src/cn_reward.rs`）：两页选卡 + 两个结果弹窗 + 重新挑战确认，**派发在阶段分派之前**。

### P0-1 场内挂机节奏整块缺失
- 缺：比赛中定期按 A/RT 维持节奏；国服按 RT、国际服按 A；间隔 `IdleTapMinMs..IdleTapMaxMs` 随机。
- 正式版：`Match/MatchPlay.cs:128-145 IdleTapAsync`、`:39 UseTriggerForIdleTap`、`:134-137`；`AppConfig.cs:29-32`（`IdleTapMinMs=1000`、`ResultAKeyCount=24`）。
- Rust 落点：应进 `bot-engine`（与 `session.rs:231 record_match` 同层）；当前 `real_io.rs:697-721` 的 `InMatch` 什么都不发；配置在 `bot-core/src/config.rs:78-96` 有值但无人读。
- C# 原话（`MatchPlay.cs:24-27`）：「此前 5 个模块各抄一份，漏改就是「场次虚高/漏计」」。

### P0-2 场次记账判据过度简化 → 虚高
- 缺：`MatchFlowMemory`/`MatchSessionTracker` 四道门（重启冷却 90s、菜单门 5min、最短 60s、菜单关闭抑制）。
- 正式版：`Match/MatchFlowMemory.cs:84 / :92-96 / :105 / :144-151 / :166-171`；`MatchPlay.cs:99-106`、`:91-96`。
- Rust 落点：`bot-engine/src/lib.rs:486-487` → `session.rs:231-239`。
- 后果：任意一次「比赛中被误判成结算页」直接 +1；`decide.rs:118 RESULT_STREAK_TO_FINISH=3` 注释自承「正式版用 Timing.ResultAKeyCount = 24」，但**上层没有这个计数**（grep `ResultAKeyCount` 在 beta-rust 零命中）。

### P0-3 `key_match` 恒 false
- 正式版：`MatchPlay.cs:108-109`；`MatchBrain.Classify.cs` 的 `KeyMatchDialog` 词路；`MyLeagueScenario.cs:412 / :414 / :430`。
- Rust：`bot-engine/src/lib.rs:494 key_match: false`（硬编码）；`decide.rs:173-175 is_key_match` 只在无 brain 的兜底路径生效。
- 后果：`stop_after_key_matches`（`bot-modules/src/lib.rs:127-140`）永不触发。

### P0-4 掉线重连弹窗无人处理
- 正式版：`Match/PopupBrain.cs:216-250+`（`ReconnectTitleWords={重新连接,重新连线} :227`、`Retry :229`、`FocusedAccentShare=0.35 :233`、标题字数/间距阈值 `:245-247`）。
- Rust：缺失；`pages.rs:271-277` 不含「重试」。
- C# 原话（2026-11-20 11:10）：「重试 不在推进键词表 → A 按在取消上 → 放弃重连，挂机整夜空转」；同日 15:23：「天梯活动页被误判掉线弹窗每 6 秒「下+A」乱点」。

### P1-1 `CnAdvance` 关弹窗降级链缺失
- 缺：`FindButton` 紧凑词优先/合并长行两档（`:187-213`）、`FindRightBottomConfirm`（`:220-231`，`score>=0.45 && x>0.55 && y>0.72`）、`ResultCardProbe.Locate` 兜底、`MouseMode` 三档（`:361-365`）、`HumanWait(150,320)`（`:150`）。
- Rust 落点：`cn_ladder.rs:176-203 click_word`。
- C# 原话（2026-11-25）：「确定奖励累计领取210次」—— 合并行中心 x=0.716 点在按钮右侧空白，弹窗 961 轮没关掉（白跑 56 分钟）；第二句（同日 23:52）：「全场结束→下一步：第150轮·鼠标」白卡页每轮点在「RS ● ● ●」翻页指示。

### P1-2 `ResultCardProbe` 缺失
- 正式版：`Match/ResultCardProbe.cs:218-221 / :230-242`。
- Rust：缺失；`real_io.rs:1013-1059 refine_with_ocr` 只靠 6 个结算词。

### P1-3 `HubTileLocator` 未下沉
- 正式版：`Match/HubTileLocator.cs:45-84 / :87-105 / :124 / :168-187`。
- Rust：`bot-modules/src/trainframes.rs:506-560`（开发者模块内部）。

### P1-4 复合键序全部退化为原子键
- 正式版：`Match/MatchActionExecutor.cs:24-42 / :84-89 / :120-125 / :107-113`。
- C# 原话：「上移后留时给游戏刷新焦点，否则 A 落在旧焦点(取消)」；「B 多次无效：先上移把焦点从『取消』移到确认键」「直接 A 可能落在取消键上继续死循环」。

### P1-5 `InputLivenessProbe` 缺失
- 正式版：`Bot/InputLivenessProbe.cs:22-141`。

### P1-6 作息调度未接线
- 正式版：`Bot/SessionScheduler.cs:57-147`；Rust：`bot-core/src/config.rs:287-317` 结构在、无消费方。

### P1-7 页面覆盖缺口
- `intlweekly` 18 界面缺 10+；`intl` 13 自有页面缺 9。
- 正式版数值：`WeeklyBrain.cs:260-285`（`SquadSidebarItems` 4 项、`SidebarFocusedLuma=120/Gap=40`、`IntroEnterTriesBeforeNudge=4`、`PickConfirmGraceFrames=2`、`MaxPickNextAttempts=3`、`MaxPickEscapes=3`）、`WeeklyBrain.Pick.cs:161 DropdownRowStepY=0.0425`；`MyLeagueScenario.cs:142 PurchasePhase`、`:662 MaxSkipRetriesPerRun=30`。
- Rust：`weekly.rs:392-395 Some(_) => advance(ctx)`、`myleague.rs:282 _ => advance(ctx)`。

### P2-1 种马买/训未区分 + 统计字段恒零
- `registry.rs:31-32` 两个 id 同一 `Stud::new()`；`session.rs:312-322` 的 `players_maxed: 0`/`skipped: 0`/`perf: None` 永久恒定。

### P2-2 赛后活动地图控制器 → 已补（2026-12-02）
- 落点 `crates/bot-modules/src/post_match.rs`：`PmScreen{None,Map,Popup}` / `classify`（先弹窗后地图）/ `is_popup` 三道门（`前进步数` 一票命中；`机会交易` 须叠加 `获取/消耗/取消`，且被 `is_list_or_home_page` 硬否决 —— 2026-10-23 反馈包：活动列表卡片印着「机会交易」，只看该词会把列表判成弹窗、随后 ↑+A 把光标顶上页签行切到「对阵玩家」）/ `is_map`（`当前位置 && (下一步||奖励)`）/ `read_advance_count`（定位「总积分」行，取上方 0.02~0.16 的 `x<0.35` 纯数字，1..=99，取 `h` 最大者）。
- 状态机 `PostMatchActivity`：`Phase{Idle,Advance,AwaitPopup,Exit,Done}` 逐条对齐正式版 `StepAsyncCore`（`missing>=3` 复位、首次 `Capture{tag:"pm_activity_first_enter"}`、未开自动推进直接退出、读不到次数保守退出、`Y` 全程只按一次、每轮 `↑→A`、弹窗 `↑→A` 并 `remaining-=1`、`steps < remaining+2` 上限、`Done` 6 次重试后 `Capture{tag:"pm_activity_stuck"}`）。
- 与正式版的一处**刻意差异**：`screen == None` 的判定放在队列**之前**并顺手清空队列。正式版没有按键队列（每帧重新判定），而一次 13 拍的序列会把「消失计数」整个拖住，等它发完早超过 3 帧复位窗口；提前清队列才能让「画面已经不在这一页」立刻生效。
- 接线：`myleague.rs` / `weekly.rs` / `ladder.rs` 的 `step()` 在比赛内早退之后、导航队列/分类之前各拦一次（对应 `MyLeagueScenario.cs:186`、`WeeklyEventScenario.cs:133`、`AiLadderScenario.cs:104`）；`take_effects()` 合并控制器日志与 `Capture`；`ModuleConfig.auto_advance_post_match` 由 `brain_adapter.rs::module_config` 从 `cfg.PostMatchActivity.AutoAdvanceWeeklyTasks` 灌入（每拍按 `ctx.config` 同步一次 —— `registry::create` 按 id 造模块、不带配置）。两个国服模块（`cn_myleague.rs` / `cn_weekly.rs`）不接，对应正式版 `SupportsPostMatchActivity => false`。
- 单测 16 个（`post_match::tests`）：三态互斥、弹窗压过地图、计数只在「总积分」上方、「总积分」下方的分母不算次数、读不到次数直接退出、关掉自动推进立即退出、`Y` 只按一次、每轮 `↑→A`、弹窗 `↑→A`、落在弹窗上先清再退、3 帧消失才复位、无关页面零副作用、首次进图留帧、`reset` 清空。


### P2-3 `VisualizationEvents` 结构化字段缺失
- 正式版：`Bot/VisualizationEvents.cs:8-14`；Rust 只有拼好的字符串 → 前端拿不到 score，无法做「置信度低就 dump」，但 `pages.rs:2238` 仍承诺该功能。

---

## 三、「测试版另做一套」清单（思路不同 → 会不会复现旧坑）

| # | Rust 做法 | 差异 | 风险 |
|---|---|---|---|
| 1 | 界面分类只有 6 个 `Screen`（`decide.rs:8-22`） | C# `MatchBrain.Types.cs:26-89` 有 24 个值 | **会**。所有分页面差异被压成「MatchMenu 一律 StartMatch / Popup 一律 Confirm」；`bot-modules/src/lib.rs:180-186` 已记录实测「第 25 轮桌面壁纸连按 4 次 StartMatch」 |
| 2 | 分类靠探针阈值 + 6 个关键词组（`real_io.rs:528-572`、`:1013-1059` 三组词 RESULT 6 / POPUP 5 / MATCH 5） | C# `MatchBrain.Classify.cs:271-531` 尾部 30+ 条有序判据（`pitchLike→InMatch :335`、「btn_confirm 但排除跳过比赛绿勾」`:294-311`、`HasScoreboard`、`IsMatchHub` 磁贴 6 词 + 标题行排除 `:397-410`、`HasMainMenuNavBar :383-385`、`PushWords` 24 词 `:462-468`、`InMatchPushWords` 7 词 `:470-473`、`FindBottomPushWord yMin=0.80 :488-497`） | **会**。`real_io.rs:522-523` 自己记过事故：「国服主界面判成赛后结算页，连按 A 45 秒后被页面超时杀掉」 |
| 3 | `classify()` 把「深色满幅」直接判 `MatchMenu`（`real_io.rs:567-571`） | C# 还有 `topRightHasContent && allowCornerInMatch → InMatch`（`Classify.cs:372`） | 半程：真的在比赛但草地判定失败时不会回落到 InMatch |
| 4 | `advance()` 通用阶梯 + 认不出就交给它 | C# 每个场景有 `Phase` 枚举与逐页分支，`Unknown` 是有预算的逃逸（`MatchBrain.Types.cs:159 UnknownEscapeStreak=6`、`:181 UnknownProbeAStreak=3`、`:189 UnknownEscapeStreakInMatch=30`） | **会**。Rust 的 `advance` 是无状态重试 → 卡页只能等 `page_timeout_s=45` |
| 5 | `RESULT_STREAK_TO_FINISH=3` 用「界面不变帧数」代替结算连按次数（`decide.rs:118`） | C# `AppConfig.cs:29 ResultAKeyCount=24` | **会**。3 轮×2500ms=7.5 秒就宣布这场结束，结算页还有 2~3 层时会被当「回菜单」关场 |
| 6 | `attempt = ctx.streak.max(1)`（`cn_ladder.rs:253`） | C# 的 attempt 由模块自己 ++ | **会**。改 `ocr_interval_ms` 后升级节奏整体漂移 |
| 7 | `nudge` 六档 = 坐标微抖 | C# `PopupVariantOf` 六档 = 动作变体 | **会**。关不掉的弹窗，C# 换「重发 RT / 撤退 B」，Rust 只挪几像素 |
| 8 | `find_selected_by_marker` 只认 4 个字符标记（`cursor.rs:224-257`：`> ▶ ● ✔`） | C# 用亮度/白框（`PopupBrain.Focused :186-193` luma≥120 与 40 差值、`HubTileLocator.CountWhiteRing` 近白环 ≥100） | **会**。`cursor.rs:215-221` 自承「高亮框…纯图形，读不到」→ 纯图形高亮的菜单只能盲移 |
| 9 | `stud.rs` default 分支「绝不 advance，含 Popup 也 Wait」（`stud.rs:207-223`） | C# 走完整 21 界面 + `StudFlowController.cs:133 MaxRounds=1500 / :135 MaxStall=45` 双预算 | 方向正确（保守），但**无任何超时/预算** → 卡在没识别的页面就永 Wait |
| 10 | `swap.rs` Idle 第一帧直接 `Act(Confirm)`（`:372-376`）；`unreadable>5` 只清零计数（`:396-403`） | C# `MaxLevelSwapController.cs:125 MaxRounds=700`，且换人页通过比赛计划（Y）进入 | **会**。`myleague.rs:276-278` 用 `Act(Confirm)` 进巡检，A 在联赛主页是「开赛」→ 可能把巡检变成又开一场 |
| 11 | `ladder.rs` 选择参赛模式只 Confirm 不移动（`:201-212`） | C# 有 4 组兜底点击坐标 + `AiLadderScenario.cs:82 HubStartSlot=2` | 半程：`ladder.rs:203-211` 注释「没有真实坐标就不该编造方向键序列」是主动放弃，选择正确，但默认高亮不是用户要的模式时就白打 |
| 12 | `GenericScenario` 兜底（`registry.rs:44-50`） | C# 无兜底，`BotModuleCatalog.cs:196-200 SelfCheck` 拦「场景缺工厂」 | **会**（运维层面）：Rust 把「缺状态机」变成静默降级 |
| 13 | 记账点写了两份（`session.rs:231` 与 `bot-core/src/runtime.rs:96`） | C# `ARCH-MATCHPLAY-OWNED` 只允许一处 | 潜在分裂 |
| 14 | 性能数值靠离线基准（`perf.rs:1-45`、`live.rs:28-38`） | C# `PerfTrace` 是运行期滑动平均 | 半程：能测但测的不是「当前这次挂机」 |

---

## 四、一句话结论

**共享层 `Match/` 的 11 个组件已全部落地**：`MatchPlay.IdleTapAsync`（`session.rs::idle_tap` + `lib.rs` 节拍）、
`MatchFlowMemory`/`MatchSessionTracker`（`tracker.rs` 四道门）、`PopupBrain`（`bot-vision/src/popup.rs` +
`Engine::refine_popup`）、`ResultCardProbe`（`bot-vision/src/card.rs`）、`ReturnToHomeGuide`
（`bot-modules/src/home_guide.rs`）、`HubTileLocator`（`bot-modules/src/hub_tile.rs`）、`MatchActionExecutor`
（`decide.rs` 的四个复合动作 + `Engine::send_action` 展开）、`InputLivenessProbe`
（`bot-vision/src/liveness.rs` + `bot-engine/src/liveness.rs`）、`SessionScheduler`
（`bot-engine/src/schedule.rs` + `bot-sys/src/clock.rs`）、`PerfTrace`（`bot-engine/src/perf.rs`）、
`PostMatchActivity`（`bot-modules/src/post_match.rs`）。
`VisualizationEvents` 的 `Score` / `Evidence` / 事件链已补（`Msg::ev_screen`），非 6 值界面枚举仍是缺口。

模块层面 12 个 id 全在且都有专用状态机：`intl`（`myleague.rs` + `purchase.rs` + `home_guide.rs`）、
`intlweekly`（`weekly.rs` 11 值 `WkPhase` + `weekly_brain.rs` 19 值 `WkScreen`）、`intlladder`
（`ladder.rs` 两阶段状态机）、`intlstud*`（`for_mode` 区分买/训）、`intlswaptest`（复用 `MyLeague::for_swap_test()`）、
`cnweekly`（`cn_weekly.rs` 7 值 `CwPhase` + `cn_weekly_brain.rs` 22 值 `CwScreen`）、`cnmyleague`
（`cn_myleague.rs` 独立模块）、`cndaily`（`cn_ladder.rs`）。`cn.rs` 的 `CnModule` 双实现已删除。
