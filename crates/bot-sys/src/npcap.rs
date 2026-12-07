//! 游戏内网络质量监控引擎：
//! - 优先动态加载 Npcap (`C:\Windows\System32\Npcap\wpcap.dll`) 抓包：
//!   解析 Ethernet/RawIP → IPv4 → UDP，识别 eFootball 对局流量、计算 STUN 真实对局 RTT、
//!   统计上下行 pps / kbps、1Hz TCPing/ICMP 探测、双向质量序列 (`.`/`_`/`X`) 与对局结束评级小结。
//! - 未安装 Npcap 时自动回落到系统 `iphlpapi` 连接表 + 1Hz 探测，不崩溃不依赖编译期链接。

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_int, c_uchar, c_uint, c_void, CStr, CString};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{netprobe, netroute, servers};

/// 一场结束后的网络质量评级小结。
#[derive(Debug, Clone)]
pub struct MatchSummary {
    pub grade: String,
    pub line: String,
}

/// 每秒推送给 UI / 悬浮窗的完整对局网络快照。
#[derive(Debug, Clone, Default)]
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

/// 检查本机是否已安装 Npcap (`wpcap.dll` 可加载)。
pub fn is_npcap_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        WpcapApi::load().is_some()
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
    pub struct PcapIf {
        pub next: *mut PcapIf,
        pub name: *mut c_char,
        pub description: *mut c_char,
        pub addresses: *mut c_void,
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

    pub type FnFindAllDevs = unsafe extern "C" fn(*mut *mut PcapIf, *mut c_char) -> c_int;
    pub type FnFreeAllDevs = unsafe extern "C" fn(*mut PcapIf);
    pub type FnOpenLive = unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, *mut c_char) -> *mut c_void;
    pub type FnClose = unsafe extern "C" fn(*mut c_void);
    pub type FnNextEx = unsafe extern "C" fn(*mut c_void, *mut *const PcapPkthdr, *mut *const c_uchar) -> c_int;
    pub type FnDataLink = unsafe extern "C" fn(*mut c_void) -> c_int;
    pub type FnCompile = unsafe extern "C" fn(*mut c_void, *mut BpfProgram, *const c_char, c_int, c_uint) -> c_int;
    pub type FnSetFilter = unsafe extern "C" fn(*mut c_void, *mut BpfProgram) -> c_int;
    pub type FnFreeCode = unsafe extern "C" fn(*mut BpfProgram);

    #[link(name = "kernel32")]
    extern "system" {
        pub fn SetDllDirectoryW(path: *const u16) -> c_int;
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
    fn load() -> Option<Self> {
        unsafe {
            let npcap_dir: Vec<u16> = "C:\\Windows\\System32\\Npcap\0".encode_utf16().collect();
            wpcap_ffi::SetDllDirectoryW(npcap_dir.as_ptr());
            let dll_name: Vec<u16> = "wpcap.dll\0".encode_utf16().collect();
            let h = wpcap_ffi::LoadLibraryW(dll_name.as_ptr());
            if h.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = wpcap_ffi::GetProcAddress(h, concat!($name, "\0").as_ptr() as *const c_char);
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

#[derive(Default)]
struct FlowWindow {
    up_pkts: u32,
    down_pkts: u32,
    up_bytes: u64,
    down_bytes: u64,
    remote_port: u16,
}

#[derive(Default)]
struct CaptureBucket {
    flows: HashMap<Ipv4Addr, FlowWindow>,
    stun_pending: HashMap<[u8; 12], Instant>,
    last_stun_rtt_ms: Option<i32>,
    last_stun_at: Option<Instant>,
}

fn is_private_or_special(ip: Ipv4Addr) -> bool {
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64 // CGNAT 100.64/10
}

/// 解析一帧 IPv4 UDP 报文并写入 `CaptureBucket`。
fn feed_packet(dlt: i32, data: &[u8], bucket: &Arc<Mutex<CaptureBucket>>) {
    // 跳过链路层头：DLT_EN10MB=1 (14B), DLT_RAW=12/101 (0B), DLT_NULL=0 (4B)
    let ip_off = match dlt {
        1 => {
            if data.len() < 14 {
                return;
            }
            let ethertype = u16::from_be_bytes([data[12], data[13]]);
            if ethertype == 0x0800 {
                14
            } else if ethertype == 0x8100 && data.len() >= 18 && u16::from_be_bytes([data[16], data[17]]) == 0x0800 {
                18
            } else {
                return;
            }
        }
        0 => 4,
        12 | 101 => 0,
        _ => return,
    };
    if data.len() < ip_off + 20 {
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
    let pkt_len = data.len() as u64;

    // 过滤 DNS / mDNS / SSDP / QUIC(443) 干扰，保留对局相关端口
    if matches!(src_port, 53 | 123 | 137 | 138 | 1900 | 5353)
        || matches!(dst_port, 53 | 123 | 137 | 138 | 1900 | 5353)
    {
        return;
    }

    let (is_up, remote_ip, remote_port) = if is_private_or_special(src) && !is_private_or_special(dst) {
        (true, dst, dst_port)
    } else if !is_private_or_special(src) && is_private_or_special(dst) {
        (false, src, src_port)
    } else {
        return;
    };

    let Ok(mut b) = bucket.lock() else {
        return;
    };
    let fw = b.flows.entry(remote_ip).or_default();
    if is_up {
        fw.up_pkts = fw.up_pkts.saturating_add(1);
        fw.up_bytes = fw.up_bytes.saturating_add(pkt_len);
    } else {
        fw.down_pkts = fw.down_pkts.saturating_add(1);
        fw.down_bytes = fw.down_bytes.saturating_add(pkt_len);
    }
    if remote_port > 0 {
        fw.remote_port = remote_port;
    }

    // STUN Binding Request (0x0001) / Success Response (0x0101), Magic Cookie 0x2112A442
    if payload.len() >= 20 && payload[4..8] == [0x21, 0x12, 0xA4, 0x42] {
        let msg_type = u16::from_be_bytes([payload[0], payload[1]]);
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&payload[8..20]);
        let now = Instant::now();
        if msg_type == 0x0001 && is_up {
            b.stun_pending.insert(txid, now);
            if b.stun_pending.len() > 64 {
                b.stun_pending.retain(|_, t| now.duration_since(*t) < Duration::from_secs(5));
            }
        } else if msg_type == 0x0101 && !is_up {
            if let Some(t0) = b.stun_pending.remove(&txid) {
                let rtt = now.duration_since(t0).as_millis() as i32;
                if (1..=2000).contains(&rtt) {
                    b.last_stun_rtt_ms = Some(rtt);
                    b.last_stun_at = Some(now);
                }
            }
        }
    }
}

fn estimate_bars(ms: i32, loss: f32) -> f32 {
    if ms < 0 {
        return 0.0;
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
        "一般"
    } else if avg_ms <= 50 && jitter_ms <= 12 && loss_pct < 1.0 {
        "优秀"
    } else if avg_ms <= 90 && jitter_ms <= 25 && loss_pct < 2.5 {
        "良好"
    } else if avg_ms <= 140 && loss_pct < 5.0 {
        "一般"
    } else {
        "较差"
    }
}

/// 启动游戏内网络质量监控循环（阻塞当前后台线程直到 `stop` 置 true）。
pub fn run_monitor_loop(
    stop: Arc<AtomicBool>,
    mut on_update: impl FnMut(RichInGameUpdate),
) {
    let bucket = Arc::new(Mutex::new(CaptureBucket::default()));
    let mut capture_handles = Vec::new();
    let mut using_npcap = false;

    #[cfg(target_os = "windows")]
    if let Some(api) = WpcapApi::load() {
        unsafe {
            let mut alldevs: *mut wpcap_ffi::PcapIf = std::ptr::null_mut();
            let mut errbuf = [0 as c_char; 256];
            if (api.find_all_devs)(&mut alldevs, errbuf.as_mut_ptr()) == 0 && !alldevs.is_null() {
                let mut cur = alldevs;
                let mut dev_names = Vec::new();
                while !cur.is_null() {
                    let d = &*cur;
                    if (d.flags & wpcap_ffi::PCAP_IF_LOOPBACK) == 0 && !d.name.is_null() {
                        if let Ok(name) = CStr::from_ptr(d.name).to_str() {
                            dev_names.push(name.to_string());
                        }
                    }
                    cur = d.next;
                }
                (api.free_all_devs)(alldevs);

                // 为前 6 张活动网卡各开一条轻量抓包线程（自动覆盖以太网/Wi-Fi/VPN RAWIP）
                for name in dev_names.into_iter().take(6) {
                    let Ok(c_name) = CString::new(name) else {
                        continue;
                    };
                    let mut ebuf = [0 as c_char; 256];
                    let handle = (api.open_live)(c_name.as_ptr(), 256, 0, 200, ebuf.as_mut_ptr());
                    if handle.is_null() {
                        continue;
                    }
                    let dlt = (api.datalink)(handle);
                    if let Ok(bpf_str) = CString::new("udp") {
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
                    let stop_c = stop.clone();
                    let bucket_c = bucket.clone();
                    let raw_ptr = handle as usize;
                    capture_handles.push(std::thread::spawn(move || {
                        let h = raw_ptr as *mut c_void;
                        while !stop_c.load(Ordering::Relaxed) {
                            let mut hdr: *const wpcap_ffi::PcapPkthdr = std::ptr::null();
                            let mut pkt: *const c_uchar = std::ptr::null();
                            let rc = (api.next_ex)(h, &mut hdr, &mut pkt);
                            if rc == 1 && !hdr.is_null() && !pkt.is_null() {
                                let caplen = (*hdr).caplen as usize;
                                if caplen > 0 && caplen <= 2048 {
                                    let slice = std::slice::from_raw_parts(pkt, caplen);
                                    feed_packet(dlt, slice, &bucket_c);
                                }
                            } else if rc < 0 {
                                break;
                            }
                        }
                        (api.close)(h);
                    }));
                }
            }
        }
    }

    // 对局状态统计
    let mut active_ip: Option<String> = None;
    let mut active_port: u16 = 0;
    let mut match_started: Option<Instant> = None;
    let mut last_traffic = Instant::now();
    let mut curve: VecDeque<i32> = VecDeque::with_capacity(44);
    let mut dir_trail: VecDeque<char> = VecDeque::with_capacity(28);
    let mut ok_probes: u32 = 0;
    let mut total_probes: u32 = 0;

    let finalize_match = |ip_opt: &mut Option<String>,
                              started_opt: &mut Option<Instant>,
                              curve: &mut VecDeque<i32>,
                              dir_trail: &mut VecDeque<char>,
                              ok_p: &mut u32,
                              tot_p: &mut u32|
     -> Option<MatchSummary> {
        let ip = ip_opt.take()?;
        let started = started_opt.take()?;
        let dur = started.elapsed().as_secs();
        let vals: Vec<i32> = curve.iter().copied().filter(|&v| v > 0).collect();
        let avg = if vals.is_empty() {
            -1
        } else {
            (vals.iter().map(|&v| v as i64).sum::<i64>() / vals.len() as i64) as i32
        };
        let jitter = if vals.len() >= 2 {
            let diffs: i64 = vals.windows(2).map(|w| (w[1] - w[0]).abs() as i64).sum();
            (diffs / (vals.len() as i64 - 1)) as i32
        } else {
            0
        };
        let loss = if *tot_p > 0 {
            ((*tot_p - *ok_p) as f32) * 100.0 / (*tot_p as f32)
        } else {
            0.0
        };
        curve.clear();
        dir_trail.clear();
        *ok_p = 0;
        *tot_p = 0;
        if dur < 15 {
            return None;
        }
        let region = servers::region_for_ip(&ip).unwrap_or_else(|| "未知地域".into());
        let grade = grade_match(avg, jitter, loss).to_string();
        let avg_str = if avg > 0 { format!("{avg}ms") } else { "—".into() };
        let line = format!(
            "[{grade}] {region} ({ip}) · 均值 {avg_str} · 抖动 {jitter}ms · 丢包 {loss:.1}% · 时长 {}分{}秒",
            dur / 60,
            dur % 60
        );
        Some(MatchSummary { grade, line })
    };

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let mut summary_out = None;
        let mut up_pps = 0u32;
        let mut down_pps = 0u32;
        let mut up_kbps = 0u32;
        let mut down_kbps = 0u32;
        let mut peers = 0u32;
        let mut stun_rtt_ms = -1i32;
        let mut candidate_ip: Option<(String, u16)> = None;

        if using_npcap {
            if let Ok(mut b) = bucket.lock() {
                peers = b.flows.len() as u32;
                // 优先选端口 5735 或包率最高的公网 UDP 流作为当前对局流
                let best = b
                    .flows
                    .iter()
                    .max_by_key(|(_, fw)| {
                        let bonus = if fw.remote_port == 5735 { 1000 } else { 0 };
                        bonus + fw.up_pkts + fw.down_pkts
                    })
                    .map(|(ip, fw)| (*ip, fw.up_pkts, fw.down_pkts, fw.up_bytes, fw.down_bytes, fw.remote_port));
                if let Some((ip, up, down, ub, db, port)) = best {
                    if up + down >= 4 || port == 5735 {
                        up_pps = up;
                        down_pps = down;
                        up_kbps = ((ub * 8) / 1000) as u32;
                        down_kbps = ((db * 8) / 1000) as u32;
                        candidate_ip = Some((ip.to_string(), port));
                        last_traffic = Instant::now();
                    }
                }
                if let (Some(rtt), Some(at)) = (b.last_stun_rtt_ms, b.last_stun_at) {
                    if at.elapsed() < Duration::from_secs(12) {
                        stun_rtt_ms = rtt;
                    }
                }
                b.flows.clear();
            }
        } else {
            let snap = netroute::probe_game_connections();
            peers = if snap.remote_ip.is_some() { 1 } else { 0 };
            if let Some(ip) = snap.remote_ip {
                let port = if snap.remote_port > 0 { snap.remote_port } else { 5735 };
                candidate_ip = Some((ip, port));
                last_traffic = Instant::now();
            }
        }

        // 检测对局切换或结束
        if let Some((ref ip, port)) = candidate_ip {
            if active_ip.as_deref() != Some(ip.as_str()) {
                summary_out = finalize_match(
                    &mut active_ip,
                    &mut match_started,
                    &mut curve,
                    &mut dir_trail,
                    &mut ok_probes,
                    &mut total_probes,
                );
                active_ip = Some(ip.clone());
                active_port = port;
                match_started = Some(Instant::now());
            } else {
                active_port = port;
            }
        } else if active_ip.is_some() && last_traffic.elapsed() >= Duration::from_secs(8) {
            summary_out = finalize_match(
                &mut active_ip,
                &mut match_started,
                &mut curve,
                &mut dir_trail,
                &mut ok_probes,
                &mut total_probes,
            );
        }

        let mut tcping_ms = -1i32;
        let mut delay_ms = -1i32;
        let mut delay_source = String::new();
        let mut remote = "—".to_string();
        let mut region = "等待进比赛…".to_string();

        if let Some(ref ip) = active_ip {
            remote = if active_port > 0 {
                format!("{ip}:{active_port}")
            } else {
                ip.clone()
            };
            region = servers::region_for_ip(ip).unwrap_or_else(|| "未知地域 / P2P 对手".into());

            // 1Hz 探测（优先 TCP 5735/443，再退回 ICMP）
            total_probes = total_probes.saturating_add(1);
            let probed = netprobe::measure(ip, netprobe::Method::Icmp, 900)
                .ms()
                .or_else(|| {
                    netprobe::measure(
                        ip,
                        netprobe::Method::Tcp(if active_port > 0 { active_port } else { 5735 }),
                        900,
                    )
                    .ms()
                })
                .or_else(|| netprobe::measure(ip, netprobe::Method::Tcp(443), 900).ms());
            if let Some(ms) = probed {
                tcping_ms = ms as i32;
                ok_probes = ok_probes.saturating_add(1);
            }

            if stun_rtt_ms > 0 {
                delay_ms = stun_rtt_ms;
                delay_source = "STUN".to_string();
            } else if tcping_ms > 0 {
                delay_ms = tcping_ms;
                delay_source = if using_npcap { "tcping/ICMP".into() } else { "链路ICMP".into() };
            }

            curve.push_back(delay_ms);
            if curve.len() > 40 {
                curve.pop_front();
            }

            let ch = if up_pps > 0 && down_pps > 0 {
                '.'
            } else if down_pps > 0 {
                '_'
            } else if up_pps > 0 || tcping_ms < 0 {
                'X'
            } else {
                '.'
            };
            dir_trail.push_back(ch);
            if dir_trail.len() > 24 {
                dir_trail.pop_front();
            }
        }

        let vals: Vec<i32> = curve.iter().copied().filter(|&v| v > 0).collect();
        let min_ms = vals.iter().copied().min().unwrap_or(-1);
        let max_ms = vals.iter().copied().max().unwrap_or(-1);
        let avg_ms = if vals.is_empty() {
            -1
        } else {
            (vals.iter().map(|&v| v as i64).sum::<i64>() / vals.len() as i64) as i32
        };
        let jitter_ms = if vals.len() >= 2 {
            let diffs: i64 = vals.windows(2).map(|w| (w[1] - w[0]).abs() as i64).sum();
            (diffs / (vals.len() as i64 - 1)) as i32
        } else {
            -1
        };
        let loss_pct = if total_probes > 0 {
            ((total_probes - ok_probes) as f32) * 100.0 / (total_probes as f32)
        } else {
            -1.0
        };

        let state = if active_ip.is_some() {
            if using_npcap {
                "对局监控中（Npcap 抓包）".to_string()
            } else {
                "对局监控中（连接表回落）".to_string()
            }
        } else if using_npcap {
            "监控中（等待进比赛 · Npcap 已就绪）".to_string()
        } else {
            "监控中（等待游戏进程 · 未装 Npcap）".to_string()
        };

        let note = if using_npcap {
            String::new()
        } else {
            "未检测到 Npcap：已自动回落到系统连接表模式。安装 Npcap（勾选 WinPcap 兼容模式）后可启用 STUN 对局 RTT 与上下行包率。".to_string()
        };

        on_update(RichInGameUpdate {
            using_npcap,
            state,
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

    for h in capture_handles {
        let _ = h.join();
    }
}
