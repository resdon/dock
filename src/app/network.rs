//! Lightweight network state sampling for the standalone connection widget.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::Command;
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
const PING_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

/// A point-in-time summary of the interface selected by the system's default route.
///
/// Network values come from Linux procfs and sysfs, with internet latency measured
/// by the system `ping` utility to a Cloudflare anycast endpoint. Missing data is
/// represented by `None` or an offline link; the sampler never guesses link quality
/// or latency.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkSnapshot {
    /// Interface selected by the IPv4 default route, falling back to IPv6.
    pub interface: Option<String>,
    /// Whether the selected interface is up and has a default route.
    pub online: bool,
    /// Whether the selected interface reports carrier and operational state up.
    pub link_up: bool,
    /// Received traffic in bytes per second for the selected interface.
    pub rx_bytes_per_sec: u64,
    /// Transmitted traffic in bytes per second for the selected interface.
    pub tx_bytes_per_sec: u64,
    /// Wi-Fi signal strength or negotiated wired link speed, when available.
    pub quality: Option<String>,
    /// Round-trip time to a Cloudflare anycast endpoint, in microseconds; zero
    /// represents a response reported only as less than one millisecond.
    pub ping_latency_micros: Option<u64>,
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
    previous_ping_interface: Option<String>,
    previous_ping_target: Option<IpAddr>,
    previous_ping_sample: Option<Instant>,
    ping_latency_micros: Option<u64>,
}

impl NetworkSampler {
    fn sample(&mut self) -> NetworkSnapshot {
        let route = default_route();
        let route_interface = route.as_ref().map(|route| route.interface.clone());
        let interface = route_interface.clone().or_else(find_up_interface);
        let Some(interface) = interface else {
            self.previous_interface = None;
            self.previous_counters = None;
            self.previous_sample = None;
            self.previous_ping_interface = None;
            self.previous_ping_target = None;
            self.previous_ping_sample = None;
            self.ping_latency_micros = None;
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

        let online = route_interface.as_deref() == Some(interface.as_str()) && link_up;
        let ping_target = route
            .as_ref()
            .map(|route| internet_ping_target(route.family));
        let ping_latency_micros = self.sample_internet_ping(&interface, ping_target, online, now);
        NetworkSnapshot {
            online,
            link_up,
            rx_bytes_per_sec,
            tx_bytes_per_sec,
            quality: link_quality(&interface),
            ping_latency_micros,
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

    fn sample_internet_ping(
        &mut self,
        interface: &str,
        target: Option<IpAddr>,
        online: bool,
        now: Instant,
    ) -> Option<u64> {
        if !online {
            self.previous_ping_interface = Some(interface.to_owned());
            self.previous_ping_target = target;
            self.previous_ping_sample = None;
            self.ping_latency_micros = None;
            return None;
        }

        let Some(target) = target else {
            self.previous_ping_interface = Some(interface.to_owned());
            self.previous_ping_target = None;
            self.previous_ping_sample = None;
            self.ping_latency_micros = None;
            return None;
        };

        let target_changed = self.previous_ping_interface.as_deref() != Some(interface)
            || self.previous_ping_target != Some(target);
        let due = self
            .previous_ping_sample
            .is_none_or(|sampled| now.saturating_duration_since(sampled) >= PING_SAMPLE_INTERVAL);
        if target_changed || due {
            self.ping_latency_micros = ping_internet(interface, target);
            self.previous_ping_interface = Some(interface.to_owned());
            self.previous_ping_target = Some(target);
            self.previous_ping_sample = Some(Instant::now());
        }
        self.ping_latency_micros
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

fn default_route() -> Option<DefaultRoute> {
    let ipv4 = fs::read_to_string(PROC_IPV4_ROUTES)
        .ok()
        .and_then(|contents| parse_ipv4_route(&contents));
    ipv4.or_else(|| {
        fs::read_to_string(PROC_IPV6_ROUTES)
            .ok()
            .and_then(|contents| parse_ipv6_route(&contents))
    })
}

/// Returns whether the active default-route interface is wireless.
///
/// If there is no default route, the first active non-loopback interface is
/// used. This reads Linux procfs/sysfs and should be called from a worker, not
/// from the Wayland render path.
pub fn active_interface_is_wireless() -> bool {
    let interface = default_route()
        .map(|route| route.interface)
        .or_else(find_up_interface);
    interface.as_deref().is_some_and(|interface| {
        is_wireless_interface_at(std::path::Path::new(SYS_CLASS_NET), interface)
    })
}

/// Returns the current default-route interface and whether its link is online.
///
/// This lightweight query reads Linux procfs/sysfs only; it does not spawn the
/// optional latency probe used by the full network widget. Call it from a worker
/// thread when monitoring connection transitions.
pub fn current_network_status() -> (Option<String>, bool) {
    let Some(route) = default_route() else {
        return (None, false);
    };
    let online = interface_link_up(&route.interface);
    (Some(route.interface), online)
}

fn is_wireless_interface_at(sys_class_net: &std::path::Path, interface: &str) -> bool {
    sys_class_net.join(interface).join("wireless").is_dir()
}

#[cfg(test)]
fn parse_ipv4_default_route(contents: &str) -> Option<String> {
    parse_ipv4_route(contents).map(|route| route.interface)
}

fn parse_ipv4_route(contents: &str) -> Option<DefaultRoute> {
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
            Some((
                metric,
                DefaultRoute {
                    interface: fields[0].to_owned(),
                    family: RouteFamily::Ipv4,
                },
            ))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, route)| route)
}

#[cfg(test)]
fn parse_ipv6_default_route(contents: &str) -> Option<String> {
    parse_ipv6_route(contents).map(|route| route.interface)
}

fn parse_ipv6_route(contents: &str) -> Option<DefaultRoute> {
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
            Some((
                metric,
                DefaultRoute {
                    interface: fields[9].to_owned(),
                    family: RouteFamily::Ipv6,
                },
            ))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, route)| route)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DefaultRoute {
    interface: String,
    family: RouteFamily,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteFamily {
    Ipv4,
    Ipv6,
}

fn internet_ping_target(family: RouteFamily) -> IpAddr {
    match family {
        RouteFamily::Ipv4 => IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        RouteFamily::Ipv6 => IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
    }
}

fn ping_internet(interface: &str, target: IpAddr) -> Option<u64> {
    let output = Command::new("ping")
        .args(["-n", "-c", "1", "-W", "1", "-I", interface])
        .arg(target.to_string())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_ping_latency_micros(&String::from_utf8_lossy(&output.stdout))
}

fn parse_ping_latency_micros(output: &str) -> Option<u64> {
    let (latency, is_upper_bound) = output.split_whitespace().find_map(|token| {
        token
            .strip_prefix("time=")
            .map(|latency| (latency, false))
            .or_else(|| token.strip_prefix("time<").map(|latency| (latency, true)))
    })?;
    let latency_ms = latency.parse::<f64>().ok()?;
    if is_upper_bound {
        return Some(0);
    }
    (latency_ms.is_finite() && latency_ms >= 0.0).then(|| (latency_ms * 1000.0).round() as u64)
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
        .map(|state| state.trim().to_owned())
        .unwrap_or_default();
    let carrier = fs::read_to_string(base.join("carrier"))
        .ok()
        .and_then(|value| value.trim().parse::<u8>().ok());
    interface_operational_state(&state, carrier)
}

fn interface_operational_state(operstate: &str, carrier: Option<u8>) -> bool {
    match (operstate.trim().to_ascii_lowercase().as_str(), carrier) {
        ("up", Some(0)) => false,
        ("up", _) | ("unknown", Some(1)) => true,
        _ => false,
    }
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

fn link_quality(interface: &str) -> Option<String> {
    let path = interface_path(interface);
    if is_wireless_interface_at(std::path::Path::new(SYS_CLASS_NET), interface) {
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
        bytes_per_second, counter_delta, counter_faults, interface_operational_state,
        internet_ping_target, is_vpn_or_tunnel, is_wireless_interface_at, parse_ipv4_default_route,
        parse_ipv6_default_route, parse_ping_latency_micros, parse_wireless_signal,
        InterfaceCounters, NetworkFaults, RouteFamily,
    };
    use std::net::IpAddr;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn carrier_marks_unknown_operstate_as_up() {
        assert!(interface_operational_state("unknown", Some(1)));
        assert!(interface_operational_state("up", Some(1)));
        assert!(!interface_operational_state("unknown", Some(0)));
        assert!(!interface_operational_state("down", Some(1)));
    }

    #[test]
    fn wireless_detection_uses_the_sysfs_wireless_marker() {
        let sys_class_net = std::env::temp_dir().join(format!(
            "dock-network-interface-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wireless_interface = sys_class_net.join("wlan0").join("wireless");
        let wired_interface = sys_class_net.join("eth0");
        std::fs::create_dir_all(&wireless_interface).unwrap();
        std::fs::create_dir_all(&wired_interface).unwrap();

        assert!(is_wireless_interface_at(&sys_class_net, "wlan0"));
        assert!(!is_wireless_interface_at(&sys_class_net, "eth0"));

        std::fs::remove_dir_all(sys_class_net).unwrap();
    }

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
    fn selects_internet_anycast_target_for_default_route_family() {
        assert_eq!(
            internet_ping_target(RouteFamily::Ipv4),
            "1.1.1.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            internet_ping_target(RouteFamily::Ipv6),
            "2606:4700:4700::1111".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn parses_ping_latency_in_microseconds() {
        let output = "64 bytes from 1.1.1.1: icmp_seq=1 ttl=64 time=0.125 ms";
        assert_eq!(parse_ping_latency_micros(output), Some(125));
        assert_eq!(
            parse_ping_latency_micros("64 bytes from 10.0.0.1: icmp_seq=1 ttl=64 time<1 ms"),
            Some(0)
        );
        assert_eq!(
            parse_ping_latency_micros("1 packets transmitted, 0 received"),
            None
        );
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
    fn tunnel_detection_is_explicit() {
        assert!(is_vpn_or_tunnel("wg0"));
        assert!(is_vpn_or_tunnel("tailscale0"));
        assert!(!is_vpn_or_tunnel("enp4s0"));
    }
}
