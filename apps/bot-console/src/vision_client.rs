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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bot_ipc::PipeClient;

// ── 共享内存上传帧环（与 vision-svc/src/shm.rs FrameRing ABI 逐字节一致）────
const RING_MAGIC: u32 = 0x5649_534E; // "VISN"
const RING_VERSION: u32 = 1;
const RING_HEADER_BYTES: usize = 64;
const RING_OFF_WIDTH: usize = 8;
const RING_OFF_HEIGHT: usize = 12;
const RING_OFF_STRIDE: usize = 16;
const RING_OFF_SLOTS: usize = 20;
const RING_OFF_SLOT_BYTES: usize = 24;
const RING_OFF_FLAGS: usize = 28;
const RING_OFF_SEQ: usize = 32;
const RING_OFF_TS: usize = 40;
const RING_OFF_CAPTURES: usize = 48;
/// 单槽容量：覆盖 720p / 1080p / 1440p（2560×1440×4 ≈ 14.06 MB；仅写入的页占物理内存）。
const UPLOAD_SLOT_BYTES: usize = 2560 * 1440 * 4;

#[cfg(windows)]
mod shm_win {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateFileMappingW(
            file: isize,
            attrs: *const std::ffi::c_void,
            protect: u32,
            high: u32,
            low: u32,
            name: *const u16,
        ) -> isize;
        pub fn MapViewOfFile(
            mapping: isize,
            access: u32,
            high: u32,
            low: u32,
            bytes: usize,
        ) -> *mut std::ffi::c_void;
        pub fn UnmapViewOfFile(base: *const std::ffi::c_void) -> i32;
        pub fn CloseHandle(h: isize) -> i32;
    }
    pub const PAGE_READWRITE: u32 = 0x04;
    pub const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
    pub const INVALID_HANDLE_VALUE: isize = -1;
}

/// 主进程 → `vision-svc` 的无锁双缓冲共享内存帧环。
///
/// 由 `RealIo` 把已经抓好的单路 WGC 帧直接写入共享内存，再发 `ocr/detect { up_seq }`，
/// 从而**完全不启动 `vision-svc` 内部的捕获线程与第二路 WGC/D3D11 设备**。
struct UploadRing {
    #[cfg(windows)]
    handle: isize,
    base: *mut u8,
    slots: u32,
    slot_bytes: usize,
    captures: u64,
}

unsafe impl Send for UploadRing {}

impl UploadRing {
    fn create(name: &str, slot_bytes: usize, slots: u32) -> Result<Self, String> {
        #[cfg(windows)]
        {
            use std::ffi::OsStr;
            use std::os::windows::ffi::OsStrExt;
            let total = RING_HEADER_BYTES + slot_bytes * (slots as usize);
            let wide: Vec<u16> = OsStr::new(name)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                shm_win::CreateFileMappingW(
                    shm_win::INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    shm_win::PAGE_READWRITE,
                    (total as u64 >> 32) as u32,
                    (total as u64 & 0xFFFF_FFFF) as u32,
                    wide.as_ptr(),
                )
            };
            if handle == 0 {
                return Err(format!(
                    "CreateFileMappingW({name}) 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            let base = unsafe {
                shm_win::MapViewOfFile(handle, shm_win::FILE_MAP_ALL_ACCESS, 0, 0, total)
            } as *mut u8;
            if base.is_null() {
                unsafe {
                    shm_win::CloseHandle(handle);
                }
                return Err(format!(
                    "MapViewOfFile({name}) 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            unsafe {
                std::ptr::write_volatile(base.add(0) as *mut u32, RING_MAGIC);
                std::ptr::write_volatile(base.add(4) as *mut u32, RING_VERSION);
                std::ptr::write_volatile(base.add(RING_OFF_SLOTS) as *mut u32, slots);
                std::ptr::write_volatile(
                    base.add(RING_OFF_SLOT_BYTES) as *mut u32,
                    slot_bytes as u32,
                );
                std::ptr::write_volatile(base.add(RING_OFF_FLAGS) as *mut u32, 1);
                (&*(base.add(RING_OFF_SEQ) as *const AtomicU64)).store(0, Ordering::Release);
            }
            Ok(Self {
                handle,
                base,
                slots,
                slot_bytes,
                captures: 0,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (name, slot_bytes, slots);
            Err("共享内存上传环仅支持 Windows".into())
        }
    }

    fn publish(&mut self, w: u32, h: u32, bgra: &[u8]) -> Option<u64> {
        let stride = w.checked_mul(4)?;
        let need = (stride as usize).checked_mul(h as usize)?;
        if need == 0 || need > self.slot_bytes || bgra.len() < need {
            return None;
        }
        self.captures = self.captures.wrapping_add(1);
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        unsafe {
            let seq_at = &*(self.base.add(RING_OFF_SEQ) as *const AtomicU64);
            let prev = seq_at.load(Ordering::Acquire);
            let odd = if prev % 2 == 0 { prev + 1 } else { prev };
            seq_at.store(odd, Ordering::Release);

            let slot = ((odd + 1) / 2) as usize % (self.slots as usize);
            let dst = self.base.add(RING_HEADER_BYTES + slot * self.slot_bytes);
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), dst, need);

            std::ptr::write_volatile(self.base.add(RING_OFF_WIDTH) as *mut u32, w);
            std::ptr::write_volatile(self.base.add(RING_OFF_HEIGHT) as *mut u32, h);
            std::ptr::write_volatile(self.base.add(RING_OFF_STRIDE) as *mut u32, stride);
            (&*(self.base.add(RING_OFF_TS) as *const AtomicU64)).store(ts_ms, Ordering::Release);
            (&*(self.base.add(RING_OFF_CAPTURES) as *const AtomicU64))
                .store(self.captures, Ordering::Release);

            let even = odd + 1;
            seq_at.store(even, Ordering::Release);
            Some(even)
        }
    }
}

impl Drop for UploadRing {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.base.is_null() {
                shm_win::UnmapViewOfFile(self.base as *const std::ffi::c_void);
            }
            if self.handle != 0 {
                shm_win::CloseHandle(self.handle);
            }
        }
    }
}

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
    pub boxes: Option<Vec<VisionDet>>,
    #[serde(default)]
    pub w: Option<u32>,
    #[serde(default)]
    pub h: Option<u32>,
    #[serde(default)]
    pub ms: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
}

/// 一个 YOLO 检测框（坐标归一化到 0~1，对应 `classes.txt`：
/// `0=player_card, 1=btn_back, 2=btn_confirm, 3=coin_bar, 4=main_menu, 5=item_row`）。
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
pub struct VisionDet {
    pub c: i32,
    pub s: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 界面分类采用的 YOLO 最低置信度（与正式版 `MatchBrain.MinScore = 0.45f` 一致）。
pub const YOLO_MIN_SCORE: f32 = 0.45;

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
    ///
    /// **坐标口径转换（关键）**：`vision-svc`（`infer.rs:378-379`）输出的是归一化**左上角**
    /// `(x0/W, y0/H)`，而下游 `OcrSnapshotWord` / `OcrWord` / `classify.rs` / `popup.rs` 全部按
    /// **中心坐标** `(cx, cy)` 使用（如 `left() = x - w/2`、`band_luma` 以 `x, y` 为中心取采样带）。
    /// 若直接透传左上角，所有区域的 X/Y 判定都会整体向左上偏移半个词宽/词高，导致弹窗高光采样落到
    /// 按钮左侧黑底上（实机出现 `ok·推进 L50`、`确定·推进 L0` 读不出高光）及左右栏判定偏移。
    pub fn to_snapshot(&self) -> bot_engine::OcrSnapshotWord {
        bot_engine::OcrSnapshotWord {
            text: self.t.clone(),
            x: (self.x + self.w * 0.5) as f64,
            y: (self.y + self.h * 0.5) as f64,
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
    /// 当前在飞 OCR 请求的发出时刻（超时释放，防止偶发丢回包导致永久卡死）。
    pending_since: Option<Instant>,
    /// 在飞请求的原始 JSON（重发时要原样再发一遍）。
    pending_req: Option<String>,
    /// 在飞请求撞上「还没有可用帧」后已经重发过几次（防无限重发）。
    pending_retries: u32,
    /// 已经发出、还没收到回应的 YOLO 检测请求 id。
    pending_det: Option<u32>,
    /// 当前在飞 YOLO 检测请求的发出时刻（超时释放，防止 `pending_det` 永久挂死）。
    pending_det_since: Option<Instant>,
    /// 已收割但尚未被上层取走的 OCR 结果 `(词表, 宽, 高)`。
    ready_ocr: Option<(Vec<VisionWord>, u32, u32)>,
    /// 已收割但尚未被上层取走的 YOLO 结果 `(框表, 推理耗时ms)`。
    ready_det: Option<(Vec<VisionDet>, f64)>,
    /// 外部旧版 sidecar 不含 YOLO 模型时自动熔断，避免每帧刷错误日志。
    yolo_disabled: bool,
    /// 上次成功启动的参数（重启时原样复用）。
    restart_args: Option<(Option<std::path::PathBuf>, isize, i32, String)>,
    /// 已经重启过几次（超上限就彻底放弃，避免崩-重启死循环）。
    restarts: u32,
    /// 共享内存上传帧环（存在时走单路直传，不再让 vision-svc 另起 WGC 抓帧线程）。
    upload_ring: Option<UploadRing>,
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
            pending_since: None,
            pending_req: None,
            pending_retries: 0,
            pending_det: None,
            pending_det_since: None,
            ready_ocr: None,
            ready_det: None,
            yolo_disabled: false,
            restart_args: None,
            restarts: 0,
            upload_ring: None,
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

        // 优先建立共享内存上传环：由主进程 RealIo 把已抓好的单路 WGC 帧直传给 vision-svc，
        // 不再向 vision-svc 发送 `start`，从而彻底消除其内部 60fps 空转捕获线程与第二路 WGC/D3D11 设备。
        let up_name = format!("Local\\EfootballVision-up-{pipe_name}");
        let use_upload = match UploadRing::create(&up_name, UPLOAD_SLOT_BYTES, 2) {
            Ok(ring) => {
                self.upload_ring = Some(ring);
                true
            }
            Err(e) => {
                self.upload_ring = None;
                self.push_log(format!("共享内存上传环不可用（{e}），回退侧车捕获线程"));
                false
            }
        };

        // init：告诉它模型在哪、用哪个后端（直传模式附带 up 帧环名且缩小侧车空帧环尺寸）
        let init = if use_upload {
            serde_json::json!({
                "cmd": "init",
                "models": models_dir.map(|p| p.to_string_lossy().to_string()),
                "up": up_name,
                "w": 64,
                "h": 64,
            })
        } else {
            serde_json::json!({
                "cmd": "init",
                "models": models_dir.map(|p| p.to_string_lossy().to_string()),
                "backend": if hwnd == 0 { "dxgi" } else { "wgc" },
                "hwnd": hwnd,
            })
        };
        if let Err(e) = writer.send_raw(&init.to_string()) {
            self.kill();
            return self.fail(format!("发送 init 失败：{e}"));
        }

        if use_upload {
            self.push_log("视觉服务：共享内存直传模式（单路抓帧，零后台捕获线程）".into());
        } else {
            let start_req = serde_json::json!({
                "cmd": "start",
                "hwnd": hwnd,
                "fps": 4,
                "backend": if hwnd == 0 { "dxgi" } else { "wgc" },
            });
            if let Err(e) = writer.send_raw(&start_req.to_string()) {
                self.kill();
                return self.fail(format!("发送 start 失败：{e}"));
            }
            self.push_log("已启动视觉服务抓帧线程".into());
        }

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

    /// 把主进程已经抓到的 BGRA 帧写入共享内存上传环，返回本次发布序号 `up_seq`。
    pub fn upload_frame(&mut self, bgra: &[u8], w: u32, h: u32) -> Option<u64> {
        self.upload_ring.as_mut()?.publish(w, h, bgra)
    }

    /// 把一次 OCR 请求发出去，**立刻返回，不等结果**。
    pub fn submit_ocr(&mut self) -> bool {
        self.submit_ocr_seq(None)
    }

    /// 异步提交 OCR：有 `up_seq` 时让 sidecar 直接读共享内存上传帧，否则回退 `src=capture`。
    pub fn submit_ocr_seq(&mut self, up_seq: Option<u64>) -> bool {
        if !self.is_ready() {
            return false;
        }
        if let Some(since) = self.pending_since {
            if since.elapsed() > Duration::from_secs(5) {
                self.pending = None;
                self.pending_since = None;
                self.pending_req = None;
            }
        }
        if self.pending.is_some() {
            return false;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let req = match up_seq {
            Some(seq) => format!(r#"{{"cmd":"ocr","id":{id},"up_seq":{seq}}}"#),
            None => format!(r#"{{"cmd":"ocr","id":{id},"src":"capture"}}"#),
        };

        let Some(writer) = self.writer.as_mut() else {
            return false;
        };
        if writer.send_raw(&req).is_err() {
            self.state = VisionState::Failed("发送 ocr 失败".into());
            return false;
        }
        self.pending = Some(id);
        self.pending_since = Some(Instant::now());
        self.pending_req = Some(req);
        self.pending_retries = 0;
        true
    }

    /// 异步提交一次 YOLO 目标检测请求。
    pub fn submit_detect(&mut self) -> bool {
        self.submit_detect_seq(None)
    }

    /// 异步提交 YOLO：有 `up_seq` 时与 OCR 共用同一帧共享内存快照，否则回退 `src=capture`。
    pub fn submit_detect_seq(&mut self, up_seq: Option<u64>) -> bool {
        if !self.is_ready() || self.yolo_disabled {
            return false;
        }
        // 防 `pending_det` 永久挂死（2026-12-06 03:35 实机：YOLO 响应丢失后
        // `pending_det` 一直 Some，8 分钟内不再发新检测，旧框残留导致赛中反复误判弹窗）。
        if let Some(since) = self.pending_det_since {
            if since.elapsed() > Duration::from_secs(5) {
                self.pending_det = None;
                self.pending_det_since = None;
            }
        }
        if self.pending_det.is_some() {
            return false;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let req = match up_seq {
            Some(seq) => format!(r#"{{"cmd":"detect","id":{id},"up_seq":{seq}}}"#),
            None => format!(r#"{{"cmd":"detect","id":{id},"src":"capture"}}"#),
        };

        let Some(writer) = self.writer.as_mut() else {
            return false;
        };
        if writer.send_raw(&req).is_err() {
            self.state = VisionState::Failed("发送 detect 失败".into());
            return false;
        }
        self.pending_det = Some(id);
        self.pending_det_since = Some(Instant::now());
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
        self.pending_since = None;
        self.pending_req = None;
        self.pending_retries = 0;
        self.pending_det = None;
        self.pending_det_since = None;
        self.ready_ocr = None;
        self.ready_det = None;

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
            self.pending_det = None;
            self.yolo_disabled = false;
            format!("{msg} —— 已恢复")
        } else {
            format!("{msg} —— 重启失败")
        }
    }

    /// 把管道里已经到达的事件统一分发进 `ready_ocr` / `ready_det`，避免 OCR 与 YOLO
    /// 同走一条管道时互相把对方的响应吞掉。
    fn pump_pipe(&mut self) {
        if self.pending.is_none() && self.pending_det.is_none() {
            return;
        }

        // 一次最多处理 64 行，防止 sidecar 刷屏时单帧卡住。
        for _ in 0..64 {
            let Some(rd) = self.reader.as_mut() else { break };
            let Some(line) = rd.try_recv_raw_line() else { break };
            let Ok(msg) = serde_json::from_str::<VisionMsg>(&line) else {
                continue;
            };

            match msg.ev.as_deref() {
                Some("ocr") if msg.id.is_some() && msg.id == self.pending => {
                    self.ready_ocr = Some((
                        msg.words.unwrap_or_default(),
                        msg.w.unwrap_or(0),
                        msg.h.unwrap_or(0),
                    ));
                    self.pending = None;
                    self.pending_since = None;
                    self.pending_req = None;
                }
                Some("detect") if msg.id.is_some() && msg.id == self.pending_det => {
                    self.ready_det = Some((
                        msg.boxes.unwrap_or_default(),
                        msg.ms.unwrap_or(0.0),
                    ));
                    self.pending_det = None;
                    self.pending_det_since = None;
                }
                Some("log") => {
                    if let Some(t) = msg.text {
                        self.push_log(format!("[vision] {t}"));
                    }
                }
                Some("error") if msg.id.is_some() && msg.id == self.pending => {
                    let e = msg
                        .error
                        .or(msg.text)
                        .unwrap_or_else(|| "未知错误（sidecar 未给出原因）".into());
                    if e.contains("还没有可用帧") || e.contains("先 start") {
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
                            self.push_log(format!("[vision] {e}（200 次重发仍无帧，放弃本次）"));
                            self.pending = None;
                            self.pending_req = None;
                        }
                    } else {
                        self.push_log(format!("[vision] OCR 失败：{e}"));
                        self.pending = None;
                        self.pending_req = None;
                    }
                }
                Some("error") if msg.id.is_some() && msg.id == self.pending_det => {
                    let e = msg
                        .error
                        .or(msg.text)
                        .unwrap_or_else(|| "未知错误（sidecar 未给出原因）".into());
                    self.pending_det = None;
                    if e.contains("还没有可用帧") || e.contains("先 start") {
                        // 等下一轮自然重发即可
                    } else if e.contains("不存在")
                        || e.contains("加载失败")
                        || e.contains("未知命令")
                    {
                        self.yolo_disabled = true;
                        self.push_log(format!(
                            "[vision] YOLO 未启用（{e}），后续退回 OCR + 像素探针"
                        ));
                    } else {
                        self.push_log(format!("[vision] YOLO 检测失败：{e}"));
                    }
                }
                _ => {}
            }

            if self.pending.is_none() && self.pending_det.is_none() {
                break;
            }
        }
    }

    /// 非阻塞收割 OCR（含宽高）：有结果就给 `Some((词表, 宽, 高))`，还没回来给 `None`。
    pub fn drain_ocr_full(&mut self) -> Option<(Vec<VisionWord>, u32, u32)> {
        self.pump_pipe();
        self.ready_ocr.take()
    }

    /// 非阻塞收割 OCR：有结果就给 `Some(词表)`，还没回来给 `None`。
    pub fn drain_ocr(&mut self) -> Option<Vec<VisionWord>> {
        self.drain_ocr_full().map(|(words, _, _)| words)
    }

    /// 非阻塞收割 YOLO 检测框与耗时 `(boxes, ms)`。
    pub fn drain_detect(&mut self) -> Option<(Vec<VisionDet>, f64)> {
        self.pump_pipe();
        self.ready_det.take()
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
        self.upload_ring = None;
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

/// 供设置页展示「视觉服务是否已内嵌就绪」用。
///
/// 与 `VisionClient::resolve_exe()` 共用同一套查找顺序，避免界面文案与实际
/// 启动用的路径不一致（内嵌缓存 → exe 同目录 → `vision/` → 上级 → publish）。
pub fn find_vision_svc() -> Option<PathBuf> {
    VisionClient::resolve_exe()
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
    to_snapshot_sized(words, 0, 0)
}

/// 带源帧宽高的快照转换。
pub fn to_snapshot_sized(words: &[VisionWord], width: u32, height: u32) -> bot_engine::OcrSnapshot {
    bot_engine::OcrSnapshot {
        words: words.iter().map(|w| w.to_snapshot()).collect(),
        width,
        height,
    }
}

/// 把 YOLO 检测框汇总成共享分类器所需的 [`bot_engine::classify::DetCounts`]。
///
/// 类别编号严格对应 `models/yolo/classes.txt`：
/// `0=player_card, 1=btn_back, 2=btn_confirm, 3=coin_bar, 4=main_menu, 5=item_row`。
pub fn to_det_counts(boxes: &[VisionDet]) -> bot_engine::classify::DetCounts {
    let mut out = bot_engine::classify::DetCounts::default();
    for b in boxes {
        if b.s < YOLO_MIN_SCORE {
            continue;
        }
        match b.c {
            1 => out.btn_back += 1,
            2 => out.btn_confirm += 1,
            4 => out.main_menu += 1,
            5 => out.item_row += 1,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_converts_to_snapshot() {
        // vision-svc 输出左上角 (0.5, 0.2) + 宽高 (0.1, 0.03) → 快照必须转为中心 (0.55, 0.215)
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
        assert!((snap.x - 0.55).abs() < 1e-6, "x 应为中心坐标 0.55，实际 {}", snap.x);
        assert!((snap.y - 0.215).abs() < 1e-6, "y 应为中心坐标 0.215，实际 {}", snap.y);
        assert!((snap.w - 0.1).abs() < 1e-6);
        assert!((snap.h - 0.03).abs() < 1e-6);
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
        assert!(c.drain_detect().is_none(), "没有在飞检测时必须立刻返回 None");
    }

    #[test]
    fn parses_detect_response_and_counts_classes_above_min_score() {
        let json = r#"{"ev":"detect","id":7,"ms":12.4,"boxes":[
            {"c":4,"s":0.82,"x":0.5,"y":0.08,"w":0.6,"h":0.05},
            {"c":5,"s":0.60,"x":0.4,"y":0.3,"w":0.5,"h":0.1},
            {"c":5,"s":0.51,"x":0.4,"y":0.5,"w":0.5,"h":0.1},
            {"c":1,"s":0.73,"x":0.08,"y":0.92,"w":0.1,"h":0.05},
            {"c":2,"s":0.44,"x":0.8,"y":0.9,"w":0.1,"h":0.05}
        ]}"#;
        let msg: VisionMsg = serde_json::from_str(json).unwrap();
        assert_eq!(msg.ev.as_deref(), Some("detect"));
        let boxes = msg.boxes.unwrap();
        let counts = to_det_counts(&boxes);
        assert_eq!(counts.main_menu, 1);
        assert_eq!(counts.item_row, 2);
        assert_eq!(counts.btn_back, 1);
        assert_eq!(counts.btn_confirm, 0, "低于 0.45 置信度的检测框必须过滤");
    }
}
