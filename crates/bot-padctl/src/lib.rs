//! bot-padctl —— 手柄接管：禁用真实手柄设备节点，把 XInput 玩家 1 让给虚拟手柄。
//!
//! 对应 C# `Core/Input/PhysicalPadControl.cs`（426 行）+ `HidDeviceEnumerator.cs`（229 行）。
//!
//! ## 为什么必须做这一步
//!
//! ViGEm 插出来的虚拟 Xbox 360 手柄**只有拿到 XInput slot0 才会被游戏消费**。
//! 玩家插着真实手柄时，真实手柄占着 slot0，虚拟手柄排在 slot1——
//! 游戏读到的一直是真实手柄（静止不动的那个），挂机就完全无效。
//!
//! ## 安全约束（三条硬规矩）
//!
//! 1. **先记录后禁用**：每次禁用前把实例路径写进记录文件，崩溃后能按记录恢复；
//! 2. **只禁用物理手柄**：虚拟总线子节点（`ViGEmBus` / `ROOT\SYSTEM\`）绝不碰——
//!    禁了它等于禁掉我们自己的虚拟手柄；
//! 3. **幂等恢复**：`restore_all` 可重复调用，启用已启用的设备是无害空操作。
//!
//! ## 权限
//!
//! `CM_Disable_DevNode` 需要管理员权限。没权限时返回明确错误，**不静默失败**。

use std::path::{Path, PathBuf};

/// 一个设备节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevNode {
    /// 实例路径，例如 `HID\VID_045E&PID_0B13\5&2A3B...`
    pub instance_path: String,
    /// 设备实例句柄（CfgMgr32 的 DEVINST）。
    pub dev_inst: u32,
}

/// 恢复记录：禁用过哪些节点。
///
/// 落盘成一行一个实例路径，与 C# 的 `AppConfig.HidHide.DisabledPadDevs` 语义一致，
/// 但用独立文件（`data-beta/pad-restore.txt`）而不是塞进 config.json——
/// 这样即使 config 被改坏，恢复清单还在。
#[derive(Debug, Clone, Default)]
pub struct RestoreRecord {
    pub paths: Vec<String>,
}

impl RestoreRecord {
    pub fn file(exe_dir: &Path) -> PathBuf {
        exe_dir.join("data-beta").join("pad-restore.txt")
    }

    pub fn load(exe_dir: &Path) -> Self {
        let path = Self::file(exe_dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self {
                paths: text
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect(),
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, exe_dir: &Path) -> Result<(), String> {
        let path = Self::file(exe_dir);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败：{e}"))?;
        }
        if self.paths.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        std::fs::write(&path, self.paths.join("\n")).map_err(|e| format!("写恢复记录失败：{e}"))
    }

    /// 追加（去重）。
    pub fn add(&mut self, paths: impl IntoIterator<Item = String>) {
        for p in paths {
            if !self.paths.contains(&p) {
                self.paths.push(p);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

// ==================== 手柄识别（关键安全过滤） ====================

/// 判断一个 HID 实例路径是不是**手柄**。
///
/// ## 为什么这一步不能省
///
/// `enumerate_hid_nodes()` 枚举的是**所有** HID 设备——键盘、鼠标、触摸板、
/// 游戏手柄、体感设备全在里面。本机实测 16 个节点里大部分是键鼠。
/// 如果不过滤就 `CM_Disable_DevNode`，用户的键盘鼠标会被禁用——那是灾难。
///
/// ## 判据（三条，来自 C# `HidDeviceEnumerator` 2026-10-19 实机探测）
///
/// 1. **XInput 风格**：`HID\...&IG_00` ~ `&IG_03` 段
///    （Xbox 360/One 及兼容 pad 必有此段，靠路径判定，不用打开设备）
/// 2. **PlayStation 系**：按硬件 VID/PID 白名单
///    （DS4 两代 / DualSense / Edge 不带 `&IG_`，走 DirectInput）
/// 3. 蓝牙 LE 设备以手柄 VID/PID 配对识别，不能只看厂商。
///
/// 键盘鼠标不满足任何一条，所以不会被选中。
pub fn is_gamepad_instance(instance_path: &str) -> bool {
    let up = instance_path.to_uppercase();

    // 1) XInput 风格：&IG_00 ~ &IG_03
    if up.starts_with("HID\\") {
        for n in 0..=3 {
            if up.contains(&format!("&IG_0{n}\\")) {
                return true;
            }
        }
    }

    // 2) PlayStation 系（VID_054C = Sony）
    const PS_PIDS: [&str; 4] = ["PID_05C4", "PID_09CC", "PID_0CE6", "PID_0E5F"];
    if up.contains("VID_054C") && PS_PIDS.iter().any(|p| up.contains(p)) {
        return true;
    }

    // Microsoft 也生产蓝牙键鼠。绝不能按 VID 整批禁用。
    if up.starts_with("BTHLEDEVICE\\{00001812-") {
        return ["0B22", "0B13", "0B05", "02FD"].iter().any(|pid| {
            up.contains(&format!("VID&02045E_PID&{pid}"))
        });
    }

    false
}

// ==================== Windows 实现 ====================

#[cfg(windows)]
mod win {
    use super::DevNode;
    use windows::core::PCWSTR;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Disable_DevNode, CM_Enable_DevNode, CM_Get_Device_IDW, CM_Get_Parent,
        CM_Locate_DevNodeW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
        SetupDiGetClassDevsW, CM_LOCATE_DEVNODE_NORMAL, DIGCF_PRESENT, GUID_DEVCLASS_HIDCLASS,
        SP_DEVINFO_DATA,
    };

    /// 读一个节点的实例路径。
    fn device_id(dev_inst: u32) -> Option<String> {
        let mut buf = vec![0u16; 512];
        let rc = unsafe { CM_Get_Device_IDW(dev_inst, &mut buf, 0) };
        if rc.0 != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    /// 祖先链里是否有虚拟总线特征。`true` = 虚拟（不该被禁用）。
    ///
    /// 三类都算虚拟：
    /// - `ViGEmBus` 命名节点（ViGEm 手柄的父）
    /// - `ROOT\SYSTEM\` 根枚举（ViGEm DS4 的拓扑）
    /// - `SWD\SYNTHETICGAMEPADENUM\` 软件合成设备（Windows 自带的虚拟手柄，
    ///   实测本机存在 `SWD\SYNTHETICGAMEPADENUM\SYNTHETICGAMEPAD0`）
    pub fn is_virtual_bus_child(dev_inst: u32) -> bool {
        let mut cur = dev_inst;
        for _ in 0..=4 {
            let Some(id) = device_id(cur) else {
                // 节点查询失败：保守按虚拟处理（宁可不禁用）
                return true;
            };
            let lower = id.to_lowercase();
            if lower.starts_with("vigembus")
                || lower.starts_with("root\\system\\")
                || lower.starts_with("swd\\")
            {
                return true;
            }

            let mut parent = 0u32;
            if unsafe { CM_Get_Parent(&mut parent, cur, 0) }.0 != 0 {
                // 到达树根：整链查清，不是虚拟
                return false;
            }
            cur = parent;
        }
        false
    }

    /// 对已确认的实体 XInput 子集合，只上溯一级到对应的控制器驱动。
    /// 禁用 HID 集合可能无法释放 XInput。绝不操作 USB 集线器或蓝牙适配器。
    pub fn controller_node(node: DevNode) -> DevNode {
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            CM_Get_DevNode_Registry_PropertyW, CM_DRP_SERVICE,
        };
        let mut parent = 0;
        if !node.instance_path.to_ascii_uppercase().contains("&IG_")
            || unsafe { CM_Get_Parent(&mut parent, node.dev_inst, 0) }.0 != 0
        {
            return node;
        }
        let Some(id) = device_id(parent) else { return node };
        let mut buf = [0u16; 64];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let rc = unsafe {
            CM_Get_DevNode_Registry_PropertyW(
                parent, CM_DRP_SERVICE, None, Some(buf.as_mut_ptr().cast()), &mut size, 0,
            )
        };
        if rc.0 == 0 {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let service = String::from_utf16_lossy(&buf[..end]);
            if super::controller_parent(&id, &service) && started(parent) && !is_virtual_bus_child(parent) {
                return DevNode { dev_inst: parent, instance_path: id };
            }
        }
        node
    }

    pub fn started(dev_inst: u32) -> bool {
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            CM_Get_DevNode_Status, DN_STARTED,
        };
        let mut status = Default::default();
        let mut problem = Default::default();
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev_inst, 0) };
        result.0 == 0 && status.0 & DN_STARTED.0 != 0
    }

    pub fn enumerate_hid_nodes() -> Vec<DevNode> {
        let mut out = Vec::new();
        unsafe {
            let Ok(h) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_HIDCLASS), None, None, DIGCF_PRESENT)
            else {
                return out;
            };
            let mut data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            let mut i = 0u32;
            while SetupDiEnumDeviceInfo(h, i, &mut data).is_ok() {
                if let Some(id) = device_id(data.DevInst) {
                    out.push(DevNode {
                        instance_path: id,
                        dev_inst: data.DevInst,
                    });
                }
                i += 1;
            }
            let _ = SetupDiDestroyDeviceInfoList(h);
        }
        out
    }

    pub fn locate(instance_path: &str) -> Option<u32> {
        let wide: Vec<u16> = instance_path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut dev_inst = 0u32;
        let rc = unsafe {
            CM_Locate_DevNodeW(
                &mut dev_inst,
                PCWSTR(wide.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            )
        };
        if rc.0 == 0 {
            Some(dev_inst)
        } else {
            None
        }
    }

    pub fn disable_node(dev_inst: u32) -> Result<(), String> {
        let rc = unsafe { CM_Disable_DevNode(dev_inst, 0) };
        if rc.0 == 0 {
            Ok(())
        } else {
            Err(format!(
                "CM_Disable_DevNode 失败（code {}）——通常是没有管理员权限",
                rc.0
            ))
        }
    }

    pub fn enable_node(dev_inst: u32) -> Result<(), String> {
        let rc = unsafe { CM_Enable_DevNode(dev_inst, 0) };
        if rc.0 == 0 {
            Ok(())
        } else {
            Err(format!("CM_Enable_DevNode 失败（code {}）", rc.0))
        }
    }
}

#[cfg(windows)]
pub use win::{
    disable_node, enable_node, enumerate_hid_nodes, is_virtual_bus_child, locate,
};

// ==================== 非 Windows 占位 ====================

#[cfg(not(windows))]
mod stub {
    use super::DevNode;

    pub fn is_virtual_bus_child(_dev_inst: u32) -> bool {
        false
    }
    pub fn enumerate_hid_nodes() -> Vec<DevNode> {
        Vec::new()
    }
    pub fn locate(_instance_path: &str) -> Option<u32> {
        None
    }
    pub fn disable_node(_dev_inst: u32) -> Result<(), String> {
        Err("设备节点操作只在 Windows 上可用".into())
    }
    pub fn enable_node(_dev_inst: u32) -> Result<(), String> {
        Err("设备节点操作只在 Windows 上可用".into())
    }
}

#[cfg(not(windows))]
pub use stub::{
    disable_node, enable_node, enumerate_hid_nodes, is_virtual_bus_child, locate,
};

// ==================== 业务逻辑 ====================

/// 禁用一个实例路径对应的节点（先校验不是虚拟总线子节点）。
pub fn disable_by_path(path: &str) -> Result<(), String> {
    let Some(dev) = locate(path) else {
        return Err(format!("找不到设备节点：{path}"));
    };
    if is_virtual_bus_child(dev) {
        return Err(format!("拒绝禁用虚拟总线子节点：{path}"));
    }
    disable_node(dev)
}

/// 接管结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverResult {
    pub disabled: Vec<String>,
    /// 是否成功（禁用了至少一个，或本来就没有物理手柄）。
    pub success: bool,
    pub message: String,
}

/// 禁用所有物理手柄节点（释放 XInput slot0）。
///
/// 流程：枚举 → **只留手柄** → 排除虚拟 → 记录 → 禁用。
///
/// 第二步是安全底线：`enumerate_hid_nodes` 会返回键盘、鼠标、触摸板。
/// 不按 `is_gamepad_instance` 过滤就禁用，会废掉用户的输入设备。
pub fn disable_all_physical(exe_dir: &Path) -> TakeoverResult {
    let pads = active_gamepads();

    if pads.is_empty() {
        return TakeoverResult {
            disabled: Vec::new(),
            success: true,
            message: "未发现可接管的物理手柄".into(),
        };
    }

    // 先记录后禁用：中途崩溃也能按记录恢复
    let mut record = RestoreRecord::load(exe_dir);
    let previous = record.paths.clone();
    record.add(pads.iter().map(|n| n.instance_path.clone()));
    if let Err(message) = record.save(exe_dir) {
        return TakeoverResult {
            disabled: Vec::new(),
            success: false,
            message: format!("未禁用手柄，无法保存恢复记录：{message}"),
        };
    }

    let mut disabled = Vec::new();
    for n in &pads {
        if disable_node(n.dev_inst).is_ok() {
            disabled.push(n.instance_path.clone());
        }
    }

    // 未成功禁用的节点不应在退出时被本程序开启。
    record.paths = previous;
    record.add(disabled.iter().cloned());
    let _ = record.save(exe_dir);
    if disabled.is_empty() {
        TakeoverResult {
            disabled,
            success: false,
            message: format!(
                "尝试禁用 {} 个手柄节点但全部失败（通常是没有管理员权限）",
                pads.len()
            ),
        }
    } else {
        TakeoverResult {
            success: true,
            message: format!("已禁用 {} 个手柄节点", disabled.len()),
            disabled,
        }
    }
}

/// 恢复所有被禁用的手柄（按记录逆序启用）。
pub fn restore_all(exe_dir: &Path) -> (usize, String) {
    let mut record = RestoreRecord::load(exe_dir);
    let mut restored = 0usize;

    record.paths.reverse();
    record.paths.retain(|path| {
        if let Some(dev) = locate(path) {
            if enable_node(dev).is_ok() {
                restored += 1;
                return false;
            }
        }
        true
    });
    record.paths.reverse();
    let _ = record.save(exe_dir);

    let msg = if !record.is_empty() {
        format!("已恢复 {restored} 个手柄节点，仍有 {} 个待恢复", record.paths.len())
    } else if restored == 0 {
        "无需恢复（无禁用记录）".to_string()
    } else {
        format!("已恢复 {restored} 个手柄节点")
    };
    (restored, msg)
}

/// 当前仍「启用」的物理手柄节点数。
///
/// 与 [`disable_all_physical`] 的筛选口径**完全一致**（只挑手柄、排除虚拟总线子节点），
/// 否则「禁用前 3 个、禁用后还剩 1 个」这种数字对不上，会让调用方误以为禁用失败。
///
/// 正式版对应 `HidDeviceEnumerator.FindPhysicalGamepadDevNodes().Count`
/// （`PadSlotWitness.cs:161`），用来区分「真实手柄还占着槽」和
/// 「另一个虚拟手柄软件占着槽」——两者给用户的建议完全不同。
pub fn enabled_physical_count() -> usize {
    active_gamepads().len()
}

fn controller_parent(id: &str, service: &str) -> bool {
    let id = id.to_ascii_uppercase();
    match service.to_ascii_lowercase().as_str() {
        "xusb22" | "xusb21" | "xboxgip" => id.starts_with("USB\\VID_") && !id.contains("&MI_"),
        "mshidumdf" => id.starts_with("BTHLEDEVICE\\") && is_gamepad_instance(&id),
        _ => false,
    }
}

#[cfg(not(windows))]
fn active_gamepads() -> Vec<DevNode> {
    Vec::new()
}

#[cfg(windows)]
fn active_gamepads() -> Vec<DevNode> {
    let mut seen = std::collections::HashSet::new();
    enumerate_hid_nodes()
        .into_iter()
        .filter(|n| is_gamepad_instance(&n.instance_path))
        .filter(|n| !is_virtual_bus_child(n.dev_inst))
        // 已由用户禁用的设备不能加入恢复记录，查询失败也跳过。
        .filter(|n| win::started(n.dev_inst))
        .map(win::controller_node)
        .filter(|n| seen.insert(n.dev_inst))
        .collect()
}

/// 是否有待恢复的记录（GUI 启动/退出时判断）。
pub fn has_pending_restore(exe_dir: &Path) -> bool {
    !RestoreRecord::load(exe_dir).is_empty()
}

/// 退出前的安全恢复：**另一个会话还在跑时不动手**。
///
/// 三个返回值对应三种结局：
/// - `Some((0, "..."))`：没有待恢复记录；
/// - `Some((n, msg))`：真的恢复了 n 个；
/// - `None`：另一个挂机会话持有手柄，本次跳过（调用方应记一条日志说明为什么没恢复）。
///
/// 为什么把它做成函数而不是让每个调用点自己判：Rust 版里恢复手柄的地方有四处
/// （引擎线程尾部、`RealIo::release_pads`、GUI 退出兜底、`--smoke`），漏一处
/// 就会重现「停止挂机把新会话的接管撤销」这个事故，而漏掉的那处恰恰是最难复现的
/// 时序路径。
pub fn restore_all_unless_other_session(exe_dir: &Path) -> Option<(usize, String)> {
    if is_other_bot_session_active(exe_dir) {
        return None;
    }
    // 自己的标记必须先撤掉再恢复：否则下一次 `restore_all`（例如同一进程里
    // 重新开始挂机后又退出）会读到自己的陈旧标记，判成「有会话」而跳过恢复。
    remove_session_marker(exe_dir);
    Some(restore_all(exe_dir))
}

// ---------------- 会话标记（「挂机进行中，禁止恢复手柄」） ----------------
//
// 对应 C# `PhysicalPadControl.cs:260-296`：
//
// ```text
// private static string SessionMarkerPath => Path.Combine(AppPaths.TempDir, "session.active");
//
// /// <summary>挂机会话开始时写入（含 Worker PID）；sync 任务凭它跳过 pad-restore。</summary>
// public static void WriteSessionMarker() => File.WriteAllText(SessionMarkerPath, Environment.ProcessId.ToString());
// public static void RemoveSessionMarker() => File.Delete(SessionMarkerPath);
//
// /// <summary>挂机会话是否进行中（标记存在且 PID 仍存活且进程名匹配）。进程已死＝上次崩溃残留，允许恢复。</summary>
// public static bool IsBotSessionActive()
// {
//     if (!File.Exists(SessionMarkerPath)) return false;
//     int pid = int.Parse(File.ReadAllText(SessionMarkerPath).Trim());
//     using var p = Process.GetProcessById(pid);
//     return p is { HasExited: false } && p.ProcessName.Contains("EfootballBot", OrdinalIgnoreCase);
// }
// ```
//
// ## 为什么必须有它
//
// 「停止挂机」和「重新开始挂机」在界面上是两次点击，中间可能只隔几百毫秒。
// 停止时引擎线程要恢复物理手柄（安全底线），可如果用户已经点了开始、
// 新会话刚把手柄禁掉，旧线程那一刀恢复会把**新会话刚做的接管**当场撤销 ——
// 新会话以为手柄在玩家 2、游戏却读到玩家 1 的真实手柄，挂机完全无效，
// 而日志里两条都写着「成功」。
//
// ## 三条判据（缺一不可）
//
// 1. 标记文件存在；
// 2. 里面那个 pid **还活着**；
// 3. 那个 pid 的进程名对得上本软件（崩溃残留的 pid 会被系统复用给别的进程，
//    只看 pid 存活会把「别人的进程」当成「挂机还在跑」，手柄就永远不恢复）。
pub const SESSION_MARKER: &str = "session.active";

/// 会话标记文件路径。放在 `data-beta/tmp/session.active`。
///
/// 与正式版 `AppPaths.TempDir` 对齐：临时目录里可以随便清，放 `data-beta` 根下
/// 反而会被「配置迁移/备份」之类的东西带走。
pub fn session_marker_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join("data-beta").join("tmp").join(SESSION_MARKER)
}

/// 挂机会话开始时写入（含本进程 pid）。
///
/// 失败静默：写不进去最坏的结果是「退出时多恢复一次手柄」，不该因为
/// 一个标记文件让挂机起不来。
pub fn write_session_marker(exe_dir: &Path) {
    let path = session_marker_path(exe_dir);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, std::process::id().to_string());
}

/// 挂机会话正常结束时删除标记。
pub fn remove_session_marker(exe_dir: &Path) {
    let _ = std::fs::remove_file(session_marker_path(exe_dir));
}

/// 挂机会话是否进行中（标记存在 + pid 存活 + 进程名匹配）。
///
/// 进程已死＝上次崩溃残留，返回 false 允许恢复 —— 这正是正式版注释里那句
/// 「进程已死＝上次崩溃残留，允许恢复」。
pub fn is_bot_session_active(exe_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(session_marker_path(exe_dir)) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        return false;
    };
    read_process_name(pid).is_some_and(|name| is_our_process(&name))
}

/// 标记里记录的 pid（不与存活/进程名核对）。
pub fn session_pid(exe_dir: &Path) -> Option<u32> {
    std::fs::read_to_string(session_marker_path(exe_dir))
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
}

/// **另一个**仍在运行的挂机会话是否持有手柄。
///
/// 这是退出兜底真正要问的问题，与 [`is_bot_session_active`] 差一个条件：pid 必须
/// **不是本进程**。
///
/// 为什么必须区分：正式版的 `RestoreAsyncFireAndForget` 跑在独立的 sync 进程里，
/// 「标记里的 pid 存活」天然就等于「别的进程在挂机」。而 Rust 版是**同一进程内**
/// 的引擎线程，如果这里照抄 `is_bot_session_active`，退出兜底会看到自己的标记、
/// 判成「有会话在跑」、跳过恢复 —— 用户的手柄就永远禁用了。
///
/// 反过来，先启动新实例 B、旧实例 A 还在收尾时：A 看到标记里的 pid 是 B
/// （活着、名字对、不是自己）→ 跳过恢复，不会把 B 刚做的接管撤销。
pub fn is_other_bot_session_active(exe_dir: &Path) -> bool {
    let Some(pid) = session_pid(exe_dir) else {
        return false;
    };
    if pid == std::process::id() {
        return false;
    }
    read_process_name(pid).is_some_and(|name| is_our_process(&name))
}

/// 进程名是否是本软件（`PitchConsole.exe` / `EfootballBot.exe` / `bot-console.exe`）。
///
/// 正式版判据是 `Contains("EfootballBot", OrdinalIgnoreCase)`；Rust 版的
/// 可执行文件叫 `PitchConsole.exe`，所以多认一个。三者都是「本软件的挂机宿主」。
fn is_our_process(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("efootballbot")
        || n.contains("pitchconsole")
        || n.contains("bot-console")
        || n.contains("bot_console")
        || n.contains("ebot-r")
        || n.contains("ebot_r")
}

/// 读进程映像名（含扩展名）。进程不存在 / 无权访问 → `None`。
///
/// 用 `QueryFullProcessImageNameW` 而不是 `GetModuleBaseNameW`：
/// 后者要 `PROCESS_VM_READ`，对提权进程常常打不开，而前者只要
/// `PROCESS_QUERY_LIMITED_INFORMATION`（`PadSlotWitness` 那边踩过同样的坑）。
#[cfg(windows)]
fn read_process_name(pid: u32) -> Option<String> {
    use std::os::windows::ffi::OsStringExt;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn QueryFullProcessImageNameW(
            process: isize,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let text = std::ffi::OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned();
        // 只要文件名（`C:\...\PitchConsole.exe` → `PitchConsole.exe`）。
        std::path::Path::new(&text)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
    }
}

#[cfg(not(windows))]
fn read_process_name(_pid: u32) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_roundtrip() {
        let dir = std::env::temp_dir().join(format!("padctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut rec = RestoreRecord::default();
        rec.add(vec!["HID\\VID_1&PID_2\\A".into(), "HID\\VID_1&PID_2\\B".into()]);
        rec.save(&dir).unwrap();

        let back = RestoreRecord::load(&dir);
        assert_eq!(back.paths.len(), 2);
        assert!(back.paths.contains(&"HID\\VID_1&PID_2\\A".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_dedupes() {
        let mut rec = RestoreRecord::default();
        rec.add(vec!["A".into(), "B".into()]);
        rec.add(vec!["A".into()]);
        assert_eq!(rec.paths.len(), 2, "重复路径不该被记录两次");
    }

    #[test]
    fn empty_record_removes_file() {
        let dir = std::env::temp_dir().join(format!("padctl-e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut rec = RestoreRecord::default();
        rec.add(vec!["A".into()]);
        rec.save(&dir).unwrap();
        assert!(RestoreRecord::file(&dir).exists());

        rec.paths.clear();
        rec.save(&dir).unwrap();
        assert!(!RestoreRecord::file(&dir).exists(), "空记录应删文件");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_pending_reflects_record() {
        let dir = std::env::temp_dir().join(format!("padctl-p-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(!has_pending_restore(&dir));
        let mut rec = RestoreRecord::default();
        rec.add(vec!["A".into()]);
        rec.save(&dir).unwrap();
        assert!(has_pending_restore(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_record_is_empty_not_error() {
        let dir = std::env::temp_dir().join(format!("padctl-m-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = RestoreRecord::load(&dir);
        assert!(rec.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn enumerate_does_not_panic() {
        let nodes = enumerate_hid_nodes();
        let _ = nodes.len();
    }

    #[cfg(windows)]
    #[test]
    fn virtual_check_conservative_on_bad_handle() {
        // 非法 devinst：应保守返回 true（按虚拟处理），不 panic
        assert!(is_virtual_bus_child(0xFFFF_FFF0));
    }

    #[cfg(windows)]
    #[test]
    fn disable_by_path_rejects_unknown() {
        let r = disable_by_path("HID\\VID_FFFF&PID_FFFF\\NONEXISTENT");
        assert!(r.is_err(), "不存在的路径必须报错，不能假装成功");
    }

    // ---- 手柄识别：这组测试守的是「不能误禁键盘鼠标」这条安全底线 ----

    #[test]
    fn xinput_gamepad_recognized() {
        assert!(is_gamepad_instance(
            "HID\\VID_045E&PID_0B13&IG_00\\7&1A2B3C4D&0&0000"
        ));
        // IG_01~IG_03 也要认（一个手柄可能暴露多个集合）
        assert!(is_gamepad_instance("HID\\VID_045E&PID_02FD&IG_01\\X"));
        assert!(is_gamepad_instance("HID\\VID_045E&PID_02FD&IG_03\\X"));
    }

    #[test]
    fn playstation_pads_recognized() {
        assert!(is_gamepad_instance("HID\\VID_054C&PID_05C4\\X"), "DS4 一代");
        assert!(is_gamepad_instance("HID\\VID_054C&PID_09CC\\X"), "DS4 二代");
        assert!(is_gamepad_instance("HID\\VID_054C&PID_0CE6\\X"), "DualSense");
        assert!(is_gamepad_instance("HID\\VID_054C&PID_0E5F\\X"), "DualSense Edge");
    }

    #[test]
    fn ble_gamepad_recognized() {
        assert!(is_gamepad_instance(
            "BTHLEDEVICE\\{00001812-0000-1000-8000-00805F9B34FB}_DEV_VID&02045E_PID&0B22\\X"
        ));
    }

    #[test]
    fn controller_parent_must_be_a_specific_gamepad_driver() {
        assert!(controller_parent(r"USB\VID_045E&PID_028E\X", "xusb22"));
        assert!(!controller_parent(r"USB\VID_045E&PID_028E\X", "USBHUB3"));
        assert!(!controller_parent(r"ROOT\SYSTEM\X", "xusb22"));
        assert!(!is_gamepad_instance(r"BTHLEDEVICE\{00001812-X}_DEV_VID&02045E_PID&1234\X"));
    }

    #[test]
    #[ignore = "read-only enumeration of local controllers"]
    fn live_active_controller_count() {
        println!("Active controller nodes: {}", enabled_physical_count());
    }

    #[test]
    fn keyboard_is_not_a_gamepad() {
        // 标准键盘：绝不能选进来
        assert!(
            !is_gamepad_instance("HID\\VID_046D&PID_C31C\\8&2F3A4B5C&0&0000"),
            "罗技键盘不能被当成手柄"
        );
        assert!(
            !is_gamepad_instance("HID\\VID_046D&PID_C52B&MI_00\\9&1B2C3D4E&0&0000"),
            "罗技键鼠组合不能被当成手柄"
        );
    }

    #[test]
    fn mouse_is_not_a_gamepad() {
        assert!(
            !is_gamepad_instance("HID\\VID_046D&PID_C077\\6&ABCDEF&0&0000"),
            "鼠标不能被当成手柄"
        );
    }

    #[test]
    fn ig_04_and_above_not_treated_as_pad() {
        // &IG_ 只有 00~03 是 XInput 手柄段；更高是别的用途（如键盘多点）
        assert!(!is_gamepad_instance("HID\\VID_046D&PID_C31C&IG_04\\X"));
    }

    #[test]
    fn non_pad_ble_not_recognized() {
        // BLE 设备但 VID 不在手柄厂商白名单里（举个不存在的厂商号）
        assert!(
            !is_gamepad_instance("BTHLEDEVICE\\{00001812}\\DEV_VID&991234_PID&0001\\X"),
            "非手柄厂商的 BLE 设备不能被当成手柄"
        );
    }

    // ---- 会话标记 ----
    //
    // 这一组是真实事故的护栏：停止挂机与重新开始只隔几百毫秒时，
    // 旧引擎线程的保证恢复会把新会话刚做的接管当场撤销。

    fn marker_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("padctl-session-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_marker_means_no_session() {
        let dir = marker_dir("missing");
        assert!(!is_bot_session_active(&dir));
        // 重复删除也无害（`restore_all` 可能被两个线程同时收尾）
        remove_session_marker(&dir);
        remove_session_marker(&dir);
    }

    #[test]
    fn the_current_process_is_recognised_as_itself() {
        let dir = marker_dir("self");
        write_session_marker(&dir);
        // 标记里写的是**当前测试进程**的 pid，得先确认进程名读得出来。
        let name = read_process_name(std::process::id()).unwrap_or_default();
        if is_our_process(&name) {
            assert!(is_bot_session_active(&dir), "本进程应被判为挂机会话");
        } else {
            // 测试 exe 名字不在白名单里（不同平台/不同构建名）时，
            // 判据的第 3 条必然否决 —— 这正是「pid 被系统复用给别的进程」
            // 要挡住的那种情况，所以这里断言 false 才是对的。
            assert!(
                !is_bot_session_active(&dir),
                "非本软件进程名必须被否决，否则手柄永远不恢复"
            );
        }
        remove_session_marker(&dir);
        assert!(!is_bot_session_active(&dir), "删掉标记后就不再是进行中");
    }

    #[test]
    fn a_dead_pid_is_treated_as_a_crash_leftover() {
        let dir = marker_dir("dead");
        let path = session_marker_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // 0 不是合法 pid：`OpenProcess` 必失败，等价于「进程已死」。
        std::fs::write(&path, "0").unwrap();
        assert!(
            !is_bot_session_active(&dir),
            "进程已死的标记是崩溃残留，必须允许恢复手柄"
        );
    }

    #[test]
    fn a_garbage_marker_never_blocks_restore() {
        let dir = marker_dir("garbage");
        let path = session_marker_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not-a-pid").unwrap();
        assert!(
            !is_bot_session_active(&dir),
            "读不懂的标记不该把用户的手柄永久锁住"
        );
        assert!(!is_other_bot_session_active(&dir));
    }

    #[test]
    fn our_own_marker_never_counts_as_another_session() {
        // **最重要的一条**：退出兜底与引擎线程同一个 pid。若这里判 true，
        // 退出时就会跳过恢复，用户的手柄永远禁用在设备管理器里。
        let dir = marker_dir("own");
        write_session_marker(&dir);
        assert_eq!(session_pid(&dir), Some(std::process::id()));
        assert!(
            !is_other_bot_session_active(&dir),
            "自己的标记绝不能判成『别的会话还在跑』"
        );
    }

    #[test]
    fn another_live_pid_is_respected() {
        // 造一个「别的进程」：写的是父进程/1（pid 1 在 Windows 上是 System，
        // 名字不匹配白名单 → 仍是 false）。这条测的是「pid 不同 + 名字不匹配」
        // 这条组合必须不被当成会话，避免把系统进程误认。
        let dir = marker_dir("other");
        let path = session_marker_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "1").unwrap();
        assert!(!is_other_bot_session_active(&dir), "名字不匹配就不能挡住恢复");
    }

    #[test]
    fn the_process_name_check_covers_all_three_hosts() {
        // 正式版只认 `EfootballBot`；Rust 版可执行文件叫 `PitchConsole.exe`。
        assert!(is_our_process("EfootballBot.exe"));
        assert!(is_our_process("efootballbot.exe"));
        assert!(is_our_process("PitchConsole.exe"));
        assert!(is_our_process("bot-console.exe"));
        // 近似但无关的进程绝不能认（认错 = 手柄永远不恢复）
        assert!(!is_our_process("notepad.exe"));
        assert!(!is_our_process("explorer.exe"));
        assert!(!is_our_process(""));
    }
}
