//! # Audio Monitor Service
//!
//! Monitors PipeWire/WirePlumber for audio device and media player state changes.
//!
//! Unlike the window capture service, this module uses CLI tools rather than direct
//! PipeWire API bindings, because audio mixing is event-driven with infrequent
//! changes — CLI tools are simpler and more stable across WirePlumber versions.
//!
//! ## Architecture
//!
//! ```text
//!  ┌──────────────┐     channel      ┌──────────────────┐
//!  │  Dock UI     │ ◄─────────────── │ Audio Monitor     │
//!  │  (main loop) │   AudioSnapshot  │ Thread            │
//!  └──────┬───────┘                  └─────────┬────────┘
//!         │                                     │
//!         │  AudioAction                        │  wpctl status -n
//!         │  (volume/mute)                      │  wpctl list audio sinks/sources
//!         ▼                                     │  playerctl status/metadata
//!  ┌──────────────┐                            ▼
//!  │ User Input   │                  ┌──────────────────┐
//!  │ (slider/click)│                 │ wpctl / playerctl │
//!  └──────────────┘                  │ (subprocesses)    │
//!                                    └──────────────────┘
//! ```
//!
//! ## What it monitors
//!
//! - **Output devices** (sinks): volume, mute state, default marker
//! - **Input devices** (sources): volume, mute state, default marker
//! - **Active audio streams**: per-stream volume and mute; the first three
//!   receive an extra per-node volume query for compatibility with older `wpctl`
//!   output
//! - **MPRIS media players**: status, metadata (artist, title, duration), position
//!
//! ## User actions supported
//!
//! - Set output volume up to 153%, input volume up to 100%, and application
//!   streams up to 200%
//! - Toggle mute on any device or stream
//! - Change default output/input device
//! - Launch `pavucontrol` for advanced mixing
//! - Media controls: previous, play/pause, next
//!
//! ## Dependencies
//!
//! - `wpctl` (WirePlumber CLI) — queries and controls PipeWire nodes
//! - `pw-dump` (PipeWire CLI) — resolves application names for active streams
//! - `playerctl` (MPRIS controller) — media player status and controls
//! - `pavucontrol` (optional) — advanced volume control GUI

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::models::{
    AudioAction, AudioDevice, AudioSnapshot, AudioStream, MAX_OUTPUT_VOLUME, MAX_STREAM_VOLUME,
};

/// Spawn the audio monitor thread.
///
/// Runs all PipeWire/WirePlumber CLI calls (`wpctl`, `pw-dump`, `playerctl`) off
/// the Wayland/render thread so subprocess spawning never blocks rendering.
///
/// The monitor thread operates in two modes:
/// 1. **Polling**: runs `wpctl status -n` every 1.5s to detect external changes
///    (e.g., another app changing volume). Snapshots are sent only when they change.
/// 2. **Action processing**: receives `AudioAction` commands from the UI (volume
///    slider, mute toggle) and applies them via `wpctl`. Actions are coalesced
///    at ~40Hz so rapid slider motion doesn't spawn a subprocess per pointer event.
///    A full snapshot is refreshed once 120ms after the last action, rather than
///    after every slider update.
///
/// `wpctl` operates on PipeWire node IDs directly and is the authoritative
/// control path for a WirePlumber session.
pub fn spawn_audio_monitor(snapshot_tx: Sender<AudioSnapshot>, action_rx: Receiver<AudioAction>) {
    spawn_audio_monitor_inner(snapshot_tx, action_rx, None);
}

/// Spawn the audio monitor and signal an eventfd whenever a snapshot is sent.
///
/// This lets a Wayland UI wake immediately for the first audio snapshot rather
/// than waiting for its periodic poll timeout.
pub fn spawn_audio_monitor_with_notify_fd(
    snapshot_tx: Sender<AudioSnapshot>,
    action_rx: Receiver<AudioAction>,
    notify_fd: Arc<OwnedFd>,
) {
    spawn_audio_monitor_inner(snapshot_tx, action_rx, Some(notify_fd));
}

fn spawn_audio_monitor_inner(
    snapshot_tx: Sender<AudioSnapshot>,
    action_rx: Receiver<AudioAction>,
    notify_fd: Option<Arc<OwnedFd>>,
) {
    thread::Builder::new()
        .name("dock-pipewire-audio".into())
        .spawn(move || {
            let poll_interval = Duration::from_millis(1500);
            let action_interval = Duration::from_millis(24);
            let action_snapshot_delay = Duration::from_millis(120);
            let mut last_snapshot: Option<AudioSnapshot> = None;
            let mut stream_applications = HashMap::new();
            let mut pending_action: Option<AudioAction> = None;
            let mut action_due: Option<Instant> = None;
            let mut action_snapshot_due: Option<Instant> = None;
            let mut next_poll = Instant::now();

            loop {
                let now = Instant::now();
                let wait_until = [Some(next_poll), action_due, action_snapshot_due]
                    .into_iter()
                    .flatten()
                    .min()
                    .unwrap_or(next_poll);
                let wait = wait_until.saturating_duration_since(now);

                match action_rx.recv_timeout(wait) {
                    Ok(action) => {
                        if action_due.is_none() {
                            action_due = Some(Instant::now() + action_interval);
                        }
                        pending_action = Some(action);
                        let (poll_due, snapshot_due) =
                            defer_audio_snapshot(Instant::now(), next_poll, action_snapshot_delay);
                        next_poll = poll_due;
                        action_snapshot_due = Some(snapshot_due);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }

                // Coalesce rapid slider-motion events. The most recent value is
                // applied at up to ~40 Hz instead of spawning a wpctl process for
                // every pointer event on the Wayland thread.
                while let Ok(action) = action_rx.try_recv() {
                    if action_due.is_none() {
                        action_due = Some(Instant::now() + action_interval);
                    }
                    pending_action = Some(action);
                    let (poll_due, snapshot_due) =
                        defer_audio_snapshot(Instant::now(), next_poll, action_snapshot_delay);
                    next_poll = poll_due;
                    action_snapshot_due = Some(snapshot_due);
                }

                let now = Instant::now();
                let action_ready = action_due.is_some_and(|due| now >= due);
                let poll_ready = now >= next_poll;

                if poll_ready {
                    if let Some(applications) = read_pipewire_stream_applications() {
                        stream_applications = applications;
                    }
                }

                if action_ready {
                    if let Some(action) = pending_action.take() {
                        apply_action(action);
                        let (poll_due, snapshot_due) =
                            defer_audio_snapshot(Instant::now(), next_poll, action_snapshot_delay);
                        next_poll = poll_due;
                        action_snapshot_due = Some(snapshot_due);
                    }
                    action_due = None;
                }

                let now = Instant::now();
                if audio_snapshot_is_due(now, next_poll, action_snapshot_due) {
                    let snapshot = read_audio_snapshot(&stream_applications);
                    if last_snapshot.as_ref() != Some(&snapshot) {
                        if snapshot_tx.send(snapshot.clone()).is_err() {
                            break;
                        }
                        if let Some(notify_fd) = &notify_fd {
                            signal_audio_eventfd(notify_fd);
                        }
                        last_snapshot = Some(snapshot);
                    }
                    if poll_ready {
                        next_poll = Instant::now() + poll_interval;
                    }
                    action_snapshot_due = None;
                }
            }
        })
        .ok();
}

fn audio_snapshot_is_due(
    now: Instant,
    next_poll: Instant,
    action_snapshot_due: Option<Instant>,
) -> bool {
    now >= next_poll || action_snapshot_due.is_some_and(|due| now >= due)
}

fn defer_audio_snapshot(now: Instant, next_poll: Instant, delay: Duration) -> (Instant, Instant) {
    let snapshot_due = now + delay;
    (next_poll.max(snapshot_due), snapshot_due)
}

fn signal_audio_eventfd(notify_fd: &OwnedFd) {
    let value = 1_u64;
    let result = unsafe {
        libc::write(
            notify_fd.as_raw_fd(),
            (&value as *const u64).cast(),
            std::mem::size_of_val(&value),
        )
    };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::WouldBlock {
            tracing::debug!(%error, "Could not signal audio monitor eventfd");
        }
    }
}

/// Run a `wpctl` subprocess and return its stdout.
///
/// `wpctl` is the WirePlumber CLI tool that queries and controls PipeWire nodes.
/// Returns an error string if the command fails or returns a non-zero exit code.
fn run_wpctl(args: &[String]) -> Result<String, String> {
    let output = Command::new("wpctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not start wpctl: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Apply a user audio action by executing the corresponding CLI command.
///
/// Maps `AudioAction` variants to `wpctl` or `playerctl` commands:
/// - Output volume changes use a 1.53 limit; input uses 1.0; streams use 2.0.
/// - Mute changes → `wpctl set-mute <node> <0|1>`
/// - Device switching → `wpctl set-default <node>`
/// - Media controls → `playerctl <previous|play-pause|next>`
/// - Mixer launch → spawns `pavucontrol` as a detached process
fn apply_action(action: AudioAction) {
    let result = match action {
        AudioAction::SetOutputVolume { node_id, volume } => {
            run_wpctl(&volume_action_args(node_id, volume, MAX_OUTPUT_VOLUME))
        }
        AudioAction::SetInputVolume { node_id, volume } => {
            run_wpctl(&volume_action_args(node_id, volume, 1.0))
        }
        AudioAction::SetStreamVolume { node_id, volume } => {
            run_wpctl(&volume_action_args(node_id, volume, MAX_STREAM_VOLUME))
        }
        AudioAction::SetOutputMute { node_id, muted }
        | AudioAction::SetInputMute { node_id, muted }
        | AudioAction::SetStreamMute { node_id, muted } => run_wpctl(&[
            "set-mute".into(),
            node_id.to_string(),
            if muted { "1".into() } else { "0".into() },
        ]),
        AudioAction::SetDefaultOutput { node_id } | AudioAction::SetDefaultInput { node_id } => {
            run_wpctl(&["set-default".into(), node_id.to_string()])
        }
        AudioAction::LaunchMixer => {
            let launched = Command::new("pavucontrol")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            launched
                .map(|_| String::new())
                .map_err(|e| format!("could not launch pavucontrol: {e}"))
        }
        AudioAction::MediaControl(control) => {
            let verb = match control {
                crate::models::MediaControl::Previous => "previous",
                crate::models::MediaControl::PlayPause => "play-pause",
                crate::models::MediaControl::Next => "next",
            };
            Command::new("playerctl")
                .arg(verb)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|_| String::new())
                .map_err(|e| format!("could not control MPRIS player with playerctl: {e}"))
        }
    };
    if let Err(error) = result {
        eprintln!("Audio action failed: {error}");
    }
}

fn volume_action_args(node_id: u32, volume: f32, limit: f32) -> [String; 5] {
    [
        "set-volume".into(),
        node_id.to_string(),
        format!("{:.3}", volume.clamp(0.0, limit)),
        "--limit".into(),
        format!("{limit:.2}"),
    ]
}

/// Current section while parsing `wpctl status` output.
///
/// The wpctl status output has distinct sections (Sinks, Sources, Streams,
/// Devices). This enum tracks which section the parser is currently in so
/// each node is categorized correctly.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    /// Not inside a recognized section
    None,
    /// Inside the "Sinks:" section (output devices)
    Outputs,
    /// Inside the "Sources:" section (input devices)
    Inputs,
    /// Inside the "Streams:" section (active audio streams)
    Streams,
}

/// Parse a `wpctl status` line to extract the node ID, name, and default marker.
///
/// wpctl lines look like: `            52. alsa_output.pci-0000_00_1f.3 [vol: 0.65]`
/// or with default marker: ` │  *   52. alsa_output.pci-0000_00_1f.3 [vol: 0.65]`
///
/// Returns `(node_id, name, is_default)` or `None` if the line doesn't match.
fn parse_node_id_and_payload(line: &str) -> Option<(u32, String, bool)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        let candidate = token.trim_end_matches('.');
        if token.ends_with('.')
            && !candidate.is_empty()
            && candidate.chars().all(|c| c.is_ascii_digit())
        {
            let id = candidate.parse::<u32>().ok()?;
            let name = tokens
                .iter()
                .skip(index + 1)
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            let is_default = tokens.iter().take(index).any(|part| *part == "*");
            return Some((id, name, is_default));
        }
    }
    None
}

/// Calculate the indentation level of a `wpctl status` tree row.
///
/// wpctl uses Unicode box-drawing characters (│, ├, └) for its tree format.
/// This function counts the whitespace after the tree prefix to determine
/// the nesting depth of a row.
fn status_row_indent(line: &str) -> usize {
    let trimmed = line.trim_start();
    let leading = line.chars().take_while(|ch| ch.is_whitespace()).count();
    if let Some(rest) = trimmed
        .strip_prefix('│')
        .or_else(|| trimmed.strip_prefix('├'))
        .or_else(|| trimmed.strip_prefix('└'))
    {
        rest.chars().take_while(|ch| ch.is_whitespace()).count()
    } else {
        leading
    }
}

/// Check if a `wpctl status` line is a top-level stream entry.
///
/// wpctl's tree format uses 12 leading spaces for first-level stream rows
/// and 17+ for their channel/port children. This distinguishes actual streams
/// (e.g., "Firefox") from their nested audio ports (e.g., "output_FL").
fn is_top_level_status_row(line: &str) -> bool {
    // wpctl's current tree format uses 12 leading spaces for first-level
    // stream rows and 17 for their channel/port children.
    status_row_indent(line) <= 12
}

/// Parse volume and mute state from a `wpctl status` line.
///
/// Extracts the volume percentage from `[vol: 0.65]` markers and checks
/// for `[MUTED]` or `muted` text. Returns `(volume, is_muted)` where
/// volume is clamped to [0.0, 1.0].
fn parse_volume(text: &str) -> (f32, bool) {
    let volume = text
        .find("[vol:")
        .and_then(|start| {
            let tail = &text[start + 5..];
            let end = tail.find(']')?;
            tail[..end].trim().parse::<f32>().ok()
        })
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let muted = text.to_ascii_lowercase().contains("muted");
    (volume, muted)
}

/// Clean a node name by removing volume and mute metadata.
///
/// Strips `[vol: ...]` and `[MUTED]` suffixes from the raw name.
/// Returns "Unknown device" if the result is empty.
fn clean_node_name(value: &str) -> String {
    let without_volume = value.split("[vol:").next().unwrap_or(value);
    let value = without_volume
        .split("[MUTED]")
        .next()
        .unwrap_or(without_volume)
        .trim();
    if value.is_empty() {
        "Unknown device".into()
    } else {
        value.to_string()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PipeWireStreamApplication {
    name: Option<String>,
    application_id: Option<String>,
    process_id: Option<u32>,
    window_title: Option<String>,
}

fn parse_pipewire_stream_applications(dump: &str) -> HashMap<u32, PipeWireStreamApplication> {
    let Ok(objects) = serde_json::from_str::<Vec<serde_json::Value>>(dump) else {
        return HashMap::new();
    };

    let client_names = objects
        .iter()
        .filter_map(|object| {
            if object.get("type")?.as_str()? != "PipeWire:Interface:Client" {
                return None;
            }
            let id = u32::try_from(object.get("id")?.as_u64()?).ok()?;
            let properties = object.get("info")?.get("props")?;
            let name = non_generic_application_name(properties.get("application.name"))
                .or_else(|| process_binary_display_name(properties))?;
            Some((
                id,
                PipeWireStreamApplication {
                    name: Some(name),
                    application_id: pipewire_application_id(properties),
                    process_id: pipewire_process_id(properties),
                    window_title: pipewire_window_title(properties),
                },
            ))
        })
        .collect::<HashMap<_, _>>();

    objects
        .into_iter()
        .filter_map(|object| {
            if object.get("type")?.as_str()? != "PipeWire:Interface:Node" {
                return None;
            }
            let id = u32::try_from(object.get("id")?.as_u64()?).ok()?;
            let properties = object.get("info")?.get("props")?;
            let media_class = properties.get("media.class")?.as_str()?;
            if !media_class.starts_with("Stream/") || !media_class.ends_with("/Audio") {
                return None;
            }
            let client_application = properties
                .get("client.id")
                .and_then(serde_json::Value::as_u64)
                .and_then(|client_id| u32::try_from(client_id).ok())
                .and_then(|client_id| client_names.get(&client_id));
            let name = non_generic_application_name(properties.get("application.name"))
                .or_else(|| process_binary_display_name(properties))
                .or_else(|| client_application.and_then(|application| application.name.clone()))
                .or_else(|| non_generic_application_name(properties.get("node.name")))?;
            let application_id = pipewire_application_id(properties).or_else(|| {
                client_application.and_then(|application| application.application_id.clone())
            });
            let process_id = pipewire_process_id(properties)
                .or_else(|| client_application.and_then(|application| application.process_id));
            let window_title = pipewire_window_title(properties).or_else(|| {
                client_application.and_then(|application| application.window_title.clone())
            });
            Some((
                id,
                PipeWireStreamApplication {
                    name: Some(name),
                    application_id,
                    process_id,
                    window_title,
                },
            ))
        })
        .collect()
}

fn non_generic_application_name(value: Option<&serde_json::Value>) -> Option<String> {
    non_generic_name(value?.as_str()?)
}

fn non_generic_name(value: &str) -> Option<String> {
    let name = value.trim();
    if name.is_empty()
        || ["dock", "unknown", "unknown application"]
            .iter()
            .any(|generic| name.eq_ignore_ascii_case(generic))
    {
        None
    } else {
        Some(name.to_owned())
    }
}

fn process_binary_display_name(properties: &serde_json::Value) -> Option<String> {
    let binary = process_binary_name(properties)?;
    let mut chars = binary.chars();
    let first = chars.next()?;
    let display_name = first.to_uppercase().chain(chars).collect::<String>();
    non_generic_name(&display_name)
}

fn process_binary_name(properties: &serde_json::Value) -> Option<String> {
    let binary = properties
        .get("application.process.binary")?
        .as_str()?
        .trim()
        .rsplit('/')
        .next()?
        .trim();
    non_generic_name(binary)
}

fn pipewire_application_id(properties: &serde_json::Value) -> Option<String> {
    properties
        .get("application.id")
        .and_then(serde_json::Value::as_str)
        .and_then(non_generic_name)
        .or_else(|| process_binary_name(properties))
}

fn pipewire_process_id(properties: &serde_json::Value) -> Option<u32> {
    properties
        .get("application.process.id")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str()?.parse::<u64>().ok())
        })
        .and_then(|process_id| u32::try_from(process_id).ok())
}

fn pipewire_window_title(properties: &serde_json::Value) -> Option<String> {
    properties
        .get("window.title")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
}

fn read_pipewire_stream_applications() -> Option<HashMap<u32, PipeWireStreamApplication>> {
    let output = Command::new("pw-dump")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(parse_pipewire_stream_applications(
        &String::from_utf8_lossy(&output.stdout),
    ))
}

fn stream_display_name(
    id: u32,
    raw_name: &str,
    applications: &HashMap<u32, PipeWireStreamApplication>,
) -> Option<String> {
    if is_portal_capture_stream_name(raw_name) || is_audio_channel_route_name(raw_name) {
        return None;
    }

    applications
        .get(&id)
        .and_then(|application| application.name.as_deref())
        .and_then(non_generic_name)
        .or_else(|| non_generic_name(&clean_node_name(raw_name)))
        .filter(|name| !is_portal_capture_stream_name(name) && !is_audio_channel_route_name(name))
}

fn is_portal_capture_stream_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("xdg-desktop-portal-wlr") && name.contains(":capture_")
}

fn is_audio_channel_route_name(name: &str) -> bool {
    let route = name.split('>').next().unwrap_or(name).trim();
    let port = route
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let Some((direction, channel)) = port.split_once('_') else {
        return false;
    };
    if !["input", "output", "capture", "playback"].contains(&direction) {
        return false;
    }

    name.contains('>')
        || (!channel.is_empty() && channel.chars().all(|character| character.is_ascii_digit()))
        || matches!(
            channel,
            "fl" | "fr" | "fc" | "lfe" | "rl" | "rr" | "sl" | "sr" | "bl" | "br" | "mono"
        )
}

/// Parse the tab-separated output of `wpctl list audio sinks/sources`.
///
/// WirePlumber 0.5+ provides this machine-readable format for device discovery.
/// Each line: `<id>\t<name>\t<description>\t[*]`
fn parse_wpctl_list(text: &str) -> Vec<AudioDevice> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
            if fields.len() < 2 {
                return None;
            }
            let id = fields.first()?.parse::<u32>().ok()?;
            let name = fields.get(1).copied().unwrap_or_default();
            if name.is_empty() {
                return None;
            }
            let is_default = fields.contains(&"*");
            Some(AudioDevice {
                id,
                name: name.to_string(),
                volume: 1.0,
                muted: false,
                is_default,
            })
        })
        .collect()
}

/// Read the device list for a specific kind ("sinks" or "sources").
///
/// Uses `wpctl list audio <kind>` which provides tab-separated output.
/// Returns `None` if the command fails or returns no devices.
fn read_device_list(kind: &str) -> Option<Vec<AudioDevice>> {
    let output = run_wpctl(&["list".into(), "audio".into(), kind.into()]).ok()?;
    let devices = parse_wpctl_list(&output);
    (!devices.is_empty()).then_some(devices)
}

/// Read the current volume and mute state for a specific PipeWire node.
///
/// Uses `wpctl get-volume <node_id>` for accurate per-node readings.
/// Falls back to `(1.0, false)` if the command fails.
fn read_node_volume(node_id: u32) -> (f32, bool) {
    let Ok(output) = run_wpctl(&["get-volume".into(), node_id.to_string()]) else {
        return (1.0, false);
    };
    parse_node_volume(&output, 1.0)
}

fn read_output_volume(node_id: u32) -> (f32, bool) {
    let Ok(output) = run_wpctl(&["get-volume".into(), node_id.to_string()]) else {
        return (1.0, false);
    };
    parse_node_volume(&output, MAX_OUTPUT_VOLUME)
}

fn read_stream_volume(node_id: u32) -> (f32, bool) {
    let Ok(output) = run_wpctl(&["get-volume".into(), node_id.to_string()]) else {
        return (1.0, false);
    };
    parse_node_volume(&output, MAX_STREAM_VOLUME)
}

fn parse_node_volume(output: &str, limit: f32) -> (f32, bool) {
    let volume = output
        .split_whitespace()
        .find_map(|part| part.parse::<f32>().ok().filter(|value| value.is_finite()))
        .unwrap_or(1.0)
        .clamp(0.0, limit);
    (volume, output.to_ascii_lowercase().contains("muted"))
}

/// Read a complete snapshot of the current audio state.
///
/// Combines data from multiple sources:
/// 1. `wpctl status -n` — parses sinks, sources, and streams
/// 2. `wpctl list audio sinks/sources` — device discovery (WirePlumber 0.5+)
/// 3. `wpctl get-volume` — accurate per-node volume readings
/// 4. `playerctl` — MPRIS media player status and metadata
///
/// The snapshot is sent to the main loop only when it changes, avoiding
/// unnecessary redraws. All active streams are retained for per-app controls;
/// the first three are individually queried for precise volume values.
fn read_audio_snapshot(
    stream_applications: &HashMap<u32, PipeWireStreamApplication>,
) -> AudioSnapshot {
    let status = match run_wpctl(&["status".into(), "-n".into()]) {
        Ok(status) => status,
        Err(error) => {
            return AudioSnapshot {
                available: false,
                error: Some(error),
                ..AudioSnapshot::default()
            }
        }
    };

    let mut snapshot = AudioSnapshot {
        available: true,
        ..AudioSnapshot::default()
    };
    let mut section = Section::None;
    for line in status.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("sinks:") {
            section = Section::Outputs;
            continue;
        } else if lower.contains("sources:") {
            section = Section::Inputs;
            continue;
        } else if lower.contains("streams:") {
            section = Section::Streams;
            continue;
        } else if lower.contains("devices:")
            || lower.contains("filters:")
            || lower.contains("sink endpoints:")
            || lower.contains("source endpoints:")
        {
            section = Section::None;
            continue;
        }

        let Some((id, raw_name, is_default)) = parse_node_id_and_payload(line) else {
            continue;
        };
        if raw_name.is_empty() {
            continue;
        }
        let (volume, muted) = parse_volume(line);
        match section {
            Section::Outputs => snapshot.outputs.push(AudioDevice {
                id,
                name: clean_node_name(&raw_name),
                volume,
                muted,
                is_default,
            }),
            Section::Inputs => snapshot.inputs.push(AudioDevice {
                id,
                name: clean_node_name(&raw_name),
                volume,
                muted,
                is_default,
            }),
            // Stream entries are top-level children of the Streams section;
            // their channel/port rows are nested more deeply and are skipped.
            // Do not require `[vol: ...]`: some wpctl versions omit it when
            // `status --name` is used, and volume is queried by node ID below.
            Section::Streams if is_top_level_status_row(line) => {
                let Some(name) = stream_display_name(id, &raw_name, stream_applications) else {
                    continue;
                };
                snapshot.streams.push(AudioStream {
                    id,
                    name,
                    application_id: stream_applications
                        .get(&id)
                        .and_then(|application| application.application_id.clone()),
                    process_id: stream_applications
                        .get(&id)
                        .and_then(|application| application.process_id),
                    window_title: stream_applications
                        .get(&id)
                        .and_then(|application| application.window_title.clone()),
                    volume,
                    muted,
                })
            }
            _ => {}
        }
    }

    // WirePlumber 0.5 provides a tab-separated list command specifically for
    // application consumption. Prefer it for device discovery; the tree parser
    // above remains a compatibility fallback for older wpctl builds.
    if let Some(outputs) = read_device_list("sinks") {
        snapshot.outputs = outputs;
    }
    if let Some(inputs) = read_device_list("sources") {
        snapshot.inputs = inputs;
    }

    if let Some(device) = snapshot
        .outputs
        .iter()
        .find(|device| device.is_default)
        .or_else(|| snapshot.outputs.first())
    {
        snapshot.default_output = Some(device.id);
        (snapshot.output_volume, snapshot.output_muted) = read_output_volume(device.id);
    }
    if let Some(device) = snapshot
        .inputs
        .iter()
        .find(|device| device.is_default)
        .or_else(|| snapshot.inputs.first())
    {
        snapshot.default_input = Some(device.id);
        (snapshot.input_volume, snapshot.input_muted) = read_node_volume(device.id);
    }
    if snapshot.default_output.is_none() {
        let (volume, muted) = query_default_volume("@DEFAULT_AUDIO_SINK@", MAX_OUTPUT_VOLUME);
        snapshot.output_volume = volume;
        snapshot.output_muted = muted;
    }
    if snapshot.default_input.is_none() {
        let (volume, muted) = query_default_volume("@DEFAULT_AUDIO_SOURCE@", 1.0);
        snapshot.input_volume = volume;
        snapshot.input_muted = muted;
    }

    snapshot
        .outputs
        .sort_by_key(|d| (!d.is_default, d.name.to_lowercase()));
    snapshot
        .inputs
        .sort_by_key(|d| (!d.is_default, d.name.to_lowercase()));
    snapshot.streams.sort_by_key(|s| s.name.to_lowercase());
    for stream in snapshot.streams.iter_mut().take(3) {
        (stream.volume, stream.muted) = read_stream_volume(stream.id);
    }
    if let Ok(status) = Command::new("playerctl").arg("status").output() {
        if status.status.success() {
            snapshot.media_status =
                Some(String::from_utf8_lossy(&status.stdout).trim().to_string());
            if let Ok(metadata) = Command::new("playerctl")
                .args([
                    "metadata",
                    "--format",
                    "{{artist}}\t{{title}}\t{{mpris:length}}",
                ])
                .output()
            {
                if metadata.status.success() {
                    let values: Vec<String> = String::from_utf8_lossy(&metadata.stdout)
                        .trim_end()
                        .split('\t')
                        .map(str::to_string)
                        .collect();
                    snapshot.media_artist = values.first().filter(|s| !s.is_empty()).cloned();
                    snapshot.media_title = values.get(1).filter(|s| !s.is_empty()).cloned();
                    snapshot.media_duration_seconds = values
                        .get(2)
                        .and_then(|s| s.parse::<f64>().ok())
                        .map(|us| us / 1_000_000.0);
                }
            }
            if let Ok(position) = Command::new("playerctl").arg("position").output() {
                if position.status.success() {
                    snapshot.media_position_seconds = String::from_utf8_lossy(&position.stdout)
                        .trim()
                        .parse()
                        .ok();
                }
            }
        }
    }
    snapshot
}

/// Query the volume of a default alias node.
///
/// Used as a fallback when no explicit default device is found.
/// Targets like `@DEFAULT_AUDIO_SINK@` are resolved by PipeWire.
fn query_default_volume(target: &str, limit: f32) -> (f32, bool) {
    let Ok(output) = run_wpctl(&["get-volume".into(), target.into()]) else {
        return (1.0, false);
    };
    parse_node_volume(&output, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_list_rows() {
        let rows = "42\tBuilt-in Audio Analog Stereo\tAudio/Sink\t*\n43\tUSB Headset\tAudio/Sink\t";
        let parsed = parse_wpctl_list(rows);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, 42);
        assert!(parsed[0].is_default);
        assert_eq!(parsed[1].name, "USB Headset");
    }

    #[test]
    fn parses_stream_rows_without_volume_metadata_and_skips_ports() {
        let top_level = "            91. Firefox";
        let tree_top_level = " │  *   93. Discord";
        let child_port = "                 92. output_FL";
        let tree_child_port = " │             94. output_FR";
        assert!(is_top_level_status_row(top_level));
        assert!(is_top_level_status_row(tree_top_level));
        assert!(!is_top_level_status_row(child_port));
        assert!(!is_top_level_status_row(tree_child_port));
        let (id, name, _) = parse_node_id_and_payload(top_level).unwrap();
        assert_eq!(id, 91);
        assert_eq!(name, "Firefox");
    }

    #[test]
    fn rejects_pipewire_channel_routes_as_application_streams() {
        let names = HashMap::new();
        assert_eq!(
            stream_display_name(
                118,
                "output_FL > ALC887-VD Analog:playback_FL (active)",
                &names
            ),
            None
        );
        assert_eq!(stream_display_name(119, "output_FR", &names), None);
        assert_eq!(
            stream_display_name(91, "Firefox", &names),
            Some("Firefox".to_owned())
        );
    }

    #[test]
    fn rejects_numbered_input_ports_as_application_streams() {
        assert_eq!(stream_display_name(120, "input_1", &HashMap::new()), None);
    }

    #[test]
    fn action_updates_defer_full_snapshot_until_the_interaction_settles() {
        let now = Instant::now();
        let delay = Duration::from_millis(120);
        let stale_poll = now - Duration::from_secs(1);
        let (next_poll, refresh_due) = defer_audio_snapshot(now, stale_poll, delay);
        assert_eq!(next_poll, refresh_due);

        assert!(!audio_snapshot_is_due(now, next_poll, Some(refresh_due)));
        assert!(!audio_snapshot_is_due(
            refresh_due - Duration::from_millis(1),
            next_poll,
            Some(refresh_due)
        ));
        assert!(audio_snapshot_is_due(
            refresh_due,
            next_poll,
            Some(refresh_due)
        ));

        let later_action = now + Duration::from_millis(80);
        let (next_poll, refresh_due) = defer_audio_snapshot(later_action, next_poll, delay);
        assert_eq!(next_poll, refresh_due);
        assert!(!audio_snapshot_is_due(
            later_action + delay - Duration::from_millis(1),
            next_poll,
            Some(refresh_due)
        ));
        assert!(audio_snapshot_is_due(
            refresh_due,
            next_poll,
            Some(refresh_due)
        ));
    }

    #[test]
    fn reads_application_names_from_pipewire_stream_metadata() {
        let dump = r#"[
            {"id": 91, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "Firefox",
                "node.name": "dock"
            }}},
            {"id": 92, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Audio/Sink",
                "application.name": "Built-in Audio"
            }}}
        ]"#;

        let applications = parse_pipewire_stream_applications(dump);

        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.name.as_deref()),
            Some("Firefox")
        );
        assert!(!applications.contains_key(&92));
    }

    #[test]
    fn prefers_pipewire_client_name_over_generic_stream_node_name() {
        let dump = r#"[
            {"id": 80, "type": "PipeWire:Interface:Client", "info": {"props": {
                "application.name": "Firefox",
                "application.process.binary": "firefox"
            }}},
            {"id": 91, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "dock",
                "node.name": "dock",
                "client.id": 80
            }}}
        ]"#;

        let applications = parse_pipewire_stream_applications(dump);

        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.name.as_deref()),
            Some("Firefox")
        );
        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.application_id.as_deref()),
            Some("firefox")
        );
    }

    #[test]
    fn prefers_stream_process_name_over_generic_client_identity() {
        let dump = r#"[
            {"id": 80, "type": "PipeWire:Interface:Client", "info": {"props": {
                "application.name": "dock",
                "application.process.binary": "/usr/bin/dock"
            }}},
            {"id": 81, "type": "PipeWire:Interface:Client", "info": {"props": {
                "application.name": "Audio Proxy",
                "application.process.binary": "/usr/bin/audio-proxy"
            }}},
            {"id": 91, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "dock",
                "application.process.binary": "/usr/lib/firefox/firefox",
                "node.name": "dock",
                "client.id": 80
            }}},
            {"id": 92, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "dock",
                "application.process.binary": "/usr/lib/firefox/firefox",
                "node.name": "dock",
                "client.id": 81
            }}}
        ]"#;

        let applications = parse_pipewire_stream_applications(dump);

        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.name.as_deref()),
            Some("Firefox")
        );
        assert_eq!(
            applications
                .get(&92)
                .and_then(|application| application.name.as_deref()),
            Some("Firefox")
        );
        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.application_id.as_deref()),
            Some("firefox")
        );
    }

    #[test]
    fn reads_window_title_and_process_identity_from_pipewire_properties() {
        let dump = r#"[
            {"id": 80, "type": "PipeWire:Interface:Client", "info": {"props": {
                "application.name": "Firefox",
                "application.process.id": "4242"
            }}},
            {"id": 91, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "Firefox",
                "application.id": "firefox",
                "application.process.id": 4243,
                "window.title": "Firefox — Documentation",
                "client.id": 80
            }}},
            {"id": 92, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "Firefox",
                "application.id": "firefox",
                "client.id": 80
            }}}
        ]"#;

        let applications = parse_pipewire_stream_applications(dump);

        let window_stream = applications.get(&91).expect("first stream metadata");
        assert_eq!(window_stream.process_id, Some(4243));
        assert_eq!(
            window_stream.window_title.as_deref(),
            Some("Firefox — Documentation")
        );
        let client_fallback_stream = applications.get(&92).expect("second stream metadata");
        assert_eq!(client_fallback_stream.process_id, Some(4242));
    }

    #[test]
    fn uses_process_binary_when_stream_and_client_names_are_generic() {
        let dump = r#"[
            {"id": 91, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio",
                "application.name": "dock",
                "node.name": "dock",
                "application.process.binary": "/usr/lib/firefox/firefox"
            }}}
        ]"#;

        let applications = parse_pipewire_stream_applications(dump);

        assert_eq!(
            applications
                .get(&91)
                .and_then(|application| application.name.as_deref()),
            Some("Firefox")
        );
    }

    #[test]
    fn generic_wpctl_stream_fallback_is_not_shown_as_an_application() {
        assert_eq!(stream_display_name(91, "dock", &HashMap::new()), None);

        let names = HashMap::from([(
            91,
            PipeWireStreamApplication {
                name: Some("Firefox".to_owned()),
                application_id: Some("firefox".to_owned()),
                process_id: None,
                window_title: None,
            },
        )]);
        assert_eq!(
            stream_display_name(91, "dock", &names).as_deref(),
            Some("Firefox")
        );
    }

    #[test]
    fn portal_capture_nodes_are_not_shown_as_application_streams() {
        assert_eq!(
            stream_display_name(
                91,
                "input_1 < xdg-desktop-portal-wlr:capture_1 (active)",
                &HashMap::new()
            ),
            None
        );
    }

    #[test]
    fn ignores_invalid_pipewire_dump_for_stream_names() {
        assert!(parse_pipewire_stream_applications("not json").is_empty());
    }

    #[test]
    fn parses_wpctl_node_rows() {
        let line = " │  *   52. alsa_output.pci-0000_00_1f.3.analog-stereo [vol: 0.65]";
        let (id, name, is_default) = parse_node_id_and_payload(line).unwrap();
        assert_eq!(id, 52);
        assert!(name.starts_with("alsa_output"));
        assert!(is_default);
        assert_eq!(parse_volume(line), (0.65, false));
    }

    #[test]
    fn preserves_application_stream_headroom_and_caps_at_widget_limit() {
        assert_eq!(
            parse_node_volume("Volume: 1.53", MAX_STREAM_VOLUME),
            (1.53, false)
        );
        assert_eq!(
            parse_node_volume("Volume: 2.40", MAX_STREAM_VOLUME),
            (2.0, false)
        );
        assert_eq!(parse_node_volume("Volume: 1.53", 1.0), (1.0, false));
        assert_eq!(
            parse_node_volume("Volume: 1.80", MAX_OUTPUT_VOLUME),
            (MAX_OUTPUT_VOLUME, false)
        );
    }

    #[test]
    fn stream_volume_actions_allow_headroom_without_changing_device_limit() {
        assert_eq!(
            volume_action_args(102, 1.53, MAX_STREAM_VOLUME),
            ["set-volume", "102", "1.530", "--limit", "2.00"]
        );
        assert_eq!(
            volume_action_args(34, 1.53, 1.0),
            ["set-volume", "34", "1.000", "--limit", "1.00"]
        );
        assert_eq!(
            volume_action_args(34, 1.53, MAX_OUTPUT_VOLUME),
            ["set-volume", "34", "1.530", "--limit", "1.53"]
        );
    }
}
