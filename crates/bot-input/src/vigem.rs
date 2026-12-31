//! ViGEm 虚拟手柄后端。对应 C# `Core/Input/VigemPad.cs`（249 行）。
//!
//! 走 `vigem-client` crate 而不是手写 SetupAPI/IOCTL：
//! ViGEm 的 FFI 涉及设备枚举、bus 绑定、IOCTL 结构体，手写极易出错且难调试；
//! 用现成 crate 后只剩「连 bus → 插虚拟手柄 → 发 XGamepad」三步。
//!
//! 前置：装有 ViGEmBus 驱动（本机 `ViGEmBus.sys` 已确认存在）。
//! 缺驱动时构造失败并给出明确错误，**不静默降级**——否则用户会以为挂机在跑。

use std::borrow::Borrow;
use std::thread;
use std::time::Duration;

use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

use crate::{Button, PadBackend};

/// Xbox 360 虚拟手柄。
pub struct VigemPad {
    target: Xbox360Wired<Client>,
    /// 当前按下的键（按键可能是组合，比如「RT + A」）。
    held: Vec<Button>,
    /// 显式设定的左摇杆位置（槽位归属判定用的微码走这里）。
    stick: (i16, i16),
    /// 显式设定的右摇杆位置（国服我的联赛「右拨换面板」走这里）。
    rstick: (i16, i16),
    /// 插上以后被系统分到的 XInput 槽位（探测不到时是 `None`）。
    user_index: Option<u32>,
    temporary_targets: usize,
}

/// 分配与最终核验使用不同的小幅标记。实机 XInput 在死区内仍回报原值。
pub const IDENTITY_CODE: i16 = -713;

const ALLOCATION_MARKER: (i16, i16) = (137, -211);
const ENUMERATION_TIMEOUT_MS: u64 = 1800;
/// 微码轮询步长。
pub const WITNESS_POLL_INTERVAL_MS: u64 = 40;
/// 单次探测最长等待微码回读的窗口。
pub const WITNESS_MAX_WAIT_MS: u64 = 480;
/// slot0 被占时最多等它释放多久（正式版 `VigemPad.SlotZeroGraceMs`）。
pub const SLOT_ZERO_GRACE_MS: u64 = 5000;
/// 等 slot0 释放时的轮询步长。
pub const SLOT_ZERO_POLL_MS: u64 = 150;

/// Windows 可能把首个目标反复分配到后序槽位，即使 0 空闲。
/// 只保留本程序创建的目标，直到取得 0 或确认不能继续。退出时自动释放临时设备。
fn allocate_player_one<T>(
    mut plug: impl FnMut() -> Result<T, String>,
    index: impl Fn(&T) -> Option<u32>,
    occupied: impl Fn() -> bool,
) -> Result<(T, usize), String> {
    let mut held = Vec::new();
    let mut seen = [false; 4];
    loop {
        let pad = plug()?;
        let Some(slot @ 1..=3) = index(&pad) else {
            return Ok((pad, held.len()));
        };
        if seen[slot as usize] || held.len() == 3 || occupied() {
            return Ok((pad, held.len()));
        }
        seen[slot as usize] = true;
        held.push(pad);
    }
}

/// 只打开总线，不插入任何设备。驱动文件存在并不表示服务可用。
pub fn bus_available() -> bool {
    Client::connect().is_ok()
}

impl VigemPad {
    /// 连接 ViGEm bus 并插入一个虚拟 Xbox 360 手柄。
    ///
    /// 失败原因通常是：驱动没装、服务没起、或虚拟手柄槽位已满。
    pub fn connect() -> Result<Self, String> {
        Self::connect_with(false)
    }

    /// 连接，并可选地**允许 slot0 已被真实手柄占用**。
    ///
    /// ## 为什么默认要等 slot0
    ///
    /// eFootball 只认玩家 1（双控制器实测）。真实手柄占着 slot0 时，虚拟手柄会落到
    /// slot1，游戏对 bot 的按键完全无响应 —— 现场表现是「挂机在跑、画面一动不动」，
    /// 排查时最容易跑偏到「DLL 没投放」「按键映射错」上。
    /// 所以默认顺序是：先给真实手柄 5 秒让路窗口，超时了才抛错让用户处理。
    ///
    /// `allow == true` 是「让路重连」场景用的：此时真实手柄已经被禁用过一轮，
    /// 我们就是要它插进去抢槽，再等 5 秒只会白等。
    pub fn connect_with(allow_slot0_occupied: bool) -> Result<Self, String> {
        if !allow_slot0_occupied {
            wait_slot_zero_free(SLOT_ZERO_GRACE_MS)?;
        }

        let (mut pad, temporary) = allocate_player_one(
            Self::plug_one, Self::user_index, slot0_occupied,
        )?;
        if temporary != 0 {
            // 临时目标已释放，等设备变更收敛后再读取实际槽位。
            thread::sleep(Duration::from_millis(500));
            pad.probe_slot(ALLOCATION_MARKER, ENUMERATION_TIMEOUT_MS)?;
        }
        pad.temporary_targets = temporary;
        Ok(pad)
    }

    pub fn temporary_targets(&self) -> usize {
        self.temporary_targets
    }

    fn plug_one() -> Result<Self, String> {
        let client = Client::connect()
            .map_err(|e| format!("连接 ViGEm bus 失败（驱动未装或服务未启动）：{e}"))?;
        let mut target = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
        target
            .plugin()
            .map_err(|e| format!("插入虚拟手柄失败：{e}"))?;
        target
            .wait_ready()
            .map_err(|e| format!("虚拟手柄未就绪：{e}"))?;

        // 以 XInput 实际枚举为准。ViGEmBus 可能在目标落到玩家 2 时仍返回 0。
        let mut pad = Self {
            target,
            held: Vec::new(),
            stick: (0, 0),
            rstick: (0, 0),
            user_index: None,
            temporary_targets: 0,
        };
        pad.probe_slot(ALLOCATION_MARKER, ENUMERATION_TIMEOUT_MS)?;
        Ok(pad)
    }

    /// 返回同一轮玩家 1 的读数，并保存本设备实际落槽。读回失败也要让摇杆回中。
    fn probe_slot(
        &mut self,
        marker: (i16, i16),
        timeout_ms: u64,
    ) -> Result<Option<(i16, i16)>, String> {
        self.user_index = None;
        let mut zero = None;
        let mut sent = false;
        let mut failure = None;
        for round in 0..timeout_ms.div_ceil(WITNESS_POLL_INTERVAL_MS) {
            if !sent || round % 3 == 0 {
                // 插入初期即使提交成功，首帧也可能早于 XInput 枚举。未回读时每 120ms 重发。
                failure = self.set_left_stick(marker.0, marker.1).err();
                sent = failure.is_none();
            }
            thread::sleep(Duration::from_millis(WITNESS_POLL_INTERVAL_MS));
            if !sent {
                continue;
            }
            let states = std::array::from_fn::<_, 4, _>(|i| {
                xi::get(i as u32).map(|s| (s.gamepad.thumb_lx, s.gamepad.thumb_ly))
            });
            zero = states[0];
            if let Some(index) = states.iter().position(|&xy| xy == Some(marker)) {
                self.user_index = Some(index as u32);
                break;
            }
        }
        let reset = self.set_left_stick(0, 0);
        if let Some(error) = failure {
            return Err(format!("ViGEm 写入槽位探测失败：{error}"));
        }
        reset.map_err(|e| format!("ViGEm 摇杆回中失败：{e}"))?;
        if self.user_index.is_some() && !self.wait_for_report() {
            return Err("ViGEm 标记已送达，但 XInput 未读到摇杆回中".into());
        }
        Ok(zero)
    }

    /// 手柄是否真的插上了（供 UI 显示）。
    pub fn is_attached(&self) -> bool {
        self.target.is_attached()
    }

    /// 系统把虚拟手柄分到了哪个 XInput 槽位（`None` = 还没探测到）。
    pub fn user_index(&self) -> Option<u32> {
        self.user_index
    }

    /// 显式设定左摇杆位置。槽位判定（微码）与「跑动」都走这里。
    pub fn set_left_stick(&mut self, x: i16, y: i16) -> Result<(), String> {
        self.stick = (x, y);
        self.send_state()
    }

    /// 显式设定右摇杆位置。
    ///
    /// 国服我的联赛主页「右拨换右侧面板」用它。与左摇杆分开存：
    /// 槽位微码写左摇杆，若共用一个字段，拨完面板右摇杆归零会把微码一起冲掉，
    /// 下一次槽位见证就会误判「虚拟手柄不在 slot0」。
    pub fn set_right_stick(&mut self, x: i16, y: i16) -> Result<(), String> {
        self.rstick = (x, y);
        self.send_state()
    }

    /// 把按键列表转成 XGamepad 状态（测试与「摇杆中位」路径用）。
    ///
    /// 注意：`XButtons` 是位标志，`left_trigger`/`thumb_ly` 是模拟量，
    /// 两者不能混——C# 侧也是分开写的。
    #[cfg(test)]
    fn to_gamepad(buttons: &[Button]) -> XGamepad {
        Self::to_gamepad_xy(buttons, 0, 0)
    }

    /// 带显式摇杆位置的版本（槽位微码需要把 LX/LY 同时打成一个精确值）。
    ///
    /// 只在测试里用 —— 生产路径统一走 [`Self::to_gamepad_full`]（四个轴全显式）。
    /// 留在 `cfg(test)` 里是为了让「左右分开两个字段」这个不变量能被断言。
    #[cfg(test)]
    fn to_gamepad_xy(buttons: &[Button], lx: i16, ly: i16) -> XGamepad {
        Self::to_gamepad_full(buttons, lx, ly, 0, 0)
    }

    /// 四个摇杆轴全显式的版本（右摇杆拨动需要）。
    fn to_gamepad_full(buttons: &[Button], lx: i16, ly: i16, rx: i16, ry: i16) -> XGamepad {
        let mut mask: u16 = 0;
        let mut right_trigger = 0u8;
        let mut thumb_lx = lx;
        let mut thumb_ly = ly;

        for b in buttons {
            match b {
                Button::RT => right_trigger = 255,
                Button::LeftStick => {
                    if thumb_ly == 0 {
                        thumb_ly = 32767;
                    }
                    if thumb_lx == 0 {
                        thumb_lx = 0;
                    }
                }
                other => {
                    if let Some(bit) = other.bit() {
                        mask |= bit;
                    }
                }
            }
        }

        XGamepad {
            buttons: XButtons(mask),
            left_trigger: 0,
            right_trigger,
            thumb_lx,
            thumb_ly,
            thumb_rx: rx,
            thumb_ry: ry,
        }
    }

    fn wait_for_report(&self) -> bool {
        let Some(slot) = self.user_index else { return false };
        let expected = Self::to_gamepad_full(&self.held, self.stick.0, self.stick.1, self.rstick.0, self.rstick.1);
        for _ in 0..20 {
            if let Some(state) = xi::get(slot) {
                let pad = state.gamepad;
                if pad.buttons == expected.buttons.raw
                    && pad.right_trigger == expected.right_trigger
                    && (pad.thumb_lx, pad.thumb_ly) == (expected.thumb_lx, expected.thumb_ly)
                {
                    return true;
                }
            }
            thread::sleep(Duration::from_millis(4));
        }
        false
    }

    fn send_state(&mut self) -> Result<(), String> {
        let pad = Self::to_gamepad_full(&self.held, self.stick.0, self.stick.1, self.rstick.0, self.rstick.1);
        self.target
            .update(&pad)
            .map_err(|e| format!("发送手柄状态失败：{e}"))
    }

    /// 按下某个键并**保持**（不自动松开）。
    ///
    /// 与 	ap 的区别：	ap 是「按下→保持→松开」原子操作，
    /// 外部读不到中间状态。这个方法让人能在按住期间用 XInput 读回验证
    /// ——那是「按键真的送达」的唯一确证。
    pub fn press(&mut self, button: Button) -> Result<(), String> {
        if !self.held.contains(&button) {
            self.held.push(button);
        }
        self.send_state()
    }

    /// 松开某个键。
    pub fn release(&mut self, button: Button) -> Result<(), String> {
        self.held.retain(|b| *b != button);
        self.send_state()
    }

    /// 全部松开（停止挂机时调用，避免手柄卡在按下的状态）。
    pub fn release_all(&mut self) -> Result<(), String> {
        self.held.clear();
        // 右摇杆也要归零：拨到一半被中止时，摇杆会一直偏着，
        // 游戏里菜单会自己往下滚（比按键卡住更难看）。左摇杆不动——
        // 它可能正被槽位微码占着。
        self.rstick = (0, 0);
        self.send_state()
    }
}

impl Drop for VigemPad {
    fn drop(&mut self) {
        // 退出时先归零全部按键与双摇杆并留出短暂驱动刷出窗口，再拔掉虚拟设备：
        // 避免残留微码/按键状态或 0ms 瞬断在游戏侧 XInput 轮询线程里引发异常。
        self.stick = (0, 0);
        let _ = self.release_all();
        thread::sleep(Duration::from_millis(40));
        let _ = self.target.unplug();
    }
}

impl PadBackend for VigemPad {
    fn tap(&mut self, button: Button, hold_ms: u32) -> Result<(), String> {
        if let Err(error) = self.press(button) {
            let _ = self.release(button);
            return Err(error);
        }
        // 按键在游戏主线程两次采样之间可能被吞。确认 Windows 实际收到按下帧，
        // 再开始计算按住时长。无论回读结果如何，都要发送松开帧。
        let pressed = self.wait_for_report();
        if pressed {
            thread::sleep(Duration::from_millis(hold_ms as u64));
        }

        self.release(button)?;
        let released = self.wait_for_report();
        if !pressed || !released {
            return Err(format!(
                "ViGEm {} 未通过 XInput 回读（槽位 {:?}，按下={pressed}，松开={released}，{}）",
                button.label(), self.user_index, describe_slots()
            ));
        }
        Ok(())
    }

    fn name(&self) -> &'static str {
        "ViGEm"
    }

    /// 右摇杆拨动（正式版 `Pad.RsFlick` → `FlickRightStickAsync(dir, 160, 200)`）。
    ///
    /// 三步一步都不能少：推满偏 → 按住 → **归零**。归零漏了，摇杆会一直偏着，
    /// 游戏里右侧面板会连续切换（实机上表现为面板疯狂左右跳）。
    fn flick_right_stick(
        &mut self,
        dir: crate::RightStickDir,
        hold_ms: u32,
    ) -> Result<(), String> {
        let (x, y) = dir.xy();
        self.set_right_stick(x, y)?;
        thread::sleep(Duration::from_millis(hold_ms as u64));
        self.set_right_stick(0, 0)
    }

    /// 松开所有还按着的键，再推一帧全零状态。
    ///
    /// 为什么不能只清 `held` 就完事：虚拟手柄的状态是**推**出去的，
    /// 最后一个按下那一帧只要没被全零帧覆盖，游戏里就一直按着。
    fn reset(&mut self) -> Result<(), String> {
        self.release_all()
    }

    fn is_real(&self) -> bool {
        true
    }
}

/// 让 `Borrow<Client>` 约束可满足（`Xbox360Wired` 需要它）。
#[allow(dead_code)]
fn _assert_borrow<C: Borrow<Client>>(_: &Xbox360Wired<C>) {}

// ── XInput 只读探测（槽位归属判定的唯一凭据）─────────────────────────────────

/// 直接 FFI，不引依赖：整个判定只需要一个 `XInputGetState`。
#[cfg(windows)]
mod xi {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct Gamepad {
        pub buttons: u16,
        pub left_trigger: u8,
        pub right_trigger: u8,
        pub thumb_lx: i16,
        pub thumb_ly: i16,
        pub thumb_rx: i16,
        pub thumb_ry: i16,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct State {
        pub packet: u32,
        pub gamepad: Gamepad,
    }

    #[cfg_attr(target_env = "msvc", link(name = "xinput"))]
    #[cfg_attr(not(target_env = "msvc"), link(name = "xinput1_4"))]
    extern "system" {
        fn XInputGetState(index: u32, state: *mut State) -> u32;
    }

    /// 读某个槽位。`None` = 该槽位没有设备（ERROR_DEVICE_NOT_CONNECTED = 1167）。
    pub fn get(index: u32) -> Option<State> {
        let mut s = State::default();
        let rc = unsafe { XInputGetState(index, &mut s) };
        if rc == 0 {
            Some(s)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
mod xi {
    #[derive(Default, Clone, Copy)]
    pub struct Gamepad {
        pub buttons: u16,
        pub right_trigger: u8,
        pub thumb_lx: i16,
        pub thumb_ly: i16,
    }
    #[derive(Default, Clone, Copy)]
    pub struct State {
        pub gamepad: Gamepad,
    }
    pub fn get(_index: u32) -> Option<State> {
        None
    }
}

/// slot0 上是否已有设备。
pub fn slot0_occupied() -> bool {
    xi::get(0).is_some()
}

/// 插上虚拟手柄后，哪个槽位是新的（插入前的快照由调用方给）。
///
/// 不用「数数量 +1」那种做法：真实手柄可能同时在槽位重排，数量对比会指错槽。
/// 这里比较 `packet` 以外的存在性快照 —— 插入前后都在的槽位是别人的，
/// 插入前空、插入后有的那个才是我们的。
pub fn find_new_slot(before: &[bool; 4]) -> Option<u32> {
    (0..4u32).find(|i| !before[*i as usize] && xi::get(*i).is_some())
}

/// 当前四个槽位的存在性快照。
pub fn slot_snapshot() -> [bool; 4] {
    [xi::get(0).is_some(), xi::get(1).is_some(), xi::get(2).is_some(), xi::get(3).is_some()]
}

/// 等 slot0 释放，最多等 `grace_ms`。
///
/// 超时不是「失败退出」，而是**给出可执行的处置建议**：XInput 的槽位是按设备给的，
/// 程序问不出「0 号槽是谁」，只能看到「有/没有」。真实手柄占着它时虚拟手柄会落到
/// 后面的槽位，而 eFootball 只认玩家 1。
pub fn wait_slot_zero_free(grace_ms: u64) -> Result<(), String> {
    let deadline = grace_ms;
    let mut waited = 0u64;
    while waited < deadline {
        if !slot0_occupied() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(SLOT_ZERO_POLL_MS));
        waited += SLOT_ZERO_POLL_MS;
    }
    if !slot0_occupied() {
        return Ok(());
    }
    Err(format!(
        "玩家 1（XInput slot 0）仍被占用：真实手柄还占着它，虚拟手柄只能落到玩家 2，\
         游戏不会响应 bot 输入。请关闭手柄电源或拔掉 USB 线后重试\
         （有线手柄在设备管理器里禁用后仍可能被系统认作已连接）。现状：{}",
        describe_slots()
    ))
}

/// 四个槽位的一句话描述，给用户看的（诊断与错误消息共用）。
pub fn describe_slots() -> String {
    let snap = slot_snapshot();
    let mut parts = Vec::new();
    for (i, used) in snap.iter().enumerate() {
        if *used {
            parts.push(format!("slot{i}=有设备"));
        }
    }
    if parts.is_empty() {
        "四个槽位全空".to_string()
    } else {
        parts.join("，")
    }
}

/// 一次微码探测的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WitnessResult {
    /// slot0 上有设备。
    pub slot0_occupied: bool,
    /// slot0 上读回的就是我们的微码（即虚拟手柄占了玩家 1）。
    pub virtual_in_slot0: bool,
    /// slot0 读回的摇杆值（诊断用）。
    pub lx: i16,
    pub ly: i16,
}

impl WitnessResult {
    /// 给日志用的一句话（把读回的数值打出来，便于区分「没打进去」和「被抢槽」）。
    pub fn describe(&self) -> String {
        if !self.slot0_occupied {
            return "玩家 1 探测：空闲".to_string();
        }
        let verdict = if self.virtual_in_slot0 {
            "虚拟手柄在玩家 1"
        } else {
            "玩家 1 是别的设备"
        };
        format!(
            "玩家 1 探测：占用=是，摇杆微码读回=({},{}) 期望({},{}) → {verdict}",
            self.lx, self.ly, IDENTITY_CODE, IDENTITY_CODE
        )
    }
}

/// 纯逻辑：读回值是否等于微码。
pub fn is_identity(s: Option<(i16, i16)>) -> bool {
    matches!(s, Some((lx, ly)) if lx == IDENTITY_CODE && ly == IDENTITY_CODE)
}

// ── 「手柄没让路」的专用上报（对应 C# `PadTakeoverBlockedException`）─────────

/// 错误码前缀：界面用它识别「需要弹窗请用户物理断开手柄」，而不是普通启动失败。
pub const TAKEOVER_BLOCKED_CODE: &str = "[PAD_TAKEOVER_BLOCKED]";

/// 进程退出码：带此码退出 = 手柄未让路，**别自动重启**（用户不动手重试也是白跑）。
pub const TAKEOVER_BLOCKED_EXIT: i32 = 42;

/// 保留具体失败原因，驱动连接失败和槽位冲突需要不同的处置。
pub fn takeover_blocked_message(detail: &str) -> String {
    format!("{TAKEOVER_BLOCKED_CODE} {detail}")
}

/// 消息里是否带错误码（界面据此决定弹窗而不是只写日志）。
pub fn is_takeover_blocked(message: &str) -> bool {
    message.contains(TAKEOVER_BLOCKED_CODE)
}

/// 去掉错误码前缀，拿给用户看的正文。
pub fn strip_takeover_code(message: &str) -> &str {
    match message.find(TAKEOVER_BLOCKED_CODE) {
        Some(i) => message[i + TAKEOVER_BLOCKED_CODE.len()..].trim_start(),
        None => message,
    }
}

/// 纯逻辑：slot0 实际空闲但虚拟手柄尚未落入时，允许断开重连再试一次。
pub fn should_retry_empty_slot0(r: &WitnessResult, attempt: u32) -> bool {
    !r.virtual_in_slot0 && !r.slot0_occupied && attempt < 1
}

/// 纯逻辑：等禁用真实手柄生效时，何时可以结束轮询。
///
/// slot0 空闲立即结束；若设备节点全已禁用且宽限满 6 秒（父设备/驱动注销窗口）
/// 也可结束 —— **不得**在物理节点刚变禁用、slot0 尚未释放的那一毫秒提前跳出。
pub fn should_exit_hide_wait(
    slot0_occupied: bool,
    enabled_physical_nodes: usize,
    elapsed_since_nodes_zero_ms: u64,
) -> bool {
    if !slot0_occupied {
        return true;
    }
    enabled_physical_nodes == 0 && elapsed_since_nodes_zero_ms >= 6000
}

impl VigemPad {
    /// 轮询全部槽位，用微码确认归属。写入失败不能当成实体手柄占位。
    pub fn witness_self(&mut self) -> Result<WitnessResult, String> {
        let zero = self.probe_slot((IDENTITY_CODE, IDENTITY_CODE), WITNESS_MAX_WAIT_MS)?;
        let (lx, ly) = zero.unwrap_or_default();
        Ok(WitnessResult {
            slot0_occupied: zero.is_some(),
            virtual_in_slot0: is_identity(zero),
            lx,
            ly,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires ViGEmBus, does not attach a target"]
    fn live_bus_probe_without_device_changes() {
        assert!(bus_available());
        println!("XInput occupied slots: {:?}", slot_snapshot());
    }

    #[test]
    #[ignore = "temporarily connects a ViGEm target without button presses"]
    fn live_target_readback() {
        let before = slot_snapshot();
        let mut pad = VigemPad::connect_with(true).expect("attach virtual controller");
        println!("before={before:?}, driver slot={:?}, XInput slot={:?}", pad.target.get_user_index(), pad.user_index());
        for axes in [(137, -211), (-53, 97), (0, 0)] {
            pad.set_left_stick(axes.0, axes.1).expect("write stick");
            let mut found = None;
            for _ in 0..25 {
                thread::sleep(Duration::from_millis(40));
                found = (0..4).find(|&i| {
                    !before[i as usize] && xi::get(i).is_some_and(|s| {
                        (s.gamepad.thumb_lx, s.gamepad.thumb_ly) == axes
                    })
                });
                if found.is_some() {
                    break;
                }
            }
            println!("readback {axes:?} on {found:?}, slots={:?}", slot_snapshot());
            assert!(found.is_some());
            assert_eq!(pad.user_index(), found);
            assert!(pad.wait_for_report());
        }
        drop(pad);
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(100));
            if slot_snapshot() == before {
                return;
            }
        }
        assert_eq!(slot_snapshot(), before);
    }

    #[test]
    #[ignore = "temporarily connects ViGEm targets to verify vacant player 1 allocation"]
    fn live_allocate_vacant_player_one() {
        assert_eq!(slot_snapshot(), [false; 4]);
        let mut pad = VigemPad::connect_with(true).unwrap();
        println!("temporary={}, retained={:?}", pad.temporary_targets(), slot_snapshot());
        assert_eq!(slot_snapshot(), [true, false, false, false]);
        assert!(pad.witness_self().unwrap().virtual_in_slot0);
        assert_eq!(pad.user_index(), Some(0));
        drop(pad);
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(100));
            if slot_snapshot() == [false; 4] {
                return;
            }
        }
        assert_eq!(slot_snapshot(), [false; 4]);
    }

    #[test]
    fn vacant_slot_recovery_retains_other_targets_until_zero() {
        use std::rc::Rc;
        let owner = Rc::new(());
        let mut script = [1, 2, 3, 0].into_iter();
        let (pad, count) = allocate_player_one(
            || {
                let slot = script.next().unwrap();
                if slot == 0 {
                    assert_eq!(Rc::strong_count(&owner), 4);
                }
                Ok((slot, owner.clone()))
            },
            |p| Some(p.0),
            || false,
        ).unwrap();
        assert_eq!((pad.0, count), (0, 3));
        assert_eq!(Rc::strong_count(&owner), 2);
    }

    #[test]
    fn allocation_error_drops_temporary_targets() {
        let owner = std::rc::Rc::new(());
        let mut calls = 0;
        let result = allocate_player_one(
            || {
                calls += 1;
                if calls == 3 {
                    return Err("driver error".into());
                }
                Ok((calls, owner.clone()))
            },
            |p| Some(p.0),
            || false,
        );
        assert_eq!(result.unwrap_err(), "driver error");
        assert_eq!(std::rc::Rc::strong_count(&owner), 1);
    }

    #[test]
    fn allocation_stops_at_occupied_unknown_or_repeated_slot() {
        for (slot, busy, count) in [
            (Some(0), false, 0), (Some(1), true, 0), (None, false, 0), (Some(2), false, 1),
        ] {
            let result = allocate_player_one(|| Ok(slot), |s| *s, || busy).unwrap();
            assert_eq!(result, (slot, count));
        }
    }

    #[test]
    fn a_button_maps_to_0x1000() {
        let pad = VigemPad::to_gamepad(&[Button::A]);
        assert_eq!(pad.buttons.raw, 0x1000);
    }

    #[test]
    fn b_button_maps_to_0x2000() {
        let pad = VigemPad::to_gamepad(&[Button::B]);
        assert_eq!(pad.buttons.raw, 0x2000);
    }

    #[test]
    fn combination_ors_bits() {
        let pad = VigemPad::to_gamepad(&[Button::A, Button::B]);
        assert_eq!(pad.buttons.raw, 0x3000);
    }

    #[test]
    fn dpad_bits() {
        assert_eq!(VigemPad::to_gamepad(&[Button::Up]).buttons.raw, 0x0001);
        assert_eq!(VigemPad::to_gamepad(&[Button::Down]).buttons.raw, 0x0002);
        assert_eq!(VigemPad::to_gamepad(&[Button::Left]).buttons.raw, 0x0004);
        assert_eq!(VigemPad::to_gamepad(&[Button::Right]).buttons.raw, 0x0008);
    }

    #[test]
    fn rt_is_analog_not_mask() {
        let pad = VigemPad::to_gamepad(&[Button::RT]);
        assert_eq!(pad.buttons.raw, 0, "RT 不能进位掩码");
        assert_eq!(pad.right_trigger, 255, "RT 是模拟扳机");
    }

    #[test]
    fn left_stick_is_analog_not_mask() {
        let pad = VigemPad::to_gamepad(&[Button::LeftStick]);
        assert_eq!(pad.buttons.raw, 0);
        assert_eq!(pad.thumb_ly, 32767);
    }

    #[test]
    fn empty_is_neutral() {
        let pad = VigemPad::to_gamepad(&[]);
        assert_eq!(pad.buttons.raw, 0);
        assert_eq!(pad.right_trigger, 0);
        assert_eq!(pad.thumb_ly, 0);
        assert_eq!(pad.thumb_lx, 0);
    }

    #[test]
    fn identity_does_not_push_stick_out_of_dead_zone() {
        assert_ne!(IDENTITY_CODE, 0);
        assert!(IDENTITY_CODE.unsigned_abs() < 1000);
    }

    #[test]
    fn identity_match_needs_both_axes_exactly() {
        assert!(is_identity(Some((IDENTITY_CODE, IDENTITY_CODE))));
        // 只中一条轴不够。
        assert!(!is_identity(Some((IDENTITY_CODE, 0))));
        assert!(!is_identity(Some((0, IDENTITY_CODE))));
        assert!(!is_identity(Some((IDENTITY_CODE, IDENTITY_CODE + 1))));
        assert!(!is_identity(None));
    }

    #[test]
    fn witness_description_prints_readback_and_expected() {
        let r = WitnessResult {
            slot0_occupied: true,
            virtual_in_slot0: false,
            lx: 0,
            ly: 0,
        };
        let s = r.describe();
        assert!(s.contains("占用=是"), "{s}");
        assert!(s.contains("(0,0)"), "{s}");
        assert!(s.contains("期望(-713,-713)"), "{s}");
        assert!(s.contains("别的设备"), "{s}");

        let idle = WitnessResult {
            slot0_occupied: false,
            virtual_in_slot0: false,
            lx: 0,
            ly: 0,
        };
        assert_eq!(idle.describe(), "玩家 1 探测：空闲");
    }

    #[test]
    fn retry_only_when_slot0_turned_out_empty() {
        let empty = WitnessResult {
            slot0_occupied: false,
            virtual_in_slot0: false,
            lx: 0,
            ly: 0,
        };
        assert!(should_retry_empty_slot0(&empty, 0));
        // 只重试一次，避免无限「断开→重连」把游戏焦点搅乱。
        assert!(!should_retry_empty_slot0(&empty, 1));
        // slot0 被别人占着时重连没用，得先去禁用真实手柄。
        let occupied = WitnessResult {
            slot0_occupied: true,
            virtual_in_slot0: false,
            lx: 0,
            ly: 0,
        };
        assert!(!should_retry_empty_slot0(&occupied, 0));
    }

    #[test]
    fn hide_wait_exits_early_on_free_slot0_but_not_on_the_first_zero_millisecond() {
        // slot0 空了立刻走。
        assert!(should_exit_hide_wait(false, 3, 0));
        // 节点还是启用状态 → 继续等。
        assert!(!should_exit_hide_wait(true, 2, 9999));
        // 节点全禁用但还没满 6 秒 → 不能提前跳出（父设备/驱动还在注销）。
        assert!(!should_exit_hide_wait(true, 0, 5_999));
        assert!(should_exit_hide_wait(true, 0, 6_000));
    }

    #[test]
    fn analog_stick_does_not_leak_into_the_button_mask() {
        let pad = VigemPad::to_gamepad_xy(&[Button::RT], IDENTITY_CODE, IDENTITY_CODE);
        assert_eq!(pad.buttons.raw, 0);
        assert_eq!(pad.thumb_lx, IDENTITY_CODE);
        assert_eq!(pad.thumb_ly, IDENTITY_CODE);
        assert_eq!(pad.right_trigger, 255);
    }

    #[test]
    fn right_stick_is_independent_from_the_left_stick_microcode() {
        // 槽位见证写的是左摇杆微码；拨右摇杆绝不能把它冲掉，
        // 否则下一轮见证会误判「虚拟手柄不在 slot0」而拆线重连。
        let pad = VigemPad::to_gamepad_full(
            &[],
            IDENTITY_CODE,
            IDENTITY_CODE,
            crate::RightStickDir::Right.xy().0,
            crate::RightStickDir::Right.xy().1,
        );
        assert_eq!(pad.thumb_lx, IDENTITY_CODE);
        assert_eq!(pad.thumb_ly, IDENTITY_CODE);
        assert_eq!(pad.thumb_rx, 26_000);
        assert_eq!(pad.thumb_ry, 0);
        assert_eq!(pad.buttons.raw, 0, "拨摇杆不该动按键位");
    }

    #[test]
    fn flick_values_match_the_official_pad() {
        // 正式版 `IVirtualPad.cs:85` 的 `const short v = 26000`。
        assert_eq!(crate::RightStickDir::Right.xy(), (26_000, 0));
        assert_eq!(crate::RightStickDir::Left.xy(), (-26_000, 0));
        assert_eq!(crate::RightStickDir::Up.xy(), (0, 26_000));
        assert_eq!(crate::RightStickDir::Down.xy(), (0, -26_000));
    }
}
