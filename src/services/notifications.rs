//! Standalone notification service and bounded, persistent notification history.
//!
//! The service implements `org.freedesktop.Notifications` when it owns that
//! session-bus name. External applications can therefore report email, download,
//! and other alerts through the normal desktop notification API. The service
//! also records USB/Bluetooth, network, and MPRIS playback transitions while it is running.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{interface, Connection, OwnedVariant};

const CONTROL_SERVICE: &str = "org.resdon.Dock.NotificationCenter";
const CONTROL_PATH: &str = "/org/resdon/Dock/NotificationCenter";
const NOTIFICATIONS_SERVICE: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const MAX_HISTORY: usize = 200;
const MAX_TEXT_CHARS: usize = 2048;
const REPLACE_EXISTING: u32 = 2;
const DO_NOT_QUEUE: u32 = 4;

fn notification_name_flags(replace: bool) -> u32 {
    DO_NOT_QUEUE | if replace { REPLACE_EXISTING } else { 0 }
}

/// Kind of notification represented in the history popup.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// A notification received from an application.
    Application,
    /// A message identified as an email alert from its application or text.
    Email,
    /// A message identified as a completed download.
    Download,
    /// A USB device appeared in sysfs.
    DeviceConnected,
    /// A previously visible USB device disappeared from sysfs.
    DeviceDisconnected,
    /// The default network route became usable.
    NetworkConnected,
    /// The default network route became unavailable.
    NetworkDisconnected,
    /// An MPRIS player entered the Playing state.
    MediaStarted,
    /// An MPRIS player entered the Stopped state after playing.
    MediaStopped,
}

impl NotificationKind {
    /// Short category label used in the notification history.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::Email => "Email",
            Self::Download => "Download",
            Self::DeviceConnected => "Device connected",
            Self::DeviceDisconnected => "Device disconnected",
            Self::NetworkConnected => "Network connected",
            Self::NetworkDisconnected => "Network disconnected",
            Self::MediaStarted => "Media playing",
            Self::MediaStopped => "Playback stopped",
        }
    }
}

/// One history entry. Text is plain text; notification markup is not interpreted.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct NotificationRecord {
    /// Stable identifier used by notification clients and the history controls.
    pub id: u32,
    /// Unix timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Application name or system event source.
    pub source: String,
    /// One-line notification title.
    pub title: String,
    /// Optional notification details.
    pub body: String,
    /// Category shown by the widget.
    pub kind: NotificationKind,
    /// Whether the entry has been dismissed from active notifications.
    pub dismissed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
struct SavedHistory {
    next_id: u32,
    notifications: Vec<NotificationRecord>,
}

impl Default for SavedHistory {
    fn default() -> Self {
        Self {
            next_id: 1,
            notifications: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
struct NotificationSettings {
    /// Whether to request D-Bus replacement of an existing notification server.
    replace_existing: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            replace_existing: true,
        }
    }
}

struct HistoryState {
    next_id: u32,
    notifications: Vec<NotificationRecord>,
}

/// Shared notification state. The history is capped and saved atomically so a
/// burst of application notifications cannot grow memory or storage without bound.
pub struct NotificationCenter {
    history_path: PathBuf,
    settings_path: PathBuf,
    history: Mutex<HistoryState>,
    replace_existing: Mutex<bool>,
    owns_notification_service: AtomicBool,
}

impl NotificationCenter {
    /// Loads the user's notification history and service settings.
    pub fn load() -> Self {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("dock");
        let state_dir = dirs::state_dir()
            .or_else(dirs::config_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("dock");
        Self::load_from_paths(
            state_dir.join("notifications.json"),
            config_dir.join("notifications.json"),
        )
    }

    fn load_from_paths(history_path: PathBuf, settings_path: PathBuf) -> Self {
        let history = fs::read(&history_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SavedHistory>(&bytes).ok())
            .unwrap_or_default();
        let settings = fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<NotificationSettings>(&bytes).ok())
            .unwrap_or_default();
        let mut notifications = history.notifications;
        notifications.truncate(MAX_HISTORY);
        Self {
            history_path,
            settings_path,
            history: Mutex::new(HistoryState {
                next_id: history.next_id.max(1),
                notifications,
            }),
            replace_existing: Mutex::new(settings.replace_existing),
            owns_notification_service: AtomicBool::new(false),
        }
    }

    /// Returns whether startup or a settings change should request D-Bus replacement.
    pub fn replace_existing(&self) -> bool {
        *self.replace_existing.lock()
    }

    /// Returns whether this process currently owns `org.freedesktop.Notifications`.
    pub fn owns_notification_service(&self) -> bool {
        self.owns_notification_service.load(Ordering::Acquire)
    }

    fn set_owns_notification_service(&self, owns: bool) {
        self.owns_notification_service
            .store(owns, Ordering::Release);
    }

    /// Persists the replacement preference. The caller separately attempts the
    /// D-Bus name request so a refused takeover can be reported to the user.
    fn set_replace_existing(&self, replace: bool) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&NotificationSettings {
            replace_existing: replace,
        })
        .map_err(io::Error::other)?;
        atomic_write(&self.settings_path, &bytes)?;
        *self.replace_existing.lock() = replace;
        Ok(())
    }

    /// Adds or updates an application notification, returning its stable ID.
    fn record_application(&self, replaces_id: u32, source: &str, title: &str, body: &str) -> u32 {
        let kind = classify_application_notification(source, title, body);
        self.record(replaces_id, source, title, body, kind)
    }

    /// Adds a Dock-observed event to the persistent history.
    pub fn record_event(
        &self,
        kind: NotificationKind,
        source: &str,
        title: &str,
        body: &str,
    ) -> u32 {
        self.record(0, source, title, body, kind)
    }

    fn record(
        &self,
        replaces_id: u32,
        source: &str,
        title: &str,
        body: &str,
        kind: NotificationKind,
    ) -> u32 {
        let mut history = self.history.lock();
        let existing_index = (replaces_id != 0)
            .then(|| {
                history
                    .notifications
                    .iter()
                    .position(|notification| notification.id == replaces_id)
            })
            .flatten();
        let id = existing_index
            .map(|index| history.notifications[index].id)
            .unwrap_or_else(|| allocate_id(&mut history));
        let notification = NotificationRecord {
            id,
            timestamp_ms: now_millis(),
            source: bounded_text(source, 128),
            title: bounded_text(title, 256),
            body: bounded_text(body, MAX_TEXT_CHARS),
            kind,
            dismissed: false,
        };
        if let Some(index) = existing_index {
            history.notifications.remove(index);
            history.notifications.push(notification);
        } else {
            history.notifications.push(notification);
            if history.notifications.len() > MAX_HISTORY {
                let excess = history.notifications.len() - MAX_HISTORY;
                history.notifications.drain(..excess);
            }
        }
        if let Err(error) = self.save_history(&history) {
            tracing::warn!(%error, "Could not persist notification history");
        }
        id
    }

    /// Returns the newest records first, including dismissed history entries.
    pub fn notifications(&self) -> Vec<NotificationRecord> {
        self.history
            .lock()
            .notifications
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    /// Marks a record dismissed but keeps it available in history.
    pub fn dismiss(&self, id: u32) -> bool {
        let mut history = self.history.lock();
        let Some(notification) = history
            .notifications
            .iter_mut()
            .find(|notification| notification.id == id)
        else {
            return false;
        };
        if notification.dismissed {
            return false;
        }
        notification.dismissed = true;
        if let Err(error) = self.save_history(&history) {
            tracing::warn!(%error, "Could not persist dismissed notification");
        }
        true
    }

    /// Removes all persisted notifications.
    pub fn clear(&self) {
        let mut history = self.history.lock();
        history.notifications.clear();
        if let Err(error) = self.save_history(&history) {
            tracing::warn!(%error, "Could not clear notification history");
        }
    }

    fn save_history(&self, history: &HistoryState) -> io::Result<()> {
        let bytes = serde_json::to_vec(&SavedHistory {
            next_id: history.next_id,
            notifications: history.notifications.clone(),
        })
        .map_err(io::Error::other)?;
        atomic_write(&self.history_path, &bytes)
    }
}

fn allocate_id(history: &mut HistoryState) -> u32 {
    let id = history.next_id.max(1);
    history.next_id = id.wrapping_add(1).max(1);
    id
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn bounded_text(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn classify_application_notification(source: &str, title: &str, body: &str) -> NotificationKind {
    let app = source.to_ascii_lowercase();
    let message = format!("{title} {body}").to_ascii_lowercase();
    let email_app = [
        "thunderbird",
        "betterbird",
        "evolution",
        "geary",
        "kmail",
        "mailspring",
        "mailbox",
    ]
    .iter()
    .any(|name| app.contains(name));
    if email_app
        || ["new mail", "new email"]
            .iter()
            .any(|needle| message.contains(needle))
    {
        return NotificationKind::Email;
    }

    let completed = [
        "download complete",
        "download finished",
        "downloaded",
        "finished downloading",
    ]
    .iter()
    .any(|needle| message.contains(needle));
    if completed {
        return NotificationKind::Download;
    }
    NotificationKind::Application
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "notification path has no parent",
        )
    })?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct NotificationSnapshot {
    /// Recent notifications ordered newest first.
    pub notifications: Vec<NotificationRecord>,
    /// Whether this service may request replacement of an existing daemon.
    pub replace_existing: bool,
    /// Whether this service currently receives standard application notifications.
    pub owns_notification_service: bool,
    /// Human-readable ownership status displayed by the popup.
    pub service_status: String,
}

impl NotificationSnapshot {
    fn serialize(center: &NotificationCenter, service_status: String) -> String {
        serde_json::to_string(&Self {
            notifications: center.notifications(),
            replace_existing: center.replace_existing(),
            owns_notification_service: center.owns_notification_service(),
            service_status,
        })
        .unwrap_or_else(|_| "{}".to_owned())
    }
}

struct ReplacementRequest {
    enabled: bool,
    reply: tokio::sync::oneshot::Sender<String>,
}

struct NotificationControl {
    center: Arc<NotificationCenter>,
    connection: Arc<Mutex<Option<Connection>>>,
    replace_tx: tokio::sync::mpsc::UnboundedSender<ReplacementRequest>,
}

#[interface(name = "org.resdon.Dock.NotificationCenter")]
impl NotificationControl {
    async fn get_snapshot(&self) -> String {
        NotificationSnapshot::serialize(&self.center, service_status(&self.center))
    }

    async fn dismiss(&self, id: u32) -> String {
        if self.center.dismiss(id) {
            if let Err(error) = emit_notification_closed(&self.connection, id, 2).await {
                return format!("Notification dismissed, but client signal failed: {error}");
            }
            "Notification dismissed; it remains in history".to_owned()
        } else {
            "Notification was already removed".to_owned()
        }
    }

    async fn clear_history(&self) -> String {
        let active_ids = self
            .center
            .notifications()
            .into_iter()
            .filter(|notification| !notification.dismissed)
            .map(|notification| notification.id)
            .collect::<Vec<_>>();
        self.center.clear();
        for id in active_ids {
            if let Err(error) = emit_notification_closed(&self.connection, id, 2).await {
                tracing::warn!(%error, id, "Could not signal cleared notification");
            }
        }
        "Notification history cleared".to_owned()
    }

    async fn set_replace_existing(&self, enabled: bool) -> String {
        if let Err(error) = self.center.set_replace_existing(enabled) {
            return format!("Could not save notification setting: {error}");
        }
        let (reply, result) = tokio::sync::oneshot::channel();
        if self
            .replace_tx
            .send(ReplacementRequest { enabled, reply })
            .is_err()
        {
            return "Notification service control is unavailable".to_owned();
        }
        result
            .await
            .unwrap_or_else(|_| "Notification service control stopped".to_owned())
    }
}

struct FreedesktopNotificationServer {
    center: Arc<NotificationCenter>,
    connection: Arc<Mutex<Option<Connection>>>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl FreedesktopNotificationServer {
    #[expect(
        clippy::too_many_arguments,
        reason = "the Freedesktop Notifications Notify method has a fixed D-Bus wire signature"
    )]
    async fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        _app_icon: &str,
        summary: &str,
        body: &str,
        _actions: Vec<String>,
        _hints: HashMap<String, OwnedVariant>,
        _expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> u32 {
        let source = header
            .sender()
            .map(|sender| format!("{} ({sender})", bounded_text(app_name, 128)))
            .unwrap_or_else(|| bounded_text(app_name, 128));
        self.center
            .record_application(replaces_id, &source, summary, body)
    }

    async fn close_notification(&self, id: u32) -> zbus::fdo::Result<()> {
        if self.center.dismiss(id) {
            emit_notification_closed(&self.connection, id, 3)
                .await
                .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
        }
        Ok(())
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".to_owned()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Dock Notification Center".to_owned(),
            "resdon".to_owned(),
            env!("CARGO_PKG_VERSION").to_owned(),
            "1.2".to_owned(),
        )
    }
}

/// Runs the independent D-Bus notification service until the session ends.
pub async fn run_daemon() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let center = Arc::new(NotificationCenter::load());
    let connection_for_signals = Arc::new(Mutex::new(None));
    let (replace_tx, mut replace_rx) = tokio::sync::mpsc::unbounded_channel::<ReplacementRequest>();
    let connection = zbus::connection::Builder::session()
        .name(CONTROL_SERVICE)
        .serve_at(
            CONTROL_PATH,
            NotificationControl {
                center: Arc::clone(&center),
                connection: Arc::clone(&connection_for_signals),
                replace_tx,
            },
        )
        .serve_at(
            NOTIFICATIONS_PATH,
            FreedesktopNotificationServer {
                center: Arc::clone(&center),
                connection: Arc::clone(&connection_for_signals),
            },
        )
        .build()
        .await?;
    *connection_for_signals.lock() = Some(connection.clone());

    let initial_status = request_notification_service(&connection, center.replace_existing()).await;
    center.set_owns_notification_service(initial_status.0);
    tracing::info!(status = %initial_status.1, "Notification service started");

    let control_connection = connection.clone();
    let control_center = Arc::clone(&center);
    tokio::spawn(async move {
        while let Some(request) = replace_rx.recv().await {
            let status = request_notification_service(&control_connection, request.enabled).await;
            control_center.set_owns_notification_service(status.0);
            let _ = request.reply.send(status.1);
        }
    });

    spawn_system_event_monitor(Arc::clone(&center));
    tokio::spawn(monitor_mpris(Arc::clone(&center)));
    std::future::pending::<()>().await;
    Ok(())
}

async fn emit_notification_closed(
    connection: &Arc<Mutex<Option<Connection>>>,
    id: u32,
    reason: u32,
) -> zbus::Result<()> {
    let connection = connection.lock().clone();
    if let Some(connection) = connection {
        let emitter = SignalEmitter::new(&connection, NOTIFICATIONS_PATH)?;
        emitter
            .emit(
                "org.freedesktop.Notifications",
                "NotificationClosed",
                &(id, reason),
            )
            .await?;
    }
    Ok(())
}

async fn request_notification_service(connection: &Connection, replace: bool) -> (bool, String) {
    let flags = notification_name_flags(replace);
    let request = connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "RequestName",
            &(NOTIFICATIONS_SERVICE, flags),
        )
        .await;
    match request {
        Ok(reply) => match reply.body().deserialize::<u32>() {
            Ok(1 | 4) => (true, "Dock is receiving desktop notifications".to_owned()),
            Ok(3) => (
                false,
                if replace {
                    "Another notification daemon owns the service and did not allow replacement"
                        .to_owned()
                } else {
                    "Another notification daemon owns the service; replacement is disabled"
                        .to_owned()
                },
            ),
            Ok(2) => (
                false,
                "Dock could not acquire the notification service without queueing".to_owned(),
            ),
            Ok(code) => (
                false,
                format!("Unexpected notification service D-Bus response {code}"),
            ),
            Err(error) => (
                false,
                format!("Could not read notification service response: {error}"),
            ),
        },
        Err(error) => (
            false,
            format!("Could not request notification service: {error}"),
        ),
    }
}

fn service_status(center: &NotificationCenter) -> String {
    if center.owns_notification_service() {
        "Dock owns org.freedesktop.Notifications".to_owned()
    } else {
        "External application notifications are unavailable until Dock can own the session notification service".to_owned()
    }
}

fn spawn_system_event_monitor(center: Arc<NotificationCenter>) {
    if let Err(error) = std::thread::Builder::new()
        .name("dock-notification-system-events".to_owned())
        .spawn(move || {
            let mut previous_devices: Option<HashMap<String, String>> = None;
            let mut previous_bluetooth: Option<HashMap<String, String>> = None;
            let mut previous_network: Option<(Option<String>, bool)> = None;
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::warn!(%error, "Could not start notification system-event monitor");
                    return;
                }
            };
            let mut system_bus = None;
            loop {
                if let Ok(devices) = crate::services::connected_devices::scan_connected_devices() {
                    let current = devices
                        .into_iter()
                        .map(|device| (device.id, device.name))
                        .collect::<HashMap<_, _>>();
                    if let Some(previous) = &previous_devices {
                        record_device_changes(&center, "USB", previous, &current);
                    }
                    previous_devices = Some(current);
                }

                if system_bus.is_none() {
                    system_bus = runtime.block_on(zbus::Connection::system()).ok();
                }
                if let Some(connection) = system_bus.as_ref() {
                    let snapshot =
                        runtime.block_on(crate::app::bluetooth::read_snapshot(connection));
                    if snapshot.available {
                        let current = snapshot
                            .devices
                            .into_iter()
                            .filter(|device| device.connected)
                            .map(|device| (device.path, device.name))
                            .collect::<HashMap<_, _>>();
                        if let Some(previous) = &previous_bluetooth {
                            record_device_changes(&center, "Bluetooth", previous, &current);
                        }
                        previous_bluetooth = Some(current);
                    } else {
                        system_bus = None;
                    }
                }

                let network = crate::app::network::current_network_status();
                if let Some((previous_interface, was_online)) = previous_network.as_ref() {
                    if *was_online != network.1 {
                        let kind = if network.1 {
                            NotificationKind::NetworkConnected
                        } else {
                            NotificationKind::NetworkDisconnected
                        };
                        center.record_event(
                            kind.clone(),
                            "Network",
                            kind.label(),
                            network
                                .0
                                .as_deref()
                                .or(previous_interface.as_deref())
                                .unwrap_or("Default network route changed"),
                        );
                    }
                }
                previous_network = Some(network);
                std::thread::sleep(Duration::from_secs(3));
            }
        })
    {
        tracing::warn!(%error, "Could not start notification system-event monitor");
    }
}

fn record_device_changes(
    center: &NotificationCenter,
    source: &str,
    previous: &HashMap<String, String>,
    current: &HashMap<String, String>,
) {
    let title_source = if source == "Bluetooth" {
        "Bluetooth device"
    } else {
        "Device"
    };
    for (id, name) in current.iter().filter(|(id, _)| !previous.contains_key(*id)) {
        let _ = id;
        center.record_event(
            NotificationKind::DeviceConnected,
            source,
            &format!("{title_source} connected"),
            name,
        );
    }
    for (id, name) in previous.iter().filter(|(id, _)| !current.contains_key(*id)) {
        let _ = id;
        center.record_event(
            NotificationKind::DeviceDisconnected,
            source,
            &format!("{title_source} disconnected"),
            name,
        );
    }
}

async fn monitor_mpris(center: Arc<NotificationCenter>) {
    let mut previous = HashMap::<String, String>::new();
    let mut connection = None;
    loop {
        if connection.is_none() {
            connection = Connection::session().await.ok();
        }
        if let Some(active_connection) = connection.as_ref() {
            if let Ok(dbus) = zbus::fdo::DBusProxy::new(active_connection).await {
                if let Ok(names) = dbus.list_names().await {
                    let current_names = names
                        .into_iter()
                        .map(|name| name.to_string())
                        .filter(|name| name.starts_with("org.mpris.MediaPlayer2."))
                        .collect::<HashSet<_>>();
                    let mut current = HashMap::new();
                    for name in &current_names {
                        let Ok(proxy) = zbus::Proxy::new(
                            active_connection,
                            name.as_str(),
                            "/org/mpris/MediaPlayer2",
                            "org.mpris.MediaPlayer2.Player",
                        )
                        .await
                        else {
                            continue;
                        };
                        let Ok(status) = proxy.get_property::<String>("PlaybackStatus").await
                        else {
                            continue;
                        };
                        if let Some(old_status) = previous.get(name) {
                            if old_status != "Playing" && status == "Playing" {
                                center.record_event(
                                    NotificationKind::MediaStarted,
                                    name,
                                    "Media playing",
                                    &media_player_label(name),
                                );
                            } else if old_status == "Playing" && status == "Stopped" {
                                center.record_event(
                                    NotificationKind::MediaStopped,
                                    name,
                                    "Playback stopped",
                                    &media_player_label(name),
                                );
                            }
                        }
                        current.insert(name.clone(), status);
                    }
                    for (name, status) in previous.iter() {
                        if status == "Playing" && !current_names.contains(name) {
                            center.record_event(
                                NotificationKind::MediaStopped,
                                name,
                                "Playback stopped",
                                &media_player_label(name),
                            );
                        }
                    }
                    previous = current;
                } else {
                    connection = None;
                }
            } else {
                connection = None;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn media_player_label(bus_name: &str) -> String {
    bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .unwrap_or(bus_name)
        .replace(['.', '_'], " ")
}

#[cfg(test)]
mod tests {
    use super::{
        classify_application_notification, NotificationCenter, NotificationKind, MAX_HISTORY,
    };
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_center() -> (NotificationCenter, std::path::PathBuf) {
        static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "dock-notifications-{}-{}-{}",
            std::process::id(),
            super::now_millis(),
            NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let center = NotificationCenter::load_from_paths(
            root.join("state/notifications.json"),
            root.join("config/notifications.json"),
        );
        (center, root)
    }

    #[test]
    fn history_is_bounded_newest_first_and_persistent() {
        let (center, root) = test_center();
        for index in 0..MAX_HISTORY + 3 {
            center.record_event(
                NotificationKind::Application,
                "test",
                &format!("message {index}"),
                "",
            );
        }
        let notifications = center.notifications();
        assert_eq!(notifications.len(), MAX_HISTORY);
        assert_eq!(
            notifications[0].title,
            format!("message {}", MAX_HISTORY + 2)
        );

        let reloaded = NotificationCenter::load_from_paths(
            root.join("state/notifications.json"),
            root.join("config/notifications.json"),
        );
        assert_eq!(reloaded.notifications(), notifications);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn application_replacement_updates_existing_notification_and_dismiss_keeps_history() {
        let (center, root) = test_center();
        let id = center.record_application(0, "Mail", "Old subject", "old body");
        center.record_event(NotificationKind::Application, "Browser", "Other alert", "");
        assert_eq!(
            center.record_application(id, "Mail", "New subject", "new body"),
            id
        );
        assert_eq!(center.notifications().len(), 2);
        assert_eq!(center.notifications()[0].id, id);
        assert_eq!(center.notifications()[0].title, "New subject");
        assert!(center.dismiss(id));
        assert!(!center.dismiss(id));
        assert!(center.notifications()[0].dismissed);
        center.clear();
        assert!(center.notifications().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn common_mail_and_completed_download_notifications_are_classified() {
        assert_eq!(
            classify_application_notification("Thunderbird", "Inbox", "1 new message"),
            NotificationKind::Email
        );
        assert_eq!(
            classify_application_notification("Firefox", "Download complete", "archive.zip"),
            NotificationKind::Download
        );
        assert_eq!(
            classify_application_notification("Firefox", "Update available", ""),
            NotificationKind::Application
        );
    }

    #[test]
    fn usb_and_bluetooth_snapshot_changes_record_connect_and_disconnect() {
        let (center, root) = test_center();
        let usb_previous = HashMap::from([("usb-1".to_owned(), "USB keyboard".to_owned())]);
        let usb_current = HashMap::from([("usb-2".to_owned(), "USB mouse".to_owned())]);
        let bluetooth_previous =
            HashMap::from([("/bluez/device/a".to_owned(), "Bluetooth headset".to_owned())]);
        let bluetooth_current =
            HashMap::from([("/bluez/device/b".to_owned(), "Bluetooth speaker".to_owned())]);
        super::record_device_changes(&center, "USB", &usb_previous, &usb_current);
        super::record_device_changes(
            &center,
            "Bluetooth",
            &bluetooth_previous,
            &bluetooth_current,
        );
        let notifications = center.notifications();
        assert_eq!(notifications.len(), 4);
        assert_eq!(notifications[0].kind, NotificationKind::DeviceDisconnected);
        assert_eq!(notifications[0].source, "Bluetooth");
        assert_eq!(notifications[0].body, "Bluetooth headset");
        assert_eq!(notifications[1].kind, NotificationKind::DeviceConnected);
        assert_eq!(notifications[1].source, "Bluetooth");
        assert_eq!(notifications[1].body, "Bluetooth speaker");
        assert_eq!(notifications[2].kind, NotificationKind::DeviceDisconnected);
        assert_eq!(notifications[2].source, "USB");
        assert_eq!(notifications[2].body, "USB keyboard");
        assert_eq!(notifications[3].kind, NotificationKind::DeviceConnected);
        assert_eq!(notifications[3].source, "USB");
        assert_eq!(notifications[3].body, "USB mouse");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_setting_is_persisted_and_dbus_requests_do_not_queue() {
        let (center, root) = test_center();
        assert!(center.replace_existing());
        center.set_replace_existing(false).unwrap();
        assert!(!center.replace_existing());
        let reloaded = NotificationCenter::load_from_paths(
            root.join("state/notifications.json"),
            root.join("config/notifications.json"),
        );
        assert!(!reloaded.replace_existing());
        assert_eq!(super::notification_name_flags(false), 4);
        assert_eq!(super::notification_name_flags(true), 6);
        std::fs::remove_dir_all(root).unwrap();
    }
}
