//! 全局热键：`WH_KEYBOARD_LL` + `WH_MOUSE_LL` 低级钩子。
//!
//! 为什么不用 `RegisterHotKey`：它只能绑「修饰键 + 主键」的组合，绑不了单独一个
//! 鼠标侧键，也绑不了部分被系统占用之外的任意键。正式版 `Core/Input/SmartHotkey.cs`
//! 用的就是低级钩子，这里照同样的路子实现。
//!
//! 关键约束（踩过的坑）：
//! * 钩子必须在**装了消息循环的线程**里注册，而且回调只在该线程泵消息时被派发。
//!   所以这里自己开一条线程：注册钩子 → `PeekMessage` 泵消息 → 看到停止标志退出。
//! * 判断修饰键必须用 `GetAsyncKeyState`。`GetKeyState` 只反映调用线程的消息队列，
//!   当本程序在后台、游戏在前台时读回来恒为 0，带 Ctrl/Shift 的热键会全部失效。
//! * 键盘自动连发会让「按一次」变成「暂停 → 停止」两次动作，所以要记住当前按住的主键，
//!   松开前不重复触发；同时用 `GetAsyncKeyState` 做自愈（UAC 提权切换会丢 WM_KEYUP）。
//!
//! 本模块刻意不依赖 `windows` crate：整个 `bot-sys` 都是手写 FFI（见 `gamepath.rs` /
//! `shell.rs` / `winpos.rs`），保持一致，也让这个 crate 的依赖只剩 `sha2` + `serde_json`。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Mutex;
use std::thread::JoinHandle;

// ---- 钩子消息常量 ----
const WM_KEYDOWN: usize = 0x0100;
const WM_KEYUP: usize = 0x0101;
const WM_SYSKEYDOWN: usize = 0x0104;
const WM_SYSKEYUP: usize = 0x0105;
const WM_LBUTTONDOWN: usize = 0x0201;
const WM_RBUTTONDOWN: usize = 0x0204;
const WM_MBUTTONDOWN: usize = 0x0207;
const WM_XBUTTONDOWN: usize = 0x020B;

const WH_KEYBOARD_LL: i32 = 13;
const WH_MOUSE_LL: i32 = 14;
const PM_REMOVE: u32 = 0x0001;
/// 私有唤醒消息：让泵消息线程立刻回到循环顶部重新评估「要不要装鼠标钩子」。
const WM_APP_WAKE: u32 = 0x8001;
/// 等「输入」这一类消息：鼠标、键盘、定时器、paint 全算。
const QS_ALLINPUT: u32 = 0x04FF;

const VK_CONTROL: i32 = 0x11;
const VK_SHIFT: i32 = 0x10;
const VK_MENU: i32 = 0x12;
const VK_LWIN: i32 = 0x5B;
const VK_RWIN: i32 = 0x5C;

/// 一个热键：主键 + 修饰键位 + 是否鼠标键。
///
/// `modifiers` 位序与正式版 `HotkeyConfig.Modifiers` 一致：
/// `1 = Alt`、`2 = Ctrl`、`4 = Shift`、`8 = Win`。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct HotkeySpec {
    pub vk: i32,
    pub modifiers: i32,
    pub is_mouse: bool,
}

impl HotkeySpec {
    pub fn new(vk: i32, modifiers: i32, is_mouse: bool) -> Self {
        Self {
            vk,
            modifiers,
            is_mouse,
        }
    }

    /// 打包进 `AtomicI64` —— 钩子回调是 C ABI，拿不到 `&self`，只能用全局原子量传配置。
    fn pack(self) -> i64 {
        (self.vk as i64 & 0xFFFF)
            | ((self.modifiers as i64 & 0xFF) << 16)
            | ((self.is_mouse as i64) << 24)
    }

    fn unpack(v: i64) -> Self {
        Self {
            vk: (v & 0xFFFF) as i32,
            modifiers: ((v >> 16) & 0xFF) as i32,
            is_mouse: (v >> 24) & 1 == 1,
        }
    }
}

/// 热键回调报上来的事件。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotkeyEvent {
    /// 主热键：运行中=暂停，暂停中=彻底停止（语义由调用方决定）。
    PauseStop,
    /// 恢复热键：从暂停恢复。
    Resume,
    /// 录制模式抓到的一次按键。
    Captured(HotkeySpec),
}

// ---- 钩子回调要用的全局状态 ----
static MAIN_SPEC: AtomicI64 = AtomicI64::new(0);
static RESUME_SPEC: AtomicI64 = AtomicI64::new(0);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
/// 已按住的主键，防键盘自动连发重复触发。
static HELD_VK: AtomicI32 = AtomicI32::new(0);
static SENDER: Mutex<Option<Sender<HotkeyEvent>>> = Mutex::new(None);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// 修饰键状态机（位序同 `HotkeySpec::modifiers`）。
///
/// **为什么不用 `GetAsyncKeyState` 读修饰键**：实测注入一条裸 F10 时，
/// `GetAsyncKeyState(VK_MENU)` 却报告 Alt 为按下，导致 `mods=1` 与
/// 「无修饰键」的热键永远对不上（消息本身是 `WM_SYSKEYDOWN`，系统也认为是
/// 系统键）。自己按 KEYDOWN/KEYUP 顺序维护状态没有这种滞后与残留。
/// 代价：装钩子那一刻已经按住的修饰键看不到 —— 可接受，松手再按一次即可。
static MOD_STATE: AtomicI32 = AtomicI32::new(0);

// ---- 回调自检（诊断「低级钩子把整机鼠标拖慢」）----
//
// 低级钩子是一条**全局串行链**：链上任何一个回调慢了，整机所有鼠标/键盘事件都要
// 等它（`LowLevelHooksTimeout` 默认 5 秒，超时系统才跳过这个钩子）。所以这里必须
// 知道自己的回调到底花了多久、有多频繁。
//
// 统计口径：
// * `HOOK_CALLS` / `HOOK_NS`：回调次数与累计耗时（含 `emit` 阻塞的时间）。
// * `HOOK_MAX_US`：单次回调的最长耗时。
// 全部是 `Relaxed` 原子量，回调里不做任何分配、不加锁（`emit` 里的 `SENDER.lock()`
// 是唯一的锁，且只在命中热键时才走）。
static HOOK_CALLS: AtomicU64 = AtomicU64::new(0);
static HOOK_NS: AtomicU64 = AtomicU64::new(0);
static HOOK_MAX_US: AtomicU64 = AtomicU64::new(0);

/// 诊断开关是否打开（`HOOK_TRACE=1`）。
///
/// **只在装钩子时读一次**，缓存进原子量。原来的写法是每次鼠标回调都
/// `std::env::var_os("HOOK_TRACE")`：锁环境块 + 逐字符比较 + 分配一个 `OsString`，
/// 在有别的进程同时读环境时还会撞锁。鼠标每秒几百个事件，这个开销直接叠在
/// 全局输入链上。现在回调里只读一个原子量。
static TRACE_ON: AtomicBool = AtomicBool::new(false);

fn trace_enabled() -> bool {
    TRACE_ON.load(Ordering::Relaxed)
}

/// 叫醒泵消息线程，让它立刻回去重算「现在要不要装鼠标钩子」。
///
/// 录制鼠标热键时是按需装钩子的（见 `start` 里的注释）：录制开始/结束时都要
/// 通知这条线程，否则它正阻塞在 `MsgWaitForMultipleObjects` 上，要等 100ms 超时
/// 才醒 —— 用户点下侧键的那一刻钩子还没装上，录制就丢了。
fn wake_pump() {
    let tid = THREAD_ID.load(Ordering::Relaxed);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, WM_APP_WAKE, 0, 0);
        }
    }
}

/// 回调计时探针。`Drop` 时把这一次的耗时累加进全局统计。
struct HookTiming {
    t0: std::time::Instant,
}

impl HookTiming {
    #[inline]
    fn start() -> Self {
        Self {
            t0: std::time::Instant::now(),
        }
    }
}

impl Drop for HookTiming {
    fn drop(&mut self) {
        let us = self.t0.elapsed().as_micros() as u64;
        HOOK_CALLS.fetch_add(1, Ordering::Relaxed);
        HOOK_NS.fetch_add(us * 1000, Ordering::Relaxed);
        // 记录最大值用 CAS 循环；回调里争用极小（同一线程），基本一次就成。
        let mut cur = HOOK_MAX_US.load(Ordering::Relaxed);
        while us > cur {
            match HOOK_MAX_US.compare_exchange_weak(
                cur,
                us,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
    }
}

/// 读一次回调统计并清零（给界面「钩子健康」显示用）。
pub fn take_hook_stats() -> (u64, u64, u64) {
    (
        HOOK_CALLS.swap(0, Ordering::Relaxed),
        HOOK_NS.swap(0, Ordering::Relaxed),
        HOOK_MAX_US.swap(0, Ordering::Relaxed),
    )
}

fn emit(ev: HotkeyEvent) {
    if let Ok(guard) = SENDER.lock() {
        if let Some(tx) = guard.as_ref() {
            // 界面线程可能已经销毁（退出中），发不出去就算了 —— 绝不能 panic 在钩子里。
            let _ = tx.send(ev);
        }
    }
}

fn key_down(vk: i32) -> bool {
    (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}

/// 读当前修饰键状态（自己维护的状态机，见 `MOD_STATE` 的注释）。
fn mods_now() -> i32 {
    MOD_STATE.load(Ordering::Relaxed)
}

/// 把一次修饰键的按下/松开并入状态机。返回 `true` 表示这个键就是修饰键。
fn track_modifier(vk: i32, down: bool) -> bool {
    let bit = match vk {
        0xA0 | 0xA1 | VK_SHIFT => 4,   // 左/右 Shift（含通用 VK_SHIFT）
        0xA2 | 0xA3 | VK_CONTROL => 2, // 左/右 Ctrl
        0xA4 | 0xA5 | VK_MENU => 1,    // 左/右 Alt
        VK_LWIN | VK_RWIN => 8,
        _ => return false,
    };
    let cur = MOD_STATE.load(Ordering::Relaxed);
    MOD_STATE.store(
        if down { cur | bit } else { cur & !bit },
        Ordering::Relaxed,
    );
    true
}

fn is_modifier_vk(vk: i32) -> bool {
    matches!(
        vk,
        VK_CONTROL | VK_SHIFT | VK_MENU | VK_LWIN | VK_RWIN | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
    )
}

/// 判断一次按下是否该触发。`is_physically_down` 用来自愈丢掉的 WM_KEYUP。
pub fn should_accept_key_down(
    vk: i32,
    held: &mut i32,
    is_physically_down: impl Fn(i32) -> bool,
) -> bool {
    if is_modifier_vk(vk) {
        return false;
    }
    // 丢掉 WM_KEYUP 时（UAC 提权、窗口切换）自愈：系统说已经松开了，就清空记忆。
    if *held != 0 && !is_physically_down(*held) {
        *held = 0;
    }
    if vk == *held {
        return false;
    }
    *held = vk;
    true
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    let _t = HookTiming::start();
    // 诊断开关：`HOOK_TRACE=1` 时把每一次回调都打到 stderr。
    // 钩子「装了但收不到」是最难查的一类问题，没有这行只能靠猜。
    // 注意这里读的是缓存标志（`TRACE_ON`），不是环境变量 —— 理由见 `TRACE_ON` 注释。
    let tracing = trace_enabled();
    if tracing {
        eprintln!("[hook] code={code} msg=0x{wparam:04X} lparam={lparam:#x}");
    }
    if code >= 0 {
        // KBDLLHOOKSTRUCT 前 4 字节是 vkCode。
        let vk = unsafe { *(lparam as *const i32) };
        let is_down = wparam == WM_KEYDOWN || wparam == WM_SYSKEYDOWN;
        let is_up = wparam == WM_KEYUP || wparam == WM_SYSKEYUP;
        // 修饰键状态必须先更新，否则带 Ctrl 的热键在第一帧读到的还是旧值。
        let was_modifier = track_modifier(vk, is_down);
        if is_down && !was_modifier {
            if CAPTURING.load(Ordering::Relaxed) {
                // 录制模式下第一个非修饰键就是用户想要的键。
                CAPTURING.store(false, Ordering::Relaxed);
                emit(HotkeyEvent::Captured(HotkeySpec::new(vk, mods_now(), false)));
            } else if ENABLED.load(Ordering::Relaxed) {
                let mut held = HELD_VK.load(Ordering::Relaxed);
                let accept = should_accept_key_down(vk, &mut held, key_down);
                HELD_VK.store(held, Ordering::Relaxed);
                if accept {
                    let main = HotkeySpec::unpack(MAIN_SPEC.load(Ordering::Relaxed));
                    let resume = HotkeySpec::unpack(RESUME_SPEC.load(Ordering::Relaxed));
                    let mods = mods_now();
                    let hit_main = !main.is_mouse && main.vk == vk && main.modifiers == mods;
                    let hit_resume = !resume.is_mouse && resume.vk == vk && resume.modifiers == mods;
                    if tracing {
                        eprintln!(
                            "[hook] vk=0x{vk:02X} mods={mods} main={} resume={hit_resume}",
                            if hit_main { "MATCH" } else { "no" }
                        );
                    }
                    if hit_main {
                        emit(HotkeyEvent::PauseStop);
                    } else if hit_resume {
                        emit(HotkeyEvent::Resume);
                    }
                }
            }
        } else if is_up {
            if HELD_VK.load(Ordering::Relaxed) == vk {
                HELD_VK.store(0, Ordering::Relaxed);
            }
        }
    }
    unsafe { CallNextHookEx(0, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    let _t = HookTiming::start();
    if code >= 0 {
        // 1=左键 2=右键 4=中键 5/6=侧键（编号沿用正式版）
        let btn = match wparam {
            WM_LBUTTONDOWN => 1,
            WM_RBUTTONDOWN => 2,
            WM_MBUTTONDOWN => 4,
            WM_XBUTTONDOWN => {
                // MSLLHOOKSTRUCT.mouseData 在偏移 8，高字 = XBUTTON 编号
                let mouse_data = unsafe { *((lparam as *const u8).add(8) as *const u32) };
                if (mouse_data >> 16) == 1 {
                    5
                } else {
                    6
                }
            }
            _ => 0,
        };
        if btn != 0 && ENABLED.load(Ordering::Relaxed) && !CAPTURING.load(Ordering::Relaxed) {
            let mods = mods_now();
            let main = HotkeySpec::unpack(MAIN_SPEC.load(Ordering::Relaxed));
            let resume = HotkeySpec::unpack(RESUME_SPEC.load(Ordering::Relaxed));
            if main.is_mouse && main.vk == btn && main.modifiers == mods {
                emit(HotkeyEvent::PauseStop);
            } else if resume.is_mouse && resume.vk == btn && resume.modifiers == mods {
                emit(HotkeyEvent::Resume);
            }
        }
    }
    unsafe { CallNextHookEx(0, code, wparam, lparam) }
}

#[repr(C)]
#[derive(Default)]
struct MsgW {
    hwnd: isize,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt_x: i32,
    pt_y: i32,
    l_private: u32,
}

type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

#[link(name = "user32")]
extern "system" {
    fn SetWindowsHookExW(id_hook: i32, proc_: HookProc, hmod: isize, thread_id: u32) -> isize;
    fn UnhookWindowsHookEx(hook: isize) -> i32;
    fn CallNextHookEx(hook: isize, code: i32, wparam: usize, lparam: isize) -> isize;
    fn GetAsyncKeyState(vkey: i32) -> i16;
    fn PeekMessageW(msg: *mut MsgW, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    fn PostThreadMessageW(thread_id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn MsgWaitForMultipleObjects(
        count: u32,
        handles: *const isize,
        wait_all: i32,
        timeout_ms: u32,
        wake_mask: u32,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(name: *const u16) -> isize;
}

/// 全局热键监听器。`Drop` 时自动卸钩子并结束线程。
pub struct HotkeyListener {
    rx: Receiver<HotkeyEvent>,
    thread: Option<JoinHandle<()>>,
}

impl HotkeyListener {
    /// 装钩子。返回 `None` 表示系统拒绝了钩子（极少见，通常是权限或桌面会话问题）。
    pub fn start(main: HotkeySpec, resume: HotkeySpec) -> Option<Self> {
        MAIN_SPEC.store(main.pack(), Ordering::Relaxed);
        RESUME_SPEC.store(resume.pack(), Ordering::Relaxed);
        ENABLED.store(true, Ordering::Relaxed);
        // 环境变量只在这里读一次（回调里读它贵得离谱，见 `TRACE_ON` 注释）。
        TRACE_ON.store(std::env::var_os("HOOK_TRACE").is_some(), Ordering::Relaxed);
        CAPTURING.store(false, Ordering::Relaxed);
        HELD_VK.store(0, Ordering::Relaxed);

        let (tx, rx) = channel();
        if let Ok(mut guard) = SENDER.lock() {
            *guard = Some(tx);
        }

        let (ready_tx, ready_rx) = channel::<bool>();
        let thread = std::thread::Builder::new()
            .name("global-hotkey".into())
            .spawn(move || {
                let hmod = unsafe { GetModuleHandleW(std::ptr::null()) };
                let kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, keyboard_proc, hmod, 0) };
                // **只有热键真的是鼠标键时才装 `WH_MOUSE_LL`。**
                //
                // 低级鼠标钩子是一条全局串行链：装了就意味整机每一个鼠标事件
                // （移动、滚轮、每一次点击）都要先进本进程的回调、等它返回，系统才继续
                // 往下派发。`LowLevelHooksTimeout` 默认 5 秒 —— 回调一旦卡住，用户感受
                // 就是「鼠标不动了，系统响应十秒」。
                //
                // 默认配置的热键是键盘键（F10 / R 一带），根本不需要鼠标钩子。2026-12-04
                // 那次卡死的现场证据：PitchConsole 一被杀，`SetCursorPos` 立刻从
                // FALSE 变 TRUE、光标恢复可动；而它当时装的正是这条全局鼠标钩子。
                // 不装，就不存在这条风险面。
                let want_mouse = MAIN_SPEC.load(Ordering::Relaxed) >> 24 & 1 == 1
                    || RESUME_SPEC.load(Ordering::Relaxed) >> 24 & 1 == 1;
                let mut ms = if want_mouse {
                    unsafe { SetWindowsHookExW(WH_MOUSE_LL, mouse_proc, hmod, 0) }
                } else {
                    0
                };
                let ok = kb != 0 || ms != 0;
                let _ = ready_tx.send(ok);
                if !ok {
                    return;
                }
                THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);

                // 泵消息：钩子回调只在这条线程取消息时被派发。
                //
                // **不要用 `PeekMessage` + `sleep` 空转**：低级钩子的派发走的是
                // 「系统在这条线程上等消息」这条路径，`sleep` 期间线程没在等，系统
                // 就把事件压在队列里，最长要压一个 sleep 周期才被取走 —— 而这条链是
                // 全局串行的，压力和延迟会摊到整机所有鼠标/键盘事件上。
                //
                // 实测（2026-12-04，`build_local/tmp/probe_lag*.ps1`，800 条注入事件）：
                // `PeekMessage` + `sleep(12ms)` 的平均派发滞后 ~426ms；
                // 换成 `MsgWaitForMultipleObjects(..., QS_ALLINPUT)` 后 ~405ms。
                // 两者接近说明这轮测法的滞后主要由注入端（`mouse_event` 排队）贡献，
                // 不是泵循环；但阻塞等仍然是正确写法：事件到达立刻派发，且没有
                // 「最长 sleep 周期」这段额外抖动，空转 CPU 也归零。
                //
                // 超时用 100ms：既是没输入时的兜底唤醒，也让退避期间能及时看到
                // `ENABLED` 变 false（`Drop` 还会 `PostThreadMessage(WM_QUIT)` 叫醒）。
                let mut msg = MsgW::default();
                while ENABLED.load(Ordering::Relaxed) {
                    // 每轮先对一次「该不该装鼠标钩子」：录制开始时 `CAPTURING` 为真，
                    // 这时才需要 `WH_MOUSE_LL`（用户可能想绑侧键）。录完立刻卸掉，
                    // 让这条全局串行链只在真正需要的那几秒存在。
                    let need_mouse = MAIN_SPEC.load(Ordering::Relaxed) >> 24 & 1 == 1
                        || RESUME_SPEC.load(Ordering::Relaxed) >> 24 & 1 == 1
                        || CAPTURING.load(Ordering::Relaxed);
                    if need_mouse && ms == 0 {
                        ms = unsafe { SetWindowsHookExW(WH_MOUSE_LL, mouse_proc, hmod, 0) };
                    } else if !need_mouse && ms != 0 {
                        unsafe {
                            UnhookWindowsHookEx(ms);
                        }
                        ms = 0;
                    }
                    while unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) } != 0 {}
                    // 队列空了才睡；睡醒（或超时）立刻回去再抽一遍。
                    let _ = unsafe {
                        MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 100, QS_ALLINPUT)
                    };
                }
                if kb != 0 {
                    unsafe {
                        UnhookWindowsHookEx(kb);
                    }
                }
                if ms != 0 {
                    unsafe {
                        UnhookWindowsHookEx(ms);
                    }
                }
                THREAD_ID.store(0, Ordering::Relaxed);
            })
            .ok()?;

        match ready_rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(true) => Some(Self {
                rx,
                thread: Some(thread),
            }),
            _ => {
                ENABLED.store(false, Ordering::Relaxed);
                None
            }
        }
    }

    /// 非阻塞取一个事件。
    pub fn poll(&self) -> Option<HotkeyEvent> {
        match self.rx.try_recv() {
            Ok(ev) => Some(ev),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }

    /// 进入录制模式：下一次非修饰键按下会成为 `HotkeyEvent::Captured`。
    ///
    /// 会把鼠标钩子临时装上（`CAPTURING` 为真时泵线程才装 `WH_MOUSE_LL`），
    /// 所以必须 `wake_pump()` 叫醒它，否则要等 100ms 超时才生效。
    pub fn begin_capture(&self) {
        HELD_VK.store(0, Ordering::Relaxed);
        CAPTURING.store(true, Ordering::Relaxed);
        wake_pump();
    }

    pub fn cancel_capture(&self) {
        CAPTURING.store(false, Ordering::Relaxed);
        wake_pump();
    }

    pub fn is_capturing(&self) -> bool {
        CAPTURING.load(Ordering::Relaxed)
    }
}

impl Drop for HotkeyListener {
    fn drop(&mut self) {
        ENABLED.store(false, Ordering::Relaxed);
        CAPTURING.store(false, Ordering::Relaxed);
        // 叫醒还在睡的泵消息循环，让线程尽快看到停止标志退出。
        let tid = THREAD_ID.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, 0x0012, 0, 0); // WM_QUIT
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Ok(mut guard) = SENDER.lock() {
            *guard = None;
        }
        MAIN_SPEC.store(0, Ordering::Relaxed);
        RESUME_SPEC.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_packs_and_unpacks() {
        let s = HotkeySpec::new(0x51, 6, false);
        assert_eq!(HotkeySpec::unpack(s.pack()), s);
        let m = HotkeySpec::new(5, 0, true);
        assert_eq!(HotkeySpec::unpack(m.pack()), m);
        assert!(HotkeySpec::unpack(m.pack()).is_mouse);
    }

    #[test]
    fn modifier_keys_never_trigger() {
        for vk in [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, 0xA2] {
            let mut held = 0;
            assert!(!should_accept_key_down(vk, &mut held, |_| true));
            assert_eq!(held, 0);
        }
    }

    #[test]
    fn repeat_keydown_is_suppressed_until_release() {
        let mut held = 0;
        assert!(should_accept_key_down(0x51, &mut held, |_| true));
        // 键盘自动连发的第二次按下
        assert!(!should_accept_key_down(0x51, &mut held, |_| true));
        // 换成另一个键可以立即触发
        assert!(should_accept_key_down(0x52, &mut held, |_| true));
    }

    #[test]
    fn lost_keyup_self_heals() {
        let mut held = 0x51;
        // 系统报告 0x51 其实已经松开 → 记忆清零后同键可再次触发
        assert!(should_accept_key_down(0x51, &mut held, |_| false));
        assert_eq!(held, 0x51);
    }
}
