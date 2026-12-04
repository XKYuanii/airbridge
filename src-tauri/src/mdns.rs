use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static LAN_IP_CACHE: OnceLock<Mutex<Option<(Instant, Vec<String>)>>> = OnceLock::new();

pub fn invalidate_lan_ip_cache() {
    if let Some(m) = LAN_IP_CACHE.get() {
        if let Ok(mut g) = m.lock() {
            *g = None;
        }
    }
}

pub struct MdnsHandle {
    daemon: ServiceDaemon,
    fullname: String,
    active: Arc<AtomicBool>,
}

impl MdnsHandle {
    pub fn register(mdns_host: &str, port: u16, lan_ips: &[String]) -> Result<Self, String> {
        if lan_ips.is_empty() {
            return Err("未检测到可用局域网 IPv4 地址".into());
        }
        let daemon = ServiceDaemon::new().map_err(|e| format!("启动 mDNS 守护失败：{e}"))?;
        let host_fqdn = if mdns_host.ends_with('.') {
            mdns_host.to_string()
        } else {
            format!("{mdns_host}.")
        };
        let ip_str = lan_ips.join(",");
        let props = [("path", "/drop"), ("dav", "/dav"), ("app", "AirBridge")];
        let info = ServiceInfo::new(
            "_http._tcp.local.",
            "AirBridge 隔空快传",
            &host_fqdn,
            ip_str.as_str(),
            port,
            &props[..],
        )
        .map_err(|e| format!("构造 mDNS 服务信息失败：{e}"))?;

        let fullname = info.get_fullname().to_string();
        daemon
            .register(info)
            .map_err(|e| format!("注册 mDNS 广播失败：{e}"))?;

        Ok(Self {
            daemon,
            fullname,
            active: Arc::new(AtomicBool::new(true)),
        })
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn shutdown(self) {
        self.active.store(false, Ordering::Relaxed);
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

pub fn default_mdns_hostname() -> String {
    let raw = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows".into());
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();

    if cleaned.is_empty() {
        "localhost.local".into()
    } else {
        // Use native Windows COMPUTERNAME.local so Windows Dnscache resolves IPv4/IPv6 natively!
        format!("{cleaned}.local")
    }
}

pub fn detect_lan_ipv4s() -> Vec<String> {
    let cache = LAN_IP_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((at, ref ips)) = *guard {
            if at.elapsed() < Duration::from_secs(3) {
                return ips.clone();
            }
        }
    }

    let mut candidates: Vec<Ipv4Addr> = Vec::new();

    // 1. Preferred outbound route IP via non-transmitting UDP connect
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("223.5.5.5:53").is_ok() {
            if let Ok(local) = sock.local_addr() {
                if let IpAddr::V4(v4) = local.ip() {
                    if is_usable_lan_v4(v4) {
                        candidates.push(v4);
                    }
                }
            }
        }
    }

    // 2. Enumerate host addresses via standard DNS lookup of local hostname
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), 0)) {
            for sa in addrs {
                if let IpAddr::V4(v4) = sa.ip() {
                    if is_usable_lan_v4(v4) && !candidates.contains(&v4) {
                        candidates.push(v4);
                    }
                }
            }
        }
    }

    // Sort physical private ranges (192.168.x.x, 10.x.x.x) ahead of virtual 172.16..31 ranges
    candidates.sort_by_key(|ip| {
        let o = ip.octets();
        if o[0] == 192 && o[1] == 168 {
            0
        } else if o[0] == 10 {
            1
        } else {
            2
        }
    });

    let result: Vec<String> = candidates.into_iter().map(|ip| ip.to_string()).collect();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), result.clone()));
    }
    result
}

fn is_usable_lan_v4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let o = ip.octets();
    // Exclude benchmark/Clash/FakeIP 198.18.0.0/15 and CGNAT 100.64.0.0/10
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return false;
    }
    ip.is_private()
}
