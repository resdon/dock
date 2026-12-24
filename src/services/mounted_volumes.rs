//! Low-frequency discovery of mounted, capacity-bearing storage volumes.
//!
//! The scanner reads Linux `/proc/self/mountinfo` and queries each eligible
//! mount with `statvfs`. Call [`spawn_mounted_volume_monitor`] to keep filesystem
//! calls off the Wayland/render thread and receive only changed snapshots.

use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Default delay between mount/capacity scans.
pub const DEFAULT_SCAN_INTERVAL: Duration = Duration::from_secs(1);

/// Broad storage class used to select a small representative drive icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    /// Local disk, partition, or other block-backed filesystem.
    Disk,
    /// Mount point conventionally used for removable media.
    Removable,
    /// ISO-9660 or UDF optical media.
    Optical,
    /// Supported remote or userspace storage filesystem.
    Remote,
}

/// Capacity numbers reported for a mounted filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeCapacity {
    /// Total filesystem size in bytes.
    pub total_bytes: u64,
    /// Bytes unavailable to an unprivileged user, derived as total minus available.
    pub used_bytes: u64,
    /// Bytes available to the current user, using `statvfs.f_bavail`.
    pub free_bytes: u64,
}

/// One mounted storage filesystem and its current capacity snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountedVolume {
    /// Stable key formed from the decoded source and mount path.
    pub id: String,
    /// Short display name derived from the mount point or device source.
    pub name: String,
    /// Decoded source field from mountinfo, such as a `/dev` path or server share.
    pub source: String,
    /// Decoded absolute mount path.
    pub mount_point: String,
    /// Filesystem type reported by the kernel.
    pub filesystem: String,
    /// Capacity is absent if the mount cannot be queried or reports zero size.
    pub capacity: Option<VolumeCapacity>,
    /// Broad icon category; it does not claim to detect hardware removability.
    pub kind: VolumeKind,
}

/// Starts a cancellable background mount/capacity monitor.
///
/// The channel should be bounded to one item. The supplied eventfd is signaled
/// after a changed snapshot is successfully queued, allowing an event loop to
/// sleep until either Wayland or the monitor has work. The requested scan
/// interval is clamped to at least 100 milliseconds to avoid busy scanning.
/// The returned handle can wake the worker for an immediate user-requested scan.
///
/// # Threading
/// Filesystem enumeration and `statvfs` calls run on the monitor thread.
/// Dropping the returned monitor requests shutdown and interrupts its scheduled
/// wait. An in-progress filesystem syscall is allowed to finish asynchronously
/// so a slow remote mount cannot block the caller's shutdown path.
pub fn spawn_mounted_volume_monitor(
    sender: SyncSender<Result<Vec<MountedVolume>, String>>,
    notify_fd: Arc<OwnedFd>,
    interval: Duration,
) -> io::Result<MountedVolumeMonitor> {
    let interval = interval.max(Duration::from_millis(100));
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    let worker = thread::Builder::new()
        .name("mounted-volume-monitor".to_owned())
        .spawn(move || {
            let mut last_snapshot: Option<Vec<MountedVolume>> = None;
            let mut last_error: Option<String> = None;
            while !worker_stop.load(Ordering::Acquire) {
                match scan_mounted_volumes() {
                    Ok(snapshot) => {
                        if last_error.is_some() || last_snapshot.as_ref() != Some(&snapshot) {
                            match sender.try_send(Ok(snapshot.clone())) {
                                Ok(()) => {
                                    last_snapshot = Some(snapshot);
                                    last_error = None;
                                    signal_eventfd(&notify_fd);
                                }
                                Err(TrySendError::Full(_)) => {}
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                        }
                    }
                    Err(error) => {
                        let error = error.to_string();
                        if last_error.as_ref() != Some(&error) {
                            match sender.try_send(Err(error.clone())) {
                                Ok(()) => {
                                    last_error = Some(error);
                                    signal_eventfd(&notify_fd);
                                }
                                Err(TrySendError::Full(_)) => {}
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                        }
                    }
                }
                thread::park_timeout(interval);
            }
        })?;

    Ok(MountedVolumeMonitor {
        stop,
        worker: Some(worker),
    })
}

/// Owns the background scanner and stops it when dropped.
pub struct MountedVolumeMonitor {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl MountedVolumeMonitor {
    /// Wakes the background worker to scan mounts and capacity immediately.
    ///
    /// If a scan is already in progress, the wake is remembered and causes a
    /// follow-up scan as soon as the worker reaches its wait point.
    pub fn request_refresh(&self) {
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }
}

impl Drop for MountedVolumeMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            drop(worker);
        }
    }
}

/// Reads mountinfo and returns eligible storage mounts with best-effort capacity.
pub fn scan_mounted_volumes() -> io::Result<Vec<MountedVolume>> {
    let mountinfo = std::fs::read("/proc/self/mountinfo")?;
    let mountinfo = String::from_utf8_lossy(&mountinfo);
    let mut volumes = Vec::new();
    let mut seen = HashSet::new();

    for (filesystem, source, mount_point) in parse_mountinfo(&mountinfo) {
        let Some(kind) = classify_storage(&filesystem, &source, &mount_point) else {
            continue;
        };
        let id = format!("{source}\n{mount_point}");
        if !seen.insert(id.clone()) {
            continue;
        }
        let capacity = capacity_at(&mount_point);
        volumes.push(MountedVolume {
            id,
            name: volume_name(&source, &mount_point),
            source,
            mount_point,
            filesystem,
            capacity,
            kind,
        });
    }

    sort_volumes(&mut volumes);
    Ok(volumes)
}

fn sort_volumes(volumes: &mut [MountedVolume]) {
    volumes.sort_by(|left, right| {
        let left_root = left.mount_point != "/";
        let right_root = right.mount_point != "/";
        left_root
            .cmp(&right_root)
            .then_with(|| volume_kind_order(left.kind).cmp(&volume_kind_order(right.kind)))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.mount_point.cmp(&right.mount_point))
    });
}

fn volume_kind_order(kind: VolumeKind) -> u8 {
    match kind {
        VolumeKind::Disk => 0,
        VolumeKind::Removable => 1,
        VolumeKind::Optical => 2,
        VolumeKind::Remote => 3,
    }
}

/// Formats byte counts with IEC units and one decimal place above bytes.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn parse_mountinfo(contents: &str) -> Vec<(String, String, String)> {
    contents
        .lines()
        .filter_map(|line| {
            let (mount_fields, filesystem_fields) = line.split_once(" - ")?;
            let mount_fields = mount_fields.split_whitespace().collect::<Vec<_>>();
            let filesystem_fields = filesystem_fields.split_whitespace().collect::<Vec<_>>();
            if mount_fields.len() < 5 || filesystem_fields.len() < 2 {
                return None;
            }
            Some((
                filesystem_fields[0].to_owned(),
                decode_mount_field(filesystem_fields[1]),
                decode_mount_field(mount_fields[4]),
            ))
        })
        .collect()
}

fn decode_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let octal = &bytes[index + 1..index + 4];
            if octal.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                let value = u16::from(octal[0] - b'0') * 64
                    + u16::from(octal[1] - b'0') * 8
                    + u16::from(octal[2] - b'0');
                if value <= u8::MAX.into() {
                    decoded.push(value as u8);
                    index += 4;
                    continue;
                }
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn classify_storage(filesystem: &str, source: &str, mount_point: &str) -> Option<VolumeKind> {
    let filesystem = filesystem.to_ascii_lowercase();
    if matches!(
        filesystem.as_str(),
        "autofs"
            | "cgroup"
            | "cgroup2"
            | "configfs"
            | "debugfs"
            | "devpts"
            | "devtmpfs"
            | "efivarfs"
            | "fusectl"
            | "mqueue"
            | "proc"
            | "pstore"
            | "ramfs"
            | "securityfs"
            | "sysfs"
            | "tmpfs"
            | "tracefs"
            | "overlay"
            | "squashfs"
    ) {
        return None;
    }

    if matches!(filesystem.as_str(), "iso9660" | "udf") {
        return Some(VolumeKind::Optical);
    }
    if source.starts_with("/dev/") {
        return Some(
            if mount_point.starts_with("/run/media/") || mount_point.starts_with("/media/") {
                VolumeKind::Removable
            } else {
                VolumeKind::Disk
            },
        );
    }
    if matches!(filesystem.as_str(), "nfs" | "nfs4" | "cifs" | "smb3")
        || matches!(
            filesystem.as_str(),
            "fuse.rclone"
                | "fuse.sshfs"
                | "fuse.mtpfs"
                | "fuse.gocryptfs"
                | "fuse.encfs"
                | "fuseblk"
        )
    {
        return Some(VolumeKind::Remote);
    }
    None
}

fn volume_name(source: &str, mount_point: &str) -> String {
    if mount_point == "/" {
        return "System drive".to_owned();
    }
    if mount_point.starts_with("/run/media/") || mount_point.starts_with("/media/") {
        if let Some(label) = std::path::Path::new(mount_point).file_name() {
            return label.to_string_lossy().into_owned();
        }
    }
    if source.starts_with("/dev/") {
        if let Some(device) = std::path::Path::new(source).file_name() {
            return device.to_string_lossy().into_owned();
        }
    }
    if let Some(name) = std::path::Path::new(mount_point).file_name() {
        return name.to_string_lossy().into_owned();
    }
    source.to_owned()
}

fn capacity_at(mount_point: &str) -> Option<VolumeCapacity> {
    let path = CString::new(mount_point).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    let block_size = if stats.f_frsize == 0 {
        stats.f_bsize
    } else {
        stats.f_frsize
    };
    capacity_from_blocks(stats.f_blocks, block_size, stats.f_bavail)
}

fn capacity_from_blocks(
    blocks: u64,
    block_size: u64,
    available_blocks: u64,
) -> Option<VolumeCapacity> {
    let total_bytes = blocks.saturating_mul(block_size);
    if total_bytes == 0 {
        return None;
    }
    let free_bytes = available_blocks
        .min(blocks)
        .saturating_mul(block_size)
        .min(total_bytes);
    Some(VolumeCapacity {
        total_bytes,
        used_bytes: total_bytes.saturating_sub(free_bytes),
        free_bytes,
    })
}

fn signal_eventfd(fd: &OwnedFd) {
    let value: u64 = 1;
    unsafe {
        libc::write(
            fd.as_raw_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        capacity_from_blocks, classify_storage, decode_mount_field, format_bytes, parse_mountinfo,
        sort_volumes, MountedVolume, VolumeKind,
    };

    #[test]
    fn mountinfo_decodes_escaped_mount_paths_and_sources() {
        let entries = parse_mountinfo(
            "31 25 8:1 / /run/media/user/My\\040Disk rw,relatime - ext4 /dev/disk/by-label/My\\040Disk rw\n",
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "ext4");
        assert_eq!(entries[0].1, "/dev/disk/by-label/My Disk");
        assert_eq!(entries[0].2, "/run/media/user/My Disk");
    }

    #[test]
    fn storage_filter_excludes_pseudo_mounts_and_classifies_drives() {
        assert_eq!(classify_storage("tmpfs", "tmpfs", "/tmp"), None);
        assert_eq!(classify_storage("overlay", "overlay", "/"), None);
        assert_eq!(
            classify_storage("ext4", "/dev/nvme0n1p2", "/"),
            Some(VolumeKind::Disk)
        );
        assert_eq!(
            classify_storage("vfat", "/dev/sdb1", "/run/media/user/USB"),
            Some(VolumeKind::Removable)
        );
        assert_eq!(
            classify_storage("nfs4", "server:/share", "/mnt/share"),
            Some(VolumeKind::Remote)
        );
        assert_eq!(
            classify_storage("iso9660", "/dev/sr0", "/run/media/disc"),
            Some(VolumeKind::Optical)
        );
    }

    #[test]
    fn volume_order_prioritizes_local_drives_before_remote_cloud_mounts() {
        let volume = |name: &str, mount_point: &str, kind| MountedVolume {
            id: name.to_owned(),
            name: name.to_owned(),
            source: String::new(),
            mount_point: mount_point.to_owned(),
            filesystem: String::new(),
            capacity: None,
            kind,
        };
        let mut volumes = vec![
            volume("Cloud Drive", "/run/user/1000/rclone", VolumeKind::Remote),
            volume("External Disk", "/run/media/user/Work", VolumeKind::Disk),
            volume("System drive", "/", VolumeKind::Disk),
            volume("Optical Disc", "/run/media/user/disc", VolumeKind::Optical),
            volume("USB Drive", "/run/media/user/usb", VolumeKind::Removable),
            volume("Backup", "/mnt/Backup", VolumeKind::Remote),
        ];

        sort_volumes(&mut volumes);

        assert_eq!(
            volumes
                .iter()
                .map(|volume| volume.name.as_str())
                .collect::<Vec<_>>(),
            [
                "System drive",
                "External Disk",
                "USB Drive",
                "Optical Disc",
                "Backup",
                "Cloud Drive",
            ]
        );
    }

    #[test]
    fn capacity_and_human_readable_sizes_are_bounded_and_consistent() {
        assert_eq!(
            capacity_from_blocks(100, 4096, 25),
            Some(super::VolumeCapacity {
                total_bytes: 409_600,
                used_bytes: 307_200,
                free_bytes: 102_400,
            })
        );
        assert_eq!(capacity_from_blocks(0, 4096, 0), None);
        assert_eq!(
            capacity_from_blocks(10, 1024, 20).unwrap().free_bytes,
            10_240
        );
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1_073_741_824), "1.0 GiB");
        assert_eq!(format_bytes(u64::MAX), "16.0 EiB");
        assert_eq!(decode_mount_field("a\\134b\\011c"), "a\\b\tc");
        assert_eq!(decode_mount_field("a\\777b"), "a\\777b");
    }
}
