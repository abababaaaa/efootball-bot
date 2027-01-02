//! GDI 兜底捕获：`PrintWindow(PW_RENDERFULLCONTENT)` 让目标窗口自己把内容渲染进内存 DIB。
//!
//! 对应正式版 `Core/Capture/GdiWindowCapture.cs`。这条链存在的理由只有一个：
//! **WGC / DXGI 都拿不到帧时，还有一条能出画面的路**（老显卡驱动、远程桌面会话、
//! 虚拟显示器、以及某些全屏 D3D 交换链下的 WGC 超时）。
//!
//! ## 正式版踩过的三个坑（这里都保留了处置）
//!
//! 1. **静默失败**（2026-10-29 实机）：旧实现是 `catch { ok = false; }` + Sleep 无限重试、
//!    一行日志都没有，日志里只有「GDI 已就绪」紧接「迟迟没有产出画面」的自相矛盾。
//!    → 每个失败分支都写 `last_error`，把「哪一步失败了」带出去。
//! 2. **PrintWindow 黑帧**（2026-10-11 实机）：全屏 D3D 交换链下 PrintWindow 客户区整幅
//!    全黑、只有标题栏可见。→ 检出黑帧后退化为「屏幕区域 BitBlt」（窗口矩形所对的屏幕
//!    内容，全屏游戏即游戏画面）。
//! 3. **陈旧帧**：PrintWindow 在部分场景会反复返回同一张旧画面，链路不报错、帧数照涨，
//!    但画面停在某一刻，把下游的「画面变没变」判断（输入活性探针、页面识别）整体带偏。
//!    → 记 FNV-1a 像素指纹，连续相同就累加 `stale_streak`；**只在比赛内**由引擎据此告警，
//!    菜单页静止是合法状态，不能当故障。
//!
//! ## 为什么不用 windows crate 的 GDI 绑定
//!
//! `windows` 0.58 的 `CreateDIBSection` / `SelectObject` 签名随特性开关变，跨版本对不上
//! 会在编译期炸。这些函数几十年没变过，直接 `extern "system"` 声明更稳，也不用为了
//! 一个兜底后端去加 `Win32_Graphics_Gdi` 之外的新特性。

#![cfg(windows)]

use std::io;

use crate::GrabResult;

// ---------------- Win32 声明（只用到 GDI 兜底必需的那几个） ----------------

type Hdc = isize;
type Hbitmap = isize;
type Hgdiobj = isize;
type Hwnd = isize;

const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const DIB_RGB_COLORS: u32 = 0;
const BI_RGB: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
extern "system" {
    fn PrintWindow(hwnd: Hwnd, hdc: Hdc, flags: u32) -> i32;
    fn GetDC(hwnd: Hwnd) -> Hdc;
    fn GetWindowDC(hwnd: Hwnd) -> Hdc;
    fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn IsWindow(hwnd: Hwnd) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
    fn CreateDIBSection(
        hdc: Hdc,
        bi: *const BitmapInfoHeader,
        usage: u32,
        bits: *mut *mut core::ffi::c_void,
        section: isize,
        offset: u32,
    ) -> Hbitmap;
    fn SelectObject(hdc: Hdc, obj: Hgdiobj) -> Hgdiobj;
    fn DeleteObject(obj: Hgdiobj) -> i32;
    fn DeleteDC(hdc: Hdc) -> i32;
    fn BitBlt(
        dst: Hdc,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src: Hdc,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> i32;
}

/// 一份可复用的 DIB（窗口尺寸变化时重建）。
///
/// `bi_height` 取负 = top-down 行序，与 WGC 输出一致 —— 下游所有像素扫描
/// （探针、白卡、评级颜色）都假设第 0 行是画面顶部，行序反了会整体上下颠倒，
/// 判定全错但不报错，是最难查的一类 bug。
struct Dib {
    hdc: Hdc,
    bmp: Hbitmap,
    old: Hgdiobj,
    bits: *mut core::ffi::c_void,
    w: i32,
    h: i32,
}

impl Dib {
    fn new() -> io::Result<Self> {
        let screen = unsafe { GetDC(0) };
        if screen == 0 {
            return Err(io::Error::other("GetDC(0) 失败"));
        }
        let hdc = unsafe { CreateCompatibleDC(screen) };
        unsafe { ReleaseDC(0, screen) };
        if hdc == 0 {
            return Err(io::Error::other("CreateCompatibleDC 失败"));
        }
        Ok(Self {
            hdc,
            bmp: 0,
            old: 0,
            bits: std::ptr::null_mut(),
            w: 0,
            h: 0,
        })
    }

    fn ensure(&mut self, w: i32, h: i32) -> io::Result<()> {
        if self.w == w && self.h == h && self.bmp != 0 {
            return Ok(());
        }
        self.release_bitmap();
        let header = BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: w,
            bi_height: -h,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: BI_RGB,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = unsafe {
            CreateDIBSection(
                self.hdc,
                &header,
                DIB_RGB_COLORS,
                &mut bits,
                0,
                0,
            )
        };
        if bmp == 0 || bits.is_null() {
            return Err(io::Error::other(format!("CreateDIBSection 失败（{w}×{h}）")));
        }
        self.old = unsafe { SelectObject(self.hdc, bmp) };
        self.bmp = bmp;
        self.bits = bits;
        self.w = w;
        self.h = h;
        Ok(())
    }

    fn release_bitmap(&mut self) {
        if self.old != 0 {
            unsafe { SelectObject(self.hdc, self.old) };
            self.old = 0;
        }
        if self.bmp != 0 {
            unsafe { DeleteObject(self.bmp) };
            self.bmp = 0;
        }
        self.bits = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
    }

    fn copy_out(&self, w: usize, h: usize) -> Vec<u8> {
        let len = w * h * 4;
        let mut buf = vec![0u8; len];
        if !self.bits.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(self.bits as *const u8, buf.as_mut_ptr(), len);
            }
        }
        buf
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        self.release_bitmap();
        if self.hdc != 0 {
            unsafe { DeleteDC(self.hdc) };
            self.hdc = 0;
        }
    }
}

// ---------------- 捕获器 ----------------

/// GDI 兜底捕获器。
pub struct GdiCapturer {
    hwnd: Hwnd,
    dib: Option<Dib>,
    last: Option<GrabResult>,
    /// 最近一次失败的**具体原因**（成功则清空）。
    ///
    /// 正式版专门加了这条：那条链路曾经「三层兜底全无帧、日志空白」，
    /// 归因信息比「失败」这个结论本身更重要。
    pub last_error: Option<String>,
    /// 连续多少帧与上一帧像素完全一致。
    stale_streak: u32,
    frame_sig: u64,
    frame_count: u64,
    /// 累计有多少帧走了「PrintWindow 黑帧 → 屏幕 BitBlt」这条兜底。
    screen_fallbacks: u64,
}

impl std::fmt::Debug for GdiCapturer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GdiCapturer")
            .field("hwnd", &format_args!("0x{:X}", self.hwnd))
            .field("frame_count", &self.frame_count)
            .field("stale_streak", &self.stale_streak)
            .field("screen_fallbacks", &self.screen_fallbacks)
            .field("last_error", &self.last_error)
            .finish()
    }
}

impl GdiCapturer {
    pub fn new(hwnd: isize) -> io::Result<Self> {
        if hwnd == 0 {
            return Err(io::Error::other("GDI 捕获需要窗口句柄，拿到的是 0"));
        }
        if unsafe { IsWindow(hwnd) } == 0 {
            return Err(io::Error::other(format!("窗口句柄 0x{hwnd:X} 已失效")));
        }
        Ok(Self {
            hwnd,
            dib: Some(Dib::new()?),
            last: None,
            last_error: None,
            stale_streak: 0,
            frame_sig: 0,
            frame_count: 0,
            screen_fallbacks: 0,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        "gdi"
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    pub fn stale_streak(&self) -> u32 {
        self.stale_streak
    }

    pub fn screen_fallbacks(&self) -> u64 {
        self.screen_fallbacks
    }

    /// 重置陈旧帧跟踪（切后端 / 重建捕获后调用）。
    pub fn reset_stale_tracking(&mut self) {
        self.frame_sig = 0;
        self.stale_streak = 0;
    }

    /// 换绑窗口（引擎在游戏重启 / 窗口重建后调用）。
    pub fn set_window(&mut self, hwnd: isize) -> io::Result<()> {
        if hwnd == self.hwnd {
            return Ok(());
        }
        if hwnd == 0 || unsafe { IsWindow(hwnd) } == 0 {
            return Err(io::Error::other(format!("窗口句柄 0x{hwnd:X} 无效")));
        }
        self.hwnd = hwnd;
        // 新窗口尺寸多半不同：让 `ensure` 下一拍自己重建 DIB。
        self.dib = Some(Dib::new()?);
        self.last = None;
        self.last_error = None;
        self.reset_stale_tracking();
        Ok(())
    }

    /// 抓一帧。`timeout_ms` 只为对齐 [`super::Capturer`] 的接口——GDI 是同步拉取，
    /// 拿不到就是拿不到，没有「等下一帧」这回事。
    pub fn next_frame(&mut self, _timeout_ms: u32) -> io::Result<Option<GrabResult>> {
        match self.capture_one() {
            Ok(Some(f)) => {
                self.last_error = None;
                self.frame_count = self.frame_count.saturating_add(1);
                // `self.last` 只在「无新帧/出错回落」时被读取（见 Err 分支），但必须始终
                // 保存最近一帧成功画面。GrabResult 是公开类型、`bgra: Vec<u8>` 为独占所有权，
                // 零拷贝回落需要把它改成 Arc 之类的共享所有权，会破坏公共接口，故不强行改 trait。
                // 改用「可复用槽位」：把新帧像素写进上一帧的缓冲（容量够时零分配、仅一次 memcpy），
                // 行为与原 `self.last = Some(f); Ok(self.last.clone())` 100% 一致。
                match self.last.as_mut() {
                    Some(prev) => reuse_slot(prev, &f),
                    None => self.last = Some(f.clone()),
                }
                Ok(Some(f))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                self.last_error = Some(e.to_string());
                // 返回上一帧，而不是 None：引擎把 None 当「这一拍没画面」直接跳过决策，
                // 偶发一次抓帧失败不该让整轮挂机空转。
                Ok(self.last.clone())
            }
        }
    }

    fn window_rect(&self) -> io::Result<(i32, i32, i32, i32)> {
        let mut rc = Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if unsafe { GetWindowRect(self.hwnd, &mut rc) } == 0 {
            return Err(io::Error::other("GetWindowRect 失败（窗口句柄可能已失效）"));
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 || w > 8192 || h > 8192 {
            return Err(io::Error::other(format!("窗口尺寸异常 {w}×{h}")));
        }
        Ok((rc.left, rc.top, w, h))
    }

    fn capture_one(&mut self) -> io::Result<Option<GrabResult>> {
        let (left, top, w, h) = self.window_rect()?;
        let Some(dib) = self.dib.as_mut() else {
            return Ok(None);
        };
        dib.ensure(w, h)?;

        // PW_RENDERFULLCONTENT：窗口被遮挡 / 在后台时也强制其自行渲染。
        // 老窗口不支持时退回窗口 DC 的 BitBlt（只在窗口前台可见时有效）。
        if unsafe { PrintWindow(self.hwnd, dib.hdc, PW_RENDERFULLCONTENT) } == 0 {
            let wdc = unsafe { GetWindowDC(self.hwnd) };
            if wdc == 0 {
                return Err(io::Error::other("PrintWindow 失败，GetWindowDC 也拿不到窗口 DC"));
            }
            let ok = unsafe { BitBlt(dib.hdc, 0, 0, w, h, wdc, 0, 0, SRCCOPY) };
            unsafe { ReleaseDC(self.hwnd, wdc) };
            if ok == 0 {
                return Err(io::Error::other(
                    "PrintWindow 与 BitBlt 均失败（窗口可能卡死或无响应）",
                ));
            }
        }

        let mut full = dib.copy_out(w as usize, h as usize);

        // PrintWindow 黑帧 → 退化为屏幕区域 BitBlt。全屏 D3D 交换链下这是唯一出图的路。
        if is_mostly_black(&full, w as usize, h as usize) {
            let sdc = unsafe { GetDC(0) };
            if sdc != 0 {
                let ok = unsafe { BitBlt(dib.hdc, 0, 0, w, h, sdc, left, top, SRCCOPY) };
                unsafe { ReleaseDC(0, sdc) };
                if ok != 0 {
                    full = dib.copy_out(w as usize, h as usize);
                    self.screen_fallbacks = self.screen_fallbacks.saturating_add(1);
                }
            }
        }

        self.update_signature(&full);
        Ok(Some(GrabResult {
            w: w as u32,
            h: h as u32,
            stride: w as u32 * 4,
            bgra: full,
            dbg: format!(
                "gdi PrintWindow {}×{} 帧#{} 陈旧{} 屏幕兜底{}",
                w, h, self.frame_count, self.stale_streak, self.screen_fallbacks
            ),
        }))
    }

    /// 像素指纹（FNV-1a + 质数步长采样）：只为回答「这一帧和上一帧是不是同一张图」。
    /// 步长取质数，避免与画面行宽 / 对齐周期共振导致漏检。
    fn update_signature(&mut self, bgra: &[u8]) {
        const STEP: usize = 4099;
        let mut sig: u64 = 0xCBF2_9CE4_8422_2325;
        let mut i = 0usize;
        while i < bgra.len() {
            sig ^= bgra[i] as u64;
            sig = sig.wrapping_mul(0x0000_0100_0000_01B3);
            i += STEP;
        }
        if sig == self.frame_sig {
            self.stale_streak = self.stale_streak.saturating_add(1);
        } else {
            self.frame_sig = sig;
            self.stale_streak = 0;
        }
    }
}

/// 把 `f` 的像素与元数据复用进 `slot`（可复用槽位），避免每帧为回落缓存重新分配。
///
/// `slot` 通常是上一帧 `self.last` 的缓冲：容量足够时这里只做一次 memcpy、零分配，
/// 替代原先 `self.last.clone()` 每帧一次的「分配 + 拷贝 + 释放」。拆成自由函数便于单测。
fn reuse_slot(slot: &mut GrabResult, f: &GrabResult) {
    slot.w = f.w;
    slot.h = f.h;
    slot.stride = f.stride;
    slot.bgra.clear();
    slot.bgra.extend_from_slice(&f.bgra);
    slot.dbg.clear();
    slot.dbg.push_str(&f.dbg);
}

/// 粗黑帧判定：跳过顶部（标题栏是非客户区，PrintWindow 通常能取到），
/// 从 1/4 高度起隔行采样，RGB 和 < 24 视作黑。
fn is_mostly_black(bgra: &[u8], w: usize, h: usize) -> bool {
    if w < 16 || h < 16 || bgra.len() < w * h * 4 {
        return false;
    }
    let y0 = (h / 4).max(4);
    let mut y = y0;
    while y + 4 < h {
        let mut x = 4;
        while x + 4 < w {
            let i = (y * w + x) * 4;
            let sum = bgra[i] as u32 + bgra[i + 1] as u32 + bgra[i + 2] as u32;
            if sum >= 24 {
                return false;
            }
            x += 8;
        }
        y += 8;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: usize, h: usize, px: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let p = px(x, y);
                let i = (y * w + x) * 4;
                v[i..i + 4].copy_from_slice(&p);
            }
        }
        v
    }

    #[test]
    fn zero_handle_is_rejected_with_a_reason() {
        let e = GdiCapturer::new(0).unwrap_err().to_string();
        assert!(e.contains("句柄"), "错误信息必须说清是句柄问题：{e}");
    }

    #[test]
    fn dead_handle_is_rejected() {
        // 0x10 在 Windows 上是无效窗口句柄；IsWindow 会返回 0。
        let e = GdiCapturer::new(0x10).unwrap_err().to_string();
        assert!(e.contains("失效") || e.contains("句柄"), "{e}");
    }

    #[test]
    fn all_black_frame_is_detected_but_a_header_bar_is_not() {
        // 整幅黑（全屏 D3D 交换链下的典型 PrintWindow 结果）
        let black = frame(160, 120, |_, _| [0, 0, 0, 255]);
        assert!(is_mostly_black(&black, 160, 120));

        // 只有顶部 1/4 亮（标题栏能取到、客户区全黑）→ 仍然算黑：
        // 判定从 1/4 高度起采样，正是为了不被那条标题栏骗过去。
        let header_only = frame(160, 120, |_, y| {
            if y < 30 {
                [220, 220, 220, 255]
            } else {
                [0, 0, 0, 255]
            }
        });
        assert!(is_mostly_black(&header_only, 160, 120));

        // 真画面：不能误判成黑
        let picture = frame(160, 120, |x, y| {
            [(x % 200) as u8 + 40, (y % 180) as u8 + 40, 90, 255]
        });
        assert!(!is_mostly_black(&picture, 160, 120));
    }

    #[test]
    fn tiny_frame_is_not_treated_as_black() {
        // 尺寸不足时返回 false（宁可让上层自己去判断，也不要在这里凭空报黑）
        assert!(!is_mostly_black(&[0u8; 16], 2, 2));
    }

    #[test]
    fn identical_frames_raise_the_stale_streak() {
        // 陈旧帧是 GDI 最容易误导下游的一种故障：链路报成功、帧数照涨，画面却不动。
        let mut c = GdiCapturer {
            hwnd: 0,
            dib: None,
            last: None,
            last_error: None,
            stale_streak: 0,
            frame_sig: 0,
            frame_count: 0,
            screen_fallbacks: 0,
        };
        let a = frame(64, 64, |x, y| [(x * 3) as u8, (y * 5) as u8, 7, 255]);
        c.update_signature(&a);
        assert_eq!(c.stale_streak(), 0, "第一帧不算陈旧");
        c.update_signature(&a);
        assert_eq!(c.stale_streak(), 1);
        c.update_signature(&a);
        assert_eq!(c.stale_streak(), 2);

        let b = frame(64, 64, |x, y| [(x * 3) as u8, (y * 5) as u8, 8, 255]);
        c.update_signature(&b);
        assert_eq!(c.stale_streak(), 0, "画面一变就必须清零");
        c.reset_stale_tracking();
        assert_eq!(c.stale_streak(), 0);
    }

    #[test]
    fn signature_step_does_not_resonate_with_row_width() {
        // 步长 4099 是质数：只要有一处像素差在采样点上就应当被发现。
        // 这里构造两张只在「第 4099*3 个字节」不同的图。
        let mut a = vec![10u8; 4099 * 8];
        let mut b = a.clone();
        b[4099 * 3] = 200;
        let mut c = GdiCapturer {
            hwnd: 0,
            dib: None,
            last: None,
            last_error: None,
            stale_streak: 0,
            frame_sig: 0,
            frame_count: 0,
            screen_fallbacks: 0,
        };
        c.update_signature(&a);
        c.update_signature(&b);
        assert_eq!(c.stale_streak(), 0, "采样点上的差异必须被发现");
        a[4099 * 3] = 200;
        c.update_signature(&a);
        assert_eq!(c.stale_streak(), 1);
    }

    #[test]
    fn reuse_slot_copies_pixels_without_realloc() {
        let mut slot = crate::GrabResult {
            w: 1,
            h: 1,
            stride: 4,
            bgra: vec![0u8; 16],
            dbg: String::new(),
        };
        let cap = slot.bgra.capacity();
        let f = crate::GrabResult {
            w: 2,
            h: 2,
            stride: 8,
            bgra: vec![7u8; 16],
            dbg: "gdi 2×2".to_string(),
        };
        reuse_slot(&mut slot, &f);
        assert_eq!(slot.w, 2);
        assert_eq!(slot.h, 2);
        assert_eq!(slot.stride, 8);
        assert_eq!(slot.bgra, vec![7u8; 16], "像素必须完整复制");
        assert_eq!(slot.bgra.capacity(), cap, "容量应复用，不得重新分配");
        assert_eq!(slot.dbg, "gdi 2×2");
    }
}
