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

    // 先清旧规则再新建，保证幂等
    let _ = p2p_disable();

    let name_udp = format!("name={RULE_P2P_UDP}");
    let prog = format!("program={exe_str}");
    let ports_udp = format!("remoteport={UDP_PORTS}");
    let (ok, out) = run_netsh(&[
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
        return Err(format!("添加 UDP 规则失败（请以管理员身份运行）：{out}"));
    }

    if block_tcp {
        let name_tcp = format!("name={RULE_P2P_TCP}");
        let ports_tcp = format!("remoteport={TCP_PORTS}");
        let (ok2, out2) = run_netsh(&[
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
            return Err(format!("UDP 规则已添加，但添加 TCP 规则失败：{out2}"));
        }
        return Ok("已开启强制 P2P（已屏蔽服务器模式 UDP + TCP 端口）".into());
    }

    Ok("已开启强制 P2P（已屏蔽服务器模式 UDP 端口）".into())
}

/// 关闭强制 P2P（删除防火墙规则）。
pub fn p2p_disable() -> Result<String, String> {
    let name_udp = format!("name={RULE_P2P_UDP}");
    let name_tcp = format!("name={RULE_P2P_TCP}");
    let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", &name_udp]);
    let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", &name_tcp]);
    Ok("已关闭强制 P2P 并移除对应防火墙规则".into())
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
