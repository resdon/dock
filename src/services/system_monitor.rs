//! Low-frequency Linux process and host resource sampling for the monitor widget.
//!
//! Process data comes from `sysinfo` and `/proc`; host counters use procfs and
//! sysfs. NVIDIA per-process and host GPU data are optional `nvidia-smi`
//! measurements. Per-process network throughput is sampled from optional
//! `nethogs` trace output; unavailable capture remains distinct from idle traffic.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
use walkdir::WalkDir;

/// Default interval between process and system snapshots.
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Aggregated measurements for a running desktop application.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MonitoredApplication {
    /// Stable grouping key from the application's desktop-entry ID.
    pub id: String,
    /// Display name from the installed desktop entry.
    pub name: String,
    /// Number of sampled application and child processes represented by this row.
    pub process_count: usize,
    /// Process-leader PIDs currently attributed to this application.
    pub process_ids: Vec<u32>,
    /// Sum of member process CPU utilization; may exceed 100% across CPU cores.
    pub cpu_percent: f32,
    /// Complete sum of member process proportional resident memory (PSS), in bytes.
    /// `None` means PSS was incomplete or the total exceeded physical host RAM.
    pub ram_bytes: Option<u64>,
    /// Sum of reported member NVIDIA GPU utilization values.
    pub gpu_percent: Option<f32>,
    /// Sum of reported member NVIDIA framebuffer memory in bytes.
    pub vram_bytes: Option<u64>,
    /// Sum of member process disk read throughput in bytes per second.
    pub disk_read_bytes_per_sec: u64,
    /// Sum of member process disk write throughput in bytes per second.
    pub disk_write_bytes_per_sec: u64,
    /// Sum of member received throughput from a fresh `nethogs` sample, in bytes per second.
    pub network_rx_bytes_per_sec: Option<u64>,
    /// Sum of member sent throughput from a fresh `nethogs` sample, in bytes per second.
    pub network_tx_bytes_per_sec: Option<u64>,
}

/// Host totals shown in the monitor footer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostResourceMetrics {
    /// Host CPU utilization in the inclusive 0–100 percent range.
    pub cpu_percent: Option<f32>,
    /// RAM currently used by the host in bytes.
    pub ram_used_bytes: Option<u64>,
    /// Total host RAM in bytes.
    pub ram_total_bytes: Option<u64>,
    /// Average GPU utilization across detected NVIDIA devices, or AMD fallback.
    pub gpu_percent: Option<f32>,
    /// Total used GPU memory across detected devices, when available.
    pub vram_used_bytes: Option<u64>,
    /// Total GPU memory across detected devices, when available.
    pub vram_total_bytes: Option<u64>,
    /// Highest detected CPU/package temperature in Celsius.
    pub max_cpu_temp_c: Option<f32>,
    /// Highest detected GPU temperature in Celsius.
    pub max_gpu_temp_c: Option<f32>,
    /// Host disk read throughput in bytes per second.
    pub disk_read_bytes_per_sec: u64,
    /// Host disk write throughput in bytes per second.
    pub disk_write_bytes_per_sec: u64,
    /// Host network receive throughput in bytes per second, excluding loopback.
    pub network_rx_bytes_per_sec: u64,
    /// Host network transmit throughput in bytes per second, excluding loopback.
    pub network_tx_bytes_per_sec: u64,
}

/// One bounded-in-time view of host resources and running desktop applications.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemMonitorSnapshot {
    /// Host-wide summary values.
    pub host: HostResourceMetrics,
    /// Number of sampled processes belonging to recognized desktop applications.
    pub total_processes: usize,
    /// Running desktop applications, ordered by aggregated PSS when available.
    pub applications: Vec<MonitoredApplication>,
}

/// Starts a worker that samples process and host resource data periodically.
///
/// The UI should supply a bounded channel with capacity one and an eventfd. The
/// worker replaces no queued snapshot; if the channel is full, that interval is
/// skipped and the following sample is attempted normally. The requested
/// interval is clamped to at least 250 ms.
///
/// # Threading
/// All procfs/sysfs reads and optional NVIDIA utility calls run on the worker.
/// Renderer and Wayland resources remain owned by the caller's UI thread.
pub fn spawn_system_monitor(
    sender: SyncSender<SystemMonitorSnapshot>,
    notify_fd: Arc<OwnedFd>,
    interval: Duration,
) -> io::Result<SystemMonitorHandle> {
    let interval = interval.max(Duration::from_millis(250));
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let worker = thread::Builder::new()
        .name("system-monitor-widget".to_owned())
        .spawn(move || {
            let process_refresh = ProcessRefreshKind::nothing().with_cpu();
            let mut system = match System::new_with_specifics(
                RefreshKind::nothing().with_processes(process_refresh),
            ) {
                Ok(system) => system,
                Err(error) => {
                    tracing::warn!(%error, "Could not initialize process monitor");
                    return;
                }
            };

            let mut process_io = HashMap::new();
            let mut nethogs = match NethogsSampler::start() {
                Ok(sampler) => Some(sampler),
                Err(error) => {
                    tracing::debug!(%error, "Per-process network metrics are unavailable");
                    None
                }
            };
            let desktop_applications = DesktopApplicationCatalog::discover();
            let mut previous_host = read_host_counters();
            let mut previous_sample = Instant::now();
            let mut next_sample = previous_sample + interval;
            while !worker_stop.load(Ordering::Acquire) {
                system.refresh_processes_specifics(ProcessesToUpdate::All, true, process_refresh);

                let now = Instant::now();
                let elapsed = now.saturating_duration_since(previous_sample);
                let current_host = read_host_counters();
                let gpu_processes = read_nvidia_process_metrics();
                let host = host_metrics(
                    &previous_host,
                    &current_host,
                    elapsed,
                    read_nvidia_gpu_metrics(),
                    read_amd_gpu_metrics(),
                    read_temperature_metrics(),
                );
                if nethogs
                    .as_mut()
                    .is_some_and(|sampler| !sampler.is_running())
                {
                    tracing::debug!("nethogs exited; per-process network metrics are unavailable");
                    nethogs = None;
                }
                let network_snapshot = nethogs
                    .as_ref()
                    .and_then(|sampler| sampler.latest_snapshot(now));
                let (applications, total_processes) = process_snapshot(
                    &system,
                    &mut process_io,
                    &gpu_processes,
                    &desktop_applications,
                    now,
                    host.ram_total_bytes,
                    network_snapshot.as_deref(),
                );
                let snapshot = SystemMonitorSnapshot {
                    host,
                    total_processes,
                    applications,
                };

                match sender.try_send(snapshot) {
                    Ok(()) => signal_eventfd(&notify_fd),
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }

                previous_host = current_host;
                previous_sample = now;
                let wait = next_sample.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    next_sample = Instant::now();
                } else {
                    thread::park_timeout(wait);
                }
                next_sample += interval;
            }
        })?;

    Ok(SystemMonitorHandle {
        stop,
        worker: Some(worker),
    })
}

/// Owns the system sampler and requests its shutdown when dropped.
pub struct SystemMonitorHandle {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for SystemMonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            // GPU driver or filesystem calls are allowed to finish asynchronously.
            drop(worker);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct HostCounters {
    cpu: Option<CpuCounters>,
    memory: Option<(u64, u64)>,
    disk_sectors: Option<(u64, u64)>,
    network_bytes: Option<(u64, u64)>,
}

const NETHOGS_STALE_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProcessNetworkRates {
    received_bytes_per_sec: u64,
    sent_bytes_per_sec: u64,
}

#[derive(Clone, Debug)]
struct NetworkRateSnapshot {
    sampled_at: Instant,
    rates_by_pid: HashMap<u32, ProcessNetworkRates>,
}

struct NethogsSampler {
    child: Child,
    reader: Option<JoinHandle<()>>,
    latest_snapshot: Arc<RwLock<Option<Arc<NetworkRateSnapshot>>>>,
    available: Arc<AtomicBool>,
}

impl NethogsSampler {
    fn start() -> io::Result<Self> {
        let mut child = Command::new("nethogs")
            .args(["-t", "-d", "1", "-C"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "nethogs did not provide trace output",
            ));
        };

        let latest_snapshot = Arc::new(RwLock::new(None));
        let available = Arc::new(AtomicBool::new(false));
        let reader_snapshot = Arc::clone(&latest_snapshot);
        let reader_available = Arc::clone(&available);
        let reader = match thread::Builder::new()
            .name("system-monitor-network".to_owned())
            .spawn(move || {
                read_nethogs_snapshots(BufReader::new(stdout), reader_snapshot, reader_available);
            }) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };

        Ok(Self {
            child,
            reader: Some(reader),
            latest_snapshot,
            available,
        })
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn latest_snapshot(&self, now: Instant) -> Option<Arc<NetworkRateSnapshot>> {
        if !self.available.load(Ordering::Acquire) {
            return None;
        }
        self.latest_snapshot
            .read()
            .as_ref()
            .filter(|snapshot| {
                now.saturating_duration_since(snapshot.sampled_at) <= NETHOGS_STALE_AFTER
            })
            .cloned()
    }
}

impl Drop for NethogsSampler {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn read_nethogs_snapshots<R: BufRead>(
    reader: R,
    latest_snapshot: Arc<RwLock<Option<Arc<NetworkRateSnapshot>>>>,
    available: Arc<AtomicBool>,
) {
    let mut rates_by_pid = HashMap::new();
    let mut in_snapshot = false;

    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim() == "Refreshing:" {
            if in_snapshot {
                publish_nethogs_snapshot(&mut rates_by_pid, &latest_snapshot, &available);
            }
            in_snapshot = true;
            continue;
        }
        if !in_snapshot {
            continue;
        }
        if let Some((pid, rates)) = parse_nethogs_row(&line) {
            rates_by_pid
                .entry(pid)
                .and_modify(|total: &mut ProcessNetworkRates| {
                    total.received_bytes_per_sec = total
                        .received_bytes_per_sec
                        .saturating_add(rates.received_bytes_per_sec);
                    total.sent_bytes_per_sec = total
                        .sent_bytes_per_sec
                        .saturating_add(rates.sent_bytes_per_sec);
                })
                .or_insert(rates);
        }
    }

    if in_snapshot {
        publish_nethogs_snapshot(&mut rates_by_pid, &latest_snapshot, &available);
    }
    available.store(false, Ordering::Release);
}

fn publish_nethogs_snapshot(
    rates_by_pid: &mut HashMap<u32, ProcessNetworkRates>,
    latest_snapshot: &RwLock<Option<Arc<NetworkRateSnapshot>>>,
    available: &AtomicBool,
) {
    let snapshot = NetworkRateSnapshot {
        sampled_at: Instant::now(),
        rates_by_pid: std::mem::take(rates_by_pid),
    };
    *latest_snapshot.write() = Some(Arc::new(snapshot));
    available.store(true, Ordering::Release);
}

fn parse_nethogs_row(line: &str) -> Option<(u32, ProcessNetworkRates)> {
    let fields = line.split_whitespace().collect::<Vec<_>>();
    if fields.len() < 3 {
        return None;
    }
    let sent_bytes_per_sec = parse_nethogs_rate(fields[fields.len() - 2])?;
    let received_bytes_per_sec = parse_nethogs_rate(fields[fields.len() - 1])?;
    let identity = fields[..fields.len() - 2].join(" ");
    let mut identity_parts = identity.rsplit('/');
    identity_parts.next()?;
    let pid = identity_parts.next()?.parse::<u32>().ok()?;
    if pid == 0 || identity_parts.next().is_none() {
        return None;
    }

    Some((
        pid,
        ProcessNetworkRates {
            received_bytes_per_sec,
            sent_bytes_per_sec,
        },
    ))
}

fn parse_nethogs_rate(rate_kib_per_sec: &str) -> Option<u64> {
    let kib_per_sec = rate_kib_per_sec.parse::<f64>().ok()?;
    let bytes_per_sec = kib_per_sec * 1024.0;
    (bytes_per_sec.is_finite() && bytes_per_sec >= 0.0 && bytes_per_sec < u64::MAX as f64)
        .then(|| bytes_per_sec.round() as u64)
}

fn process_network_rates(
    pid: u32,
    snapshot: Option<&NetworkRateSnapshot>,
    now: Instant,
) -> (Option<u64>, Option<u64>) {
    let Some(snapshot) = snapshot.filter(|snapshot| {
        now.saturating_duration_since(snapshot.sampled_at) <= NETHOGS_STALE_AFTER
    }) else {
        return (None, None);
    };
    let rates = snapshot.rates_by_pid.get(&pid).copied().unwrap_or_default();
    (
        Some(rates.received_bytes_per_sec),
        Some(rates.sent_bytes_per_sec),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CpuCounters {
    total: u64,
    idle: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct GpuDeviceMetrics {
    gpu_percent: Option<f32>,
    vram_used_bytes: Option<u64>,
    vram_total_bytes: Option<u64>,
    temperature_c: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ProcessGpuMetrics {
    gpu_percent: Option<f32>,
    vram_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ApplicationIdentity {
    id: String,
    name: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum ProcessGroupKey {
    SystemdUnit(String),
}

/// Visible XDG desktop entries used to identify user-facing app process trees.
#[derive(Default)]
struct DesktopApplicationCatalog {
    by_executable: HashMap<String, ApplicationIdentity>,
    by_flatpak_id: HashMap<String, ApplicationIdentity>,
}

impl DesktopApplicationCatalog {
    fn discover() -> Self {
        let mut roots = Vec::new();
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
        {
            roots.push(data_home.join("applications"));
        } else if let Some(home) = std::env::var_os("HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
        {
            roots.push(home.join(".local/share/applications"));
        }

        let data_dirs = std::env::var_os("XDG_DATA_DIRS")
            .map(|dirs| {
                std::env::split_paths(&dirs)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                ["/usr/local/share", "/usr/share"]
                    .into_iter()
                    .map(PathBuf::from)
                    .collect()
            });
        roots.extend(data_dirs.into_iter().map(|dir| dir.join("applications")));

        let mut catalog = Self::default();
        let mut seen_desktop_ids = HashSet::new();
        for root in roots {
            let mut entries = WalkDir::new(&root)
                .sort_by_file_name()
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.file_type().is_file()
                        && entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "desktop")
                })
                .filter_map(|entry| {
                    let relative = entry.path().strip_prefix(&root).ok()?;
                    let desktop_id = relative
                        .to_string_lossy()
                        .replace(std::path::MAIN_SEPARATOR, "-");
                    Some((desktop_id, entry.into_path()))
                })
                .collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(&right.0));

            for (desktop_id, path) in entries {
                if !seen_desktop_ids.insert(desktop_id.clone()) {
                    continue;
                }
                let Ok(contents) = fs::read_to_string(path) else {
                    continue;
                };
                let Some((application, matcher)) =
                    parse_desktop_application(&desktop_id, &contents)
                else {
                    continue;
                };
                catalog.insert(application, matcher);
            }
        }
        catalog
    }

    #[cfg(test)]
    fn from_entries(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut catalog = Self::default();
        for (desktop_id, contents) in entries {
            if let Some((application, matcher)) = parse_desktop_application(&desktop_id, &contents)
            {
                catalog.insert(application, matcher);
            }
        }
        catalog
    }

    fn insert(&mut self, application: ApplicationIdentity, matcher: DesktopLaunchMatcher) {
        match matcher {
            DesktopLaunchMatcher::Executable(name) => {
                match self.by_executable.entry(name.clone()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(application);
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        if desktop_id_matches_executable(&application.id, &name)
                            && !desktop_id_matches_executable(&entry.get().id, &name)
                        {
                            entry.insert(application);
                        }
                    }
                }
            }
            DesktopLaunchMatcher::FlatpakId(id) => {
                self.by_flatpak_id.entry(id).or_insert(application);
            }
        }
    }

    fn match_process(
        &self,
        executable: Option<&Path>,
        process_name: &str,
        command: &[OsString],
    ) -> Option<&ApplicationIdentity> {
        let executable_name = executable
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().to_lowercase())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| process_name.trim().to_lowercase());
        if let Some(application) = self.by_executable.get(&executable_name) {
            return Some(application);
        }
        if let Some(application) = executable_name
            .strip_suffix("-gui")
            .and_then(|name| self.by_executable.get(name))
        {
            return Some(application);
        }

        command.iter().find_map(|argument| {
            self.by_flatpak_id
                .get(&argument.to_string_lossy().to_lowercase())
        })
    }

    fn has_flatpak_apps(&self) -> bool {
        !self.by_flatpak_id.is_empty()
    }
}

enum DesktopLaunchMatcher {
    Executable(String),
    FlatpakId(String),
}

fn desktop_id_matches_executable(desktop_id: &str, executable: &str) -> bool {
    desktop_id
        .strip_suffix(".desktop")
        .is_some_and(|desktop_id| desktop_id.eq_ignore_ascii_case(executable))
}

fn parse_desktop_application(
    desktop_id: &str,
    contents: &str,
) -> Option<(ApplicationIdentity, DesktopLaunchMatcher)> {
    let mut in_desktop_entry = false;
    let (mut entry_type, mut name, mut exec) = (None, None, None);
    let (mut hidden, mut no_display) = (false, false);

    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = &line[1..line.len() - 1] == "Desktop Entry";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Type" => entry_type = Some(value),
            "Name" => name = Some(value),
            "Exec" => exec = Some(value),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != Some("Application") || hidden || no_display {
        return None;
    }
    let name = name?.trim();
    if name.is_empty() {
        return None;
    }
    let matcher = desktop_exec_matcher(exec?)?;
    Some((
        ApplicationIdentity {
            id: desktop_id.to_owned(),
            name: name.to_owned(),
        },
        matcher,
    ))
}

fn desktop_exec_matcher(exec: &str) -> Option<DesktopLaunchMatcher> {
    let tokens = tokenize_desktop_exec(exec);
    let mut command_index = 0;
    while let Some(command) = tokens.get(command_index) {
        let executable = Path::new(command)
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())?;
        if executable == "env" {
            command_index += 1;
            while let Some(argument) = tokens.get(command_index) {
                if argument.starts_with('-') || argument.contains('=') {
                    command_index += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if executable == "flatpak" {
            let run_index = tokens.iter().position(|token| token == "run")?;
            let app_id = tokens
                .iter()
                .skip(run_index + 1)
                .filter(|token| !token.starts_with('-') && !token.starts_with('%'))
                .last()?
                .to_lowercase();
            return Some(DesktopLaunchMatcher::FlatpakId(app_id));
        }
        if is_generic_launcher(&executable) {
            return None;
        }
        return Some(DesktopLaunchMatcher::Executable(executable));
    }
    None
}

fn tokenize_desktop_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;

    for character in exec.chars() {
        if escaped {
            token.push(match character {
                's' => ' ',
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
            escaped = false;
            started = true;
            continue;
        }
        if character == '\\' {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(quote_character) = quote {
            if character == quote_character {
                quote = None;
            } else {
                token.push(character);
            }
            started = true;
            continue;
        }
        match character {
            '"' | '\'' => {
                quote = Some(character);
                started = true;
            }
            ' ' | '\t' | '\n' => {
                if started {
                    tokens.push(std::mem::take(&mut token));
                    started = false;
                }
            }
            other => {
                token.push(other);
                started = true;
            }
        }
    }
    if escaped {
        token.push('\\');
    }
    if started {
        tokens.push(token);
    }
    tokens
}

fn is_generic_launcher(executable: &str) -> bool {
    matches!(
        executable,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "nohup"
            | "gtk-launch"
            | "bwrap"
            | "python"
            | "python2"
            | "python3"
            | "perl"
            | "ruby"
            | "java"
            | "wine"
    )
}

fn resolve_application_identity<'a>(
    pid: u32,
    parents: &HashMap<u32, Option<u32>>,
    direct_applications: &'a HashMap<u32, ApplicationIdentity>,
) -> Option<&'a ApplicationIdentity> {
    let mut current = Some(pid);
    for _ in 0..64 {
        let process_id = current?;
        if let Some(application) = direct_applications.get(&process_id) {
            return Some(application);
        }
        current = parents.get(&process_id).copied().flatten();
    }
    None
}

fn process_snapshot(
    system: &System,
    previous_io: &mut HashMap<u32, (u64, u64, Instant)>,
    gpu_processes: &HashMap<u32, ProcessGpuMetrics>,
    desktop_applications: &DesktopApplicationCatalog,
    now: Instant,
    host_ram_total_bytes: Option<u64>,
    network_snapshot: Option<&NetworkRateSnapshot>,
) -> (Vec<MonitoredApplication>, usize) {
    let mut processes = Vec::with_capacity(system.processes().len());
    let mut current_pids = HashSet::with_capacity(system.processes().len());
    let mut process_leaders = HashSet::with_capacity(system.processes().len());
    let mut parents = HashMap::with_capacity(system.processes().len());
    let mut direct_applications = HashMap::new();
    let mut group_applications = HashMap::new();
    let monitor_pid = std::process::id();

    for (pid, process) in system.processes() {
        let process_id = pid.as_u32();
        if is_thread_entry(process_id, process) {
            continue;
        }
        process_leaders.insert(process_id);
        parents.insert(process_id, process.parent().map(|parent| parent.as_u32()));
    }

    for (pid, process) in system.processes() {
        let process_id = pid.as_u32();
        if !process_leaders.contains(&process_id)
            || is_monitor_process_or_descendant(process_id, monitor_pid, &parents)
        {
            continue;
        }
        let process_name = process.name().to_string_lossy();
        if !is_infrastructure_process(process.exe(), &process_name) {
            let command = if desktop_applications.has_flatpak_apps()
                && is_flatpak_launcher(process.exe(), &process_name)
            {
                read_process_command_arguments(process_id)
            } else {
                Vec::new()
            };
            if let Some(application) =
                desktop_applications.match_process(process.exe(), &process_name, &command)
            {
                direct_applications.insert(process_id, application.clone());
                if let Some(group_key) = read_process_group_key(process_id) {
                    associate_group_application(&mut group_applications, group_key, &application);
                }
            }
        }
    }

    for (pid, process) in system.processes() {
        let pid = pid.as_u32();
        if !process_leaders.contains(&pid)
            || is_monitor_process_or_descendant(pid, monitor_pid, &parents)
        {
            continue;
        }
        let process_name = process.name().to_string_lossy();
        let executable = process.exe();
        if is_infrastructure_process(executable, &process_name) {
            continue;
        }
        let application = resolve_application_identity(pid, &parents, &direct_applications)
            .or_else(|| {
                let group_key = read_process_group_key(pid)?;
                resolve_group_application(&group_key, &group_applications)
            });
        let Some(application) = application else {
            continue;
        };

        let (disk_read_bytes_per_sec, disk_write_bytes_per_sec) =
            process_io_rates(pid, previous_io, now);
        let (network_rx_bytes_per_sec, network_tx_bytes_per_sec) =
            process_network_rates(pid, network_snapshot, now);
        let gpu = gpu_processes.get(&pid).copied().unwrap_or_default();
        let ram_bytes = match read_process_pss_bytes(pid) {
            ProcessPssRead::Available(pss_bytes) => Some(pss_bytes),
            ProcessPssRead::Unavailable => None,
            ProcessPssRead::Exited => {
                if monitor_debug_enabled() {
                    eprintln!("[MONITOR-DEBUG] process exited before PSS sampling pid={pid}");
                }
                continue;
            }
        };
        current_pids.insert(pid);
        if monitor_debug_enabled() {
            eprintln!(
                "[MONITOR-DEBUG] process app_id={} pid={} name={:?} pss_bytes={:?}",
                application.id, pid, process_name, ram_bytes
            );
        }
        processes.push(ProcessSample {
            pid,
            application_id: application.id.clone(),
            name: application.name.clone(),
            cpu_percent: process.cpu_usage().max(0.0),
            ram_bytes,
            gpu_percent: gpu.gpu_percent,
            vram_bytes: gpu.vram_bytes,
            disk_read_bytes_per_sec,
            disk_write_bytes_per_sec,
            network_rx_bytes_per_sec,
            network_tx_bytes_per_sec,
        });
    }

    previous_io.retain(|pid, _| current_pids.contains(pid));
    let total_processes = processes.len();
    (
        group_processes_with_ram_limit(processes, host_ram_total_bytes),
        total_processes,
    )
}

fn is_monitor_process_or_descendant(
    pid: u32,
    monitor_pid: u32,
    parents: &HashMap<u32, Option<u32>>,
) -> bool {
    let mut current = Some(pid);
    for _ in 0..64 {
        let Some(process_id) = current else {
            return false;
        };
        if process_id == monitor_pid {
            return true;
        }
        current = parents.get(&process_id).copied().flatten();
    }
    false
}

fn is_thread_entry(pid: u32, process: &sysinfo::Process) -> bool {
    process.thread_kind().is_some() || is_thread_group_member(pid, read_process_tgid(pid))
}

fn is_thread_group_member(pid: u32, thread_group_id: Option<u32>) -> bool {
    thread_group_id.is_some_and(|thread_group_id| thread_group_id != pid)
}

fn read_process_tgid(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse_process_tgid(&status)
}

fn parse_process_tgid(status: &str) -> Option<u32> {
    status.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        (field == "Tgid")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

fn is_flatpak_launcher(executable: Option<&Path>, process_name: &str) -> bool {
    executable
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().eq_ignore_ascii_case("flatpak"))
        .unwrap_or_else(|| process_name.trim().eq_ignore_ascii_case("flatpak"))
}

fn read_process_command_arguments(pid: u32) -> Vec<OsString> {
    let Ok(command_line) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return Vec::new();
    };
    command_line
        .split(|byte| *byte == 0)
        .filter(|argument| !argument.is_empty())
        .map(|argument| OsString::from_vec(argument.to_vec()))
        .collect()
}

fn read_process_group_key(pid: u32) -> Option<ProcessGroupKey> {
    let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    process_group_key(Some(&cgroup))
}

fn process_group_key(cgroup: Option<&str>) -> Option<ProcessGroupKey> {
    let unit = cgroup.and_then(extract_application_systemd_unit)?;
    Some(ProcessGroupKey::SystemdUnit(unit.to_owned()))
}

fn extract_application_systemd_unit(cgroups: &str) -> Option<&str> {
    cgroups
        .lines()
        .filter_map(|line| line.rsplit_once(':').map(|(_, path)| path))
        .flat_map(|path| path.split('/').rev())
        .find(|component| is_application_systemd_unit(component))
}

fn is_application_systemd_unit(component: &str) -> bool {
    if let Some(name) = component.strip_suffix(".scope") {
        return name.starts_with("app-") || name.starts_with("snap.");
    }

    component
        .strip_suffix(".service")
        .is_some_and(|name| !name.is_empty() && !name.starts_with("user@"))
}

fn associate_group_application(
    applications: &mut HashMap<ProcessGroupKey, Option<ApplicationIdentity>>,
    key: ProcessGroupKey,
    application: &ApplicationIdentity,
) {
    if let Some(existing) = applications.get_mut(&key) {
        if existing.as_ref() != Some(application) {
            *existing = None;
        }
    } else {
        applications.insert(key, Some(application.clone()));
    }
}

fn resolve_group_application<'a>(
    key: &ProcessGroupKey,
    applications: &'a HashMap<ProcessGroupKey, Option<ApplicationIdentity>>,
) -> Option<&'a ApplicationIdentity> {
    applications.get(key)?.as_ref()
}

#[derive(Clone, Debug)]
struct ProcessSample {
    pid: u32,
    application_id: String,
    name: String,
    cpu_percent: f32,
    ram_bytes: Option<u64>,
    gpu_percent: Option<f32>,
    vram_bytes: Option<u64>,
    disk_read_bytes_per_sec: u64,
    disk_write_bytes_per_sec: u64,
    network_rx_bytes_per_sec: Option<u64>,
    network_tx_bytes_per_sec: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessPssRead {
    Available(u64),
    Exited,
    Unavailable,
}

fn is_infrastructure_process(executable: Option<&Path>, process_name: &str) -> bool {
    let executable_name = executable
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy());
    let name = executable_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| process_name.trim());
    let is = |candidate: &str| name.eq_ignore_ascii_case(candidate);
    let starts_with = |prefix: &str| {
        name.get(..prefix.len())
            .is_some_and(|part| part.eq_ignore_ascii_case(prefix))
    };

    if [
        "labwc",
        "sway",
        "kwin_wayland",
        "weston",
        "wayfire",
        "river",
        "hyprland",
        "niri",
        "cage",
        "xwayland",
    ]
    .into_iter()
    .any(is)
        || [
            "xdg-desktop-portal-wlr",
            "xdg-desktop-portal-hyprland",
            "xdg-desktop-portal-kde",
            "xdg-desktop-portal-gnome",
        ]
        .into_iter()
        .any(is)
    {
        return true;
    }

    if [
        "pipewire",
        "pipewire-pulse",
        "pipewire-media-session",
        "wireplumber",
        "pulseaudio",
        "jackd",
        "jackdbus",
    ]
    .into_iter()
    .any(is)
        || starts_with("pipewire-")
    {
        return true;
    }

    if is("systemd")
        || starts_with("systemd-")
        || [
            "init",
            "dbus-daemon",
            "dbus-broker",
            "dbus-broker-launch",
            "polkitd",
            "udisksd",
            "upowerd",
            "networkmanager",
            "modemmanager",
            "avahi-daemon",
            "rtkit-daemon",
            "accounts-daemon",
            "bluetoothd",
            "wpa_supplicant",
            "chronyd",
            "crond",
            "agetty",
            "login",
            "sshd",
            "cupsd",
            "kthreadd",
            "kswapd",
            "kcompactd",
        ]
        .into_iter()
        .any(is)
        || [
            "kworker",
            "ksoftirqd/",
            "migration/",
            "rcu",
            "watchdog/",
            "cpuhp/",
            "jbd2/",
            "irq/",
        ]
        .into_iter()
        .any(starts_with)
    {
        return true;
    }

    false
}

fn group_processes(processes: Vec<ProcessSample>) -> Vec<MonitoredApplication> {
    let mut applications = HashMap::<String, MonitoredApplication>::with_capacity(processes.len());
    for process in processes {
        let application_id = process.application_id.clone();
        let name = process.name.clone();
        let application = applications
            .entry(application_id.clone())
            .or_insert_with(|| MonitoredApplication {
                id: application_id,
                name: name.clone(),
                ..MonitoredApplication::default()
            });
        if name < application.name {
            application.name = name;
        }
        application.process_count += 1;
        if process.pid > 0 {
            application.process_ids.push(process.pid);
        }
        application.cpu_percent += process.cpu_percent;
        application.ram_bytes = if application.process_count == 1 {
            process.ram_bytes
        } else {
            application
                .ram_bytes
                .zip(process.ram_bytes)
                .map(|(total, pss)| total.saturating_add(pss))
        };
        add_optional_f32(&mut application.gpu_percent, process.gpu_percent);
        add_optional_u64(&mut application.vram_bytes, process.vram_bytes);
        application.disk_read_bytes_per_sec = application
            .disk_read_bytes_per_sec
            .saturating_add(process.disk_read_bytes_per_sec);
        application.disk_write_bytes_per_sec = application
            .disk_write_bytes_per_sec
            .saturating_add(process.disk_write_bytes_per_sec);
        add_optional_u64(
            &mut application.network_rx_bytes_per_sec,
            process.network_rx_bytes_per_sec,
        );
        add_optional_u64(
            &mut application.network_tx_bytes_per_sec,
            process.network_tx_bytes_per_sec,
        );
    }

    let mut applications = applications.into_values().collect::<Vec<_>>();
    for application in &mut applications {
        application.process_ids.sort_unstable();
        application.process_ids.dedup();
    }
    sort_applications_by_ram(&mut applications);
    applications
}

fn group_processes_with_ram_limit(
    processes: Vec<ProcessSample>,
    host_ram_total_bytes: Option<u64>,
) -> Vec<MonitoredApplication> {
    let mut applications = group_processes(processes);
    let Some(host_ram_total_bytes) = host_ram_total_bytes else {
        return applications;
    };

    for application in &mut applications {
        if let Some(pss_bytes) = application
            .ram_bytes
            .filter(|&pss| pss > host_ram_total_bytes)
        {
            if monitor_debug_enabled() {
                eprintln!(
                    "[MONITOR-DEBUG] impossible app PSS app_id={} pss_bytes={} host_ram_total_bytes={}",
                    application.id, pss_bytes, host_ram_total_bytes
                );
            }
            application.ram_bytes = None;
        }
    }
    sort_applications_by_ram(&mut applications);
    applications
}

fn sort_applications_by_ram(applications: &mut [MonitoredApplication]) {
    applications.sort_by(|left, right| {
        right
            .ram_bytes
            .cmp(&left.ram_bytes)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn monitor_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("DOCK_MONITOR_DEBUG").is_some())
}

fn add_optional_f32(total: &mut Option<f32>, value: Option<f32>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or_default() + value);
    }
}

fn add_optional_u64(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or_default().saturating_add(value));
    }
}

fn process_io_rates(
    pid: u32,
    previous: &mut HashMap<u32, (u64, u64, Instant)>,
    now: Instant,
) -> (u64, u64) {
    let Some((read_bytes, write_bytes)) = read_process_io(pid) else {
        previous.remove(&pid);
        return (0, 0);
    };
    let rates = previous
        .insert(pid, (read_bytes, write_bytes, now))
        .map(|(old_read, old_write, old_at)| {
            let elapsed = now.saturating_duration_since(old_at).as_secs_f64();
            (
                rate_bytes(read_bytes.saturating_sub(old_read), elapsed),
                rate_bytes(write_bytes.saturating_sub(old_write), elapsed),
            )
        })
        .unwrap_or_default();
    rates
}

fn read_process_io(pid: u32) -> Option<(u64, u64)> {
    let contents = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    parse_process_io(&contents)
}

fn parse_process_io(contents: &str) -> Option<(u64, u64)> {
    let mut read_bytes = None;
    let mut write_bytes = None;
    for line in contents.lines() {
        let (key, value) = line.split_once(':')?;
        match key.trim() {
            "read_bytes" => read_bytes = value.trim().parse::<u64>().ok(),
            "write_bytes" => write_bytes = value.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    Some((read_bytes?, write_bytes?))
}

fn read_host_counters() -> HostCounters {
    let cpu = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|contents| parse_cpu_counters(&contents));
    let memory = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| parse_memory_bytes(&contents));
    let disk_sectors = fs::read_to_string("/proc/diskstats").ok().map(|contents| {
        parse_diskstats(&contents, |major, minor| {
            Path::new(&format!("/sys/dev/block/{major}:{minor}/partition")).exists()
        })
    });
    let network_bytes = fs::read_to_string("/proc/net/dev")
        .ok()
        .map(|contents| parse_network_bytes(&contents));

    HostCounters {
        cpu,
        memory,
        disk_sectors,
        network_bytes,
    }
}

fn parse_cpu_counters(contents: &str) -> Option<CpuCounters> {
    let line = contents.lines().find(|line| line.starts_with("cpu "))?;
    let values = line
        .split_whitespace()
        .skip(1)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if values.len() < 4 {
        return None;
    }
    // Guest and guest_nice are already included in user and nice on Linux.
    let total = values.iter().take(8).copied().sum();
    let idle = values[3].saturating_add(values.get(4).copied().unwrap_or_default());
    Some(CpuCounters { total, idle })
}

fn cpu_percent(previous: Option<CpuCounters>, current: Option<CpuCounters>) -> Option<f32> {
    let (previous, current) = (previous?, current?);
    let total = current.total.saturating_sub(previous.total);
    let idle = current.idle.saturating_sub(previous.idle);
    (total > 0)
        .then(|| (total.saturating_sub(idle) as f32 / total as f32 * 100.0).clamp(0.0, 100.0))
}

fn parse_memory_bytes(contents: &str) -> Option<(u64, u64)> {
    let mut total_kib = None;
    let mut available_kib = None;
    for line in contents.lines() {
        let (key, value) = line.split_once(':')?;
        let kib = value.split_whitespace().next()?.parse::<u64>().ok()?;
        match key {
            "MemTotal" => total_kib = Some(kib),
            "MemAvailable" => available_kib = Some(kib),
            _ => {}
        }
    }
    let total = total_kib?.saturating_mul(1024);
    let available = available_kib?.saturating_mul(1024).min(total);
    Some((total.saturating_sub(available), total))
}

fn read_process_pss_bytes(pid: u32) -> ProcessPssRead {
    let process_path = format!("/proc/{pid}");
    let path = format!("{process_path}/smaps_rollup");
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => Some(contents),
        Err(error) => {
            if monitor_debug_enabled() {
                eprintln!(
                    "[MONITOR-DEBUG] PSS read failed pid={pid} error_kind={:?} error={error}",
                    error.kind()
                );
            }
            None
        }
    };
    let result = classify_process_pss_read(contents.as_deref(), || process_is_running(pid));
    if result == ProcessPssRead::Unavailable && monitor_debug_enabled() && contents.is_some() {
        eprintln!("[MONITOR-DEBUG] PSS field missing or malformed pid={pid}");
    }
    result
}

fn classify_process_pss_read(
    contents: Option<&str>,
    process_is_running: impl FnOnce() -> bool,
) -> ProcessPssRead {
    if let Some(pss_bytes) = contents.and_then(parse_process_pss_bytes) {
        return ProcessPssRead::Available(pss_bytes);
    }
    if process_is_running() {
        ProcessPssRead::Unavailable
    } else {
        ProcessPssRead::Exited
    }
}

fn process_is_running(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(status) => process_status_is_running(&status).unwrap_or(true),
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

fn process_status_is_running(status: &str) -> Option<bool> {
    let state = status.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        (field == "State")
            .then(|| value.split_whitespace().next())
            .flatten()
    })?;
    Some(!matches!(state, "Z" | "X" | "x"))
}

fn parse_process_pss_bytes(contents: &str) -> Option<u64> {
    let pss_kib = contents.lines().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        if field.trim() != "Pss" {
            return None;
        }
        let mut values = value.split_whitespace();
        let kib = values.next()?.parse::<u64>().ok()?;
        (values.next() == Some("kB")).then_some(kib)
    })?;
    Some(pss_kib.saturating_mul(1024))
}

fn parse_diskstats(contents: &str, mut is_partition: impl FnMut(u64, u64) -> bool) -> (u64, u64) {
    let mut read_sectors = 0_u64;
    let mut written_sectors = 0_u64;
    for line in contents.lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 10 {
            continue;
        }
        let (Ok(major), Ok(minor)) = (fields[0].parse::<u64>(), fields[1].parse::<u64>()) else {
            continue;
        };
        let name = fields[2];
        if is_virtual_disk(name) || is_partition(major, minor) {
            continue;
        }
        if let (Ok(read), Ok(written)) = (fields[5].parse::<u64>(), fields[9].parse::<u64>()) {
            read_sectors = read_sectors.saturating_add(read);
            written_sectors = written_sectors.saturating_add(written);
        }
    }
    (read_sectors, written_sectors)
}

fn is_virtual_disk(name: &str) -> bool {
    name.starts_with("loop")
        || name.starts_with("ram")
        || name.starts_with("zram")
        || name.starts_with("fd")
        || name.starts_with("sr")
}

fn parse_network_bytes(contents: &str) -> (u64, u64) {
    let mut received = 0_u64;
    let mut transmitted = 0_u64;
    for line in contents.lines() {
        let Some((name, values)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name == "lo" || is_virtual_network_interface(name) {
            continue;
        }
        let values = values.split_whitespace().collect::<Vec<_>>();
        if values.len() < 9 {
            continue;
        }
        if let (Ok(rx), Ok(tx)) = (values[0].parse::<u64>(), values[8].parse::<u64>()) {
            received = received.saturating_add(rx);
            transmitted = transmitted.saturating_add(tx);
        }
    }
    (received, transmitted)
}

fn is_virtual_network_interface(name: &str) -> bool {
    name.starts_with("veth")
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("virbr")
        || name.starts_with("podman")
        || name.starts_with("tun")
        || name.starts_with("tap")
}

fn rate_bytes(delta: u64, seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (delta as f64 / seconds).min(u64::MAX as f64) as u64
}

fn host_metrics(
    previous: &HostCounters,
    current: &HostCounters,
    elapsed: Duration,
    nvidia: Vec<GpuDeviceMetrics>,
    amd: Vec<GpuDeviceMetrics>,
    temperatures: (Option<f32>, Option<f32>),
) -> HostResourceMetrics {
    let seconds = elapsed.as_secs_f64();
    let disk_rates = counter_rates(previous.disk_sectors, current.disk_sectors, seconds, 512);
    let network_rates = counter_rates(previous.network_bytes, current.network_bytes, seconds, 1);
    let mut gpu_devices = nvidia;
    gpu_devices.extend(amd);
    let gpu_count = gpu_devices
        .iter()
        .filter(|device| device.gpu_percent.is_some())
        .count();
    let gpu_percent = (gpu_count > 0).then(|| {
        gpu_devices
            .iter()
            .filter_map(|device| device.gpu_percent)
            .sum::<f32>()
            / gpu_count as f32
    });
    let vram_used = sum_optional(gpu_devices.iter().map(|device| device.vram_used_bytes));
    let vram_total = sum_optional(gpu_devices.iter().map(|device| device.vram_total_bytes));
    let max_gpu_temp = max_optional(
        temperatures.1,
        max_optional_many(gpu_devices.iter().map(|device| device.temperature_c)),
    );

    HostResourceMetrics {
        cpu_percent: cpu_percent(previous.cpu, current.cpu),
        ram_used_bytes: current.memory.map(|memory| memory.0),
        ram_total_bytes: current.memory.map(|memory| memory.1),
        gpu_percent,
        vram_used_bytes: vram_used,
        vram_total_bytes: vram_total,
        max_cpu_temp_c: temperatures.0,
        max_gpu_temp_c: max_gpu_temp,
        disk_read_bytes_per_sec: disk_rates.map(|rates| rates.0).unwrap_or_default(),
        disk_write_bytes_per_sec: disk_rates.map(|rates| rates.1).unwrap_or_default(),
        network_rx_bytes_per_sec: network_rates.map(|rates| rates.0).unwrap_or_default(),
        network_tx_bytes_per_sec: network_rates.map(|rates| rates.1).unwrap_or_default(),
    }
}

fn counter_rates(
    previous: Option<(u64, u64)>,
    current: Option<(u64, u64)>,
    seconds: f64,
    unit_bytes: u64,
) -> Option<(u64, u64)> {
    let (previous, current) = (previous?, current?);
    Some((
        rate_bytes(
            current
                .0
                .saturating_sub(previous.0)
                .saturating_mul(unit_bytes),
            seconds,
        ),
        rate_bytes(
            current
                .1
                .saturating_sub(previous.1)
                .saturating_mul(unit_bytes),
            seconds,
        ),
    ))
}

fn read_nvidia_gpu_metrics() -> Vec<GpuDeviceMetrics> {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_nvidia_gpu_csv(&String::from_utf8_lossy(&output.stdout))
}

fn parse_nvidia_gpu_csv(contents: &str) -> Vec<GpuDeviceMetrics> {
    contents
        .lines()
        .filter_map(|line| {
            let fields = line.split(',').map(str::trim).collect::<Vec<_>>();
            if fields.len() != 4 {
                return None;
            }
            Some(GpuDeviceMetrics {
                gpu_percent: parse_number(fields[0]),
                vram_used_bytes: parse_number::<u64>(fields[1])
                    .map(|mib| mib.saturating_mul(1024 * 1024)),
                vram_total_bytes: parse_number::<u64>(fields[2])
                    .map(|mib| mib.saturating_mul(1024 * 1024)),
                temperature_c: parse_number(fields[3]),
            })
        })
        .collect()
}

fn read_nvidia_process_metrics() -> HashMap<u32, ProcessGpuMetrics> {
    let output = Command::new("nvidia-smi")
        .args(["pmon", "-c", "1", "-s", "um"])
        .output();
    let Ok(output) = output else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    parse_nvidia_pmon(&String::from_utf8_lossy(&output.stdout))
}

fn parse_nvidia_pmon(contents: &str) -> HashMap<u32, ProcessGpuMetrics> {
    let mut processes = HashMap::<u32, ProcessGpuMetrics>::new();
    for line in contents
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 10 {
            continue;
        }
        let (Ok(pid), gpu_percent, vram_bytes) = (
            fields[1].parse::<u32>(),
            parse_number(fields[3]),
            parse_number::<u64>(fields[9]).map(|mib| mib.saturating_mul(1024 * 1024)),
        ) else {
            continue;
        };
        let process = processes.entry(pid).or_default();
        process.gpu_percent = match (process.gpu_percent, gpu_percent) {
            (Some(current), Some(next)) => Some(current + next),
            (None, value) | (value, None) => value,
        };
        process.vram_bytes = match (process.vram_bytes, vram_bytes) {
            (Some(current), Some(next)) => Some(current.saturating_add(next)),
            (None, value) | (value, None) => value,
        };
    }
    processes
}

fn read_amd_gpu_metrics() -> Vec<GpuDeviceMetrics> {
    let Ok(cards) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for card in cards.flatten() {
        let name = card.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") || !name[4..].chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let device = card.path().join("device");
        let gpu_percent = fs::read_to_string(device.join("gpu_busy_percent"))
            .ok()
            .and_then(|value| parse_number(value.trim()));
        let vram_used_bytes = fs::read_to_string(device.join("mem_info_vram_used"))
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok());
        let vram_total_bytes = fs::read_to_string(device.join("mem_info_vram_total"))
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok());
        if gpu_percent.is_some() || vram_used_bytes.is_some() || vram_total_bytes.is_some() {
            devices.push(GpuDeviceMetrics {
                gpu_percent,
                vram_used_bytes,
                vram_total_bytes,
                temperature_c: None,
            });
        }
    }
    devices
}

fn read_temperature_metrics() -> (Option<f32>, Option<f32>) {
    let mut cpu_max = None;
    let mut gpu_max = None;
    if let Ok(hwmons) = fs::read_dir("/sys/class/hwmon") {
        for hwmon in hwmons.flatten() {
            let sensor_name = fs::read_to_string(hwmon.path().join("name"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let Ok(entries) = fs::read_dir(hwmon.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let file_name = file_name.to_string_lossy();
                if !file_name.starts_with("temp") || !file_name.ends_with("_input") {
                    continue;
                }
                let value = fs::read_to_string(entry.path())
                    .ok()
                    .and_then(|value| value.trim().parse::<f32>().ok())
                    .map(|milli_celsius| milli_celsius / 1000.0);
                let label_path = entry
                    .path()
                    .with_file_name(file_name.replace("_input", "_label"));
                let label = fs::read_to_string(label_path)
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if let Some(value) = valid_temperature(value) {
                    classify_temperature(&sensor_name, &label, value, &mut cpu_max, &mut gpu_max);
                }
            }
        }
    }

    if let Ok(zones) = fs::read_dir("/sys/class/thermal") {
        for zone in zones.flatten() {
            let name = zone.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("thermal_zone") {
                continue;
            }
            let zone_type = fs::read_to_string(zone.path().join("type"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let value = fs::read_to_string(zone.path().join("temp"))
                .ok()
                .and_then(|value| value.trim().parse::<f32>().ok())
                .map(|milli_celsius| milli_celsius / 1000.0);
            if let Some(value) = valid_temperature(value) {
                classify_temperature(&zone_type, "", value, &mut cpu_max, &mut gpu_max);
            }
        }
    }
    (cpu_max, gpu_max)
}

fn classify_temperature(
    sensor: &str,
    label: &str,
    value: f32,
    cpu_max: &mut Option<f32>,
    gpu_max: &mut Option<f32>,
) {
    let combined = format!("{sensor} {label}");
    if [
        "cpu", "core", "package", "tctl", "tdie", "k10temp", "coretemp", "zenpower",
    ]
    .iter()
    .any(|token| combined.contains(token))
    {
        *cpu_max = max_optional(*cpu_max, Some(value));
    }
    if ["gpu", "amdgpu", "radeon", "nouveau", "nvidia"]
        .iter()
        .any(|token| combined.contains(token))
    {
        *gpu_max = max_optional(*gpu_max, Some(value));
    }
}

fn valid_temperature(value: Option<f32>) -> Option<f32> {
    value.filter(|value| value.is_finite() && (-40.0..=150.0).contains(value))
}

fn parse_number<T: std::str::FromStr>(value: &str) -> Option<T> {
    if value == "-" || value.is_empty() || value == "[N/A]" {
        None
    } else {
        value.parse().ok()
    }
}

fn sum_optional(values: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    let mut seen = false;
    let sum = values.flatten().fold(0_u64, |sum, value| {
        seen = true;
        sum.saturating_add(value)
    });
    seen.then_some(sum)
}

fn max_optional(left: Option<f32>, right: Option<f32>) -> Option<f32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn max_optional_many(values: impl Iterator<Item = Option<f32>>) -> Option<f32> {
    values.flatten().reduce(f32::max)
}

fn signal_eventfd(fd: &OwnedFd) {
    let value = 1_u64;
    let result = unsafe {
        libc::write(
            fd.as_raw_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            tracing::debug!(%error, "Could not signal system-monitor eventfd");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        associate_group_application, classify_process_pss_read, counter_rates, cpu_percent,
        extract_application_systemd_unit, group_processes, group_processes_with_ram_limit,
        is_infrastructure_process, is_monitor_process_or_descendant, is_thread_entry,
        is_thread_group_member, is_virtual_disk, is_virtual_network_interface, parse_cpu_counters,
        parse_diskstats, parse_memory_bytes, parse_nethogs_row, parse_network_bytes,
        parse_nvidia_gpu_csv, parse_nvidia_pmon, parse_process_io, parse_process_pss_bytes,
        parse_process_tgid, process_group_key, process_network_rates, process_status_is_running,
        rate_bytes, read_nethogs_snapshots, resolve_application_identity,
        resolve_group_application, ApplicationIdentity, CpuCounters, DesktopApplicationCatalog,
        HostCounters, NetworkRateSnapshot, ProcessGroupKey, ProcessNetworkRates, ProcessPssRead,
        ProcessSample,
    };
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io::Cursor;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn sample(application_id: &str, name: &str, cpu_percent: f32, ram_bytes: u64) -> ProcessSample {
        ProcessSample {
            pid: 0,
            application_id: application_id.to_owned(),
            name: name.to_owned(),
            cpu_percent,
            ram_bytes: Some(ram_bytes),
            gpu_percent: None,
            vram_bytes: None,
            disk_read_bytes_per_sec: 0,
            disk_write_bytes_per_sec: 0,
            network_rx_bytes_per_sec: None,
            network_tx_bytes_per_sec: None,
        }
    }

    #[test]
    fn desktop_catalog_filters_hidden_entries_and_matches_native_and_flatpak_apps() {
        let catalog = DesktopApplicationCatalog::from_entries([
            (
                "firefox.desktop".to_owned(),
                "[Desktop Entry]\nType=Application\nName=Firefox\nExec=\"/usr/lib/firefox/firefox\" %u\n"
                    .to_owned(),
            ),
            (
                "helper.desktop".to_owned(),
                "[Desktop Entry]\nType=Application\nName=Helper\nExec=helper\nNoDisplay=true\n"
                    .to_owned(),
            ),
            (
                "org.example.Flatpak.desktop".to_owned(),
                "[Desktop Entry]\nType=Application\nName=Example App\nExec=flatpak run --branch=stable org.example.Flatpak %U\n"
                    .to_owned(),
            ),
        ]);

        let firefox = catalog
            .match_process(
                Some(Path::new("/usr/lib/firefox/firefox")),
                "Web Content",
                &[],
            )
            .unwrap();
        assert_eq!(firefox.id, "firefox.desktop");
        assert_eq!(firefox.name, "Firefox");
        assert!(catalog
            .match_process(Some(Path::new("/usr/bin/helper")), "helper", &[])
            .is_none());

        let flatpak = catalog
            .match_process(
                Some(Path::new("/usr/bin/flatpak")),
                "flatpak",
                &[OsString::from("org.example.Flatpak")],
            )
            .unwrap();
        assert_eq!(flatpak.id, "org.example.Flatpak.desktop");
    }

    #[test]
    fn desktop_catalog_matches_gui_companion_executable() {
        let catalog = DesktopApplicationCatalog::from_entries([(
            "org.wezfurlong.wezterm.desktop".to_owned(),
            "[Desktop Entry]\nType=Application\nName=WezTerm\nExec=wezterm start --cwd .\n"
                .to_owned(),
        )]);

        let wezterm = catalog
            .match_process(Some(Path::new("/usr/bin/wezterm-gui")), "wezterm-gui", &[])
            .unwrap();
        assert_eq!(wezterm.id, "org.wezfurlong.wezterm.desktop");
        assert_eq!(wezterm.name, "WezTerm");
    }

    #[test]
    fn desktop_catalog_prefers_entry_matching_executable_over_settings_launcher() {
        let catalog = DesktopApplicationCatalog::from_entries([
            (
                "pcmanfm-qt-desktop-pref.desktop".to_owned(),
                "[Desktop Entry]\nType=Application\nName=Desktop\nExec=pcmanfm-qt --desktop-pref=general\n"
                    .to_owned(),
            ),
            (
                "pcmanfm-qt.desktop".to_owned(),
                "[Desktop Entry]\nType=Application\nName=PCManFM-Qt File Manager\nExec=pcmanfm-qt --style=kvantum %U\n"
                    .to_owned(),
            ),
        ]);

        let pcmanfm = catalog
            .match_process(Some(Path::new("/usr/bin/pcmanfm-qt")), "pcmanfm-qt", &[])
            .unwrap();
        assert_eq!(pcmanfm.id, "pcmanfm-qt.desktop");
        assert_eq!(pcmanfm.name, "PCManFM-Qt File Manager");
    }

    #[test]
    fn app_children_roll_into_the_nearest_desktop_application() {
        let firefox = ApplicationIdentity {
            id: "firefox.desktop".to_owned(),
            name: "Firefox".to_owned(),
        };
        let parents = HashMap::from([(100, None), (101, Some(100)), (102, None)]);
        let direct_applications = HashMap::from([(100, firefox.clone())]);

        assert_eq!(
            resolve_application_identity(101, &parents, &direct_applications),
            Some(&firefox)
        );
        assert_eq!(
            resolve_application_identity(102, &parents, &direct_applications),
            None
        );
        assert!(is_infrastructure_process(
            Some(Path::new("/usr/bin/labwc")),
            "labwc"
        ));
        assert!(!is_infrastructure_process(
            Some(Path::new("/usr/bin/steam")),
            "steam"
        ));
    }

    #[test]
    fn monitor_process_and_descendants_are_excluded_from_sampling() {
        let parents = HashMap::from([
            (100, None),
            (101, Some(100)),
            (102, Some(101)),
            (103, Some(102)),
            (200, None),
        ]);

        assert!(is_monitor_process_or_descendant(101, 101, &parents));
        assert!(is_monitor_process_or_descendant(103, 101, &parents));
        assert!(!is_monitor_process_or_descendant(100, 101, &parents));
        assert!(!is_monitor_process_or_descendant(200, 101, &parents));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn sysinfo_thread_entries_are_distinguished_from_process_leaders() {
        let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
        let (finish_sender, finish_receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready_sender.send(()).unwrap();
            let _ = finish_receiver.recv();
        });
        ready_receiver.recv().unwrap();

        let process_refresh = sysinfo::ProcessRefreshKind::nothing().with_cpu();
        let mut system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(process_refresh),
        )
        .unwrap();
        system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true, process_refresh);

        let current_pid = sysinfo::get_current_pid().unwrap();
        let process = system.process(current_pid).unwrap();
        let thread_pid = process
            .tasks()
            .and_then(|tasks| {
                tasks
                    .iter()
                    .find(|&&pid| pid != current_pid && system.process(pid).is_some())
                    .copied()
            })
            .expect("the test worker should appear as a sysinfo task");
        let worker_process = system.process(thread_pid).unwrap();
        let process_is_thread = is_thread_entry(current_pid.as_u32(), process);
        let worker_is_thread = is_thread_entry(thread_pid.as_u32(), worker_process);

        finish_sender.send(()).unwrap();
        worker.join().unwrap();

        assert!(!process_is_thread, "process leader must be sampled");
        assert!(
            worker_is_thread,
            "thread TID must not be sampled as a process"
        );
    }

    #[test]
    fn proc_status_tgid_identifies_thread_ids_even_without_sysinfo_thread_metadata() {
        let leader_status = "Name:\tjava\nTgid:\t500\nPid:\t500\n";
        let thread_status = "Name:\tDefaultDispatch\nTgid:\t500\nPid:\t507\n";

        assert_eq!(parse_process_tgid(leader_status), Some(500));
        assert_eq!(parse_process_tgid(thread_status), Some(500));
        assert!(!is_thread_group_member(
            500,
            parse_process_tgid(leader_status)
        ));
        assert!(is_thread_group_member(
            507,
            parse_process_tgid(thread_status)
        ));
        assert!(!is_thread_group_member(507, None));
    }

    #[test]
    fn systemd_group_key_uses_deepest_app_scope_or_service() {
        let cgroup_v2 =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-firefox-123.scope\n";
        let cgroup_v1 = "1:name=systemd:/system.slice/example-worker.service\n";

        assert_eq!(
            extract_application_systemd_unit(cgroup_v2),
            Some("app-firefox-123.scope")
        );
        assert_eq!(
            extract_application_systemd_unit(cgroup_v1),
            Some("example-worker.service")
        );
        assert_eq!(
            process_group_key(Some(cgroup_v2)),
            Some(ProcessGroupKey::SystemdUnit(
                "app-firefox-123.scope".to_owned()
            ))
        );
    }

    #[test]
    fn process_group_key_does_not_use_shared_session_units_or_command_names() {
        assert_eq!(
            process_group_key(Some("0::/user.slice/session-3.scope\n")),
            None
        );
        assert_eq!(
            process_group_key(Some("0::/user.slice/user@1000.service\n")),
            None
        );
        assert_eq!(process_group_key(None), None);
    }

    #[test]
    fn process_group_key_ignores_non_app_scopes_and_accepts_app_units() {
        assert_eq!(
            process_group_key(Some("0::/user.slice/session-1.scope/foreground")),
            None
        );
        assert_eq!(
            process_group_key(Some(
                "0::/user.slice/user@1000.service/app.slice/app-firefox.scope"
            )),
            Some(ProcessGroupKey::SystemdUnit("app-firefox.scope".to_owned()))
        );
        assert_eq!(
            process_group_key(Some("0::/user.slice/firefox.service")),
            Some(ProcessGroupKey::SystemdUnit("firefox.service".to_owned()))
        );
        assert_eq!(process_group_key(Some("0::/user.slice/user.slice")), None);
    }

    #[test]
    fn cgroup_grouping_associates_only_unambiguous_groups_with_an_app() {
        let firefox = ApplicationIdentity {
            id: "firefox.desktop".to_owned(),
            name: "Firefox".to_owned(),
        };
        let steam = ApplicationIdentity {
            id: "steam.desktop".to_owned(),
            name: "Steam".to_owned(),
        };
        let firefox_scope = ProcessGroupKey::SystemdUnit("firefox.scope".to_owned());
        let worker_unit = ProcessGroupKey::SystemdUnit("worker.service".to_owned());
        let mut groups = HashMap::new();

        associate_group_application(&mut groups, firefox_scope.clone(), &firefox);
        associate_group_application(&mut groups, firefox_scope.clone(), &firefox);
        associate_group_application(&mut groups, worker_unit.clone(), &firefox);
        associate_group_application(&mut groups, worker_unit.clone(), &steam);

        assert_eq!(
            resolve_group_application(&firefox_scope, &groups),
            Some(&firefox)
        );
        assert_eq!(resolve_group_application(&worker_unit, &groups), None);
    }

    #[test]
    fn groups_processes_by_application_and_sums_resource_metrics() {
        let applications = group_processes(vec![
            ProcessSample {
                pid: 102,
                gpu_percent: Some(12.0),
                vram_bytes: Some(1024),
                disk_read_bytes_per_sec: 100,
                disk_write_bytes_per_sec: 200,
                network_rx_bytes_per_sec: Some(10),
                network_tx_bytes_per_sec: Some(20),
                ..sample("/usr/bin/firefox", "firefox", 4.0, 1000)
            },
            ProcessSample {
                pid: 101,
                gpu_percent: Some(8.0),
                vram_bytes: Some(2048),
                disk_read_bytes_per_sec: 300,
                disk_write_bytes_per_sec: 400,
                network_rx_bytes_per_sec: Some(30),
                network_tx_bytes_per_sec: Some(40),
                ..sample("/usr/bin/firefox", "firefox", 6.0, 2000)
            },
            sample("/usr/bin/steam", "steam", 1.0, 500),
        ]);

        assert_eq!(applications.len(), 2);
        let firefox = applications
            .iter()
            .find(|application| application.id == "/usr/bin/firefox")
            .unwrap();
        assert_eq!(firefox.process_count, 2);
        assert_eq!(firefox.process_ids, [101, 102]);
        assert_eq!(firefox.cpu_percent, 10.0);
        assert_eq!(firefox.ram_bytes, Some(3000));
        assert_eq!(firefox.gpu_percent, Some(20.0));
        assert_eq!(firefox.vram_bytes, Some(3072));
        assert_eq!(firefox.disk_read_bytes_per_sec, 400);
        assert_eq!(firefox.disk_write_bytes_per_sec, 600);
        assert_eq!(firefox.network_rx_bytes_per_sec, Some(40));
        assert_eq!(firefox.network_tx_bytes_per_sec, Some(60));
        assert_eq!(applications[0].id, "/usr/bin/firefox");
    }

    #[test]
    fn grouped_optional_metrics_stay_unavailable_when_no_process_reports_them() {
        let applications = group_processes(vec![
            sample("/usr/bin/app", "app", 1.0, 10),
            sample("/usr/bin/app", "app", 2.0, 20),
        ]);
        assert_eq!(applications[0].gpu_percent, None);
        assert_eq!(applications[0].vram_bytes, None);
        assert_eq!(applications[0].network_rx_bytes_per_sec, None);
        assert_eq!(applications[0].network_tx_bytes_per_sec, None);
    }

    #[test]
    fn nethogs_rows_extract_pid_and_convert_kib_rates_to_bytes() {
        assert_eq!(
            parse_nethogs_row("/usr/bin/firefox/1234/1000\t1.5\t2.25"),
            Some((
                1234,
                ProcessNetworkRates {
                    received_bytes_per_sec: 2304,
                    sent_bytes_per_sec: 1536,
                }
            ))
        );
        assert_eq!(parse_nethogs_row("unknown UDP/0/0\t0\t0.173242"), None);
        assert_eq!(parse_nethogs_row("/usr/bin/firefox/1234/1000 NaN 1"), None);
    }

    #[test]
    fn nethogs_refresh_parser_sums_duplicate_pid_rows_and_ignores_unknown() {
        let output = "preamble\nRefreshing:\n\
            /usr/bin/firefox/1234/1000 0.5 1.0\n\
            /usr/bin/firefox/1234/1000 0.25 0.5\n\
            /usr/bin/steam/5678/1000 0 0\n\
            unknown UDP/0/0 0 1.0\n";
        let latest_snapshot = Arc::new(parking_lot::RwLock::new(None));
        let available = Arc::new(AtomicBool::new(false));
        read_nethogs_snapshots(
            Cursor::new(output.as_bytes()),
            Arc::clone(&latest_snapshot),
            available,
        );

        let snapshot = latest_snapshot.read().clone().unwrap();
        assert_eq!(
            snapshot.rates_by_pid.get(&1234),
            Some(&ProcessNetworkRates {
                received_bytes_per_sec: 1536,
                sent_bytes_per_sec: 768,
            })
        );
        assert_eq!(
            snapshot.rates_by_pid.get(&5678),
            Some(&ProcessNetworkRates::default())
        );
        assert_eq!(snapshot.rates_by_pid.len(), 2);
    }

    #[test]
    fn process_network_metrics_distinguish_idle_from_missing_or_stale_capture() {
        let now = Instant::now();
        let snapshot = NetworkRateSnapshot {
            sampled_at: now,
            rates_by_pid: HashMap::from([(
                1234,
                ProcessNetworkRates {
                    received_bytes_per_sec: 2048,
                    sent_bytes_per_sec: 1024,
                },
            )]),
        };

        assert_eq!(
            process_network_rates(1234, Some(&snapshot), now),
            (Some(2048), Some(1024))
        );
        assert_eq!(
            process_network_rates(5678, Some(&snapshot), now),
            (Some(0), Some(0))
        );
        assert_eq!(process_network_rates(1234, None, now), (None, None));
        assert_eq!(
            process_network_rates(1234, Some(&snapshot), now + Duration::from_secs(4)),
            (None, None)
        );
    }

    #[test]
    fn grouped_pss_is_unavailable_when_any_member_process_cannot_be_read() {
        let applications = group_processes(vec![
            sample("/usr/bin/app", "app", 1.0, 10),
            ProcessSample {
                ram_bytes: None,
                ..sample("/usr/bin/app", "app", 2.0, 20)
            },
        ]);

        assert_eq!(applications[0].process_count, 2);
        assert_eq!(applications[0].ram_bytes, None);
    }

    #[test]
    fn grouped_pss_above_host_memory_is_unavailable() {
        let host_ram_total_bytes = 16 * 1024 * 1024 * 1024;
        let applications = group_processes_with_ram_limit(
            vec![
                sample("/usr/bin/app", "app", 1.0, host_ram_total_bytes / 2 + 1),
                sample("/usr/bin/app", "app", 1.0, host_ram_total_bytes / 2 + 1),
            ],
            Some(host_ram_total_bytes),
        );

        assert_eq!(applications[0].process_count, 2);
        assert_eq!(applications[0].ram_bytes, None);
    }

    #[test]
    fn cpu_parser_uses_idle_and_ignores_guest_double_counting() {
        let previous = parse_cpu_counters("cpu 100 20 40 400 10 5 5 0 90 2\n").unwrap();
        let current = parse_cpu_counters("cpu 140 20 50 420 10 5 5 0 95 2\n").unwrap();
        assert_eq!(
            previous,
            CpuCounters {
                total: 580,
                idle: 410
            }
        );
        assert_eq!(
            current,
            CpuCounters {
                total: 650,
                idle: 430
            }
        );
        assert!((cpu_percent(Some(previous), Some(current)).unwrap() - 71.42857).abs() < 0.001);
        assert_eq!(cpu_percent(Some(current), Some(current)), None);
    }

    #[test]
    fn memory_parser_uses_mem_available_and_saturates_invalid_available() {
        let memory = parse_memory_bytes("MemTotal: 1000 kB\nMemAvailable: 250 kB\n").unwrap();
        assert_eq!(memory, (750 * 1024, 1000 * 1024));
        assert_eq!(
            parse_memory_bytes("MemTotal: 100 kB\nMemAvailable: 150 kB\n"),
            Some((0, 100 * 1024))
        );
    }

    #[test]
    fn process_pss_parser_converts_kib_to_bytes_and_ignores_rss() {
        let smaps_rollup = "Rss: 8192 kB\nPss: 3072 kB\nPss_Anon: 2048 kB\n";
        assert_eq!(parse_process_pss_bytes(smaps_rollup), Some(3 * 1024 * 1024));
        assert_eq!(parse_process_pss_bytes("Rss: 8192 kB\n"), None);
        assert_eq!(parse_process_pss_bytes("Pss: invalid kB\n"), None);
    }

    #[test]
    fn exited_process_during_pss_read_is_distinguished_from_unreadable_process() {
        assert_eq!(
            classify_process_pss_read(None, || false),
            ProcessPssRead::Exited
        );
        assert_eq!(
            classify_process_pss_read(None, || true),
            ProcessPssRead::Unavailable
        );
        assert_eq!(
            classify_process_pss_read(Some("Pss: invalid kB\n"), || true),
            ProcessPssRead::Unavailable
        );
        assert_eq!(
            classify_process_pss_read(Some("Pss: 8 kB\n"), || true),
            ProcessPssRead::Available(8 * 1024)
        );
    }

    #[test]
    fn zombie_or_dead_process_with_missing_pss_is_excluded_but_live_process_is_unavailable() {
        let zombie_status = "Name:\thelper\nState:\tZ (zombie)\n";
        let dead_status = "Name:\thelper\nState:\tX (dead)\n";
        let live_status = "Name:\thelper\nState:\tS (sleeping)\n";

        for status in [zombie_status, dead_status] {
            let running = process_status_is_running(status).unwrap_or(true);
            assert_eq!(
                classify_process_pss_read(None, || running),
                ProcessPssRead::Exited
            );
        }

        let running = process_status_is_running(live_status).unwrap_or(true);
        assert_eq!(
            classify_process_pss_read(None, || running),
            ProcessPssRead::Unavailable
        );
        assert_eq!(process_status_is_running("Name:\thelper\n"), None);
    }

    #[test]
    fn process_io_parser_selects_actual_disk_bytes_not_character_io() {
        let io = parse_process_io("rchar: 900\nwchar: 500\nread_bytes: 4096\nwrite_bytes: 8192\n");
        assert_eq!(io, Some((4096, 8192)));
        assert_eq!(parse_process_io("rchar: 10\n"), None);
    }

    #[test]
    fn diskstats_parser_skips_partitions_and_pseudo_devices() {
        let diskstats = "\
8 0 sda 1 0 100 0 2 0 200 0\n\
8 1 sda1 1 0 50 0 1 0 70 0\n\
7 0 loop0 1 0 999 0 1 0 999 0\n\
259 0 nvme0n1 1 0 300 0 1 0 400 0\n";
        let partition_ids = vec![(8, 1)];
        let totals = parse_diskstats(diskstats, |major, minor| {
            partition_ids.contains(&(major, minor))
        });
        assert_eq!(totals, (400, 600));
        assert!(is_virtual_disk("loop12"));
        assert!(!is_virtual_disk("nvme0n1"));
    }

    #[test]
    fn network_parser_sums_non_loopback_interfaces_and_ignores_virtual_bridges() {
        let net = "\
Inter-| Receive | Transmit\n\
 face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n\
    lo: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\n\
  wlan0: 1000 0 0 0 0 0 0 0 2000 0 0 0 0 0 0 0\n\
  veth0: 5000 0 0 0 0 0 0 0 6000 0 0 0 0 0 0 0\n";
        assert_eq!(parse_network_bytes(net), (1000, 2000));
        assert!(is_virtual_network_interface("br-1234"));
        assert!(!is_virtual_network_interface("wlan0"));
    }

    #[test]
    fn nvidia_parsers_handle_multiple_devices_and_unavailable_process_values() {
        let gpu = parse_nvidia_gpu_csv("38, 363, 4096, 47\n20, 1024, 8192, 55\n");
        assert_eq!(gpu.len(), 2);
        assert_eq!(gpu[0].gpu_percent, Some(38.0));
        assert_eq!(gpu[1].vram_used_bytes, Some(1024 * 1024 * 1024));

        let pmon = parse_nvidia_pmon(
            "# gpu pid type sm mem enc dec jpg ofa fb ccpm command\n0 123 G 42 3 - - - - 256 0 firefox\n0 456 G - - - - - - 18 0 labwc\n",
        );
        assert_eq!(pmon.get(&123).unwrap().gpu_percent, Some(42.0));
        assert_eq!(pmon.get(&123).unwrap().vram_bytes, Some(256 * 1024 * 1024));
        assert_eq!(pmon.get(&456).unwrap().gpu_percent, None);
    }

    #[test]
    fn rates_use_elapsed_time_and_reset_counters_safely() {
        assert_eq!(rate_bytes(2048, 2.0), 1024);
        assert_eq!(rate_bytes(20, 0.0), 0);
        assert_eq!(
            counter_rates(Some((10, 20)), Some((14, 24)), 2.0, 512),
            Some((1024, 1024))
        );
        assert_eq!(
            counter_rates(Some((10, 20)), Some((2, 2)), 1.0, 1),
            Some((0, 0))
        );
        let _empty = HostCounters::default();
    }
}
