//! 游戏内网络质量监控引擎：
//! - 优先动态加载 Npcap (`%SystemRoot%\System32\Npcap\wpcap.dll`) 抓包：
//!   按默认路由出口 IPv4 精准选择物理网卡并附加 TAP/TUN/Wintun 加速网卡；
//!   结合 `iphlpapi` 进程 UDP 端口白名单（`eFootball.exe` / `eFootballOnline.exe` + 常见加速器隧道），
//!   解析 Ethernet/VLAN/Null/RawIP → IPv4 → UDP，隔离计算 STUN 真实对局 RTT、
//!   抓包回包间隔抖动、按实际采样时间换算上下行 pps / kbps、异步非阻塞 1Hz 探测、
//!   双向质量序列 (`.`/`_`/`X`) 与独立整场评级小结。
//! - 未安装 Npcap 或驱动不可打开时自动回落到系统 `iphlpapi` 连接表 + 异步探测，
//!   并在 `note` 中给出明确诊断原因。

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_int, c_uchar, c_uint, c_void, CStr, CString};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use crate::{netprobe, netroute, servers};

/// 一场结束后的网络质量评级小结。
#[derive(Debug, Clone)]
pub struct MatchSummary {
    pub grade: String,
    pub line: String,
}

/// 每秒推送给 UI / 悬浮窗的完整对局网络快照。
#[derive(Debug, Clone)]
pub struct RichInGameUpdate {
    pub using_npcap: bool,
    pub state: String,
    pub remote: String,
    pub region: String,
    pub delay_ms: i32,
    pub delay_source: String,
    pub stun_rtt_ms: i32,
    pub tcping_ms: i32,
    pub min_ms: i32,
    pub avg_ms: i32,
    pub max_ms: i32,
    pub jitter_ms: i32,
    pub loss_pct: f32,
    pub bars_estimate: f32,
    pub up_pps: u32,
    pub down_pps: u32,
    pub up_kbps: u32,
    pub down_kbps: u32,
    pub peers: u32,
    pub direction: String,
    pub curve: Vec<i32>,
    pub note: String,
    pub new_match_summary: Option<MatchSummary>,
}

impl Default for RichInGameUpdate {
    fn default() -> Self {
        Self {
            using_npcap: false,
            state: "未启动监控".to_string(),
            remote: "—".to_string(),
            region: "等待进比赛…".to_string(),
            delay_ms: -1,
            delay_source: String::new(),
            stun_rtt_ms: -1,
            tcping_ms: -1,
            min_ms: -1,
            avg_ms: -1,
            max_ms: -1,
            jitter_ms: -1,
            loss_pct: -1.0,
            bars_estimate: -1.0,
            up_pps: 0,
            down_pps: 0,
            up_kbps: 0,
            down_kbps: 0,
            peers: 0,
            direction: String::new(),
            curve: Vec::new(),
            note: String::new(),
            new_match_summary: None,
        }
    }
}

/// 检查本机是否已安装 Npcap (`wpcap.dll` 可加载，进程内缓存一次，不污染全局 DLL 搜索路径)。
pub fn is_npcap_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        WpcapApi::cached().is_some()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
#[allow(non_camel_case_types)]
mod wpcap_ffi {
    use super::*;

    #[repr(C)]
    pub struct SockAddr {
        pub sa_family: u16,
        pub sa_data: [u8; 14],
    }

    #[repr(C)]
    pub struct PcapAddr {
        pub next: *mut PcapAddr,
        pub addr: *mut SockAddr,
        pub netmask: *mut SockAddr,
        pub broadaddr: *mut SockAddr,
        pub dstaddr: *mut SockAddr,
    }

    #[repr(C)]
    pub struct PcapIf {
        pub next: *mut PcapIf,
        pub name: *mut c_char,
        pub description: *mut c_char,
        pub addresses: *mut PcapAddr,
        pub flags: c_uint,
    }

    #[repr(C)]
    pub struct TimeVal {
        pub tv_sec: i32,
        pub tv_usec: i32,
    }

    #[repr(C)]
    pub struct PcapPkthdr {
        pub ts: TimeVal,
        pub caplen: c_uint,
        pub len: c_uint,
    }

    #[repr(C)]
    pub struct BpfProgram {
        pub bf_len: c_uint,
        pub bf_insns: *mut c_void,
    }

    pub const PCAP_IF_LOOPBACK: c_uint = 0x0000_0001;
    pub const AF_INET: u16 = 2;
    pub const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
    pub const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

    pub type FnFindAllDevs = unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int;
    pub type FnFreeAllDevs = unsafe extern "C" fn(*mut PcapIf);
    pub type FnOpenLive =
        unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, *mut c_char) -> *mut c_void;
    pub type FnClose = unsafe extern "C" fn(*mut c_void);
    pub type FnNextEx =
        unsafe extern "C" fn(*mut c_void, *mut *const PcapPkthdr, *mut *const c_uchar) -> c_int;
    pub type FnDataLink = unsafe extern "C" fn(*mut c_void) -> c_int;
    pub type FnCompile =
        unsafe extern "C" fn(*mut c_void, *mut BpfProgram, *const c_char, c_int, c_uint) -> c_int;
    pub type FnSetFilter = unsafe extern "C" fn(*mut c_void, *mut BpfProgram) -> c_int;
    pub type FnFreeCode = unsafe extern "C" fn(*mut BpfProgram);

    #[link(name = "kernel32")]
    extern "system" {
        pub fn LoadLibraryExW(name: *const u16, reserved: *mut c_void, flags: u32) -> *mut c_void;
        pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
struct WpcapApi {
    find_all_devs: wpcap_ffi::FnFindAllDevs,
    free_all_devs: wpcap_ffi::FnFreeAllDevs,
    open_live: wpcap_ffi::FnOpenLive,
    close: wpcap_ffi::FnClose,
    next_ex: wpcap_ffi::FnNextEx,
    datalink: wpcap_ffi::FnDataLink,
    compile: wpcap_ffi::FnCompile,
    setfilter: wpcap_ffi::FnSetFilter,
    freecode: wpcap_ffi::FnFreeCode,
}

#[cfg(target_os = "windows")]
impl WpcapApi {
    fn cached() -> Option<Self> {
        static CACHE: OnceLock<Option<WpcapApi>> = OnceLock::new();
        *CACHE.get_or_init(Self::load_once)
    }

    fn load_once() -> Option<Self> {
        unsafe {
            let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            let full_path = format!(r"{sys_root}\System32\Npcap\wpcap.dll");
            let full_w: Vec<u16> = full_path.encode_utf16().chain(std::iter::once(0)).collect();
            let mut h = wpcap_ffi::LoadLibraryExW(
                full_w.as_ptr(),
                std::ptr::null_mut(),
                wpcap_ffi::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
                    | wpcap_ffi::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            );
            if h.is_null() {
                let fallback: Vec<u16> = "wpcap.dll\0".encode_utf16().collect();
                h = wpcap_ffi::LoadLibraryW(fallback.as_ptr());
            }
            if h.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = wpcap_ffi::GetProcAddress(
                        h,
                        concat!($name, "\0").as_ptr() as *const c_char,
                    );
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            Some(Self {
                find_all_devs: sym!("pcap_findalldevs", wpcap_ffi::FnFindAllDevs),
                free_all_devs: sym!("pcap_freealldevs", wpcap_ffi::FnFreeAllDevs),
                open_live: sym!("pcap_open_live", wpcap_ffi::FnOpenLive),
                close: sym!("pcap_close", wpcap_ffi::FnClose),
                next_ex: sym!("pcap_next_ex", wpcap_ffi::FnNextEx),
                datalink: sym!("pcap_datalink", wpcap_ffi::FnDataLink),
                compile: sym!("pcap_compile", wpcap_ffi::FnCompile),
                setfilter: sym!("pcap_setfilter", wpcap_ffi::FnSetFilter),
                freecode: sym!("pcap_freecode", wpcap_ffi::FnFreeCode),
            })
        }
    }
}

/// 流量归属角色：游戏进程直连 / 加速器隧道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowRole {
    Game,
    Relay,
}

/// 流表主键：(远端 IP, 远端端口, 本地端口)，避免同 IP 不同端口混算。
type FlowKey = (Ipv4Addr, u16, u16);

struct FlowEntry {
    role: FlowRole,
    up_pkts: u64,
    down_pkts: u64,
    up_bytes: u64,
    down_bytes: u64,
    prev_up_pkts: u64,
    prev_down_pkts: u64,
    prev_up_bytes: u64,
    prev_down_bytes: u64,
    up_pps: u32,
    down_pps: u32,
    up_kbps: u32,
    down_kbps: u32,
    last_up: Option<Instant>,
    last_down: Option<Instant>,
    /// 最近 16 次对端回包到达间隔（ms），用于计算不依赖 ICMP 的真实网络抖动。
    gaps: VecDeque<i32>,
}

impl FlowEntry {
    fn new(role: FlowRole) -> Self {
        Self {
            role,
            up_pkts: 0,
            down_pkts: 0,
            up_bytes: 0,
            down_bytes: 0,
            prev_up_pkts: 0,
            prev_down_pkts: 0,
            prev_up_bytes: 0,
            prev_down_bytes: 0,
            up_pps: 0,
            down_pps: 0,
            up_kbps: 0,
            down_kbps: 0,
            last_up: None,
            last_down: None,
            gaps: VecDeque::with_capacity(18),
        }
    }

    fn last_activity(&self) -> Option<Instant> {
        match (self.last_up, self.last_down) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn packet_jitter_ms(&self) -> Option<i32> {
        if self.gaps.len() < 4 {
            return None;
        }
        let mut diff_sum: i64 = 0;
        let mut count: i64 = 0;
        let mut prev: Option<i32> = None;
        for &g in &self.gaps {
            if let Some(p) = prev {
                diff_sum += (g - p).abs() as i64;
                count += 1;
            }
            prev = Some(g);
        }
        if count == 0 {
            None
        } else {
            Some((diff_sum / count) as i32)
        }
    }
}

#[derive(Default)]
struct PortFilter {
    local_ips: HashSet<Ipv4Addr>,
    game_ports: HashSet<u16>,
    relay_ports: HashSet<u16>,
    game_running: bool,
    relay_names: Vec<String>,
    last_refresh: Option<Instant>,
}

#[derive(Default)]
struct StunTracker {
    pending: HashMap<(Ipv4Addr, [u8; 12]), Instant>,
    /// 按远端 IP 隔离保存最近 8 次 STUN RTT 与最近更新时间，避免多对端互相污染。
    per_peer: HashMap<Ipv4Addr, (VecDeque<i32>, Instant)>,
}

impl StunTracker {
    fn clear_peer(&mut self, ip: Ipv4Addr) {
        self.pending.retain(|(p, _), _| *p != ip);
        self.per_peer.remove(&ip);
    }

    fn median_rtt_for(&self, ip: Ipv4Addr) -> Option<i32> {
        let (rtts, at) = self.per_peer.get(&ip)?;
        if at.elapsed() > Duration::from_secs(12) || rtts.is_empty() {
            return None;
        }
        let mut arr: Vec<i32> = rtts.iter().copied().collect();
        arr.sort_unstable();
        Some(arr[arr.len() / 2])
    }
}

struct CaptureState {
    seen_udp: AtomicU64,
    seen_game_udp: AtomicU64,
    ports: RwLock<PortFilter>,
    flows: Mutex<HashMap<FlowKey, FlowEntry>>,
    stun: Mutex<StunTracker>,
}

impl CaptureState {
    fn new(local_ips: HashSet<Ipv4Addr>) -> Self {
        let mut pf = PortFilter::default();
        pf.local_ips = local_ips;
        Self {
            seen_udp: AtomicU64::new(0),
            seen_game_udp: AtomicU64::new(0),
            ports: RwLock::new(pf),
            flows: Mutex::new(HashMap::new()),
            stun: Mutex::new(StunTracker::default()),
        }
    }

    fn refresh_ports(&self, force: bool) {
        let should = {
            let Ok(g) = self.ports.read() else { return };
            match g.last_refresh {
                None => true,
                Some(t) => {
                    if force {
                        t.elapsed() >= Duration::from_millis(300)
                    } else {
                        t.elapsed() >= Duration::from_secs(2)
                    }
                }
            }
        };
        if !should {
            return;
        }
        let (game_pids, game_ports) = netroute::game_udp_ports();
        let (relay_names, relay_ports) = netroute::accelerator_udp_ports();
        if let Ok(mut g) = self.ports.write() {
            g.game_running = !game_pids.is_empty();
            g.game_ports = game_ports;
            g.relay_ports = relay_ports;
            g.relay_names = relay_names;
            g.last_refresh = Some(Instant::now());
        }
    }
}

/// 获取走默认路由的本机出口 IPv4（避免多网卡/Radmin/VMware 干扰）。
fn primary_local_ip() -> Option<Ipv4Addr> {
    for target in ["8.8.8.8:65530", "223.5.5.5:65530", "114.114.114.114:65530"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(v4)) = sock.local_addr() {
                    let ip = *v4.ip();
                    if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

fn is_ignored_remote(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_link_local()
}

fn is_noise_udp_port(port: u16) -> bool {
    matches!(port, 53 | 123 | 137 | 138 | 1900 | 3702 | 5353)
}

/// 根据 DLT 与报文头部特征计算 IPv4 起始偏移。
fn ipv4_offset(dlt: i32, data: &[u8]) -> Option<usize> {
    match dlt {
        // DLT_EN10MB
        1 => {
            if data.len() < 14 {
                return None;
            }
            let et = u16::from_be_bytes([data[12], data[13]]);
            if et == 0x0800 {
                return Some(14);
            }
            if et == 0x8100
                && data.len() >= 18
                && u16::from_be_bytes([data[16], data[17]]) == 0x0800
            {
                return Some(18);
            }
            None
        }
        // DLT_NULL / DLT_LOOP
        0 | 108 => (data.len() >= 4).then_some(4),
        // DLT_RAW
        12 | 101 => Some(0),
        // DLT_LINUX_SLL
        113 => {
            if data.len() >= 16 && u16::from_be_bytes([data[14], data[15]]) == 0x0800 {
                Some(16)
            } else {
                None
            }
        }
        // 兜底特征探测（兼容部分虚拟/TUN 驱动返回非标准 DLT）
        _ => {
            if data.len() >= 18
                && u16::from_be_bytes([data[12], data[13]]) == 0x8100
                && u16::from_be_bytes([data[16], data[17]]) == 0x0800
            {
                Some(18)
            } else if data.len() >= 14 && u16::from_be_bytes([data[12], data[13]]) == 0x0800 {
                Some(14)
            } else if data.len() >= 24 && data[0] == 2 && (data[4] >> 4) == 4 {
                Some(4)
            } else if data.len() >= 20 && (data[0] >> 4) == 4 {
                Some(0)
            } else {
                None
            }
        }
    }
}

/// 解析一帧 IPv4 UDP 报文并按进程 UDP 端口白名单写入 `CaptureState`。
fn feed_packet(dlt: i32, data: &[u8], wire_len: u64, state: &CaptureState) {
    let Some(ip_off) = ipv4_offset(dlt, data) else {
        return;
    };
    if data.len() < ip_off + 28 {
        return;
    }
    let ip = &data[ip_off..];
    if (ip[0] >> 4) != 4 {
        return;
    }
    let ihl = ((ip[0] & 0x0f) as usize) * 4;
    if ihl < 20 || ip.len() < ihl + 8 {
        return;
    }
    // 仅处理 UDP (protocol = 17)
    if ip[9] != 17 {
        return;
    }
    let src = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
    let dst = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
    let udp = &ip[ihl..];
    let src_port = u16::from_be_bytes([udp[0], udp[1]]);
    let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
    let payload = &udp[8..];

    if is_noise_udp_port(src_port) || is_noise_udp_port(dst_port) {
        return;
    }

    state.seen_udp.fetch_add(1, Ordering::Relaxed);

    // 判定方向与进程归属
    let classify = |pf: &PortFilter| -> Option<(bool, Ipv4Addr, u16, u16, FlowRole)> {
        let src_local = pf.local_ips.contains(&src);
        let dst_local = pf.local_ips.contains(&dst);
        let (is_up, remote_ip, remote_port, local_port) = if src_local && !dst_local {
            (true, dst, dst_port, src_port)
        } else if dst_local && !src_local {
            (false, src, src_port, dst_port)
        } else if pf.game_ports.contains(&src_port) {
            (true, dst, dst_port, src_port)
        } else if pf.game_ports.contains(&dst_port) {
            (false, src, src_port, dst_port)
        } else if pf.relay_ports.contains(&src_port) {
            (true, dst, dst_port, src_port)
        } else if pf.relay_ports.contains(&dst_port) {
            (false, src, src_port, dst_port)
        } else {
            return None;
        };

        if is_ignored_remote(remote_ip) || remote_port == 0 || local_port == 0 {
            return None;
        }

        let role = if pf.game_ports.contains(&local_port) {
            FlowRole::Game
        } else if pf.relay_ports.contains(&local_port) {
            FlowRole::Relay
        } else {
            return None;
        };
        Some((is_up, remote_ip, remote_port, local_port, role))
    };

    let matched = {
        let Ok(pf) = state.ports.read() else { return };
        classify(&pf)
    };

    let (is_up, remote_ip, remote_port, local_port, role) = match matched {
        Some(m) => m,
        None => {
            // 新开局的动态端口可能还没进表：限频 300ms 补刷一次再查
            state.refresh_ports(true);
            let Ok(pf) = state.ports.read() else { return };
            match classify(&pf) {
                Some(m) => m,
                None => return,
            }
        }
    };

    state.seen_game_udp.fetch_add(1, Ordering::Relaxed);

    let now = Instant::now();
    let pkt_bytes = if wire_len > 0 {
        wire_len
    } else {
        data.len() as u64
    };

    if let Ok(mut flows) = state.flows.lock() {
        let key: FlowKey = (remote_ip, remote_port, local_port);
        let entry = flows.entry(key).or_insert_with(|| FlowEntry::new(role));
        entry.role = role;
        if is_up {
            entry.up_pkts = entry.up_pkts.saturating_add(1);
            entry.up_bytes = entry.up_bytes.saturating_add(pkt_bytes);
            entry.last_up = Some(now);
        } else {
            entry.down_pkts = entry.down_pkts.saturating_add(1);
            entry.down_bytes = entry.down_bytes.saturating_add(pkt_bytes);
            if let Some(prev) = entry.last_down {
                let gap = now.duration_since(prev).as_millis() as i32;
                if (1..500).contains(&gap) {
                    entry.gaps.push_back(gap);
                    while entry.gaps.len() > 16 {
                        entry.gaps.pop_front();
                    }
                }
            }
            entry.last_down = Some(now);
        }
    }

    // STUN 事务匹配（仅处理通过进程归属校验的流量，防止浏览器 WebRTC 污染）
    if payload.len() >= 20 && payload[4..8] == [0x21, 0x12, 0xA4, 0x42] {
        let msg_type = u16::from_be_bytes([payload[0], payload[1]]);
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&payload[8..20]);
        if let Ok(mut st) = state.stun.lock() {
            if (msg_type == 0x0001 || msg_type == 0x0003) && is_up {
                st.pending.insert((remote_ip, txid), now);
                if st.pending.len() > 64 {
                    st.pending
                        .retain(|_, t| now.duration_since(*t) < Duration::from_secs(5));
                }
            } else if msg_type == 0x0101 && !is_up {
                if let Some(t0) = st.pending.remove(&(remote_ip, txid)) {
                    let rtt = now.duration_since(t0).as_millis() as i32;
                    if (0..=2000).contains(&rtt) {
                        let entry = st
                            .per_peer
                            .entry(remote_ip)
                            .or_insert_with(|| (VecDeque::with_capacity(10), now));
                        entry.0.push_back(rtt);
                        while entry.0.len() > 8 {
                            entry.0.pop_front();
                        }
                        entry.1 = now;
                        if st.per_peer.len() > 32 {
                            st.per_peer
                                .retain(|_, (_, at)| now.duration_since(*at) < Duration::from_secs(60));
                        }
                    }
                }
            }
        }
    }
}

fn estimate_bars(ms: i32, loss: f32) -> f32 {
    if ms < 0 {
        return -1.0;
    }
    let mut b: f32 = if ms <= 30 {
        5.0
    } else if ms <= 55 {
        4.5
    } else if ms <= 80 {
        4.0
    } else if ms <= 115 {
        3.0
    } else if ms <= 160 {
        2.0
    } else {
        1.0
    };
    if loss >= 5.0 {
        b = (b - 1.5).max(1.0);
    } else if loss >= 1.5 {
        b = (b - 0.5).max(1.0);
    }
    b
}

fn grade_match(avg_ms: i32, jitter_ms: i32, loss_pct: f32) -> &'static str {
    if avg_ms < 0 {
        return "无延迟数据";
    }
    if loss_pct >= 10.0 {
        return "很差（严重丢包）";
    }
    if loss_pct >= 3.0 {
        return "较差（有丢包）";
    }
    if jitter_ms >= 40 {
        return "抖动大";
    }
    if avg_ms <= 55 && (jitter_ms < 0 || jitter_ms <= 12) {
        "优秀"
    } else if avg_ms <= 90 && (jitter_ms < 0 || jitter_ms <= 22) {
        "良好"
    } else if avg_ms <= 135 {
        "一般"
    } else {
        "较差"
    }
}

/// 独立整场统计器（不受 40 秒展示曲线截断影响；延迟采样与探测丢包分开统计）。
struct MatchAccumulator {
    started_at: Instant,
    remote_ip: String,
    remote_port: u16,
    role: FlowRole,
    delay_samples: u32,
    latency_sum: i64,
    min_ms: i32,
    max_ms: i32,
    jitter_sum: i64,
    jitter_cnt: u32,
    probe_ok: u32,
    probe_fail: u32,
    total_ticks: u32,
}

impl MatchAccumulator {
    fn new(ip: String, port: u16, role: FlowRole) -> Self {
        Self {
            started_at: Instant::now(),
            remote_ip: ip,
            remote_port: port,
            role,
            delay_samples: 0,
            latency_sum: 0,
            min_ms: -1,
            max_ms: -1,
            jitter_sum: 0,
            jitter_cnt: 0,
            probe_ok: 0,
            probe_fail: 0,
            total_ticks: 0,
        }
    }

    fn record_tick(&mut self, delay_ms: i32, jitter_ms: i32) {
        self.total_ticks = self.total_ticks.saturating_add(1);
        if delay_ms >= 0 {
            self.delay_samples = self.delay_samples.saturating_add(1);
            self.latency_sum += delay_ms as i64;
            self.min_ms = if self.min_ms < 0 {
                delay_ms
            } else {
                self.min_ms.min(delay_ms)
            };
            self.max_ms = self.max_ms.max(delay_ms);
        }
        if jitter_ms >= 0 {
            self.jitter_sum += jitter_ms as i64;
            self.jitter_cnt = self.jitter_cnt.saturating_add(1);
        }
    }

    fn record_probe(&mut self, ok: bool) {
        if ok {
            self.probe_ok = self.probe_ok.saturating_add(1);
        } else {
            self.probe_fail = self.probe_fail.saturating_add(1);
        }
    }

    fn finalize(self) -> Option<MatchSummary> {
        let dur = self.started_at.elapsed().as_secs();
        if dur < 10 || self.total_ticks < 5 {
            return None;
        }
        let avg = if self.delay_samples > 0 {
            (self.latency_sum / self.delay_samples as i64) as i32
        } else {
            -1
        };
        let jitter = if self.jitter_cnt > 0 {
            (self.jitter_sum / self.jitter_cnt as i64) as i32
        } else {
            -1
        };
        let probe_total = self.probe_ok + self.probe_fail;
        let loss = if self.probe_ok > 0 && probe_total > 0 {
            (self.probe_fail as f32) * 100.0 / (probe_total as f32)
        } else {
            -1.0
        };
        let region = if self.role == FlowRole::Relay {
            "加速隧道节点".to_string()
        } else {
            servers::region_for_ip(&self.remote_ip).unwrap_or_else(|| "未知地域".into())
        };
        let grade = grade_match(avg, jitter, loss.max(0.0)).to_string();
        let avg_str = if avg >= 0 {
            format!("{avg}ms")
        } else {
            "—".into()
        };
        let jitter_str = if jitter >= 0 {
            format!("{jitter}ms")
        } else {
            "—".into()
        };
        let loss_str = if loss >= 0.0 {
            format!("{loss:.1}%")
        } else {
            "—".into()
        };
        let line = format!(
            "[{grade}] {region} ({}:{}) · 均值 {avg_str} · 抖动 {jitter_str} · 丢包 {loss_str} · 时长 {}分{}秒",
            self.remote_ip,
            self.remote_port,
            dur / 60,
            dur % 60
        );
        Some(MatchSummary { grade, line })
    }
}

/// 异步探测线程的共享槽（避免任何主动 ICMP/TCP 探测阻塞 1Hz 主循环）。
#[derive(Default)]
struct ProbeShared {
    target: Option<(String, u16, FlowRole)>,
    last_ip: String,
    last_ms: Option<i32>,
    last_source: &'static str,
    seq: u64,
}

#[cfg(target_os = "windows")]
struct NpcapDevice {
    name: String,
    desc: String,
    ipv4s: Vec<Ipv4Addr>,
}

#[cfg(target_os = "windows")]
fn is_useless_device(name: &str, desc: &str) -> bool {
    let low = format!("{name} {desc}").to_ascii_lowercase();
    low.contains("wan miniport")
        || low.contains("bluetooth")
        || low.contains("kernel debug")
        || low.contains("npcap loopback")
        || low.contains("teredo")
        || low.contains("isatap")
}

#[cfg(target_os = "windows")]
fn is_tunnel_device(name: &str, desc: &str) -> bool {
    let low = format!("{name} {desc}").to_ascii_lowercase();
    low.contains("tap")
        || low.contains("tun")
        || low.contains("wintun")
        || low.contains("wireguard")
        || low.contains("vpn")
        || low.contains("uu ")
        || low.contains("uu_")
        || low.contains("accel")
        || low.contains("clash")
        || low.contains("sing")
}

#[cfg(target_os = "windows")]
fn select_npcap_devices(
    devs: &[NpcapDevice],
    primary_ip: Option<Ipv4Addr>,
) -> Vec<&NpcapDevice> {
    let mut picked: Vec<&NpcapDevice> = Vec::new();
    let mut push_unique = |d: &'static str, _: ()| {
        let _ = d;
    };
    let _ = &mut push_unique;

    let contains = |list: &[&NpcapDevice], name: &str| list.iter().any(|x| x.name == name);

    // 1. 绑定默认路由出口 IPv4 的主物理网卡
    if let Some(pip) = primary_ip {
        if let Some(d) = devs.iter().find(|d| d.ipv4s.contains(&pip)) {
            picked.push(d);
        }
    }

    // 2. 所有加速器 / 虚拟隧道网卡（TAP / TUN / Wintun / WireGuard / VPN / UU）
    for d in devs {
        if picked.len() >= 5 {
            break;
        }
        if !contains(&picked, &d.name)
            && !is_useless_device(&d.name, &d.desc)
            && is_tunnel_device(&d.name, &d.desc)
        {
            picked.push(d);
        }
    }

    // 3. 其余拥有有效 IPv4（非 169.254/127/0）的活跃网卡
    for d in devs {
        if picked.len() >= 6 {
            break;
        }
        let has_valid_v4 = d
            .ipv4s
            .iter()
            .any(|ip| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified());
        if !contains(&picked, &d.name) && !is_useless_device(&d.name, &d.desc) && has_valid_v4 {
            picked.push(d);
        }
    }

    // 4. 兜底：若仍为空，取前 2 张非 Miniport 设备
    if picked.is_empty() {
        for d in devs {
            if picked.len() >= 2 {
                break;
            }
            if !is_useless_device(&d.name, &d.desc) {
                picked.push(d);
            }
        }
    }

    picked
}

/// 启动游戏内网络质量监控循环（阻塞当前后台线程直到 `stop` 置 true）。
pub fn run_monitor_loop(stop: Arc<AtomicBool>, mut on_update: impl FnMut(RichInGameUpdate)) {
    let mut local_ips: HashSet<Ipv4Addr> = HashSet::new();
    let primary_ip = primary_local_ip();
    if let Some(ip) = primary_ip {
        local_ips.insert(ip);
    }

    let mut capture_handles = Vec::new();
    let mut using_npcap = false;
    let mut opened_nics: usize = 0;
    let mut npcap_init_note = String::new();

    #[cfg(target_os = "windows")]
    let mut enumerated_devs: Vec<NpcapDevice> = Vec::new();

    #[cfg(target_os = "windows")]
    let api_opt = WpcapApi::cached();

    #[cfg(target_os = "windows")]
    if let Some(api) = api_opt {
        unsafe {
            let mut alldevs: *mut wpcap_ffi::PcapIf = std::ptr::null_mut();
            let mut errbuf = [0 as c_char; 256];
            if (api.find_all_devs)(&mut alldevs, errbuf.as_mut_ptr()) == 0 && !alldevs.is_null() {
                let mut cur = alldevs;
                while !cur.is_null() {
                    let d = &*cur;
                    if (d.flags & wpcap_ffi::PCAP_IF_LOOPBACK) == 0 && !d.name.is_null() {
                        if let Ok(name) = CStr::from_ptr(d.name).to_str() {
                            let desc = if !d.description.is_null() {
                                CStr::from_ptr(d.description)
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                String::new()
                            };
                            let mut ipv4s = Vec::new();
                            let mut a_ptr = d.addresses;
                            while !a_ptr.is_null() {
                                let pa = &*a_ptr;
                                if !pa.addr.is_null() {
                                    let sa = &*pa.addr;
                                    if sa.sa_family == wpcap_ffi::AF_INET {
                                        let ip = Ipv4Addr::new(
                                            sa.sa_data[2],
                                            sa.sa_data[3],
                                            sa.sa_data[4],
                                            sa.sa_data[5],
                                        );
                                        ipv4s.push(ip);
                                        if !ip.is_loopback()
                                            && !ip.is_unspecified()
                                            && !ip.is_link_local()
                                        {
                                            local_ips.insert(ip);
                                        }
                                    }
                                }
                                a_ptr = pa.next;
                            }
                            enumerated_devs.push(NpcapDevice {
                                name: name.to_string(),
                                desc,
                                ipv4s,
                            });
                        }
                    }
                    cur = d.next;
                }
                (api.free_all_devs)(alldevs);
            } else {
                let err_msg = CStr::from_ptr(errbuf.as_ptr()).to_string_lossy().to_string();
                npcap_init_note = format!(
                    "Npcap 枚举网卡失败（请确认 Npcap 服务已启动且以管理员运行）：{err_msg}"
                );
            }
        }
    } else {
        npcap_init_note =
            "未检测到 Npcap：已自动回落到系统连接表模式（仅可见大厅 TCP 连接，安装 Npcap 后可抓包测对局 UDP / STUN RTT / 包率）。".to_string();
    }

    let state = Arc::new(CaptureState::new(local_ips));
    state.refresh_ports(true);

    #[cfg(target_os = "windows")]
    if let Some(api) = api_opt {
        let picked = select_npcap_devices(&enumerated_devs, primary_ip);
        let mut last_open_err = String::new();
        for dev in picked {
            let Ok(c_name) = CString::new(dev.name.as_str()) else {
                continue;
            };
            unsafe {
                let mut ebuf = [0 as c_char; 256];
                // promisc=1, snaplen=65535, read_timeout=200ms
                let handle = (api.open_live)(c_name.as_ptr(), 65535, 1, 200, ebuf.as_mut_ptr());
                if handle.is_null() {
                    last_open_err = CStr::from_ptr(ebuf.as_ptr()).to_string_lossy().to_string();
                    continue;
                }
                let dlt = (api.datalink)(handle);
                if let Ok(bpf_str) = CString::new(
                    "udp and not port 53 and not port 123 and not port 5353 and not port 1900 and not port 3702",
                ) {
                    let mut prog = wpcap_ffi::BpfProgram {
                        bf_len: 0,
                        bf_insns: std::ptr::null_mut(),
                    };
                    if (api.compile)(handle, &mut prog, bpf_str.as_ptr(), 1, 0xFFFF_FFFF) == 0 {
                        let _ = (api.setfilter)(handle, &mut prog);
                        (api.freecode)(&mut prog);
                    }
                }
                using_npcap = true;
                opened_nics += 1;
                let stop_c = stop.clone();
                let state_c = state.clone();
                let raw_ptr = handle as usize;
                capture_handles.push(std::thread::spawn(move || {
                    let h = raw_ptr as *mut c_void;
                    while !stop_c.load(Ordering::Relaxed) {
                        let mut hdr: *const wpcap_ffi::PcapPkthdr = std::ptr::null();
                        let mut pkt: *const c_uchar = std::ptr::null();
                        let rc = (api.next_ex)(h, &mut hdr, &mut pkt);
                        if rc == 1 && !hdr.is_null() && !pkt.is_null() {
                            let caplen = (*hdr).caplen as usize;
                            let wire_len = (*hdr).len as u64;
                            if caplen > 0 && caplen <= 65535 {
                                let slice = std::slice::from_raw_parts(pkt, caplen);
                                feed_packet(dlt, slice, wire_len, &state_c);
                            }
                        } else if rc < 0 {
                            break;
                        }
                    }
                    (api.close)(h);
                }));
            }
        }
        if !using_npcap && npcap_init_note.is_empty() {
            npcap_init_note = if last_open_err.is_empty() {
                "Npcap 未能打开任何有效网卡（请以管理员身份运行本程序）".to_string()
            } else {
                format!("Npcap 打开网卡失败（请以管理员身份运行）：{last_open_err}")
            };
        }
    }

    // 启动独立异步探测线程（永不阻塞 1Hz 主采样循环）
    let probe_shared = Arc::new(Mutex::new(ProbeShared::default()));
    let probe_stop = stop.clone();
    let probe_slot = probe_shared.clone();
    let probe_handle = std::thread::spawn(move || {
        while !probe_stop.load(Ordering::Relaxed) {
            let target = probe_slot.lock().ok().and_then(|g| g.target.clone());
            if let Some((ip, port, role)) = target {
                let mut res_ms: Option<i32> = None;
                let mut src_label: &'static str = "";
                // 单次 ICMP（600ms，不重试）
                if let Some(ms) = netprobe::icmp_ping_once(&ip, 600).ms() {
                    res_ms = Some(ms as i32);
                    src_label = if role == FlowRole::Relay {
                        "链路(节点)"
                    } else {
                        "链路ICMP"
                    };
                } else if role == FlowRole::Game && (port == 5735 || port == 5736) {
                    // 服务器局对端禁 Ping 时尝试 TCP 5736 / 443
                    if let Some(ms) = netprobe::tcp_latency(&ip, 5736, 500)
                        .ms()
                        .or_else(|| netprobe::tcp_latency(&ip, 443, 500).ms())
                    {
                        res_ms = Some(ms as i32);
                        src_label = "tcping";
                    }
                }
                if !probe_stop.load(Ordering::Relaxed) {
                    if let Ok(mut g) = probe_slot.lock() {
                        if g.target.as_ref().map(|(t, _, _)| t.as_str()) == Some(ip.as_str()) {
                            g.last_ip = ip;
                            g.last_ms = res_ms;
                            g.last_source = src_label;
                            g.seq = g.seq.wrapping_add(1);
                        }
                    }
                }
            }
            // 按 200ms 切片睡眠约 1s，确保停止时快速退出
            for _ in 0..5 {
                if probe_stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    });

    // 对局状态机与滑动窗口
    let mut active_ip: Option<String> = None;
    let mut active_port: u16 = 0;
    let mut active_role = FlowRole::Game;
    let mut active_key: Option<FlowKey> = None;
    let mut last_traffic = Instant::now();
    let mut warm_secs: u32 = 0;
    let mut match_acc: Option<MatchAccumulator> = None;

    let mut curve: VecDeque<i32> = VecDeque::with_capacity(44);
    let mut dir_trail: VecDeque<char> = VecDeque::with_capacity(32);
    let mut probe_window: VecDeque<bool> = VecDeque::with_capacity(32);
    let mut peer_replied = false;
    let mut last_probe_seq: u64 = 0;

    let mut prev_tick = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        // 严格 1Hz 节拍，分片睡眠以便及时响应 stop
        let target_wake = prev_tick + Duration::from_secs(1);
        while Instant::now() < target_wake {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let rem = target_wake.saturating_duration_since(Instant::now());
            std::thread::sleep(rem.min(Duration::from_millis(150)));
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let now = Instant::now();
        let elapsed_sec = now.duration_since(prev_tick).as_secs_f64().max(0.2);
        prev_tick = now;

        state.refresh_ports(false);

        let mut summary_out: Option<MatchSummary> = None;
        let mut up_pps = 0u32;
        let mut down_pps = 0u32;
        let mut up_kbps = 0u32;
        let mut down_kbps = 0u32;
        let mut pkt_jitter_ms: i32 = -1;
        let mut peers = 0u32;
        let mut stun_rtt_ms = -1i32;
        let mut candidate: Option<(String, u16, FlowRole, Option<FlowKey>)> = None;
        let mut fallback_game_running = false;
        let mut fallback_udp_cnt = 0usize;

        if using_npcap {
            if let Ok(mut flows) = state.flows.lock() {
                let mut best_game: Option<(FlowKey, u32, u32, u32, u32, i32)> = None;
                let mut best_game_score: u64 = 0;
                let mut best_relay: Option<(FlowKey, u32, u32, u32, u32, i32)> = None;
                let mut best_relay_score: u64 = 0;

                for (&key, f) in flows.iter_mut() {
                    let du = f.up_pkts.saturating_sub(f.prev_up_pkts);
                    let dd = f.down_pkts.saturating_sub(f.prev_down_pkts);
                    let dub = f.up_bytes.saturating_sub(f.prev_up_bytes);
                    let ddb = f.down_bytes.saturating_sub(f.prev_down_bytes);
                    f.prev_up_pkts = f.up_pkts;
                    f.prev_down_pkts = f.down_pkts;
                    f.prev_up_bytes = f.up_bytes;
                    f.prev_down_bytes = f.down_bytes;

                    f.up_pps = (du as f64 / elapsed_sec).round() as u32;
                    f.down_pps = (dd as f64 / elapsed_sec).round() as u32;
                    f.up_kbps = ((dub as f64 * 8.0) / 1000.0 / elapsed_sec).round() as u32;
                    f.down_kbps = ((ddb as f64 * 8.0) / 1000.0 / elapsed_sec).round() as u32;

                    let active = f
                        .last_activity()
                        .map(|t| now.duration_since(t) < Duration::from_millis(2500))
                        .unwrap_or(false);
                    if !active || f.up_pkts == 0 {
                        continue;
                    }

                    let pps = (f.up_pps + f.down_pps) as u64;
                    let jitter = f.packet_jitter_ms().unwrap_or(-1);
                    match f.role {
                        FlowRole::Game => {
                            peers += 1;
                            let bonus = if key.1 == 5735 { 500 } else { 0 };
                            let score = bonus + pps;
                            if score > best_game_score || best_game.is_none() {
                                best_game_score = score;
                                best_game =
                                    Some((key, f.up_pps, f.down_pps, f.up_kbps, f.down_kbps, jitter));
                            }
                        }
                        FlowRole::Relay => {
                            // 加速隧道心跳通常只有几 pps，要求 >= 30 pps 才认定为对局流
                            if pps < 30 {
                                continue;
                            }
                            peers += 1;
                            if pps > best_relay_score || best_relay.is_none() {
                                best_relay_score = pps;
                                best_relay =
                                    Some((key, f.up_pps, f.down_pps, f.up_kbps, f.down_kbps, jitter));
                            }
                        }
                    }
                }

                // 清理超过 60 秒无活动的旧流
                flows.retain(|_, f| {
                    f.last_activity()
                        .map(|t| now.duration_since(t) < Duration::from_secs(60))
                        .unwrap_or(false)
                });

                let chosen = best_game.map(|v| (v, FlowRole::Game)).or_else(|| {
                    best_relay.map(|v| (v, FlowRole::Relay))
                });
                if let Some(((key, up, down, uk, dk, jit), role)) = chosen {
                    up_pps = up;
                    down_pps = down;
                    up_kbps = uk;
                    down_kbps = dk;
                    pkt_jitter_ms = jit;
                    candidate = Some((key.0.to_string(), key.1, role, Some(key)));
                    last_traffic = now;
                }
            }
        } else {
            let (running, _label, remotes, udp_ports) = netroute::query_game_tcp_endpoints();
            fallback_game_running = running;
            fallback_udp_cnt = udp_ports.len();
            if running {
                let chosen = remotes
                    .iter()
                    .find(|(_, p)| *p == 5736 || *p == 5735 || (30000..=35000).contains(p))
                    .or_else(|| remotes.first())
                    .copied();
                if let Some((ip, port)) = chosen {
                    peers = 1;
                    candidate = Some((ip.to_string(), port, FlowRole::Game, None));
                    last_traffic = now;
                }
            }
        }

        // 检测对端切换或空闲超时（5s 无流量重置远端，8s 收尾对局）
        if let Some((ref ip, port, role, key_opt)) = candidate {
            let switched = active_ip.as_deref() != Some(ip.as_str())
                || (key_opt.is_some() && active_key.is_some() && active_key != key_opt && active_port != port);
            if switched {
                if let Some(acc) = match_acc.take() {
                    summary_out = acc.finalize();
                }
                if let Some(old_ip) = active_ip.as_deref().and_then(|s| s.parse::<Ipv4Addr>().ok()) {
                    if let Ok(mut st) = state.stun.lock() {
                        st.clear_peer(old_ip);
                    }
                }
                active_ip = Some(ip.clone());
                active_port = port;
                active_role = role;
                active_key = key_opt;
                warm_secs = 0;
                curve.clear();
                dir_trail.clear();
                probe_window.clear();
                peer_replied = false;
            } else {
                active_port = port;
                active_role = role;
                active_key = key_opt;
            }
        } else if active_ip.is_some() && last_traffic.elapsed() >= Duration::from_secs(5) {
            if let Some(acc) = match_acc.take() {
                summary_out = acc.finalize();
            }
            active_ip = None;
            active_port = 0;
            active_key = None;
            warm_secs = 0;
            curve.clear();
            dir_trail.clear();
            probe_window.clear();
            peer_replied = false;
        }

        // 更新异步探测目标并读取最新探测结果
        if let Ok(mut g) = probe_shared.lock() {
            g.target = active_ip
                .as_ref()
                .map(|ip| (ip.clone(), active_port, active_role));
        }

        let mut tcping_ms = -1i32;
        let mut probe_src = "";
        let mut got_new_probe = false;
        if let Some(ref ip) = active_ip {
            if let Ok(g) = probe_shared.lock() {
                if g.last_ip == *ip {
                    if let Some(ms) = g.last_ms {
                        tcping_ms = ms;
                        probe_src = g.last_source;
                    }
                    if g.seq != last_probe_seq {
                        last_probe_seq = g.seq;
                        got_new_probe = true;
                    }
                }
            }
        }

        let mut delay_ms = -1i32;
        let mut delay_source = String::new();
        let mut remote = "—".to_string();
        let mut region = "等待进比赛…".to_string();

        if let Some(ref ip) = active_ip {
            if using_npcap {
                if let Ok(peer_v4) = ip.parse::<Ipv4Addr>() {
                    if let Ok(st) = state.stun.lock() {
                        if let Some(rtt) = st.median_rtt_for(peer_v4) {
                            stun_rtt_ms = rtt;
                        }
                    }
                }
            }
            remote = if active_port > 0 {
                format!("{ip}:{active_port}")
            } else {
                ip.clone()
            };
            region = if active_role == FlowRole::Relay {
                "加速隧道节点".to_string()
            } else {
                servers::region_for_ip(ip).unwrap_or_else(|| "未知地域 / P2P".into())
            };

            if stun_rtt_ms >= 0 {
                delay_ms = stun_rtt_ms;
                delay_source = "STUN".to_string();
            } else if tcping_ms >= 0 {
                delay_ms = tcping_ms;
                delay_source = if probe_src.is_empty() {
                    if using_npcap {
                        "链路ICMP".into()
                    } else {
                        "连接表探测".into()
                    }
                } else {
                    probe_src.to_string()
                };
            }

            if got_new_probe {
                if tcping_ms >= 0 {
                    peer_replied = true;
                }
                probe_window.push_back(tcping_ms >= 0);
                while probe_window.len() > 30 {
                    probe_window.pop_front();
                }
            }

            curve.push_back(delay_ms);
            while curve.len() > 40 {
                curve.pop_front();
            }

            if using_npcap {
                let ch = if up_pps > 0 && down_pps > 0 {
                    '.'
                } else if down_pps > 0 {
                    '_'
                } else if up_pps > 0 {
                    'X'
                } else {
                    ' '
                };
                if ch != ' ' {
                    dir_trail.push_back(ch);
                    while dir_trail.len() > 24 {
                        dir_trail.pop_front();
                    }
                }
            }

            // 连续 >=3 秒且包率达到对局量级（Npcap >=8 pps，回落模式持续存在）才正式计入整场统计
            let total_pps = up_pps + down_pps;
            if using_npcap {
                warm_secs = if total_pps >= 8 { warm_secs + 1 } else { 0 };
            } else {
                warm_secs += 1;
            }
            if match_acc.is_none() && warm_secs >= 3 && using_npcap {
                match_acc = Some(MatchAccumulator::new(ip.clone(), active_port, active_role));
            }
            if let Some(ref mut acc) = match_acc {
                acc.record_tick(delay_ms, pkt_jitter_ms);
                if got_new_probe {
                    acc.record_probe(tcping_ms >= 0);
                }
            }
        }

        // 计算展示指标（0ms 视为有效，-1 为无数据）
        let vals: Vec<i32> = curve.iter().copied().filter(|&v| v >= 0).collect();
        let min_ms = vals.iter().copied().min().unwrap_or(-1);
        let max_ms = vals.iter().copied().max().unwrap_or(-1);
        let avg_ms = if vals.is_empty() {
            -1
        } else {
            (vals.iter().map(|&v| v as i64).sum::<i64>() / vals.len() as i64) as i32
        };
        let jitter_ms = if pkt_jitter_ms >= 0 {
            pkt_jitter_ms
        } else if vals.len() >= 2 {
            let diffs: i64 = vals.windows(2).map(|w| (w[1] - w[0]).abs() as i64).sum();
            (diffs / (vals.len() as i64 - 1)) as i32
        } else {
            -1
        };

        // 丢包率：对端从未回过探测则标记不可测 (-1.0)，有双向序列时用只发不收占比参考
        let mut loss_pct: f32 = if peer_replied && !probe_window.is_empty() {
            let bad = probe_window.iter().filter(|&&ok| !ok).count();
            (bad as f32) * 100.0 / (probe_window.len() as f32)
        } else {
            -1.0
        };
        if loss_pct < 0.0 && dir_trail.len() >= 5 {
            let x_cnt = dir_trail.iter().filter(|&&c| c == 'X').count();
            loss_pct = (x_cnt as f32) * 100.0 / (dir_trail.len() as f32);
        }

        // 读取进程与抓包诊断状态
        let (game_running, game_port_cnt, relay_names) = state
            .ports
            .read()
            .map(|g| (g.game_running, g.game_ports.len(), g.relay_names.clone()))
            .unwrap_or((false, 0, Vec::new()));
        let seen_udp = state.seen_udp.load(Ordering::Relaxed);
        let seen_game_udp = state.seen_game_udp.load(Ordering::Relaxed);

        let state_str = if active_ip.is_some() {
            if using_npcap {
                if active_role == FlowRole::Relay {
                    "对局监控中（加速隧道 · Npcap）".to_string()
                } else {
                    "对局监控中（Npcap 抓包）".to_string()
                }
            } else {
                "连接表监控中（游戏大厅/TCP）".to_string()
            }
        } else if using_npcap {
            if game_running {
                format!("监控中（已发现游戏进程 · 等待进比赛 · {opened_nics} 张网卡）")
            } else {
                format!("监控中（等待启动游戏 · Npcap 已打开 {opened_nics} 张网卡）")
            }
        } else if fallback_game_running {
            format!("监控中（连接表回落 · 本地 UDP {fallback_udp_cnt} 个端口）")
        } else {
            "监控中（等待启动游戏 · 连接表回落）".to_string()
        };

        let note = if !using_npcap {
            npcap_init_note.clone()
        } else if active_ip.is_some() && active_role == FlowRole::Relay {
            format!(
                "对局流量经加速隧道（{}）：远端为加速节点，ICMP 仅反映本机到节点延迟，判卡顿请结合抓包抖动与上下行 pps。",
                if relay_names.is_empty() {
                    "加速器".to_string()
                } else {
                    relay_names.join("/")
                }
            )
        } else if active_ip.is_some() && !peer_replied && probe_window.len() >= 5 && stun_rtt_ms < 0
        {
            "对端不响应 ICMP（常见于 P2P 对手或禁 Ping 节点）：延迟/丢包不可测，请直接查看上下行 pps 与抓包抖动。".to_string()
        } else if !game_running && relay_names.is_empty() {
            "未检测到运行中的 eFootball.exe / eFootballOnline.exe 进程：已开启进程归属过滤，启动游戏并进入对局后自动识别。".to_string()
        } else if seen_udp == 0 {
            "Npcap 已启动但尚未收到任何 UDP 包：请确认以管理员身份运行本程序，且 Npcap 服务正常工作。".to_string()
        } else if active_ip.is_none() && seen_game_udp == 0 && game_running {
            if game_port_cnt == 0 {
                "已检测到游戏进程，等待游戏建立对局 UDP 连接…".to_string()
            } else if !relay_names.is_empty() {
                format!(
                    "已检测到游戏进程与加速器（{}），进入线上比赛后将自动识别对局流。",
                    relay_names.join("/")
                )
            } else {
                "已检测到游戏进程，当前在大厅或离线模式，进入线上比赛后将自动识别对局 UDP 流。".to_string()
            }
        } else {
            String::new()
        };

        if stop.load(Ordering::Relaxed) {
            break;
        }

        on_update(RichInGameUpdate {
            using_npcap,
            state: state_str,
            remote,
            region,
            delay_ms,
            delay_source,
            stun_rtt_ms,
            tcping_ms,
            min_ms,
            avg_ms,
            max_ms,
            jitter_ms,
            loss_pct,
            bars_estimate: estimate_bars(delay_ms, loss_pct.max(0.0)),
            up_pps,
            down_pps,
            up_kbps,
            down_kbps,
            peers,
            direction: dir_trail.iter().collect(),
            curve: curve.iter().copied().collect(),
            note,
            new_match_summary: summary_out,
        });
    }

    // 手动停止监控时收尾未结束的对局，保留本场小结
    if let Some(acc) = match_acc.take() {
        if let Some(summary) = acc.finalize() {
            let mut fin = RichInGameUpdate::default();
            fin.new_match_summary = Some(summary);
            on_update(fin);
        }
    }

    let _ = probe_handle.join();
    for h in capture_handles {
        let _ = h.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_eth_ipv4_udp(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(14 + 20 + 8 + payload.len());
        // Ethernet header (14 bytes), ethertype 0x0800
        buf.extend_from_slice(&[0u8; 12]);
        buf.extend_from_slice(&0x0800u16.to_be_bytes());
        // IPv4 header (20 bytes)
        let total_len = (20 + 8 + payload.len()) as u16;
        buf.push(0x45); // v4, ihl=5
        buf.push(0);
        buf.extend_from_slice(&total_len.to_be_bytes());
        buf.extend_from_slice(&[0, 0, 0, 0]);
        buf.push(64); // ttl
        buf.push(17); // UDP
        buf.extend_from_slice(&[0, 0]); // checksum
        buf.extend_from_slice(&src_ip);
        buf.extend_from_slice(&dst_ip);
        // UDP header (8 bytes)
        let udp_len = (8 + payload.len()) as u16;
        buf.extend_from_slice(&src_port.to_be_bytes());
        buf.extend_from_slice(&dst_port.to_be_bytes());
        buf.extend_from_slice(&udp_len.to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(payload);
        buf
    }

    #[test]
    fn default_snapshot_uses_sentinel_unknown_values() {
        let d = RichInGameUpdate::default();
        assert_eq!(d.delay_ms, -1);
        assert_eq!(d.avg_ms, -1);
        assert_eq!(d.jitter_ms, -1);
        assert!(d.loss_pct < 0.0);
        assert!(d.bars_estimate < 0.0);
    }

    #[test]
    fn feed_packet_filters_non_game_udp_and_tracks_game_flow_with_wire_len() {
        let mut locals = HashSet::new();
        locals.insert(Ipv4Addr::new(192, 168, 1, 10));
        let st = CaptureState::new(locals);
        {
            let mut pf = st.ports.write().unwrap();
            pf.game_ports.insert(54321);
            pf.last_refresh = Some(Instant::now());
        }

        // 1. 浏览器 QUIC 流量（本地端口不在白名单）应被完全过滤
        let browser_pkt =
            build_eth_ipv4_udp([192, 168, 1, 10], [142, 250, 72, 14], 49999, 443, &[1, 2, 3, 4]);
        feed_packet(1, &browser_pkt, 1200, &st);
        assert_eq!(st.seen_udp.load(Ordering::Relaxed), 1);
        assert_eq!(st.seen_game_udp.load(Ordering::Relaxed), 0);
        assert!(st.flows.lock().unwrap().is_empty());

        // 2. 游戏进程流量应被记录，且使用 wire_len 而非截断长度
        let game_up =
            build_eth_ipv4_udp([192, 168, 1, 10], [35, 221, 126, 142], 54321, 5735, &[9; 16]);
        let game_dn =
            build_eth_ipv4_udp([35, 221, 126, 142], [192, 168, 1, 10], 5735, 54321, &[8; 16]);
        feed_packet(1, &game_up, 1100, &st);
        feed_packet(1, &game_dn, 900, &st);

        assert_eq!(st.seen_game_udp.load(Ordering::Relaxed), 2);
        let flows = st.flows.lock().unwrap();
        let key = (Ipv4Addr::new(35, 221, 126, 142), 5735, 54321);
        let entry = flows.get(&key).expect("game flow should exist");
        assert_eq!(entry.role, FlowRole::Game);
        assert_eq!(entry.up_pkts, 1);
        assert_eq!(entry.down_pkts, 1);
        assert_eq!(entry.up_bytes, 1100);
        assert_eq!(entry.down_bytes, 900);
    }

    #[test]
    fn stun_only_tracks_whitelisted_game_traffic() {
        let mut locals = HashSet::new();
        locals.insert(Ipv4Addr::new(10, 0, 0, 5));
        let st = CaptureState::new(locals);
        {
            let mut pf = st.ports.write().unwrap();
            pf.game_ports.insert(60001);
            pf.last_refresh = Some(Instant::now());
        }

        let mut req = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
        req.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let mut resp = vec![0x01, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
        resp.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);

        // 非游戏端口 STUN 不应被记录
        let p1 = build_eth_ipv4_udp([10, 0, 0, 5], [1, 2, 3, 4], 40000, 3478, &req);
        let p2 = build_eth_ipv4_udp([1, 2, 3, 4], [10, 0, 0, 5], 3478, 40000, &resp);
        feed_packet(1, &p1, p1.len() as u64, &st);
        feed_packet(1, &p2, p2.len() as u64, &st);
        assert!(st
            .stun
            .lock()
            .unwrap()
            .median_rtt_for(Ipv4Addr::new(1, 2, 3, 4))
            .is_none());

        // 游戏端口 STUN 正常匹配，且按对端 IP 隔离（其他 IP 查询不到）
        let g1 = build_eth_ipv4_udp([10, 0, 0, 5], [35, 221, 126, 142], 60001, 3478, &req);
        let g2 = build_eth_ipv4_udp([35, 221, 126, 142], [10, 0, 0, 5], 3478, 60001, &resp);
        feed_packet(1, &g1, g1.len() as u64, &st);
        feed_packet(1, &g2, g2.len() as u64, &st);
        assert!(st
            .stun
            .lock()
            .unwrap()
            .median_rtt_for(Ipv4Addr::new(35, 221, 126, 142))
            .is_some());
        assert!(st
            .stun
            .lock()
            .unwrap()
            .median_rtt_for(Ipv4Addr::new(34, 175, 145, 144))
            .is_none());
    }

    #[test]
    fn public_local_ip_direction_works_without_private_ip_assumption() {
        // PPPoE 公网 IP 场景（例如 113.47.5.84）
        let mut locals = HashSet::new();
        locals.insert(Ipv4Addr::new(113, 47, 5, 84));
        let st = CaptureState::new(locals);
        {
            let mut pf = st.ports.write().unwrap();
            pf.game_ports.insert(55555);
            pf.last_refresh = Some(Instant::now());
        }
        let pkt = build_eth_ipv4_udp(
            [113, 47, 5, 84],
            [35, 221, 126, 142],
            55555,
            5735,
            &[0xAA; 12],
        );
        feed_packet(1, &pkt, pkt.len() as u64, &st);
        let flows = st.flows.lock().unwrap();
        let entry = flows
            .get(&(Ipv4Addr::new(35, 221, 126, 142), 5735, 55555))
            .expect("public local ip flow should be captured");
        assert_eq!(entry.up_pkts, 1);
    }

    #[test]
    fn raw_ip_and_vlan_offsets_parse_correctly() {
        // Raw IPv4 (DLT 101)
        let raw_ip = [0x45u8; 28];
        assert_eq!(ipv4_offset(101, &raw_ip), Some(0));
        // Ethernet VLAN 802.1Q -> IPv4
        let mut vlan = vec![0u8; 20];
        vlan[12] = 0x81;
        vlan[13] = 0x00;
        vlan[16] = 0x08;
        vlan[17] = 0x00;
        assert_eq!(ipv4_offset(1, &vlan), Some(18));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn select_devices_prioritizes_primary_and_tunnel_over_miniports() {
        let mut devs = Vec::new();
        for i in 0..8 {
            devs.push(NpcapDevice {
                name: format!("miniport-{i}"),
                desc: format!("WAN Miniport (IP) #{i}"),
                ipv4s: vec![],
            });
        }
        devs.push(NpcapDevice {
            name: "wifi".into(),
            desc: "RZ616 Wi-Fi 6E".into(),
            ipv4s: vec![Ipv4Addr::new(192, 168, 1, 100)],
        });
        devs.push(NpcapDevice {
            name: "uu".into(),
            desc: "UU Wintun Tunnel".into(),
            ipv4s: vec![Ipv4Addr::new(10, 20, 0, 2)],
        });

        let picked = select_npcap_devices(&devs, Some(Ipv4Addr::new(192, 168, 1, 100)));
        let names: Vec<&str> = picked.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["wifi", "uu"]);
    }
}
