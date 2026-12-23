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
    let raw = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "pc".into());
    let mut cleaned: String = raw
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

    if cleaned.len() > 48 {
        cleaned.truncate(48);
        cleaned = cleaned.trim_end_matches('-').to_string();
    }

    if cleaned.is_empty() {
        "airbridge.local".into()
    } else if cleaned.starts_with("airbridge-") || cleaned == "airbridge" {
        format!("{cleaned}.local")
    } else {
        // Dedicated `airbridge-<pc>.local` avoids collision with Windows/Bonjour's OS-wide `<pc>.local`
        // (which advertises unreachable Hyper-V / WSL virtual switch IPs and IPv6 records alongside WLAN)!
        format!("airbridge-{cleaned}.local")
    }
}

/// TUN adapters can own the best Internet route and have a private address themselves.
/// Ask Windows for the source address *to the router on its own interface* instead.
#[cfg(windows)]
fn gateway_lan_ipv4() -> Option<Ipv4Addr> {
    use windows::Win32::{
        NetworkManagement::IpHelper::{
            FreeMibTable, GetBestRoute2, GetIfEntry2Ex, GetIpForwardTable2, GetIpInterfaceEntry,
            MibIfEntryNormalWithoutStatistics, MIB_IF_ROW2, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW,
        },
        Networking::WinSock::{AF_INET, SOCKADDR_INET},
    };

    let mut table = std::ptr::null_mut();
    // SAFETY: IP Helper owns the variable-length IPv4 table until FreeMibTable below.
    // Only the selected IPv4 value is copied out; no table pointers are retained.
    unsafe {
        GetIpForwardTable2(AF_INET, &mut table).ok().ok()?;
        let routes = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
            (*table).NumEntries as usize,
        );
        let mut best = None;
        for route in routes {
            if route.DestinationPrefix.PrefixLength != 0
                || route.NextHop.si_family != AF_INET
                || Ipv4Addr::from(route.NextHop.Ipv4.sin_addr).is_unspecified()
            {
                continue;
            }
            let mut iface = MIB_IPINTERFACE_ROW {
                Family: AF_INET,
                InterfaceLuid: route.InterfaceLuid,
                ..Default::default()
            };
            if GetIpInterfaceEntry(&mut iface).is_err() || !iface.Connected {
                continue;
            }
            let mut path = MIB_IPFORWARD_ROW2::default();
            let mut source = SOCKADDR_INET::default();
            if GetBestRoute2(Some(&route.InterfaceLuid), 0, None, &route.NextHop, 0,
                &mut path, &mut source).is_err() || source.si_family != AF_INET
            {
                continue;
            }
            let ip = Ipv4Addr::from(source.Ipv4.sin_addr);
            if !is_usable_lan_v4(ip) {
                continue;
            }
            let mut adapter = MIB_IF_ROW2 {
                InterfaceLuid: route.InterfaceLuid,
                ..Default::default()
            };
            // Bit 0 is MIB_IF_ROW2::HardwareInterface. Keep gateway-backed virtual
            // Ethernet as a fallback for hosts whose LAN is an external vSwitch.
            let physical = GetIfEntry2Ex(MibIfEntryNormalWithoutStatistics, &mut adapter).is_ok()
                && adapter.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
            let rank = (!physical, iface.Metric.saturating_add(route.Metric), route.InterfaceIndex);
            if best.is_none_or(|(old, _)| rank < old) {
                best = Some((rank, ip));
            }
        }
        FreeMibTable(table.cast());
        best.map(|(_, ip)| ip)
    }
}

pub fn detect_primary_lan_ipv4() -> Option<Ipv4Addr> {
    #[cfg(windows)]
    if let Some(ip) = gateway_lan_ipv4() {
        return Some(ip);
    }

    // Preserve discovery on networks without a default gateway or if IP Helper fails.
    const PROBE_TARGETS: &[&str] = &[
        "223.5.5.5:53",
        "114.114.114.114:53",
        "1.1.1.1:53",
        "192.168.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
    ];
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    for target in PROBE_TARGETS {
        if sock.connect(target).is_ok() {
            if let Ok(local) = sock.local_addr() {
                if let IpAddr::V4(v4) = local.ip() {
                    if is_usable_lan_v4(v4) {
                        return Some(v4);
                    }
                }
            }
        }
    }
    None
}

/// Returns ONLY the clean physical LAN IPv4(s) suitable for `.local` mDNS advertisement,
/// strictly excluding Hyper-V / WSL virtual adapter IPs whenever a real gateway route exists.
pub fn detect_mdns_ipv4s() -> Vec<String> {
    if let Some(primary) = detect_primary_lan_ipv4() {
        return vec![primary.to_string()];
    }
    let all = detect_lan_ipv4s();
    let non_172: Vec<String> = all
        .iter()
        .filter(|s| {
            s.parse::<Ipv4Addr>()
                .map(|ip| {
                    let o = ip.octets();
                    !(o[0] == 172 && (16..=31).contains(&o[1]))
                })
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    if non_172.is_empty() {
        all
    } else {
        non_172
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

    let primary = detect_primary_lan_ipv4();
    let mut candidates: Vec<Ipv4Addr> = Vec::new();
    if let Some(p) = primary {
        candidates.push(p);
    }

    // Enumerate host addresses via standard DNS lookup of local hostname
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

    // Keep the kernel default-gateway IP strictly at index 0, followed by physical private ranges
    candidates.sort_by_key(|ip| {
        if Some(*ip) == primary {
            return 0;
        }
        let o = ip.octets();
        if o[0] == 192 && o[1] == 168 {
            1
        } else if o[0] == 10 {
            2
        } else {
            3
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
