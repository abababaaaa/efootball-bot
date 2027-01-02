//! 网络监测扩展：强制 P2P（Windows 防火墙规则）、更新服 CloudFront hosts 优选、
//! 以及游戏进程实时连接与延迟探针（对齐 C# `ForcedP2P.cs` / `UpdateHostsOptimizer.cs` / `InGameConnectionMonitor.cs`）。

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const RULE_P2P_UDP: &str = "efootball-bot-p2p-udp";
pub const RULE_P2P_TCP: &str = "efootball-bot-p2p-tcp";
const UDP_PORTS: &str = "5521,10000,30000,50000";
const TCP_PORTS: &str = "30000-35000,5736";

const UPDATE_HOST: &str = "d1ln4m3c7n87ju.cloudfront.net";
const HOSTS_BEGIN: &str = "# ==== efootball update optimize (auto generated) ====";
const HOSTS_END: &str = "# ==== efootball update optimize end ====";

/// 强制 P2P 当前状态。
#[derive(Debug, Clone, Default)]
pub struct P2pStatus {
    pub udp_rule: bool,
    pub tcp_rule: bool,
    pub game_exe: Option<String>,
    pub accelerators: Vec<String>,
}

/// 更新服 hosts 当前状态。
#[derive(Debug, Clone, Default)]
pub struct UpdateHostsStatus {
    pub active_ip: Option<String>,
}

/// 游戏内连接快照（1Hz 轮询）。
#[derive(Debug, Clone, Default)]
pub struct InGameSnapshot {
    pub game_running: bool,
    pub server_label: String,
    pub remote_ip: Option<String>,
    pub remote_port: u16,
    pub udp_ports: Vec<u16>,
    pub rtt_ms: Option<u32>,
    pub detail: String,
}

#[cfg(windows)]
fn run_netsh(args: &[&str]) -> (bool, String) {
    match std::process::Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).to_string()
                + &String::from_utf8_lossy(&out.stderr);
            (out.status.success(), text.trim().to_string())
        }
        Err(e) => (false, format!("执行 netsh 失败：{e}")),
    }
}

#[cfg(not(windows))]
fn run_netsh(_args: &[&str]) -> (bool, String) {
    (false, "仅支持 Windows".into())
}

fn rule_exists(name: &str) -> bool {
    let arg = format!("name={name}");
    let (ok, _) = run_netsh(&["advfirewall", "firewall", "show", "rule", &arg]);
    ok
}

/// 游戏主进程名（国际服 / Steam / 国服）。
pub const GAME_PROCESS_NAMES: [&str; 4] = [
    "eFootball.exe",
    "eFootballSteam.exe",
    "eFootball2024.exe",
    "eFootballOnline.exe",
];

/// 常见加速器 / 代理进程（用于冲突提示与加速隧道 UDP 端口识别）。
pub const ACCELERATOR_PROCESSES: [(&str, &str); 20] = [
    ("uu.exe", "网易 UU"),
    ("accservice.exe", "网易 UU"),
    ("uu_launcher.exe", "网易 UU 加速器"),
    ("uu_ball.exe", "网易 UU"),
    ("xlacc.exe", "迅游加速器"),
    ("xunyou.exe", "迅游加速器"),
    ("xyclient.exe", "迅游加速器"),
    ("xydaemon.exe", "迅游加速器"),
    ("leishen.exe", "雷神加速器"),
    ("qiyou.exe", "奇游加速器"),
    ("clash-verge.exe", "Clash"),
    ("mihomo.exe", "Clash/Mihomo"),
    ("clash.exe", "Clash"),
    ("Clash for Windows.exe", "Clash"),
    ("v2ray.exe", "V2Ray"),
    ("v2rayN.exe", "V2RayN"),
    ("sing-box.exe", "sing-box"),
    ("wireguard.exe", "WireGuard"),
    ("netch.exe", "Netch"),
    ("ExitLag.exe", "ExitLag"),
];

/// 检查常见加速器进程（避免开启强制 P2P 与加速器冲突）。
pub fn running_accelerators() -> Vec<String> {
    let mut found = Vec::new();
    for (exe, label) in ACCELERATOR_PROCESSES {
        if !crate::gamepath::pids_of(exe).is_empty() {
            let s = label.to_string();
            if !found.contains(&s) {
                found.push(s);
            }
        }
    }
    found
}

/// 查询强制 P2P 防火墙规则状态。
pub fn p2p_status() -> P2pStatus {
    let profile = crate::gamepath::profile(true);
    let game_exe = crate::gamepath::locate_game_exe(profile, None)
        .map(|p| p.to_string_lossy().to_string());
    P2pStatus {
        udp_rule: rule_exists(RULE_P2P_UDP),
        tcp_rule: rule_exists(RULE_P2P_TCP),
        game_exe,
        accelerators: running_accelerators(),
    }
}

/// 判定 `netsh advfirewall firewall show rule` 输出是否为「无匹配规则」。
fn no_matching_rule(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no rules match")
        || text.contains("没有与指定标准相匹配的规则")
        || text.contains("没有与指定条件相匹配的规则")
        || text.contains("找不到与指定条件相匹配的规则")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RuleState {
    Absent,
    Present,
    /// 查询失败且输出不像「无匹配规则」：状态未知，不能静默当成不存在。
    Unknown(String),
}

fn query_rule_state(exec: &mut dyn FnMut(&[&str]) -> (bool, String), name: &str) -> RuleState {
    let arg = format!("name={name}");
    let (ok, out) = exec(&["advfirewall", "firewall", "show", "rule", &arg]);
    let out = out.trim();
    if no_matching_rule(out) {
        return RuleState::Absent;
    }
    if ok {
        return RuleState::Present;
    }
    RuleState::Unknown(if out.is_empty() { "无输出".into() } else { out.to_string() })
}

fn delete_rule_with(
    exec: &mut dyn FnMut(&[&str]) -> (bool, String),
    name: &str,
    label: &str,
    reasons: &mut Vec<String>,
) -> bool {
    let arg = format!("name={name}");
    let (ok, out) = exec(&["advfirewall", "firewall", "delete", "rule", &arg]);
    if ok || no_matching_rule(&out) {
        return true;
    }
    let out = out.trim();
    reasons.push(format!(
        "删除 {label} 规则（{name}）失败：{}",
        if out.is_empty() { "无输出" } else { out }
    ));
    false
}

fn describe_rule_result(before: &RuleState, after: &RuleState, label: &str, name: &str) -> String {
    match after {
        RuleState::Absent => format!(
            "{label} 规则（{name}）：{}",
            if matches!(before, RuleState::Absent) {
                "原本不存在（已确认）"
            } else {
                "已移除（复核确认）"
            }
        ),
        RuleState::Present => format!("{label} 规则（{name}）：仍存在"),
        RuleState::Unknown(err) => {
            format!("{label} 规则（{name}）：复核失败，无法确认是否已移除（{err}）")
        }
    }
}

/// 关闭强制 P2P 的可测实现：`exec` 注入 `netsh` 调用（返回 `(是否成功, 输出)`）。
fn p2p_disable_with(exec: &mut dyn FnMut(&[&str]) -> (bool, String)) -> Result<String, String> {
    let udp_before = query_rule_state(exec, RULE_P2P_UDP);
    let tcp_before = query_rule_state(exec, RULE_P2P_TCP);
    if matches!(udp_before, RuleState::Absent) && matches!(tcp_before, RuleState::Absent) {
        return Ok("强制 P2P 当前未开启（未发现对应防火墙规则）".into());
    }

    let mut reasons = Vec::new();
    // 查询失败（非「无匹配规则」）时状态未知，仍尝试删除，避免残留规则被忽略。
    if !matches!(udp_before, RuleState::Absent) {
        delete_rule_with(exec, RULE_P2P_UDP, "UDP", &mut reasons);
    }
    if !matches!(tcp_before, RuleState::Absent) {
        delete_rule_with(exec, RULE_P2P_TCP, "TCP", &mut reasons);
    }

    let udp_after = query_rule_state(exec, RULE_P2P_UDP);
    let tcp_after = query_rule_state(exec, RULE_P2P_TCP);
    if matches!(udp_after, RuleState::Absent)
        && matches!(tcp_after, RuleState::Absent)
        && reasons.is_empty()
    {
        return Ok("已关闭强制 P2P 并复核确认 UDP / TCP 防火墙规则均已移除".into());
    }

    for (label, before, after) in [
        ("UDP", &udp_before, &udp_after),
        ("TCP", &tcp_before, &tcp_after),
    ] {
        if let RuleState::Unknown(err) = before {
            reasons.push(format!("删除前查询 {label} 规则状态失败：{err}"));
        }
        if let RuleState::Unknown(err) = after {
            reasons.push(format!("删除后复核 {label} 规则状态失败：{err}"));
        }
    }
    if reasons.is_empty() {
        reasons.push("删除命令返回成功但复核发现规则仍存在".into());
    }

    let udp_desc = describe_rule_result(&udp_before, &udp_after, "UDP", RULE_P2P_UDP);
    let tcp_desc = describe_rule_result(&tcp_before, &tcp_after, "TCP", RULE_P2P_TCP);
    Err(format!(
        "关闭强制 P2P 未完全成功：{udp_desc}；{tcp_desc}。失败原因：{}。可再次点击「关闭强制 P2P」重试清理，或以管理员身份运行后重试；如需恢复开启可点击「开启强制 P2P」。",
        reasons.join("；")
    ))
}

/// 开启强制 P2P 的可测实现：`exec` 注入 `netsh` 调用，`exe_path` 为游戏可执行文件路径。
fn p2p_enable_with(
    block_tcp: bool,
    exe_path: &str,
    exec: &mut dyn FnMut(&[&str]) -> (bool, String),
) -> Result<String, String> {
    if let Err(err) = p2p_disable_with(exec) {
        return Err(format!("清理旧规则失败，未继续开启：{err}"));
    }

    let name_udp = format!("name={RULE_P2P_UDP}");
    let prog = format!("program={exe_path}");
    let ports_udp = format!("remoteport={UDP_PORTS}");
    let (ok, out) = exec(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &name_udp,
        "dir=out",
        "action=block",
        "protocol=UDP",
        &ports_udp,
        &prog,
        "enable=yes",
    ]);
    if !ok {
        return Err(format!("添加 UDP 规则失败（请以管理员身份运行）：{}", out.trim()));
    }

    if block_tcp {
        let name_tcp = format!("name={RULE_P2P_TCP}");
        let ports_tcp = format!("remoteport={TCP_PORTS}");
        let (ok2, out2) = exec(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &name_tcp,
            "dir=out",
            "action=block",
            "protocol=TCP",
            &ports_tcp,
            &prog,
            "enable=yes",
        ]);
        if !ok2 {
            let (rollback_ok, rollback_out) =
                exec(&["advfirewall", "firewall", "delete", "rule", &name_udp]);
            let udp_after = query_rule_state(exec, RULE_P2P_UDP);
            let rollback_clean = (rollback_ok || no_matching_rule(&rollback_out))
                && matches!(udp_after, RuleState::Absent);
            return if rollback_clean {
                Err(format!(
                    "添加 TCP 规则失败：{}；已回滚删除 UDP 规则并复核确认移除，未留下部分启用状态（请以管理员身份运行后重试）",
                    out2.trim()
                ))
            } else {
                let check = match &udp_after {
                    RuleState::Absent => "复核显示已移除".to_string(),
                    RuleState::Present => "复核显示仍存在".to_string(),
                    RuleState::Unknown(err) => format!("复核失败（{err}）"),
                };
                Err(format!(
                    "添加 TCP 规则失败：{}；UDP 规则回滚失败（删除结果：{}；{check}），{RULE_P2P_UDP} 可能仍残留，请手动删除该规则或再次点击「关闭强制 P2P」清理后重试",
                    out2.trim(),
                    rollback_out.trim()
                ))
            };
        }
        return Ok("已开启强制 P2P（已屏蔽服务器模式 UDP + TCP 端口）".into());
    }

    Ok("已开启强制 P2P（已屏蔽服务器模式 UDP 端口）".into())
}

/// 开启强制 P2P（需管理员权限）。
pub fn p2p_enable(block_tcp: bool) -> Result<String, String> {
    let accs = running_accelerators();
    if !accs.is_empty() {
        return Err(format!(
            "检测到正在运行的加速器（{}），开启强制 P2P 可能导致无法通过联机检测，请先关闭加速器",
            accs.join(" / ")
        ));
    }
    let profile = crate::gamepath::profile(true);
    let exe = crate::gamepath::locate_game_exe(profile, None)
        .ok_or_else(|| "未定位到国际服 eFootball.exe，请先启动一次游戏或在路径设置中定位".to_string())?;
    let exe_str = exe.to_string_lossy().to_string();
    p2p_enable_with(block_tcp, &exe_str, &mut run_netsh)
}

/// 关闭强制 P2P（删除防火墙规则）。
pub fn p2p_disable() -> Result<String, String> {
    p2p_disable_with(&mut run_netsh)
}

fn hosts_path() -> std::path::PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    Path::new(&root).join("System32").join("drivers").join("etc").join("hosts")
}

/// 读取当前 hosts 中是否存在更新服加速规则。
pub fn update_hosts_status() -> UpdateHostsStatus {
    let path = hosts_path();
    let Ok(content) = std::fs::read_to_string(&path) else {
        return UpdateHostsStatus::default();
    };
    let mut inside = false;
    for line in content.lines() {
        let t = line.trim();
        if t == HOSTS_BEGIN {
            inside = true;
            continue;
        }
        if t == HOSTS_END {
            break;
        }
        if inside && t.contains(UPDATE_HOST) {
            if let Some(ip) = t.split_whitespace().next() {
                return UpdateHostsStatus {
                    active_ip: Some(ip.to_string()),
                };
            }
        }
    }
    UpdateHostsStatus::default()
}

fn tcp_probe_ms(ip: Ipv4Addr, port: u16, timeout_ms: u64) -> Option<u32> {
    let addr = SocketAddr::new(IpAddr::V4(ip), port);
    let t0 = Instant::now();
    TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).ok()?;
    Some(t0.elapsed().as_millis().max(1) as u32)
}

#[cfg(windows)]
fn flush_dns() {
    let _ = std::process::Command::new("ipconfig")
        .arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

#[cfg(not(windows))]
fn flush_dns() {}

fn strip_hosts_block(content: &str) -> String {
    let mut out = Vec::new();
    let mut inside = false;
    for line in content.lines() {
        let t = line.trim();
        if t == HOSTS_BEGIN {
            inside = true;
            continue;
        }
        if t == HOSTS_END {
            inside = false;
            continue;
        }
        if !inside {
            out.push(line);
        }
    }
    let mut joined = out.join("\r\n");
    if !joined.is_empty() && !joined.ends_with("\r\n") {
        joined.push_str("\r\n");
    }
    joined
}

/// 测速优选 CloudFront 更新服 IP 并写入 hosts（需管理员权限）。
pub fn optimize_update_hosts() -> Result<String, String> {
    let addrs = (UPDATE_HOST, 443)
        .to_socket_addrs()
        .map_err(|e| format!("解析 {UPDATE_HOST} 失败：{e}"))?;
    let mut ips: Vec<Ipv4Addr> = addrs
        .filter_map(|a| match a.ip() {
            IpAddr::V4(v4) => Some(v4),
            _ => None,
        })
        .collect();
    ips.sort();
    ips.dedup();
    if ips.is_empty() {
        return Err(format!("未解析到 {UPDATE_HOST} 的 IPv4 地址"));
    }

    let mut best: Option<(Ipv4Addr, u32)> = None;
    for ip in &ips {
        if let Some(ms) = tcp_probe_ms(*ip, 443, 1200) {
            if best.map_or(true, |(_, bms)| ms < bms) {
                best = Some((*ip, ms));
            }
        }
    }
    let (best_ip, best_ms) = best.ok_or_else(|| {
        format!("探测 {} 个 CloudFront 节点全部超时，未修改 hosts", ips.len())
    })?;

    let path = hosts_path();
    let orig = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取 hosts 失败（需管理员权限）：{e}"))?;
    let bak = path.with_extension("efb-update.bak");
    if !bak.exists() {
        let _ = std::fs::write(&bak, &orig);
    }
    let mut clean = strip_hosts_block(&orig);
    clean.push_str(&format!(
        "{HOSTS_BEGIN}\r\n{best_ip} {UPDATE_HOST}\r\n{HOSTS_END}\r\n"
    ));
    std::fs::write(&path, clean)
        .map_err(|e| format!("写入 hosts 失败（请以管理员身份运行或放行杀软）：{e}"))?;
    flush_dns();
    Ok(format!(
        "已优选更新服节点 {best_ip}（TCP 443 延迟 {best_ms}ms，共探测 {} 个节点）并刷新 DNS",
        ips.len()
    ))
}

/// 还原 hosts 中写入的更新服优化规则。
pub fn restore_update_hosts() -> Result<String, String> {
    let path = hosts_path();
    let orig = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取 hosts 失败（需管理员权限）：{e}"))?;
    let clean = strip_hosts_block(&orig);
    std::fs::write(&path, clean)
        .map_err(|e| format!("写入 hosts 失败（请以管理员身份运行）：{e}"))?;
    flush_dns();
    Ok("已还原 hosts 更新服配置并刷新 DNS".into())
}

// ===========================================================================
// 游戏内实时连接监控（基于 Windows iphlpapi 进程连接表 + TCP/ICMP 1Hz 测速）
// ===========================================================================

#[cfg(windows)]
fn query_pid_endpoints(pids: &[u32]) -> (Vec<(Ipv4Addr, u16)>, Vec<u16>) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibTcpRowOwnerPid {
        state: u32,
        local_addr: u32,
        local_port: u32,
        remote_addr: u32,
        remote_port: u32,
        owning_pid: u32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibUdpRowOwnerPid {
        local_addr: u32,
        local_port: u32,
        owning_pid: u32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            p_tcp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
        fn GetExtendedUdpTable(
            p_udp_table: *mut u8,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_CONNECTIONS: u32 = 4;
    const UDP_TABLE_OWNER_PID: u32 = 1;

    let mut remotes = Vec::new();
    let mut udp_ports = Vec::new();

    unsafe {
        let mut size: u32 = 0;
        let _ = GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        );
        if size > 4 {
            let mut buf = vec![0u8; size as usize + 1024];
            let mut cap = buf.len() as u32;
            if GetExtendedTcpTable(
                buf.as_mut_ptr(),
                &mut cap,
                0,
                AF_INET,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            ) == 0
            {
                let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                let row_sz = std::mem::size_of::<MibTcpRowOwnerPid>();
                for i in 0..count {
                    let off = 4 + i * row_sz;
                    if off + row_sz > buf.len() {
                        break;
                    }
                    let row = std::ptr::read_unaligned(buf.as_ptr().add(off) as *const MibTcpRowOwnerPid);
                    // state 5 = MIB_TCP_STATE_ESTAB
                    if row.state == 5 && pids.contains(&row.owning_pid) {
                        let ip = Ipv4Addr::from(u32::from_be(row.remote_addr));
                        let port = u16::from_be((row.remote_port & 0xFFFF) as u16);
                        if !ip.is_loopback() && !ip.is_unspecified() && port > 0 {
                            remotes.push((ip, port));
                        }
                    }
                }
            }
        }

        let mut usize_b: u32 = 0;
        let _ = GetExtendedUdpTable(
            std::ptr::null_mut(),
            &mut usize_b,
            0,
            AF_INET,
            UDP_TABLE_OWNER_PID,
            0,
        );
        if usize_b > 4 {
            let mut buf = vec![0u8; usize_b as usize + 1024];
            let mut cap = buf.len() as u32;
            if GetExtendedUdpTable(
                buf.as_mut_ptr(),
                &mut cap,
                0,
                AF_INET,
                UDP_TABLE_OWNER_PID,
                0,
            ) == 0
            {
                let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                let row_sz = std::mem::size_of::<MibUdpRowOwnerPid>();
                for i in 0..count {
                    let off = 4 + i * row_sz;
                    if off + row_sz > buf.len() {
                        break;
                    }
                    let row = std::ptr::read_unaligned(buf.as_ptr().add(off) as *const MibUdpRowOwnerPid);
                    if pids.contains(&row.owning_pid) {
                        let port = u16::from_be((row.local_port & 0xFFFF) as u16);
                        if port > 0 && !udp_ports.contains(&port) {
                            udp_ports.push(port);
                        }
                    }
                }
            }
        }
    }

    (remotes, udp_ports)
}

#[cfg(not(windows))]
fn query_pid_endpoints(_pids: &[u32]) -> (Vec<(Ipv4Addr, u16)>, Vec<u16>) {
    (Vec::new(), Vec::new())
}

/// 查询当前运行中的游戏进程 PID 与其绑定的本地 UDP 端口集合（供 Npcap 进程归属过滤）。
pub fn game_udp_ports() -> (Vec<u32>, HashSet<u16>) {
    let mut pids = Vec::new();
    for exe in GAME_PROCESS_NAMES {
        for pid in crate::gamepath::pids_of(exe) {
            if !pids.contains(&pid) {
                pids.push(pid);
            }
        }
    }
    if pids.is_empty() {
        return (pids, HashSet::new());
    }
    let (_, udp_ports) = query_pid_endpoints(&pids);
    (pids, udp_ports.into_iter().collect())
}

/// 查询当前运行中的加速器/代理进程名称与其绑定的本地 UDP 端口集合（用于识别加速隧道流量）。
pub fn accelerator_udp_ports() -> (Vec<String>, HashSet<u16>) {
    let mut names = Vec::new();
    let mut pids = Vec::new();
    for (exe, label) in ACCELERATOR_PROCESSES {
        let found = crate::gamepath::pids_of(exe);
        if !found.is_empty() {
            let s = label.to_string();
            if !names.contains(&s) {
                names.push(s);
            }
            for pid in found {
                if !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
    }
    if pids.is_empty() {
        return (names, HashSet::new());
    }
    let (_, udp_ports) = query_pid_endpoints(&pids);
    (names, udp_ports.into_iter().collect())
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64))
}

/// 轻量查询当前游戏进程的 TCP 已建立公网远端与本地 UDP 端口（不做阻塞测速，供连接表回落模式使用）。
pub fn query_game_tcp_endpoints() -> (bool, String, Vec<(Ipv4Addr, u16)>, Vec<u16>) {
    let intl_pids = crate::gamepath::pids_of(crate::gamepath::profile(true).process_name);
    let cn_pids = crate::gamepath::pids_of(crate::gamepath::profile(false).process_name);
    let (pids, server_label) = if !intl_pids.is_empty() {
        (intl_pids, "国际服 (eFootball.exe)".to_string())
    } else if !cn_pids.is_empty() {
        (cn_pids, "国服 (eFootballOnline.exe)".to_string())
    } else {
        let (extra_pids, _) = game_udp_ports();
        if extra_pids.is_empty() {
            return (false, "未检测到运行中的游戏进程".into(), Vec::new(), Vec::new());
        }
        (extra_pids, "游戏进程".to_string())
    };
    let (remotes, udp_ports) = query_pid_endpoints(&pids);
    let public_remotes: Vec<(Ipv4Addr, u16)> = remotes
        .into_iter()
        .filter(|(ip, _)| is_public_ipv4(*ip))
        .collect();
    (true, server_label, public_remotes, udp_ports)
}

/// 探测当前运行中的国际服/国服游戏连接与实时延迟。
pub fn probe_game_connections() -> InGameSnapshot {
    let (running, server_label, remotes, udp_ports) = query_game_tcp_endpoints();
    if !running {
        return InGameSnapshot {
            game_running: false,
            server_label,
            detail: "请先启动国际服或国服客户端".into(),
            ..Default::default()
        };
    }

    // 优先选对战/大厅端口（5735/5736/30000..35000），其次任意已建立的公网远端连接
    let chosen = remotes
        .iter()
        .find(|(_, p)| *p == 5736 || *p == 5735 || (30000..=35000).contains(p))
        .or_else(|| remotes.first())
        .copied();

    let (remote_ip, remote_port, rtt_ms) = if let Some((ip, port)) = chosen {
        let rtt = tcp_probe_ms(ip, port, 700)
            .or_else(|| tcp_probe_ms(ip, 443, 700))
            .or_else(|| crate::netprobe::icmp_ping_once(&ip.to_string(), 700).ms());
        (Some(ip.to_string()), port, rtt)
    } else {
        (None, 0, None)
    };

    let detail = match (&remote_ip, rtt_ms) {
        (Some(ip), Some(ms)) => format!("已连服务器 {ip}:{remote_port} · RTT {ms}ms · 本地 UDP {} 个端口", udp_ports.len()),
        (Some(ip), None) => format!("已连服务器 {ip}:{remote_port} · 探针超时（可能禁 Ping/TCP）· 本地 UDP {} 个端口", udp_ports.len()),
        (None, _) => format!("游戏运行中（本地 UDP {} 个端口，等待建立对局连接）", udp_ports.len()),
    };

    InGameSnapshot {
        game_running: true,
        server_label,
        remote_ip,
        remote_port,
        udp_ports,
        rtt_ms,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const UDP_NAME: &str = "name=efootball-bot-p2p-udp";
    const TCP_NAME: &str = "name=efootball-bot-p2p-tcp";
    const NO_MATCH_EN: &str = "No rules match the specified criteria.";
    const NO_MATCH_CN: &str = "没有与指定标准相匹配的规则。";
    const ELEVATION_ERR: &str = "The requested operation requires elevation.";

    #[derive(Default)]
    struct FakeNetsh {
        rules: HashSet<String>,
        /// 所有 show 直接返回此结果，用于模拟查询权限错误或无匹配文案。
        show_error: Option<(bool, String)>,
        /// 指定规则的删除结果覆盖：`(规则名, 是否成功, 输出)`。
        delete_override: Option<(String, bool, String)>,
        /// 所有删除直接失败，用于模拟权限不足。
        delete_all_error: Option<String>,
        /// 指定规则删除返回成功但不移除，模拟「报成功但复核仍存在」。
        delete_noop: Option<String>,
        /// 指定协议的添加结果覆盖：`("UDP" / "TCP", 是否成功, 输出)`。
        add_override: Option<(String, bool, String)>,
        calls: Vec<Vec<String>>,
    }

    impl FakeNetsh {
        fn with_rules(rules: &[&str]) -> Self {
            Self {
                rules: rules.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            }
        }

        fn exec(&mut self, args: &[&str]) -> (bool, String) {
            self.calls.push(args.iter().map(|s| s.to_string()).collect());
            let v: Vec<&str> = args.iter().copied().collect();
            match v.as_slice() {
                ["advfirewall", "firewall", "show", "rule", name] => {
                    if let Some((ok, out)) = &self.show_error {
                        return (*ok, out.clone());
                    }
                    if self.rules.contains(*name) {
                        (true, format!("规则名称: {name}\n已启用: Yes"))
                    } else {
                        (false, NO_MATCH_EN.into())
                    }
                }
                ["advfirewall", "firewall", "delete", "rule", name] => {
                    if let Some(out) = &self.delete_all_error {
                        return (false, out.clone());
                    }
                    if let Some((target, ok, out)) = &self.delete_override {
                        if target == name {
                            return (*ok, out.clone());
                        }
                    }
                    if self.delete_noop.as_deref() == Some(*name) {
                        return (true, "Ok.".into());
                    }
                    if self.rules.remove(*name) {
                        (true, "Ok.".into())
                    } else {
                        (false, NO_MATCH_EN.into())
                    }
                }
                ["advfirewall", "firewall", "add", "rule", name, ..] => {
                    if let Some((proto, ok, out)) = &self.add_override {
                        let is_target = (proto == "UDP" && *name == UDP_NAME)
                            || (proto == "TCP" && *name == TCP_NAME);
                        if is_target {
                            return (*ok, out.clone());
                        }
                    }
                    self.rules.insert((*name).to_string());
                    (true, "Ok.".into())
                }
                _ => (false, "未知命令".into()),
            }
        }

        fn count(&self, verb: &str) -> usize {
            self.calls
                .iter()
                .filter(|c| c.get(2).map(String::as_str) == Some(verb))
                .count()
        }
    }

    #[test]
    fn disable_when_absent_and_repeated() {
        let mut fake = FakeNetsh::default();
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let first = p2p_disable_with(&mut exec).unwrap();
            let second = p2p_disable_with(&mut exec).unwrap();
            assert!(first.contains("当前未开启"), "{first}");
            assert!(second.contains("当前未开启"), "{second}");
        }
        assert!(fake.rules.is_empty());
        assert_eq!(fake.count("delete"), 0);

        // 中文 Windows 的「无匹配规则」文案（即便退出码为 0）同样视为不存在。
        let mut fake = FakeNetsh::default();
        fake.show_error = Some((true, NO_MATCH_CN.into()));
        let mut exec = |args: &[&str]| fake.exec(args);
        let msg = p2p_disable_with(&mut exec).unwrap();
        assert!(msg.contains("当前未开启"), "{msg}");
    }

    #[test]
    fn disable_single_and_both_rules_success() {
        for rules in [
            &[UDP_NAME][..],
            &[TCP_NAME][..],
            &[UDP_NAME, TCP_NAME][..],
        ] {
            let mut fake = FakeNetsh::with_rules(rules);
            {
                let mut exec = |args: &[&str]| fake.exec(args);
                let msg = p2p_disable_with(&mut exec).unwrap();
                assert!(msg.contains("复核确认"), "{msg}");
            }
            assert!(fake.rules.is_empty());
            assert_eq!(fake.count("delete"), rules.len());
            assert_eq!(fake.count("show"), 4);
        }
    }

    #[test]
    fn disable_delete_error_and_success_but_still_present() {
        let mut fake = FakeNetsh::with_rules(&[UDP_NAME, TCP_NAME]);
        fake.delete_override = Some((UDP_NAME.into(), false, "Access is denied.".into()));
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_disable_with(&mut exec).unwrap_err();
            assert!(err.contains("UDP 规则"), "{err}");
            assert!(err.contains("仍存在"), "{err}");
            assert!(err.contains("Access is denied."), "{err}");
            assert!(err.contains("TCP 规则"), "{err}");
        }
        assert_eq!(fake.rules, HashSet::from([UDP_NAME.to_string()]));

        let mut fake = FakeNetsh::with_rules(&[TCP_NAME]);
        fake.delete_noop = Some(TCP_NAME.into());
        let mut exec = |args: &[&str]| fake.exec(args);
        let err = p2p_disable_with(&mut exec).unwrap_err();
        assert!(err.contains("TCP 规则"), "{err}");
        assert!(err.contains("仍存在"), "{err}");
        assert!(err.contains("删除命令返回成功但复核发现规则仍存在"), "{err}");
    }

    #[test]
    fn disable_partial_success() {
        let mut fake = FakeNetsh::with_rules(&[UDP_NAME, TCP_NAME]);
        fake.delete_override = Some((TCP_NAME.into(), false, "Access is denied.".into()));
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_disable_with(&mut exec).unwrap_err();
            assert!(err.contains("UDP 规则（efootball-bot-p2p-udp）：已移除（复核确认）"), "{err}");
            assert!(err.contains("TCP 规则（efootball-bot-p2p-tcp）：仍存在"), "{err}");
            assert!(err.contains("Access is denied."), "{err}");
            assert!(err.contains("关闭强制 P2P"), "{err}");
        }
        assert_eq!(fake.rules, HashSet::from([TCP_NAME.to_string()]));
    }

    #[test]
    fn disable_query_permission_error_not_treated_as_absent() {
        let mut fake = FakeNetsh::with_rules(&[UDP_NAME, TCP_NAME]);
        fake.show_error = Some((false, ELEVATION_ERR.into()));
        fake.delete_all_error = Some(ELEVATION_ERR.into());
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_disable_with(&mut exec).unwrap_err();
            assert!(err.contains("查询 UDP 规则状态失败"), "{err}");
            assert!(err.contains("查询 TCP 规则状态失败"), "{err}");
            assert!(err.contains(ELEVATION_ERR), "{err}");
        }
        // 查询状态未知时仍尝试删除两条规则，但不得误报为「规则不存在」。
        assert_eq!(fake.count("delete"), 2);
        assert_eq!(fake.rules.len(), 2);
    }

    #[test]
    fn enable_cleanup_failure_aborts() {
        let mut fake = FakeNetsh::with_rules(&[UDP_NAME]);
        fake.show_error = Some((false, ELEVATION_ERR.into()));
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_enable_with(true, r"C:\Program Files\eFootball\eFootball.exe", &mut exec)
                .unwrap_err();
            assert!(err.starts_with("清理旧规则失败，未继续开启"), "{err}");
            assert!(err.contains(ELEVATION_ERR), "{err}");
        }
        assert_eq!(fake.count("add"), 0);
    }

    #[test]
    fn enable_tcp_failure_rolls_back_udp() {
        let mut fake = FakeNetsh::default();
        fake.add_override = Some(("TCP".into(), false, "Access is denied.".into()));
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_enable_with(true, r"C:\Program Files\eFootball\eFootball.exe", &mut exec)
                .unwrap_err();
            assert!(err.contains("添加 TCP 规则失败"), "{err}");
            assert!(err.contains("已回滚删除 UDP 规则并复核确认移除"), "{err}");
        }
        assert!(fake.rules.is_empty());
    }

    #[test]
    fn enable_tcp_failure_rollback_fails() {
        let mut fake = FakeNetsh::default();
        fake.add_override = Some(("TCP".into(), false, "Access is denied.".into()));
        fake.delete_override = Some((UDP_NAME.into(), false, "Rollback delete failed.".into()));
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let err = p2p_enable_with(true, r"C:\Program Files\eFootball\eFootball.exe", &mut exec)
                .unwrap_err();
            assert!(err.contains("添加 TCP 规则失败"), "{err}");
            assert!(err.contains("UDP 规则回滚失败"), "{err}");
            assert!(err.contains("Rollback delete failed."), "{err}");
            assert!(err.contains("仍残留"), "{err}");
        }
        assert_eq!(fake.rules, HashSet::from([UDP_NAME.to_string()]));
    }

    #[test]
    fn enable_both_success() {
        let mut fake = FakeNetsh::default();
        {
            let mut exec = |args: &[&str]| fake.exec(args);
            let msg = p2p_enable_with(true, r"C:\Program Files\eFootball\eFootball.exe", &mut exec)
                .unwrap();
            assert!(msg.contains("UDP + TCP"), "{msg}");
        }
        assert_eq!(fake.rules.len(), 2);
    }
}
