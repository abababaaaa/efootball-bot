//! 服务器延迟探测：ICMP 回显 + TCP 建连，两条路都是系统 API。
//!
//! 与正式版 `src/EfootballBot/Core/System/NetworkToolkit.cs` 同口径：
//!
//! - **游戏服走 ICMP**（`iphlpapi.IcmpSendEcho`）。原因：游戏服的 5735 是 UDP 端口，
//!   没有 TCP 监听，`tcping` 永远连不上——但主机是活的，ping 能测出真实延迟。
//! - **候选服 / 更新服走 TCP 443**（`TcpStream::connect_timeout`）。
//!   某些云厂商对 ICMP 有速率限制甚至直接丢，TCP 更能反映「我能不能连上这个服务」。
//! - 失败一律返回 `-1`，不区分「超时」和「不可达」——对用户是同一件事。
//!
//! `IcmpSendEcho` 不需要管理员权限（不是 raw socket），这点和 Linux 不同。

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// 游戏服 UDP 端口（ICMP 目标用它标识，不参与实际探测）。
pub const GAME_UDP_PORT: u16 = 5735;

/// 探测方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// ICMP 回显（游戏服）。
    Icmp,
    /// TCP 建连（候选服 / 更新服）。
    Tcp(u16),
}

impl Method {
    /// 按「是不是游戏服」选默认方式，与正式版 `ProbeTarget.UseIcmp` 的取值规则一致。
    pub fn for_kind(is_game: bool) -> Method {
        if is_game {
            Method::Icmp
        } else {
            Method::Tcp(443)
        }
    }

    pub fn label(self) -> String {
        match self {
            Method::Icmp => "ICMP".to_string(),
            Method::Tcp(p) => format!("TCP {p}"),
        }
    }
}

/// 一次探测的结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Latency {
    Ms(u32),
    /// 超时 / 不可达 / 参数不合法——对用户都是「无响应」。
    NoResponse,
}

impl Latency {
    pub fn ms(self) -> Option<u32> {
        match self {
            Latency::Ms(v) => Some(v),
            Latency::NoResponse => None,
        }
    }

    /// 与界面四色图例一致：<60 绿、<150 黄、其余红、无响应灰。
    pub fn tier(self) -> LatencyTier {
        match self {
            Latency::NoResponse => LatencyTier::Dead,
            Latency::Ms(v) if v < 60 => LatencyTier::Good,
            Latency::Ms(v) if v < 150 => LatencyTier::Fair,
            Latency::Ms(_) => LatencyTier::Poor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyTier {
    Good,
    Fair,
    Poor,
    Dead,
}

/// 统一入口：域名/字面 IP 都能测。
///
/// 域名先解析（只取 IPv4，最多 6 个），逐个测取最优值——与正式版
/// `MeasureAllAsync` 的「目标取最优值并回填 IP」一致。
pub struct Probe {
    pub label: String,
    pub host: String,
    pub method: Method,
}

impl Probe {
    pub fn new(label: impl Into<String>, host: impl Into<String>, method: Method) -> Self {
        Self {
            label: label.into(),
            host: host.into(),
            method,
        }
    }

    /// 探测并返回 (最优延迟, 实际用到的 IP)。
    pub fn run(&self, timeout_ms: u32) -> (Latency, Option<String>) {
        let ips = resolve(&self.host);
        if ips.is_empty() {
            return (Latency::NoResponse, None);
        }
        let mut best: Option<Latency> = None;
        let mut best_ip: Option<String> = None;
        for ip in ips {
            let one = measure(&ip, self.method, timeout_ms);
            let better = match (one, best) {
                (Latency::NoResponse, _) => false,
                (Latency::Ms(_), None) => true,
                (Latency::Ms(a), Some(Latency::Ms(b))) => a < b,
                (Latency::Ms(_), Some(Latency::NoResponse)) => true,
            };
            if better {
                best = Some(one);
                best_ip = Some(ip);
            }
        }
        (best.unwrap_or(Latency::NoResponse), best_ip)
    }
}

/// 域名 → IPv4 列表（最多 6 个）。字面 IP 直接返回自身。
///
/// 用 `ToSocketAddrs` 而不是自写 DNS：它已经处理了 hosts 文件、mDNS、
/// 多条 A 记录等所有琐事，而且与本程序其它网络代码同一套解析路径。
pub fn resolve(host: &str) -> Vec<String> {
    let host = host.trim();
    if host.is_empty() {
        return Vec::new();
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return vec![host.to_string()];
    }
    use std::net::ToSocketAddrs;
    let target = format!("{host}:443");
    match target.to_socket_addrs() {
        Ok(iter) => {
            let mut out: Vec<String> = Vec::new();
            for addr in iter {
                if let SocketAddr::V4(v4) = addr {
                    let ip = v4.ip().to_string();
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                    if out.len() >= 6 {
                        break;
                    }
                }
            }
            out
        }
        Err(_) => Vec::new(),
    }
}

/// 单 IP 探测。
pub fn measure(ip: &str, method: Method, timeout_ms: u32) -> Latency {
    match method {
        Method::Icmp => icmp_ping(ip, timeout_ms),
        Method::Tcp(port) => tcp_latency(ip, port, timeout_ms),
    }
}

/// TCP 建连延迟。
///
/// 用 `connect_timeout` 而不是 `connect` + 自己起线程做超时：后者在超时后
/// 线程还挂着 socket，连测 16 台机器时会攒出一堆半死线程。
pub fn tcp_latency(ip: &str, port: u16, timeout_ms: u32) -> Latency {
    use std::net::ToSocketAddrs;
    let Some(addr) = format!("{ip}:{port}")
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.find(|a| a.is_ipv4()))
    else {
        return Latency::NoResponse;
    };
    let started = Instant::now();
    match TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms as u64)) {
        Ok(_) => Latency::Ms(started.elapsed().as_millis().min(u32::MAX as u128) as u32),
        Err(_) => Latency::NoResponse,
    }
}

// ---------------------------------------------------------------- ICMP

#[cfg(windows)]
mod win {
    #[link(name = "iphlpapi")]
    extern "system" {
        pub fn IcmpCreateFile() -> isize;
        pub fn IcmpSendEcho(
            handle: isize,
            dest: u32,
            data: *const u8,
            data_size: u16,
            options: *const u8,
            reply: *mut u8,
            reply_size: u32,
            timeout: u32,
        ) -> u32;
        pub fn IcmpCloseHandle(handle: isize) -> i32;
    }
}

/// ICMP 回显延迟。
///
/// 直接解析 `ICMP_ECHO_REPLY` 的前 12 字节：
/// `Address(0..4) + Status(4..8) + RoundTripTime(8..12)`。
/// 不建结构体是因为 64 位下后面还有 8 字节指针，偏移容易记错，
/// 而我们只要这三个小端整数。
pub fn icmp_ping(ip: &str, timeout_ms: u32) -> Latency {
    // 单发会被丢包骗到：实测同一台 Google Cloud 游戏服 5 连测有 1 次无响应，
    // 而它其实活着（185~226 ms）。所以最多试 3 次，只要有一次通就报那次的值。
    // 3 次全不通才判「无响应」——这才是用户看到的真实体验（ping 三下都不回）。
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(60));
        }
        if let Latency::Ms(v) = icmp_ping_once(ip, timeout_ms) {
            return Latency::Ms(v);
        }
    }
    Latency::NoResponse
}

/// 单次 ICMP 回显延迟（不重试，供 1Hz 实时监控使用，避免阻塞）。
pub fn icmp_ping_once(ip: &str, timeout_ms: u32) -> Latency {
    let Ok(addr) = ip.trim().parse::<Ipv4Addr>() else {
        return Latency::NoResponse;
    };
    #[cfg(not(windows))]
    {
        let _ = (addr, timeout_ms);
        Latency::NoResponse
    }
    #[cfg(windows)]
    {
        // 小端 u32：Windows 的 IcmpSendEcho 要的是主机字节序的地址整数
        let dest = u32::from_ne_bytes(addr.octets());
        let payload = [0u8; 32];
        let mut reply = [0u8; 128];
        // SAFETY: 全部缓冲区都是本栈上的定长数组，句柄由本函数创建与关闭。
        unsafe {
            let handle = win::IcmpCreateFile();
            if handle == 0 || handle == -1 {
                return Latency::NoResponse;
            }
            let n = win::IcmpSendEcho(
                handle,
                dest,
                payload.as_ptr(),
                payload.len() as u16,
                std::ptr::null(),
                reply.as_mut_ptr(),
                reply.len() as u32,
                timeout_ms,
            );
            let closed = win::IcmpCloseHandle(handle);
            let _ = closed;
            if n == 0 {
                return Latency::NoResponse;
            }
            // Status != 0 → 主机回了但不可达（如 TTL 过期），对用户也是「无响应」
            let status = u32::from_ne_bytes([reply[4], reply[5], reply[6], reply[7]]);
            if status != 0 {
                return Latency::NoResponse;
            }
            let rtt = u32::from_ne_bytes([reply[8], reply[9], reply[10], reply[11]]);
            Latency::Ms(rtt)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_match_ui_legend() {
        // 界面图例：<60 绿 / <150 黄 / 其余红 / 无响应灰
        assert_eq!(Latency::Ms(0).tier(), LatencyTier::Good);
        assert_eq!(Latency::Ms(59).tier(), LatencyTier::Good);
        assert_eq!(Latency::Ms(60).tier(), LatencyTier::Fair);
        assert_eq!(Latency::Ms(149).tier(), LatencyTier::Fair);
        assert_eq!(Latency::Ms(150).tier(), LatencyTier::Poor);
        assert_eq!(Latency::Ms(9999).tier(), LatencyTier::Poor);
        assert_eq!(Latency::NoResponse.tier(), LatencyTier::Dead);
    }

    #[test]
    fn method_defaults_follow_server_kind() {
        // 游戏服的 5735 是 UDP，tcping 永远连不上，必须走 ICMP
        assert_eq!(Method::for_kind(true), Method::Icmp);
        assert_eq!(Method::for_kind(false), Method::Tcp(443));
        assert_eq!(Method::Icmp.label(), "ICMP");
        assert_eq!(Method::Tcp(443).label(), "TCP 443");
    }

    #[test]
    fn literal_ip_needs_no_dns() {
        assert_eq!(resolve("34.175.145.144"), vec!["34.175.145.144"]);
        assert_eq!(resolve("  34.175.145.144  "), vec!["34.175.145.144"]);
        assert!(resolve("").is_empty());
        // IPv6 字面量不支持（清单里全是 v4，多支持一种只会多一种失败方式）
        assert!(resolve("::1").is_empty());
    }

    #[test]
    fn loopback_tcp_always_fails_fast() {
        // 本机 1 端口一定没人监听：必须立刻返回「无响应」，不能挂住
        let started = Instant::now();
        assert_eq!(tcp_latency("127.0.0.1", 1, 300), Latency::NoResponse);
        assert!(started.elapsed() < Duration::from_secs(2), "不该阻塞");
    }

    #[test]
    fn loopback_tcp_measures_a_real_listener() {
        // 起一个临时监听，验证「能连上就给出正数延迟」
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let p = Probe::new("本机", "127.0.0.1", Method::Tcp(port));
        let (lat, ip) = p.run(500);
        assert!(lat.ms().is_some(), "本地监听必须测得出来");
        assert_eq!(ip.as_deref(), Some("127.0.0.1"));
        drop(listener);
    }

    #[test]
    fn icmp_rejects_non_ip_input() {
        assert_eq!(icmp_ping("not-an-ip", 200), Latency::NoResponse);
        assert_eq!(icmp_ping("", 200), Latency::NoResponse);
    }

    #[test]
    fn probe_with_unresolvable_host_reports_no_response() {
        // `.invalid` 是 RFC 2606 保留的必定失败域，不会误伤真实主机
        let p = Probe::new("不存在", "no-such-host.invalid", Method::Tcp(443));
        let (lat, ip) = p.run(300);
        assert_eq!(lat, Latency::NoResponse);
        assert!(ip.is_none());
    }
}
