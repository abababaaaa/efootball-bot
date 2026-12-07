//! `--padtest` 真手柄验证：插虚拟手柄 → 发按键 → 用 XInput 读回确认。
//!
//! ## 为什么需要它
//!
//! 之前验证过两件事：
//! - 能**识别**物理手柄（`bot-padctl` 枚举到 2 个 Xbox 手柄）
//! - 能**禁用**物理手柄而不误伤键鼠
//!
//! 但一直没验证过第三件、也是最关键的一件：**ViGEm 插出来的虚拟手柄
//! 能不能真的让 XInput 读到，并且按键能不能传进去。**
//!
//! 没有这一步，「真实操作」就是未证实的。
//!
//! ## 验证方式
//!
//! ```text
//!   1. 用 XInput 数当前手柄数量（基线）
//!   2. ViGEm 插入虚拟手柄
//!   3. 再数一次 —— 应该 +1
//!   4. 发一个 A 键
//!   5. 用 XInput 读状态 —— wButtons 应该包含 0x1000
//!   6. 松开，再读 —— 应该回到 0
//!   7. 拔掉手柄，再数 —— 应该回到基线
//! ```
//!
//! 这是**闭环验证**：发出去的东西真的被 XInput 看到了。

use std::thread;
use std::time::Duration;

/// XInput 状态读取（直接 FFI，不引依赖）。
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

    /// 读某个 slot 的手柄状态。返回 `None` 表示该 slot 没设备。
    pub fn get(index: u32) -> Option<State> {
        let mut s = State::default();
        let rc = unsafe { XInputGetState(index, &mut s) };
        if rc == 0 { Some(s) } else { None }
    }

    /// 数已连接的手柄数。
    pub fn count() -> usize {
        (0..4).filter(|i| get(*i).is_some()).count()
    }

    /// 找第一个已连接的 slot 索引。
    pub fn first_slot() -> Option<u32> {
        (0..4).find(|i| get(*i).is_some())
    }
}

#[cfg(not(windows))]
mod xi {
    #[derive(Default, Clone, Copy)]
    pub struct Gamepad {
        pub buttons: u16,
    }
    #[derive(Default, Clone, Copy)]
    pub struct State {
        pub packet: u32,
        pub gamepad: Gamepad,
    }
    pub fn get(_index: u32) -> Option<State> {
        None
    }
    pub fn count() -> usize {
        0
    }
    pub fn first_slot() -> Option<u32> {
        None
    }
}

/// 一步验证结果。
pub struct Step {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// 整体报告。
pub struct PadReport {
    pub steps: Vec<Step>,
    pub baseline_count: usize,
    pub after_plug_count: usize,
    pub button_seen: bool,
}

impl PadReport {
    pub fn all_ok(&self) -> bool {
        self.steps.iter().all(|s| s.ok)
    }
}

/// 跑完整验证。
pub fn run() -> PadReport {
    let mut steps = Vec::new();

    // 1) 基线
    let baseline = xi::count();
    steps.push(Step {
        name: "读取基线".into(),
        ok: true,
        detail: format!("当前 XInput 手柄数：{baseline}"),
    });

    // 2) 插虚拟手柄
    let mut pad = match bot_input::VigemPad::connect() {
        Ok(p) => {
            steps.push(Step {
                name: "插入虚拟手柄".into(),
                ok: true,
                detail: "ViGEm bus 连接成功".into(),
            });
            p
        }
        Err(e) => {
            steps.push(Step {
                name: "插入虚拟手柄".into(),
                ok: false,
                detail: e,
            });
            return PadReport {
                steps,
                baseline_count: baseline,
                after_plug_count: baseline,
                button_seen: false,
            };
        }
    };

    // 3) 等 XInput 认到（驱动有延迟）
    let mut after = baseline;
    for _ in 0..30 {
        thread::sleep(Duration::from_millis(100));
        after = xi::count();
        if after > baseline {
            break;
        }
    }
    steps.push(Step {
        name: "XInput 识别虚拟手柄".into(),
        ok: after > baseline,
        detail: format!("{baseline} → {after}"),
    });

    // 4) 发一个 A 键（按下 + 保持 + 读取 + 松开）
    let mut button_seen = false;
    if let Some(slot) = xi::first_slot() {
        // 按下 A 并保持，期间用 XInput 读回 —— 这是「按键真的送达」的确证
        let before = xi::get(slot).map(|s| s.gamepad.buttons).unwrap_or(0);
        let press_ok = pad.press(bot_input::Button::A).is_ok();
        thread::sleep(Duration::from_millis(250));
        let during = xi::get(slot).map(|s| s.gamepad.buttons).unwrap_or(0);

        // A 键的 XInput 位是 0x1000
        const A_BIT: u16 = 0x1000;
        button_seen = press_ok && (during & A_BIT) != 0;

        let _ = pad.release(bot_input::Button::A);
        thread::sleep(Duration::from_millis(200));
        let after_up = xi::get(slot).map(|s| s.gamepad.buttons).unwrap_or(0);

        steps.push(Step {
            name: "按键送达 XInput".into(),
            ok: button_seen,
            detail: format!(
                "按下前 0x{before:04X} → 按住时 0x{during:04X}（A=0x1000）→ 松开后 0x{after_up:04X}"
            ),
        });

        // 松开后应该没有 A 位了
        if button_seen && (after_up & A_BIT) != 0 {
            steps.push(Step {
                name: "松开生效".into(),
                ok: false,
                detail: format!("松开后仍有 A 位：0x{after_up:04X}"),
            });
        } else if button_seen {
            steps.push(Step {
                name: "松开生效".into(),
                ok: true,
                detail: format!("松开后 0x{after_up:04X}，A 位已清"),
            });
        }
    } else {
        steps.push(Step {
            name: "按键送达 XInput".into(),
            ok: false,
            detail: "没有可用 slot".into(),
        });
    }

    // 5) 拔掉
    drop(pad);
    thread::sleep(Duration::from_millis(600));
    let final_count = xi::count();
    steps.push(Step {
        name: "拔出后恢复".into(),
        ok: final_count <= baseline,
        detail: format!("{after} → {final_count}（基线 {baseline}）"),
    });

    PadReport {
        steps,
        baseline_count: baseline,
        after_plug_count: after,
        button_seen,
    }
}

/// 打印报告。
pub fn print_report(r: &PadReport) {
    use std::io::Write;
    let mut w = std::io::stdout();
    let _ = writeln!(w, "\n===== 真手柄验证 =====");
    for s in &r.steps {
        let _ = writeln!(
            w,
            "  [{}] {} —— {}",
            if s.ok { "OK" } else { "FAIL" },
            s.name,
            s.detail
        );
    }
    let _ = writeln!(
        w,
        "\n结论：{}",
        if r.all_ok() {
            "虚拟手柄可插、XInput 可见、按键可达"
        } else {
            "存在失败项"
        }
    );
}
