//! XInput 进程内代理后端（写入端）。对应 C# `Core/Input/ProxyPad.cs` + `SharedPadWriter.cs`。
//!
//! ## 它解决什么问题
//!
//! ViGEm 要装驱动、要抢 XInput 槽位、要把真实手柄禁掉。这条路在「游戏以管理员跑、
//! 控制台普通权限」时还会因为 SetupAPI 二次失败。而进程内代理什么都不创建设备：
//! 本模块只往一块共享内存里写「当前手柄状态」，真正的「变成玩家 1」发生在目标游戏
//! 进程里（游戏目录下的 `xinput1_3.dll`，见 `tools/xinput-proxy`）。
//!
//! ## ABI 必须与 C 侧逐字节一致
//!
//! 唯一权威定义是 `tools/xinput-proxy/pad_shared.h`（`sizeof(PadSharedV1) == 104`）。
//! 这里所有偏移都写成常量，**不许**用 `#[repr(C)]` 结构体去"自然对齐"——
//! C 侧是 `#pragma pack(push,1)`，Rust 默认对齐会在 i64 前插填充，差一个字节就读到垃圾。
//!
//! ## 为什么用 seqlock 而不是临界区
//!
//! 读侧是游戏的每一次 XInput 轮询（每秒上百次），不能阻塞、不能锁。seqlock 让写侧
//! 把 `seq` 置奇数 → 写 16 字节状态 → 置偶数；读侧只需「读 seq、抄状态、再读 seq，
//! 两次相同才算有效」。写侧永远不等待，读侧最多重试一次。
//!
//! ## 失效兜底
//!
//! 代理侧三连带条件（`ACTIVE` 位 + `targetMask` 命中 + 心跳新鲜）任一不满足就完全透传。
//! 所以本进程崩了以后，游戏最多 1.5 秒就回到真实手柄，不会卡着一个按住不放的键。

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{compiler_fence, fence, AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// 进程内共享内存写侧互斥锁：串行化 `ProxyPad` 正常写入与退出兜底 `clear_takeover`，
/// 防止极端超时场景下两个写者并发交错修改 `seq` 与状态载荷。
static SHM_WRITE_LOCK: Mutex<()> = Mutex::new(());

use crate::{Button, PadBackend};

// ── ABI 常量（逐条对应 pad_shared.h，改一处就必须同步 C 侧）─────────────────

/// `sizeof(PadSharedV1)`。
pub const STRUCT_SIZE: usize = 104;
/// `PAD_SHM_MAGIC`（'EPAD'）。
pub const MAGIC: u32 = 0x4441_5045;
/// `PAD_SHM_VERSION`。
pub const VERSION: u32 = 1;

const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_SIZE: usize = 8;
const OFF_SEQ: usize = 12;
const OFF_HEARTBEAT: usize = 20;
const OFF_WRITER_PID: usize = 28;
const OFF_FLAGS: usize = 32;
const OFF_TARGET_MASK: usize = 36;
const OFF_BUTTONS: usize = 40;
const OFF_LT: usize = 42;
const OFF_RT: usize = 43;
const OFF_LX: usize = 44;
const OFF_LY: usize = 46;
const OFF_RX: usize = 48;
const OFF_RY: usize = 50;
const OFF_PROXY_SEEN: usize = 52;
const OFF_PROXY_PID: usize = 60;
const OFF_PROXY_CALLS: usize = 64;
const OFF_PROXY_FLAGS: usize = 68;

/// 代理回写诊断快照（只读，供超时日志排查）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProxyDiag {
    pub seen_ms: i64,
    pub pid: u32,
    pub calls: u32,
    pub flags: u32,
}

/// `PAD_FLAG_ACTIVE`：接管开关。
pub const FLAG_ACTIVE: u32 = 0x0001;
/// `PAD_FLAG_READY`。
pub const FLAG_READY: u32 = 0x0002;
/// `PAD_FLAG_PANIC`：全松手（交还时置位，避免游戏里卡着半按下的键）。
pub const FLAG_PANIC: u32 = 0x0004;

/// `PAD_TARGET_GLOBAL`：国际服 `eFootball.exe`。
pub const TARGET_GLOBAL: u32 = 0x0001;
/// `PAD_TARGET_CN`：国服 `eFootballOnline.exe`。
pub const TARGET_CN: u32 = 0x0002;

/// 默认共享内存名（与 `bot_sys::proxy::SHARED_NAME` 一致）。
pub const DEFAULT_SHM_NAME: &str = "Local\\EfootballBot.Pad.v1";

/// 心跳周期。必须远小于 C 侧 `PAD_HEARTBEAT_TIMEOUT_MS`（1500）。
const HEARTBEAT_MS: u64 = 200;

// ── Win32 最小绑定（只这里用，不值得为它拉一整个 windows crate）──────────────

#[cfg(windows)]
mod win {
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
        pub fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> isize;
        pub fn CloseHandle(h: isize) -> i32;
        pub fn GetTickCount64() -> u64;
        pub fn GetCurrentProcessId() -> u32;
    }

    pub const PAGE_READWRITE: u32 = 0x04;
    pub const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
    pub const INVALID_HANDLE_VALUE: isize = -1;
}

/// 写侧视图：一块 104 字节的映射地址。
struct Mapping {
    handle: isize,
    base: *mut u8,
}

// 指针本身不 Send，但这块内存的生命周期由 Mapping 独占持有，
// 且所有写操作都经 `&mut self`（ProxyPad 整体随引擎挪到后台线程）。
unsafe impl Send for Mapping {}

impl Mapping {
    fn create(name: &str) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let wide: Vec<u16> = OsStr::new(name)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                win::CreateFileMappingW(
                    win::INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    win::PAGE_READWRITE,
                    0,
                    STRUCT_SIZE as u32,
                    wide.as_ptr(),
                )
            };
            if handle == 0 {
                return Err(format!(
                    "创建共享内存 {name} 失败（GetLastError={}）",
                    std::io::Error::last_os_error()
                ));
            }
            let base = unsafe {
                win::MapViewOfFile(handle, win::FILE_MAP_ALL_ACCESS, 0, 0, STRUCT_SIZE)
            } as *mut u8;
            if base.is_null() {
                unsafe {
                    win::CloseHandle(handle);
                }
                return Err(format!(
                    "映射共享内存 {name} 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self { handle, base })
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Err("XInput 代理只在 Windows 上可用".into())
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            win::UnmapViewOfFile(self.base as *const std::ffi::c_void);
            win::CloseHandle(self.handle);
        }
    }
}

fn now_ms() -> u64 {
    #[cfg(windows)]
    unsafe {
        win::GetTickCount64()
    }
    #[cfg(not(windows))]
    0
}

fn current_pid() -> u32 {
    #[cfg(windows)]
    unsafe {
        win::GetCurrentProcessId()
    }
    #[cfg(not(windows))]
    0
}

/// 未对齐 `i64` 安全写入（`PadSharedV1` 是 `#pragma pack(push, 1)`，
/// `OFF_SEQ=12` / `OFF_HEARTBEAT=20` / `OFF_PROXY_SEEN=52` 仅 4 字节对齐，
/// 直接用 `write_volatile::<i64>` 在 Rust 中属于对齐 UB）。
#[inline]
unsafe fn write_i64_unaligned(ptr: *mut u8, v: i64) {
    compiler_fence(Ordering::SeqCst);
    std::ptr::write_unaligned(ptr as *mut i64, v);
    compiler_fence(Ordering::SeqCst);
}

#[inline]
unsafe fn read_i64_unaligned(ptr: *const u8) -> i64 {
    compiler_fence(Ordering::SeqCst);
    let v = std::ptr::read_unaligned(ptr as *const i64);
    compiler_fence(Ordering::SeqCst);
    v
}

/// XInput 进程内代理后端。
pub struct ProxyPad {
    map: Mapping,
    /// 当前按下的键位掩码（`PadButton` 位定义，与 C 侧 `PAD_BTN_*` 一致）。
    buttons: u16,
    lt: u8,
    rt: u8,
    lx: i16,
    ly: i16,
    rx: i16,
    ry: i16,
    seq: i64,
    /// 心跳线程的退出旗标。
    stop: Arc<AtomicBool>,
    /// 心跳线程句柄（Drop 时 join，保证不会在映射释放后还写内存）。
    beat: Option<thread::JoinHandle<()>>,
    /// 本次 `connect` 置 ACTIVE 前的 `GetTickCount64()` 与代理回写快照，用于排除上一会话同刻度残留。
    connect_ms: u64,
    connect_diag: ProxyDiag,
    connected: bool,
}

impl ProxyPad {
    /// 连接（创建/复用共享内存）并把目标掩码设为 `target_mask`，随后**直接接管**。
    ///
    /// `target_mask` 取 [`TARGET_GLOBAL`] / [`TARGET_CN`]：代理侧用 ini 的
    /// `TargetProcess` 已经过滤了一次，这里再对一次是防止玩家同时开两个服。
    ///
    /// ## 为什么要在这里就把 ACTIVE 置上
    ///
    /// 正式版 `ProxyPad.Connect()` 就是 `ResetAll(); SetActive(true);`——「连上」
    /// 与「接管」是同一件事。早先本实现把置位留给调用方，结果出现了两种漏：
    /// ① 调用方忘了置位 → 共享内存里状态写得很正常（`buttons` 一直在变），
    /// 但代理侧看到 `ACTIVE == 0` 就一直透传，表现为「日志说按了键、游戏毫无反应」，
    /// 而且 `proxySeen` 还是新鲜的（代理确实在读），排查会往 DLL 投放那条线跑偏；
    /// ② 大量测试/selftest 路径直接 `connect()` 后发键，压根没有置位那一步。
    /// 先 `reset_all()` 再置位，保证接管瞬间不会有上一次残留的键被带进游戏。
    pub fn connect(target_mask: u32) -> Result<Self, String> {
        let map = Mapping::create(DEFAULT_SHM_NAME)?;
        let mut pad = Self {
            map,
            buttons: 0,
            lt: 0,
            rt: 0,
            lx: 0,
            ly: 0,
            rx: 0,
            ry: 0,
            seq: 0,
            stop: Arc::new(AtomicBool::new(false)),
            beat: None,
            connect_ms: 0,
            connect_diag: ProxyDiag::default(),
            connected: false,
        };

        // 头部：magic/version/size/owner 先写死，代理侧靠它判断这块内存是不是自己人。
        pad.write_u32(OFF_MAGIC, MAGIC);
        pad.write_u32(OFF_VERSION, VERSION);
        pad.write_u32(OFF_SIZE, STRUCT_SIZE as u32);
        pad.write_u32(OFF_WRITER_PID, current_pid());
        // 先清状态、清 PANIC、写入首帧心跳并拉起心跳线程，最后再置 ACTIVE：
        // 若心跳线程创建失败提前返回 Err，共享内存中不会残留 ACTIVE 位。
        pad.write_u32(OFF_FLAGS, 0);
        pad.write_u32(OFF_TARGET_MASK, target_mask);
        pad.reset_all();
        pad.write_i64(OFF_HEARTBEAT, now_ms() as i64);

        // 心跳：代理侧 `heartbeatMs` 超过 1500ms 没更新就完全透传。
        let stop = pad.stop.clone();
        let base = pad.map.base as usize;
        pad.beat = Some(thread::Builder::new()
            .name("pad-heartbeat".into())
            .spawn(move || {
                let base = base as *mut u8;
                while !stop.load(Ordering::Relaxed) {
                    unsafe {
                        write_i64_unaligned(base.add(OFF_HEARTBEAT), now_ms() as i64);
                    }
                    thread::sleep(Duration::from_millis(HEARTBEAT_MS));
                }
            })
            .map_err(|e| format!("启动心跳线程失败：{e}"))?);

        pad.connect_diag = pad.proxy_diag();
        pad.connect_ms = now_ms();
        pad.set_active(true, false);
        pad.connected = true;
        Ok(pad)
    }

    fn write_u32(&mut self, off: usize, v: u32) {
        unsafe {
            std::ptr::write_volatile(self.map.base.add(off) as *mut u32, v);
        }
    }

    fn read_u32(&self, off: usize) -> u32 {
        unsafe { std::ptr::read_volatile(self.map.base.add(off) as *const u32) }
    }

    fn write_i64(&mut self, off: usize, v: i64) {
        unsafe {
            write_i64_unaligned(self.map.base.add(off), v);
        }
    }

    /// 一次完整状态发布：seq 奇数 → 写 16 字节状态 → seq 偶数。
    ///
    /// 16 字节是 `buttons(2) + lt(1) + rt(1) + lx/ly/rx/ry(8)` 加上两侧对齐，
    /// 与 C# `Publish()` 完全一致；读侧只校验 seq，不关心里面几个字节。
    fn publish(&mut self) {
        let _guard = SHM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.seq = self.seq.wrapping_add(1);
        self.write_i64(OFF_SEQ, self.seq); // odd: 写在中
        fence(Ordering::Release);
        unsafe {
            let b = self.map.base;
            std::ptr::write_volatile(b.add(OFF_BUTTONS) as *mut u16, self.buttons);
            std::ptr::write_volatile(b.add(OFF_LT), self.lt);
            std::ptr::write_volatile(b.add(OFF_RT), self.rt);
            std::ptr::write_volatile(b.add(OFF_LX) as *mut i16, self.lx);
            std::ptr::write_volatile(b.add(OFF_LY) as *mut i16, self.ly);
            std::ptr::write_volatile(b.add(OFF_RX) as *mut i16, self.rx);
            std::ptr::write_volatile(b.add(OFF_RY) as *mut i16, self.ry);
        }
        fence(Ordering::Release);
        self.seq = self.seq.wrapping_add(1);
        self.write_i64(OFF_SEQ, self.seq); // even: 稳定
    }

    /// 接管开关。`panic == true` 时同时置 PANIC 位（代理侧立即全松手）。
    pub fn set_active(&mut self, active: bool, panic: bool) {
        let _guard = SHM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.read_u32(OFF_FLAGS);
        if active {
            f |= FLAG_ACTIVE;
        } else {
            f &= !FLAG_ACTIVE;
        }
        if panic {
            f |= FLAG_PANIC;
        } else {
            f &= !FLAG_PANIC;
        }
        self.write_u32(OFF_FLAGS, f);
    }

    /// 读取共享内存中代理侧回写的诊断字段（未对齐 `i64` 走 `read_unaligned`）。
    pub fn proxy_diag(&self) -> ProxyDiag {
        unsafe {
            ProxyDiag {
                seen_ms: read_i64_unaligned(self.map.base.add(OFF_PROXY_SEEN)),
                pid: std::ptr::read_volatile(self.map.base.add(OFF_PROXY_PID) as *const u32),
                calls: std::ptr::read_volatile(self.map.base.add(OFF_PROXY_CALLS) as *const u32),
                flags: std::ptr::read_volatile(self.map.base.add(OFF_PROXY_FLAGS) as *const u32),
            }
        }
    }

    /// 判断 `seen_ms` 是否既不早于 `min_ms`、也不晚于 `now`（排除未来时间戳），且在 `within_ms` 窗口内新鲜。
    fn seen_fresh_since(seen_ms: i64, min_ms: u64, now: u64, within_ms: u64) -> bool {
        if seen_ms <= 0 {
            return false;
        }
        let seen = seen_ms as u64;
        seen >= min_ms && seen <= now && now - seen <= within_ms
    }

    fn seen_updated_since(diag: ProxyDiag, prev: ProxyDiag, min_ms: u64, now: u64, within_ms: u64) -> bool {
        (diag.seen_ms != prev.seen_ms || diag.calls != prev.calls)
            && Self::seen_fresh_since(diag.seen_ms, min_ms, now, within_ms)
    }

    /// 代理是否真的在读我们的状态（`proxySeenMs` 新鲜即视为加载成功）。
    ///
    /// 返回 false 通常意味着：DLL 没投进游戏目录、被 Steam 文件校验覆盖、
    /// 或游戏启动得比投放早（DLL 已加载成旧版本）。
    pub fn proxy_seen(&self, within_ms: u64) -> bool {
        Self::seen_fresh_since(self.proxy_diag().seen_ms, 0, now_ms(), within_ms)
    }

    /// 代理是否在 `min_ms` 之后（本次连接建立后）真的回写过新鲜心跳。
    pub fn proxy_seen_since(&self, min_ms: u64, within_ms: u64) -> bool {
        Self::seen_fresh_since(self.proxy_diag().seen_ms, min_ms, now_ms(), within_ms)
    }

    /// 等游戏真的在本次连接后新回写一次状态。超时返回 false。
    pub fn wait_for_proxy(&self, timeout_ms: u64) -> bool {
        let deadline = now_ms() + timeout_ms;
        while now_ms() < deadline {
            if Self::seen_updated_since(self.proxy_diag(), self.connect_diag, self.connect_ms, now_ms(), 3000) {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Self::seen_updated_since(self.proxy_diag(), self.connect_diag, self.connect_ms, now_ms(), 3000)
    }

    /// 松开全部键与摇杆（不动 ACTIVE 位）。
    pub fn reset_all(&mut self) {
        self.buttons = 0;
        self.lt = 0;
        self.rt = 0;
        self.lx = 0;
        self.ly = 0;
        self.rx = 0;
        self.ry = 0;
        self.publish();
    }

    /// 交还 slot0（正式版 `ProxyPad.Disconnect()`）。
    ///
    /// 顺序不能反：**先 PANIC 全松手，再撤 ACTIVE**。
    /// 如果先撤 ACTIVE，代理侧会立刻切回透传，读到的却是我们最后一帧里那几个
    /// 「还按着」的位——真实手柄没有那些键，但游戏已经把它们当成当前状态吃进去了，
    /// 表现为交还后角色自己往一个方向跑、或者菜单里有一项卡在选中态。
    ///
    /// 幂等：重复调用只是再清一次位。
    pub fn release(&mut self) {
        if !self.connected {
            return;
        }
        // 先发布全零按键状态，再置 PANIC 并撤 ACTIVE，保证代理侧交还瞬间不会读到残留按键。
        self.reset_all();
        self.set_active(false, true);
        self.connected = false;
    }

    fn set(&mut self, button: Button, pressed: bool) {
        // 位定义照抄 C# `PadButton`：扳机是模拟量、左摇杆是 LY 满偏，都不进位掩码。
        match button {
            Button::RT => self.rt = if pressed { 255 } else { 0 },
            Button::LeftStick => self.ly = if pressed { 32767 } else { 0 },
            other => {
                if let Some(bit) = other.bit() {
                    self.toggle_bit(bit, pressed);
                }
            }
        }
    }

    fn toggle_bit(&mut self, bit: u16, pressed: bool) {
        if pressed {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
    }
}

impl Drop for ProxyPad {
    fn drop(&mut self) {
        // 顺序：先 PANIC + 全松手并撤 ACTIVE，再停心跳，最后才让 Mapping 释放。
        // 反过来的话会有一帧「心跳还在跳、状态却是旧按键」，游戏里会看到键卡住。
        self.release();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.beat.take() {
            let _ = h.join();
        }
    }
}

/// 从**任意**地方把共享内存里的接管状态清干净（不需要持有 `ProxyPad`）。
///
/// ## 为什么需要这个「外部版」
///
/// [`ProxyPad::drop`] 只在**正常析构**时跑。下面这些路径一行 `Drop` 都没有：
///
/// - 界面被任务管理器结束 / `TerminateProcess`；
/// - panic 走到 `std::process::abort`（本仓库 release 不 abort，但库代码可能）；
/// - `shutdown_and_exit` 里那个 `sleep(1500ms)` 之后直接 `exit(0)`；
/// - 引擎线程已经断开、`RealIo` 已被丢弃，用户随后才关界面。
///
/// 这些情况下共享内存会留着 `PAD_FLAG_ACTIVE` 上一帧的按键，用户重开程序前
/// 看 `shm2.ps1` 会以为「软件没开但还在接管」。C 侧靠 1500ms 心跳超时透传，
/// 所以实际不会卡键，但**状态该清就清**：留着它就是下次排查的假线索。
///
/// 这里做的事：开映射（不存在就直接返回，不创建）→ 清按键 → 置 `PANIC`
/// → 清 `ACTIVE` → 把心跳写到当前时刻（让 C 侧看到一次新鲜状态再放手）。
/// 全部用 `write_volatile`，与写侧一致。
pub fn clear_takeover(name: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let handle = win::OpenFileMappingW(win::FILE_MAP_ALL_ACCESS, 0, wide.as_ptr());
            if handle == 0 {
                // 内存块不存在 = 从来没接管过，或已经随最后一份引用销毁。无需清理。
                return Ok(());
            }
            let base =
                win::MapViewOfFile(handle, win::FILE_MAP_ALL_ACCESS, 0, 0, STRUCT_SIZE) as *mut u8;
            if base.is_null() {
                win::CloseHandle(handle);
                return Err(format!(
                    "映射共享内存 {name} 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }

            let _guard = SHM_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let read_u32 = |off: usize| std::ptr::read_volatile(base.add(off) as *const u32);
            // 只处理自己人（magic/version 对上），避免误伤别的程序的同名映射。
            if read_u32(OFF_MAGIC) == MAGIC && read_u32(OFF_VERSION) == VERSION {
                // 严格按 seqlock 顺序：seq 置奇数 → Release 栅栏 → 写全零状态 → Release 栅栏 → seq 置偶数。
                let seq = read_i64_unaligned(base.add(OFF_SEQ));
                let odd_seq = if (seq & 1) == 0 {
                    seq.wrapping_add(1)
                } else {
                    seq.wrapping_add(2)
                };
                write_i64_unaligned(base.add(OFF_SEQ), odd_seq);
                fence(Ordering::Release);
                std::ptr::write_volatile(base.add(OFF_BUTTONS) as *mut u16, 0u16);
                std::ptr::write_volatile(base.add(OFF_LT), 0u8);
                std::ptr::write_volatile(base.add(OFF_RT), 0u8);
                std::ptr::write_volatile(base.add(OFF_LX) as *mut i16, 0i16);
                std::ptr::write_volatile(base.add(OFF_LY) as *mut i16, 0i16);
                std::ptr::write_volatile(base.add(OFF_RX) as *mut i16, 0i16);
                std::ptr::write_volatile(base.add(OFF_RY) as *mut i16, 0i16);
                fence(Ordering::Release);
                write_i64_unaligned(base.add(OFF_SEQ), odd_seq.wrapping_add(1));
                write_i64_unaligned(base.add(OFF_HEARTBEAT), now_ms() as i64);
                let flags = read_u32(OFF_FLAGS) | FLAG_PANIC;
                std::ptr::write_volatile(base.add(OFF_FLAGS) as *mut u32, flags & !FLAG_ACTIVE);
            }
            win::UnmapViewOfFile(base as *const std::ffi::c_void);
            win::CloseHandle(handle);
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Ok(())
    }
}

/// 用默认名清理接管状态（`clear_takeover(DEFAULT_SHM_NAME)`）。
pub fn clear_takeover_default() -> Result<(), String> {
    clear_takeover(DEFAULT_SHM_NAME)
}

impl PadBackend for ProxyPad {
    fn tap(&mut self, button: Button, hold_ms: u32) -> Result<(), String> {
        if !self.connected {
            return Err("代理手柄未接管".into());
        }
        self.set(button, true);
        self.publish();
        thread::sleep(Duration::from_millis(hold_ms as u64));
        self.set(button, false);
        self.publish();
        Ok(())
    }

    /// 右摇杆拨动。对应正式版 `Pad.RsFlick(dir)`。
    ///
    /// 共享内存里 `OFF_RX`/`OFF_RY` 本来就是给右摇杆留的（`i16`，与 XInput
    /// 同量纲），所以这里只是写两个字段再推一帧，不需要改 ABI。
    /// 归零那一步是必须的：漏了之后游戏里右侧面板会连续切换。
    fn flick_right_stick(
        &mut self,
        dir: crate::RightStickDir,
        hold_ms: u32,
    ) -> Result<(), String> {
        if !self.connected {
            return Err("代理手柄未接管".into());
        }
        let (x, y) = dir.xy();
        self.rx = x;
        self.ry = y;
        self.publish();
        thread::sleep(Duration::from_millis(hold_ms as u64));
        self.rx = 0;
        self.ry = 0;
        self.publish();
        Ok(())
    }

    fn name(&self) -> &'static str {
        "XInputProxy"
    }

    /// 松开所有键并把全零状态推给代理，**但不撤 ACTIVE**。
    ///
    /// 为什么不能直接调 `release()`：那会连接管一起交还，作息休息结束后
    /// 还得重新 `connect` 一次；休息只是「暂时不动」，不是「不玩了」。
    fn reset(&mut self) -> Result<(), String> {
        self.reset_all();
        Ok(())
    }

    fn is_real(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_offsets_match_pad_shared_h() {
        // 这些数字来自 tools/xinput-proxy/pad_shared.h 的字段顺序，
        // 任何一处改动都必须同步 C 侧，否则代理读到的是错位数据。
        assert_eq!(STRUCT_SIZE, 104);
        assert_eq!((OFF_MAGIC, OFF_VERSION, OFF_SIZE, OFF_SEQ), (0, 4, 8, 12));
        assert_eq!((OFF_HEARTBEAT, OFF_WRITER_PID, OFF_FLAGS, OFF_TARGET_MASK), (20, 28, 32, 36));
        assert_eq!((OFF_BUTTONS, OFF_LT, OFF_RT), (40, 42, 43));
        assert_eq!((OFF_LX, OFF_LY, OFF_RX, OFF_RY), (44, 46, 48, 50));
        assert_eq!((OFF_PROXY_SEEN, 60usize, 64usize, 68usize), (52, 60, 64, 68));
    }

    #[test]
    fn button_bits_match_csharp_pad_button() {
        assert_eq!(MAGIC, 0x4441_5045);
        assert_eq!((FLAG_ACTIVE, FLAG_READY, FLAG_PANIC), (1, 2, 4));
        assert_eq!((TARGET_GLOBAL, TARGET_CN), (1, 2));
    }

    #[test]
    fn default_name_is_local_session_scoped() {
        // Local\ 前缀是刻意的：跨会话共享会让另一个用户的游戏也读到我们的键。
        assert!(DEFAULT_SHM_NAME.starts_with("Local\\"));
    }

    #[test]
    fn seen_fresh_since_rejects_stale_previous_session_timestamp() {
        assert!(!ProxyPad::seen_fresh_since(0, 1000, 1200, 3000));
        assert!(!ProxyPad::seen_fresh_since(999, 1000, 1200, 3000));
        assert!(!ProxyPad::seen_fresh_since(1201, 1000, 1200, 3000)); // 未来时间戳
        assert!(ProxyPad::seen_fresh_since(1000, 1000, 1200, 3000));
        assert!(ProxyPad::seen_fresh_since(1100, 1000, 4100, 3000));
        assert!(!ProxyPad::seen_fresh_since(1100, 1000, 4101, 3000));

        // 同一 GetTickCount64 刻度下，若 seen_ms 与 calls 均未变化则仍判为旧会话残留
        let prev = ProxyDiag { seen_ms: 1000, pid: 10, calls: 42, flags: 1 };
        assert!(!ProxyPad::seen_updated_since(prev, prev, 1000, 1000, 3000));
        let updated_calls = ProxyDiag { seen_ms: 1000, pid: 10, calls: 43, flags: 1 };
        assert!(ProxyPad::seen_updated_since(updated_calls, prev, 1000, 1000, 3000));
        let updated_seen = ProxyDiag { seen_ms: 1005, pid: 10, calls: 42, flags: 1 };
        assert!(ProxyPad::seen_updated_since(updated_seen, prev, 1000, 1010, 3000));
    }
}
