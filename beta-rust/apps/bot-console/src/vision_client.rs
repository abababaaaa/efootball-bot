//! 视觉推理客户端：调 `vision-svc` 做真实 OCR。
//!
//! ## 为什么复用 vision-svc 而不是在进程内接 ort
//!
//! `vision-svc.exe` 是本仓库已经跑过实机的推理服务（PP-OCRv5 + YOLO，1.3 MB），
//! 它自带：
//! - 模型加载与预热（`--models` 指定目录）
//! - 抓帧（DXGI/WGC）与共享内存帧环
//! - 预处理（letterbox / resize / CHW 归一化）
//! - 多种推理后端（DirectML / CPU，`--ep`）
//!
//! 在 `bot-console` 里重新接一遍 ort 意味着把上面全部重写一遍，
//! 而且模型路径、EP 选择、预处理参数都要重新对齐——风险远大于收益。
//!
//! **代价**：多一个进程。但它是**无窗口 console 子进程且用 `CREATE_NO_WINDOW`**，
//! 不会像之前那样弹 CMD。
//!
//! ## 协议
//!
//! JSON Lines over 命名管道，与 `vision-svc/src/proto.rs` 一致：
//!
//! ```text
//!   → {"cmd":"init","models":"...","backend":"wgc","hwnd":123}
//!   ← {"ev":"ready","pid":1234}
//!   → {"cmd":"ocr","id":1,"src":"capture"}
//!   ← {"ev":"ocr","id":1,"words":[{"t":"我的联赛","x":0.5,"y":0.2,"w":0.1,"h":0.03,"s":0.95}]}
//! ```

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use bot_ipc::PipeClient;

/// vision-svc 的一条消息（与 `proto.rs` 的 Msg 对齐，只保留用到的字段）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct VisionMsg {
    #[serde(default)]
    pub ev: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub id: Option<u32>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub words: Option<Vec<VisionWord>>,
    #[serde(default)]
    pub ms: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
}

/// 一个 OCR 词（坐标已归一化到 0~1）。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct VisionWord {
    /// 文本
    pub t: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub s: f32,
}

impl VisionWord {
    /// 转成引擎的 OCR 快照词。
    pub fn to_snapshot(&self) -> bot_engine::OcrSnapshotWord {
        bot_engine::OcrSnapshotWord {
            text: self.t.clone(),
            x: self.x as f64,
            y: self.y as f64,
            w: self.w as f64,
            h: self.h as f64,
        }
    }
}

/// 视觉服务状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionState {
    Stopped,
    Starting,
    Ready,
    Failed(String),
}

/// vision-svc 客户端。持有子进程 + 管道连接。
pub struct VisionClient {
    state: VisionState,
    child: Option<Child>,
    writer: Option<bot_ipc::PipeWriter>,
    reader: Option<bot_ipc::PipeReader>,
    /// 下一个请求 id。
    next_id: u32,
    /// 已经发出、还没收到回应的 OCR 请求 id（同一时刻只允许一个在飞）。
    pending: Option<u32>,
    /// 在飞请求的原始 JSON（重发时要原样再发一遍）。
    pending_req: Option<String>,
    /// 在飞请求撞上「还没有可用帧」后已经重发过几次（防无限重发）。
    pending_retries: u32,
    /// 上次成功启动的参数（重启时原样复用）。
    restart_args: Option<(Option<std::path::PathBuf>, isize, i32, String)>,
    /// 已经重启过几次（超上限就彻底放弃，避免崩-重启死循环）。
    restarts: u32,
    log: Vec<String>,
}

/// 重启上限：超过说明不是偶发管道抖动（比如模型文件坏了），
/// 继续重启只会让 CPU 打满，不如把原因停在日志里让人看。
const MAX_RESTARTS: u32 = 5;

impl VisionClient {
    pub fn new() -> Self {
        Self {
            state: VisionState::Stopped,
            child: None,
            writer: None,
            reader: None,
            next_id: 1,
            pending: None,
            pending_req: None,
            pending_retries: 0,
            restart_args: None,
            restarts: 0,
            log: Vec::new(),
        }
    }

    pub fn state(&self) -> &VisionState {
        &self.state
    }

    pub fn is_ready(&self) -> bool {
        self.state == VisionState::Ready
    }

    pub fn drain_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// 启动 vision-svc 并完成 init 握手。
    ///
    /// `models_dir` 指向 `v5/` 或 `v6/` 所在的目录；`hwnd` 是游戏窗口句柄
    /// （0 = 整屏，走 DXGI）。
    pub fn start(&mut self, models_dir: Option<&Path>, hwnd: isize) -> bool {
        self.start_with(models_dir, hwnd, 0)
    }

    /// 同 [`Self::start`]，可指定检测长边上限。
    ///
    /// `det_limit == 0` 表示用 sidecar 自己的默认值（960）。
    /// 这是 OCR 唯一的「大旋钮」：实测真实游戏画面
    /// 960 → det 110~130ms、800 → det 68~83ms、640 → det 44~51ms，
    /// rec 不受它影响。降低会漏读小字，所以默认仍是 960。
    pub fn start_with(&mut self, models_dir: Option<&Path>, hwnd: isize, det_limit: i32) -> bool {
        self.start_full(models_dir, hwnd, det_limit, "tiny")
    }

    /// 同 [`Self::start_with`]，额外指定 OCR 模型档位（`"tiny"` / `"small"`）。
    ///
    /// 两档都是 PP-OCRv6，由 sidecar 的 `--tier` 参数选择模型子目录
    /// （`v6-tiny/` 或 `v6/`）。tiny 单帧 95.5ms、命中 202/273；
    /// small 单帧 241.1ms、命中 201/273 —— 所以默认 tiny。
    pub fn start_full(
        &mut self,
        models_dir: Option<&Path>,
        hwnd: isize,
        det_limit: i32,
        tier: &str,
    ) -> bool {
        if self.state == VisionState::Ready {
            return true;
        }
        self.state = VisionState::Starting;
        self.restart_args = Some((
            models_dir.map(|p| p.to_path_buf()),
            hwnd,
            det_limit,
            tier.to_string(),
        ));

        let exe = match Self::resolve_exe() {
            Some(p) => p,
            None => return self.fail("找不到 vision-svc.exe"),
        };
        // 只打文件名：整条路径 60+ 字符，右栏一行放不下会被截断成「视觉服务：D:\User…」，
        // 排障时看目录没有意义（路径就在安装目录旁边），要看的是哪个 exe。
        self.push_log(format!(
            "视觉服务：{}",
            exe.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        ));

        let pipe_name = format!(
            "EfootballBot-Vision-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );

        // 关键：CREATE_NO_WINDOW，避免弹 CMD 黑框。
        // vision-svc 是 console 子系统程序，不加这个标志会闪一个控制台窗口。
        #[cfg(windows)]
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut cmd = Command::new(&exe);
        cmd.args(["--pipe", &pipe_name])
            .current_dir(exe.parent().unwrap_or(Path::new(".")))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(m) = models_dir {
            cmd.args(["--models", &m.to_string_lossy()]);
        }
        if det_limit > 0 {
            cmd.args(["--det-limit", &det_limit.to_string()]);
        }
        let tier = if tier.trim().is_empty() { "tiny" } else { tier.trim() };
        cmd.args(["--tier", tier]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // 先建管道**服务端**，等 vision-svc 来连。
        //
        // 关键：vision-svc 的 serve() 第一步就是 PipeConn::connect，
        // 它是客户端。如果这里也用 PipeClient::connect，双方都是客户端，
        // 管道永远不存在 —— 实测会 10 秒超时失败。
        let server = match bot_ipc::PipeServer::create(&pipe_name) {
            Ok(s) => s,
            Err(e) => {
                self.kill();
                return self.fail(format!("创建管道服务端失败：{e}"));
            }
        };

        // 现在才 spawn（服务端已就绪，它一连就能成功）
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return self.fail(format!("启动 vision-svc 失败：{e}")),
        };
        let pid = child.id();
        // 双保险：作业对象只对「成为成员之后」派生的子进程自动生效，
        // 而这里 spawn 与本进程 join 作业之间有一个窗口期（`main` 里
        // `ensure_installed()` 失败、或某些 loader 场景）。显式 assign 一次，
        // 保证 PitchConsole 被任务管理器结束时 vision-svc 会被内核一起收掉。
        let _ = bot_sys::jobguard::assign(pid);
        self.push_log(format!("视觉服务：已启动（PID {pid}）"));
        self.child = Some(child);

        // 等它连进来
        let mut server = server;
        let (mut writer, mut reader) = match server.accept() {
            Ok(x) => x,
            Err(e) => {
                self.kill();
                return self.fail(format!("等待视觉服务连接失败：{e}"));
            }
        };

        // init：告诉它模型在哪、用哪个后端
        let init = serde_json::json!({
            "cmd": "init",
            "models": models_dir.map(|p| p.to_string_lossy().to_string()),
            "backend": if hwnd == 0 { "dxgi" } else { "wgc" },
            "hwnd": hwnd,
        });
        if let Err(e) = writer.send_raw(&init.to_string()) {
            self.kill();
            return self.fail(format!("发送 init 失败：{e}"));
        }

        // 发 start 启动 sidecar 自己的抓帧线程。
        //
        // 为什么必须发：ocr --src capture 读的是 sidecar 的**帧环**，
        // 而帧环只有 start 里的 spawn_capture_thread 才会写入。
        // 不发 start → 帧环永远空 → OCR 每次返回 0 词。
        // 实测（第 23 轮 --smoke）：9 次 OCR 调用全是 0 词，就是这个原因。
        let start_req = serde_json::json!({
            "cmd": "start",
            "hwnd": hwnd,
            "fps": 30,
            "backend": if hwnd == 0 { "dxgi" } else { "wgc" },
        });
        if let Err(e) = writer.send_raw(&start_req.to_string()) {
            self.kill();
            return self.fail(format!("发送 start 失败：{e}"));
        }
        self.push_log("已启动视觉服务抓帧线程".into());

        // 等 ready（最多 30 秒：模型加载 + 预热）
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = false;
        while Instant::now() < deadline {
            // 必须用非阻塞读：recv_raw_line 会一直阻塞，deadline 永远检查不到
            let Some(line) = reader.try_recv_raw_line() else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };

            if let Ok(msg) = serde_json::from_str::<VisionMsg>(&line) {
                match msg.ev.as_deref() {
                    Some("ready") => {
                        self.log
                            .push(format!("视觉服务就绪（version={:?}）", msg.version));
                        ready = true;
                        break;
                    }
                    Some("log") => {
                        if let Some(t) = msg.text {
                            self.push_log(format!("[vision] {t}"));
                        }
                    }
                    Some("error") => {
                        // sidecar 的 `Msg::err` 把文案放在 `text` 里（`proto.rs:141`），
                        // **协议里根本没有 `error` 字段**。之前只读 `error`，于是所有
                        // 真实原因都被换成「未知错误」——用户看到的
                        // `[vision] OCR 失败：未知错误` 就是这么来的。
                        let e = msg
                            .error
                            .or(msg.text)
                            .unwrap_or_else(|| "未知错误（sidecar 未给出原因）".into());
                        self.kill();
                        return self.fail(format!("视觉服务初始化失败：{e}"));
                    }
                    _ => {}
                }
            }
        }
        if !ready {
            self.kill();
            return self.fail("视觉服务未在 30 秒内就绪");
        }

        self.writer = Some(writer);
        self.reader = Some(reader);
        self.state = VisionState::Ready;
        true
    }

    /// 把一次 OCR 请求发出去，**立刻返回，不等结果**。
    ///
    /// ## 为什么要异步
    ///
    /// 正式版日志里 `OCR 61ms` 是主循环「读最近一次结果」的等待时间，
    /// 推理跑在独立线程；而旧实现是同步阻塞 `ocr()`，一帧就是 200~450ms
    /// 卡在引擎循环里，同期「开赛/终场判定」全部被推迟。
    ///
    /// 改成 submit / drain 两段之后，引擎每帧只做 `try_recv`，
    /// 有结果就用、没有就沿用上一轮感知——与正式版同构。
    ///
    /// 返回 `false` 表示上一发还没回来（或没就绪），本次不重复发。
    /// 重复发只会让 sidecar 排队，延迟越拖越长。
    pub fn submit_ocr(&mut self) -> bool {
        if !self.is_ready() || self.pending.is_some() {
            return false;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let req = format!(r#"{{"cmd":"ocr","id":{id},"src":"capture"}}"#);

        let Some(writer) = self.writer.as_mut() else {
            return false;
        };
        if writer.send_raw(&req).is_err() {
            self.state = VisionState::Failed("发送 ocr 失败".into());
            return false;
        }
        self.pending = Some(id);
        self.pending_req = Some(req);
        self.pending_retries = 0;
        true
    }

    /// 看门狗：检查 sidecar 是否还活着、管道是否还能写。
    ///
    /// ## 为什么需要
    ///
    /// 2026-12-01 实机：挂机 16 分钟后日志与存帧**同时**停住，
    /// 11 分钟后 PitchConsole 与 vision-svc 双双 `0xC0000005`。
    /// 现场能对上的唯一阻塞点是写管道的同步 `write_all`（已改成写线程，
    /// 见 `bot_ipc::pipe::PipeWriter`）。但即便不再阻塞，**对端已经死了**
    /// 这件事也必须被主动发现并恢复，否则引擎会一直对着空气发 OCR。
    ///
    /// 返回 `Some(说明)` 表示这一拍做了恢复动作（重启或放弃）。
    pub fn check_alive(&mut self) -> Option<String> {
        if self.state != VisionState::Ready {
            return None;
        }

        // 1) 写线程已经失败（对端断开/写错误）
        let write_fail = self
            .writer
            .as_ref()
            .and_then(|w| w.fail_reason());

        // 2) 子进程已经退出（崩溃或被杀）
        let child_dead = match self.child.as_mut() {
            Some(c) => match c.try_wait() {
                Ok(Some(status)) => Some(format!("视觉服务进程已退出（{status}）")),
                Ok(None) => None,
                Err(e) => Some(format!("查询视觉服务进程状态失败：{e}")),
            },
            None => Some("视觉服务进程不存在".to_string()),
        };

        let reason = write_fail.or(child_dead)?;
        Some(self.revive(&reason))
    }

    /// 按上次的参数重启 sidecar；超上限就停在 `Failed`。
    fn revive(&mut self, reason: &str) -> String {
        self.kill();
        self.pending = None;
        self.pending_req = None;
        self.pending_retries = 0;

        if self.restarts >= MAX_RESTARTS {
            let msg = format!(
                "视觉服务连续 {MAX_RESTARTS} 次异常（最后一次：{reason}），已停止重试"
            );
            self.state = VisionState::Failed(msg.clone());
            return msg;
        }
        self.restarts += 1;

        let Some((models, hwnd, det_limit, tier)) = self.restart_args.clone() else {
            let msg = format!("视觉服务异常（{reason}），但没有启动参数，无法重启");
            self.state = VisionState::Failed(msg.clone());
            return msg;
        };

        let msg = format!(
            "视觉服务异常（{reason}），正在重启（第 {}/{} 次）",
            self.restarts, MAX_RESTARTS
        );
        self.push_log(msg.clone());
        self.state = VisionState::Stopped;
        // 失败会在 start_full 里把 state 设成 Failed 并 push_log 原因，
        // 调用方从日志里能看到完整的因果链。
        let ok = self.start_full(models.as_deref(), hwnd, det_limit, &tier);
        if ok {
            self.pending = None;
            format!("{msg} —— 已恢复")
        } else {
            format!("{msg} —— 重启失败")
        }
    }

    /// 非阻塞收割：有结果就给 `Some(词表)`，还没回来给 `None`。
    /// 一次调用会把管道里积压的行全部处理掉（日志照收），
    /// 只返回与在飞请求 id 匹配的那一条。
    pub fn drain_ocr(&mut self) -> Option<Vec<VisionWord>> {
        let want = self.pending?;
        let mut out: Option<Vec<VisionWord>> = None;

        // 一次最多处理 64 行，防止 sidecar 刷屏时单帧卡住。
        for _ in 0..64 {
            let Some(rd) = self.reader.as_mut() else { break };
            let Some(line) = rd.try_recv_raw_line() else { break };
            let Ok(msg) = serde_json::from_str::<VisionMsg>(&line) else {
                continue;
            };

            match msg.ev.as_deref() {
                Some("ocr") if msg.id == Some(want) => {
                    out = Some(msg.words.unwrap_or_default());
                    break;
                }
                Some("log") => {
                    if let Some(t) = msg.text {
                        self.push_log(format!("[vision] {t}"));
                    }
                }
                Some("error") if msg.id == Some(want) => {
                    // 同 `ready` 阶段：错误文案在 `text` 里，不在 `error` 里。
                    let e = msg
                        .error
                        .or(msg.text)
                        .unwrap_or_else(|| "未知错误（sidecar 未给出原因）".into());
                    // 「还没有可用帧」：sidecar 刚 start、抓帧线程还没填环。
                    // 旧实现不认这条，硬等满 8 秒超时才返回空（实测首帧 8011ms）。
                    if e.contains("还没有可用帧") || e.contains("先 start") {
                        // 帧环还没填上：**保持 pending 不变**，让调用方下一帧再来收。
                        //
                        // 不能在这里返回空词表：调用方会以为「这一帧真的没有文字」，
                        // 于是拿着空 OCR 去做决策（实测表现为「10ms 返回 0 词」）。
                        // 正确的做法是让这次 drain 返回 None，引擎沿用上一轮感知。
                        self.pending_retries += 1;
                        if self.pending_retries <= 200 {
                            if let (Some(w), Some(req)) =
                                (self.writer.as_mut(), self.pending_req.clone())
                            {
                                if w.send_raw(&req).is_err() {
                                    self.state = VisionState::Failed("发送 ocr 失败".into());
                                }
                            }
                        } else {
                            // 重发了 200 次还没有帧：放弃这一次，让调用方重新发起。
                            self.push_log(format!("[vision] {e}（200 次重发仍无帧，放弃本次）"));
                            self.pending = None;
                            self.pending_req = None;
                        }
                        break;
                    }
                    self.push_log(format!("[vision] OCR 失败：{e}"));
                    out = Some(Vec::new());
                    break;
                }
                _ => {}
            }
        }

        if out.is_some() {
            self.pending = None;
            self.pending_req = None;
        }
        out
    }

    /// 下一次 OCR 结果最多还要等多久（给引擎做超时判断用）。
    pub fn ocr_in_flight(&self) -> bool {
        self.pending.is_some()
    }

    /// 同步版 OCR：`submit` + 等到结果。
    ///
    /// **只给基准测试和单测用**——引擎主循环必须走 `submit_ocr` / `drain_ocr`，
    /// 否则又会退回「一帧阻塞 200ms」。
    pub fn ocr(&mut self) -> Vec<VisionWord> {
        if !self.is_ready() {
            return Vec::new();
        }
        // 上一发还在飞：不重发，直接进等待循环收割它。
        //
        // 原来这里 `drain` 拿不到就 `return Vec::new()`，等于「有请求在飞时
        // 这一帧直接返回空词表」—— 调用方看到 10ms/0 词，拿空 OCR 去做决策。
        if self.pending.is_none() && !self.submit_ocr() {
            return Vec::new();
        }

        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if let Some(v) = self.drain_ocr() {
                return v;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.pending = None;
        self.pending_req = None;
        Vec::new()
    }

    pub fn stop(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.send_raw(r#"{"cmd":"quit"}"#);
        }
        self.kill();
        self.state = VisionState::Stopped;
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.writer = None;
        self.reader = None;
    }

    /// 记录一条日志，**保持上限**避免长挂机内存增长。
    ///
    /// 实测：`log` 原本只增不减，而 OCR 每次都可能收到 sidecar 的 log 事件。
    /// 按 2 次/秒 × 8 小时算会累积数万条。GUI 侧有 120 条上限，
    /// 这里之前没有，属于遗漏。
    fn push_log(&mut self, line: String) {
        const MAX_LOGS: usize = 120;
        self.log.push(line);
        if self.log.len() > MAX_LOGS {
            self.log.remove(0);
        }
    }

    fn fail(&mut self, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        self.push_log(reason.clone());
        self.state = VisionState::Failed(reason);
        false
    }

    /// 找 vision-svc.exe：exe 同目录 → `vision/` 子目录 → 上级 → 仓库 publish 目录。
    fn resolve_exe() -> Option<PathBuf> {
        let name = if cfg!(windows) {
            "vision-svc.exe"
        } else {
            "vision-svc"
        };
        // 先试内嵌资源（单 exe 发行的主路径）
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                if let Ok(bin) = crate::embedded::ensure_vision_binaries(d) {
                    let p = bin.join("vision-svc.exe");
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }

        let mut cands: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                cands.push(d.join(name));
                // 分发布局：dist\vision\vision-svc.exe
                cands.push(d.join("vision").join(name));
                if let Some(up) = d.parent() {
                    cands.push(up.join(name));
                    cands.push(up.join("publish").join(name));
                }
            }
        }
        cands.into_iter().find(|p| p.exists())
    }
}

impl Default for VisionClient {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VisionClient {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 找模型目录（含 `v5/`、`v6/`、`yolo/` 的那个）。
///
/// 分发布局：`dist\vision\models\`；开发期退回仓库里的临时解压目录。
///
/// **用 `bot_sys::modelpack` 做齐全性检查**：只检查目录存在是不够的，
/// 缺一个 .onnx 视觉服务就会启动失败，而错误信息是「加载失败」——用户看不懂。
/// 所以这里挑第一个**文件齐全**的目录。
pub fn find_models_dir() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("vision").join("models"));
            cands.push(d.join("models"));
            if let Some(up) = d.parent() {
                cands.push(up.join("models"));
                cands.push(up.join("publish").join("models"));
            }
        }
    }
    // 开发期：仓库里已解压的模型
    cands.push(PathBuf::from(
        r"D:\Efootball挂机软件\build_local\temp\testout\models",
    ));
    cands.push(PathBuf::from(
        r"D:\Efootball挂机软件\build_local\nuget-packages\rapidocrnet\4.2.0\models",
    ));

    // 先看内嵌资源解压出来的目录（单 exe 发行的主路径）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            if let Ok(models) = crate::embedded::ensure_models(d) {
                return Some(models);
            }
        }
    }

    bot_sys::find_complete_models_dir(&cands)
}

/// 模型缺失时的人话描述（启动时写进日志）。
pub fn models_status(models_dir: Option<&std::path::Path>) -> String {
    match models_dir {
        None => "未找到模型目录".into(),
        Some(d) => {
            let missing = bot_sys::missing_models(d);
            if missing.is_empty() {
                // 不打目录：整条路径 60 字符，右栏一行装不下会被截成
                // 「模型齐全：C:\Users\…」，而那半句话在排障时没用。
                "模型齐全".to_string()
            } else {
                let tail = d
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| d.display().to_string());
                format!("{}（目录 {tail}）", bot_sys::describe_missing(&missing))
            }
        }
    }
}

/// 用 `PipeClient` 的原始行接口。
///
/// `bot_ipc::PipeClient` 是按 `Msg` 收发设计的，而 vision-svc 用另一套字段，
/// 所以这里需要「发原始 JSON 串 / 读原始行」。直接在 `impl` 里补两个方法
/// 会让 `bot-ipc` 出现第二套协议，所以本文件的扩展 trait 只在这里可见。
trait RawPipe {
    fn send_raw(&mut self, line: &str) -> Result<(), String>;
    fn recv_line(&mut self) -> Result<Option<String>, String>;
}

impl RawPipe for PipeClient {
    fn send_raw(&mut self, line: &str) -> Result<(), String> {
        self.send_line(line)
    }
    fn recv_line(&mut self) -> Result<Option<String>, String> {
        self.recv_raw_line()
    }
}

/// 便于单测：把 vision-svc 的 words 转成引擎快照。
pub fn to_snapshot(words: &[VisionWord]) -> bot_engine::OcrSnapshot {
    bot_engine::OcrSnapshot {
        words: words.iter().map(|w| w.to_snapshot()).collect(),
        width: 0,
        height: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_converts_to_snapshot() {
        let w = VisionWord {
            t: "我的联赛".into(),
            x: 0.5,
            y: 0.2,
            w: 0.1,
            h: 0.03,
            s: 0.95,
        };
        let snap = w.to_snapshot();
        assert_eq!(snap.text, "我的联赛");
        assert!((snap.x - 0.5).abs() < 1e-6);
    }

    #[test]
    fn push_log_is_bounded_and_terminates() {
        // 守两件事：
        // 1. 不能自我递归（第 32 轮我引入过这个 bug，导致栈溢出）
        // 2. 必须有上限（否则长挂机时 sidecar 的 log 事件会无限累积）
        let mut c = VisionClient::new();
        for i in 0..500 {
            c.push_log(format!("line {i}"));
        }
        assert_eq!(c.log.len(), 120, "日志应保持在上限内，实际 {}", c.log.len());
        assert_eq!(c.log.last().map(|s| s.as_str()), Some("line 499"), "应保留最新的");
        assert_eq!(c.log.first().map(|s| s.as_str()), Some("line 380"), "最旧的应被丢弃");
    }

    #[test]
    fn push_log_under_limit_keeps_all() {
        let mut c = VisionClient::new();
        for i in 0..10 {
            c.push_log(format!("l{i}"));
        }
        assert_eq!(c.log.len(), 10, "未超上限时不该丢");
    }

    #[test]
    fn empty_words_make_empty_snapshot() {
        let snap = to_snapshot(&[]);
        assert!(snap.words.is_empty());
    }

    #[test]
    fn parses_ocr_response() {
        let json = r#"{"ev":"ocr","id":1,"words":[{"t":"继续","x":0.5,"y":0.8,"w":0.1,"h":0.03,"s":0.9}]}"#;
        let msg: VisionMsg = serde_json::from_str(json).unwrap();
        assert_eq!(msg.ev.as_deref(), Some("ocr"));
        assert_eq!(msg.id, Some(1));
        assert_eq!(msg.words.unwrap()[0].t, "继续");
    }

    #[test]
    fn parses_ready_event() {
        let json = r#"{"ev":"ready","pid":1234,"version":"0.1.0"}"#;
        let msg: VisionMsg = serde_json::from_str(json).unwrap();
        assert_eq!(msg.ev.as_deref(), Some("ready"));
        assert_eq!(msg.version.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn parses_error_event() {
        let json = r#"{"ev":"error","error":"模型文件缺失"}"#;
        let msg: VisionMsg = serde_json::from_str(json).unwrap();
        assert_eq!(msg.error.as_deref(), Some("模型文件缺失"));
    }

    #[test]
    fn unknown_fields_ignored() {
        // 未来 vision-svc 加字段时不能炸
        let json = r#"{"ev":"ocr","id":2,"words":[],"newField":123}"#;
        assert!(serde_json::from_str::<VisionMsg>(json).is_ok());
    }

    #[test]
    fn not_ready_returns_empty() {
        let mut c = VisionClient::new();
        assert!(!c.is_ready());
        assert!(c.ocr().is_empty(), "未就绪时不该阻塞也不该返回词");
    }

    #[test]
    fn submit_is_rejected_when_not_ready() {
        // 异步路径的第一条守则：没就绪不能发。发了 sidecar 也不在，
        // 只会让 `pending` 挂住，之后每帧都白等。
        let mut c = VisionClient::new();
        assert!(!c.submit_ocr());
        assert!(!c.ocr_in_flight());
    }

    #[test]
    fn drain_is_none_when_nothing_in_flight() {
        let mut c = VisionClient::new();
        assert!(c.drain_ocr().is_none(), "没有在飞请求时必须立刻返回 None");
    }
}
