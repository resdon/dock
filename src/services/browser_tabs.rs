//! Local bridge for tab metadata and controls supplied by browser extensions.
//!
//! Wayland foreign-toplevel management exposes application windows, not tabs
//! inside a browser window. Firefox and Chromium extensions therefore publish
//! tab snapshots through a native-messaging host and this private runtime socket.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::os::unix::prelude::AsRawFd;
use std::path::{Path, PathBuf};

const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_TABS_PER_HOST: usize = 256;
const MAX_MESSAGES_PER_DRAIN: usize = 128;
const SOCKET_NAME: &str = "dock-browser-tabs.sock";

/// Browser family supported by the bundled extension bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserKind {
    /// Mozilla Firefox.
    Firefox,
    /// Chromium builds that do not identify themselves as another supported brand.
    Chromium,
    /// Google Chrome.
    GoogleChrome,
    /// Brave Browser.
    Brave,
    /// Vivaldi.
    Vivaldi,
    /// Microsoft Edge.
    Edge,
}

impl BrowserKind {
    /// Infers the browser family from common desktop-entry application IDs.
    pub fn from_app_id(app_id: &str) -> Option<Self> {
        let id = app_id.to_ascii_lowercase();
        if id.contains("firefox") {
            Some(Self::Firefox)
        } else if id.contains("brave") {
            Some(Self::Brave)
        } else if id.contains("vivaldi") {
            Some(Self::Vivaldi)
        } else if id.contains("microsoft-edge") || id.contains("microsoft.edge") {
            Some(Self::Edge)
        } else if id.contains("google-chrome") || id.contains("google.chrome") {
            Some(Self::GoogleChrome)
        } else if id.contains("chrom") {
            Some(Self::Chromium)
        } else {
            None
        }
    }
}

/// Browser-native-messaging protocol messages received by Dock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserTabHostMessage {
    Register {
        /// Browser product reporting this native host connection.
        browser: BrowserKind,
    },
    Snapshot {
        /// Browser product reporting these tabs.
        browser: BrowserKind,
        /// Current bounded tab snapshot; URLs are not included.
        #[serde(default)]
        tabs: Vec<ReportedBrowserTab>,
    },
    Disconnected {
        /// Browser product whose connection ended.
        browser: BrowserKind,
    },
}

/// A bounded tab record supplied by the extension; URLs are intentionally omitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedBrowserTab {
    /// Browser-local tab identifier used for follow-up actions.
    pub tab_id: u64,
    /// Browser-local window identifier used to activate this tab.
    pub window_id: u64,
    /// User-visible tab title; no page URL is collected.
    #[serde(default)]
    pub title: String,
    /// Whether this tab is selected in its browser window.
    #[serde(default)]
    pub active: bool,
    /// Whether the browser reports audible output for the tab.
    #[serde(default)]
    pub audible: bool,
    /// Whether the browser's own tab mute control is enabled.
    #[serde(default)]
    pub muted: bool,
    /// Whether an HTML media element can be controlled independently.
    #[serde(default)]
    pub volume_supported: bool,
    /// Average media-element volume in the normalized 0.0–1.0 range.
    pub volume: Option<f32>,
}

/// A request sent from Dock through the native host to a browser extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserTabCommand {
    /// Focuses the containing browser window and selects the tab.
    ActivateTab {
        /// Browser-local tab identifier.
        tab_id: u64,
        /// Browser-local window identifier.
        window_id: u64,
    },
    /// Closes one browser tab without closing its containing window.
    CloseTab {
        /// Browser-local tab identifier.
        tab_id: u64,
    },
    /// Sets the tab's controllable HTML media elements to a normalized volume.
    SetTabVolume {
        /// Browser-local tab identifier.
        tab_id: u64,
        /// Target volume in the normalized 0.0–1.0 range.
        volume: f32,
    },
    /// Mutes or unmutes the selected tab using the browser's native tab control.
    SetTabMute {
        /// Browser-local tab identifier.
        tab_id: u64,
        /// Whether the tab should be muted.
        muted: bool,
    },
}

/// A browser tab presented in the window-list popup.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserTab {
    host_path: PathBuf,
    /// Browser product that owns the tab.
    pub browser: BrowserKind,
    /// Browser-local tab identifier.
    pub tab_id: u64,
    /// Browser-local window identifier.
    pub window_id: u64,
    /// User-visible tab title.
    pub title: String,
    /// Whether this tab is selected in the browser window.
    pub active: bool,
    /// Whether the browser reports audible output for the tab.
    pub audible: bool,
    /// Whether the browser's own tab mute control is enabled.
    pub muted: bool,
    /// Whether independent HTML media volume control is currently available.
    pub volume_supported: bool,
    /// Average volume of the tab's controllable media elements in 0.0–1.0.
    pub volume: Option<f32>,
}

impl BrowserTab {
    /// Returns the browser host endpoint used for tab actions.
    pub fn host_path(&self) -> &Path {
        &self.host_path
    }
}

/// Nonblocking, per-user socket that receives browser updates and sends actions.
pub struct BrowserTabsBridge {
    socket: UnixDatagram,
    path: PathBuf,
    runtime_dir: PathBuf,
    hosts: HashMap<PathBuf, BrowserKind>,
    tabs: Vec<BrowserTab>,
}

impl BrowserTabsBridge {
    /// Binds the bridge in `XDG_RUNTIME_DIR`; absence of that variable disables it.
    pub fn bind_for_current_user() -> io::Result<Option<Self>> {
        let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
            return Ok(None);
        };
        Self::bind_at(&runtime_dir).map(Some)
    }

    fn bind_at(runtime_dir: &Path) -> io::Result<Self> {
        if !runtime_dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "XDG runtime directory is unavailable",
            ));
        }
        let path = runtime_dir.join(SOCKET_NAME);
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if !metadata.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "browser tab socket path is occupied by a non-socket file",
                ));
            }
            match UnixDatagram::unbound()?.send_to(b"probe", &path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "browser tab bridge is already active",
                    ));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    fs::remove_file(&path)?;
                }
                Err(error) => return Err(error),
            }
        }
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            socket,
            path,
            runtime_dir: runtime_dir.to_path_buf(),
            hosts: HashMap::new(),
            tabs: Vec::new(),
        })
    }

    /// Returns the file descriptor polled by Dock's Wayland event loop.
    pub fn raw_fd(&self) -> i32 {
        self.socket.as_raw_fd()
    }

    /// Returns the runtime socket path used by the native-messaging host.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the most recently reported tab records for a browser app ID,
    /// placing selected tabs before background tabs so their mixers are easy to find.
    pub fn tabs_for_app(&self, app_id: &str) -> Vec<&BrowserTab> {
        let Some(browser) = BrowserKind::from_app_id(app_id) else {
            return Vec::new();
        };
        let mut tabs: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.browser == browser)
            .collect();
        tabs.sort_by(|left, right| {
            right
                .active
                .cmp(&left.active)
                .then_with(|| left.host_path.cmp(&right.host_path))
                .then_with(|| left.window_id.cmp(&right.window_id))
                .then_with(|| left.tab_id.cmp(&right.tab_id))
        });
        tabs
    }

    /// Drains pending host messages and returns whether visible tab state changed.
    pub fn drain_updates(&mut self) -> bool {
        let mut changed = false;
        let mut buffer = [0_u8; MAX_MESSAGE_BYTES];
        for _ in 0..MAX_MESSAGES_PER_DRAIN {
            let (length, sender) = match self.socket.recv_from(&mut buffer) {
                Ok(result) => result,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    tracing::warn!(%error, "Failed to receive browser tab update");
                    break;
                }
            };
            let Some(host_path) = validated_host_path(&self.runtime_dir, &sender) else {
                continue;
            };
            let Ok(message) = serde_json::from_slice::<BrowserTabHostMessage>(&buffer[..length])
            else {
                tracing::debug!("Ignored malformed browser tab message");
                continue;
            };
            match message {
                BrowserTabHostMessage::Register { browser } => {
                    self.hosts.insert(host_path, browser);
                }
                BrowserTabHostMessage::Snapshot { browser, tabs }
                    if self.hosts.get(&host_path) == Some(&browser) =>
                {
                    changed |= self.replace_host_tabs(&host_path, browser, tabs);
                }
                BrowserTabHostMessage::Disconnected { browser }
                    if self.hosts.get(&host_path) == Some(&browser) =>
                {
                    self.hosts.remove(&host_path);
                    let old_len = self.tabs.len();
                    self.tabs.retain(|tab| tab.host_path != host_path);
                    changed |= old_len != self.tabs.len();
                }
                _ => {}
            }
        }
        changed
    }

    /// Sends one tab operation to the native host that reported the tab.
    pub fn send_command(&self, tab: &BrowserTab, command: BrowserTabCommand) -> io::Result<()> {
        if !self.hosts.contains_key(&tab.host_path) {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "browser native host is no longer connected",
            ));
        }
        let message = serde_json::to_vec(&command).map_err(io::Error::other)?;
        self.socket
            .send_to(&message, &tab.host_path)
            .and_then(|sent| {
                if sent == message.len() {
                    Ok(())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "incomplete browser tab command",
                    ))
                }
            })
    }

    /// Sends a per-tab volume update and reflects it immediately in the visible snapshot.
    pub fn set_tab_volume(&mut self, tab: &BrowserTab, volume: f32) -> io::Result<()> {
        if !volume.is_finite() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "browser tab volume must be finite",
            ));
        }
        let volume = volume.clamp(0.0, 1.0);
        self.send_command(
            tab,
            BrowserTabCommand::SetTabVolume {
                tab_id: tab.tab_id,
                volume,
            },
        )?;
        if let Some(current) = self
            .tabs
            .iter_mut()
            .find(|current| current.host_path == tab.host_path && current.tab_id == tab.tab_id)
        {
            current.volume_supported = true;
            current.volume = Some(volume);
        }
        Ok(())
    }

    /// Sends a native tab mute update; browser snapshots remain the source of truth.
    pub fn set_tab_muted(&mut self, tab: &BrowserTab, muted: bool) -> io::Result<()> {
        self.send_command(
            tab,
            BrowserTabCommand::SetTabMute {
                tab_id: tab.tab_id,
                muted,
            },
        )
    }

    fn replace_host_tabs(
        &mut self,
        host_path: &Path,
        browser: BrowserKind,
        reported: Vec<ReportedBrowserTab>,
    ) -> bool {
        let mut next = Vec::with_capacity(reported.len().min(MAX_TABS_PER_HOST));
        for tab in reported.into_iter().take(MAX_TABS_PER_HOST) {
            let title = tab.title.chars().take(256).collect::<String>();
            let volume = tab
                .volume
                .filter(|volume| volume.is_finite())
                .map(|volume| volume.clamp(0.0, 1.0));
            next.push(BrowserTab {
                host_path: host_path.to_path_buf(),
                browser,
                tab_id: tab.tab_id,
                window_id: tab.window_id,
                title,
                active: tab.active,
                audible: tab.audible,
                muted: tab.muted,
                volume_supported: tab.volume_supported && volume.is_some(),
                volume,
            });
        }
        let mut combined: Vec<BrowserTab> = self
            .tabs
            .iter()
            .filter(|tab| tab.host_path != host_path)
            .cloned()
            .collect();
        combined.extend(next);
        if combined != self.tabs {
            self.tabs = combined;
            true
        } else {
            false
        }
    }
}

impl Drop for BrowserTabsBridge {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.path) {
            if error.kind() != io::ErrorKind::NotFound {
                tracing::warn!(path = %self.path.display(), %error, "Failed to remove browser tab socket");
            }
        }
    }
}

fn validated_host_path(runtime_dir: &Path, sender: &SocketAddr) -> Option<PathBuf> {
    let path = sender.as_pathname()?;
    let file_name = path.file_name()?.to_str()?;
    if path.parent()? != runtime_dir
        || !file_name.starts_with("dock-browser-host-")
        || !file_name.ends_with(".sock")
    {
        return None;
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.file_type().is_socket().then(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserKind, BrowserTab, BrowserTabCommand, BrowserTabHostMessage, BrowserTabsBridge,
        ReportedBrowserTab,
    };
    use std::fs;
    use std::os::unix::net::UnixDatagram;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn runtime_dir() -> PathBuf {
        let sequence = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dock-browser-tabs-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create test runtime directory");
        path
    }

    #[test]
    fn browser_ids_match_supported_browser_families_only() {
        assert_eq!(
            BrowserKind::from_app_id("org.mozilla.firefox.desktop"),
            Some(BrowserKind::Firefox)
        );
        assert_eq!(
            BrowserKind::from_app_id("google-chrome.desktop"),
            Some(BrowserKind::GoogleChrome)
        );
        assert_eq!(
            BrowserKind::from_app_id("com.brave.Browser"),
            Some(BrowserKind::Brave)
        );
        assert_eq!(
            BrowserKind::from_app_id("org.chromium.Chromium"),
            Some(BrowserKind::Chromium)
        );
        assert_eq!(BrowserKind::from_app_id("org.gnome.Terminal"), None);
    }

    #[test]
    fn tab_mute_icon_hit_test_works_even_when_media_volume_is_unavailable() {
        let config = crate::config::DockConfig::default();
        let tab = BrowserTab {
            host_path: PathBuf::from("/tmp/dock-browser-host-test.sock"),
            browser: BrowserKind::Firefox,
            tab_id: 7,
            window_id: 3,
            title: "Example tab".to_owned(),
            active: true,
            audible: false,
            muted: false,
            volume_supported: false,
            volume: None,
        };
        let titles = ["  * Example tab"];
        let (mute_left, mute_right) = crate::app::window_list::browser_tab_mute_icon_bounds(
            config.popup_width as f32,
            &config,
        );

        assert_eq!(
            crate::app::window_list::browser_tab_mute_for_pointer(
                std::slice::from_ref(&tab),
                crate::app::window_list::PopupRowPointerContext {
                    row_titles: &titles,
                    row_process_ids: &[],
                    config: &config,
                    scale: 1.0,
                    popup_width: config.popup_width as f32,
                    popup_height: 200.0,
                    local_pointer: (f64::from((mute_left + mute_right) / 2.0), 188.0),
                    renderer: None,
                },
            ),
            Some((tab, true)),
            "mute remains available even when a page has no controllable HTML media",
        );

        let controllable_tab = BrowserTab {
            host_path: PathBuf::from("/tmp/dock-browser-host-test.sock"),
            browser: BrowserKind::Firefox,
            tab_id: 8,
            window_id: 3,
            title: "Media tab".to_owned(),
            active: false,
            audible: true,
            muted: false,
            volume_supported: true,
            volume: Some(0.4),
        };
        assert_eq!(
            crate::app::window_list::browser_tab_slider_for_pointer(
                std::slice::from_ref(&controllable_tab),
                crate::app::window_list::PopupRowPointerContext {
                    row_titles: &["Media tab"],
                    row_process_ids: &[],
                    config: &config,
                    scale: 1.0,
                    popup_width: config.popup_width as f32,
                    popup_height: 200.0,
                    local_pointer: (f64::from(config.popup_width as f32 / 2.0), 188.0),
                    renderer: None,
                },
            ),
            Some(controllable_tab),
            "supported media volume remains independently draggable for the tab",
        );
    }

    #[test]
    fn tab_mute_state_changes_window_list_render_hash() {
        let mut tab = BrowserTab {
            host_path: PathBuf::from("/tmp/dock-browser-host-test.sock"),
            browser: BrowserKind::Firefox,
            tab_id: 7,
            window_id: 3,
            title: "Example tab".to_owned(),
            active: true,
            audible: true,
            muted: false,
            volume_supported: true,
            volume: Some(0.5),
        };
        let unmuted_hash = crate::app::window_list::browser_tab_render_hash(0, &tab);
        tab.muted = true;
        let muted_hash = crate::app::window_list::browser_tab_render_hash(0, &tab);

        assert_ne!(unmuted_hash, muted_hash);
    }

    #[test]
    fn bridge_accepts_registered_snapshots_and_routes_tab_commands_back() {
        let runtime = runtime_dir();
        let mut bridge = BrowserTabsBridge::bind_at(&runtime).expect("bind bridge");
        let host_path = runtime.join(format!(
            "dock-browser-host-{}-test.sock",
            std::process::id()
        ));
        let host = UnixDatagram::bind(&host_path).expect("bind host");
        let bridge_path = bridge.path().to_path_buf();
        let send = |message: BrowserTabHostMessage| {
            let bytes = serde_json::to_vec(&message).expect("serialize host message");
            host.send_to(&bytes, &bridge_path)
                .expect("send host message");
        };

        send(BrowserTabHostMessage::Register {
            browser: BrowserKind::Firefox,
        });
        send(BrowserTabHostMessage::Snapshot {
            browser: BrowserKind::Firefox,
            tabs: vec![
                ReportedBrowserTab {
                    tab_id: 6,
                    window_id: 3,
                    title: "Background tab".to_owned(),
                    active: false,
                    audible: false,
                    muted: false,
                    volume_supported: true,
                    volume: Some(0.9),
                },
                ReportedBrowserTab {
                    tab_id: 7,
                    window_id: 3,
                    title: "Example tab".to_owned(),
                    active: true,
                    audible: true,
                    muted: false,
                    volume_supported: true,
                    volume: Some(0.42),
                },
            ],
        });
        assert!(bridge.drain_updates());
        let tabs = bridge.tabs_for_app("firefox.desktop");
        assert_eq!(tabs.len(), 2);
        assert!(tabs[0].active, "the selected tab's mixer should be first");
        assert_eq!(tabs[0].title, "Example tab");
        assert_eq!(tabs[0].tab_id, 7);

        bridge
            .send_command(
                tabs[0],
                BrowserTabCommand::SetTabVolume {
                    tab_id: 7,
                    volume: 0.8,
                },
            )
            .expect("send tab command");
        let mut buffer = [0_u8; 256];
        let (length, _) = host.recv_from(&mut buffer).expect("receive tab command");
        assert_eq!(
            serde_json::from_slice::<BrowserTabCommand>(&buffer[..length]).unwrap(),
            BrowserTabCommand::SetTabVolume {
                tab_id: 7,
                volume: 0.8,
            }
        );

        for command in [
            BrowserTabCommand::ActivateTab {
                tab_id: 7,
                window_id: 3,
            },
            BrowserTabCommand::CloseTab { tab_id: 7 },
            BrowserTabCommand::SetTabMute {
                tab_id: 7,
                muted: true,
            },
        ] {
            bridge
                .send_command(tabs[0], command.clone())
                .expect("send browser tab command");
            let (length, _) = host.recv_from(&mut buffer).expect("receive tab command");
            assert_eq!(
                serde_json::from_slice::<BrowserTabCommand>(&buffer[..length]).unwrap(),
                command
            );
        }

        drop(tabs);
        let tab = bridge.tabs_for_app("firefox.desktop")[0].clone();
        bridge
            .set_tab_muted(&tab, true)
            .expect("send tab mute command");
        let (length, _) = host.recv_from(&mut buffer).expect("receive mute command");
        assert_eq!(
            serde_json::from_slice::<BrowserTabCommand>(&buffer[..length]).unwrap(),
            BrowserTabCommand::SetTabMute {
                tab_id: 7,
                muted: true,
            }
        );
        assert!(
            !bridge.tabs_for_app("firefox.desktop")[0].muted,
            "the displayed mute state must wait for browser confirmation"
        );

        send(BrowserTabHostMessage::Snapshot {
            browser: BrowserKind::Firefox,
            tabs: vec![ReportedBrowserTab {
                tab_id: 7,
                window_id: 3,
                title: "Example tab".to_owned(),
                active: true,
                audible: true,
                muted: true,
                volume_supported: true,
                volume: Some(0.42),
            }],
        });
        assert!(bridge.drain_updates());
        assert!(bridge.tabs_for_app("firefox.desktop")[0].muted);

        bridge
            .set_tab_volume(&tab, 0.8)
            .expect("send tab volume command");
        let (length, _) = host.recv_from(&mut buffer).expect("receive volume command");
        assert_eq!(
            serde_json::from_slice::<BrowserTabCommand>(&buffer[..length]).unwrap(),
            BrowserTabCommand::SetTabVolume {
                tab_id: 7,
                volume: 0.8,
            }
        );
        assert_eq!(bridge.tabs_for_app("firefox.desktop")[0].volume, Some(0.8));

        send(BrowserTabHostMessage::Disconnected {
            browser: BrowserKind::Firefox,
        });
        assert!(bridge.drain_updates());
        assert!(bridge.tabs_for_app("firefox.desktop").is_empty());

        drop(host);
        drop(bridge);
        fs::remove_file(host_path).ok();
        fs::remove_dir(runtime).expect("remove test runtime directory");
    }
}
