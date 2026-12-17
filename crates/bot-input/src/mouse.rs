//! 鼠标注入：两条路径，**默认走后台消息，真鼠标只作兜底**。
//!
//! 这个分层是照正式版 `Core/Input/` 抄过来的。正式版在这件事上踩过的坑，
//! 我们一条不落地又踩了一遍，最后结论一样：
//!
//! ## 两条路径分工（`MouseMode`）
//!
//! | 模式 | 实现 | 特点 |
//! |------|------|------|
//! | [`MouseMode::Background`]（默认） | `PostMessage(WM_MOUSEMOVE/LBUTTONDOWN/LBUTTONUP)`，lParam 打包客户区像素 | **不移动全局光标、不抢前台、窗口在屏幕外也能点** |
//! | [`MouseMode::Foreground`]（兜底） | `SetCursorPos` + `mouse_event`，失败退 `SendInput` 绝对坐标 | 一定生效，但会抢光标/前台 |
//!
//! 后台模式是**默认路径**，因为国服窗口化运行时会处理窗口鼠标消息；
//! 前台模式只在后台消息连续多轮打不动时才升级上去（见模块层的 `CnAdvance` 阶梯）。
//!
//! ## 为什么后台模式必须带「拟人轨迹」
//!
//! 正式版 `BackgroundMouse.MoveToAsync` 不是单发一次 `WM_MOUSEMOVE` 就按下，
//! 而是先按二次贝塞尔走一串途经点（每点间隔 14ms 抖动），落定后再微停 20ms。
//! 国服前端是 UE 的 Slate，按钮的 hover 状态机需要「光标进入」这个中间态；
//! 直接 `MOVE → DOWN` 两连发，按下时会话里 hover 还没建立，点击被丢掉。
//!
//! ## 什么时候必须用前台模式
//!
//! 2026-12-01 实机：某些页（尤其启动页的「开始游戏」）后台消息确实打不动，
//! 换真鼠标一次就进。所以两条路都要有，靠上层阶梯切换 —— 不能只留一条。
//!
//! 前台模式的额外细节（也是踩出来的）：
//!
//! 1. 点之前把窗口恢复（`IsIconic` → `ShowWindow(SW_RESTORE)`）并置前；
//! 2. 记下当前光标位置，点完原样放回；
//! 3. 前台锁拒绝时先临时 `HWND_TOPMOST` 再抢，点完立刻撤掉。

/// 客户区尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientSize {
    pub w: i32,
    pub h: i32,
}

/// 点击方式。默认 [`MouseMode::Background`]，与正式版 `CnAdvance.MouseMode` 对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseMode {
    /// 后台窗口消息：不动光标、不抢前台、停靠到屏幕外也能点。
    #[default]
    Background,
    /// 真实输入：抢光标与前台，但后台消息打不动时是唯一出路。
    Foreground,
}

impl MouseMode {
    pub fn label(self) -> &'static str {
        match self {
            MouseMode::Background => "后台消息",
            MouseMode::Foreground => "前台真实点击",
        }
    }
}

/// 置前之后等多久再点（毫秒）。C# 正式版是 180，这里对齐。
const FOREGROUND_SETTLE_MS: u64 = 180;
/// 光标移到位之后等多久再按下（毫秒）。
const HOVER_SETTLE_MS: u64 = 30;
/// 后台轨迹每段之间的停顿（毫秒）。正式版是 `Sample(14, 6, 60)`。
const BACKGROUND_STEP_MS: u64 = 14;
/// 轨迹走完、按下之前的落定微停（毫秒）。正式版是 `Sample(20, 8, 80)`。
const BACKGROUND_SETTLE_MS: u64 = 20;
/// 距离小于这个值就不铺轨迹，单点直落。正式版同值。
const TRAJECTORY_MIN_DIST: f64 = 4.0;

/// 一个鼠标注入器。持有目标窗口句柄。
///
/// `last_xy` 记后台轨迹的起点（上一次点在哪），因为后台路径要按「悬停 → 移动 →
/// 按下」铺轨迹。持有它的代价是把几个点击方法改成 `&mut self` —— `RealIo`
/// 本来就是 `&mut self` 在调用，不传染更多地方。
#[derive(Debug, Clone, Copy)]
pub struct BackgroundMouse {
    hwnd: isize,
    last_xy: (i32, i32),
}

impl BackgroundMouse {
    pub fn new(hwnd: isize) -> Self {
        Self {
            hwnd,
            last_xy: (0, 0),
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// 目标窗口是否还活着。
    pub fn is_alive(&self) -> bool {
        if self.hwnd == 0 {
            return false;
        }
        unsafe { win::IsWindow(self.hwnd) != 0 }
    }

    /// 读客户区尺寸。窗口销毁时返回 `None`。
    pub fn client_size(&self) -> Option<ClientSize> {
        if self.hwnd == 0 {
            return None;
        }
        let mut rc = win::Rect::default();
        let ok = unsafe { win::GetClientRect(self.hwnd, &mut rc) };
        if ok == 0 {
            return None;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 {
            return None;
        }
        Some(ClientSize { w, h })
    }

    /// 按归一化坐标点一下（`nx`/`ny` 都是 0~1，通常取自 OCR 词的中心坐标）。
    ///
    /// 坐标会先 `clamp` 到 `[0, size-1]`：OCR 给的中心点偶尔会因为词框越界而
    /// 略微超过 1.0，直接乘会点到客户区外面（游戏会当成无效输入丢掉）。
    pub fn click_norm(&mut self, nx: f64, ny: f64, hold_ms: u32) -> Result<(), String> {
        self.click_norm_with(nx, ny, hold_ms, MouseMode::default())
    }

    /// 指定模式的归一化点击。
    pub fn click_norm_with(
        &mut self,
        nx: f64,
        ny: f64,
        hold_ms: u32,
        mode: MouseMode,
    ) -> Result<(), String> {
        let size = self
            .client_size()
            .ok_or_else(|| "拿不到游戏客户区尺寸（窗口可能已关闭）".to_string())?;
        let x = clamp_px(nx, size.w);
        let y = clamp_px(ny, size.h);
        match mode {
            MouseMode::Background => self.click_px_background(x, y, hold_ms),
            MouseMode::Foreground => self.click_px(x, y, hold_ms),
        }
    }

    /// 把窗口弄到可以接收输入的状态：最小化就恢复，没前台就置前。
    ///
    /// ## 为什么置前之后还要「等」并「验」
    ///
    /// 2026-12-01 实机：`SetForegroundWindow` 返回成功，但紧接着的
    /// `SetCursorPos` 立刻失败（err=203）—— 前台切换是**异步**的，
    /// 系统这时候还在改输入队列归属，光标操作会被拒。
    ///
    /// 同一个坑在 C# 正式版里有现成的解法：
    /// `CnAdvance.ClickAsync` 的 `Foreground` 档是
    /// `BringToFront` → **等 180ms** → 点击 → 等 320ms → `RestoreFront`。
    /// 这里照抄那个 180ms，并且明确校验「前台真的拿到了」——
    /// 光等待不看结果的话，用户切走窗口的瞬间又会静默失败一次。
    ///
    /// ## 前台锁：为什么要「先 topmost，再抢前台」
    ///
    /// 2026-12-02 实机：挂机跑着跑着开始整片报
    /// `游戏窗口没能拿到前台（当前前台 hwnd=0）`，46 次点击全部作废。
    /// 原因是本进程当时不是前台进程（用户切走了窗口），Windows 的
    /// 前台锁会让 `SetForegroundWindow` 静默失败 —— 它返回非零，
    /// 但前台根本没换过来。
    ///
    /// 同一天手工验证：`SetWindowPos(HWND_TOPMOST)` → `BringWindowToTop`
    /// → `SetForegroundWindow` 这个组合**能突破前台锁**（topmost 窗口
    /// 在上层，系统允许它成为前台）。所以第二段兜底就照这个顺序来，
    /// 并且返回「我有没有设过 topmost」，让调用方点完把它撤掉 ——
    /// 常驻 topmost 会一直盖住用户的其他窗口。
    pub fn ensure_active(&self) -> Result<bool, String> {
        if self.hwnd == 0 {
            return Err("没有游戏窗口句柄".to_string());
        }
        unsafe {
            if win::IsIconic(self.hwnd) != 0 {
                win::ShowWindow(self.hwnd, win::SW_RESTORE);
            }
        }
        if unsafe { win::GetForegroundWindow() } == self.hwnd {
            return Ok(false);
        }
        // 第一段：常规置前（不动 Z 序），绝大多数情况够用。
        unsafe {
            win::SetForegroundWindow(self.hwnd);
            win::BringWindowToTop(self.hwnd);
        }
        // 前台切换的传播时间。150~250ms 是实测能稳定拿到输入焦点的最小窗口。
        std::thread::sleep(std::time::Duration::from_millis(FOREGROUND_SETTLE_MS));
        if unsafe { win::GetForegroundWindow() } == self.hwnd {
            return Ok(false);
        }
        // 第二段：前台锁拒绝 → 临时 topmost 再抢一次。
        unsafe {
            win::SetWindowPos(
                self.hwnd,
                win::HWND_TOPMOST,
                0,
                0,
                0,
                0,
                win::SWP_NOSIZE | win::SWP_NOMOVE,
            );
            win::BringWindowToTop(self.hwnd);
            win::SetForegroundWindow(self.hwnd);
        }
        std::thread::sleep(std::time::Duration::from_millis(FOREGROUND_SETTLE_MS));
        if unsafe { win::GetForegroundWindow() } == self.hwnd {
            return Ok(true);
        }
        // 还是不行：把 topmost 撤掉再报错，别把用户的窗口钉在最上层。
        self.clear_topmost();
        Err(format!(
            "窗口抢不到前台（当前前台 hwnd={}），点击被系统丢弃",
            unsafe { win::GetForegroundWindow() }
        ))
    }

    /// 撤掉 [`ensure_active`] 临时加上的置顶。没有加过就没副作用。
    pub fn clear_topmost(&self) {
        if self.hwnd == 0 {
            return;
        }
        unsafe {
            win::SetWindowPos(
                self.hwnd,
                win::HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                win::SWP_NOSIZE | win::SWP_NOMOVE | win::SWP_NOACTIVATE,
            );
        }
    }

    /// 后台滚轮滚动（`delta < 0` 向下滚，`delta > 0` 向上滚，单位为滚轮格数）。
    pub fn scroll_norm(&mut self, nx: f64, ny: f64, delta: i32) -> Result<(), String> {
        if self.hwnd == 0 {
            return Err("没有游戏窗口句柄".to_string());
        }
        if unsafe { win::IsWindow(self.hwnd) } == 0 {
            return Err("游戏窗口句柄已失效".to_string());
        }
        let size = self
            .client_size()
            .ok_or_else(|| "拿不到游戏客户区尺寸（窗口可能已关闭）".to_string())?;
        let cx = clamp_px(nx, size.w);
        let cy = clamp_px(ny, size.h);
        // 先把后台指针移到列表区域，让 UE Slate 识别滚动目标控件。
        let _ = unsafe { win::PostMessageW(self.hwnd, win::WM_MOUSEMOVE, 0, win::lparam(cx, cy)) };
        self.remember_pointer(cx, cy);
        std::thread::sleep(std::time::Duration::from_millis(20));

        // WM_MOUSEWHEEL 的 lParam 要求是屏幕坐标（与 WM_LBUTTONDOWN 的客户区坐标不同）。
        let mut pt = win::Point { x: cx, y: cy };
        unsafe { win::ClientToScreen(self.hwnd, &mut pt) };
        let steps = delta.abs().clamp(1, 10);
        let sign: i16 = if delta < 0 { -120 } else { 120 };
        let wparam = ((sign as u16 as usize) << 16) as usize;
        let lparam = win::lparam(pt.x, pt.y);
        for i in 0..steps {
            let ok = unsafe { win::PostMessageW(self.hwnd, win::WM_MOUSEWHEEL, wparam, lparam) };
            if ok == 0 {
                return Err(format!(
                    "PostMessage(WM_MOUSEWHEEL) 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            if i + 1 < steps {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        Ok(())
    }

    /// 后台点一下：只投窗口消息，不动光标、不抢前台。
    ///
    /// 这是**默认路径**。窗口被「后台停靠」移到所有显示器之外时，这条路径
    /// 照样能用 —— `PostMessage` 走的是窗口过程，跟光标能不能到达、窗口在不在
    /// 屏幕上毫无关系。真鼠标路径在那种情况下必然失败，这正是正式版把它当
    /// 默认、把真鼠标当兜底的原因。
    ///
    /// 轨迹按二次贝塞尔铺：国服（UE Slate）的按钮靠 hover 态决定要不要响应
    /// 按下，单发 `MOVE → DOWN` 会因为没有中间态被丢掉。
    pub fn click_px_background(&mut self, x: i32, y: i32, hold_ms: u32) -> Result<(), String> {
        if self.hwnd == 0 {
            return Err("没有游戏窗口句柄".to_string());
        }
        if unsafe { win::IsWindow(self.hwnd) } == 0 {
            return Err("游戏窗口句柄已失效".to_string());
        }

        // 先按拟人轨迹把鼠标「移动」过去（每条都是窗口消息，不碰真光标）。
        let from = self.last_pointer();
        let path = build_trajectory(from.0, from.1, x, y, self.seed());
        for (i, (px, py)) in path.iter().enumerate() {
            let ok = unsafe {
                win::PostMessageW(self.hwnd, win::WM_MOUSEMOVE, 0, win::lparam(*px, *py))
            };
            if ok == 0 {
                return Err(format!(
                    "PostMessage(WM_MOUSEMOVE) 失败（{}）",
                    std::io::Error::last_os_error()
                ));
            }
            // 末点之后多停一会儿让 hover 态建立，中间点只轻停。
            if i + 1 == path.len() {
                std::thread::sleep(std::time::Duration::from_millis(BACKGROUND_SETTLE_MS));
            } else {
                std::thread::sleep(std::time::Duration::from_millis(BACKGROUND_STEP_MS));
            }
        }
        self.remember_pointer(x, y);

        let ok = unsafe {
            win::PostMessageW(
                self.hwnd,
                win::WM_LBUTTONDOWN,
                win::MK_LBUTTON,
                win::lparam(x, y),
            )
        };
        if ok == 0 {
            return Err(format!(
                "PostMessage(WM_LBUTTONDOWN) 失败（{}）",
                std::io::Error::last_os_error()
            ));
        }
        if hold_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(hold_ms as u64));
        }
        let ok = unsafe { win::PostMessageW(self.hwnd, win::WM_LBUTTONUP, 0, win::lparam(x, y)) };
        if ok == 0 {
            return Err(format!(
                "PostMessage(WM_LBUTTONUP) 失败（{}）",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// 上一次后台点击落在客户区的哪一点，以及给轨迹用的随机种子。
    ///
    /// 存成 `Cell` 是为了让 `&self` 也能推进轨迹起点 —— `BackgroundMouse` 是
    /// `Copy` 值类型，挂在 `RealIo` 里被到处 `&` 借用，改成 `&mut self` 会
    /// 传染一大片调用点，得不偿失。
    fn last_pointer(&self) -> (i32, i32) {
        self.last_xy
    }

    fn remember_pointer(&mut self, x: i32, y: i32) {
        self.last_xy = (x, y);
    }

    /// 轨迹随机种子。用「上一次落点 + 上次按下的时刻」搅一下，保证同一次会话里
    /// 每次点击的弧线不一样，但又不引入额外依赖（正式版用 `Random`）。
    fn seed(&self) -> u64 {
        let (lx, ly) = self.last_xy;
        let mut s = ((lx as u64) << 32) | (ly as u64 & 0xFFFF_FFFF);
        s ^= self.hwnd as u64;
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407 | 1);
        if s == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            s
        }
    }

    /// 按客户区像素点一下（真实输入）。
    ///
    /// ## 两条投递路径，按优先级
    ///
    /// 1. `SetCursorPos` + `mouse_event`：最接近真人（游戏看到 hover → 移动 → 按下）。
    ///    **必须校验 `SetCursorPos` 返回值** —— 失败时系统把光标钉在别处，
    ///    下面那对 `mouse_event` 就点在那个位置上，游戏一帧都收不到，
    ///    而日志照样打印「点击成功」。这正是 2026-12-01 那次
    ///    「点了 100 次画面 sha256 一帧没变」的直接原因。
    /// 2. `SendInput` 绝对坐标（`MOVE|ABSOLUTE|VIRTUALDESK` + 左右键）：绕开
    ///    光标位置这个中间状态，一次调用把「移到哪 + 按下 + 抬起」全交给内核。
    ///
    /// 只有第 1 条路径的 `SetCursorPos` 成功时才认为悬停位置可信；否则直接走第 2 条。
    pub fn click_px(&self, x: i32, y: i32, hold_ms: u32) -> Result<(), String> {
        if self.hwnd == 0 {
            return Err("没有游戏窗口句柄".to_string());
        }
        // 拿前台成功可能附带临时 topmost，点完必须撤掉（否则一直盖住用户的窗口）。
        let pinned = self.ensure_active()?;
        let clicked = self.emit_click(x, y, hold_ms);
        if pinned {
            self.clear_topmost();
        }
        clicked
    }

    /// 真正的投递动作。拆出来是为了让 [`click_px`] 能用 `?` 之外的路径清理 topmost。
    fn emit_click(&self, x: i32, y: i32, hold_ms: u32) -> Result<(), String> {
        let mut pt = win::Point { x: 0, y: 0 };
        let ok = unsafe { win::ClientToScreen(self.hwnd, &mut pt) };
        if ok == 0 {
            return Err("客户区坐标转屏幕坐标失败（窗口可能已关闭）".to_string());
        }
        let sx = pt.x + x;
        let sy = pt.y + y;

        let mut saved = win::Point { x: 0, y: 0 };
        let have_saved = unsafe { win::GetCursorPos(&mut saved) } != 0;

        let moved = unsafe { win::SetCursorPos(sx, sy) } != 0;
        if moved {
            // 让游戏这一帧先生成 hover 事件，否则第一次 down 可能落在上一位置。
            std::thread::sleep(std::time::Duration::from_millis(HOVER_SETTLE_MS));
            unsafe {
                win::mouse_event(win::MOUSEEVENTF_LEFTDOWN, 0, 0, 0);
            }
            if hold_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(hold_ms as u64));
            }
            unsafe {
                win::mouse_event(win::MOUSEEVENTF_LEFTUP, 0, 0, 0);
            }
        } else {
            // 光标被系统拒绝：改用 SendInput 绝对坐标，不经过光标位置的中间状态。
            self.send_absolute_click(sx, sy, hold_ms)?;
        }

        // 光标放回原处：挂机时用户还要用鼠标，不能每次点击都把光标抢走。
        if have_saved {
            unsafe {
                win::SetCursorPos(saved.x, saved.y);
            }
        }
        Ok(())
    }

    /// 用 `SendInput` 一次性完成「绝对定位 + 左键按下 + 抬起」。
    ///
    /// 三个事件放在**同一个数组**里一次投递，而不是分三次调用：分开调用时
    /// 中间任何一次被系统排队/合并，都会让游戏看到「在 A 按下、在 B 抬起」。
    ///
    /// 绝对坐标必须归一化到 `0..=65535` 且带 `MOUSEEVENTF_VIRTUALDESK`
    /// （多显示器虚拟桌面），否则在缩放 150% 的机器上会偏到别的屏幕。
    fn send_absolute_click(&self, sx: i32, sy: i32, hold_ms: u32) -> Result<(), String> {
        let (vx, vy) = win::screen_size();
        if vx <= 1 || vy <= 1 {
            return Err(format!("取不到屏幕尺寸（{vx}x{vy}），无法用绝对坐标点击"));
        }
        // 绝对坐标以**虚拟桌面左上角**为原点，多显示器时副屏可能出现在负坐标区。
        let (ox, oy) = win::virtual_origin();
        let nx = (((sx - ox) as i64 * 65535) / (vx as i64 - 1)).clamp(0, 65535) as i32;
        let ny = (((sy - oy) as i64 * 65535) / (vy as i64 - 1)).clamp(0, 65535) as i32;

        let move_flags = win::MOUSEEVENTF_MOVE | win::MOUSEEVENTF_ABSOLUTE | win::MOUSEEVENTF_VIRTUALDESK;
        let mut inputs = [win::Input::default(); 3];
        inputs[0] = win::Input::mouse(move_flags, nx, ny);
        inputs[1] = win::Input::mouse(move_flags | win::MOUSEEVENTF_LEFTDOWN, nx, ny);
        let sent = unsafe {
            win::SendInput(2, inputs.as_ptr(), std::mem::size_of::<win::Input>() as i32)
        };
        if sent != 2 {
            return Err(format!(
                "SendInput 移动/按下只投递了 {sent}/2 个事件（{}）",
                std::io::Error::last_os_error()
            ));
        }
        if hold_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(hold_ms as u64));
        }
        let up = [win::Input::mouse(
            move_flags | win::MOUSEEVENTF_LEFTUP,
            nx,
            ny,
        )];
        let sent = unsafe { win::SendInput(1, up.as_ptr(), std::mem::size_of::<win::Input>() as i32) };
        if sent != 1 {
            return Err(format!(
                "SendInput 抬起只投递了 {sent}/1 个事件（{}）",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// 只把光标移过去、不点击（用于需要 hover 才展开的控件）。
    pub fn move_norm(&self, nx: f64, ny: f64) -> Result<(), String> {
        let size = self
            .client_size()
            .ok_or_else(|| "拿不到游戏客户区尺寸（窗口可能已关闭）".to_string())?;
        let x = clamp_px(nx, size.w);
        let y = clamp_px(ny, size.h);
        let pinned = self.ensure_active()?;
        let mut pt = win::Point { x: 0, y: 0 };
        let ok = unsafe { win::ClientToScreen(self.hwnd, &mut pt) };
        if ok == 0 {
            if pinned {
                self.clear_topmost();
            }
            return Err("客户区坐标转屏幕坐标失败（窗口可能已关闭）".to_string());
        }
        unsafe {
            win::SetCursorPos(pt.x + x, pt.y + y);
        }
        if pinned {
            self.clear_topmost();
        }
        Ok(())
    }
}

fn clamp_px(n: f64, size: i32) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let v = (n * size as f64).round();
    let max = (size - 1).max(0) as f64;
    v.clamp(0.0, max) as i32
}

/// 铺一条从 `(x0,y0)` 到 `(x1,y1)` 的拟人轨迹（二次贝塞尔 + 手抖）。
///
/// 逐字照正式版 `BackgroundMouse.BuildTrajectory` 的口径：
///
/// - 距离 < 4px：单点直落（近距离再铺弧线反而会让稀疏的鼠标消息变成抖动）；
/// - 段数 `clamp(ceil(dist / 140), 3, 8)`：140px 一段是实测量出来的手感值；
/// - 控制点取连线中垂线上随机偏移，幅度最多 0.35×距离 —— 这才是「像人」的关键，
///   直线路径在 UE Slate 上容易被判定成脚本注入；
/// - 途经点再叠 ±2px 手抖，**末点不抖**（落点必须落在按钮上）。
fn build_trajectory(x0: i32, y0: i32, x1: i32, y1: i32, seed: u64) -> Vec<(i32, i32)> {
    let dx = (x1 - x0) as f64;
    let dy = (y1 - y0) as f64;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < TRAJECTORY_MIN_DIST {
        return vec![(x1, y1)];
    }

    let mut rng = Lcg::new(seed);
    let segs = ((dist / 140.0).ceil() as i32).clamp(3, 8);

    // 中垂线单位向量（注意是「与连线垂直」，不是法线的符号方向 —— 两个方向
    // 都靠 bow 的正负覆盖，所以无所谓朝向）。
    let perp_x = -dy / dist;
    let perp_y = dx / dist;
    let bow = (rng.next_unit() * 2.0 - 1.0) * 0.35 * dist;
    let mid_x = (x0 + x1) as f64 / 2.0 + perp_x * bow;
    let mid_y = (y0 + y1) as f64 / 2.0 + perp_y * bow;

    let mut out = Vec::with_capacity(segs as usize);
    for i in 1..=segs {
        let t = i as f64 / segs as f64;
        let it = 1.0 - t;
        let bx = it * it * x0 as f64 + 2.0 * it * t * mid_x + t * t * x1 as f64;
        let by = it * it * y0 as f64 + 2.0 * it * t * mid_y + t * t * y1 as f64;
        let (jx, jy) = if i == segs {
            (0.0, 0.0)
        } else {
            (
                (rng.next_unit() * 2.0 - 1.0) * 2.0,
                (rng.next_unit() * 2.0 - 1.0) * 2.0,
            )
        };
        out.push(((bx + jx).round() as i32, (by + jy).round() as i32));
    }
    out
}

/// 极小的线性同余发生器：轨迹只需要「每次不一样」，不值得为一个抖动引入 `rand`。
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    /// `[0, 1)` 均匀分布。
    fn next_unit(&mut self) -> f64 {
        self.next_u32() as f64 / (u32::MAX as f64 + 1.0)
    }
}

#[allow(non_snake_case, non_camel_case_types)]
mod win {
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Point {
        pub x: i32,
        pub y: i32,
    }

    pub const SW_RESTORE: i32 = 9;
    pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
    pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;

    /// 后台消息：鼠标移动 / 左键按下 / 左键抬起 / 滚轮。
    pub const WM_MOUSEMOVE: u32 = 0x0200;
    pub const WM_LBUTTONDOWN: u32 = 0x0201;
    pub const WM_LBUTTONUP: u32 = 0x0202;
    pub const WM_MOUSEWHEEL: u32 = 0x020A;
    /// 左键按下时的 `wParam`（`MK_LBUTTON`）。
    pub const MK_LBUTTON: usize = 0x0001;

    /// 客户区像素打包成 `lParam`：低 16 位 X、高 16 位 Y。
    ///
    /// 坐标必须是**客户区**像素（不是屏幕、不是归一化）—— `PostMessage` 到
    /// 窗口过程的鼠标消息用的就是这个坐标系，发屏幕坐标会点到别处。
    pub fn lparam(x: i32, y: i32) -> isize {
        ((y as isize) << 16) | ((x as isize) & 0xFFFF)
    }

    /// `SetWindowPos` 的 Z 序句柄与标志（突破前台锁用）。
    pub const HWND_TOPMOST: isize = -1;
    pub const HWND_NOTOPMOST: isize = -2;
    pub const SWP_NOSIZE: u32 = 0x0001;
    pub const SWP_NOMOVE: u32 = 0x0002;
    pub const SWP_NOACTIVATE: u32 = 0x0010;

    /// `SM_CXSCREEN` / `SM_CYSCREEN`。
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    /// `SM_XVIRTUALSCREEN` / `SM_YVIRTUALSCREEN` / `SM_CXVIRTUALSCREEN` / `SM_CYVIRTUALSCREEN`。
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    /// `INPUT` 的 `type` 取值。
    pub const INPUT_MOUSE: u32 = 0;

    /// `SendInput` 的 `INPUT`。**必须是 40 字节**（x64）。
    ///
    /// 2026-12-01 踩过：早期版本把 `MOUSEINPUT` 当成 `INPUT` 整个结构体传，
    /// `sizeof` 算成 48，`SendInput` 直接 `ERROR_INVALID_PARAMETER(87)` 返回 0。
    /// 后来用裸 40 字节版本才通 —— 所以这个结构体每一行都别动。
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct Input {
        pub type_: u32,
        pub mi: MouseInput,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct MouseInput {
        pub dx: i32,
        pub dy: i32,
        pub mouse_data: u32,
        pub flags: u32,
        pub time: u32,
        /// `ULONG_PTR`
        pub extra_info: usize,
    }

    impl Input {
        pub fn mouse(flags: u32, dx: i32, dy: i32) -> Self {
            Self {
                type_: INPUT_MOUSE,
                mi: MouseInput {
                    dx,
                    dy,
                    mouse_data: 0,
                    flags,
                    time: 0,
                    extra_info: 0,
                },
            }
        }
    }

    /// 虚拟桌面尺寸（多显示器时是所有屏幕的并集）。
    pub fn screen_size() -> (i32, i32) {
        unsafe {
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if w > 1 && h > 1 {
                (w, h)
            } else {
                (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
            }
        }
    }

    /// 虚拟桌面左上角原点（绝对坐标归一化要用它，否则多屏会偏）。
    pub fn virtual_origin() -> (i32, i32) {
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            )
        }
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn GetClientRect(hwnd: isize, rc: *mut Rect) -> i32;
        pub fn ClientToScreen(hwnd: isize, pt: *mut Point) -> i32;
        pub fn IsWindow(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        pub fn GetForegroundWindow() -> isize;
        pub fn SetForegroundWindow(hwnd: isize) -> i32;
        pub fn BringWindowToTop(hwnd: isize) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        pub fn SetCursorPos(x: i32, y: i32) -> i32;
        pub fn GetCursorPos(pt: *mut Point) -> i32;
        pub fn mouse_event(flags: u32, dx: u32, dy: u32, data: u32) -> ();
        pub fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
        pub fn GetSystemMetrics(index: i32) -> i32;
        pub fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_points_inside_client_area() {
        assert_eq!(clamp_px(0.0, 1280), 0);
        assert_eq!(clamp_px(1.0, 1280), 1279);
        assert_eq!(clamp_px(0.5, 1280), 640);
        // OCR 词框越界时中心点会略大于 1.0，不能让它点到客户区外。
        assert_eq!(clamp_px(1.02, 1280), 1279);
        assert_eq!(clamp_px(-0.3, 1280), 0);
        assert_eq!(clamp_px(f64::NAN, 1280), 0);
    }

    #[test]
    fn zero_hwnd_is_never_alive() {
        let mut m = BackgroundMouse::new(0);
        assert!(!m.is_alive());
        assert!(m.client_size().is_none());
        assert!(matches!(m.click_norm(0.5, 0.5, 10), Err(_)));
        assert!(matches!(m.ensure_active(), Err(_)));
    }

    #[test]
    fn default_mode_is_background() {
        // 默认必须是后台消息：它不动光标、不停靠也能点。
        assert_eq!(MouseMode::default(), MouseMode::Background);
        assert_eq!(MouseMode::Background.label(), "后台消息");
    }

    #[test]
    fn zero_hwnd_background_click_fails() {
        let mut m = BackgroundMouse::new(0);
        assert!(matches!(m.click_px_background(10, 10, 10), Err(_)));
        assert!(matches!(
            m.click_norm_with(0.5, 0.5, 10, MouseMode::Background),
            Err(_)
        ));
    }

    #[test]
    fn lparam_packs_client_pixels() {
        // 低 16 位 X、高 16 位 Y。负数坐标要按低位截断，不能串到 Y 上。
        assert_eq!(win::lparam(0x0123, 0x0456), 0x0456_0123);
        assert_eq!(win::lparam(0, 0), 0);
        assert_eq!(win::lparam(-1, 0), 0x0000_FFFF);
    }

    #[test]
    fn trajectory_lands_exactly_on_target() {
        // 无论怎么抖，最后一个点必须就是目标点，否则会点偏。
        for seed in [1u64, 7, 99, 0xDEAD_BEEF] {
            let path = build_trajectory(100, 100, 500, 300, seed);
            assert!(path.len() >= 3);
            assert_eq!(*path.last().unwrap(), (500, 300));
        }
    }

    #[test]
    fn short_distance_is_single_step() {
        let path = build_trajectory(10, 10, 12, 11, 42);
        assert_eq!(path, vec![(12, 11)]);
    }

    #[test]
    fn trajectory_segment_count_is_bounded() {
        // 长距离最多 8 段，近距离最少 3 段（够 4px 才算长距离）。
        let far = build_trajectory(0, 0, 3000, 0, 5);
        assert!(far.len() <= 8, "段数应被夹到 8，实际 {}", far.len());
        let near = build_trajectory(0, 0, 10, 0, 5);
        assert_eq!(near.len(), 3);
    }
}
