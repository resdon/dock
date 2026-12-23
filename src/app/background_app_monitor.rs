//! Low-frequency discovery of known background application processes.
//!
//! Process enumeration and desktop-icon resolution run on a worker thread;
//! only changed snapshots are sent to the Wayland event loop.

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use sysinfo::{ProcessRefreshKind, RefreshKind, System};

use crate::models::{BackgroundApp, TrayIcon};

struct AppDefinition {
    key: &'static str,
    app_id: &'static str,
    name: &'static str,
    processes: &'static [&'static str],
    icon_ids: &'static [&'static str],
}

const BACKGROUND_APPS: &[AppDefinition] = &[
    AppDefinition {
        key: "steam",
        app_id: "steam",
        name: "Steam",
        processes: &["steam", "steamwebhelper", "steamservice"],
        icon_ids: &["steam", "steam_tray"],
    },
    AppDefinition {
        key: "qbittorrent",
        app_id: "org.qbittorrent.qBittorrent",
        name: "qBittorrent",
        processes: &["qbittorrent", "qbittorrent-nox"],
        icon_ids: &["org.qbittorrent.qBittorrent", "qbittorrent"],
    },
    AppDefinition {
        key: "transmission",
        app_id: "transmission-gtk",
        name: "Transmission",
        processes: &[
            "transmission",
            "transmission-gtk",
            "transmission-qt",
            "transmission-daemon",
        ],
        icon_ids: &["transmission-gtk", "transmission-qt", "transmission"],
    },
    AppDefinition {
        key: "deluge",
        app_id: "deluge",
        name: "Deluge",
        processes: &["deluge", "deluged", "deluge-gtk"],
        icon_ids: &["deluge"],
    },
    AppDefinition {
        key: "fragments",
        app_id: "org.gnome.Fragments",
        name: "Fragments",
        processes: &["fragments", "gnome-fragments"],
        icon_ids: &["org.gnome.Fragments", "fragments"],
    },
    AppDefinition {
        key: "ktorrent",
        app_id: "ktorrent",
        name: "KTorrent",
        processes: &["ktorrent"],
        icon_ids: &["ktorrent"],
    },
    AppDefinition {
        key: "rtorrent",
        app_id: "rtorrent",
        name: "rTorrent",
        processes: &["rtorrent"],
        icon_ids: &["rtorrent"],
    },
];

fn detect_background_apps<I, S>(process_names: I) -> Vec<&'static AppDefinition>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut found = vec![false; BACKGROUND_APPS.len()];
    for process_name in process_names {
        let process_name = process_name.as_ref();
        for (index, app) in BACKGROUND_APPS.iter().enumerate() {
            if app
                .processes
                .iter()
                .any(|candidate| process_name.eq_ignore_ascii_case(candidate))
            {
                found[index] = true;
            }
        }
    }

    BACKGROUND_APPS
        .iter()
        .zip(found)
        .filter_map(|(app, found)| found.then_some(app))
        .collect()
}

fn load_app_icon(app: &AppDefinition) -> Option<TrayIcon> {
    for icon_id in app.icon_ids {
        let Some(path) = crate::resolvers::get_icon_path(icon_id) else {
            continue;
        };
        let Some((width, height, rgba)) = crate::terminal_graphics::load_image_raw_rgba(&path, 32)
        else {
            continue;
        };
        return Some(TrayIcon {
            rgba,
            width,
            height,
        });
    }
    None
}

/// Polls for supported background clients and sends snapshots only on changes.
///
/// Process scans and icon resolution stay off the UI/render thread. The scan is
/// intentionally limited to known background applications; it does not turn
/// every open-window process into a tray-grid entry.
pub fn spawn_background_app_monitor(snapshot_tx: Sender<Vec<BackgroundApp>>) {
    let result = thread::Builder::new()
        .name("dock-background-app-monitor".into())
        .spawn(move || {
            let process_refresh = ProcessRefreshKind::nothing().with_cpu().with_memory();
            let mut system = match System::new_with_specifics(
                RefreshKind::nothing().with_processes(process_refresh),
            ) {
                Ok(system) => system,
                Err(error) => {
                    tracing::warn!("Background app monitor could not initialize sysinfo: {error}");
                    return;
                }
            };
            let mut icon_cache: HashMap<&'static str, Option<TrayIcon>> = HashMap::new();
            let mut previous_keys: Option<Vec<&'static str>> = None;

            loop {
                system.refresh_processes_specifics(
                    sysinfo::ProcessesToUpdate::All,
                    true,
                    process_refresh,
                );
                let apps = detect_background_apps(
                    system
                        .processes()
                        .values()
                        .map(|process| process.name().to_string_lossy()),
                );
                let keys: Vec<_> = apps.iter().map(|app| app.key).collect();

                if previous_keys.as_deref() != Some(keys.as_slice()) {
                    let snapshot = apps
                        .iter()
                        .filter_map(|app| {
                            let icon = icon_cache
                                .entry(app.key)
                                .or_insert_with(|| load_app_icon(app))
                                .clone()?;
                            Some(BackgroundApp {
                                key: format!("process:{}", app.key),
                                app_id: app.app_id.to_owned(),
                                name: app.name.to_owned(),
                                icon: Some(icon),
                            })
                        })
                        .collect();
                    if snapshot_tx.send(snapshot).is_err() {
                        return;
                    }
                    previous_keys = Some(keys);
                }

                thread::sleep(Duration::from_secs(4));
            }
        });
    if let Err(error) = result {
        tracing::warn!("Could not start background app monitor: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::detect_background_apps;

    #[test]
    fn detects_supported_clients_once_from_process_names() {
        let apps = detect_background_apps([
            "steamwebhelper",
            "steam",
            "qbittorrent-nox",
            "qbittorrent",
            "deluged",
            "firefox",
        ]);

        let keys: Vec<_> = apps.iter().map(|app| app.key).collect();
        assert_eq!(keys, ["steam", "qbittorrent", "deluge"]);
    }

    #[test]
    fn ignores_regular_foreground_processes() {
        assert!(detect_background_apps(["firefox", "chromium", "code"]).is_empty());
    }
}
