//! 后台键盘注入（PostMessage）：不动全局键盘状态、不抢前台。
//!
//! 对应正式版 `Core/Input/BackgroundKeyboard.cs`（原文只有 47 行，但它是被
//! 一次实机事故逼出来的）。
//!
//! ## 为什么必须有这一路
//!
//! 正式版注释（2026-11-07 实机）：国服客户端**个别页面是「网页层」UI**，只认它
//! 自己印在按钮上的键盘提示。段位积分页右下角那个按钮上写的是「**C 下一步**」——
//! 不是手柄 A、也不是 RT。同一帧里 A 连按 5 次、B 连按 6 次，画面一动不动；
//! 换成 `PostMessage(WM_KEYDOWN, 'C')` 一次就过。
//!
//! 国服前端是 UE 的 Slate，它的按键绑定监听的是标准 `WM_KEYDOWN` 消息，
//! 因此后台投递即可触发，与 [`crate::mouse::BackgroundMouse`] 同一路数
//! （不动光标、不抢前台、窗口停靠到屏幕外照样生效）。
//!
//! ## lParam 位域为什么不能省扫描码
//!
//! `WM_KEYDOWN` / `WM_KEYUP` 的 `lParam` 不是「随便填 1 就行」：
//!
//! ```text
//! bit  0~15 : 重复次数（按 1 次就是 1）
//! bit 16~23 : 扫描码（MapVirtualKey 换算而来）
//! bit 24    : 是否扩展键（方向键/Home 等）
//! bit 30    : 上一次按键状态（抬起事件置 1）
//! bit 31    : 转换状态（抬起事件置 1）
//! ```
//!
//! 缺扫描码时一部分引擎（含 Slate 的某些版本）认不出按键 —— 消息收到了、
//! 但绑定的动作不触发，表现和「后台消息完全无效」一模一样，极难排查。
//!
//! ## 用法
//!
//! [`BackgroundKeyboard::tap`] 是同步的（内部 `thread::sleep`）。它在引擎主循环
//! 线程上被调用，与手柄 `tap` 同样节奏，不需要 `async`。

/// `WM_KEYDOWN` / `WM_KEYUP`。
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;

/// 常用虚拟键码（`Virtual-Key Codes`）。
///
/// 只列国服/国际服客户端按键提示里真正出现过的：C（下一步）、E（领取）、
/// Enter/Space/Esc（通用确认/取消）、方向键（列表移动）。
pub mod vk {
    pub const BACK: i32 = 0x08;
    pub const TAB: i32 = 0x09;
    pub const RETURN: i32 = 0x0D;
    pub const ESCAPE: i32 = 0x1B;
    pub const SPACE: i32 = 0x20;
    pub const LEFT: i32 = 0x25;
    pub const UP: i32 = 0x26;
    pub const RIGHT: i32 = 0x27;
    pub const DOWN: i32 = 0x28;
    /// 字母键直接用 ASCII 大写值。
    pub const C: i32 = 0x43;
    pub const E: i32 = 0x45;
    pub const Q: i32 = 0x51;
    pub const R: i32 = 0x52;
    pub const S: i32 = 0x53;
    pub const F: i32 = 0x46;
}

/// 面向窗口句柄的后台键盘。
#[derive(Debug, Clone, Copy)]
pub struct BackgroundKeyboard {
    hwnd: isize,
}

impl BackgroundKeyboard {
    pub fn new(hwnd: isize) -> Self {
        Self { hwnd }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// 换目标窗口（找到游戏窗口之后才绑得上）。
    pub fn set_hwnd(&mut self, hwnd: isize) {
        self.hwnd = hwnd;
    }

    /// 向目标窗口投递一次按键：按下 → 保持 `hold_ms` → 抬起。
    ///
    /// 返回 `Err` 的唯一原因是窗口句柄无效（`PostMessage` 返回 0）。注意
    /// `PostMessage` 在「消息已入队」时返回非 0，目标窗口是否处理了它无法从这里
    /// 得知 —— 游戏若没反应，先查句柄是不是抓错（子窗口/启动器窗口），
    /// 再查这条页面到底认不认键盘。
    pub fn tap(&self, virtual_key: i32, hold_ms: u32) -> Result<(), String> {
        if self.hwnd == 0 {
            return Err("后台键盘：窗口句柄为 0".into());
        }
        let down = key_lparam(virtual_key, false);
        let up = key_lparam(virtual_key, true);
        let ok_down = unsafe {
            win::PostMessageW(self.hwnd, WM_KEYDOWN, virtual_key as usize, down)
        };
        if ok_down == 0 {
            return Err(format!(
                "后台键盘：PostMessage(WM_KEYDOWN, vk=0x{virtual_key:02X}) 失败（窗口句柄无效？）"
            ));
        }
        if hold_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(hold_ms as u64));
        }
        let ok_up =
            unsafe { win::PostMessageW(self.hwnd, WM_KEYUP, virtual_key as usize, up) };
        if ok_up == 0 {
            return Err(format!(
                "后台键盘：PostMessage(WM_KEYUP, vk=0x{virtual_key:02X}) 失败"
            ));
        }
        Ok(())
    }

    /// 连按 `count` 次（每次之间停 `gap_ms`）。用于「这个页面要按好几下才翻过去」。
    pub fn tap_repeat(&self, virtual_key: i32, count: u32, hold_ms: u32, gap_ms: u32) -> Result<(), String> {
        for i in 0..count {
            self.tap(virtual_key, hold_ms)?;
            if i + 1 < count && gap_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(gap_ms as u64));
            }
        }
        Ok(())
    }
}

/// `WM_KEYDOWN` / `WM_KEYUP` 的 `lParam` 组装。
///
/// 纯函数（除了 `MapVirtualKey` 这一次系统调用），便于单测锁位域：
/// 重复次数=1、扫描码放 bit 16~23、抬起事件再置 bit 30/31。
pub fn key_lparam(virtual_key: i32, up: bool) -> isize {
    let scan = unsafe { win::MapVirtualKeyW(virtual_key as u32, 0) } as isize;
    let mut lp = 1isize | ((scan & 0xFF) << 16);
    // 方向键与 Insert/Delete/Home/End/PageUp/PageDown 必须置扩展键位（bit 24）
    if matches!(virtual_key, 0x21..=0x28 | 0x2D | 0x2E) {
        lp |= 1 << 24;
    }
    if up {
        lp |= (1 << 30) | (1 << 31);
    }
    lp
}

mod win {
    #[link(name = "user32")]
    extern "system" {
        pub fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
        pub fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lparam_carries_repeat_scan_and_transition_bits() {
        let down = key_lparam(vk::C, false);
        // 重复次数恒为 1
        assert_eq!(down & 0xFFFF, 1, "重复次数必须是 1");
        // 抬起事件的 bit30/31 必须都置位
        let up = key_lparam(vk::C, true);
        assert_eq!(up & (1 << 30), 1 << 30);
        assert_eq!(up & (1 << 31), 1 << 31);
        // 按下事件不能带这两个位（带了会被当成抬起/未知状态）
        assert_eq!(down & (1 << 30), 0);
        assert_eq!(down & (1 << 31), 0);
        // 扫描码落在 bit 16~23；C 的扫描码非 0（MapVirtualKey 正常返回）
        let scan = (down >> 16) & 0xFF;
        assert_ne!(scan, 0, "缺扫描码时部分引擎认不出按键");
        assert_eq!((up >> 16) & 0xFF, scan, "按下与抬起的扫描码必须一致");
    }

    #[test]
    fn zero_handle_is_reported_not_silent() {
        let kb = BackgroundKeyboard::new(0);
        let err = kb.tap(vk::C, 10).unwrap_err();
        assert!(err.contains("窗口句柄为 0"), "错误信息要能直接定位：{err}");
    }

    #[test]
    fn repeat_stops_on_first_failure() {
        // 句柄为 0 时第一次就失败，不该继续循环
        let kb = BackgroundKeyboard::new(0);
        assert!(kb.tap_repeat(vk::C, 5, 5, 5).is_err());
    }
}
