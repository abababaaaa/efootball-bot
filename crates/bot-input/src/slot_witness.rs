//! 槽位归属判定与「真实手柄让路」编排。
//!
//! 对应 C# `Core/Input/PadSlotWitness.cs` 的 `EnsureVirtualPadInSlot0Async`。
//!
//! ## 为什么需要它（正式版踩过的坑，原文保留）
//!
//! XInput 是按设备给的，一次只能「占 / 不占」，程序无法直接问出「0 号槽是谁」。
//! 而「有真实手柄时 bot 一点输入都没有」正是这样发生的 —— 真实手柄占着 slot0，
//! 虚拟手柄只能落到 slot1，而 eFootball 只认玩家 1（双控制器实测），
//! 于是 bot 按键全部被游戏无视。
//!
//! 旧流程只在虚拟手柄**连上之前**禁用真实手柄；真实手柄在连上之后才被系统认作
//! 玩家 1（蓝牙手柄重连、开机时序、或节点禁用后 XInput 仍报连接）时没有任何兜底，
//! 于是卡死。这个模块补的就是「连上之后」那一段。
//!
//! ## 判定手法（零副作用）
//!
//! 让虚拟手柄在左摇杆上打一个只有我们知道的微码（[`IDENTITY_CODE`]），
//! 然后在 slot0 读回来：
//! - 读回 = 微码 → slot0 就是我们的虚拟手柄，真实手柄已经让位；
//! - 读回 ≠ 微码 → slot0 被别的设备占着（真实手柄 / 别的虚拟手柄软件）。
//!
//! **不用「按一下真键」探测**：那会真的触发游戏操作（盲按 A 可能点掉弹窗）。
//! 整个过程只读设备状态 + 提交摇杆值，一个键都不按。
//!
//! ## 为什么抽成 trait
//!
//! 编排里有七处 `Task.Delay` 与五处设备动作。直接写死就只能在真机上跑一遍才知道
//! 对不对；抽成 [`SlotIo`] 后可以用假实现把「slot0 一直被占」「重连后落到 slot1」
//! 「禁用后节点归零」这些分支全跑一遍。

use crate::vigem::{
    should_exit_hide_wait, should_retry_empty_slot0, WitnessResult, IDENTITY_CODE,
};

/// 禁用真实手柄后，等它从 XInput 上消失的宽限（正式版 inProcess 分支 2000ms）。
pub const HIDE_SETTLE_MS: u64 = 2000;
/// 上面那段的轮询步长。
pub const HIDE_SETTLE_POLL_MS: u64 = 200;

/// 非 inProcess 分支：最长等多久（正式版 20_000ms）。
pub const HIDE_POLL_MAX_MS: u64 = 20_000;
/// 非 inProcess 分支的轮询步长。
pub const HIDE_POLL_STEP_MS: u64 = 250;
/// 设备节点全禁用后再给驱动注销的宽限（正式版 `ShouldExitHideWait` 里的 6000）。
pub const NODES_ZERO_GRACE_MS: u64 = 6000;

/// 断开旧虚拟手柄后等它从内核卸载。
pub const RECONNECT_SETTLE_MS: u64 = 500;
/// 等 slot0 彻底释放的最长时间。
pub const SLOT_FREE_WAIT_MS: u64 = 2500;
/// 等 slot0 释放的轮询步长。
pub const SLOT_FREE_POLL_MS: u64 = 100;
/// 重连后探测几轮（每轮前先等 [`RECONNECT_PROBE_DELAY_MS`]）。
pub const RECONNECT_PROBE_ROUNDS: u32 = 3;
/// 重连后每轮探测前的等待。
pub const RECONNECT_PROBE_DELAY_MS: u64 = 400;
/// 「玩家 1 其实空闲」时，重来一轮前的等待。
pub const RETRY_DELAY_MS: u64 = 500;
/// 首轮探测不在 slot0 时的复核等待（等驱动枚举完新槽位）。
pub const WITNESS_RECHECK_DELAY_MS: u64 = 400;

/// 让路结果（对应 C# `PadSlotWitness.YieldOutcome`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YieldOutcome {
    /// 虚拟手柄确实在玩家 1，可以开始操作。
    Ready,
    /// 没有虚拟手柄参与（观察模式 / 关闭接管 / 影子模式）。
    NoPadMode,
    /// 需要用户物理断开手柄（有线手柄禁用后仍占槽，或其他虚拟手柄软件占槽）。
    AbortAskUser,
    /// 禁用真实手柄后重进成功。
    Recovered,
}

/// 禁用物理手柄的结果（对接 `bot_padctl::disable_all_physical` 的语义）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HideReport {
    /// 是否在**本进程内**完成（true = 等一下 slot0 释放即可；false = 走了计划任务等外部路径，要长轮询）。
    pub in_process: bool,
    /// 打了什么日志（原样转给用户）。
    pub message: String,
}

/// 编排需要的外部动作。真实现见 [`VigemSlotIo`]；测试用假实现脚本化每一步。
pub trait SlotIo {
    /// 零副作用探测：虚拟手柄当前是否占着玩家 1。
    fn witness(&mut self) -> Result<WitnessResult, String>;
    /// slot0 上有没有设备。
    fn slot0_occupied(&mut self) -> bool;
    /// 当前仍启用的物理手柄节点数。
    fn enabled_physical_nodes(&mut self) -> usize;
    /// 禁用物理手柄。
    fn hide_physical(&mut self) -> HideReport;
    /// 断开虚拟手柄 → 等它从内核卸载（[`RECONNECT_SETTLE_MS`]）→
    /// 等 slot0 释放（≤[`SLOT_FREE_WAIT_MS`]）→ 重新插入（**允许 slot0 被占**，就是要抢）。
    ///
    /// 这三步必须由实现方一起做：中间的「等释放」如果放到这里之外，
    /// 就会出现「先 connect 再等释放」——那等于什么都没等，因为新的虚拟手柄
    /// 会立刻占住刚释放的槽位，`should_retry_empty_slot0` 永远为假。
    fn reconnect(&mut self) -> Result<(), String>;
    /// 等待 `ms` 毫秒。
    fn sleep(&mut self, ms: u64);
    /// 输出一行日志。
    fn log(&mut self, level: &str, message: &str);
}

/// 编排的完整结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YieldReport {
    pub outcome: YieldOutcome,
    /// `AbortAskUser` 时给用户看的正文（其余情况为空）。
    pub message: String,
    /// 最后一次探测结果（诊断用）。
    pub last: WitnessResult,
}

/// 日志行（把微码读回的具体数值打出来，便于排查是「没打进去」还是「被抢槽」）。
///
/// 与 [`WitnessResult::describe`] 等价，这里再包一层是为了让编排只依赖 `WitnessResult`
/// 的字段，便于假实现构造。
pub fn describe_witness(r: &WitnessResult) -> String {
    if !r.slot0_occupied {
        return "玩家 1 探测：空闲".to_string();
    }
    let verdict = if r.virtual_in_slot0 {
        "虚拟手柄在玩家 1"
    } else {
        "玩家 1 是别的设备"
    };
    format!(
        "玩家 1 探测：占用=是，摇杆微码读回=({},{}) 期望({},{}) → {verdict}",
        r.lx, r.ly, IDENTITY_CODE, IDENTITY_CODE
    )
}

/// 让路编排：探测玩家 1 归属；不是我们的虚拟手柄就禁用真实手柄，
/// 再重进虚拟手柄抢回玩家 1，并二次探测确认。
///
/// 与正式版逐段对应：
/// 1. `dryRun || !takeoverEnabled` → [`YieldOutcome::NoPadMode`]
/// 2. 首轮探测不在 slot0 → 等 400ms 复核一次（上电后驱动可能还在枚举新槽位）
/// 3. 仍不在 → 禁用物理手柄；inProcess 等 2 秒，否则最长 20 秒轮询（节点归零满 6 秒也放行）
/// 4. 断开虚拟手柄 → 等 500ms → 等 slot0 释放（≤2500ms）→ 重连 → 3 轮 × 400ms 探测
/// 5. 「slot0 其实空闲但没抢到」→ 再来一轮
/// 6. 成功打「已抢回玩家 1」，失败返 [`YieldOutcome::AbortAskUser`]
pub fn ensure_virtual_pad_in_slot0(
    io: &mut dyn SlotIo,
    takeover_enabled: bool,
    dry_run: bool,
) -> YieldReport {
    let blank = WitnessResult {
        slot0_occupied: false,
        virtual_in_slot0: false,
        lx: 0,
        ly: 0,
    };

    // 影子模式 / 关闭接管：绝不动真实设备。
    if dry_run || !takeover_enabled {
        return YieldReport {
            outcome: YieldOutcome::NoPadMode,
            message: String::new(),
            last: blank,
        };
    }

    verify_connected_pad(io, true)
}

/// 虚拟手柄已连接。即使不允许禁用实体设备，也要验证玩家 1 归属。
pub fn verify_connected_pad(io: &mut dyn SlotIo, allow_hide: bool) -> YieldReport {
    verify_slot(io, allow_hide).unwrap_or_else(|message| {
        io.log("Error", &message);
        YieldReport {
            outcome: YieldOutcome::AbortAskUser,
            message,
            last: WitnessResult {
                slot0_occupied: false,
                virtual_in_slot0: false,
                lx: 0,
                ly: 0,
            },
        }
    })
}

fn verify_slot(io: &mut dyn SlotIo, allow_hide: bool) -> Result<YieldReport, String> {
    let mut r = io.witness()?;
    if !r.virtual_in_slot0 {
        // 上电后系统/驱动可能还在枚举新槽位，宽限 400ms 复核一次，
        // 避免因为「刚插上还没被枚举」就误判成要拆线重连。
        io.sleep(WITNESS_RECHECK_DELAY_MS);
        r = io.witness()?;
    }
    let line = describe_witness(&r);
    io.log("Info", &line);
    if r.virtual_in_slot0 {
        return Ok(YieldReport {
            outcome: YieldOutcome::Ready,
            message: String::new(),
            last: r,
        });
    }

    // 无实体设备时，系统的旧槽位可能还没注销。先重插自己的目标复核一次。
    let physical = r.slot0_occupied && io.enabled_physical_nodes() > 0;
    if !allow_hide && physical {
        return Ok(YieldReport {
            outcome: YieldOutcome::AbortAskUser,
            message: format!("玩家 1 已被占用。可在「手柄与输入」开启 ViGEm 临时禁用实体手柄，或断开占用设备。{line}"),
            last: r,
        });
    }

    // 只在确认冲突且用户授权后尝试禁用。空槽重插只操作本程序的虚拟手柄。
    if physical && allow_hide {
        io.log("Warn", "玩家 1 仍被占用，正在尝试临时禁用实体手柄…");
        let hide = io.hide_physical();
        io.log("Info", &hide.message);

        if hide.in_process {
            // 本进程内禁用：内核会立刻注销节点，短等就行。
            let mut waited = 0u64;
            while io.slot0_occupied() && waited < HIDE_SETTLE_MS {
                io.sleep(HIDE_SETTLE_POLL_MS);
                waited += HIDE_SETTLE_POLL_MS;
            }
        } else {
            // 走了计划任务等外部路径：注销要几秒，长轮询，但节点归零满 6 秒也放行。
            let mut elapsed = 0u64;
            let mut nodes_zero_at: Option<u64> = None;
            while elapsed < HIDE_POLL_MAX_MS {
                let slot0 = io.slot0_occupied();
                let enabled = io.enabled_physical_nodes();
                if enabled == 0 {
                    nodes_zero_at.get_or_insert(elapsed);
                } else {
                    nodes_zero_at = None;
                }
                let zero_ms = nodes_zero_at.map(|t| elapsed - t).unwrap_or(0);
                if should_exit_hide_wait(slot0, enabled, zero_ms) {
                    break;
                }
                io.sleep(HIDE_POLL_STEP_MS);
                elapsed += HIDE_POLL_STEP_MS;
            }
        }
    } else {
        io.log(
            "Info",
            "等待玩家 1 重新分配，仅重连本程序的虚拟手柄",
        );
    }

    let mut r2 = reconnect_and_witness(io)?;
    if should_retry_empty_slot0(&r2, 0) {
        io.log(
            "Warn",
            "检测到玩家 1 实际空闲（虚拟手柄落入后序槽位），正在重新分配玩家 1…",
        );
        io.sleep(RETRY_DELAY_MS);
        r2 = reconnect_and_witness(io)?;
    }
    let line = describe_witness(&r2);
    io.log("Info", &line);

    if r2.virtual_in_slot0 {
        io.log("Info", "已抢回玩家 1：虚拟手柄独占游戏输入");
        return Ok(YieldReport {
            outcome: YieldOutcome::Recovered,
            message: String::new(),
            last: r2,
        });
    }

    let message = if r2.slot0_occupied {
        abort_message(io.enabled_physical_nodes() > 0)
    } else {
        "ViGEm 重连后玩家 1 仍无 XInput 回读。请检查 ViGEmBus 驱动和手柄隐藏软件。".into()
    };
    io.log("Warn", &message);
    Ok(YieldReport {
        outcome: YieldOutcome::AbortAskUser,
        message,
        last: r2,
    })
}

/// 断开重连 → 3 轮探测。
///
/// 注意顺序（正式版 `ReconnectAndWitnessAsync`）：**先断开、等卸载、等 slot0 释放，
/// 再重连**。反过来的话新虚拟手柄会立刻占住一个槽位，`should_retry_empty_slot0`
/// 看到的永远是「slot0 有设备」而不再重试，最终误报「玩家 1 被别的设备占着」。
fn reconnect_and_witness(io: &mut dyn SlotIo) -> Result<WitnessResult, String> {
    io.reconnect().map_err(|e| format!("重新连接虚拟手柄失败：{e}"))?;

    let mut latest = WitnessResult {
        slot0_occupied: false,
        virtual_in_slot0: false,
        lx: 0,
        ly: 0,
    };
    for _ in 0..RECONNECT_PROBE_ROUNDS {
        io.sleep(RECONNECT_PROBE_DELAY_MS);
        latest = io.witness()?;
        if latest.virtual_in_slot0 {
            return Ok(latest);
        }
    }
    Ok(latest)
}

/// 彻底失败时给用户的话（对应 `PhysicalPadYieldPolicy.AfterDisable` 的两个分支）。
pub fn abort_message(physical_pad_present: bool) -> String {
    if physical_pad_present {
        "虚拟手柄没能拿到玩家 1：真实手柄仍被系统认作已连接。\
         请**关掉手柄电源**（或拔掉 USB 线）后点「开始」重试 —— \
         只在设备管理器里「禁用」不够，XInput 仍会把它算作已连接。"
            .to_string()
    } else {
        "虚拟手柄没能拿到玩家 1，且当前已没有启用的物理手柄。\
         通常是另一个虚拟手柄软件（DS4Windows / Steam 输入 / reWASD）占着玩家 1，\
         请关闭它们后点「开始」重试。"
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 脚本化的假设备：按预设顺序返回探测结果，并记录每一步动作。
    struct Fake {
        /// 每次 `witness()` 依次弹出的结果；用完后重复最后一个。
        witness_script: Vec<WitnessResult>,
        witness_at: usize,
        /// `slot0_occupied()` 依次弹出；用完后重复最后一个。
        slot0_script: Vec<bool>,
        slot0_at: usize,
        enabled_nodes: usize,
        hide: HideReport,
        reconnect_fails: bool,
        /// 每次 `reconnect()` 调用会把 slot0 变成什么（模拟抢槽结果）。
        on_reconnect: Option<Vec<WitnessResult>>,
        /// 禁用之后还剩几个「仍启用」的物理节点。
        ///
        /// 对应正式版 `stillPhysical = HidDeviceEnumerator.FindPhysicalGamepadDevNodes().Count > 0`
        /// —— 禁用失败、或用户还有第二只手柄时它不为 0，给用户的建议完全不同
        /// （「去关手柄电源」vs「有别的虚拟手柄软件占着」）。
        nodes_after_hide: Option<usize>,
        calls: Vec<String>,
        slept: u64,
    }

    fn wr(slot0: bool, mine: bool) -> WitnessResult {
        WitnessResult {
            slot0_occupied: slot0,
            virtual_in_slot0: mine,
            lx: if mine { IDENTITY_CODE } else { 0 },
            ly: if mine { IDENTITY_CODE } else { 0 },
        }
    }

    impl Fake {
        fn new(witness_script: Vec<WitnessResult>) -> Self {
            Self {
                witness_script,
                witness_at: 0,
                slot0_script: vec![true],
                slot0_at: 0,
                enabled_nodes: 1,
                hide: HideReport {
                    in_process: true,
                    message: "已禁用 1 个手柄节点".into(),
                },
                reconnect_fails: false,
                on_reconnect: None,
                nodes_after_hide: None,
                calls: Vec::new(),
                slept: 0,
            }
        }
    }

    impl SlotIo for Fake {
        fn witness(&mut self) -> Result<WitnessResult, String> {
            let i = self.witness_at.min(self.witness_script.len().saturating_sub(1));
            self.witness_at += 1;
            self.calls.push(format!("witness#{i}"));
            Ok(self.witness_script[i])
        }

        fn slot0_occupied(&mut self) -> bool {
            let i = self.slot0_at.min(self.slot0_script.len().saturating_sub(1));
            self.slot0_at += 1;
            self.slot0_script[i]
        }

        fn enabled_physical_nodes(&mut self) -> usize {
            self.enabled_nodes
        }

        fn hide_physical(&mut self) -> HideReport {
            self.calls.push("hide".into());
            self.enabled_nodes = self.nodes_after_hide.unwrap_or(0);
            self.hide.clone()
        }

        fn reconnect(&mut self) -> Result<(), String> {
            self.calls.push("reconnect".into());
            if self.reconnect_fails {
                return Err("插入虚拟手柄失败：槽位已满".into());
            }
            self.witness_script = self.on_reconnect.take().unwrap_or_else(|| vec![wr(true, true)]);
            self.witness_at = 0;
            Ok(())
        }

        fn sleep(&mut self, ms: u64) {
            self.slept += ms;
        }

        fn log(&mut self, level: &str, message: &str) {
            self.calls.push(format!("{level}:{message}"));
        }
    }

    #[test]
    fn dry_run_or_disabled_takeover_touches_nothing() {
        let mut fake = Fake::new(vec![wr(true, false)]);
        let a = ensure_virtual_pad_in_slot0(&mut fake, true, true);
        let b = ensure_virtual_pad_in_slot0(&mut fake, false, false);
        assert_eq!(a.outcome, YieldOutcome::NoPadMode);
        assert_eq!(b.outcome, YieldOutcome::NoPadMode);
        // 一次探测、一次禁用都没有
        assert!(fake.calls.is_empty(), "calls = {:?}", fake.calls);
    }

    #[test]
    fn verify_without_device_changes() {
        for ours in [true, false] {
            let mut fake = Fake::new(vec![wr(true, false), wr(true, ours)]);
            let report = verify_connected_pad(&mut fake, false);
            if ours {
                assert_eq!(report.outcome, YieldOutcome::Ready);
            } else {
                assert_eq!(report.outcome, YieldOutcome::AbortAskUser);
                assert!(!report.message.is_empty());
            }
            assert!(!fake.calls.iter().any(|c| c == "hide" || c == "reconnect"));
        }
    }

    #[test]
    fn stale_slot_without_physical_devices_retries_even_when_hide_is_off() {
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.enabled_nodes = 0;
        let report = verify_connected_pad(&mut fake, false);
        assert_eq!(report.outcome, YieldOutcome::Recovered);
        assert!(!fake.calls.iter().any(|c| c == "hide"));
    }

    #[test]
    fn empty_slot_recovers_without_permission_to_disable_devices() {
        for allow_hide in [true, false] {
            let mut fake = Fake::new(vec![wr(false, false)]);
            let report = verify_connected_pad(&mut fake, allow_hide);
            assert_eq!(report.outcome, YieldOutcome::Recovered);
            assert!(fake.calls.iter().any(|c| c == "reconnect"));
            assert!(!fake.calls.iter().any(|c| c == "hide"));
        }
    }

    #[test]
    fn already_on_slot_zero_returns_ready_without_hiding() {
        let mut fake = Fake::new(vec![wr(true, true)]);
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert_eq!(r.outcome, YieldOutcome::Ready);
        assert!(!fake.calls.iter().any(|c| c == "hide"), "不该禁用物理手柄");
        assert!(!fake.calls.iter().any(|c| c == "reconnect"));
    }

    #[test]
    fn recheck_after_four_hundred_ms_rescues_the_first_round() {
        // 首轮不在 slot0（驱动还在枚举），复核时在了 → 不该拆线重连。
        let mut fake = Fake::new(vec![wr(true, false), wr(true, true)]);
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert_eq!(r.outcome, YieldOutcome::Ready);
        assert!(fake.slept >= WITNESS_RECHECK_DELAY_MS);
        assert!(!fake.calls.iter().any(|c| c == "reconnect"), "复核通过就不该重连");
    }

    #[test]
    fn recovery_hides_physical_then_reconnects_and_reports_recovered() {
        // 首轮+复核都不在 → 禁用 → 重连后抢到 slot0
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.on_reconnect = Some(vec![wr(true, true)]);
        fake.slot0_script = vec![true, false];
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert_eq!(r.outcome, YieldOutcome::Recovered);
        assert!(fake.calls.iter().any(|c| c == "hide"));
        assert!(fake.calls.iter().any(|c| c == "reconnect"));
        assert!(fake.calls.iter().any(|c| c.contains("已抢回玩家 1")));
    }

    #[test]
    fn empty_slot_zero_triggers_one_extra_round() {
        // 重连后 slot0 读不到设备（虚拟手柄落到后序槽位）→ 应该再来一轮。
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.on_reconnect = Some(vec![wr(false, false)]);
        fake.slot0_script = vec![true, false];
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        let rounds = fake.calls.iter().filter(|c| *c == "reconnect").count();
        // on_reconnect 只弹一次，用完回落到默认的「抢到」→ 第二轮成功
        assert!(rounds >= 2, "calls = {:?}", fake.calls);
        assert_eq!(r.outcome, YieldOutcome::Recovered);
        assert!(fake.calls.iter().any(|c| c.contains("正在重新分配玩家 1")));
    }

    #[test]
    fn abort_asks_the_user_when_the_slot_stays_taken() {
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.on_reconnect = Some(vec![wr(true, false)]);
        fake.slot0_script = vec![true, true];
        fake.enabled_nodes = 1;
        fake.nodes_after_hide = Some(1); // 禁用没生效 / 还有第二只手柄
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert_eq!(r.outcome, YieldOutcome::AbortAskUser);
        assert!(r.message.contains("关掉手柄电源"), "message = {}", r.message);
    }

    #[test]
    fn abort_blames_other_virtual_pad_when_no_physical_left() {
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.on_reconnect = Some(vec![wr(true, false)]);
        fake.slot0_script = vec![true, true];
        fake.enabled_nodes = 0;
        fake.nodes_after_hide = Some(0);
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert_eq!(r.outcome, YieldOutcome::AbortAskUser);
        assert!(r.message.contains("另一个虚拟手柄软件"), "message = {}", r.message);
    }

    #[test]
    fn reconnect_failure_preserves_driver_error() {
        let mut fake = Fake::new(vec![wr(true, false)]);
        fake.reconnect_fails = true;
        fake.witness_script = vec![wr(true, false)];
        fake.slot0_script = vec![true, true];
        let r = ensure_virtual_pad_in_slot0(&mut fake, true, false);
        assert!(fake.calls.iter().any(|c| c.starts_with("Error:重新连接虚拟手柄失败")));
        assert!(r.message.contains("槽位已满"));
        assert_eq!(r.outcome, YieldOutcome::AbortAskUser);
    }

    #[test]
    fn out_of_process_hide_polls_until_nodes_zero_then_grace() {
        // 非 inProcess：slot0 一直占着，节点变 0 后要满 6 秒才放行。
        let mut io = Fake::new(vec![wr(true, false)]);
        io.hide = HideReport {
            in_process: false,
            message: "[pad-hide] 已提交计划任务".into(),
        };
        io.slot0_script = vec![true];
        io.enabled_nodes = 1;
        io.on_reconnect = Some(vec![wr(true, true)]);
        let r = ensure_virtual_pad_in_slot0(&mut io, true, false);
        // hide 会把 enabled 置 0；轮询到节点归零 + 6 秒宽限后退出
        assert!(io.slept >= NODES_ZERO_GRACE_MS, "slept = {}", io.slept);
        assert_eq!(r.outcome, YieldOutcome::Recovered);
    }

    #[test]
    fn describe_witness_prints_readback_and_expected() {
        let s = describe_witness(&wr(true, false));
        assert!(s.contains("摇杆微码读回=(0,0)"), "{s}");
        assert!(s.contains("期望(-713,-713)"), "{s}");
        assert!(s.contains("玩家 1 是别的设备"), "{s}");
        assert_eq!(describe_witness(&wr(false, false)), "玩家 1 探测：空闲");
    }

    #[test]
    fn should_exit_hide_wait_matches_the_cn_rule() {
        assert!(should_exit_hide_wait(false, 5, 0));
        assert!(!should_exit_hide_wait(true, 0, 0));
        assert!(!should_exit_hide_wait(true, 0, 5_999));
        assert!(should_exit_hide_wait(true, 0, 6_000));
        assert!(!should_exit_hide_wait(true, 1, 60_000));
    }
}
