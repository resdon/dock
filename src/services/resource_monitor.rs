//! Low-frequency process resource telemetry for Dock and its GPU-backed widgets.
//!
//! An opt-in background worker periodically writes one `[RESOURCE]` line to
//! stderr with CPU, RAM, and GPU diagnostics. CPU and memory are process-specific.
//! VRAM is process-specific when the GPU driver exposes Linux DRM fdinfo counters
//! or NVIDIA's `nvidia-smi pmon`; unsupported metrics are reported as `N/A`,
//! never replaced with a device-wide value.
//!
//! Sampling is disabled by default. Set `DOCK_RESOURCE_PROFILE=1` to enable it;
//! `DOCK_RESOURCE_INTERVAL_SECS` adjusts the interval from 2 through 60 seconds
//! (10 seconds by default). Sampling runs off the Wayland/render thread.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const MIN_REFRESH_INTERVAL_SECS: u64 = 2;
const MAX_REFRESH_INTERVAL_SECS: u64 = 60;

static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static FPS_SAMPLE: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
static RESOURCE_MONITOR_STARTED: AtomicBool = AtomicBool::new(false);

/// Record one completed Dock draw for the next resource telemetry sample.
pub fn increment_frame_counter() {
    FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Calculate average Dock draw rate since the preceding resource sample.
pub fn get_fps() -> f64 {
    let now = Instant::now();
    let frames = FRAME_COUNT.load(Ordering::Relaxed);
    let mut previous = FPS_SAMPLE.lock().unwrap_or_else(|error| error.into_inner());
    let sample = previous.replace((now, frames));
    sample
        .and_then(|(previous_time, previous_frames)| {
            let elapsed = now.saturating_duration_since(previous_time).as_secs_f64();
            (elapsed > 0.0).then(|| frames.saturating_sub(previous_frames) as f64 / elapsed)
        })
        .unwrap_or(0.0)
}

fn configured_refresh_interval() -> Duration {
    let seconds = std::env::var("DOCK_RESOURCE_INTERVAL_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_REFRESH_INTERVAL.as_secs())
        .clamp(MIN_REFRESH_INTERVAL_SECS, MAX_REFRESH_INTERVAL_SECS);
    Duration::from_secs(seconds)
}

fn resource_profile_enabled(value: Option<&str>) -> bool {
    value == Some("1")
}

fn parse_proc_kib_field(contents: &str, field_name: &str) -> Option<u64> {
    contents.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name != field_name {
            return None;
        }
        let mut parts = value.split_whitespace();
        let kib = parts.next()?.parse::<u64>().ok()?;
        (parts.next() == Some("kB")).then(|| kib.saturating_mul(1024))
    })
}

fn query_pss_bytes() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    parse_proc_kib_field(&contents, "Pss")
}

fn query_rss_bytes() -> Option<u64> {
    let contents = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_kib_field(&contents, "VmRSS")
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct GpuProcessMetrics {
    gpu_util_percent: Option<f32>,
    vram_bytes: Option<u64>,
}

fn parse_pmon_number(value: &str) -> Option<f32> {
    let value = value.strip_suffix('%').unwrap_or(value);
    value
        .parse::<f32>()
        .ok()
        .filter(|number| number.is_finite())
}

fn parse_nvidia_pmon(contents: &str, target_pid: u32) -> Option<GpuProcessMetrics> {
    let mut found_process = false;
    let mut metrics = GpuProcessMetrics::default();
    for line in contents
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 10 || fields[1].parse::<u32>().ok() != Some(target_pid) {
            continue;
        }
        found_process = true;
        let gpu_util = parse_pmon_number(fields[3]);
        metrics.gpu_util_percent = match (metrics.gpu_util_percent, gpu_util) {
            (Some(current), Some(next)) => Some(current + next),
            (None, value) | (value, None) => value,
        };
        if let Ok(memory_mib) = fields[9].parse::<u64>() {
            let memory_bytes = memory_mib.saturating_mul(1024 * 1024);
            metrics.vram_bytes = Some(
                metrics
                    .vram_bytes
                    .unwrap_or_default()
                    .saturating_add(memory_bytes),
            );
        }
    }
    found_process.then_some(metrics)
}

fn query_nvidia_process_metrics(pid: u32) -> Option<GpuProcessMetrics> {
    let output = Command::new("nvidia-smi")
        .args(["pmon", "-c", "1", "-s", "um"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_nvidia_pmon(&String::from_utf8_lossy(&output.stdout), pid)
}

fn is_local_memory_region(region: &str) -> bool {
    region == "vram"
        || region == "local"
        || region.starts_with("local")
        || region.starts_with("lmem")
        || region.starts_with("device")
}

fn parse_drm_memory_bytes(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let amount = parts.next()?.parse::<u64>().ok()?;
    match parts.next() {
        None => Some(amount),
        Some("KiB") => Some(amount.saturating_mul(1024)),
        Some("MiB") => Some(amount.saturating_mul(1024 * 1024)),
        Some(_) => None,
    }
}

fn parse_drm_vram_fdinfo(contents: &str) -> Option<u64> {
    let mut regions = HashMap::<&str, (Option<u64>, Option<u64>)>::new();
    for line in contents.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (region, resident) = if let Some(region) = key.strip_prefix("drm-resident-") {
            (region, true)
        } else if let Some(region) = key.strip_prefix("drm-memory-") {
            (region, false)
        } else {
            continue;
        };
        if !is_local_memory_region(region) {
            continue;
        }
        let Some(bytes) = parse_drm_memory_bytes(value) else {
            continue;
        };
        let memory = regions.entry(region).or_default();
        let slot = if resident {
            &mut memory.0
        } else {
            &mut memory.1
        };
        *slot = Some(bytes);
    }

    (!regions.is_empty()).then(|| {
        regions
            .into_values()
            .map(|(resident, legacy)| resident.or(legacy).unwrap_or_default())
            .fold(0_u64, u64::saturating_add)
    })
}

fn drm_client_identity(contents: &str) -> Option<String> {
    let mut driver = None;
    let mut device = None;
    let mut client = None;
    for line in contents.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key {
            "drm-driver" => driver = Some(value.trim()),
            "drm-pdev" => device = Some(value.trim()),
            "drm-client-id" => client = Some(value.trim()),
            _ => {}
        }
    }
    Some(format!("{}:{}:{}", driver?, device?, client?))
}

fn query_drm_vram_bytes() -> Option<u64> {
    let entries = std::fs::read_dir("/proc/self/fdinfo").ok()?;
    let mut seen_clients = HashSet::new();
    let mut total_bytes = 0_u64;
    let mut found = false;
    for entry in entries.flatten() {
        let Ok(contents) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(bytes) = parse_drm_vram_fdinfo(&contents) else {
            continue;
        };
        if let Some(identity) = drm_client_identity(&contents) {
            if !seen_clients.insert(identity) {
                continue;
            }
        }
        found = true;
        total_bytes = total_bytes.saturating_add(bytes);
    }
    found.then_some(total_bytes)
}

fn query_gpu_process_metrics(pid: u32) -> GpuProcessMetrics {
    let drm_vram = query_drm_vram_bytes();
    let nvidia = query_nvidia_process_metrics(pid);
    GpuProcessMetrics {
        gpu_util_percent: nvidia.and_then(|metrics| metrics.gpu_util_percent),
        vram_bytes: drm_vram.or_else(|| nvidia.and_then(|metrics| metrics.vram_bytes)),
    }
}

fn format_mib(bytes: Option<u64>) -> String {
    bytes
        .map(|bytes| format!("{:.1}MiB", bytes as f64 / (1024.0 * 1024.0)))
        .unwrap_or_else(|| "N/A".to_owned())
}

/// Start one background sampler for this process when explicitly enabled.
///
/// Sampling is disabled unless `DOCK_RESOURCE_PROFILE=1`. The first CPU sample
/// follows a one-second warm-up. Subsequent samples run at
/// `DOCK_RESOURCE_INTERVAL_SECS` (10 seconds by default); procfs and optional
/// NVIDIA queries never run on the Wayland or renderer thread. Output is written
/// directly to stderr when enabled.
pub fn start_resource_monitor() {
    if !resource_profile_enabled(std::env::var("DOCK_RESOURCE_PROFILE").ok().as_deref())
        || RESOURCE_MONITOR_STARTED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let result = thread::Builder::new()
        .name("dock-resource-profiler".to_owned())
        .spawn(run_resource_monitor);
    if let Err(error) = result {
        RESOURCE_MONITOR_STARTED.store(false, Ordering::Relaxed);
        eprintln!("[RESOURCE] failed to start process sampler: {error}");
    }
}

fn run_resource_monitor() {
    let Ok(mut sys) = System::new_with_specifics(
        sysinfo::RefreshKind::nothing()
            .with_processes(ProcessRefreshKind::nothing().with_cpu().with_memory()),
    ) else {
        eprintln!("[RESOURCE] failed to initialize process sampler");
        return;
    };
    let Ok(pid) = sysinfo::get_current_pid() else {
        eprintln!("[RESOURCE] failed to determine current process ID");
        return;
    };

    thread::sleep(Duration::from_secs(1));
    let interval = configured_refresh_interval();
    loop {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        let Some(process) = sys.process(pid) else {
            return;
        };

        let rss_bytes = query_rss_bytes().unwrap_or_else(|| process.memory());
        let pss_bytes = query_pss_bytes();
        let gpu = query_gpu_process_metrics(pid.as_u32());
        let fps = get_fps();
        let fps_field = if fps > 0.0 {
            format!(" fps={fps:.1}")
        } else {
            Default::default()
        };
        let gpu_util = gpu
            .gpu_util_percent
            .map(|percent| format!("{percent:.1}%"))
            .unwrap_or_else(|| "N/A".to_owned());

        eprintln!(
            "[RESOURCE] pid={} cpu={:.1}% ram_rss={} ram_pss={} gpu_process={} vram_process={}{}",
            pid.as_u32(),
            process.cpu_usage(),
            format_mib(Some(rss_bytes)),
            format_mib(pss_bytes),
            gpu_util,
            format_mib(gpu.vram_bytes),
            fps_field,
        );
        thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        format_mib, parse_drm_vram_fdinfo, parse_nvidia_pmon, parse_proc_kib_field,
        resource_profile_enabled, GpuProcessMetrics,
    };

    #[test]
    fn resource_telemetry_requires_explicit_opt_in() {
        assert!(!resource_profile_enabled(None));
        assert!(!resource_profile_enabled(Some("0")));
        assert!(!resource_profile_enabled(Some("true")));
        assert!(resource_profile_enabled(Some("1")));
    }

    #[test]
    fn proc_status_memory_fields_are_converted_from_kibibytes() {
        let status = "Name:\tdock\nVmRSS:\t  2048 kB\n";
        assert_eq!(parse_proc_kib_field(status, "VmRSS"), Some(2 * 1024 * 1024));
        assert_eq!(parse_proc_kib_field(status, "Pss"), None);
    }

    #[test]
    fn drm_fdinfo_prefers_resident_memory_and_excludes_system_memory() {
        let fdinfo = "drm-driver: amdgpu\ndrm-memory-vram: 8 MiB\ndrm-resident-vram: 5 MiB\ndrm-memory-gtt: 12 MiB\ndrm-resident-lmem0: 1024 KiB\n";
        assert_eq!(
            parse_drm_vram_fdinfo(fdinfo),
            Some(5 * 1024 * 1024 + 1024 * 1024)
        );
        assert_eq!(
            parse_drm_vram_fdinfo("drm-driver: i915\ndrm-memory-system: 4096\n"),
            None
        );
    }

    #[test]
    fn nvidia_pmon_uses_the_process_id_and_framebuffer_column() {
        let pmon = "# gpu pid type sm mem enc dec jpg ofa fb ccpm command\n0 1234 G 6 4 - - - - 14 0 dock\n0 5678 G - - - - - - 9 0 other\n";
        assert_eq!(
            parse_nvidia_pmon(pmon, 1234),
            Some(GpuProcessMetrics {
                gpu_util_percent: Some(6.0),
                vram_bytes: Some(14 * 1024 * 1024),
            })
        );
        assert_eq!(parse_nvidia_pmon(pmon, 9999), None);
    }

    #[test]
    fn nvidia_pmon_sums_multiple_gpu_rows_and_handles_unavailable_counters() {
        let pmon = "0 1234 C 10 - - - - - 14 0 dock\n1 1234 G 20 - - - - - 2 0 dock\n";
        assert_eq!(
            parse_nvidia_pmon(pmon, 1234),
            Some(GpuProcessMetrics {
                gpu_util_percent: Some(30.0),
                vram_bytes: Some(16 * 1024 * 1024),
            })
        );
    }

    #[test]
    fn unavailable_process_metrics_remain_explicit() {
        assert_eq!(format_mib(None), "N/A");
        assert_eq!(format_mib(Some(1024 * 1024)), "1.0MiB");
    }
}
