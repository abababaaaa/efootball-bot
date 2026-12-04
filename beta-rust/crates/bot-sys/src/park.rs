//! 后台停靠 —— 挂机时把游戏窗口移出屏幕（并顺手看住它别跑回来）。
//!
//! 对应正式版 `Core/System/BackgroundParker.cs`（482 行）。C# 那版的实测结论
//! 全部照搬，理由写在这里，改之前先读完：
//!
//! ## 为什么要停靠
//!
//! 挂机时窗口留在主屏上，用户点别的软件很容易把游戏挡成后台/遮挡，
//! 服务端行为检测也容易看出「窗口一直摆在那个位置」。把窗口移到
//! 虚拟屏幕右边界外 64px：物理屏幕上完全看不见，但窗口仍是「显示中」状态，
//! 渲染不停、WGC 照常抓得到 —— 这是 WGC 相对 DXGI 的核心优势
//! （DXGI 抓的是桌面合成结果，窗口移出屏幕就全黑，所以**停靠时必须跳过 DXGI**）。
//!
//! ## 三件必须做对的事
//!
//! 1. **游戏被移出屏幕后会自己缩窗**：2026-10-20 实测 eFootball 缩到 70×39、
//!    客户区清零，渲染死、WGC 冻帧、手柄失效。所以看门狗首拍（600ms 后）先查尺寸，
//!    `window_shrunk` 命中就地在停靠点恢复原尺寸。
//! 2. **游戏会自己把窗口搬回来**：每 `watchdog_ms` 查一次位置，漂了重新停靠并计数。
//! 3. **窗口全屏/最大化时无法移出**：`IsZoomed` 直接跳过并提示用户改无边框窗口。
//!
//! ## 失败原因要分得清
//!
//! - `SetWindowPos` 返回 `ERROR_ACCESS_DENIED(5)`：游戏以管理员权限运行而本程序没提权，
//!   UIPI 禁止低完整性进程移动高完整性进程的窗口。提示用户提权运行。
//! - API 返回成功但 `GetWindowRect` 显示位置没变：独占全屏下游戏强制还原，提示改无边框。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// 停靠点：虚拟屏幕右边界外多少像素。
pub const PARK_GAP_PX: i32 = 64;

/// 位置校验容差（Win11 隐形边框 + DPI 取整）。
pub const PARK_TOLERANCE_PX: i32 = 16;

/// 看门狗首拍延迟：留给游戏自行缩窗的时间。
pub const FIRST_CHECK_DELAY_MS: u64 = 600;

/// 输入端完整性校验失败时 Windows 的错误码。
const ERROR_ACCESS_DENIED: i32 = 5;

const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;

const SM_XVIRTUALSCREEN: i32 = 76;
const SM_CXVIRTUALSCREEN: i32 = 78;

// ---------------------------------------------------------------------------
// 纯函数（可单测）
// ---------------------------------------------------------------------------

/// 停靠点 X 坐标：虚拟屏幕右边界外 64px。
pub fn compute_park_x(virtual_screen_x: i32, virtual_screen_width: i32) -> i32 {
    virtual_screen_x + virtual_screen_width + PARK_GAP_PX
}

/// 窗口是否被游戏自行缩小：原宽 ≥ 800 且当前宽不到原宽一半。
///
/// 2026-10-20 实测：eFootball 被移出屏幕后会缩到 70×39、客户区清零，
/// 渲染与手柄交互全死。缩窗是「移出屏幕」这个动作触发的，恢复一次尺寸即可，
/// 不会反复触发（所以只在看门狗里判，不在 `Start` 里同步等）。
pub fn window_shrunk(original_width: i32, current_width: i32) -> bool {
    original_width >= 800 && current_width * 2 < original_width
}

/// 窗口是否已经在停靠点（容差内的模糊比较）。
///
/// `check_top == false` 时只比 X：Y 沿用原窗口的 Top，游戏有时会微调 Top，
/// 不值得为此反复移动窗口。
pub fn is_at_park_position(
    actual_left: i32,
    actual_top: i32,
    expected_left: i32,
    expected_top: i32,
    check_top: bool,
) -> bool {
    (actual_left - expected_left).abs() <= PARK_TOLERANCE_PX
        && (!check_top || (actual_top - expected_top).abs() <= PARK_TOLERANCE_PX)
}

/// 停靠失败原因归类（纯函数便于单测）。
pub fn describe_failure(park_api_error: i32) -> String {
    if park_api_error == ERROR_ACCESS_DENIED {
        "后台停靠失败：游戏正以管理员权限运行，而本程序未提权，系统(UIPI)禁止移动提权进程的窗口。\
         请右键本程序选「以管理员身份运行」重启后再挂机，或到游戏/Steam 的 属性→兼容性 \
         取消「以管理员身份运行此程序」"
            .to_string()
    } else {
        "后台停靠失败：SetWindowPos 被拒绝或窗口位置被强制还原\
         （独占全屏模式下无法移出，请在游戏内改为无边框窗口模式）"
            .to_string()
    }
}

/// 停靠成功后落盘的记录：进程名 + **移出前**的原矩形。
///
/// 必须存移出前的矩形 —— 那一刻窗口已经在屏幕外，读当前坐标会把屏幕外坐标
/// 当原位置存下来，之后所有还原路径都等于没还原（游戏永远回不来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkRecord {
    pub process_name: String,
    pub hwnd: isize,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub parked_at: String,
}

impl ParkRecord {
    pub fn file_name() -> &'static str {
        "parked-window.json"
    }

    /// 极简 JSON（不引 serde：bot-sys 只依赖 sha2 + serde_json，
    /// 但这里字段固定，手写比加 derive 更省事且不增加依赖面）。
    pub fn to_json(&self) -> String {
        format!(
            "{{\n  \"processName\": \"{}\",\n  \"hwnd\": {},\n  \"left\": {},\n  \"top\": {},\n  \"width\": {},\n  \"height\": {},\n  \"parkedAt\": \"{}\"\n}}",
            self.process_name, self.hwnd, self.left, self.top, self.width, self.height, self.parked_at
        )
    }

    /// 解析 `to_json` 的产物。字段缺失/格式不符时返回 None（记录损坏按「无记录」处理）。
    pub fn from_json(text: &str) -> Option<ParkRecord> {
        fn num(text: &str, key: &str) -> Option<i64> {
            let pat = format!("\"{key}\"");
            let at = text.find(&pat)?;
            let rest = &text[at + pat.len()..];
            let colon = rest.find(':')?;
            let tail = rest[colon + 1..].trim_start();
            let end = tail
                .find(|c: char| !(c.is_ascii_digit() || c == '-'))
                .unwrap_or(tail.len());
            tail[..end].parse().ok()
        }
        fn string(text: &str, key: &str) -> Option<String> {
            let pat = format!("\"{key}\"");
            let at = text.find(&pat)?;
            let rest = &text[at + pat.len()..];
            let colon = rest.find(':')?;
            let tail = rest[colon + 1..].trim_start();
            let tail = tail.strip_prefix('"')?;
            let end = tail.find('"')?;
            Some(tail[..end].to_string())
        }

        Some(ParkRecord {
            process_name: string(text, "processName").unwrap_or_default(),
            hwnd: num(text, "hwnd")? as isize,
            left: num(text, "left")? as i32,
            top: num(text, "top")? as i32,
            width: num(text, "width")? as i32,
            height: num(text, "height")? as i32,
            parked_at: string(text, "parkedAt").unwrap_or_default(),
        })
    }
}

// ---------------------------------------------------------------------------
// Win32
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        pub fn IsWindow(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn IsZoomed(hwnd: isize) -> i32;
        pub fn GetSystemMetrics(index: i32) -> i32;
        pub fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        pub fn SetLastError(code: u32);
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetLastError() -> u32;
    }
}

fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    unsafe {
        let mut r = win::Rect::default();
        if win::GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

fn is_window(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsWindow(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn is_iconic(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsIconic(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn is_zoomed(hwnd: isize) -> bool {
    #[cfg(windows)]
    unsafe {
        win::IsZoomed(hwnd) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

fn system_metric(index: i32) -> i32 {
    #[cfg(windows)]
    unsafe {
        win::GetSystemMetrics(index)
    }
    #[cfg(not(windows))]
    {
        let _ = index;
        0
    }
}

fn process_name_of(hwnd: isize) -> String {
    #[cfg(windows)]
    unsafe {
        let mut pid: u32 = 0;
        win::GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return String::new();
        }
        crate::gamepath::process_image_path(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        String::new()
    }
}

/// 移动窗口（保留尺寸）。返回 `Ok(())` 表示 API 成功，失败带上 Win32 错误码。
fn set_pos_nosize(hwnd: isize, x: i32, y: i32) -> Result<(), i32> {
    #[cfg(windows)]
    unsafe {
        win::SetLastError(0); // 丢弃陈旧错误码，保证下面读到的是本次调用的
        let ok = win::SetWindowPos(
            hwnd,
            0,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if ok == 0 {
            return Err(win::GetLastError() as i32);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x, y);
        Err(0)
    }
}

/// 移动 + 改尺寸（还原用）。
fn set_pos_size(hwnd: isize, x: i32, y: i32, w: i32, h: i32) -> bool {
    #[cfg(windows)]
    unsafe {
        win::SetWindowPos(hwnd, 0, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x, y, w, h);
        false
    }
}

#[cfg(windows)]
fn now_stamp() -> String {
    // 只需要一个可读时间戳用于排查，不引 chrono：用系统时间换算成本地时区太麻烦，
    // 直接给 Unix 秒 + 提示以 UTC 计。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

#[cfg(not(windows))]
fn now_stamp() -> String {
    String::new()
}

// ---------------------------------------------------------------------------
// BackgroundParker
// ---------------------------------------------------------------------------

type LogFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 后台停靠器。一个实例管一个窗口，`stop()` 幂等。
pub struct BackgroundParker {
    inner: Arc<Mutex<Inner>>,
    stop_flag: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

struct Inner {
    hwnd: isize,
    original: (i32, i32, i32, i32),
    had_original: bool,
    parked: bool,
    corrections: u32,
    record_path: Option<std::path::PathBuf>,
    log: LogFn,
}

impl BackgroundParker {
    /// `data_dir` 用于落盘 `parked-window.json`；`None` 表示不落盘
    /// （非正常退出后无法自动还原，其余功能不受影响）。
    pub fn new(data_dir: Option<std::path::PathBuf>, log: LogFn) -> Self {
        let record_path = data_dir.map(|d| d.join(ParkRecord::file_name()));
        Self {
            inner: Arc::new(Mutex::new(Inner {
                hwnd: 0,
                original: (0, 0, 0, 0),
                had_original: false,
                parked: false,
                corrections: 0,
                record_path,
                log,
            })),
            stop_flag: Arc::new(AtomicBool::new(false)),
            watcher: None,
        }
    }

    pub fn is_parked(&self) -> bool {
        self.inner.lock().map(|g| g.parked).unwrap_or(false)
    }

    pub fn corrections(&self) -> u32 {
        self.inner.lock().map(|g| g.corrections).unwrap_or(0)
    }

    /// 开始停靠并启动看门狗。重复调用会先还原再重新停靠。
    ///
    /// 返回 `false` 表示没停靠成功（原因已写进日志），调用方继续挂机即可 ——
    /// 停靠失败不影响抓帧与发键，只是窗口留在屏幕上。
    pub fn start(&mut self, hwnd: isize, watchdog_ms: u64) -> bool {
        self.stop();
        if hwnd == 0 {
            return false;
        }

        let (ok, note) = {
            let Ok(mut g) = self.inner.lock() else {
                return false;
            };
            g.hwnd = hwnd;
            g.corrections = 0;
            g.had_original = match window_rect(hwnd) {
                Some(r) => {
                    g.original = r;
                    true
                }
                None => false,
            };

            if is_iconic(hwnd) {
                let msg = "后台停靠跳过：游戏窗口当前处于最小化状态".to_string();
                (false, Some(("Warn", msg)))
            } else if is_zoomed(hwnd) {
                // 全屏（最大化）窗口被系统钉在显示器上，移出会被强制还原。
                (false, Some((
                    "Warn",
                    "后台停靠跳过：全屏（最大化）状态下无法移出窗口，请退出全屏后再启用后台停靠"
                        .to_string(),
                )))
            } else {
                match park_locked(&mut g) {
                    Ok(()) => {
                        g.parked = true;
                        save_record(&g);
                        (true, Some(("Info", success_message())))
                    }
                    Err(code) => (false, Some(("Warn", describe_failure(code)))),
                }
            }
        };

        if let Some((level, msg)) = note {
            let log = self.inner.lock().map(|g| g.log.clone()).ok();
            if let Some(log) = log {
                log(level, &msg);
            }
        }
        if !ok {
            return false;
        }

        // 看门狗：首拍 600ms（查缩窗），之后每 watchdog_ms 查漂移。
        let stop_flag = self.stop_flag.clone();
        stop_flag.store(false, Ordering::SeqCst);
        let inner = self.inner.clone();
        let interval = watchdog_ms.clamp(500, 60_000);
        self.watcher = std::thread::Builder::new()
            .name("park-watchdog".into())
            .spawn(move || {
                // 首拍：只查尺寸（此时游戏可能正在缩窗）
                sleep_interruptible(&stop_flag, FIRST_CHECK_DELAY_MS);
                if stop_flag.load(Ordering::SeqCst) {
                    return;
                }
                if !check_and_correct(&inner, false) {
                    return;
                }
                while !stop_flag.load(Ordering::SeqCst) {
                    sleep_interruptible(&stop_flag, interval);
                    if stop_flag.load(Ordering::SeqCst) {
                        return;
                    }
                    if !check_and_correct(&inner, true) {
                        return;
                    }
                }
            })
            .ok();
        true
    }

    /// 停看门狗并还原窗口（幂等）。
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.watcher.take() {
            let _ = h.join();
        }

        let mut done: Option<(u32, LogFn)> = None;
        if let Ok(mut g) = self.inner.lock() {
            if !g.parked {
                return;
            }
            g.parked = false;
            let corrections = g.corrections;
            if g.had_original && g.hwnd != 0 {
                let (x, y, w, h) = g.original;
                set_pos_size(g.hwnd, x, y, w, h);
            }
            delete_record(&g);
            done = Some((corrections, g.log.clone()));
        }
        if let Some((corrections, log)) = done {
            log(
                "Info",
                &format!("后台停靠已还原窗口位置（校正 {corrections} 次）"),
            );
        }
    }
}

impl Drop for BackgroundParker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_interruptible(stop: &AtomicBool, ms: u64) {
    // 分片睡：stop() 里要 join 看门狗线程，不能让它睡满 2.5 秒才醒。
    let step = 50u64;
    let mut left = ms;
    while left > 0 && !stop.load(Ordering::SeqCst) {
        let s = step.min(left);
        std::thread::sleep(Duration::from_millis(s));
        left -= s;
    }
}

fn success_message() -> String {
    // 一句话说完：右栏一行放得下的长度。原来的括号里那段解释
    //（「主屏幕不可见，点击其他软件不会跳出；停止挂机后自动还原位置」）
    // 折成三行把日志区撑爆，信息本身对现场排障没有增量 —— 停靠是个开关，
    // 用户点开就知道它做什么。
    "后台停靠已开启（窗口移出主屏，停止后自动还原）".to_string()
}

/// 执行停靠（调用方已持锁）。失败返回 Win32 错误码（0 = 位置被强制还原）。
fn park_locked(g: &mut Inner) -> Result<(), i32> {
    let x = compute_park_x(
        system_metric(SM_XVIRTUALSCREEN),
        system_metric(SM_CXVIRTUALSCREEN),
    );
    let y = g.original.1;
    set_pos_nosize(g.hwnd, x, y)?;
    // API 成功不等于到位：独占全屏会立刻把窗口搬回去。
    match window_rect(g.hwnd) {
        Some((left, top, _, _)) if is_at_park_position(left, top, x, y, false) => Ok(()),
        _ => Err(0),
    }
}

/// 看门狗一拍。返回 `false` 表示应当退出看门狗。
fn check_and_correct(inner: &Arc<Mutex<Inner>>, check_drift: bool) -> bool {
    let mut info: Option<String> = None;
    let mut warn: Option<String> = None;
    let log: LogFn;
    {
        let Ok(mut g) = inner.lock() else {
            return false;
        };
        log = g.log.clone();
        if !g.parked || !is_window(g.hwnd) {
            return false;
        }
        // 用户手动最小化：不与用户对抗。
        if is_iconic(g.hwnd) {
            return true;
        }
        let Some((mut left, mut top, mut width, _h)) = window_rect(g.hwnd) else {
            return true;
        };

        let park_x = compute_park_x(
            system_metric(SM_XVIRTUALSCREEN),
            system_metric(SM_CXVIRTUALSCREEN),
        );
        let park_top = g.original.1;

        if check_drift && !is_at_park_position(left, top, park_x, park_top, true) {
            if set_pos_nosize(g.hwnd, park_x, park_top).is_ok() {
                g.corrections += 1;
                info = Some(format!(
                    "看门狗：游戏窗口被挪回屏幕（{left},{top}），已重新停靠（第 {} 次）",
                    g.corrections
                ));
            }
            match window_rect(g.hwnd) {
                Some(r) => {
                    left = r.0;
                    top = r.1;
                    width = r.2;
                }
                None => return true,
            }
            let _ = (left, top);
        }

        let original_width = g.original.2;
        if window_shrunk(original_width, width) {
            set_pos_size(g.hwnd, park_x, park_top, original_width, g.original.3);
            if check_drift {
                g.corrections += 1;
                warn = Some(format!(
                    "看门狗：游戏窗口被自行缩小至 {width}x{}，已恢复尺寸（第 {} 次）",
                    _h, g.corrections
                ));
            } else {
                warn = Some(
                    "后台停靠：游戏窗口被自行缩小（缩窗会杀死渲染与输入），已恢复尺寸".to_string(),
                );
            }
        }
    }

    if let Some(msg) = info {
        log("Info", &msg);
    }
    if let Some(msg) = warn {
        log("Warn", &msg);
    }
    true
}

fn save_record(g: &Inner) {
    let Some(path) = g.record_path.as_ref() else {
        return;
    };
    let (left, top, width, height) = g.original;
    let rec = ParkRecord {
        process_name: process_name_of(g.hwnd),
        hwnd: g.hwnd,
        left,
        top,
        width,
        height,
        parked_at: now_stamp(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 落盘失败只影响「异常退出后的自动还原」，不影响本次停靠。
    let _ = std::fs::write(path, rec.to_json());
}

fn delete_record(g: &Inner) {
    if let Some(path) = g.record_path.as_ref() {
        let _ = std::fs::remove_file(path);
    }
}

// ---------------------------------------------------------------------------
// 非正常退出后的还原
// ---------------------------------------------------------------------------

/// 是否存在未还原的停靠记录。
pub fn has_park_record(data_dir: &std::path::Path) -> bool {
    data_dir.join(ParkRecord::file_name()).is_file()
}

/// 按落盘记录把窗口还原（启动时调用，处理「上次是崩溃/强杀」的情况）。
///
/// ① 记录里的 hwnd 仍有效直接还原；
/// ② 否则按记录里的进程名找主窗口还原；
/// ③ 游戏已关闭 → 删记录并返回 false。
///
/// 返回 `Some(说明)` 表示做了动作，`None` 表示没有记录。
pub fn try_restore_from_record(data_dir: &std::path::Path) -> Option<String> {
    let path = data_dir.join(ParkRecord::file_name());
    let text = std::fs::read_to_string(&path).ok()?;
    let Some(rec) = ParkRecord::from_json(&text) else {
        let _ = std::fs::remove_file(&path);
        return Some("停靠记录损坏，已清除".to_string());
    };

    let mut hwnd = rec.hwnd;
    if !is_window(hwnd) {
        hwnd = find_main_window_by_process(&rec.process_name).unwrap_or(0);
    }
    if hwnd == 0 {
        let _ = std::fs::remove_file(&path);
        return Some("上次停靠的游戏窗口已关闭，无需还原".to_string());
    }

    set_pos_size(hwnd, rec.left, rec.top, rec.width, rec.height);
    let _ = std::fs::remove_file(&path);
    Some(format!(
        "已按上次的停靠记录把游戏窗口还原到 ({}, {}) {}x{}",
        rec.left, rec.top, rec.width, rec.height
    ))
}

fn find_main_window_by_process(exe_name: &str) -> Option<isize> {
    if exe_name.is_empty() {
        return None;
    }
    let stem = exe_name.trim_end_matches(".exe").trim_end_matches(".EXE");
    for pid in crate::gamepath::pids_of(stem) {
        if let Some(h) = main_window_of_pid(pid) {
            return Some(h);
        }
    }
    None
}

fn main_window_of_pid(pid: u32) -> Option<isize> {
    #[cfg(windows)]
    unsafe {
        #[repr(C)]
        struct Ctx {
            want_pid: u32,
            found: isize,
        }

        #[link(name = "user32")]
        extern "system" {
            // 与 single_instance.rs 里同一份声明保持逐字一致（否则会触发
            // clashing_extern_declarations 警告）。
            fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
            fn IsWindowVisible(hwnd: isize) -> i32;
            fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        }

        extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
            unsafe {
                let ctx = &mut *(lparam as *mut Ctx);
                let mut p: u32 = 0;
                GetWindowThreadProcessId(hwnd, &mut p);
                if p == ctx.want_pid && IsWindowVisible(hwnd) != 0 {
                    ctx.found = hwnd;
                    return 0; // 找到就停
                }
                1
            }
        }

        let mut ctx = Ctx {
            want_pid: pid,
            found: 0,
        };
        EnumWindows(enum_proc, &mut ctx as *mut Ctx as isize);
        if ctx.found == 0 {
            None
        } else {
            Some(ctx.found)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn park_x_is_gap_right_of_virtual_screen() {
        // 单屏 1920x1080、虚拟屏原点 0
        assert_eq!(compute_park_x(0, 1920), 1984);
        // 副屏在左侧（虚拟屏原点为负）
        assert_eq!(compute_park_x(-1920, 3840), 1984);
    }

    #[test]
    fn shrink_threshold_needs_big_original() {
        // 原宽 800 起判；缩到一半以下才算被缩
        assert!(window_shrunk(1280, 70));
        assert!(window_shrunk(800, 399));
        assert!(!window_shrunk(800, 400));
        // 小窗口不管（工具窗口会合法地变小）
        assert!(!window_shrunk(700, 20));
    }

    #[test]
    fn park_position_uses_pixel_tolerance() {
        assert!(is_at_park_position(1984, 100, 1984, 100, true));
        assert!(is_at_park_position(1990, 108, 1984, 100, true));
        assert!(!is_at_park_position(2005, 100, 1984, 100, true));
        // check_top=false 时不管 Y
        assert!(is_at_park_position(1984, 500, 1984, 100, false));
    }

    #[test]
    fn access_denied_mentions_uipi_and_elevation() {
        let msg = describe_failure(ERROR_ACCESS_DENIED);
        assert!(msg.contains("UIPI"), "实际：{msg}");
        assert!(msg.contains("管理员"), "实际：{msg}");
    }

    #[test]
    fn other_errors_mention_exclusive_fullscreen() {
        let msg = describe_failure(0);
        assert!(msg.contains("独占全屏"), "实际：{msg}");
        assert!(msg.contains("无边框"), "实际：{msg}");
    }

    #[test]
    fn park_record_round_trips() {
        let rec = ParkRecord {
            process_name: "eFootballOnline.exe".into(),
            hwnd: 10357372,
            left: 40,
            top: 40,
            width: 1280,
            height: 760,
            parked_at: "unix:1700000000".into(),
        };
        let text = rec.to_json();
        assert_eq!(ParkRecord::from_json(&text), Some(rec));
    }

    #[test]
    fn broken_park_record_returns_none() {
        assert_eq!(ParkRecord::from_json("not json"), None);
        assert_eq!(ParkRecord::from_json("{}"), None);
    }
}
