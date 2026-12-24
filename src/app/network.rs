//! Lightweight network state sampling for the standalone connection widget.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SYS_CLASS_NET: &str = "/sys/class/net";
const PROC_IPV4_ROUTES: &str = "/proc/net/route";
const PROC_IPV6_ROUTES: &str = "/proc/net/ipv6_route";
const PROC_WIRELESS: &str = "/proc/net/wireless";
const RECENT_FAULT_WINDOW: Duration = Duration::from_secs(60);
const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

/// A point-in-time summary of the interface selected by the system's default route.
///
/// Network values come from Linux procfs, sysfs, and the process address list.
/// Missing kernel or interface data is represented by `None` or an offline link;
/// the sampler never guesses an address, signal level, or negotiated speed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkSnapshot {
    /// Interface selected by the IPv4 default route, falling back to IPv6.
    pub interface: Option<String>,
    /// Whether the selected interface is up and has a default route.
    pub online: bool,
    /// Whether the selected interface reports carrier and operational state up.
    pub link_up: bool,
    /// Preferred non-loopback IPv4 address on the selected interface.
    pub ipv4: Option<String>,
    /// Preferred IPv6 address on the selected interface.
    pub ipv6: Option<String>,
    /// Received traffic in bytes per second for the selected interface.
    pub rx_bytes_per_sec: u64,
    /// Transmitted traffic in bytes per second for the selected interface.
    pub tx_bytes_per_sec: u64,
    /// Wi-Fi signal strength or negotiated wired link speed, when available.
    pub quality: Option<String>,
    /// Whether the interface appears to be a VPN or tunnel device.
    pub vpn_or_tunnel: bool,
    /// Faults observed during the trailing one-minute sampling window.
    pub recent_faults: NetworkFaults,
}

/// Network faults observed in the trailing one-minute sampling window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkFaults {
    /// Received and transmitted packets dropped during the window.
    pub dropped_packets: u64,
    /// Receive and transmit errors during the window.
    pub errors: u64,
    /// Carrier transitions reported during the window.
    pub carrier_flaps: u64,
}

impl NetworkFaults {
    /// Returns whether any fault counter is non-zero.
    pub fn is_empty(self) -> bool {
        self.dropped_packets == 0 && self.errors == 0 && self.carrier_flaps == 0
    }

    fn add_assign(&mut self, other: Self) {
        self.dropped_packets = self.dropped_packets.saturating_add(other.dropped_packets);
        self.errors = self.errors.saturating_add(other.errors);
        self.carrier_flaps = self.carrier_flaps.saturating_add(other.carrier_flaps);
    }
}

/// Starts a bounded worker that samples network state without blocking Wayland.
///
/// Changed snapshots are sent through a capacity-one channel and signal `notify_fd`
/// after a successful send. The interval is clamped to at least 250 ms. Dropping
/// the returned monitor requests shutdown and wakes its scheduled wait.
///
/// # Ownership
/// The worker owns procfs/sysfs reads and sampling history. The caller owns the
/// channel receiver and eventfd; Wayland and renderer resources stay on the caller's
/// thread.
pub fn spawn_network_monitor(
    sender: SyncSender<NetworkSnapshot>,
    notify_fd: Arc<OwnedFd>,
    interval: Duration,
) -> io::Result<NetworkMonitor> {
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let interval = interval.max(MIN_SAMPLE_INTERVAL);
    let worker = thread::Builder::new()
        .name("network-widget-monitor".to_owned())
        .spawn(move || {
            let mut sampler = NetworkSampler::default();
            let mut last_snapshot: Option<NetworkSnapshot> = None;
            while !worker_stop.load(Ordering::Acquire) {
                let snapshot = sampler.sample();
                if last_snapshot.as_ref() != Some(&snapshot) {
                    match sender.try_send(snapshot.clone()) {
                        Ok(()) => {
                            last_snapshot = Some(snapshot);
                            signal_eventfd(&notify_fd);
                        }
                        Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => break,
                    }
                }
                thread::park_timeout(interval);
            }
        })?;

    Ok(NetworkMonitor {
        stop,
        worker: Some(worker),
    })
}

/// Owns the network sampler thread and stops it when dropped.
pub struct NetworkMonitor {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for NetworkMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InterfaceCounters {
    rx_bytes: u64,
    tx_bytes: u64,
    rx_dropped: u64,
    tx_dropped: u64,
    rx_errors: u64,
    tx_errors: u64,
    carrier_up_count: u64,
    carrier_down_count: u64,
    link_up: bool,
}

#[derive(Default)]
struct NetworkSampler {
    previous_interface: Option<String>,
    previous_counters: Option<InterfaceCounters>,
    previous_sample: Option<Instant>,
    recent_fault_events: VecDeque<(Instant, NetworkFaults)>,
}

impl NetworkSampler {
    fn sample(&mut self) -> NetworkSnapshot {
        let route_interface = default_route_interface();
        let interface = route_interface.clone().or_else(|| find_up_interface());
        let Some(interface) = interface else {
            self.previous_interface = None;
            self.previous_counters = None;
            self.previous_sample = None;
            return NetworkSnapshot::default();
        };

        let link_up = interface_link_up(&interface);
        let counters = read_interface_counters(&interface, link_up);
        let now = Instant::now();
        let mut rx_bytes_per_sec = 0;
        let mut tx_bytes_per_sec = 0;

        if self.previous_interface.as_deref() == Some(interface.as_str()) {
            if let (Some(previous), Some(current), Some(previous_sample)) =
                (self.previous_counters, counters, self.previous_sample)
            {
                let elapsed = now
                    .saturating_duration_since(previous_sample)
                    .as_secs_f64()
                    .max(0.001);
                rx_bytes_per_sec =
                    bytes_per_second(current.rx_bytes.saturating_sub(previous.rx_bytes), elapsed);
                tx_bytes_per_sec =
                    bytes_per_second(current.tx_bytes.saturating_sub(previous.tx_bytes), elapsed);
                let faults = counter_faults(previous, current);
                if !faults.is_empty() {
                    self.recent_fault_events.push_back((now, faults));
                }
            }
        }

        self.previous_interface = Some(interface.clone());
        self.previous_counters = counters;
        self.previous_sample = Some(now);
        self.prune_fault_events(now);

        let (ipv4, ipv6) = interface_addresses(&interface).unwrap_or_default();
        NetworkSnapshot {
            online: route_interface.as_deref() == Some(interface.as_str()) && link_up,
            link_up,
            ipv4,
            ipv6,
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            quality: link_quality(&interface),
            vpn_or_tunnel: is_vpn_or_tunnel(&interface),
            recent_faults: self.recent_faults(),
            interface: Some(interface),
        }
    }

    fn prune_fault_events(&mut self, now: Instant) {
        while self
            .recent_fault_events
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > RECENT_FAULT_WINDOW)
        {
            self.recent_fault_events.pop_front();
        }
    }

    fn recent_faults(&self) -> NetworkFaults {
        self.recent_fault_events
            .iter()
            .fold(NetworkFaults::default(), |mut total, (_, faults)| {
                total.add_assign(*faults);
                total
            })
    }
}

fn bytes_per_second(bytes: u64, elapsed_seconds: f64) -> u64 {
    (bytes as f64 / elapsed_seconds).round() as u64
}

fn counter_faults(previous: InterfaceCounters, current: InterfaceCounters) -> NetworkFaults {
    let dropped_packets = counter_delta(previous.rx_dropped, current.rx_dropped)
        .saturating_add(counter_delta(previous.tx_dropped, current.tx_dropped));
    let errors = counter_delta(previous.rx_errors, current.rx_errors)
        .saturating_add(counter_delta(previous.tx_errors, current.tx_errors));
    let counter_carrier_flaps = counter_delta(
        previous
            .carrier_up_count
            .saturating_add(previous.carrier_down_count),
        current
            .carrier_up_count
            .saturating_add(current.carrier_down_count),
    );
    let state_changed = u64::from(previous.link_up != current.link_up);
    NetworkFaults {
        dropped_packets,
        errors,
        carrier_flaps: counter_carrier_flaps.max(state_changed),
    }
}

fn counter_delta(previous: u64, current: u64) -> u64 {
    current.saturating_sub(previous)
}

fn default_route_interface() -> Option<String> {
    let ipv4 = fs::read_to_string(PROC_IPV4_ROUTES)
        .ok()
        .and_then(|contents| parse_ipv4_default_route(&contents));
    ipv4.or_else(|| {
        fs::read_to_string(PROC_IPV6_ROUTES)
            .ok()
            .and_then(|contents| parse_ipv6_default_route(&contents))
    })
}

fn parse_ipv4_default_route(contents: &str) -> Option<String> {
    contents
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 7 || fields[1] != "00000000" {
                return None;
            }
            let flags = u32::from_str_radix(fields[3], 16).ok()?;
            if flags & 1 == 0 {
                return None;
            }
            let metric = u32::from_str_radix(fields[6], 16).ok()?;
            Some((metric, fields[0].to_owned()))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, interface)| interface)
}

fn parse_ipv6_default_route(contents: &str) -> Option<String> {
    contents
        .lines()
        .filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 10 || fields[0].bytes().any(|byte| byte != b'0') || fields[1] != "00"
            {
                return None;
            }
            let flags = u32::from_str_radix(fields[8], 16).ok()?;
            if flags & 1 == 0 {
                return None;
            }
            let metric = u32::from_str_radix(fields[5], 16).ok()?;
            Some((metric, fields[9].to_owned()))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, interface)| interface)
}

fn find_up_interface() -> Option<String> {
    let entries = fs::read_dir(SYS_CLASS_NET).ok()?;
    let mut interfaces = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != "lo" && interface_link_up(name))
        .collect::<Vec<_>>();
    interfaces.sort();
    interfaces.into_iter().next()
}

fn interface_link_up(interface: &str) -> bool {
    let base = interface_path(interface);
    let state = fs::read_to_string(base.join("operstate"))
        .map(|state| state.trim().eq_ignore_ascii_case("up"))
        .unwrap_or(false);
    let carrier = fs::read_to_string(base.join("carrier"))
        .ok()
        .and_then(|value| value.trim().parse::<u8>().ok());
    state && carrier != Some(0)
}

fn read_interface_counters(interface: &str, link_up: bool) -> Option<InterfaceCounters> {
    let statistics = interface_path(interface).join("statistics");
    let read = |name: &str| {
        fs::read_to_string(statistics.join(name))
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
    };
    Some(InterfaceCounters {
        rx_bytes: read("rx_bytes")?,
        tx_bytes: read("tx_bytes")?,
        rx_dropped: read("rx_dropped")?,
        tx_dropped: read("tx_dropped")?,
        rx_errors: read("rx_errors")?,
        tx_errors: read("tx_errors")?,
        carrier_up_count: read_optional_counter(
            &interface_path(interface).join("carrier_up_count"),
        ),
        carrier_down_count: read_optional_counter(
            &interface_path(interface).join("carrier_down_count"),
        ),
        link_up,
    })
}

fn read_optional_counter(path: &std::path::Path) -> u64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn interface_addresses(interface: &str) -> io::Result<(Option<String>, Option<String>)> {
    let mut head = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = IfAddrsGuard(head);
    let mut ipv4_addresses = Vec::new();
    let mut ipv6_addresses = Vec::new();
    let mut current = head;
    while !current.is_null() {
        let entry = unsafe { &*current };
        if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
            let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
            if name == interface {
                let family = unsafe { (*entry.ifa_addr).sa_family as i32 };
                if family == libc::AF_INET {
                    let address = unsafe {
                        let address = &*(entry.ifa_addr.cast::<libc::sockaddr_in>());
                        Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes())
                    };
                    if !address.is_unspecified() && !address.is_loopback() {
                        ipv4_addresses.push(address);
                    }
                } else if family == libc::AF_INET6 {
                    let address = unsafe {
                        let address = &*(entry.ifa_addr.cast::<libc::sockaddr_in6>());
                        Ipv6Addr::from(address.sin6_addr.s6_addr)
                    };
                    if !address.is_unspecified() && !address.is_multicast() {
                        ipv6_addresses.push(address);
                    }
                }
            }
        }
        current = entry.ifa_next;
    }

    ipv4_addresses.sort_by_key(Ipv4Addr::is_link_local);
    ipv6_addresses.sort_by_key(Ipv6Addr::is_unicast_link_local);
    Ok((
        ipv4_addresses.first().map(ToString::to_string),
        ipv6_addresses
            .first()
            .map(|address| format_ipv6_address(*address, interface)),
    ))
}

struct IfAddrsGuard(*mut libc::ifaddrs);

impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        unsafe { libc::freeifaddrs(self.0) };
    }
}

fn format_ipv6_address(address: Ipv6Addr, interface: &str) -> String {
    if address.is_unicast_link_local() {
        format!("{address}%{interface}")
    } else {
        address.to_string()
    }
}

fn link_quality(interface: &str) -> Option<String> {
    let path = interface_path(interface);
    if path.join("wireless").is_dir() {
        let contents = fs::read_to_string(PROC_WIRELESS).ok()?;
        let signal = parse_wireless_signal(&contents, interface)?;
        return Some(format!("Wi-Fi {signal} dBm"));
    }

    let speed = fs::read_to_string(path.join("speed"))
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    (speed > 0).then(|| format!("Ethernet {speed} Mb/s"))
}

fn parse_wireless_signal(contents: &str, interface: &str) -> Option<i32> {
    contents.lines().skip(2).find_map(|line| {
        let (name, stats) = line.split_once(':')?;
        if name.trim() != interface {
            return None;
        }
        stats
            .split_whitespace()
            .nth(2)?
            .trim_end_matches('.')
            .parse::<i32>()
            .ok()
    })
}

fn is_vpn_or_tunnel(interface: &str) -> bool {
    let name = interface.to_ascii_lowercase();
    [
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
        "proton",
        "mullvad",
        "ppp",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
        || interface_path(interface).join("tun_flags").exists()
}

fn interface_path(interface: &str) -> std::path::PathBuf {
    std::path::Path::new(SYS_CLASS_NET).join(interface)
}

fn signal_eventfd(fd: &OwnedFd) {
    let value = 1_u64;
    unsafe {
        libc::write(
            fd.as_raw_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        );
    }
}

/// Retained as a no-op compatibility hook for the application draw coordinator.
pub fn draw_network_overlay() {}

#[cfg(test)]
mod tests {
    use super::{
        bytes_per_second, counter_delta, counter_faults, format_ipv6_address, is_vpn_or_tunnel,
        parse_ipv4_default_route, parse_ipv6_default_route, parse_wireless_signal,
        InterfaceCounters, NetworkFaults,
    };
    use std::net::Ipv6Addr;

    #[test]
    fn selects_the_lowest_metric_up_ipv4_default_route() {
        let routes = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n\
            wlan0 00000000 0100000A 0001 0 0 000A 00000000 0 0 0\n\
            eth0 00000000 0100000A 0003 0 0 0002 00000000 0 0 0\n\
            down0 00000000 0100000A 0000 0 0 0001 00000000 0 0 0\n";
        assert_eq!(parse_ipv4_default_route(routes).as_deref(), Some("eth0"));
    }

    #[test]
    fn selects_only_up_ipv6_default_routes() {
        let routes = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 00000005 00000000 00000000 00000001 eth0\n\
            00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 00000001 00000000 00000000 00000000 down0\n";
        assert_eq!(parse_ipv6_default_route(routes).as_deref(), Some("eth0"));
    }

    #[test]
    fn parses_wireless_signal_by_interface_name() {
        let wireless = "Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE\n\
                       face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22\n\
            wlan0: 0000   70.  -41.  -256  0 0 0 0 0 0\n";
        assert_eq!(parse_wireless_signal(wireless, "wlan0"), Some(-41));
        assert_eq!(parse_wireless_signal(wireless, "wlp2s0"), None);
    }

    #[test]
    fn rates_and_counter_wraps_do_not_overflow() {
        assert_eq!(bytes_per_second(300, 3.0), 100);
        assert_eq!(counter_delta(100, 150), 50);
        assert_eq!(counter_delta(150, 100), 0);
    }

    #[test]
    fn recent_fault_delta_combines_drops_errors_and_carrier_transitions() {
        let previous = InterfaceCounters {
            rx_dropped: 10,
            tx_dropped: 2,
            rx_errors: 1,
            carrier_up_count: 4,
            carrier_down_count: 3,
            link_up: true,
            ..InterfaceCounters::default()
        };
        let current = InterfaceCounters {
            rx_dropped: 12,
            tx_dropped: 5,
            rx_errors: 2,
            carrier_up_count: 5,
            carrier_down_count: 4,
            link_up: false,
            ..InterfaceCounters::default()
        };
        assert_eq!(
            counter_faults(previous, current),
            NetworkFaults {
                dropped_packets: 5,
                errors: 1,
                carrier_flaps: 2,
            }
        );
        assert!(NetworkFaults::default().is_empty());
    }

    #[test]
    fn tunnel_detection_and_ipv6_scope_are_explicit() {
        assert!(is_vpn_or_tunnel("wg0"));
        assert!(is_vpn_or_tunnel("tailscale0"));
        assert!(!is_vpn_or_tunnel("enp4s0"));
        assert_eq!(
            format_ipv6_address("fe80::1".parse::<Ipv6Addr>().unwrap(), "enp4s0"),
            "fe80::1%enp4s0"
        );
    }
}
