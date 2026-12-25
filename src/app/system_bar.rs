//! System bar monitor.
//!
//! Samples keyboard layout, network type and rates, and clock for the bottom status bar.

use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use xkbcommon::xkb;

use crate::models::SystemBarSnapshot;

/// Starts a small, bounded sampler for the top status bar. It never runs in the
/// Wayland callback/render path. Network counters are sampled every two seconds
/// to keep the display current without forcing a full dock redraw each second;
/// keyboard-layout changes are read from a live helper when available, with
/// compositor/configuration queries used as a fallback.
pub fn spawn_system_bar_monitor(tx: Sender<SystemBarSnapshot>) {
    thread::Builder::new()
        .name("dock-system-bar".into())
        .spawn(move || {
            let (keyboard_layout_tx, keyboard_layout_rx) = mpsc::channel();
            spawn_keyboard_layout_monitor(keyboard_layout_tx);

            let mut previous_totals = read_network_totals();
            let mut previous_sample = Instant::now();
            let mut keyboard_layout = detect_keyboard_layout();
            // The startup lookup above is the first sample; do not immediately
            // spawn the same compositor IPC commands again two seconds later.
            let mut last_layout_check = Instant::now();
            let (initial_date, initial_time) = local_date_and_time();
            let initial_snapshot = SystemBarSnapshot {
                keyboard_layout: if keyboard_layout.is_empty() {
                    "--".to_string()
                } else {
                    keyboard_layout.clone()
                },
                download_rate: "0B/s".to_string(),
                upload_rate: "0B/s".to_string(),
                network_is_wireless: crate::app::network::active_interface_is_wireless(),
                date: initial_date,
                time: initial_time,
            };
            if tx.send(initial_snapshot.clone()).is_err() {
                return;
            }
            let mut last_sent: Option<SystemBarSnapshot> = Some(initial_snapshot);
            let mut has_live_keyboard_layout = false;

            loop {
                thread::sleep(Duration::from_secs(2));
                let now = Instant::now();
                let totals = read_network_totals();
                let elapsed = now
                    .saturating_duration_since(previous_sample)
                    .as_secs_f64()
                    .max(0.001);
                let download = totals.0.saturating_sub(previous_totals.0);
                let upload = totals.1.saturating_sub(previous_totals.1);
                previous_totals = totals;
                previous_sample = now;

                loop {
                    match keyboard_layout_rx.try_recv() {
                        Ok(layout) => {
                            keyboard_layout = layout;
                            has_live_keyboard_layout = true;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            has_live_keyboard_layout = false;
                            break;
                        }
                    }
                }

                if !has_live_keyboard_layout
                    && last_layout_check.elapsed() >= Duration::from_secs(8)
                {
                    let detected = detect_keyboard_layout();
                    if !detected.is_empty() {
                        keyboard_layout = detected;
                    }
                    last_layout_check = now;
                }

                let (date, time) = local_date_and_time();
                let snapshot = SystemBarSnapshot {
                    keyboard_layout: if keyboard_layout.is_empty() {
                        "--".to_string()
                    } else {
                        keyboard_layout.clone()
                    },
                    download_rate: format_rate((download as f64 / elapsed) as u64),
                    upload_rate: format_rate((upload as f64 / elapsed) as u64),
                    network_is_wireless: crate::app::network::active_interface_is_wireless(),
                    date,
                    time,
                };

                if last_sent.as_ref() != Some(&snapshot) {
                    if tx.send(snapshot.clone()).is_err() {
                        break;
                    }
                    last_sent = Some(snapshot);
                }
            }
        })
        .ok();
}

fn spawn_keyboard_layout_monitor(tx: Sender<String>) {
    thread::Builder::new()
        .name("dock-keyboard-layout".into())
        .spawn(move || {
            let Ok(mut child) = Command::new("xkb-monitor")
                .arg("-n")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };

            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return;
            };

            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                let Some(layout) = normalize_layout_label(&line) else {
                    continue;
                };
                if tx.send(layout).is_err() {
                    break;
                }
            }

            let _ = child.kill();
            let _ = child.wait();
        })
        .ok();
}

fn read_network_totals() -> (u64, u64) {
    let Ok(contents) = fs::read_to_string("/proc/net/dev") else {
        return (0, 0);
    };

    let mut received = 0u64;
    let mut transmitted = 0u64;
    for line in contents.lines().skip(2) {
        let Some((interface, stats)) = line.split_once(':') else {
            continue;
        };
        if interface.trim() == "lo" {
            continue;
        }
        let fields: Vec<&str> = stats.split_whitespace().collect();
        if fields.len() < 9 {
            continue;
        }
        received = received.saturating_add(fields[0].parse::<u64>().unwrap_or(0));
        transmitted = transmitted.saturating_add(fields[8].parse::<u64>().unwrap_or(0));
    }
    (received, transmitted)
}

fn format_rate(bytes_per_second: u64) -> String {
    if bytes_per_second >= 100 * 1024 * 1024 * 1024 {
        format!(
            "{:.0}G/s",
            bytes_per_second as f64 / (1024.0 * 1024.0 * 1024.0)
        )
    } else if bytes_per_second >= 1024 * 1024 * 1024 {
        format!(
            "{:.1}G/s",
            bytes_per_second as f64 / (1024.0 * 1024.0 * 1024.0)
        )
    } else if bytes_per_second >= 100 * 1024 * 1024 {
        format!("{:.0}M/s", bytes_per_second as f64 / (1024.0 * 1024.0))
    } else if bytes_per_second >= 1024 * 1024 {
        format!("{:.1}M/s", bytes_per_second as f64 / (1024.0 * 1024.0))
    } else if bytes_per_second >= 1024 {
        format!("{}K/s", (bytes_per_second + 512) / 1024)
    } else {
        format!("{}B/s", bytes_per_second)
    }
}

fn detect_keyboard_layout() -> String {
    // Hyprland exposes the active keymap directly in its device snapshot.
    if let Some(output) = command_output("hyprctl", &["devices", "-j"]) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&output) {
            if let Some(keyboards) = value.get("keyboards").and_then(|v| v.as_array()) {
                for keyboard in keyboards {
                    if let Some(layout) = keyboard
                        .get("active_keymap")
                        .and_then(|v| v.as_str())
                        .and_then(normalize_layout_label)
                    {
                        return layout;
                    }
                }
            }
        }
    }

    // Sway/wlroots IPC exposes xkb_active_layout_name per keyboard.
    if let Some(output) = command_output("swaymsg", &["-t", "get_inputs", "-r"]) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&output) {
            if let Some(inputs) = value.as_array() {
                for input in inputs {
                    if input.get("type").and_then(|v| v.as_str()) != Some("keyboard") {
                        continue;
                    }
                    if let Some(layout) = input
                        .get("xkb_active_layout_name")
                        .and_then(|v| v.as_str())
                        .and_then(normalize_layout_label)
                    {
                        return layout;
                    }
                }
            }
        }
    }

    // setxkbmap reports configured layouts rather than the active group. It is
    // useful only when there is a single configured layout.
    if let Some(output) = command_output("setxkbmap", &["-query"]) {
        for line in output.lines() {
            if let Some((key, value)) = line.split_once(':') {
                if key.trim() == "layout" {
                    return normalize_configured_layout(value.trim())
                        .unwrap_or_else(|| "--".to_string());
                }
            }
        }
    }

    for variable in ["XKB_DEFAULT_LAYOUT", "XKB_LAYOUT"] {
        if let Ok(value) = std::env::var(variable) {
            return normalize_configured_layout(&value).unwrap_or_else(|| "--".to_string());
        }
    }

    // Last-resort static system configuration. It will still update when the
    // compositor query above is available, without reading files per frame.
    for path in ["/etc/default/keyboard", "/etc/vconsole.conf"] {
        let Ok(contents) = fs::read_to_string(path) else {
            continue;
        };
        for line in contents.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "XKBLAYOUT" || key.trim() == "KEYMAP" {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                return normalize_configured_layout(value).unwrap_or_else(|| "--".to_string());
            }
        }
    }

    "--".to_string()
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub(crate) fn normalize_layout_label(label: &str) -> Option<String> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }

    // Prefer a standard country/layout code in parentheses, e.g. "English
    // (US)". Layout variant names such as "Bulgarian (Phonetic)" are not
    // country codes, so fall through and identify the language instead of
    // incorrectly displaying "PHO".
    if let Some((_, suffix)) = label.rsplit_once('(') {
        let suffix = suffix.trim_end_matches(')').trim();
        let suffix_code = suffix
            .split(|c: char| !c.is_ascii_alphanumeric())
            .find(|part| !part.is_empty())
            .unwrap_or("");
        if let Some(code) = known_layout_code(suffix_code) {
            return Some(code.to_string());
        }
    }

    let first = label
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|part| !part.is_empty())?;
    if let Some(code) = known_layout_code(first) {
        return Some(code.to_string());
    }

    Some(
        first
            .chars()
            .take(3)
            .collect::<String>()
            .to_ascii_uppercase(),
    )
}

fn normalize_configured_layout(layouts: &str) -> Option<String> {
    let mut layouts = layouts.split(',');
    let layout = layouts.next()?.trim();
    if layouts.next().is_some() {
        return None;
    }
    normalize_layout_label(layout)
}

pub(crate) fn keyboard_layout_names_from_keymap(keymap_text: &str) -> Vec<String> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let Some(keymap) = xkb::Keymap::new_from_string(
        &context,
        keymap_text.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::COMPILE_NO_FLAGS,
    ) else {
        return Vec::new();
    };

    (0..keymap.num_layouts())
        .map(|index| keymap.layout_get_name(index).to_owned())
        .collect()
}

pub(crate) fn keyboard_layout_for_group(layouts: &[String], group: u32) -> Option<String> {
    normalize_layout_label(layouts.get(group as usize)?)
}

fn known_layout_code(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        "english" => Some("EN"),
        "bulgarian" => Some("BG"),
        "german" => Some("DE"),
        "french" => Some("FR"),
        "russian" => Some("RU"),
        "spanish" => Some("ES"),
        "italian" => Some("IT"),
        "us" => Some("US"),
        "gb" | "uk" => Some("GB"),
        "bg" => Some("BG"),
        "de" => Some("DE"),
        "fr" => Some("FR"),
        "ru" => Some("RU"),
        "es" => Some("ES"),
        "it" => Some("IT"),
        "ua" => Some("UA"),
        "pl" => Some("PL"),
        "tr" => Some("TR"),
        _ => None,
    }
}

/// Format a libc::tm using strftime.
///
/// # Safety
/// Calls libc::strftime which requires a valid tm struct and format string.
fn format_tm(local: &libc::tm, format: &'static [u8]) -> String {
    let mut output = [0i8; 64];
    let written = unsafe {
        libc::strftime(
            output.as_mut_ptr(),
            output.len(),
            format.as_ptr() as *const libc::c_char,
            local as *const libc::tm,
        )
    };
    if written == 0 {
        return String::new();
    }
    let bytes = output[..written as usize]
        .iter()
        .map(|c| *c as u8)
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn format_clock_time(local: &libc::tm) -> String {
    let hour = local.tm_hour.rem_euclid(24);
    let hour_12 = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{hour_12:02}:{:02} {meridiem}", local.tm_min)
}

/// Get the current local date and time as formatted strings.
///
/// # Safety
/// Calls libc::time and libc::localtime_r which require proper initialization.
fn local_date_and_time() -> (String, String) {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    if now == libc::time_t::MAX {
        return (String::new(), String::new());
    }
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut local) }.is_null() {
        return (String::new(), String::new());
    }
    (format_tm(&local, b"%d %b\0"), format_clock_time(&local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_compact() {
        assert_eq!(format_rate(0), "0B/s");
        assert_eq!(format_rate(1536), "2K/s");
        assert_eq!(format_rate(1_572_864), "1.5M/s");
        assert_eq!(format_rate(1_610_612_736), "1.5G/s");
    }

    #[test]
    fn clock_includes_am_pm_marker() {
        let (_, time) = local_date_and_time();

        assert!(
            time.ends_with(" AM") || time.ends_with(" PM"),
            "clock time should include an AM/PM marker, got {time:?}"
        );
    }

    #[test]
    fn clock_formats_midnight_noon_and_pm_as_twelve_hour_time() {
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        local.tm_min = 7;
        assert_eq!(format_clock_time(&local), "12:07 AM");

        local.tm_hour = 12;
        assert_eq!(format_clock_time(&local), "12:07 PM");

        local.tm_hour = 17;
        assert_eq!(format_clock_time(&local), "05:07 PM");
    }

    #[test]
    fn layout_names_are_short() {
        assert_eq!(normalize_layout_label("English (US)"), Some("US".into()));
        assert_eq!(normalize_layout_label("Bulgarian"), Some("BG".into()));
        assert_eq!(
            normalize_layout_label("Bulgarian (Phonetic)"),
            Some("BG".into())
        );
        assert_eq!(
            normalize_layout_label("English (Colemak)"),
            Some("EN".into())
        );
        assert_eq!(normalize_layout_label("Russian"), Some("RU".into()));
        assert_eq!(normalize_layout_label("ru"), Some("RU".into()));
    }

    #[test]
    fn multiple_configured_layouts_do_not_claim_the_first_is_active() {
        assert_eq!(normalize_configured_layout("us,ru"), None);
        assert_eq!(normalize_configured_layout("ru"), Some("RU".into()));
    }

    #[test]
    fn active_keyboard_group_selects_russian_layout() {
        let layouts = vec!["English (US)".into(), "Russian".into()];

        assert_eq!(keyboard_layout_for_group(&layouts, 1), Some("RU".into()));
    }

    #[test]
    fn keymap_layout_groups_resolve_to_their_country_codes() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_names(&context, "", "", "us,ru", "", None, xkb::COMPILE_NO_FLAGS)
                .expect("XKB should compile the test layout pair");
        let layouts =
            keyboard_layout_names_from_keymap(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1));

        assert_eq!(keyboard_layout_for_group(&layouts, 0), Some("US".into()));
        assert_eq!(keyboard_layout_for_group(&layouts, 1), Some("RU".into()));
    }
}
