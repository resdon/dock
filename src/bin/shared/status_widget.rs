use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use library::app::audio::spawn_audio_monitor_with_notify_fd;
use library::app::bluetooth::spawn_bluetooth_monitor;
use library::app::network::{spawn_network_monitor, NetworkSnapshot};
use library::geometry::Point;
use library::gui::{
    build_draw_commands, Button, GuiTheme, GuiVisualState, GuiWindow, Image, Label, ProgressBar,
    TextField, WindowBorderStyle, WindowDimensions, WindowElement, WindowSection,
};
use library::models::{
    AudioAction, AudioSliderTarget, AudioSnapshot, BluetoothAction, BluetoothSnapshot,
    MAX_OUTPUT_VOLUME, MAX_STREAM_VOLUME,
};
use library::services::connected_devices::{ConnectedDevice, ConnectedDeviceKind};
use library::services::notifications::NotificationSnapshot;
use library::widget_config::{load_widget_settings, save_widget_settings, WidgetSettings};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dmabuf::{DmabufFeedback, DmabufHandler, DmabufState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryHandler, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::backend::ObjectId;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_keyboard::WlKeyboard;
use wayland_client::protocol::wl_output::{Transform, WlOutput};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Proxy, QueueHandle};

#[path = "widget_placement.rs"]
mod widget_placement;
#[path = "widget_renderer.rs"]
mod widget_renderer;

const NETWORK_PANEL_WIDTH: u32 = 163;
const NETWORK_PANEL_HEIGHT: u32 = 192;
const KEYBOARD_PANEL_WIDTH: u32 = 148;
const KEYBOARD_PANEL_HEIGHT: u32 = 104;
const KEYBOARD_FLAG_WIDTH: u32 = 40;
const KEYBOARD_FLAG_HEIGHT: u32 = 28;
const KEYBOARD_FLAG_FIRST_X: f64 = 8.0;
const KEYBOARD_FLAG_FIRST_Y: f64 = 56.0;
const KEYBOARD_FLAG_STEP_X: f64 = 24.0;
const KEYBOARD_FLAG_DISPLAY_WIDTH: f64 = 20.0;
const KEYBOARD_FLAG_DISPLAY_HEIGHT: f64 = 14.0;
const KEYBOARD_GROUP_TOGGLE_DELAY_MS: u32 = 20;
const AUDIO_PANEL_WIDTH: u32 = 380;
const AUDIO_PANEL_HEIGHT: u32 = 384;
const BLUETOOTH_PANEL_WIDTH: u32 = 380;
const BLUETOOTH_PANEL_HEIGHT: u32 = 360;
const DEVICES_PANEL_WIDTH: u32 = 380;
const DEVICES_PANEL_HEIGHT: u32 = 360;
const NOTIFICATIONS_PANEL_WIDTH: u32 = 460;
const NOTIFICATIONS_PANEL_HEIGHT: u32 = 480;
const PANEL_MARGIN: i32 = 12;
const MAX_IN_FLIGHT_BUFFERS: usize = 3;
const PANEL_CORNER_RADIUS: f64 = 12.0;
const PANEL_BACKGROUND_TEXTURE: &str = "standalone-status-background";
const STATUS_CLOSE_BUTTON_ID: &str = "standalone-widget-close";
const STATUS_CLOSE_TEXTURE: &str = "standalone-status-close-button";
const STATUS_CLOSE_BUTTON_SIZE: u32 = 30;
const AUDIO_OUTPUT_SPEAKERS_ICON: &str = "audio-widget:output-speakers";
const AUDIO_OUTPUT_HEADPHONES_ICON: &str = "audio-widget:output-headphones";
const AUDIO_INPUT_MICROPHONE_ICON: &str = "audio-widget:input-microphone";
const AUDIO_APPLICATION_STREAM_ICON: &str = "audio-widget:application-stream";
const AUDIO_APPLICATION_STREAM_ICON_PREFIX: &str = "audio-widget:application-stream:";
const AUDIO_MUTED_SPEAKER_ICON: &str = "audio-widget:muted-speaker";
const AUDIO_MUTED_MICROPHONE_ICON: &str = "audio-widget:muted-microphone";
const AUDIO_WIDGET_ICON_SIZE: u32 = 32;
const AUDIO_ICON_DISPLAY_SIZE: f64 = 20.0;
const AUDIO_WIDGET_ICON_ASSETS: [(&str, &str); 6] = [
    (AUDIO_OUTPUT_SPEAKERS_ICON, "audio-speaker-left-side.svg"),
    (AUDIO_OUTPUT_HEADPHONES_ICON, "audio-headphones.svg"),
    (AUDIO_INPUT_MICROPHONE_ICON, "audio-input-microphone.svg"),
    (AUDIO_APPLICATION_STREAM_ICON, "audio-card.svg"),
    (AUDIO_MUTED_SPEAKER_ICON, "audio-speaker-muted.svg"),
    (AUDIO_MUTED_MICROPHONE_ICON, "audio-microphone-muted.svg"),
];
const EVENT_POLL_TIMEOUT_MS: i32 = 250;
const MEDIA_POLL_TIMEOUT_MS: i32 = 1000;
const BUTTON_LEFT: u32 = 0x110;
const MAX_VISIBLE_AUDIO_STREAMS: usize = 3;
const MAX_VISIBLE_BLUETOOTH_DEVICES: usize = 5;
const MAX_VISIBLE_CONNECTED_DEVICES: usize = 5;
const MAX_VISIBLE_NOTIFICATIONS: usize = 5;
const WIDGET_FONT_FAMILY: &str = "Noto Serif";
const WIDGET_FONT_FILE: &str = "font.ttf";
const CONNECTED_DEVICE_ICON_ASSETS: [(&str, &str); 7] = [
    ("devices-widget:camera-web.svg", "camera-web.svg"),
    ("devices-widget:input-keyboard.svg", "input-keyboard.svg"),
    ("devices-widget:input-mouse.svg", "input-mouse.svg"),
    ("devices-widget:input-gaming.svg", "input-gaming.svg"),
    ("devices-widget:printer.svg", "printer.svg"),
    (
        "devices-widget:media-flash-memory-stick.svg",
        "media-flash-memory-stick.svg",
    ),
    ("devices-widget:drive-multidisk.svg", "drive-multidisk.svg"),
];

fn widget_font_data() -> Option<Vec<u8>> {
    let font_path = library::find_dock_data_file(format!("fonts/{WIDGET_FONT_FILE}"))?;
    std::fs::read(font_path).ok()
}

fn register_widget_font(renderer: &mut wgpu_api::Renderer) -> Option<&'static str> {
    let font_data = widget_font_data()?;
    renderer.register_font_data(WIDGET_FONT_FAMILY, &font_data);
    Some(WIDGET_FONT_FAMILY)
}

fn keyboard_layouts_for_widget() -> Vec<String> {
    if let Ok(layouts) = std::env::var("DOCK_KEYBOARD_LAYOUTS") {
        let parsed = parse_keyboard_layout_list(&layouts);
        if !parsed.is_empty() {
            return parsed;
        }
    }

    let mut candidates = Vec::new();
    for variable in ["XKB_DEFAULT_LAYOUT", "XKB_LAYOUT"] {
        if let Ok(layouts) = std::env::var(variable) {
            candidates.push(layouts);
        }
    }
    if let Ok(output) = Command::new("setxkbmap").arg("-query").output() {
        if output.status.success() {
            let query = String::from_utf8_lossy(&output.stdout);
            if let Some(layouts) = query.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key.trim() == "layout").then(|| value.trim().to_owned())
            }) {
                candidates.push(layouts);
            }
        }
    }
    if let Ok(contents) = std::fs::read_to_string("/etc/default/keyboard") {
        if let Some(layouts) = contents.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "XKBLAYOUT").then(|| value.trim().trim_matches(['"', '\'']).to_owned())
        }) {
            candidates.push(layouts);
        }
    }

    candidates
        .iter()
        .find_map(|layouts| {
            let parsed = parse_keyboard_layout_list(layouts);
            (!parsed.is_empty()).then_some(parsed)
        })
        .unwrap_or_default()
}

fn parse_keyboard_layout_list(layouts: &str) -> Vec<String> {
    let mut parsed = Vec::new();
    for layout in layouts.split(',').filter_map(normalize_layout_label) {
        if !parsed.contains(&layout) {
            parsed.push(layout);
        }
    }
    parsed
}

fn keyboard_flag_asset_code(layout: &str) -> Option<String> {
    let layout = layout.trim().to_ascii_lowercase();
    if layout.is_empty()
        || !layout.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
    {
        return None;
    }

    Some(match layout.as_str() {
        "en" | "eng" => "gb-eng".to_owned(),
        "uk" => "gb".to_owned(),
        "sco" => "gb-sct".to_owned(),
        "wel" | "cym" => "gb-wls".to_owned(),
        "nir" => "gb-nir".to_owned(),
        _ => layout,
    })
}

fn keyboard_flag_asset_for_layout(layout: &str) -> Option<String> {
    let asset_code = keyboard_flag_asset_code(layout)?;
    keyboard_flag_svg_path(&asset_code)
        .is_some()
        .then_some(asset_code)
}

fn keyboard_flag_texture_key(asset_code: &str) -> String {
    format!("keyboard-widget:flag:{asset_code}")
}

fn keyboard_flag_svg_path(asset_code: &str) -> Option<PathBuf> {
    if !asset_code.chars().all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    }) {
        return None;
    }
    library::find_dock_data_file(format!("svg/systray/flags/{asset_code}.svg"))
}

fn audio_widget_icon_path(filename: &str) -> Option<PathBuf> {
    if !AUDIO_WIDGET_ICON_ASSETS
        .iter()
        .any(|(_, asset_filename)| *asset_filename == filename)
    {
        return None;
    }

    library::find_dock_data_file(format!("svg/systray/audio-widget/{filename}"))
}

fn connected_device_icon_asset_path(filename: &str) -> Option<PathBuf> {
    if !CONNECTED_DEVICE_ICON_ASSETS
        .iter()
        .any(|(_, asset_filename)| *asset_filename == filename)
    {
        return None;
    }
    library::find_dock_data_file(format!("svg/devices/{filename}"))
}

fn connected_device_icon_texture_key(kind: ConnectedDeviceKind) -> &'static str {
    let filename = kind.icon_filename();
    CONNECTED_DEVICE_ICON_ASSETS
        .iter()
        .find_map(|(texture_key, asset_filename)| {
            (*asset_filename == filename).then_some(*texture_key)
        })
        .unwrap_or("devices-widget:drive-multidisk.svg")
}

fn rasterize_keyboard_flag(svg_data: &[u8]) -> Option<Vec<u8>> {
    use resvg::tiny_skia::{Pixmap, Transform};
    use resvg::usvg::Options;

    let tree = library::parse_svg(svg_data, &Options::default()).ok()?;
    let size = tree.size();
    let scale = (KEYBOARD_FLAG_WIDTH as f32 / size.width())
        .min(KEYBOARD_FLAG_HEIGHT as f32 / size.height());
    let rendered_width = size.width() * scale;
    let rendered_height = size.height() * scale;
    let transform = Transform::from_scale(scale, scale).post_translate(
        (KEYBOARD_FLAG_WIDTH as f32 - rendered_width) / 2.0,
        (KEYBOARD_FLAG_HEIGHT as f32 - rendered_height) / 2.0,
    );
    let mut pixmap = Pixmap::new(KEYBOARD_FLAG_WIDTH, KEYBOARD_FLAG_HEIGHT)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap.data().to_vec())
}

fn rasterize_audio_widget_icon(svg_data: &[u8]) -> Option<Vec<u8>> {
    use resvg::tiny_skia::{Pixmap, Transform};
    use resvg::usvg::Options;

    let tree = library::parse_svg(svg_data, &Options::default()).ok()?;
    let size = tree.size();
    let scale = (AUDIO_WIDGET_ICON_SIZE as f32 / size.width())
        .min(AUDIO_WIDGET_ICON_SIZE as f32 / size.height());
    let rendered_width = size.width() * scale;
    let rendered_height = size.height() * scale;
    let transform = Transform::from_scale(scale, scale).post_translate(
        (AUDIO_WIDGET_ICON_SIZE as f32 - rendered_width) / 2.0,
        (AUDIO_WIDGET_ICON_SIZE as f32 - rendered_height) / 2.0,
    );
    let mut pixmap = Pixmap::new(AUDIO_WIDGET_ICON_SIZE, AUDIO_WIDGET_ICON_SIZE)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap.data().to_vec())
}

fn audio_output_icon_texture_key(snapshot: &AudioSnapshot) -> &'static str {
    let device_name = default_audio_device_name(&snapshot.outputs, snapshot.default_output)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ["headphone", "headset", "earbud"]
        .iter()
        .any(|kind| device_name.contains(kind))
    {
        AUDIO_OUTPUT_HEADPHONES_ICON
    } else {
        AUDIO_OUTPUT_SPEAKERS_ICON
    }
}

fn audio_stream_icon_texture_key(stream_name: &str) -> String {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    stream_name.to_ascii_lowercase().hash(&mut hasher);
    format!(
        "{AUDIO_APPLICATION_STREAM_ICON_PREFIX}{:016x}",
        hasher.finish()
    )
}

fn apply_named_font(commands: &mut [wgpu_api::DrawCommand], font_family: &str) {
    for command in commands {
        let current = std::mem::replace(command, wgpu_api::DrawCommand::PopClip);
        *command = match current {
            wgpu_api::DrawCommand::Text {
                position,
                content,
                font_size,
                color,
                align,
            } => wgpu_api::DrawCommand::TextWithFont {
                position,
                content,
                font_size,
                color,
                align,
                font_family: font_family.to_owned(),
            },
            other => other,
        };
    }
}

fn apply_network_colors(commands: &mut [wgpu_api::DrawCommand]) {
    for command in commands {
        let (content, color) = match command {
            wgpu_api::DrawCommand::Text { content, color, .. }
            | wgpu_api::DrawCommand::TextWithFont { content, color, .. } => (content, color),
            _ => continue,
        };
        let color_override = match content.as_str() {
            "Network" => Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)),
            "Link · Online" => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            text if text.starts_with("Link · ") => {
                Some(wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0))
            }
            text if text.starts_with("↓ ") => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            text if text.starts_with("↑ ") => Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)),
            text if text.starts_with("Ping · ") => {
                Some(wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0))
            }
            _ => None,
        };
        if let Some(color_override) = color_override {
            *color = color_override;
        }
    }
}

fn apply_keyboard_colors(commands: &mut [wgpu_api::DrawCommand]) {
    for command in commands {
        let (content, color) = match command {
            wgpu_api::DrawCommand::Text { content, color, .. }
            | wgpu_api::DrawCommand::TextWithFont { content, color, .. } => (content, color),
            _ => continue,
        };
        let color_override = if content.starts_with("Available · ") {
            Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0))
        } else if content.starts_with("Selected · ") {
            Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0))
        } else {
            None
        };
        if let Some(color_override) = color_override {
            *color = color_override;
        }
    }
}

fn apply_audio_colors(commands: &mut [wgpu_api::DrawCommand]) {
    for command in commands {
        let (content, color) = match command {
            wgpu_api::DrawCommand::Text { content, color, .. }
            | wgpu_api::DrawCommand::TextWithFont { content, color, .. } => (content, color),
            _ => continue,
        };
        let color_override = match content.as_str() {
            "Volume Mixer" => Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)),
            text if text.starts_with("Output · ") => {
                Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0))
            }
            "PipeWire audio controls" => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            text if text.starts_with("Input · ") => {
                Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0))
            }
            "Audio service unavailable" => Some(wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0)),
            text if text.starts_with("Application streams · ") => {
                Some(wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0))
            }
            _ => None,
        };
        if let Some(color_override) = color_override {
            *color = color_override;
        }
    }
}

fn apply_bluetooth_colors(commands: &mut [wgpu_api::DrawCommand]) {
    for command in commands {
        let (content, color) = match command {
            wgpu_api::DrawCommand::Text { content, color, .. }
            | wgpu_api::DrawCommand::TextWithFont { content, color, .. } => (content, color),
            _ => continue,
        };
        let color_override = match content.as_str() {
            "Bluetooth" => Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)),
            "Bluetooth service unavailable" => Some(wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0)),
            "Nearby and paired devices" | "No devices found" => {
                Some(wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0))
            }
            "Ready" => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            text if text.ends_with(" · On") || text.ends_with(" · Connected") => {
                Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0))
            }
            text if text.ends_with(" · Off") || text.ends_with(" · Paired") => {
                Some(wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0))
            }
            text if text.ends_with(" · Available") => {
                Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0))
            }
            text if text == "Scanning" || text.starts_with("Discovery ") => {
                Some(wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0))
            }
            text if text.starts_with("Error:")
                || text.starts_with("Could not start Bluetooth monitor:")
                || text.starts_with("System D-Bus unavailable:") =>
            {
                Some(wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0))
            }
            _ => None,
        };
        if let Some(color_override) = color_override {
            *color = color_override;
        }
    }
}

fn apply_font_scale(commands: &mut [wgpu_api::DrawCommand], scale: f64) {
    let scale = scale as f32;
    for command in commands {
        match command {
            wgpu_api::DrawCommand::Text { font_size, .. }
            | wgpu_api::DrawCommand::TextWithFont { font_size, .. }
            | wgpu_api::DrawCommand::TextWithMaxWidth { font_size, .. } => *font_size *= scale,
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(super) enum StatusWidgetKind {
    Network,
    Keyboard,
    AudioMixer,
    Bluetooth,
    ConnectedDevices,
    Notifications,
    Settings,
    DesktopSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotificationWidgetAction {
    Dismiss(u32),
    ClearHistory,
    SetReplaceExisting(bool),
    PreviousPage,
    NextPage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NotificationWidgetUpdate {
    snapshot: Option<NotificationSnapshot>,
    error: Option<String>,
    message: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsTab {
    #[default]
    Dock,
    Layout,
    AppTray,
    Systray,
    Time,
    Date,
    User,
    Desktop,
    Effects,
    Network,
    Keyboard,
    Audio,
    Bluetooth,
    Devices,
    Notifications,
    Monitor,
    Volume,
}

impl SettingsTab {
    const ALL: [Self; 17] = [
        Self::Dock,
        Self::Layout,
        Self::AppTray,
        Self::Systray,
        Self::Time,
        Self::Date,
        Self::User,
        Self::Desktop,
        Self::Effects,
        Self::Network,
        Self::Keyboard,
        Self::Audio,
        Self::Bluetooth,
        Self::Devices,
        Self::Notifications,
        Self::Monitor,
        Self::Volume,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Dock => "Dock",
            Self::Layout => "Layout",
            Self::AppTray => "App tray",
            Self::Systray => "Systray",
            Self::Time => "Time",
            Self::Date => "Date",
            Self::User => "User",
            Self::Desktop => "Desktop",
            Self::Effects => "Effects",
            Self::Network => "Network",
            Self::Keyboard => "Keyboard",
            Self::Audio => "Audio",
            Self::Bluetooth => "Bluetooth",
            Self::Devices => "Devices",
            Self::Notifications => "Notifications",
            Self::Monitor => "Monitor",
            Self::Volume => "Volumes",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Dock => "dock",
            Self::Layout => "layout",
            Self::AppTray => "app-tray",
            Self::Systray => "systray",
            Self::Time => "time",
            Self::Date => "date",
            Self::User => "user",
            Self::Desktop => "desktop",
            Self::Effects => "effects",
            Self::Network => "network",
            Self::Keyboard => "keyboard",
            Self::Audio => "audio",
            Self::Bluetooth => "bluetooth",
            Self::Devices => "devices",
            Self::Notifications => "notifications",
            Self::Monitor => "monitor",
            Self::Volume => "volumes",
        }
    }

    fn widget_name(self) -> Option<&'static str> {
        match self {
            Self::Network => Some("network-widget"),
            Self::Keyboard => Some("keyboard-widget"),
            Self::Audio => Some("audio-widget"),
            Self::Bluetooth => Some("bluetooth-widget"),
            Self::Devices => Some("devices-widget"),
            Self::Notifications => Some("notification-widget"),
            Self::Monitor => Some("monitor-widget"),
            Self::Volume => Some("volume-widget"),
            Self::Dock
            | Self::Layout
            | Self::AppTray
            | Self::Systray
            | Self::Time
            | Self::Date
            | Self::User
            | Self::Desktop
            | Self::Effects => None,
        }
    }

    fn supports_corner_radius(self) -> bool {
        matches!(
            self,
            Self::Network
                | Self::Keyboard
                | Self::Audio
                | Self::Bluetooth
                | Self::Devices
                | Self::Notifications
        )
    }

    fn supports_font_scale(self) -> bool {
        matches!(
            self,
            Self::Network
                | Self::Keyboard
                | Self::Audio
                | Self::Bluetooth
                | Self::Devices
                | Self::Notifications
                | Self::Monitor
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
enum SettingsAction {
    SelectTab(SettingsTab),
    SetAnchor(library::config::DockAnchor),
    ToggleAutoHide,
    ToggleAccountRow,
    ToggleDesktop,
    ToggleDateTime,
    ToggleStatusIcons,
    ToggleAppTrayBorder,
    ToggleDesktopGridLines,
    ToggleClickAnimation,
    ToggleBounceAnimation,
    OpenDesktopSettings,
    DecreaseIconSize,
    IncreaseIconSize,
    DecreaseDockMargin,
    IncreaseDockMargin,
    DecreaseDockSpacing,
    IncreaseDockSpacing,
    DecreaseStatusStripGap,
    IncreaseStatusStripGap,
    DecreaseDateTimeGap,
    IncreaseDateTimeGap,
    DecreaseRunningAppsGap,
    IncreaseRunningAppsGap,
    DecreaseSystemTrayGap,
    IncreaseSystemTrayGap,
    DecreaseAccountFontSize,
    IncreaseAccountFontSize,
    DecreaseAccountOffsetX,
    IncreaseAccountOffsetX,
    DecreaseAccountOffsetY,
    IncreaseAccountOffsetY,
    AdjustPosition(SettingsNumericField, bool),
    DecreaseTimeFontSize,
    IncreaseTimeFontSize,
    DecreaseDateFontSize,
    IncreaseDateFontSize,
    DecreaseAppTrayBorderThickness,
    IncreaseAppTrayBorderThickness,
    DecreaseWidgetMargin,
    IncreaseWidgetMargin,
    DecreaseWidgetCornerRadius,
    IncreaseWidgetCornerRadius,
    DecreaseWidgetFontScale,
    IncreaseWidgetFontScale,
    DecreaseNetworkWidth,
    IncreaseNetworkWidth,
    DecreaseNetworkHeight,
    IncreaseNetworkHeight,
    DecreaseNetworkRefresh,
    IncreaseNetworkRefresh,
    DecreaseWidgetVisibleItems,
    IncreaseWidgetVisibleItems,
    DecreaseMonitorRefresh,
    IncreaseMonitorRefresh,
    ToggleVolumeCloseButton,
    ToggleVolumeRefreshButton,
    DecreaseVolumeRefreshInterval,
    IncreaseVolumeRefreshInterval,
    Apply,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsNumericField {
    DockMargin,
    DockSpacing,
    StatusStripGap,
    DateTimeGap,
    RunningAppsGap,
    SystemTrayGap,
    AccountOffsetX,
    AccountOffsetY,
    TimeOffsetX,
    TimeOffsetY,
    DateOffsetX,
    DateOffsetY,
}

impl SettingsNumericField {
    fn id(self) -> &'static str {
        match self {
            Self::DockMargin => "settings-position-dock-margin",
            Self::DockSpacing => "settings-position-dock-spacing",
            Self::StatusStripGap => "settings-position-status-strip-gap",
            Self::DateTimeGap => "settings-position-date-time-gap",
            Self::RunningAppsGap => "settings-position-running-apps-gap",
            Self::SystemTrayGap => "settings-position-system-tray-gap",
            Self::AccountOffsetX => "settings-position-account-offset-x",
            Self::AccountOffsetY => "settings-position-account-offset-y",
            Self::TimeOffsetX => "settings-position-time-offset-x",
            Self::TimeOffsetY => "settings-position-time-offset-y",
            Self::DateOffsetX => "settings-position-date-offset-x",
            Self::DateOffsetY => "settings-position-date-offset-y",
        }
    }

    fn bounds(self) -> (i32, i32) {
        match self {
            Self::AccountOffsetX | Self::AccountOffsetY => (-32, 32),
            Self::TimeOffsetX | Self::TimeOffsetY | Self::DateOffsetX | Self::DateOffsetY => {
                (-128, 128)
            }
            Self::DockSpacing => (0, 64),
            Self::DockMargin => (0, 256),
            Self::StatusStripGap
            | Self::DateTimeGap
            | Self::RunningAppsGap
            | Self::SystemTrayGap => (0, 128),
        }
    }
}

impl StatusWidgetKind {
    fn config_name(self) -> &'static str {
        match self {
            Self::Network => "network-widget",
            Self::Keyboard => "keyboard-widget",
            Self::AudioMixer => "audio-widget",
            Self::Bluetooth => "bluetooth-widget",
            Self::ConnectedDevices => "devices-widget",
            Self::Notifications => "notification-widget",
            Self::Settings => "settings-widget",
            Self::DesktopSettings => "desktop-settings-widget",
        }
    }

    fn dimensions(&self, settings: &WidgetSettings) -> WindowDimensions {
        let (width, height) = match self {
            Self::Network => (163, NETWORK_PANEL_HEIGHT),
            Self::Keyboard => (KEYBOARD_PANEL_WIDTH, KEYBOARD_PANEL_HEIGHT),
            Self::AudioMixer => (AUDIO_PANEL_WIDTH, AUDIO_PANEL_HEIGHT),
            Self::Bluetooth => (BLUETOOTH_PANEL_WIDTH, BLUETOOTH_PANEL_HEIGHT),
            Self::ConnectedDevices => (DEVICES_PANEL_WIDTH, DEVICES_PANEL_HEIGHT),
            Self::Notifications => (NOTIFICATIONS_PANEL_WIDTH, NOTIFICATIONS_PANEL_HEIGHT),
            Self::Settings => (560, 520),
            Self::DesktopSettings => (420, 440),
        };
        let configured_size = matches!(self, Self::Network);
        let width = if configured_size {
            settings.panel_width.unwrap_or(width)
        } else {
            width
        };
        let height = if configured_size {
            settings.panel_height.unwrap_or(height)
        } else {
            height
        };
        WindowDimensions::new(width as f64, height as f64)
    }

    fn layer_namespace(&self) -> &'static str {
        match self {
            Self::Network => "network-widget",
            Self::Keyboard => "keyboard-widget",
            Self::AudioMixer => "audio-widget",
            Self::Bluetooth => "bluetooth-widget",
            Self::ConnectedDevices => "devices-widget",
            Self::Notifications => "notification-widget",
            Self::Settings => "settings-widget",
            Self::DesktopSettings => "desktop-settings-widget",
        }
    }

    fn poll_timeout_ms(&self) -> i32 {
        match self {
            Self::AudioMixer | Self::Bluetooth => MEDIA_POLL_TIMEOUT_MS,
            Self::ConnectedDevices => MEDIA_POLL_TIMEOUT_MS,
            Self::Notifications => MEDIA_POLL_TIMEOUT_MS,
            Self::Network | Self::Keyboard | Self::Settings | Self::DesktopSettings => -1,
        }
    }
}

pub(super) fn run(kind: StatusWidgetKind) -> Result<()> {
    let renderer_init = widget_renderer::RendererInit::start()?;
    let settings = load_widget_settings(kind.config_name());
    let event_fd = Arc::new(create_eventfd()?);
    let (audio_tx, audio_rx) = mpsc::channel();
    let (audio_action_tx, audio_action_rx) = mpsc::channel();
    let (desktop_wallpaper_tx, desktop_wallpaper_rx) = mpsc::channel();
    let (connected_devices_tx, connected_devices_rx) = mpsc::sync_channel(1);
    let (notification_updates_tx, notification_updates_rx) = mpsc::sync_channel(1);
    let (notification_action_tx, notification_action_rx) = mpsc::channel();
    let _notification_monitor = if matches!(kind, StatusWidgetKind::Notifications) {
        Some(spawn_notification_widget_monitor(
            notification_updates_tx,
            notification_action_rx,
            Arc::clone(&event_fd),
        )?)
    } else {
        None
    };
    if matches!(kind, StatusWidgetKind::AudioMixer) {
        spawn_audio_monitor_with_notify_fd(audio_tx, audio_action_rx, Arc::clone(&event_fd));
    }

    let connection = Connection::connect_to_env().context("connecting to the Wayland display")?;
    let (globals, mut event_queue) = registry_queue_init::<StatusWidget>(&connection)
        .context("initializing the Wayland registry")?;
    let qh = event_queue.handle();
    let (network_tx, network_rx) = mpsc::sync_channel(1);
    let (keyboard_tx, keyboard_rx) = mpsc::sync_channel(1);
    let (bluetooth_tx, bluetooth_rx) = mpsc::channel();
    let (bluetooth_action_tx, bluetooth_action_rx) = tokio::sync::mpsc::unbounded_channel();
    let _network_monitor = match kind {
        StatusWidgetKind::Network => Some(
            spawn_network_monitor(
                network_tx,
                Arc::clone(&event_fd),
                Duration::from_millis(settings.refresh_interval_ms.unwrap_or(1_000)),
            )
            .context("starting the network monitor")?,
        ),
        StatusWidgetKind::Keyboard => None,
        StatusWidgetKind::AudioMixer
        | StatusWidgetKind::Bluetooth
        | StatusWidgetKind::ConnectedDevices
        | StatusWidgetKind::Settings
        | StatusWidgetKind::DesktopSettings
        | StatusWidgetKind::Notifications => None,
    };
    let _keyboard_monitor = match kind {
        StatusWidgetKind::Network => None,
        StatusWidgetKind::Keyboard => Some(KeyboardMonitor::spawn(
            keyboard_tx.clone(),
            Arc::clone(&event_fd),
            settings
                .layout_helper
                .clone()
                .unwrap_or_else(|| "xkb-monitor".to_owned()),
            settings
                .layout_helper_args
                .clone()
                .unwrap_or_else(|| vec!["-n".to_owned()]),
            std::env::var("DOCK_KEYBOARD_PARENT_UPDATES").as_deref() == Ok("1"),
        )?),
        StatusWidgetKind::AudioMixer
        | StatusWidgetKind::Bluetooth
        | StatusWidgetKind::ConnectedDevices
        | StatusWidgetKind::Settings
        | StatusWidgetKind::DesktopSettings
        | StatusWidgetKind::Notifications => None,
    };
    if matches!(kind, StatusWidgetKind::Bluetooth) {
        spawn_bluetooth_monitor(bluetooth_tx, bluetooth_action_rx);
    }
    let _connected_devices_monitor = if matches!(kind, StatusWidgetKind::ConnectedDevices) {
        Some(
            library::services::connected_devices::spawn_connected_device_monitor(
                connected_devices_tx,
                Duration::from_secs(2),
            )
            .context("starting the connected-device monitor")?,
        )
    } else {
        None
    };

    let renderer = renderer_init.finish()?;
    library::services::resource_monitor::start_resource_monitor();
    let mut widget = StatusWidget::new(StatusWidgetInit {
        globals: &globals,
        qh: &qh,
        renderer,
        kind,
        settings: settings.clone(),
        keyboard_updates_tx: keyboard_tx.clone(),
        update_event_fd: Arc::clone(&event_fd),
        audio_action_tx,
        bluetooth_action_tx,
        desktop_wallpaper_tx,
        desktop_wallpaper_rx,
        connected_devices_rx,
        notification_updates_rx,
        notification_action_tx,
    })?;
    event_queue.roundtrip(&mut widget)?;
    let requested_output_name = widget_placement::requested_output_name();
    let output = match requested_output_name.as_deref() {
        Some(name) => widget
            .output_state
            .outputs()
            .find(|output| {
                widget
                    .output_state
                    .info(output)
                    .is_some_and(|info| info.name.as_deref() == Some(name))
            })
            .with_context(|| format!("requested Wayland output {name} is unavailable"))?,
        None => widget
            .output_state
            .outputs()
            .next()
            .context("the Wayland compositor has no available output")?,
    };
    widget.output_id = Some(output.id());

    let surface = widget.compositor_state.create_surface(&qh);
    let layer = widget.layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Top,
        Some(kind.layer_namespace()),
        Some(&output),
    );
    let dimensions = kind.dimensions(&settings);
    let output_size = widget
        .output_state
        .info(&output)
        .and_then(|info| info.logical_size)
        .unwrap_or((1920, 1080));
    layer.set_size(dimensions.width as u32, dimensions.height as u32);
    widget.window_position = widget_placement::configure_layer_position(
        &layer,
        settings.panel_margin.unwrap_or(PANEL_MARGIN),
        output_size,
        (dimensions.width as u32, dimensions.height as u32),
    );
    widget.output_size = output_size;
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(if matches!(kind, StatusWidgetKind::Settings) {
        smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::OnDemand
    } else {
        smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None
    });
    layer.wl_surface().commit();
    widget.layer_surface = Some(layer);

    while !widget.closed {
        event_queue.dispatch_pending(&mut widget)?;
        match widget.kind {
            StatusWidgetKind::Network => drain_network_updates(&network_rx, &mut widget),
            StatusWidgetKind::Keyboard => drain_keyboard_updates(&keyboard_rx, &mut widget),
            StatusWidgetKind::AudioMixer => drain_audio_updates(&audio_rx, &mut widget),
            StatusWidgetKind::Bluetooth => drain_bluetooth_updates(&bluetooth_rx, &mut widget),
            StatusWidgetKind::ConnectedDevices => drain_connected_device_updates(&mut widget),
            StatusWidgetKind::Notifications => drain_notification_updates(&mut widget),
            StatusWidgetKind::Settings => {}
            StatusWidgetKind::DesktopSettings => drain_desktop_wallpaper_updates(&mut widget),
        }
        if widget.closed {
            break;
        }
        widget.render_if_needed(&qh)?;
        connection.flush()?;

        let Some(read_guard) = connection.prepare_read() else {
            continue;
        };
        let mut fds = [
            libc::pollfd {
                fd: read_guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: event_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let poll_result = unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                fds.len() as _,
                widget.kind.poll_timeout_ms(),
            )
        };
        if poll_result < 0 {
            let error = io::Error::last_os_error();
            drop(read_guard);
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("waiting for Wayland or widget updates");
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!(
                "Wayland connection closed while widget was running"
            ));
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!("widget eventfd became unavailable"));
        }
        if fds[0].revents & libc::POLLIN != 0 {
            read_guard
                .read()
                .context("reading events from the Wayland connection")?;
        } else {
            drop(read_guard);
        }
        if fds[1].revents & libc::POLLIN != 0 {
            drain_eventfd(&event_fd);
        }
    }

    Ok(())
}

struct StatusWidget {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    layer_shell: LayerShell,
    seat_state: SeatState,
    keyboard: Option<WlKeyboard>,
    dmabuf_state: DmabufState,
    layer_surface: Option<LayerSurface>,
    window_position: (i32, i32),
    output_size: (i32, i32),
    settings_drag_offset: Option<(f64, f64)>,
    renderer: wgpu_api::Renderer,
    textures: HashMap<String, wgpu_api::TextureId>,
    kind: StatusWidgetKind,
    settings: WidgetSettings,
    dock_config: Option<library::config::DockConfig>,
    desktop_config: Option<library::desktop_config::DesktopConfig>,
    settings_message: Option<String>,
    settings_tab: SettingsTab,
    settings_numeric_edit: Option<(SettingsNumericField, String)>,
    settings_keyboard_focused: bool,
    widget_configs: HashMap<String, WidgetSettings>,
    dirty_widget_configs: HashSet<String>,
    dock_settings_dirty: bool,
    desktop_settings_dirty: bool,
    desktop_settings_message: Option<String>,
    desktop_wallpaper_tx: mpsc::Sender<Result<Option<SelectedWallpaper>, String>>,
    desktop_wallpaper_rx: Receiver<Result<Option<SelectedWallpaper>, String>>,
    wallpaper_picker_open: bool,
    font_family: Option<&'static str>,
    network_snapshot: NetworkSnapshot,
    keyboard_layouts: Vec<String>,
    keyboard_layout: Option<String>,
    audio_snapshot: AudioSnapshot,
    bluetooth_snapshot: BluetoothSnapshot,
    connected_devices_snapshot: Option<Result<Vec<ConnectedDevice>, String>>,
    connected_devices_rx: Receiver<Result<Vec<ConnectedDevice>, String>>,
    notification_snapshot: Option<NotificationSnapshot>,
    notification_error: Option<String>,
    notification_message: Option<String>,
    notification_page: usize,
    notification_updates_rx: Receiver<NotificationWidgetUpdate>,
    notification_action_tx: mpsc::Sender<NotificationWidgetAction>,
    keyboard_updates_tx: SyncSender<Option<String>>,
    update_event_fd: Arc<OwnedFd>,
    audio_action_tx: mpsc::Sender<AudioAction>,
    bluetooth_action_tx: tokio::sync::mpsc::UnboundedSender<BluetoothAction>,
    audio_dragging: bool,
    pressed_close: bool,
    in_flight: HashMap<ObjectId, WlBuffer>,
    output_id: Option<ObjectId>,
    configured: bool,
    redraw_pending: bool,
    audio_snapshot_ready: bool,
    closed: bool,
}

struct StatusWidgetInit<'a> {
    globals: &'a wayland_client::globals::GlobalList,
    qh: &'a QueueHandle<StatusWidget>,
    renderer: wgpu_api::Renderer,
    kind: StatusWidgetKind,
    settings: WidgetSettings,
    keyboard_updates_tx: SyncSender<Option<String>>,
    update_event_fd: Arc<OwnedFd>,
    audio_action_tx: mpsc::Sender<AudioAction>,
    bluetooth_action_tx: tokio::sync::mpsc::UnboundedSender<BluetoothAction>,
    desktop_wallpaper_tx: mpsc::Sender<Result<Option<SelectedWallpaper>, String>>,
    desktop_wallpaper_rx: Receiver<Result<Option<SelectedWallpaper>, String>>,
    connected_devices_rx: Receiver<Result<Vec<ConnectedDevice>, String>>,
    notification_updates_rx: Receiver<NotificationWidgetUpdate>,
    notification_action_tx: mpsc::Sender<NotificationWidgetAction>,
}

impl StatusWidget {
    fn new(init: StatusWidgetInit<'_>) -> Result<Self> {
        let StatusWidgetInit {
            globals,
            qh,
            mut renderer,
            kind,
            settings,
            keyboard_updates_tx,
            update_event_fd,
            audio_action_tx,
            bluetooth_action_tx,
            desktop_wallpaper_tx,
            desktop_wallpaper_rx,
            connected_devices_rx,
            notification_updates_rx,
            notification_action_tx,
        } = init;
        let registry_state = RegistryState::new(globals);
        let compositor_state =
            CompositorState::bind(globals, qh).context("binding wl_compositor")?;
        let output_state = OutputState::new(globals, qh);
        let layer_shell = LayerShell::bind(globals, qh)
            .context("binding wlr-layer-shell; this compositor must support it")?;
        let seat_state = SeatState::new(globals, qh);
        let dmabuf_state = DmabufState::new(globals, qh);
        let dimensions = kind.dimensions(&settings);
        let (width, height) = (dimensions.width as u32, dimensions.height as u32);
        let pixels = panel_background_pixels(
            width,
            height,
            settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS),
        );
        let background = renderer
            .upload_texture_from_pixels_cached(PANEL_BACKGROUND_TEXTURE, &pixels, width, height)
            .context("uploading standalone widget background")?;
        let close_pixels = status_close_button_pixels();
        let close_button = renderer
            .upload_texture_from_pixels_cached(
                STATUS_CLOSE_TEXTURE,
                &close_pixels,
                STATUS_CLOSE_BUTTON_SIZE,
                STATUS_CLOSE_BUTTON_SIZE,
            )
            .context("uploading standalone widget close button")?;
        let mut textures = HashMap::with_capacity(
            2 + AUDIO_WIDGET_ICON_ASSETS.len() + CONNECTED_DEVICE_ICON_ASSETS.len(),
        );
        textures.insert(PANEL_BACKGROUND_TEXTURE.to_owned(), background);
        textures.insert(STATUS_CLOSE_TEXTURE.to_owned(), close_button);
        if matches!(kind, StatusWidgetKind::AudioMixer) {
            for (texture_key, filename) in AUDIO_WIDGET_ICON_ASSETS {
                let Some(path) = audio_widget_icon_path(filename) else {
                    tracing::warn!(filename, "Audio widget icon asset is unavailable");
                    continue;
                };
                let Ok(svg_data) = std::fs::read(path) else {
                    tracing::warn!(filename, "Failed to read audio widget icon asset");
                    continue;
                };
                let Some(pixels) = rasterize_audio_widget_icon(&svg_data) else {
                    tracing::warn!(filename, "Failed to rasterize audio widget icon asset");
                    continue;
                };
                if let Some(texture) = renderer.upload_texture_from_pixels_cached(
                    texture_key,
                    &pixels,
                    AUDIO_WIDGET_ICON_SIZE,
                    AUDIO_WIDGET_ICON_SIZE,
                ) {
                    textures.insert(texture_key.to_owned(), texture);
                }
            }
        }
        if matches!(kind, StatusWidgetKind::ConnectedDevices) {
            for (texture_key, filename) in CONNECTED_DEVICE_ICON_ASSETS {
                let Some(path) = connected_device_icon_asset_path(filename) else {
                    tracing::warn!(
                        filename,
                        "Connected-device widget icon asset is unavailable"
                    );
                    continue;
                };
                let Ok(svg_data) = std::fs::read(path) else {
                    tracing::warn!(
                        filename,
                        "Failed to read connected-device widget icon asset"
                    );
                    continue;
                };
                let Some(pixels) = rasterize_audio_widget_icon(&svg_data) else {
                    tracing::warn!(filename, "Failed to rasterize connected-device widget icon");
                    continue;
                };
                if let Some(texture) = renderer.upload_texture_from_pixels_cached(
                    texture_key,
                    &pixels,
                    AUDIO_WIDGET_ICON_SIZE,
                    AUDIO_WIDGET_ICON_SIZE,
                ) {
                    textures.insert(texture_key.to_owned(), texture);
                }
            }
        }
        let font_family = if matches!(
            kind,
            StatusWidgetKind::Network
                | StatusWidgetKind::Keyboard
                | StatusWidgetKind::AudioMixer
                | StatusWidgetKind::Bluetooth
                | StatusWidgetKind::ConnectedDevices
                | StatusWidgetKind::Notifications
                | StatusWidgetKind::Settings
                | StatusWidgetKind::DesktopSettings
        ) {
            register_widget_font(&mut renderer)
        } else {
            None
        };
        Ok(Self {
            registry_state,
            compositor_state,
            output_state,
            layer_shell,
            seat_state,
            keyboard: None,
            dmabuf_state,
            layer_surface: None,
            window_position: (0, 0),
            output_size: (1920, 1080),
            settings_drag_offset: None,
            renderer,
            textures,
            kind,
            settings,
            dock_config: matches!(kind, StatusWidgetKind::Settings)
                .then(library::config::DockConfig::load),
            desktop_config: matches!(
                kind,
                StatusWidgetKind::Settings | StatusWidgetKind::DesktopSettings
            )
            .then(|| {
                let dock_config = library::config::DockConfig::load();
                library::desktop_config::DesktopConfig::load_with_legacy_icon_size(
                    dock_config.desktop_grid_icon_size,
                )
            }),
            settings_message: None,
            settings_tab: SettingsTab::Dock,
            settings_numeric_edit: None,
            settings_keyboard_focused: false,
            widget_configs: HashMap::new(),
            dirty_widget_configs: HashSet::new(),
            dock_settings_dirty: false,
            desktop_settings_dirty: false,
            desktop_settings_message: None,
            desktop_wallpaper_tx,
            desktop_wallpaper_rx,
            wallpaper_picker_open: false,
            font_family,
            network_snapshot: NetworkSnapshot::default(),
            keyboard_layouts: if matches!(kind, StatusWidgetKind::Keyboard) {
                keyboard_layouts_for_widget()
            } else {
                Vec::new()
            },
            keyboard_layout: if matches!(kind, StatusWidgetKind::Keyboard) {
                std::env::var("DOCK_KEYBOARD_SELECTED_LAYOUT")
                    .ok()
                    .and_then(|layout| normalize_layout_label(&layout))
            } else {
                None
            },
            audio_snapshot: AudioSnapshot::default(),
            bluetooth_snapshot: BluetoothSnapshot::default(),
            connected_devices_snapshot: None,
            connected_devices_rx,
            notification_snapshot: None,
            notification_error: None,
            notification_message: None,
            notification_page: 0,
            notification_updates_rx,
            notification_action_tx,
            keyboard_updates_tx,
            update_event_fd,
            audio_action_tx,
            bluetooth_action_tx,
            audio_dragging: false,
            pressed_close: false,
            in_flight: HashMap::with_capacity(MAX_IN_FLIGHT_BUFFERS),
            output_id: None,
            configured: false,
            redraw_pending: true,
            audio_snapshot_ready: false,
            closed: false,
        })
    }

    fn ensure_keyboard_flag_textures(&mut self) {
        let layouts = self
            .keyboard_layouts
            .iter()
            .map(String::as_str)
            .chain(self.keyboard_layout.iter().map(String::as_str))
            .filter_map(keyboard_flag_asset_code)
            .collect::<std::collections::HashSet<_>>();

        for asset_code in layouts {
            let texture_key = keyboard_flag_texture_key(&asset_code);
            if self.textures.contains_key(&texture_key) {
                continue;
            }
            let Some(svg_path) = keyboard_flag_svg_path(&asset_code) else {
                continue;
            };
            let Ok(svg_data) = std::fs::read(svg_path) else {
                continue;
            };
            let Some(pixels) = rasterize_keyboard_flag(&svg_data) else {
                continue;
            };
            if let Some(texture) = self.renderer.upload_texture_from_pixels_cached(
                &texture_key,
                &pixels,
                KEYBOARD_FLAG_WIDTH,
                KEYBOARD_FLAG_HEIGHT,
            ) {
                self.textures.insert(texture_key, texture);
            }
        }
    }

    fn ensure_audio_stream_textures(&mut self) {
        if !matches!(self.kind, StatusWidgetKind::AudioMixer) {
            return;
        }

        let visible_streams = self
            .audio_snapshot
            .streams
            .iter()
            .take(
                self.settings
                    .max_visible_items
                    .unwrap_or(MAX_VISIBLE_AUDIO_STREAMS)
                    .min(4),
            )
            .map(|stream| {
                (
                    stream.name.clone(),
                    audio_stream_icon_texture_key(&stream.name),
                )
            })
            .collect::<Vec<_>>();
        let active_keys = visible_streams
            .iter()
            .map(|(_, key)| key.as_str())
            .collect::<std::collections::HashSet<_>>();
        let stale_keys = self
            .textures
            .keys()
            .filter(|key| {
                key.starts_with(AUDIO_APPLICATION_STREAM_ICON_PREFIX)
                    && !active_keys.contains(key.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            self.textures.remove(&key);
            self.renderer.remove_cached_texture(&key);
        }

        for (stream_name, texture_key) in visible_streams {
            if self.textures.contains_key(&texture_key) {
                continue;
            }
            let app_icon = library::get_icon_path(&stream_name)
                .and_then(|path| library::load_image_raw_rgba(&path, AUDIO_WIDGET_ICON_SIZE));
            let texture = app_icon.and_then(|(width, height, pixels)| {
                self.renderer.upload_texture_from_pixels_cached(
                    &texture_key,
                    &pixels,
                    width,
                    height,
                )
            });
            let texture =
                texture.or_else(|| self.textures.get(AUDIO_APPLICATION_STREAM_ICON).copied());
            if let Some(texture) = texture {
                self.textures.insert(texture_key, texture);
            }
        }
    }

    fn render_if_needed(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        if !self.configured
            || !self.redraw_pending
            || self.in_flight.len() >= MAX_IN_FLIGHT_BUFFERS
            || is_waiting_for_audio_snapshot(self.kind, self.audio_snapshot_ready)
        {
            return Ok(());
        }
        if matches!(self.kind, StatusWidgetKind::Keyboard) {
            self.ensure_keyboard_flag_textures();
        }
        self.ensure_audio_stream_textures();
        let mut window = match self.kind {
            StatusWidgetKind::Network => {
                network_window_with_settings(&self.network_snapshot, &self.settings)
            }
            StatusWidgetKind::Keyboard => keyboard_window_with_settings(
                &self.keyboard_layouts,
                self.keyboard_layout.as_deref(),
                &self.settings,
            ),
            StatusWidgetKind::AudioMixer => {
                audio_window_with_settings(&self.audio_snapshot, &self.settings)
            }
            StatusWidgetKind::Bluetooth => {
                bluetooth_window_with_settings(&self.bluetooth_snapshot, &self.settings)
            }
            StatusWidgetKind::ConnectedDevices => {
                connected_devices_window(self.connected_devices_snapshot.as_ref(), &self.settings)
            }
            StatusWidgetKind::Notifications => notifications_window(
                self.notification_snapshot.as_ref(),
                self.notification_error.as_deref(),
                self.notification_message.as_deref(),
                self.notification_page,
                &self.settings,
            ),
            StatusWidgetKind::Settings => settings_window(
                self.dock_config
                    .as_ref()
                    .expect("Settings widget loads Dock configuration"),
                self.desktop_config
                    .as_ref()
                    .is_some_and(|config| config.enabled),
                self.settings_message.as_deref(),
                self.settings_tab,
                self.settings_tab
                    .widget_name()
                    .and_then(|name| self.widget_configs.get(name)),
                self.settings_numeric_edit.as_ref(),
            ),
            StatusWidgetKind::DesktopSettings => desktop_settings_window(
                self.desktop_config
                    .as_ref()
                    .expect("desktop settings widget loads desktop configuration"),
                self.desktop_settings_message.as_deref(),
            ),
        };
        if let Some(close_button) = window
            .sections
            .iter_mut()
            .flat_map(|section| section.elements.iter_mut())
            .find_map(|element| match element {
                WindowElement::Image(image) if image.id == STATUS_CLOSE_BUTTON_ID => Some(image),
                _ => None,
            })
        {
            close_button.behavior.opacity = if self.pressed_close { 0.78 } else { 1.0 };
        }
        let theme = status_theme();
        let visual = GuiVisualState {
            focused: self
                .settings_numeric_edit
                .as_ref()
                .filter(|_| self.settings_keyboard_focused)
                .map(|(field, _)| field.id().to_owned()),
            ..GuiVisualState::default()
        };
        let mut commands = build_draw_commands(&window, &visual, &theme, |key| {
            self.textures.get(key).copied()
        })
        .map_err(|errors| anyhow::anyhow!("validating standalone widget model: {errors:?}"))?;
        if let Some(font_family) = self.font_family {
            apply_named_font(&mut commands, font_family);
        }
        apply_font_scale(&mut commands, self.settings.font_scale.unwrap_or(1.0));
        if matches!(self.kind, StatusWidgetKind::Network) {
            apply_network_colors(&mut commands);
        } else if matches!(self.kind, StatusWidgetKind::Keyboard) {
            apply_keyboard_colors(&mut commands);
        } else if matches!(self.kind, StatusWidgetKind::AudioMixer) {
            apply_audio_colors(&mut commands);
        } else if matches!(self.kind, StatusWidgetKind::Bluetooth) {
            apply_bluetooth_colors(&mut commands);
        } else if matches!(
            self.kind,
            StatusWidgetKind::Settings | StatusWidgetKind::DesktopSettings
        ) {
            apply_settings_colors(&mut commands);
        }
        let dimensions = self.kind.dimensions(&self.settings);
        let width = dimensions.width as u32;
        let height = dimensions.height as u32;
        let export = self
            .renderer
            .render_to_dmabuf_scaled(width, height, 1.0, &commands)
            .map_err(|error| anyhow::anyhow!("rendering standalone widget: {error}"))?;

        let params = self
            .dmabuf_state
            .create_params(qh)
            .context("creating the Wayland DMA-BUF buffer parameters")?;
        for (index, plane) in export.planes.iter().enumerate() {
            params.add(
                plane.fd.as_fd(),
                index as u32,
                plane.offset,
                plane.stride,
                export.modifier,
            );
        }
        let (buffer, _params) = params.create_immed(
            width as i32,
            height as i32,
            export.fourcc as u32,
            wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
        );

        let layer = self
            .layer_surface
            .as_ref()
            .context("widget layer surface is not initialized")?;
        let surface = layer.wl_surface();
        surface.set_buffer_scale(1);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width as i32, height as i32);
        surface.commit();
        self.in_flight.insert(buffer.id(), buffer);
        self.redraw_pending = false;
        Ok(())
    }

    fn handle_pointer_press(&mut self, x: f64, y: f64) {
        match self.kind {
            StatusWidgetKind::Keyboard => self.request_keyboard_layout_switch(x, y),
            StatusWidgetKind::AudioMixer => {
                self.audio_dragging = (20.0..=290.0).contains(&x)
                    && audio_slider_target_at(&self.audio_snapshot, y).is_some();
                if let Some(action) = audio_action_at(&self.audio_snapshot, x, y) {
                    self.submit_audio_action(action);
                }
            }
            StatusWidgetKind::Bluetooth => {
                if let Some(action) = bluetooth_action_at(&self.bluetooth_snapshot, x, y) {
                    let _ = self.bluetooth_action_tx.send(action);
                }
            }
            StatusWidgetKind::ConnectedDevices => {}
            StatusWidgetKind::Notifications => {
                if let Some(action) = notification_action_at(
                    self.notification_snapshot.as_ref(),
                    self.notification_page,
                    x,
                    y,
                ) {
                    match action {
                        NotificationWidgetAction::PreviousPage => {
                            self.notification_page = self.notification_page.saturating_sub(1);
                            self.redraw_pending = true;
                        }
                        NotificationWidgetAction::NextPage => {
                            self.notification_page += 1;
                            self.redraw_pending = true;
                        }
                        action => {
                            if self.notification_action_tx.send(action).is_err() {
                                self.notification_message =
                                    Some("Notification service is not responding".to_owned());
                                self.redraw_pending = true;
                            }
                        }
                    }
                }
            }
            StatusWidgetKind::Settings => {
                if settings_drag_handle_at(x, y) {
                    self.settings_drag_offset = Some((x, y));
                } else if let Some(field) = settings_numeric_field_at(x, y, self.settings_tab) {
                    self.settings_numeric_edit = Some((field, String::new()));
                    self.settings_keyboard_focused = true;
                    self.redraw_pending = true;
                } else if let Some(action) = settings_action_at(x, y, self.settings_tab) {
                    self.settings_numeric_edit = None;
                    self.settings_keyboard_focused = false;
                    self.apply_settings_action(action);
                }
            }
            StatusWidgetKind::DesktopSettings => {
                if let Some(action) = desktop_settings_action_at(x, y) {
                    self.apply_desktop_settings_action(action);
                }
            }
            StatusWidgetKind::Network => {}
        }
    }

    fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::Apply => self.apply_settings(),
            SettingsAction::SelectTab(tab) => {
                self.settings_tab = tab;
                self.settings_numeric_edit = None;
                self.settings_keyboard_focused = false;
                if let Some(name) = tab.widget_name() {
                    self.widget_configs
                        .entry(name.to_owned())
                        .or_insert_with(|| load_widget_settings(name));
                }
                self.settings_message = None;
                self.redraw_pending = true;
            }
            SettingsAction::OpenDesktopSettings => {
                match Command::new("desktop-settings-widget")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(_) => self.settings_message = Some("Opened Desktop Settings".to_owned()),
                    Err(error) => {
                        self.settings_message =
                            Some(format!("Could not open Desktop Settings: {error}"));
                    }
                }
                self.redraw_pending = true;
            }
            SettingsAction::ToggleDesktop => {
                let Some(config) = self.desktop_config.as_mut() else {
                    return;
                };
                config.enabled = !config.enabled;
                self.desktop_settings_dirty = true;
                self.settings_message = None;
                self.redraw_pending = true;
            }
            SettingsAction::AdjustPosition(field, increase) => {
                let Some(config) = self.dock_config.as_mut() else {
                    return;
                };
                let (minimum, maximum) = field.bounds();
                let current = match field {
                    SettingsNumericField::TimeOffsetX => config.date_time_block_time_offset_x,
                    SettingsNumericField::TimeOffsetY => {
                        config.date_time_block_time_offset_y_for_anchor()
                    }
                    SettingsNumericField::DateOffsetX => config.date_time_block_date_offset_x,
                    SettingsNumericField::DateOffsetY => config.date_time_block_date_offset_y,
                    _ => return,
                };
                let step = if increase { 2 } else { -2 };
                let next = current.saturating_add(step).clamp(minimum, maximum);
                match field {
                    SettingsNumericField::TimeOffsetX => {
                        config.date_time_block_time_offset_x = next
                    }
                    SettingsNumericField::TimeOffsetY => {
                        if config.anchor == library::config::DockAnchor::Top {
                            config.date_time_block_top_time_offset_y = Some(next);
                        } else {
                            config.date_time_block_time_offset_y = next;
                        }
                    }
                    SettingsNumericField::DateOffsetX => {
                        config.date_time_block_date_offset_x = next
                    }
                    SettingsNumericField::DateOffsetY => {
                        config.date_time_block_date_offset_y = next
                    }
                    _ => return,
                }
                self.dock_settings_dirty = true;
                self.settings_message = None;
                self.redraw_pending = true;
            }
            SettingsAction::DecreaseWidgetMargin
            | SettingsAction::IncreaseWidgetMargin
            | SettingsAction::DecreaseWidgetCornerRadius
            | SettingsAction::IncreaseWidgetCornerRadius
            | SettingsAction::DecreaseWidgetFontScale
            | SettingsAction::IncreaseWidgetFontScale
            | SettingsAction::DecreaseNetworkWidth
            | SettingsAction::IncreaseNetworkWidth
            | SettingsAction::DecreaseNetworkHeight
            | SettingsAction::IncreaseNetworkHeight
            | SettingsAction::DecreaseNetworkRefresh
            | SettingsAction::IncreaseNetworkRefresh
            | SettingsAction::DecreaseWidgetVisibleItems
            | SettingsAction::IncreaseWidgetVisibleItems
            | SettingsAction::DecreaseMonitorRefresh
            | SettingsAction::IncreaseMonitorRefresh
            | SettingsAction::ToggleVolumeCloseButton
            | SettingsAction::ToggleVolumeRefreshButton
            | SettingsAction::DecreaseVolumeRefreshInterval
            | SettingsAction::IncreaseVolumeRefreshInterval => {
                self.adjust_widget_settings(action);
            }
            _ => {
                let Some(config) = self.dock_config.as_mut() else {
                    return;
                };
                match action {
                    SettingsAction::SetAnchor(anchor) => config.anchor = anchor,
                    SettingsAction::ToggleAutoHide => {
                        config.auto_hide_enabled = !config.auto_hide_enabled
                    }
                    SettingsAction::ToggleAccountRow => {
                        config.date_time_block_account_enabled =
                            !config.date_time_block_account_enabled
                    }
                    SettingsAction::ToggleDateTime => {
                        config.date_time_block_enabled = !config.date_time_block_enabled
                    }
                    SettingsAction::ToggleStatusIcons => {
                        config.dashed_block_enabled = !config.dashed_block_enabled
                    }
                    SettingsAction::ToggleAppTrayBorder => {
                        config.running_apps_block_border_enabled =
                            !config.running_apps_block_border_enabled
                    }
                    SettingsAction::ToggleDesktopGridLines => {
                        config.desktop_grid_lines_enabled = !config.desktop_grid_lines_enabled
                    }
                    SettingsAction::ToggleClickAnimation => {
                        config.click_animation = !config.click_animation
                    }
                    SettingsAction::ToggleBounceAnimation => {
                        config.bounce_animation = !config.bounce_animation
                    }
                    SettingsAction::DecreaseIconSize => {
                        config.icon_size = config.icon_size.saturating_sub(4).clamp(32, 96)
                    }
                    SettingsAction::IncreaseIconSize => {
                        config.icon_size = config.icon_size.saturating_add(4).clamp(32, 96)
                    }
                    SettingsAction::DecreaseDockMargin => {
                        config.margin = config.margin.saturating_sub(2).clamp(0, 256)
                    }
                    SettingsAction::IncreaseDockMargin => {
                        config.margin = config.margin.saturating_add(2).clamp(0, 256)
                    }
                    SettingsAction::DecreaseDockSpacing => {
                        config.spacing = config.spacing.saturating_sub(2).clamp(0, 64)
                    }
                    SettingsAction::IncreaseDockSpacing => {
                        config.spacing = config.spacing.saturating_add(2).clamp(0, 64)
                    }
                    SettingsAction::DecreaseStatusStripGap => {
                        config.dashed_block_gap_from_dock = config
                            .dashed_block_gap_from_dock
                            .saturating_sub(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::IncreaseStatusStripGap => {
                        config.dashed_block_gap_from_dock = config
                            .dashed_block_gap_from_dock
                            .saturating_add(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::DecreaseDateTimeGap => {
                        config.date_time_block_gap_from_dock = config
                            .date_time_block_gap_from_dock
                            .saturating_sub(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::IncreaseDateTimeGap => {
                        config.date_time_block_gap_from_dock = config
                            .date_time_block_gap_from_dock
                            .saturating_add(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::DecreaseRunningAppsGap => {
                        config.running_apps_block_gap_from_dock = config
                            .running_apps_block_gap_from_dock
                            .saturating_sub(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::IncreaseRunningAppsGap => {
                        config.running_apps_block_gap_from_dock = config
                            .running_apps_block_gap_from_dock
                            .saturating_add(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::DecreaseSystemTrayGap => {
                        config.system_tray_gap_from_dock = config
                            .system_tray_gap_from_dock
                            .saturating_sub(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::IncreaseSystemTrayGap => {
                        config.system_tray_gap_from_dock = config
                            .system_tray_gap_from_dock
                            .saturating_add(2)
                            .clamp(0, 128)
                    }
                    SettingsAction::DecreaseAccountFontSize => {
                        config.date_time_block_account_font_size = config
                            .date_time_block_account_font_size
                            .saturating_sub(1)
                            .clamp(8, 32)
                    }
                    SettingsAction::IncreaseAccountFontSize => {
                        config.date_time_block_account_font_size = config
                            .date_time_block_account_font_size
                            .saturating_add(1)
                            .clamp(8, 32)
                    }
                    SettingsAction::DecreaseAccountOffsetY => {
                        let next = config
                            .date_time_block_account_offset_y_for_anchor()
                            .saturating_sub(2)
                            .clamp(-32, 32);
                        if config.anchor == library::config::DockAnchor::Top {
                            config.date_time_block_top_account_offset_y = Some(next);
                        } else {
                            config.date_time_block_account_offset_y = next;
                        }
                    }
                    SettingsAction::IncreaseAccountOffsetY => {
                        let next = config
                            .date_time_block_account_offset_y_for_anchor()
                            .saturating_add(2)
                            .clamp(-32, 32);
                        if config.anchor == library::config::DockAnchor::Top {
                            config.date_time_block_top_account_offset_y = Some(next);
                        } else {
                            config.date_time_block_account_offset_y = next;
                        }
                    }
                    SettingsAction::DecreaseAccountOffsetX => {
                        config.date_time_block_account_offset_x = config
                            .date_time_block_account_offset_x
                            .saturating_sub(2)
                            .clamp(-32, 32)
                    }
                    SettingsAction::IncreaseAccountOffsetX => {
                        config.date_time_block_account_offset_x = config
                            .date_time_block_account_offset_x
                            .saturating_add(2)
                            .clamp(-32, 32)
                    }
                    SettingsAction::DecreaseTimeFontSize => {
                        config.date_time_block_time_font_size = config
                            .date_time_block_time_font_size
                            .saturating_sub(1)
                            .clamp(8, 48)
                    }
                    SettingsAction::IncreaseTimeFontSize => {
                        config.date_time_block_time_font_size = config
                            .date_time_block_time_font_size
                            .saturating_add(1)
                            .clamp(8, 48)
                    }
                    SettingsAction::DecreaseDateFontSize => {
                        config.date_time_block_date_font_size = config
                            .date_time_block_date_font_size
                            .saturating_sub(1)
                            .clamp(8, 48)
                    }
                    SettingsAction::IncreaseDateFontSize => {
                        config.date_time_block_date_font_size = config
                            .date_time_block_date_font_size
                            .saturating_add(1)
                            .clamp(8, 48)
                    }
                    SettingsAction::DecreaseAppTrayBorderThickness => {
                        config.running_apps_block_border_thickness = config
                            .running_apps_block_border_thickness
                            .saturating_sub(1)
                            .clamp(1, 8)
                    }
                    SettingsAction::IncreaseAppTrayBorderThickness => {
                        config.running_apps_block_border_thickness = config
                            .running_apps_block_border_thickness
                            .saturating_add(1)
                            .clamp(1, 8)
                    }
                    SettingsAction::SelectTab(_)
                    | SettingsAction::OpenDesktopSettings
                    | SettingsAction::ToggleDesktop
                    | SettingsAction::DecreaseWidgetMargin
                    | SettingsAction::IncreaseWidgetMargin
                    | SettingsAction::DecreaseWidgetCornerRadius
                    | SettingsAction::IncreaseWidgetCornerRadius
                    | SettingsAction::DecreaseWidgetFontScale
                    | SettingsAction::IncreaseWidgetFontScale
                    | SettingsAction::DecreaseNetworkWidth
                    | SettingsAction::IncreaseNetworkWidth
                    | SettingsAction::DecreaseNetworkHeight
                    | SettingsAction::IncreaseNetworkHeight
                    | SettingsAction::DecreaseNetworkRefresh
                    | SettingsAction::IncreaseNetworkRefresh
                    | SettingsAction::DecreaseWidgetVisibleItems
                    | SettingsAction::IncreaseWidgetVisibleItems
                    | SettingsAction::DecreaseMonitorRefresh
                    | SettingsAction::IncreaseMonitorRefresh
                    | SettingsAction::ToggleVolumeCloseButton
                    | SettingsAction::ToggleVolumeRefreshButton
                    | SettingsAction::DecreaseVolumeRefreshInterval
                    | SettingsAction::IncreaseVolumeRefreshInterval
                    | SettingsAction::AdjustPosition(_, _)
                    | SettingsAction::Apply => unreachable!("handled above"),
                }
                self.dock_settings_dirty = true;
                self.settings_message = None;
                self.redraw_pending = true;
            }
        }
    }

    fn apply_settings_numeric_input(&mut self) {
        let Some((field, text)) = self.settings_numeric_edit.take() else {
            return;
        };
        let (minimum, maximum) = field.bounds();
        let Ok(value) = text.parse::<i32>() else {
            self.settings_message = Some(format!(
                "Enter a whole number between {minimum} and {maximum}"
            ));
            self.settings_numeric_edit = Some((field, text));
            self.redraw_pending = true;
            return;
        };
        if !(minimum..=maximum).contains(&value) {
            self.settings_message = Some(format!(
                "Enter a whole number between {minimum} and {maximum}"
            ));
            self.settings_numeric_edit = Some((field, text));
            self.redraw_pending = true;
            return;
        }
        let Some(config) = self.dock_config.as_mut() else {
            return;
        };
        match field {
            SettingsNumericField::DockMargin => config.margin = value,
            SettingsNumericField::DockSpacing => config.spacing = value as u32,
            SettingsNumericField::StatusStripGap => {
                config.dashed_block_gap_from_dock = value as u32
            }
            SettingsNumericField::DateTimeGap => {
                config.date_time_block_gap_from_dock = value as u32
            }
            SettingsNumericField::RunningAppsGap => {
                config.running_apps_block_gap_from_dock = value as u32
            }
            SettingsNumericField::SystemTrayGap => config.system_tray_gap_from_dock = value as u32,
            SettingsNumericField::AccountOffsetX => config.date_time_block_account_offset_x = value,
            SettingsNumericField::AccountOffsetY => {
                if config.anchor == library::config::DockAnchor::Top {
                    config.date_time_block_top_account_offset_y = Some(value);
                } else {
                    config.date_time_block_account_offset_y = value;
                }
            }
            SettingsNumericField::TimeOffsetX => config.date_time_block_time_offset_x = value,
            SettingsNumericField::TimeOffsetY => {
                if config.anchor == library::config::DockAnchor::Top {
                    config.date_time_block_top_time_offset_y = Some(value);
                } else {
                    config.date_time_block_time_offset_y = value;
                }
            }
            SettingsNumericField::DateOffsetX => config.date_time_block_date_offset_x = value,
            SettingsNumericField::DateOffsetY => config.date_time_block_date_offset_y = value,
        }
        self.dock_settings_dirty = true;
        self.settings_message = None;
        self.redraw_pending = true;
    }

    fn handle_settings_key(&mut self, event: KeyEvent) {
        if !matches!(self.kind, StatusWidgetKind::Settings) || !self.settings_keyboard_focused {
            return;
        }
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.apply_settings_numeric_input(),
            Keysym::Escape => {
                self.settings_numeric_edit = None;
                self.redraw_pending = true;
            }
            Keysym::BackSpace => {
                if let Some((_, text)) = self.settings_numeric_edit.as_mut() {
                    text.pop();
                    self.redraw_pending = true;
                }
            }
            _ => {
                let Some((field, text)) = self.settings_numeric_edit.as_mut() else {
                    return;
                };
                let max_length = field
                    .bounds()
                    .0
                    .to_string()
                    .len()
                    .max(field.bounds().1.to_string().len());
                if let Some(input) = event.utf8 {
                    for character in input.chars() {
                        let is_digit = character.is_ascii_digit() && text.len() < max_length;
                        let is_negative_sign = character == '-'
                            && matches!(
                                *field,
                                SettingsNumericField::AccountOffsetX
                                    | SettingsNumericField::AccountOffsetY
                                    | SettingsNumericField::TimeOffsetY
                            )
                            && text.is_empty();
                        if is_digit || is_negative_sign {
                            text.push(character);
                        }
                    }
                    self.redraw_pending = true;
                }
            }
        }
    }

    fn adjust_widget_settings(&mut self, action: SettingsAction) {
        let Some(name) = self.settings_tab.widget_name() else {
            return;
        };
        let settings = self
            .widget_configs
            .entry(name.to_owned())
            .or_insert_with(|| load_widget_settings(name));
        match action {
            SettingsAction::DecreaseWidgetMargin | SettingsAction::IncreaseWidgetMargin => {
                let current = settings.panel_margin.unwrap_or(12);
                let next = if action == SettingsAction::DecreaseWidgetMargin {
                    current.saturating_sub(2)
                } else {
                    current.saturating_add(2)
                };
                settings.panel_margin = Some(next.clamp(0, 256));
            }
            SettingsAction::DecreaseWidgetCornerRadius
            | SettingsAction::IncreaseWidgetCornerRadius => {
                let current = settings.corner_radius.unwrap_or(12.0);
                let next = if action == SettingsAction::DecreaseWidgetCornerRadius {
                    current - 2.0
                } else {
                    current + 2.0
                };
                settings.corner_radius = Some(next.clamp(0.0, 128.0));
            }
            SettingsAction::DecreaseWidgetFontScale | SettingsAction::IncreaseWidgetFontScale => {
                let current = settings.font_scale.unwrap_or(1.0);
                let next = if action == SettingsAction::DecreaseWidgetFontScale {
                    current - 0.1
                } else {
                    current + 0.1
                };
                settings.font_scale = Some((next.clamp(0.5, 2.0) * 10.0).round() / 10.0);
            }
            SettingsAction::DecreaseNetworkWidth | SettingsAction::IncreaseNetworkWidth => {
                let current = settings.panel_width.unwrap_or(NETWORK_PANEL_WIDTH);
                let next = if action == SettingsAction::DecreaseNetworkWidth {
                    current.saturating_sub(10)
                } else {
                    current.saturating_add(10)
                };
                settings.panel_width = Some(next.clamp(NETWORK_PANEL_WIDTH, 1200));
            }
            SettingsAction::DecreaseNetworkHeight | SettingsAction::IncreaseNetworkHeight => {
                let current = settings.panel_height.unwrap_or(NETWORK_PANEL_HEIGHT);
                let next = if action == SettingsAction::DecreaseNetworkHeight {
                    current.saturating_sub(10)
                } else {
                    current.saturating_add(10)
                };
                settings.panel_height = Some(next.clamp(NETWORK_PANEL_HEIGHT, 1200));
            }
            SettingsAction::DecreaseNetworkRefresh | SettingsAction::IncreaseNetworkRefresh => {
                let current = settings.refresh_interval_ms.unwrap_or(1_000);
                let next = if action == SettingsAction::DecreaseNetworkRefresh {
                    current.saturating_sub(250)
                } else {
                    current.saturating_add(250)
                };
                settings.refresh_interval_ms = Some(next.clamp(250, 60_000));
            }
            SettingsAction::DecreaseWidgetVisibleItems
            | SettingsAction::IncreaseWidgetVisibleItems => {
                let current = settings
                    .max_visible_items
                    .unwrap_or(MAX_VISIBLE_NOTIFICATIONS)
                    .clamp(1, MAX_VISIBLE_NOTIFICATIONS);
                let next = if action == SettingsAction::DecreaseWidgetVisibleItems {
                    current.saturating_sub(1)
                } else {
                    current.saturating_add(1)
                };
                settings.max_visible_items = Some(next.clamp(1, MAX_VISIBLE_NOTIFICATIONS));
            }
            SettingsAction::DecreaseMonitorRefresh | SettingsAction::IncreaseMonitorRefresh => {
                let current = settings.refresh_interval_ms.unwrap_or(1_000);
                let next = if action == SettingsAction::DecreaseMonitorRefresh {
                    current.saturating_sub(250)
                } else {
                    current.saturating_add(250)
                };
                settings.refresh_interval_ms = Some(next.clamp(250, 60_000));
            }
            SettingsAction::ToggleVolumeCloseButton
            | SettingsAction::ToggleVolumeRefreshButton
            | SettingsAction::DecreaseVolumeRefreshInterval
            | SettingsAction::IncreaseVolumeRefreshInterval => {
                let volume = settings
                    .mounted_volumes_widget
                    .get_or_insert_with(Default::default);
                match action {
                    SettingsAction::ToggleVolumeCloseButton => {
                        volume.close_button_enabled = !volume.close_button_enabled;
                    }
                    SettingsAction::ToggleVolumeRefreshButton => {
                        volume.refresh_button_enabled = !volume.refresh_button_enabled;
                    }
                    SettingsAction::DecreaseVolumeRefreshInterval
                    | SettingsAction::IncreaseVolumeRefreshInterval => {
                        let next = if action == SettingsAction::DecreaseVolumeRefreshInterval {
                            volume.refresh_interval_ms.saturating_sub(250)
                        } else {
                            volume.refresh_interval_ms.saturating_add(250)
                        };
                        volume.refresh_interval_ms = next.clamp(250, 60_000);
                    }
                    _ => unreachable!("matched volume settings action"),
                }
            }
            _ => return,
        }
        self.dirty_widget_configs.insert(name.to_owned());
        self.settings_message = None;
        self.redraw_pending = true;
    }

    fn apply_settings(&mut self) {
        let dock_changed = self.dock_settings_dirty;
        let desktop_changed = self.desktop_settings_dirty;
        if dock_changed {
            let config = self
                .dock_config
                .as_ref()
                .expect("Settings widget loads Dock configuration");
            if let Err(error) = config.save_checked() {
                tracing::error!(%error, "Failed to save Dock settings");
                self.settings_message = Some(format!("Could not save Dock settings: {error}"));
                self.redraw_pending = true;
                return;
            }
        }
        if desktop_changed {
            let Some(config) = self.desktop_config.as_ref() else {
                self.settings_message = Some("Desktop settings are unavailable".to_owned());
                self.redraw_pending = true;
                return;
            };
            if let Err(error) = config.save_checked() {
                tracing::error!(%error, "Failed to save Desktop settings");
                self.settings_message = Some(format!("Could not save Desktop settings: {error}"));
                self.redraw_pending = true;
                return;
            }
        }

        let dirty_names = self
            .dirty_widget_configs
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        for name in &dirty_names {
            let Some(settings) = self.widget_configs.get(name) else {
                continue;
            };
            if let Err(error) = save_widget_settings(name, settings) {
                tracing::error!(widget = name, %error, "Failed to save widget settings");
                self.settings_message = Some(format!("Could not save {name}: {error}"));
                self.redraw_pending = true;
                return;
            }
        }
        self.dirty_widget_configs.clear();
        self.dock_settings_dirty = false;
        self.desktop_settings_dirty = false;

        if dirty_names.is_empty() && !dock_changed && !desktop_changed {
            self.settings_message = Some("No settings changes to save".to_owned());
        } else {
            self.settings_message =
                Some("Widget settings saved; reopen the widget to apply".to_owned());
        }

        if dock_changed || desktop_changed {
            let control_path = std::env::var_os("DOCK_CONTROL_SOCKET").map(PathBuf::from);
            if let Some(path) = control_path {
                match library::dock_control::request_reconfigure(&path) {
                    Ok(()) => {
                        self.settings_message = Some("Saved; restarting Dock".to_owned());
                        self.closed = true;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Saved Dock settings but reconfigure request failed");
                        self.settings_message = Some("Saved, but restart Dock to apply".to_owned());
                    }
                }
            } else {
                self.settings_message = Some("Saved, but restart Dock to apply".to_owned());
            }
        }
        self.redraw_pending = true;
    }

    fn apply_desktop_settings_action(&mut self, action: DesktopSettingsAction) {
        match action {
            DesktopSettingsAction::ChooseWallpaper => {
                if self.wallpaper_picker_open {
                    return;
                }
                self.wallpaper_picker_open = true;
                let sender = self.desktop_wallpaper_tx.clone();
                let notify_fd = Arc::clone(&self.update_event_fd);
                if let Err(error) = thread::Builder::new()
                    .name("desktop-wallpaper-picker".to_owned())
                    .spawn(move || {
                        let result = choose_desktop_wallpaper();
                        let _ = sender.send(result);
                        signal_eventfd(&notify_fd);
                    })
                {
                    self.wallpaper_picker_open = false;
                    self.desktop_settings_message =
                        Some(format!("Could not open image picker: {error}"));
                }
            }
            DesktopSettingsAction::ClearWallpaper => {
                if let Some(config) = self.desktop_config.as_mut() {
                    config.wallpaper_path = None;
                    config.wallpaper_display_name = None;
                    self.desktop_settings_message = None;
                    self.redraw_pending = true;
                }
            }
            DesktopSettingsAction::ToggleTrash => {
                if let Some(config) = self.desktop_config.as_mut() {
                    config.show_trash = !config.show_trash;
                    self.desktop_settings_message = None;
                    self.redraw_pending = true;
                }
            }
            DesktopSettingsAction::DecreaseIconSize
            | DesktopSettingsAction::IncreaseIconSize
            | DesktopSettingsAction::DecreaseColumns
            | DesktopSettingsAction::IncreaseColumns
            | DesktopSettingsAction::DecreaseRows
            | DesktopSettingsAction::IncreaseRows => {
                let Some(config) = self.desktop_config.as_mut() else {
                    return;
                };
                match action {
                    DesktopSettingsAction::DecreaseIconSize => {
                        config.icon_size = config.icon_size.saturating_sub(2).clamp(4, 48)
                    }
                    DesktopSettingsAction::IncreaseIconSize => {
                        config.icon_size = config.icon_size.saturating_add(2).clamp(4, 48)
                    }
                    DesktopSettingsAction::DecreaseColumns => {
                        config.grid_columns = config.grid_columns.saturating_sub(1).clamp(4, 40)
                    }
                    DesktopSettingsAction::IncreaseColumns => {
                        config.grid_columns = config.grid_columns.saturating_add(1).clamp(4, 40)
                    }
                    DesktopSettingsAction::DecreaseRows => {
                        config.grid_rows = config.grid_rows.saturating_sub(1).clamp(3, 30)
                    }
                    DesktopSettingsAction::IncreaseRows => {
                        config.grid_rows = config.grid_rows.saturating_add(1).clamp(3, 30)
                    }
                    _ => unreachable!(),
                }
                self.desktop_settings_message = None;
                self.redraw_pending = true;
            }
            DesktopSettingsAction::Apply => self.apply_desktop_settings(),
        }
    }

    fn apply_desktop_settings(&mut self) {
        let Some(config) = self.desktop_config.as_ref() else {
            return;
        };
        match config.save_checked() {
            Err(error) => {
                tracing::error!(%error, "Failed to save desktop settings");
                self.desktop_settings_message = Some(format!("Could not save settings: {error}"));
            }
            Ok(()) => {
                let control_path = std::env::var_os("DOCK_CONTROL_SOCKET").map(PathBuf::from);
                if let Some(path) = control_path {
                    match library::dock_control::request_reconfigure(&path) {
                        Ok(()) => {
                            self.desktop_settings_message =
                                Some("Saved; restarting Dock".to_owned());
                            self.closed = true;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "Saved desktop settings but reconfigure request failed");
                            self.desktop_settings_message =
                                Some("Saved, but restart Dock to apply".to_owned());
                        }
                    }
                } else {
                    self.desktop_settings_message =
                        Some("Saved, but restart Dock to apply".to_owned());
                }
            }
        }
        self.redraw_pending = true;
    }

    fn close_button_at(&self, x: f64, y: f64) -> bool {
        status_close_button_at(self.kind, &self.settings, (x, y))
    }

    fn request_keyboard_layout_switch(&self, x: f64, y: f64) {
        let Some(target_index) = keyboard_flag_index_at(&self.keyboard_layouts, x, y) else {
            return;
        };
        let Some(current_layout) = self.keyboard_layout.as_deref() else {
            tracing::warn!(
                "Cannot switch keyboard layout because the active layout is unavailable"
            );
            return;
        };
        let Some(steps) =
            keyboard_group_toggle_steps(&self.keyboard_layouts, current_layout, target_index)
        else {
            return;
        };
        if steps == 0 {
            return;
        }
        let Some(toggle_keys) =
            keyboard_group_toggle_keys(&std::env::var("XKB_DEFAULT_OPTIONS").unwrap_or_default())
        else {
            tracing::warn!(
                "Keyboard layout switching requires a configured XKB group-toggle shortcut"
            );
            return;
        };

        let args = ydotool_keyboard_toggle_args(steps, toggle_keys);
        let target_layout = self.keyboard_layouts[target_index].clone();
        let updates_tx = self.keyboard_updates_tx.clone();
        let event_fd = Arc::clone(&self.update_event_fd);
        if let Err(error) = thread::Builder::new()
            .name("keyboard-layout-switch".to_owned())
            .spawn(move || {
                match Command::new("ydotool")
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .output()
                {
                    Ok(output) if output.status.success() => {
                        send_keyboard_update(&updates_tx, &event_fd, Some(target_layout));
                    }
                    Ok(output) => tracing::warn!(
                        status = %output.status,
                        stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                        "Failed to switch keyboard layout with ydotool"
                    ),
                    Err(error) => tracing::warn!(%error, "Failed to run ydotool for keyboard layout switching"),
                }
            })
        {
            tracing::warn!(%error, "Failed to start keyboard layout switch request");
        }
    }

    fn handle_pointer_motion(&mut self, x: f64, y: f64, drag_frame_origin: (i32, i32)) {
        if matches!(self.kind, StatusWidgetKind::Settings) {
            if let Some((offset_x, offset_y)) = self.settings_drag_offset {
                let dimensions = self.kind.dimensions(&self.settings);
                let next_position = settings_drag_position(
                    drag_frame_origin,
                    (x, y),
                    (offset_x, offset_y),
                    self.output_size,
                    (dimensions.width as i32, dimensions.height as i32),
                );
                if next_position != self.window_position {
                    self.window_position = next_position;
                    if let Some(layer) = self.layer_surface.as_ref() {
                        layer.set_margin(next_position.1, 0, 0, next_position.0);
                        layer.wl_surface().commit();
                    }
                }
                return;
            }
        }
        if self.audio_dragging {
            if let Some(action) = audio_slider_action(&self.audio_snapshot, x, y) {
                if self.audio_action_tx.send(action.clone()).is_ok()
                    && apply_audio_action_to_snapshot(&mut self.audio_snapshot, &action)
                {
                    self.redraw_pending = true;
                }
            }
        }
    }

    fn submit_audio_action(&mut self, action: AudioAction) {
        if self.audio_action_tx.send(action.clone()).is_ok()
            && apply_audio_action_to_snapshot(&mut self.audio_snapshot, &action)
        {
            self.redraw_pending = true;
        }
    }
}

fn apply_audio_action_to_snapshot(snapshot: &mut AudioSnapshot, action: &AudioAction) -> bool {
    match action {
        AudioAction::SetOutputVolume { node_id, volume }
            if snapshot.default_output == Some(*node_id) =>
        {
            let volume = volume.clamp(0.0, MAX_OUTPUT_VOLUME);
            let changed = snapshot.output_volume != volume
                || snapshot
                    .outputs
                    .iter()
                    .any(|device| device.id == *node_id && device.volume != volume);
            snapshot.output_volume = volume;
            if let Some(device) = snapshot
                .outputs
                .iter_mut()
                .find(|device| device.id == *node_id)
            {
                device.volume = volume;
            }
            changed
        }
        AudioAction::SetInputVolume { node_id, volume }
            if snapshot.default_input == Some(*node_id) =>
        {
            let volume = volume.clamp(0.0, 1.0);
            let changed = snapshot.input_volume != volume
                || snapshot
                    .inputs
                    .iter()
                    .any(|device| device.id == *node_id && device.volume != volume);
            snapshot.input_volume = volume;
            if let Some(device) = snapshot
                .inputs
                .iter_mut()
                .find(|device| device.id == *node_id)
            {
                device.volume = volume;
            }
            changed
        }
        AudioAction::SetStreamVolume { node_id, volume } => {
            let Some(stream) = snapshot
                .streams
                .iter_mut()
                .find(|stream| stream.id == *node_id)
            else {
                return false;
            };
            let volume = volume.clamp(0.0, MAX_STREAM_VOLUME);
            let changed = stream.volume != volume;
            stream.volume = volume;
            changed
        }
        AudioAction::SetOutputMute { node_id, muted }
            if snapshot.default_output == Some(*node_id) =>
        {
            let changed = snapshot.output_muted != *muted
                || snapshot
                    .outputs
                    .iter()
                    .any(|device| device.id == *node_id && device.muted != *muted);
            snapshot.output_muted = *muted;
            if let Some(device) = snapshot
                .outputs
                .iter_mut()
                .find(|device| device.id == *node_id)
            {
                device.muted = *muted;
            }
            changed
        }
        AudioAction::SetInputMute { node_id, muted }
            if snapshot.default_input == Some(*node_id) =>
        {
            let changed = snapshot.input_muted != *muted
                || snapshot
                    .inputs
                    .iter()
                    .any(|device| device.id == *node_id && device.muted != *muted);
            snapshot.input_muted = *muted;
            if let Some(device) = snapshot
                .inputs
                .iter_mut()
                .find(|device| device.id == *node_id)
            {
                device.muted = *muted;
            }
            changed
        }
        AudioAction::SetStreamMute { node_id, muted } => {
            let Some(stream) = snapshot
                .streams
                .iter_mut()
                .find(|stream| stream.id == *node_id)
            else {
                return false;
            };
            let changed = stream.muted != *muted;
            stream.muted = *muted;
            changed
        }
        _ => false,
    }
}

fn drain_network_updates(receiver: &Receiver<NetworkSnapshot>, widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(snapshot) = receiver.try_recv() {
        latest = Some(snapshot);
    }
    if let Some(snapshot) = latest {
        if widget.network_snapshot != snapshot {
            widget.network_snapshot = snapshot;
            widget.redraw_pending = true;
        }
    }
}

fn drain_keyboard_updates(receiver: &Receiver<Option<String>>, widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(layout) = receiver.try_recv() {
        latest = Some(layout);
    }
    if let Some(layout) = latest {
        if widget.keyboard_layout != layout {
            widget.keyboard_layout = layout;
            widget.redraw_pending = true;
        }
    }
}

fn drain_audio_updates(receiver: &Receiver<AudioSnapshot>, widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(snapshot) = receiver.try_recv() {
        latest = Some(snapshot);
    }
    if let Some(snapshot) = latest {
        let first_snapshot = !widget.audio_snapshot_ready;
        widget.audio_snapshot_ready = true;
        if first_snapshot || widget.audio_snapshot != snapshot {
            widget.audio_snapshot = snapshot;
            widget.redraw_pending = true;
        }
    }
}

fn is_waiting_for_audio_snapshot(kind: StatusWidgetKind, audio_snapshot_ready: bool) -> bool {
    matches!(kind, StatusWidgetKind::AudioMixer) && !audio_snapshot_ready
}

fn drain_bluetooth_updates(receiver: &Receiver<BluetoothSnapshot>, widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(snapshot) = receiver.try_recv() {
        latest = Some(snapshot);
    }
    if let Some(snapshot) = latest {
        if widget.bluetooth_snapshot != snapshot {
            widget.bluetooth_snapshot = snapshot;
            widget.redraw_pending = true;
        }
    }
}

fn drain_connected_device_updates(widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(snapshot) = widget.connected_devices_rx.try_recv() {
        latest = Some(snapshot);
    }
    if let Some(snapshot) = latest {
        if widget.connected_devices_snapshot.as_ref() != Some(&snapshot) {
            widget.connected_devices_snapshot = Some(snapshot);
            widget.redraw_pending = true;
        }
    }
}

fn spawn_notification_widget_monitor(
    updates_tx: SyncSender<NotificationWidgetUpdate>,
    action_rx: Receiver<NotificationWidgetAction>,
    event_fd: Arc<OwnedFd>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("dock-notification-widget".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = updates_tx.try_send(NotificationWidgetUpdate {
                        snapshot: None,
                        error: Some(format!("Notification worker failed to start: {error}")),
                        message: None,
                    });
                    signal_eventfd(&event_fd);
                    return;
                }
            };
            let mut connection = None;
            let mut action_message: Option<(Instant, String)> = None;

            loop {
                match action_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(action) => {
                        if connection.is_none() {
                            connection = runtime.block_on(zbus::Connection::session()).ok();
                        }
                        if let Some(connection) = &connection {
                            let response =
                                runtime.block_on(send_notification_action(connection, action));
                            action_message = Some((Instant::now(), response));
                        } else {
                            action_message = Some((
                                Instant::now(),
                                "The notification service is not available on this session"
                                    .to_owned(),
                            ));
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }

                if connection.is_none() {
                    connection = runtime.block_on(zbus::Connection::session()).ok();
                }
                let result = connection
                    .as_ref()
                    .map(|connection| runtime.block_on(fetch_notification_snapshot(connection)));
                let (snapshot, error) = match result {
                    Some(Ok(snapshot)) => (Some(snapshot), None),
                    Some(Err(error)) => {
                        connection = None;
                        (None, Some(error))
                    }
                    None => (
                        None,
                        Some("Waiting for the notification service…".to_owned()),
                    ),
                };
                let message = action_message
                    .as_ref()
                    .filter(|(created, _)| created.elapsed() < Duration::from_secs(5))
                    .map(|(_, message)| message.clone());
                if action_message
                    .as_ref()
                    .is_some_and(|(created, _)| created.elapsed() >= Duration::from_secs(5))
                {
                    action_message = None;
                }
                match updates_tx.try_send(NotificationWidgetUpdate {
                    snapshot,
                    error,
                    message,
                }) {
                    Ok(()) => {
                        signal_eventfd(&event_fd);
                    }
                    Err(mpsc::TrySendError::Full(_)) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
        })
}

async fn fetch_notification_snapshot(
    connection: &zbus::Connection,
) -> std::result::Result<NotificationSnapshot, String> {
    let proxy = zbus::Proxy::new(
        connection,
        "org.resdon.Dock.NotificationCenter",
        "/org/resdon/Dock/NotificationCenter",
        "org.resdon.Dock.NotificationCenter",
    )
    .await
    .map_err(|error| error.to_string())?;
    let json: String = proxy
        .call("GetSnapshot", &())
        .await
        .map_err(|error| error.to_string())?;
    serde_json::from_str(&json).map_err(|error| error.to_string())
}

async fn send_notification_action(
    connection: &zbus::Connection,
    action: NotificationWidgetAction,
) -> String {
    let proxy = match zbus::Proxy::new(
        connection,
        "org.resdon.Dock.NotificationCenter",
        "/org/resdon/Dock/NotificationCenter",
        "org.resdon.Dock.NotificationCenter",
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(error) => return format!("Notification service unavailable: {error}"),
    };
    match action {
        NotificationWidgetAction::PreviousPage | NotificationWidgetAction::NextPage => {
            "History page changed".to_owned()
        }
        NotificationWidgetAction::Dismiss(id) => proxy
            .call("Dismiss", &id)
            .await
            .unwrap_or_else(|error| format!("Could not dismiss notification: {error}")),
        NotificationWidgetAction::ClearHistory => proxy
            .call("ClearHistory", &())
            .await
            .unwrap_or_else(|error| format!("Could not clear notification history: {error}")),
        NotificationWidgetAction::SetReplaceExisting(enabled) => proxy
            .call("SetReplaceExisting", &enabled)
            .await
            .unwrap_or_else(|error| format!("Could not update replacement setting: {error}")),
    }
}

fn drain_notification_updates(widget: &mut StatusWidget) {
    let mut latest = None;
    while let Ok(update) = widget.notification_updates_rx.try_recv() {
        latest = Some(update);
    }
    let Some(update) = latest else {
        return;
    };
    if widget.notification_snapshot != update.snapshot
        || widget.notification_error != update.error
        || widget.notification_message != update.message
    {
        widget.notification_snapshot = update.snapshot;
        widget.notification_error = update.error;
        widget.notification_message = update.message;
        let page_count = widget
            .notification_snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .notifications
                    .len()
                    .div_ceil(MAX_VISIBLE_NOTIFICATIONS)
            })
            .unwrap_or(0);
        widget.notification_page = widget.notification_page.min(page_count.saturating_sub(1));
        widget.redraw_pending = true;
    }
}

#[cfg(test)]
fn network_window(snapshot: &NetworkSnapshot) -> GuiWindow {
    network_window_with_settings(snapshot, &WidgetSettings::default())
}

fn network_window_with_settings(
    snapshot: &NetworkSnapshot,
    settings: &WidgetSettings,
) -> GuiWindow {
    let panel_width = settings.panel_width.unwrap_or(NETWORK_PANEL_WIDTH);
    let panel_height = settings.panel_height.unwrap_or(NETWORK_PANEL_HEIGHT);
    let dimensions = WindowDimensions::new(panel_width as f64, panel_height as f64);
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("network-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("network-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    let link = if snapshot.online {
        "Online"
    } else if snapshot.link_up {
        "No route"
    } else {
        "Offline"
    };
    let interface = snapshot
        .interface
        .as_deref()
        .map(|name| {
            if snapshot.vpn_or_tunnel {
                format!("{name} · VPN/tunnel")
            } else {
                name.to_owned()
            }
        })
        .unwrap_or_else(|| "No interface".to_owned());
    let faults = snapshot.recent_faults;
    let mut rows = vec![
        ("network-title", "Network".to_owned(), 4.0),
        ("network-link", format!("Link · {link}"), 28.0),
        ("network-interface", format!("IF · {interface}"), 54.0),
        (
            "network-throughput-rx",
            format!("↓ {}", format_rate(snapshot.rx_bytes_per_sec)),
            80.0,
        ),
        (
            "network-throughput-tx",
            format!("↑ {}", format_rate(snapshot.tx_bytes_per_sec)),
            106.0,
        ),
        (
            "network-quality",
            format!("Q · {}", snapshot.quality.as_deref().unwrap_or("N/A")),
            132.0,
        ),
        (
            "network-ping",
            format!(
                "Ping · {}",
                format_ping_latency(snapshot.ping_latency_micros)
            ),
            158.0,
        ),
    ];
    if !faults.is_empty() {
        let total_faults = faults
            .dropped_packets
            .saturating_add(faults.errors)
            .saturating_add(faults.carrier_flaps);
        rows.push(("network-faults", format!("!{total_faults}"), 4.0));
    }
    append_network_labels(&mut section, rows, panel_width);
    append_status_close_button(&mut section, panel_width as f64);
    window.sections.push(section);
    window
}

#[cfg(test)]
fn keyboard_window(layout: Option<&str>) -> GuiWindow {
    keyboard_window_with_settings(&[], layout, &WidgetSettings::default())
}

fn keyboard_window_with_settings(
    layouts: &[String],
    layout: Option<&str>,
    settings: &WidgetSettings,
) -> GuiWindow {
    let dimensions =
        WindowDimensions::new(KEYBOARD_PANEL_WIDTH as f64, KEYBOARD_PANEL_HEIGHT as f64);
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("keyboard-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("keyboard-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;
    append_labels(
        &mut section,
        vec![
            ("keyboard-title", "Keyboard Layout".to_owned(), 7.0),
            (
                "keyboard-available",
                format!(
                    "Available · {}",
                    if layouts.is_empty() {
                        "Unavailable".to_owned()
                    } else {
                        layouts.join(", ")
                    }
                ),
                32.0,
            ),
            (
                "keyboard-selected",
                format!("Selected · {}", layout.unwrap_or("Unavailable")),
                76.0,
            ),
        ],
        KEYBOARD_PANEL_WIDTH,
    );
    append_keyboard_flags(&mut section, layouts, layout);
    append_status_close_button(&mut section, KEYBOARD_PANEL_WIDTH as f64);
    window.sections.push(section);
    window
}

fn append_keyboard_flags(
    section: &mut WindowSection<WindowElement<String>>,
    layouts: &[String],
    selected_layout: Option<&str>,
) {
    let mut x = KEYBOARD_FLAG_FIRST_X;
    let available_flag_right = KEYBOARD_PANEL_WIDTH as f64 - 8.0;
    for (index, layout) in layouts.iter().enumerate() {
        if x + KEYBOARD_FLAG_DISPLAY_WIDTH > available_flag_right {
            break;
        }
        if let Some(image) = keyboard_flag_image(
            &format!("keyboard-available-flag-{index}"),
            layout,
            x,
            KEYBOARD_FLAG_FIRST_Y,
        ) {
            section.elements.push(image);
            x += KEYBOARD_FLAG_STEP_X;
        }
    }

    if let Some(layout) = selected_layout {
        if let Some(image) = keyboard_flag_image("keyboard-selected-flag", layout, 8.0, 78.0) {
            section.elements.push(image);
        }
    }
}

fn keyboard_flag_image(id: &str, layout: &str, x: f64, y: f64) -> Option<WindowElement<String>> {
    let asset_code = keyboard_flag_asset_for_layout(layout)?;
    Some(WindowElement::Image(Image::new(
        id,
        format!("{layout} keyboard layout flag"),
        Point::new(x, y),
        WindowDimensions::new(20.0, 14.0),
        keyboard_flag_texture_key(&asset_code),
    )))
}

fn keyboard_flag_index_at(layouts: &[String], x: f64, y: f64) -> Option<usize> {
    let flag_bottom = KEYBOARD_FLAG_FIRST_Y + KEYBOARD_FLAG_DISPLAY_HEIGHT;
    if !(KEYBOARD_FLAG_FIRST_Y..flag_bottom).contains(&y) {
        return None;
    }

    let available_flag_right = KEYBOARD_PANEL_WIDTH as f64 - 8.0;
    let mut visible_index = 0;
    for (layout_index, layout) in layouts.iter().enumerate() {
        if keyboard_flag_asset_for_layout(layout).is_none() {
            continue;
        }
        let flag_x = KEYBOARD_FLAG_FIRST_X + visible_index as f64 * KEYBOARD_FLAG_STEP_X;
        if flag_x + KEYBOARD_FLAG_DISPLAY_WIDTH > available_flag_right {
            break;
        }
        if (flag_x..flag_x + KEYBOARD_FLAG_DISPLAY_WIDTH).contains(&x) {
            return Some(layout_index);
        }
        visible_index += 1;
    }
    None
}

fn keyboard_layout_index(layouts: &[String], selected_layout: &str) -> Option<usize> {
    let selected_layout = normalize_layout_label(selected_layout)?;
    layouts
        .iter()
        .position(|layout| normalize_layout_label(layout).as_deref() == Some(&selected_layout))
}

fn keyboard_group_toggle_steps(
    layouts: &[String],
    current_layout: &str,
    target_index: usize,
) -> Option<usize> {
    if layouts.len() < 2 || target_index >= layouts.len() {
        return None;
    }
    let current_index = keyboard_layout_index(layouts, current_layout)?;
    Some((target_index + layouts.len() - current_index) % layouts.len())
}

fn keyboard_group_toggle_keys(options: &str) -> Option<(u16, u16)> {
    options
        .split(',')
        .map(str::trim)
        .find(|option| *option == "grp:alt_shift_toggle")
        .map(|_| (56, 42))
}

fn ydotool_keyboard_toggle_args(steps: usize, (alt, shift): (u16, u16)) -> Vec<String> {
    let mut args = vec![
        "key".to_owned(),
        format!("--key-delay={KEYBOARD_GROUP_TOGGLE_DELAY_MS}"),
    ];
    for _ in 0..steps {
        args.extend([
            format!("{alt}:1"),
            format!("{shift}:1"),
            format!("{shift}:0"),
            format!("{alt}:0"),
        ]);
    }
    args
}

fn append_labels(
    section: &mut WindowSection<WindowElement<String>>,
    rows: Vec<(&str, String, f64)>,
    panel_width: u32,
) {
    for (id, text, y) in rows {
        let (horizontal_inset, right_inset) = if id == "keyboard-selected"
            && text
                .strip_prefix("Selected · ")
                .and_then(keyboard_flag_asset_code)
                .is_some()
        {
            (34.0, 8.0)
        } else if id == "keyboard-title" {
            (8.0, 30.0)
        } else if id.starts_with("keyboard-") {
            (8.0, 8.0)
        } else if matches!(
            id,
            "audio-output-name" | "audio-input-name" | "audio-streams-title"
        ) {
            (
                16.0 + AUDIO_ICON_DISPLAY_SIZE + 6.0,
                if id == "audio-streams-title" {
                    16.0
                } else {
                    96.0
                },
            )
        } else if matches!(id, "audio-title" | "bluetooth-title") {
            (16.0, 52.0)
        } else {
            (16.0, 16.0)
        };
        let mut label = Label::new(
            id,
            text,
            Point::new(horizontal_inset, y),
            WindowDimensions::new(
                panel_width as f64 - horizontal_inset - right_inset,
                if matches!(id, "audio-title" | "bluetooth-title") {
                    30.0
                } else {
                    23.0
                },
            ),
        );
        label.font_size = if matches!(id, "audio-title" | "bluetooth-title") {
            22.0
        } else if id.starts_with("audio-") || id.starts_with("bluetooth-") {
            16.0
        } else if id.ends_with("title") {
            12.0
        } else if id.starts_with("keyboard-") {
            11.0
        } else {
            9.0
        };
        section.elements.push(WindowElement::Label(label));
    }
}

fn append_network_labels(
    section: &mut WindowSection<WindowElement<String>>,
    rows: Vec<(&str, String, f64)>,
    panel_width: u32,
) {
    for (id, text, y) in rows {
        let (x, width, font_size) = match id {
            "network-title" => (10.0, 90.0, 22.0),
            "network-faults" => (panel_width as f64 - 62.0, 28.0, 10.0),
            _ => (10.0, panel_width as f64 - 20.0, 16.0),
        };
        let mut label = Label::new(
            id,
            text,
            Point::new(x, y),
            WindowDimensions::new(width, 30.0),
        );
        label.font_size = font_size;
        section.elements.push(WindowElement::Label(label));
    }
}

fn append_audio_icon(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    alt_text: &str,
    y: f64,
    texture_key: &str,
) {
    section.elements.push(WindowElement::Image(Image::new(
        id,
        alt_text,
        Point::new(16.0, y),
        WindowDimensions::new(AUDIO_ICON_DISPLAY_SIZE, AUDIO_ICON_DISPLAY_SIZE),
        texture_key,
    )));
}

fn append_audio_mute_icon(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    alt_text: &str,
    y: f64,
    texture_key: &str,
) {
    section.elements.push(WindowElement::Image(Image::new(
        id,
        alt_text,
        Point::new(320.0, y),
        WindowDimensions::new(26.0, 26.0),
        texture_key,
    )));
}

#[cfg(test)]
fn audio_window(snapshot: &AudioSnapshot) -> GuiWindow {
    audio_window_with_settings(snapshot, &WidgetSettings::default())
}

fn audio_window_with_settings(snapshot: &AudioSnapshot, settings: &WidgetSettings) -> GuiWindow {
    let dimensions = WindowDimensions::new(AUDIO_PANEL_WIDTH as f64, AUDIO_PANEL_HEIGHT as f64);
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("audio-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("audio-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    append_audio_icon(
        &mut section,
        "audio-output-icon",
        "Output device",
        67.0,
        audio_output_icon_texture_key(snapshot),
    );
    append_audio_icon(
        &mut section,
        "audio-input-icon",
        "Input device",
        127.0,
        AUDIO_INPUT_MICROPHONE_ICON,
    );
    append_audio_icon(
        &mut section,
        "audio-streams-icon",
        "Application audio streams",
        180.0,
        AUDIO_APPLICATION_STREAM_ICON,
    );

    let output_name = default_audio_device_name(&snapshot.outputs, snapshot.default_output)
        .map(|name| audio_device_display_name(name, false))
        .unwrap_or_else(|| "Unavailable".to_owned());
    let input_name = default_audio_device_name(&snapshot.inputs, snapshot.default_input)
        .map(|name| audio_device_display_name(name, true))
        .unwrap_or_else(|| "Unavailable".to_owned());
    append_labels(
        &mut section,
        vec![
            ("audio-title", "Volume Mixer".to_owned(), 4.0),
            (
                "audio-status",
                if snapshot.available {
                    "PipeWire audio controls".to_owned()
                } else {
                    "Audio service unavailable".to_owned()
                },
                42.0,
            ),
            ("audio-output-name", format!("Output · {output_name}"), 66.0),
            ("audio-input-name", format!("Input · {input_name}"), 126.0),
            (
                "audio-streams-title",
                format!("Application streams · {}", snapshot.streams.len()),
                179.0,
            ),
        ],
        AUDIO_PANEL_WIDTH,
    );
    append_progress(
        &mut section,
        "audio-output-volume",
        snapshot.output_volume.clamp(0.0, MAX_OUTPUT_VOLUME) / MAX_OUTPUT_VOLUME,
        20.0,
        91.0,
        270.0,
        9.0,
    );
    append_audio_output_range_marker(&mut section);
    append_audio_slider_pin(
        &mut section,
        "audio-output-volume-pin",
        snapshot.output_volume.clamp(0.0, MAX_OUTPUT_VOLUME) / MAX_OUTPUT_VOLUME,
        91.0,
    );
    append_label_at(
        &mut section,
        "audio-output-percent",
        format!(
            "{:.0}%",
            snapshot.output_volume.clamp(0.0, MAX_OUTPUT_VOLUME) * 100.0
        ),
        20.0,
        101.0,
        270.0,
        18.0,
    );
    append_progress(
        &mut section,
        "audio-input-volume",
        snapshot.input_volume,
        20.0,
        151.0,
        270.0,
        9.0,
    );
    append_audio_slider_pin(
        &mut section,
        "audio-input-volume-pin",
        snapshot.input_volume,
        151.0,
    );
    append_label_at(
        &mut section,
        "audio-input-percent",
        format!("{:.0}%", snapshot.input_volume.clamp(0.0, 1.0) * 100.0),
        20.0,
        161.0,
        270.0,
        18.0,
    );
    append_audio_mute_icon(
        &mut section,
        "audio-output-mute",
        if snapshot.output_muted {
            "Unmute output"
        } else {
            "Mute output"
        },
        82.0,
        if snapshot.output_muted {
            AUDIO_MUTED_SPEAKER_ICON
        } else {
            audio_output_icon_texture_key(snapshot)
        },
    );
    append_audio_mute_icon(
        &mut section,
        "audio-input-mute",
        if snapshot.input_muted {
            "Unmute input"
        } else {
            "Mute input"
        },
        142.0,
        if snapshot.input_muted {
            AUDIO_MUTED_MICROPHONE_ICON
        } else {
            AUDIO_INPUT_MICROPHONE_ICON
        },
    );

    if snapshot.streams.is_empty() {
        append_label_at(
            &mut section,
            "audio-streams-empty",
            "No active application streams",
            20.0,
            212.0,
            280.0,
            22.0,
        );
    } else {
        for (index, stream) in snapshot
            .streams
            .iter()
            .take(
                settings
                    .max_visible_items
                    .unwrap_or(MAX_VISIBLE_AUDIO_STREAMS)
                    .min(4),
            )
            .enumerate()
        {
            let y = 203.0 + index as f64 * 43.0;
            let stream_volume = stream.volume.clamp(0.0, MAX_STREAM_VOLUME);
            let normalized_volume = stream_volume / MAX_STREAM_VOLUME;
            append_audio_icon(
                &mut section,
                &format!("audio-stream-icon-{index}"),
                &format!("{} audio stream", stream.name),
                y,
                &audio_stream_icon_texture_key(&stream.name),
            );
            append_label_at(
                &mut section,
                &format!("audio-stream-{index}"),
                format!("{} · {:.0}%", stream.name, stream_volume * 100.0),
                44.0,
                y,
                251.0,
                20.0,
            );
            append_progress(
                &mut section,
                &format!("audio-stream-volume-{index}"),
                normalized_volume,
                20.0,
                y + 22.0,
                270.0,
                8.0,
            );
            append_audio_slider_pin(
                &mut section,
                &format!("audio-stream-volume-pin-{index}"),
                normalized_volume,
                y + 22.0,
            );
            append_audio_mute_icon(
                &mut section,
                &format!("audio-stream-mute-{index}"),
                if stream.muted {
                    "Unmute application stream"
                } else {
                    "Mute application stream"
                },
                y + 3.0,
                if stream.muted {
                    AUDIO_MUTED_SPEAKER_ICON
                } else {
                    AUDIO_OUTPUT_SPEAKERS_ICON
                },
            );
        }
    }
    append_control_button(
        &mut section,
        "audio-open-mixer",
        "Open full mixer",
        20.0,
        337.0,
        342.0,
        30.0,
    );
    if let Some(error) = snapshot.error.as_deref() {
        append_label_at(&mut section, "audio-error", error, 20.0, 368.0, 342.0, 14.0);
    }
    append_status_close_button(&mut section, AUDIO_PANEL_WIDTH as f64);
    window.sections.push(section);
    window
}

#[cfg(test)]
fn bluetooth_window(snapshot: &BluetoothSnapshot) -> GuiWindow {
    bluetooth_window_with_settings(snapshot, &WidgetSettings::default())
}

fn bluetooth_window_with_settings(
    snapshot: &BluetoothSnapshot,
    settings: &WidgetSettings,
) -> GuiWindow {
    let dimensions =
        WindowDimensions::new(BLUETOOTH_PANEL_WIDTH as f64, BLUETOOTH_PANEL_HEIGHT as f64);
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("bluetooth-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("bluetooth-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    append_labels(
        &mut section,
        vec![
            ("bluetooth-title", "Bluetooth".to_owned(), 15.0),
            (
                "bluetooth-adapter",
                if snapshot.available {
                    format!(
                        "{} · {}",
                        snapshot.adapter_name,
                        if snapshot.powered { "On" } else { "Off" }
                    )
                } else {
                    "Bluetooth service unavailable".to_owned()
                },
                43.0,
            ),
            (
                "bluetooth-devices-title",
                "Nearby and paired devices".to_owned(),
                110.0,
            ),
        ],
        BLUETOOTH_PANEL_WIDTH,
    );
    append_control_button(
        &mut section,
        "bluetooth-power",
        if snapshot.powered {
            "Turn off"
        } else {
            "Turn on"
        },
        16.0,
        70.0,
        164.0,
        30.0,
    );
    append_control_button(
        &mut section,
        "bluetooth-scan",
        if snapshot.discovery_owned {
            "Stop scanning"
        } else if snapshot.discovering {
            "Scanning elsewhere"
        } else {
            "Scan"
        },
        194.0,
        70.0,
        170.0,
        30.0,
    );
    if snapshot.devices.is_empty() {
        append_label_at(
            &mut section,
            "bluetooth-no-devices",
            "No devices found",
            20.0,
            145.0,
            330.0,
            24.0,
        );
    } else {
        for (index, device) in snapshot
            .devices
            .iter()
            .take(
                settings
                    .max_visible_items
                    .unwrap_or(MAX_VISIBLE_BLUETOOTH_DEVICES)
                    .min(MAX_VISIBLE_BLUETOOTH_DEVICES),
            )
            .enumerate()
        {
            let y = 137.0 + index as f64 * 38.0;
            let status = if device.connected {
                "Connected"
            } else if device.paired {
                "Paired"
            } else {
                "Available"
            };
            append_label_at(
                &mut section,
                &format!("bluetooth-device-{index}"),
                format!("{} · {status}", device.name),
                20.0,
                y + 3.0,
                250.0,
                25.0,
            );
            append_control_button(
                &mut section,
                &format!("bluetooth-device-action-{index}"),
                bluetooth_device_action_label(device),
                276.0,
                y,
                88.0,
                30.0,
            );
        }
    }
    let status = snapshot
        .status_message
        .as_deref()
        .or(snapshot.error.as_deref())
        .unwrap_or(if snapshot.discovering {
            "Scanning"
        } else {
            "Ready"
        });
    append_label_at(
        &mut section,
        "bluetooth-status",
        status,
        20.0,
        330.0,
        342.0,
        20.0,
    );
    append_status_close_button(&mut section, BLUETOOTH_PANEL_WIDTH as f64);
    window.sections.push(section);
    window
}

fn connected_devices_window(
    snapshot: Option<&Result<Vec<ConnectedDevice>, String>>,
    settings: &WidgetSettings,
) -> GuiWindow {
    let dimensions = WindowDimensions::new(DEVICES_PANEL_WIDTH as f64, DEVICES_PANEL_HEIGHT as f64);
    let visible_limit = settings
        .max_visible_items
        .unwrap_or(MAX_VISIBLE_CONNECTED_DEVICES)
        .clamp(1, MAX_VISIBLE_CONNECTED_DEVICES);
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("devices-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("devices-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;
    append_label_at(
        &mut section,
        "devices-title",
        "Connected devices",
        20.0,
        10.0,
        280.0,
        32.0,
    );
    append_label_at(
        &mut section,
        "devices-subtitle",
        "USB devices connected to this system",
        20.0,
        43.0,
        330.0,
        22.0,
    );

    match snapshot {
        None => append_label_at(
            &mut section,
            "devices-empty",
            "Scanning connected devices…",
            20.0,
            92.0,
            330.0,
            24.0,
        ),
        Some(Err(_)) => append_label_at(
            &mut section,
            "devices-error",
            "USB device information is unavailable",
            20.0,
            92.0,
            330.0,
            24.0,
        ),
        Some(Ok(devices)) if devices.is_empty() => append_label_at(
            &mut section,
            "devices-empty",
            "No USB devices found",
            20.0,
            92.0,
            330.0,
            24.0,
        ),
        Some(Ok(devices)) => {
            for (index, device) in devices.iter().take(visible_limit).enumerate() {
                let y = 76.0 + index as f64 * 48.0;
                section.elements.push(WindowElement::Image(Image::new(
                    format!("devices-icon-{index}"),
                    format!("{} icon", device.kind.display_name()),
                    Point::new(20.0, y + 3.0),
                    WindowDimensions::new(32.0, 32.0),
                    connected_device_icon_texture_key(device.kind),
                )));
                append_label_at(
                    &mut section,
                    &format!("devices-name-{index}"),
                    truncate_connected_device_name(&device.name),
                    62.0,
                    y,
                    285.0,
                    22.0,
                );
                append_label_at(
                    &mut section,
                    &format!("devices-kind-{index}"),
                    device.kind.display_name(),
                    62.0,
                    y + 20.0,
                    285.0,
                    18.0,
                );
            }
        }
    }
    let status = match snapshot {
        None => "Reading USB device list",
        Some(Err(_)) => "Check access to /sys/bus/usb/devices",
        Some(Ok(devices)) => {
            if devices.len() > visible_limit {
                "Showing the first devices"
            } else {
                "Updated automatically while this panel is open"
            }
        }
    };
    append_label_at(
        &mut section,
        "devices-status",
        status,
        20.0,
        330.0,
        342.0,
        18.0,
    );
    append_status_close_button(&mut section, dimensions.width);
    window.sections.push(section);
    window
}

fn notifications_window(
    snapshot: Option<&NotificationSnapshot>,
    error: Option<&str>,
    message: Option<&str>,
    page: usize,
    settings: &WidgetSettings,
) -> GuiWindow {
    let visible_limit = settings
        .max_visible_items
        .unwrap_or(MAX_VISIBLE_NOTIFICATIONS)
        .clamp(1, MAX_VISIBLE_NOTIFICATIONS);
    let dimensions = WindowDimensions::new(
        NOTIFICATIONS_PANEL_WIDTH as f64,
        NOTIFICATIONS_PANEL_HEIGHT as f64,
    );
    let mut window = GuiWindow::new(Point::new(0.0, 0.0), dimensions)
        .with_corner_radius(settings.corner_radius.unwrap_or(PANEL_CORNER_RADIUS));
    window.id = Some("notification-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("notifications-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    append_label_at(
        &mut section,
        "notifications-title",
        "Notifications",
        20.0,
        8.0,
        300.0,
        32.0,
    );
    let replacement_label = snapshot
        .map(|snapshot| {
            if snapshot.replace_existing {
                "Replace existing notification service · On"
            } else {
                "Replace existing notification service · Off"
            }
        })
        .unwrap_or("Replace existing notification service");
    append_control_button(
        &mut section,
        "notifications-replace-toggle",
        replacement_label,
        20.0,
        46.0,
        404.0,
        30.0,
    );
    let service_status = error
        .or_else(|| snapshot.map(|snapshot| snapshot.service_status.as_str()))
        .unwrap_or("Starting notification service…");
    append_label_at(
        &mut section,
        "notifications-service-status",
        truncate_notification_text(service_status, 66),
        20.0,
        80.0,
        404.0,
        24.0,
    );
    append_control_button(
        &mut section,
        "notifications-clear-history",
        "Clear history",
        324.0,
        106.0,
        100.0,
        30.0,
    );

    let notifications = snapshot.map(|snapshot| snapshot.notifications.as_slice());
    match notifications {
        None => append_label_at(
            &mut section,
            "notifications-empty",
            "Waiting for notification history…",
            20.0,
            156.0,
            400.0,
            24.0,
        ),
        Some([]) => append_label_at(
            &mut section,
            "notifications-empty",
            "No notifications yet",
            20.0,
            156.0,
            400.0,
            24.0,
        ),
        Some(notifications) => {
            let start = page.saturating_mul(visible_limit);
            for (row, notification) in notifications
                .iter()
                .skip(start)
                .take(visible_limit)
                .enumerate()
            {
                let y = 144.0 + row as f64 * 54.0;
                append_label_at(
                    &mut section,
                    &format!("notification-title-{row}"),
                    truncate_notification_text(&notification.title, 44),
                    20.0,
                    y,
                    370.0,
                    20.0,
                );
                append_label_at(
                    &mut section,
                    &format!("notification-source-{row}"),
                    truncate_notification_text(
                        &format!("{} · {}", notification.kind.label(), notification.source),
                        54,
                    ),
                    20.0,
                    y + 18.0,
                    370.0,
                    17.0,
                );
                if !notification.body.is_empty() {
                    append_label_at(
                        &mut section,
                        &format!("notification-body-{row}"),
                        truncate_notification_text(&notification.body, 54),
                        20.0,
                        y + 34.0,
                        370.0,
                        17.0,
                    );
                }
                if notification.dismissed {
                    append_label_at(
                        &mut section,
                        &format!("notification-dismissed-{row}"),
                        "✓",
                        408.0,
                        y + 10.0,
                        24.0,
                        24.0,
                    );
                } else {
                    append_control_button(
                        &mut section,
                        &format!("notification-dismiss-{row}"),
                        "×",
                        404.0,
                        y + 10.0,
                        30.0,
                        30.0,
                    );
                }
            }
        }
    }

    let item_count = notifications.map_or(0, <[_]>::len);
    let page_count = item_count.div_ceil(visible_limit);
    if page_count > 1 {
        append_control_button(
            &mut section,
            "notifications-previous-page",
            "‹",
            20.0,
            424.0,
            44.0,
            30.0,
        );
        append_label_at(
            &mut section,
            "notifications-page",
            format!("Page {} of {page_count}", page + 1),
            112.0,
            426.0,
            236.0,
            24.0,
        );
        append_control_button(
            &mut section,
            "notifications-next-page",
            "›",
            380.0,
            424.0,
            44.0,
            30.0,
        );
    }
    if let Some(message) = message {
        append_label_at(
            &mut section,
            "notifications-message",
            truncate_notification_text(message, 70),
            20.0,
            454.0,
            404.0,
            18.0,
        );
    }
    append_status_close_button(&mut section, dimensions.width);
    window.sections.push(section);
    window
}

fn truncate_notification_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut shortened = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        shortened.pop();
        shortened.push('…');
    }
    shortened
}

fn notification_action_at(
    snapshot: Option<&NotificationSnapshot>,
    page: usize,
    x: f64,
    y: f64,
) -> Option<NotificationWidgetAction> {
    if (20.0..=424.0).contains(&x) && (46.0..=76.0).contains(&y) {
        return snapshot.map(|snapshot| {
            NotificationWidgetAction::SetReplaceExisting(!snapshot.replace_existing)
        });
    }
    if (324.0..=424.0).contains(&x) && (106.0..=136.0).contains(&y) {
        return snapshot
            .is_some_and(|snapshot| !snapshot.notifications.is_empty())
            .then_some(NotificationWidgetAction::ClearHistory);
    }
    if (424.0..=454.0).contains(&y) {
        let page_count = snapshot
            .map(|snapshot| {
                snapshot
                    .notifications
                    .len()
                    .div_ceil(MAX_VISIBLE_NOTIFICATIONS)
            })
            .unwrap_or(0);
        return match x {
            20.0..=64.0 if page > 0 => Some(NotificationWidgetAction::PreviousPage),
            380.0..=424.0 if page + 1 < page_count => Some(NotificationWidgetAction::NextPage),
            _ => None,
        };
    }
    if !(404.0..=434.0).contains(&x) || !(154.0..=414.0).contains(&y) {
        return None;
    }
    let row = ((y - 154.0) / 54.0) as usize;
    snapshot?
        .notifications
        .get(page.saturating_mul(MAX_VISIBLE_NOTIFICATIONS) + row)
        .filter(|notification| !notification.dismissed)
        .map(|notification| NotificationWidgetAction::Dismiss(notification.id))
}

fn truncate_connected_device_name(name: &str) -> String {
    const MAX_NAME_CHARS: usize = 34;
    let mut chars = name.chars();
    let mut shortened = chars.by_ref().take(MAX_NAME_CHARS).collect::<String>();
    if chars.next().is_some() {
        shortened.push('…');
    }
    shortened
}

fn default_audio_device_name(
    devices: &[library::models::AudioDevice],
    default_id: Option<u32>,
) -> Option<&str> {
    devices
        .iter()
        .find(|device| Some(device.id) == default_id)
        .map(|device| device.name.as_str())
}

fn audio_device_display_name(name: &str, is_input: bool) -> String {
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("alsa_output.pci-") || lower.starts_with("alsa_input.pci-") {
        if lower.contains("hdmi") {
            return "HDMI audio".to_owned();
        }
        if lower.contains("analog-stereo") {
            return if is_input {
                "Built-in mic".to_owned()
            } else {
                "Built-in speakers".to_owned()
            };
        }
        return "Built-in audio".to_owned();
    }
    if lower.starts_with("alsa_output.usb-") || lower.starts_with("alsa_input.usb-") {
        return if is_input {
            "USB microphone".to_owned()
        } else {
            "USB audio".to_owned()
        };
    }
    if lower.starts_with("bluez_output.") || lower.starts_with("bluez_input.") {
        return if is_input {
            "Bluetooth mic".to_owned()
        } else {
            "Bluetooth audio".to_owned()
        };
    }
    if lower.starts_with("alsa_output.") {
        return "Audio output".to_owned();
    }
    if lower.starts_with("alsa_input.") {
        return "Audio input".to_owned();
    }

    const MAX_DEVICE_NAME_CHARS: usize = 20;
    let mut chars = name.chars();
    let mut shortened = chars
        .by_ref()
        .take(MAX_DEVICE_NAME_CHARS)
        .collect::<String>();
    if chars.next().is_some() {
        shortened.push('…');
    }
    shortened
}

fn bluetooth_device_action_label(device: &library::models::BluetoothDevice) -> &'static str {
    if device.connected {
        "Disconnect"
    } else if device.paired {
        "Connect"
    } else {
        "Pair"
    }
}

fn append_progress(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    value: f32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    section
        .elements
        .push(WindowElement::ProgressBar(ProgressBar::new(
            id,
            value.clamp(0.0, 1.0) as f64,
            Point::new(x, y),
            WindowDimensions::new(width, height),
        )));
}

fn append_audio_slider_pin(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    value: f32,
    slider_y: f64,
) {
    const SLIDER_X: f64 = 20.0;
    const SLIDER_WIDTH: f64 = 270.0;
    const PIN_SIZE: f64 = 14.0;
    let value = value.clamp(0.0, 1.0) as f64;
    let center_x = SLIDER_X + value * SLIDER_WIDTH;
    let center_y = slider_y + 4.5;
    section.elements.push(WindowElement::Button(
        Button::new(
            id,
            Point::new(center_x - PIN_SIZE / 2.0, center_y - PIN_SIZE / 2.0),
            WindowDimensions::new(PIN_SIZE, PIN_SIZE),
        )
        .with_label("")
        .with_corner_radius(PIN_SIZE / 2.0),
    ));
}

fn append_audio_output_range_marker(section: &mut WindowSection<WindowElement<String>>) {
    const SLIDER_X: f64 = 20.0;
    const SLIDER_WIDTH: f64 = 270.0;
    const MARKER_WIDTH: f64 = 2.0;
    let position = Point::new(
        SLIDER_X + SLIDER_WIDTH / MAX_OUTPUT_VOLUME as f64 - MARKER_WIDTH / 2.0,
        90.0,
    );
    section.elements.push(WindowElement::Button(
        Button::new(
            "audio-output-100-percent-marker",
            position,
            WindowDimensions::new(MARKER_WIDTH, 11.0),
        )
        .with_label("")
        .with_corner_radius(0.0),
    ));
}

fn append_control_button(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    label: &str,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    section.elements.push(WindowElement::Button(
        Button::new(id, Point::new(x, y), WindowDimensions::new(width, height))
            .with_label(label)
            .with_corner_radius(6.0),
    ));
}

fn append_label_at(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    text: impl Into<String>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) {
    let mut label = Label::new(
        id,
        text,
        Point::new(x, y),
        WindowDimensions::new(width, height),
    );
    label.font_size = if id.starts_with("bluetooth-") {
        16.0
    } else {
        12.0
    };
    section.elements.push(WindowElement::Label(label));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopSettingsAction {
    ChooseWallpaper,
    ClearWallpaper,
    ToggleTrash,
    DecreaseIconSize,
    IncreaseIconSize,
    DecreaseColumns,
    IncreaseColumns,
    DecreaseRows,
    IncreaseRows,
    Apply,
}

struct SelectedWallpaper {
    path: PathBuf,
    display_name: String,
}

fn desktop_settings_action_at(x: f64, y: f64) -> Option<DesktopSettingsAction> {
    if (72.0..=110.0).contains(&y) {
        return match x {
            20.0..=292.0 => Some(DesktopSettingsAction::ChooseWallpaper),
            300.0..=400.0 => Some(DesktopSettingsAction::ClearWallpaper),
            _ => None,
        };
    }
    if (128.0..=166.0).contains(&y) {
        return match x {
            300.0..=346.0 => Some(DesktopSettingsAction::DecreaseIconSize),
            354.0..=400.0 => Some(DesktopSettingsAction::IncreaseIconSize),
            _ => None,
        };
    }
    if (184.0..=222.0).contains(&y) {
        return match x {
            300.0..=346.0 => Some(DesktopSettingsAction::DecreaseColumns),
            354.0..=400.0 => Some(DesktopSettingsAction::IncreaseColumns),
            _ => None,
        };
    }
    if (240.0..=278.0).contains(&y) {
        return match x {
            300.0..=346.0 => Some(DesktopSettingsAction::DecreaseRows),
            354.0..=400.0 => Some(DesktopSettingsAction::IncreaseRows),
            _ => None,
        };
    }
    if (296.0..=334.0).contains(&y) && (20.0..=400.0).contains(&x) {
        return Some(DesktopSettingsAction::ToggleTrash);
    }
    ((140.0..=280.0).contains(&x) && (356.0..=398.0).contains(&y))
        .then_some(DesktopSettingsAction::Apply)
}

fn desktop_settings_window(
    config: &library::desktop_config::DesktopConfig,
    message: Option<&str>,
) -> GuiWindow {
    let dimensions = WindowDimensions::new(420.0, 440.0);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("desktop-settings-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section =
        WindowSection::new("desktop-settings-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    append_label_at(
        &mut section,
        "desktop-settings-title",
        "Desktop settings",
        20.0,
        10.0,
        300.0,
        32.0,
    );
    let wallpaper_label = config
        .wallpaper_display_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            config
                .wallpaper_path
                .as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
        })
        .map(|name| format!("Wallpaper · {name}"))
        .unwrap_or_else(|| "Wallpaper · None".to_owned());
    append_label_at(
        &mut section,
        "desktop-settings-wallpaper-path",
        wallpaper_label,
        20.0,
        42.0,
        380.0,
        26.0,
    );
    append_control_button(
        &mut section,
        "desktop-settings-choose-wallpaper",
        "Choose image…",
        20.0,
        74.0,
        270.0,
        34.0,
    );
    append_control_button(
        &mut section,
        "desktop-settings-clear-wallpaper",
        "Clear",
        300.0,
        74.0,
        100.0,
        34.0,
    );
    for (id, label, y, value) in [
        (
            "desktop-settings-icon-size",
            "Icon size",
            130.0,
            format!("{} px", config.icon_size),
        ),
        (
            "desktop-settings-columns",
            "Grid columns",
            186.0,
            config.grid_columns.to_string(),
        ),
        (
            "desktop-settings-rows",
            "Grid rows",
            242.0,
            config.grid_rows.to_string(),
        ),
    ] {
        append_label_at(
            &mut section,
            id,
            format!("{label} · {value}"),
            20.0,
            y,
            270.0,
            36.0,
        );
    }
    append_control_button(
        &mut section,
        "desktop-settings-show-trash",
        if config.show_trash {
            "Show Trash · On"
        } else {
            "Show Trash · Off"
        },
        20.0,
        296.0,
        380.0,
        38.0,
    );
    for (id, label, x, y) in [
        ("desktop-settings-icon-smaller", "−", 300.0, 130.0),
        ("desktop-settings-icon-larger", "+", 354.0, 130.0),
        ("desktop-settings-columns-smaller", "−", 300.0, 186.0),
        ("desktop-settings-columns-larger", "+", 354.0, 186.0),
        ("desktop-settings-rows-smaller", "−", 300.0, 242.0),
        ("desktop-settings-rows-larger", "+", 354.0, 242.0),
    ] {
        append_control_button(&mut section, id, label, x, y, 46.0, 36.0);
    }
    append_control_button(
        &mut section,
        "desktop-settings-apply",
        "Apply",
        140.0,
        356.0,
        140.0,
        42.0,
    );
    if let Some(message) = message {
        append_label_at(
            &mut section,
            "desktop-settings-message",
            message,
            20.0,
            404.0,
            380.0,
            24.0,
        );
    }
    append_status_close_button(&mut section, dimensions.width);
    window.sections.push(section);
    window
}

fn choose_desktop_wallpaper() -> Result<Option<SelectedWallpaper>, String> {
    const MAX_WALLPAPER_PIXELS: u64 = 32_000_000;
    let output = Command::new("zenity")
        .args([
            "--file-selection",
            "--title=Choose desktop wallpaper",
            "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.bmp *.gif",
        ])
        .output()
        .map_err(|error| format!("Could not start zenity: {error}"))?;
    if !output.status.success() {
        return if output.status.code() == Some(1) {
            Ok(None)
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        };
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if selected.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(selected);
    if !path.is_file() {
        return Err("Selected wallpaper is not a regular file".to_owned());
    }
    let display_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Selected image".to_owned());
    let (width, height) = image::image_dimensions(&path)
        .map_err(|error| format!("Could not read image dimensions: {error}"))?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_WALLPAPER_PIXELS {
        return Err("Wallpaper dimensions exceed the supported 32-megapixel limit".to_owned());
    }
    library::desktop_config::persist_wallpaper(&path)
        .map(|path| Some(SelectedWallpaper { path, display_name }))
        .map_err(|error| format!("Could not copy wallpaper into Dock settings: {error}"))
}

fn drain_desktop_wallpaper_updates(widget: &mut StatusWidget) {
    while let Ok(result) = widget.desktop_wallpaper_rx.try_recv() {
        widget.wallpaper_picker_open = false;
        match result {
            Ok(Some(selected)) => {
                if let Some(config) = widget.desktop_config.as_mut() {
                    config.wallpaper_path = Some(selected.path);
                    config.wallpaper_display_name = Some(selected.display_name);
                    widget.desktop_settings_message = None;
                    widget.redraw_pending = true;
                }
            }
            Ok(None) => {}
            Err(error) => widget.desktop_settings_message = Some(error),
        }
    }
}

fn settings_action_at(x: f64, y: f64, tab: SettingsTab) -> Option<SettingsAction> {
    if (12.0..=138.0).contains(&x) {
        for (index, candidate) in SettingsTab::ALL.into_iter().enumerate() {
            let top = 50.0 + index as f64 * 26.0;
            if (top..=top + 23.0).contains(&y) {
                return Some(SettingsAction::SelectTab(candidate));
            }
        }
    }
    if (250.0..=400.0).contains(&x) && (454.0..=496.0).contains(&y) {
        return Some(SettingsAction::Apply);
    }

    match tab {
        SettingsTab::Dock => {
            if (106.0..=140.0).contains(&y) {
                return match x {
                    150.0..=254.0 => Some(SettingsAction::SetAnchor(
                        library::config::DockAnchor::Bottom,
                    )),
                    264.0..=368.0 => {
                        Some(SettingsAction::SetAnchor(library::config::DockAnchor::Top))
                    }
                    _ => None,
                };
            }
            if (146.0..=180.0).contains(&y) {
                return match x {
                    150.0..=254.0 => {
                        Some(SettingsAction::SetAnchor(library::config::DockAnchor::Left))
                    }
                    264.0..=368.0 => Some(SettingsAction::SetAnchor(
                        library::config::DockAnchor::Right,
                    )),
                    _ => None,
                };
            }
            if (190.0..=226.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleAutoHide);
            }
            if (252.0..=288.0).contains(&y) {
                return match x {
                    426.0..=474.0 => Some(SettingsAction::DecreaseIconSize),
                    480.0..=528.0 => Some(SettingsAction::IncreaseIconSize),
                    _ => None,
                };
            }
        }
        SettingsTab::Layout => {
            for (row_y, decrease, increase_action) in [
                (
                    76.0,
                    SettingsAction::DecreaseDockMargin,
                    SettingsAction::IncreaseDockMargin,
                ),
                (
                    128.0,
                    SettingsAction::DecreaseDockSpacing,
                    SettingsAction::IncreaseDockSpacing,
                ),
                (
                    180.0,
                    SettingsAction::DecreaseStatusStripGap,
                    SettingsAction::IncreaseStatusStripGap,
                ),
                (
                    232.0,
                    SettingsAction::DecreaseDateTimeGap,
                    SettingsAction::IncreaseDateTimeGap,
                ),
                (
                    284.0,
                    SettingsAction::DecreaseRunningAppsGap,
                    SettingsAction::IncreaseRunningAppsGap,
                ),
                (
                    336.0,
                    SettingsAction::DecreaseSystemTrayGap,
                    SettingsAction::IncreaseSystemTrayGap,
                ),
            ] {
                if let Some(is_increase) = adjustment_direction_at(x, y, row_y) {
                    return Some(if is_increase {
                        increase_action
                    } else {
                        decrease
                    });
                }
            }
        }
        SettingsTab::AppTray => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleAppTrayBorder);
            }
            if (144.0..=180.0).contains(&y) {
                return match x {
                    426.0..=474.0 => Some(SettingsAction::DecreaseAppTrayBorderThickness),
                    480.0..=528.0 => Some(SettingsAction::IncreaseAppTrayBorderThickness),
                    _ => None,
                };
            }
            if let Some(increase) = adjustment_direction_at(x, y, 196.0) {
                return Some(if increase {
                    SettingsAction::IncreaseRunningAppsGap
                } else {
                    SettingsAction::DecreaseRunningAppsGap
                });
            }
        }
        SettingsTab::Systray => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleStatusIcons);
            }
            if let Some(increase) = adjustment_direction_at(x, y, 134.0) {
                return Some(if increase {
                    SettingsAction::IncreaseSystemTrayGap
                } else {
                    SettingsAction::DecreaseSystemTrayGap
                });
            }
        }
        SettingsTab::Time => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleDateTime);
            }
            if (144.0..=180.0).contains(&y) {
                return match x {
                    426.0..=474.0 => Some(SettingsAction::DecreaseTimeFontSize),
                    480.0..=528.0 => Some(SettingsAction::IncreaseTimeFontSize),
                    _ => None,
                };
            }
            if let Some(increase) = adjustment_direction_at(x, y, 196.0) {
                return Some(if increase {
                    SettingsAction::IncreaseDateTimeGap
                } else {
                    SettingsAction::DecreaseDateTimeGap
                });
            }
            for (field, row_y) in [
                (SettingsNumericField::TimeOffsetX, 248.0),
                (SettingsNumericField::TimeOffsetY, 300.0),
            ] {
                if let Some(increase) = adjustment_direction_at(x, y, row_y) {
                    return Some(SettingsAction::AdjustPosition(field, increase));
                }
            }
        }
        SettingsTab::Date => {
            if (82.0..=118.0).contains(&y) {
                return match x {
                    426.0..=474.0 => Some(SettingsAction::DecreaseDateFontSize),
                    480.0..=528.0 => Some(SettingsAction::IncreaseDateFontSize),
                    _ => None,
                };
            }
            for (field, row_y) in [
                (SettingsNumericField::DateOffsetX, 134.0),
                (SettingsNumericField::DateOffsetY, 186.0),
            ] {
                if let Some(increase) = adjustment_direction_at(x, y, row_y) {
                    return Some(SettingsAction::AdjustPosition(field, increase));
                }
            }
        }
        SettingsTab::User => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleAccountRow);
            }
            if let Some(increase) = adjustment_direction_at(x, y, 134.0) {
                return Some(if increase {
                    SettingsAction::IncreaseAccountFontSize
                } else {
                    SettingsAction::DecreaseAccountFontSize
                });
            }
            if let Some(increase) = adjustment_direction_at(x, y, 186.0) {
                return Some(if increase {
                    SettingsAction::IncreaseAccountOffsetY
                } else {
                    SettingsAction::DecreaseAccountOffsetY
                });
            }
            if let Some(increase) = adjustment_direction_at(x, y, 238.0) {
                return Some(if increase {
                    SettingsAction::IncreaseAccountOffsetX
                } else {
                    SettingsAction::DecreaseAccountOffsetX
                });
            }
        }
        SettingsTab::Desktop => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleDesktop);
            }
            if (134.0..=170.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleDesktopGridLines);
            }
            if (186.0..=224.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::OpenDesktopSettings);
            }
        }
        SettingsTab::Effects => {
            if (82.0..=118.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleClickAnimation);
            }
            if (134.0..=170.0).contains(&y) && (150.0..=538.0).contains(&x) {
                return Some(SettingsAction::ToggleBounceAnimation);
            }
        }
        widget_tab => return widget_settings_action_at(widget_tab, x, y),
    }
    None
}

fn settings_drag_handle_at(x: f64, y: f64) -> bool {
    (150.0..=500.0).contains(&x) && (0.0..=44.0).contains(&y)
}

fn should_apply_settings_motion(
    is_settings: bool,
    last_motion_index: Option<usize>,
    event_index: usize,
) -> bool {
    !is_settings || last_motion_index == Some(event_index)
}

fn settings_drag_position(
    window_position: (i32, i32),
    pointer_position: (f64, f64),
    grab_offset: (f64, f64),
    output_size: (i32, i32),
    window_size: (i32, i32),
) -> (i32, i32) {
    let max_x = (output_size.0 - window_size.0).max(0) as f64;
    let max_y = (output_size.1 - window_size.1).max(0) as f64;
    let current_position = (
        window_position.0.clamp(0, max_x as i32),
        window_position.1.clamp(0, max_y as i32),
    );
    if !pointer_position.0.is_finite()
        || !pointer_position.1.is_finite()
        || !grab_offset.0.is_finite()
        || !grab_offset.1.is_finite()
        || pointer_position.0 < -2.0
        || pointer_position.1 < -2.0
        || pointer_position.0 > window_size.0 as f64 + 2.0
        || pointer_position.1 > window_size.1 as f64 + 2.0
    {
        return current_position;
    }
    (
        (window_position.0 as f64 + pointer_position.0 - grab_offset.0)
            .round()
            .clamp(0.0, max_x) as i32,
        (window_position.1 as f64 + pointer_position.1 - grab_offset.1)
            .round()
            .clamp(0.0, max_y) as i32,
    )
}

fn widget_settings_action_at(tab: SettingsTab, x: f64, y: f64) -> Option<SettingsAction> {
    if !(150.0..=538.0).contains(&x) {
        return None;
    }
    if tab == SettingsTab::Volume {
        if let Some(increase) = adjustment_direction_at(x, y, 76.0) {
            return Some(if increase {
                SettingsAction::IncreaseWidgetMargin
            } else {
                SettingsAction::DecreaseWidgetMargin
            });
        }
        if (128.0..=164.0).contains(&y) {
            return Some(SettingsAction::ToggleVolumeCloseButton);
        }
        if (178.0..=214.0).contains(&y) {
            return Some(SettingsAction::ToggleVolumeRefreshButton);
        }
        if let Some(increase) = adjustment_direction_at(x, y, 228.0) {
            return Some(if increase {
                SettingsAction::IncreaseVolumeRefreshInterval
            } else {
                SettingsAction::DecreaseVolumeRefreshInterval
            });
        }
        return None;
    }

    let mut row = 76.0;
    if let Some(increase) = adjustment_direction_at(x, y, row) {
        return Some(if increase {
            SettingsAction::IncreaseWidgetMargin
        } else {
            SettingsAction::DecreaseWidgetMargin
        });
    }
    row += 52.0;
    if tab.supports_corner_radius() {
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseWidgetCornerRadius
            } else {
                SettingsAction::DecreaseWidgetCornerRadius
            });
        }
        row += 52.0;
    }
    if tab.supports_font_scale() {
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseWidgetFontScale
            } else {
                SettingsAction::DecreaseWidgetFontScale
            });
        }
        row += 52.0;
    }
    if tab == SettingsTab::Network {
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseNetworkWidth
            } else {
                SettingsAction::DecreaseNetworkWidth
            });
        }
        row += 52.0;
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseNetworkHeight
            } else {
                SettingsAction::DecreaseNetworkHeight
            });
        }
        row += 52.0;
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseNetworkRefresh
            } else {
                SettingsAction::DecreaseNetworkRefresh
            });
        }
    } else if tab == SettingsTab::Monitor {
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseMonitorRefresh
            } else {
                SettingsAction::DecreaseMonitorRefresh
            });
        }
    } else if matches!(
        tab,
        SettingsTab::Bluetooth | SettingsTab::Devices | SettingsTab::Notifications
    ) {
        if let Some(increase) = adjustment_direction_at(x, y, row) {
            return Some(if increase {
                SettingsAction::IncreaseWidgetVisibleItems
            } else {
                SettingsAction::DecreaseWidgetVisibleItems
            });
        }
    }
    None
}

fn adjustment_direction_at(x: f64, y: f64, row_y: f64) -> Option<bool> {
    if !(row_y..=row_y + 36.0).contains(&y) {
        return None;
    }
    match x {
        426.0..=474.0 => Some(false),
        480.0..=528.0 => Some(true),
        _ => None,
    }
}

fn append_settings_adjustment_row(
    section: &mut WindowSection<WindowElement<String>>,
    id: &str,
    label: &str,
    value: &str,
    y: f64,
) {
    append_label_at(
        section,
        &format!("settings-{id}-value"),
        format!("{label} · {value}"),
        154.0,
        y,
        264.0,
        36.0,
    );
    append_control_button(
        section,
        &format!("settings-{id}-smaller"),
        "−",
        426.0,
        y,
        48.0,
        36.0,
    );
    append_control_button(
        section,
        &format!("settings-{id}-larger"),
        "+",
        480.0,
        y,
        48.0,
        36.0,
    );
}

fn append_settings_position_row(
    section: &mut WindowSection<WindowElement<String>>,
    field: SettingsNumericField,
    label: &str,
    value: i32,
    y: f64,
    editing: Option<&(SettingsNumericField, String)>,
) {
    append_label_at(
        section,
        &format!("{}-label", field.id()),
        label,
        154.0,
        y,
        184.0,
        36.0,
    );
    let mut input = TextField::new(
        field.id(),
        Point::new(344.0, y),
        WindowDimensions::new(74.0, 36.0),
    );
    let is_editing = editing.is_some_and(|(active, _)| *active == field);
    input.value = editing
        .filter(|(active, _)| *active == field)
        .map(|(_, text)| text.clone())
        .unwrap_or_else(|| value.to_string());
    input.placeholder = "0".to_owned();
    input.cursor_position = input.value.chars().count();
    input.max_length = Some(
        field
            .bounds()
            .0
            .to_string()
            .len()
            .max(field.bounds().1.to_string().len()),
    );
    input.focused = is_editing;
    section
        .elements
        .push(WindowElement::TextField(Box::new(input)));
    append_control_button(
        section,
        &format!("{}-smaller", field.id()),
        "−",
        426.0,
        y,
        48.0,
        36.0,
    );
    append_control_button(
        section,
        &format!("{}-larger", field.id()),
        "+",
        480.0,
        y,
        48.0,
        36.0,
    );
}

fn settings_numeric_field_at(x: f64, y: f64, tab: SettingsTab) -> Option<SettingsNumericField> {
    if !(344.0..=418.0).contains(&x) {
        return None;
    }
    let rows = match tab {
        SettingsTab::Layout => &[
            (SettingsNumericField::DockMargin, 76.0),
            (SettingsNumericField::DockSpacing, 128.0),
            (SettingsNumericField::StatusStripGap, 180.0),
            (SettingsNumericField::DateTimeGap, 232.0),
            (SettingsNumericField::RunningAppsGap, 284.0),
            (SettingsNumericField::SystemTrayGap, 336.0),
        ][..],
        SettingsTab::AppTray => &[(SettingsNumericField::RunningAppsGap, 196.0)][..],
        SettingsTab::Systray => &[(SettingsNumericField::SystemTrayGap, 134.0)][..],
        SettingsTab::Time => &[
            (SettingsNumericField::DateTimeGap, 196.0),
            (SettingsNumericField::TimeOffsetX, 248.0),
            (SettingsNumericField::TimeOffsetY, 300.0),
        ][..],
        SettingsTab::Date => &[
            (SettingsNumericField::DateOffsetX, 134.0),
            (SettingsNumericField::DateOffsetY, 186.0),
        ][..],
        SettingsTab::User => &[
            (SettingsNumericField::AccountOffsetY, 186.0),
            (SettingsNumericField::AccountOffsetX, 238.0),
        ][..],
        _ => &[][..],
    };
    rows.iter()
        .find_map(|(field, top)| (y >= *top && y <= *top + 36.0).then_some(*field))
}

fn settings_window(
    config: &library::config::DockConfig,
    desktop_enabled: bool,
    message: Option<&str>,
    tab: SettingsTab,
    widget_settings: Option<&WidgetSettings>,
    numeric_edit: Option<&(SettingsNumericField, String)>,
) -> GuiWindow {
    use library::config::DockAnchor;

    let dimensions = WindowDimensions::new(560.0, 520.0);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("settings-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("settings-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    append_label_at(
        &mut section,
        "settings-title",
        "Dock settings",
        150.0,
        10.0,
        320.0,
        32.0,
    );
    for (index, candidate) in SettingsTab::ALL.into_iter().enumerate() {
        let label = if candidate == tab {
            format!("› {}", candidate.label())
        } else {
            candidate.label().to_owned()
        };
        append_control_button(
            &mut section,
            &format!("settings-tab-{}", candidate.slug()),
            &label,
            12.0,
            50.0 + index as f64 * 26.0,
            126.0,
            23.0,
        );
    }
    append_label_at(
        &mut section,
        "settings-page-title",
        format!("{} settings", tab.label()),
        150.0,
        48.0,
        330.0,
        26.0,
    );

    match tab {
        SettingsTab::Dock => {
            append_label_at(
                &mut section,
                "settings-anchor-title",
                "Dock position",
                154.0,
                78.0,
                250.0,
                22.0,
            );
            for (anchor, id, x, y, name) in [
                (
                    DockAnchor::Bottom,
                    "settings-anchor-bottom",
                    150.0,
                    106.0,
                    "Bottom",
                ),
                (DockAnchor::Top, "settings-anchor-top", 264.0, 106.0, "Top"),
                (
                    DockAnchor::Left,
                    "settings-anchor-left",
                    150.0,
                    146.0,
                    "Left",
                ),
                (
                    DockAnchor::Right,
                    "settings-anchor-right",
                    264.0,
                    146.0,
                    "Right",
                ),
            ] {
                let label = if config.anchor == anchor {
                    format!("✓ {name}")
                } else {
                    name.to_owned()
                };
                append_control_button(&mut section, id, &label, x, y, 104.0, 34.0);
            }
            append_control_button(
                &mut section,
                "settings-auto-hide",
                &format!("Auto-hide · {}", on_off(config.auto_hide_enabled)),
                150.0,
                190.0,
                378.0,
                36.0,
            );
            append_settings_adjustment_row(
                &mut section,
                "icon-size",
                "Dock icon size",
                &format!("{} px", config.icon_size),
                252.0,
            );
        }
        SettingsTab::Layout => {
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DockMargin,
                "Dock edge margin",
                config.margin,
                76.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DockSpacing,
                "Dock icon spacing",
                config.spacing as i32,
                128.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::StatusStripGap,
                "Status strip gap",
                config.dashed_block_gap_from_dock as i32,
                180.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DateTimeGap,
                "Time/date block gap",
                config.date_time_block_gap_from_dock as i32,
                232.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::RunningAppsGap,
                "Running-app grid gap",
                config.running_apps_block_gap_from_dock as i32,
                284.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::SystemTrayGap,
                "System tray gap",
                config.system_tray_gap_from_dock as i32,
                336.0,
                numeric_edit,
            );
        }
        SettingsTab::AppTray => {
            append_control_button(
                &mut section,
                "settings-app-tray-border",
                &format!(
                    "Running-app border · {}",
                    on_off(config.running_apps_block_border_enabled)
                ),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_settings_adjustment_row(
                &mut section,
                "app-tray-border-thickness",
                "Border thickness",
                &format!("{} px", config.running_apps_block_border_thickness),
                144.0,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::RunningAppsGap,
                "Grid gap from dock",
                config.running_apps_block_gap_from_dock as i32,
                196.0,
                numeric_edit,
            );
        }
        SettingsTab::Systray => {
            append_control_button(
                &mut section,
                "settings-status-icons",
                &format!("Status icon tray · {}", on_off(config.dashed_block_enabled)),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::SystemTrayGap,
                "Gap from dock",
                config.system_tray_gap_from_dock as i32,
                134.0,
                numeric_edit,
            );
        }
        SettingsTab::Time => {
            append_control_button(
                &mut section,
                "settings-date-time",
                &format!("Clock block · {}", on_off(config.date_time_block_enabled)),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_settings_adjustment_row(
                &mut section,
                "time-font-size",
                "Time font size",
                &format!("{} pt", config.date_time_block_time_font_size),
                144.0,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DateTimeGap,
                "Gap from dock",
                config.date_time_block_gap_from_dock as i32,
                196.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::TimeOffsetX,
                "Time horizontal offset",
                config.date_time_block_time_offset_x,
                248.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::TimeOffsetY,
                "Time vertical offset",
                config.date_time_block_time_offset_y_for_anchor(),
                300.0,
                numeric_edit,
            );
        }
        SettingsTab::Date => {
            append_settings_adjustment_row(
                &mut section,
                "date-font-size",
                "Date font size",
                &format!("{} pt", config.date_time_block_date_font_size),
                82.0,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DateOffsetX,
                "Date horizontal offset",
                config.date_time_block_date_offset_x,
                134.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::DateOffsetY,
                "Date vertical offset",
                config.date_time_block_date_offset_y,
                186.0,
                numeric_edit,
            );
        }
        SettingsTab::User => {
            append_control_button(
                &mut section,
                "settings-account-row",
                &format!(
                    "Username and account menu · {}",
                    on_off(config.date_time_block_account_enabled)
                ),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_settings_adjustment_row(
                &mut section,
                "account-font-size",
                "Username font size",
                &format!("{} px", config.date_time_block_account_font_size),
                134.0,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::AccountOffsetY,
                "Username vertical offset",
                config.date_time_block_account_offset_y_for_anchor(),
                186.0,
                numeric_edit,
            );
            append_settings_position_row(
                &mut section,
                SettingsNumericField::AccountOffsetX,
                "Username horizontal offset",
                config.date_time_block_account_offset_x,
                238.0,
                numeric_edit,
            );
        }
        SettingsTab::Desktop => {
            append_control_button(
                &mut section,
                "settings-desktop-enabled",
                &format!("Desktop grid · {}", on_off(desktop_enabled)),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_control_button(
                &mut section,
                "settings-desktop-grid-lines",
                &format!(
                    "Desktop grid lines · {}",
                    on_off(config.desktop_grid_lines_enabled)
                ),
                150.0,
                134.0,
                378.0,
                36.0,
            );
            append_control_button(
                &mut section,
                "settings-desktop-open",
                "Open Desktop Settings…",
                150.0,
                186.0,
                378.0,
                38.0,
            );
        }
        SettingsTab::Effects => {
            append_control_button(
                &mut section,
                "settings-click-animation",
                &format!("Click animation · {}", on_off(config.click_animation)),
                150.0,
                82.0,
                378.0,
                36.0,
            );
            append_control_button(
                &mut section,
                "settings-bounce-animation",
                &format!("Launch bounce · {}", on_off(config.bounce_animation)),
                150.0,
                134.0,
                378.0,
                36.0,
            );
        }
        widget_tab => append_widget_settings_page(
            &mut section,
            widget_tab,
            widget_settings.unwrap_or(&WidgetSettings::default()),
        ),
    }

    append_control_button(
        &mut section,
        "settings-apply",
        "Apply",
        250.0,
        454.0,
        150.0,
        42.0,
    );
    if let Some(message) = message {
        append_label_at(
            &mut section,
            "settings-message",
            message,
            150.0,
            492.0,
            350.0,
            20.0,
        );
    }
    append_status_close_button(&mut section, 560.0);
    window.sections.push(section);
    window
}

fn append_widget_settings_page(
    section: &mut WindowSection<WindowElement<String>>,
    tab: SettingsTab,
    settings: &WidgetSettings,
) {
    let mut row = 76.0;
    append_settings_adjustment_row(
        section,
        "widget-margin",
        "Panel margin",
        &format!("{} px", settings.panel_margin.unwrap_or(12)),
        row,
    );
    row += 52.0;
    if tab.supports_corner_radius() {
        append_settings_adjustment_row(
            section,
            "widget-corner-radius",
            "Corner radius",
            &format!(
                "{} px",
                settings.corner_radius.unwrap_or(12.0).round() as u32
            ),
            row,
        );
        row += 52.0;
    }
    if tab.supports_font_scale() {
        append_settings_adjustment_row(
            section,
            "widget-font-scale",
            "Text scale",
            &format!("{:.1}×", settings.font_scale.unwrap_or(1.0)),
            row,
        );
        row += 52.0;
    }
    match tab {
        SettingsTab::Network => {
            append_settings_adjustment_row(
                section,
                "network-width",
                "Panel width",
                &format!("{} px", settings.panel_width.unwrap_or(NETWORK_PANEL_WIDTH)),
                row,
            );
            row += 52.0;
            append_settings_adjustment_row(
                section,
                "network-height",
                "Panel height",
                &format!(
                    "{} px",
                    settings.panel_height.unwrap_or(NETWORK_PANEL_HEIGHT)
                ),
                row,
            );
            row += 52.0;
            append_settings_adjustment_row(
                section,
                "network-refresh",
                "Refresh interval",
                &format!("{} ms", settings.refresh_interval_ms.unwrap_or(1_000)),
                row,
            );
        }
        SettingsTab::Bluetooth | SettingsTab::Devices | SettingsTab::Notifications => {
            append_settings_adjustment_row(
                section,
                "widget-visible-items",
                "Visible items",
                &settings
                    .max_visible_items
                    .unwrap_or(MAX_VISIBLE_NOTIFICATIONS)
                    .clamp(1, MAX_VISIBLE_NOTIFICATIONS)
                    .to_string(),
                row,
            );
        }
        SettingsTab::Volume => {
            let volume = settings.mounted_volumes_widget.clone().unwrap_or_default();
            append_control_button(
                section,
                "settings-volume-close-button",
                &format!("Close button · {}", on_off(volume.close_button_enabled)),
                150.0,
                128.0,
                378.0,
                36.0,
            );
            append_control_button(
                section,
                "settings-volume-refresh-button",
                &format!("Refresh button · {}", on_off(volume.refresh_button_enabled)),
                150.0,
                178.0,
                378.0,
                36.0,
            );
            append_settings_adjustment_row(
                section,
                "volume-refresh-interval",
                "Refresh interval",
                &format!("{} ms", volume.refresh_interval_ms),
                228.0,
            );
        }
        SettingsTab::Monitor => append_settings_adjustment_row(
            section,
            "monitor-refresh",
            "Refresh interval",
            &format!("{} ms", settings.refresh_interval_ms.unwrap_or(1_000)),
            row,
        ),
        _ => {}
    }
}

fn on_off(enabled: bool) -> &'static str {
    if enabled {
        "On"
    } else {
        "Off"
    }
}

fn apply_settings_colors(commands: &mut [wgpu_api::DrawCommand]) {
    for command in commands {
        let (content, color) = match command {
            wgpu_api::DrawCommand::Text { content, color, .. }
            | wgpu_api::DrawCommand::TextWithFont { content, color, .. } => (content, color),
            _ => continue,
        };
        let replacement = match content.as_str() {
            "Settings" | "Dock position" => Some(wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0)),
            "Apply" | "Saved; restarting Dock" => {
                Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0))
            }
            text if text.starts_with("✓ ") => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            text if text.starts_with("Could not save") || text.starts_with("Saved, but") => {
                Some(wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0))
            }
            text if text.ends_with("On") => Some(wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0)),
            _ => None,
        };
        if let Some(replacement) = replacement {
            *color = replacement;
        }
    }
}

fn audio_slider_target_at(snapshot: &AudioSnapshot, y: f64) -> Option<AudioSliderTarget> {
    if (86.0..=102.0).contains(&y) {
        return snapshot.default_output.map(|_| AudioSliderTarget::Output);
    }
    if (146.0..=162.0).contains(&y) {
        return snapshot.default_input.map(|_| AudioSliderTarget::Input);
    }
    (0..snapshot.streams.len().min(MAX_VISIBLE_AUDIO_STREAMS))
        .find(|index| (220.0 + *index as f64 * 43.0..=231.0 + *index as f64 * 43.0).contains(&y))
        .map(|index| AudioSliderTarget::Stream(snapshot.streams[index].id))
}

fn audio_slider_action(snapshot: &AudioSnapshot, x: f64, y: f64) -> Option<AudioAction> {
    let target = audio_slider_target_at(snapshot, y)?;
    let slider_position = ((x - 20.0) / 270.0).clamp(0.0, 1.0) as f32;
    match target {
        AudioSliderTarget::Output => {
            snapshot
                .default_output
                .map(|node_id| AudioAction::SetOutputVolume {
                    node_id,
                    volume: slider_position * MAX_OUTPUT_VOLUME,
                })
        }
        AudioSliderTarget::Input => {
            snapshot
                .default_input
                .map(|node_id| AudioAction::SetInputVolume {
                    node_id,
                    volume: slider_position,
                })
        }
        AudioSliderTarget::Stream(node_id) => Some(AudioAction::SetStreamVolume {
            node_id,
            volume: slider_position * MAX_STREAM_VOLUME,
        }),
    }
}

fn audio_action_at(snapshot: &AudioSnapshot, x: f64, y: f64) -> Option<AudioAction> {
    if (78.0..=110.0).contains(&y) && (298.0..=368.0).contains(&x) {
        return snapshot
            .default_output
            .map(|node_id| AudioAction::SetOutputMute {
                node_id,
                muted: !snapshot.output_muted,
            });
    }
    if (138.0..=170.0).contains(&y) && (298.0..=368.0).contains(&x) {
        return snapshot
            .default_input
            .map(|node_id| AudioAction::SetInputMute {
                node_id,
                muted: !snapshot.input_muted,
            });
    }
    for (index, stream) in snapshot
        .streams
        .iter()
        .take(MAX_VISIBLE_AUDIO_STREAMS)
        .enumerate()
    {
        let row_y = 198.0 + index as f64 * 43.0;
        if (row_y..=row_y + 31.0).contains(&y) && (298.0..=368.0).contains(&x) {
            return Some(AudioAction::SetStreamMute {
                node_id: stream.id,
                muted: !stream.muted,
            });
        }
    }
    if (337.0..=367.0).contains(&y) && (20.0..=362.0).contains(&x) {
        return Some(AudioAction::LaunchMixer);
    }
    audio_slider_action(snapshot, x, y)
}

fn bluetooth_action_at(snapshot: &BluetoothSnapshot, x: f64, y: f64) -> Option<BluetoothAction> {
    if (70.0..=100.0).contains(&y) && (16.0..=180.0).contains(&x) {
        return Some(BluetoothAction::SetPowered(!snapshot.powered));
    }
    if (70.0..=100.0).contains(&y) && (194.0..=364.0).contains(&x) {
        if snapshot.discovering && !snapshot.discovery_owned {
            return None;
        }
        return Some(BluetoothAction::SetDiscovering(!snapshot.discovery_owned));
    }
    if (137.0..=327.0).contains(&y) && (276.0..=364.0).contains(&x) {
        let index = ((y - 137.0) / 38.0) as usize;
        let device = snapshot.devices.get(index)?;
        return Some(if device.connected {
            BluetoothAction::Disconnect(device.path.clone())
        } else if device.paired {
            BluetoothAction::Connect(device.path.clone())
        } else {
            BluetoothAction::Pair(device.path.clone())
        });
    }
    None
}

fn format_ping_latency(ping_latency_micros: Option<u64>) -> String {
    match ping_latency_micros {
        Some(0) => "<1 ms".to_owned(),
        Some(microseconds) => format!("{:.1} ms", microseconds as f64 / 1000.0),
        None => "N/A".to_owned(),
    }
}

fn format_rate(bytes_per_second: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes_per_second >= 100 * GIB {
        format!("{:.0} GiB/s", bytes_per_second as f64 / GIB as f64)
    } else if bytes_per_second >= GIB {
        format!("{:.1} GiB/s", bytes_per_second as f64 / GIB as f64)
    } else if bytes_per_second >= 100 * MIB {
        format!("{:.0} MiB/s", bytes_per_second as f64 / MIB as f64)
    } else if bytes_per_second >= MIB {
        format!("{:.1} MiB/s", bytes_per_second as f64 / MIB as f64)
    } else if bytes_per_second >= KIB {
        format!("{:.0} KiB/s", bytes_per_second as f64 / KIB as f64)
    } else {
        format!("{bytes_per_second} B/s")
    }
}

fn status_theme() -> GuiTheme {
    GuiTheme {
        window: wgpu_api::Color::rgba(0.055, 0.067, 0.086, 0.0),
        surface: wgpu_api::Color::rgba(0.105, 0.13, 0.17, 0.0),
        text: wgpu_api::Color::rgba(0.91, 0.94, 0.98, 1.0),
        muted_text: wgpu_api::Color::rgba(0.67, 0.73, 0.80, 1.0),
        accent: wgpu_api::Color::rgba(0.32, 0.72, 0.98, 1.0),
        highlight: wgpu_api::Color::rgba(0.18, 0.25, 0.33, 1.0),
        selected: wgpu_api::Color::rgba(0.12, 0.20, 0.28, 1.0),
        border: wgpu_api::Color::rgba(0.20, 0.25, 0.32, 0.78),
        ..GuiTheme::default()
    }
}

fn status_close_button_rect(panel_width: f64) -> (f64, f64, f64, f64) {
    if panel_width < 200.0 {
        (panel_width - 30.0, 4.0, 22.0, 22.0)
    } else {
        (
            panel_width - 48.0,
            10.0,
            STATUS_CLOSE_BUTTON_SIZE as f64,
            STATUS_CLOSE_BUTTON_SIZE as f64,
        )
    }
}

fn status_close_button_at(
    kind: StatusWidgetKind,
    settings: &WidgetSettings,
    position: (f64, f64),
) -> bool {
    let dimensions = kind.dimensions(settings);
    let (x, y, width, height) = status_close_button_rect(dimensions.width);
    (x..x + width).contains(&position.0) && (y..y + height).contains(&position.1)
}

fn append_status_close_button(
    section: &mut WindowSection<WindowElement<String>>,
    panel_width: f64,
) {
    let (x, y, width, height) = status_close_button_rect(panel_width);
    section.elements.push(WindowElement::Image(Image::new(
        STATUS_CLOSE_BUTTON_ID,
        "Close widget",
        Point::new(x, y),
        WindowDimensions::new(width, height),
        STATUS_CLOSE_TEXTURE,
    )));
}

fn status_close_button_pixels() -> Vec<u8> {
    let size = STATUS_CLOSE_BUTTON_SIZE;
    let mut pixels = vec![0; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let edge = x == 0 || y == 0 || x + 1 == size || y + 1 == size;
            let color = if edge {
                [51, 64, 82, 255]
            } else {
                [122, 33, 41, 255]
            };
            let offset = ((y * size + x) * 4) as usize;
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
    pixels
}

fn panel_background_pixels(width: u32, height: u32, corner_radius: f64) -> Vec<u8> {
    let mut pixels = vec![0; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let coverage = rounded_rect_coverage(
                x as f64 + 0.5,
                y as f64 + 0.5,
                width as f64,
                height as f64,
                corner_radius,
            );
            let offset = ((y * width + x) * 4) as usize;
            pixels[offset..offset + 3].copy_from_slice(&[14, 17, 22]);
            pixels[offset + 3] = (248.0 * coverage).round() as u8;
        }
    }
    pixels
}

fn rounded_rect_coverage(x: f64, y: f64, width: f64, height: f64, radius: f64) -> f64 {
    let half_width = width * 0.5;
    let half_height = height * 0.5;
    let radius = radius.clamp(0.0, half_width.min(half_height));
    let qx = (x - half_width).abs() - (half_width - radius);
    let qy = (y - half_height).abs() - (half_height - radius);
    let outside_x = qx.max(0.0);
    let outside_y = qy.max(0.0);
    let distance = outside_x.hypot(outside_y) + qx.max(qy).min(0.0) - radius;
    (0.5 - distance).clamp(0.0, 1.0)
}

struct KeyboardMonitor {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl KeyboardMonitor {
    fn spawn(
        sender: SyncSender<Option<String>>,
        notify_fd: Arc<OwnedFd>,
        helper: String,
        helper_args: Vec<String>,
        parent_updates: bool,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("keyboard-layout-monitor".to_owned())
            .spawn(move || {
                if parent_updates {
                    keyboard_parent_updates_loop(sender, notify_fd, worker_stop);
                } else {
                    keyboard_monitor_loop(sender, notify_fd, worker_stop, helper, helper_args);
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for KeyboardMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
        }
    }
}

fn keyboard_parent_updates_loop(
    sender: SyncSender<Option<String>>,
    notify_fd: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
) {
    let mut pending = Vec::new();
    let mut chunk = [0_u8; 128];
    let mut last_layout = None;
    while !stop.load(Ordering::Acquire) {
        let mut descriptor = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, EVENT_POLL_TIMEOUT_MS) };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if result == 0 {
            continue;
        }
        if descriptor.revents & libc::POLLIN != 0 {
            let length =
                unsafe { libc::read(libc::STDIN_FILENO, chunk.as_mut_ptr().cast(), chunk.len()) };
            if length <= 0 {
                break;
            }
            pending.extend_from_slice(&chunk[..length as usize]);
            while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                let line = String::from_utf8_lossy(&pending[..newline]).into_owned();
                pending.drain(..=newline);
                let Some(layout) = normalize_layout_label(&line) else {
                    continue;
                };
                if last_layout.as_ref() == Some(&layout) {
                    continue;
                }
                if !send_keyboard_update(&sender, &notify_fd, Some(layout.clone())) {
                    return;
                }
                last_layout = Some(layout);
            }
            if pending.len() > 4096 {
                pending.clear();
            }
        }
        if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
    }
}

fn keyboard_monitor_loop(
    sender: SyncSender<Option<String>>,
    notify_fd: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
    helper: String,
    helper_args: Vec<String>,
) {
    let mut child = match Command::new(helper)
        .args(helper_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            send_keyboard_update(&sender, &notify_fd, None);
            return;
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        terminate_child(&mut child);
        send_keyboard_update(&sender, &notify_fd, None);
        return;
    };

    let mut pending = Vec::new();
    let mut chunk = [0_u8; 512];
    let mut last_layout = None;
    let mut helper_failed = false;
    while !stop.load(Ordering::Acquire) {
        let mut descriptor = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, EVENT_POLL_TIMEOUT_MS) };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            helper_failed = true;
            break;
        }
        if result == 0 {
            if child.try_wait().ok().flatten().is_some() {
                helper_failed = true;
                break;
            }
            continue;
        }
        if descriptor.revents & libc::POLLIN != 0 {
            match stdout.read(&mut chunk) {
                Ok(0) => {
                    helper_failed = true;
                    break;
                }
                Ok(length) => {
                    pending.extend_from_slice(&chunk[..length]);
                    while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                        let line = String::from_utf8_lossy(&pending[..newline]).into_owned();
                        pending.drain(..=newline);
                        if let Some(layout) = normalize_layout_label(&line) {
                            if last_layout.as_ref() == Some(&layout) {
                                continue;
                            }
                            if !send_keyboard_update(&sender, &notify_fd, Some(layout.clone())) {
                                terminate_child(&mut child);
                                return;
                            }
                            last_layout = Some(layout);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    helper_failed = true;
                    break;
                }
            }
        }
        if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            helper_failed = true;
            break;
        }
    }

    terminate_child(&mut child);
    if (helper_failed || stop.load(Ordering::Acquire)) && last_layout.is_some() {
        send_keyboard_update(&sender, &notify_fd, None);
    }
}

fn send_keyboard_update(
    sender: &SyncSender<Option<String>>,
    notify_fd: &OwnedFd,
    layout: Option<String>,
) -> bool {
    if sender.send(layout).is_err() {
        return false;
    }
    signal_eventfd(notify_fd);
    true
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn normalize_layout_label(label: &str) -> Option<String> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    if let Some((_, suffix)) = label.rsplit_once('(') {
        let code = suffix
            .trim_end_matches(')')
            .split(|character: char| !character.is_ascii_alphanumeric())
            .find(|part| !part.is_empty())?;
        if let Some(code) = known_layout_code(code) {
            return Some(code.to_owned());
        }
    }
    let first = label
        .split(|character: char| !character.is_ascii_alphanumeric())
        .find(|part| !part.is_empty())?;
    let code = known_layout_code(first)
        .map(str::to_owned)
        .unwrap_or_else(|| first.chars().take(3).collect());
    Some(code.to_ascii_uppercase())
}

fn known_layout_code(value: &str) -> Option<&'static str> {
    match value.to_ascii_lowercase().as_str() {
        "english" => Some("EN"),
        "us" => Some("US"),
        "gb" | "uk" => Some("GB"),
        "bulgarian" | "bg" => Some("BG"),
        "german" | "de" => Some("DE"),
        "french" | "fr" => Some("FR"),
        "russian" | "ru" => Some("RU"),
        "spanish" | "es" => Some("ES"),
        "italian" | "it" => Some("IT"),
        "ua" => Some("UA"),
        "pl" => Some("PL"),
        "tr" => Some("TR"),
        _ => None,
    }
}

fn create_eventfd() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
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

fn drain_eventfd(fd: &OwnedFd) {
    let mut value = 0_u64;
    unsafe {
        libc::read(
            fd.as_raw_fd(),
            (&mut value as *mut u64).cast(),
            std::mem::size_of::<u64>(),
        );
    }
}

impl RegistryHandler<Self> for StatusWidget {
    fn new_global(
        _state: &mut Self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _name: u32,
        _interface: &str,
        _version: u32,
    ) {
    }

    fn remove_global(
        _state: &mut Self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _name: u32,
        _interface: &str,
    ) {
    }
}

impl ProvidesRegistryState for StatusWidget {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    smithay_client_toolkit::registry_handlers!(OutputState);
}

impl CompositorHandler for StatusWidget {
    fn scale_factor_changed(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wayland_client::protocol::wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wayland_client::protocol::wl_surface::WlSurface,
        _new_transform: Transform,
    ) {
    }

    fn frame(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wayland_client::protocol::wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wayland_client::protocol::wl_surface::WlSurface,
        _output: &WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wayland_client::protocol::wl_surface::WlSurface,
        _output: &WlOutput,
    ) {
    }
}

impl OutputHandler for StatusWidget {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _connection: &Connection, _qh: &QueueHandle<Self>, _output: WlOutput) {
    }

    fn update_output(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _output: WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        output: WlOutput,
    ) {
        if self.output_id.as_ref() == Some(&output.id()) {
            self.closed = true;
        }
    }
}

impl SeatHandler for StatusWidget {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _connection: &Connection, _qh: &QueueHandle<Self>, _seat: WlSeat) {}

    fn remove_seat(&mut self, _connection: &Connection, _qh: &QueueHandle<Self>, _seat: WlSeat) {}

    fn new_capability(
        &mut self,
        _connection: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            let _ = self.seat_state.get_pointer(qh, &seat);
        } else if capability == Capability::Keyboard
            && matches!(self.kind, StatusWidgetKind::Settings)
        {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(error) => tracing::warn!(%error, "Could not enable Settings keyboard input"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: WlSeat,
        capability: Capability,
    ) {
        self.audio_dragging = false;
        if capability == Capability::Keyboard {
            self.keyboard = None;
            self.settings_keyboard_focused = false;
        }
    }
}

impl KeyboardHandler for StatusWidget {
    fn enter(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &WlKeyboard,
        surface: &wayland_client::protocol::wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        if self
            .layer_surface
            .as_ref()
            .is_some_and(|layer| layer.wl_surface().id() == surface.id())
        {
            self.settings_keyboard_focused = self.settings_numeric_edit.is_some();
            self.redraw_pending = true;
        }
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &WlKeyboard,
        surface: &wayland_client::protocol::wl_surface::WlSurface,
        _serial: u32,
    ) {
        if self
            .layer_surface
            .as_ref()
            .is_some_and(|layer| layer.wl_surface().id() == surface.id())
        {
            self.settings_keyboard_focused = false;
            self.redraw_pending = true;
        }
    }

    fn press_key(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.handle_settings_key(event);
    }

    fn repeat_key(
        &mut self,
        connection: &Connection,
        qh: &QueueHandle<Self>,
        keyboard: &WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.press_key(connection, qh, keyboard, serial, event);
    }

    fn release_key(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &WlKeyboard,
        _serial: u32,
        _modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
    }
}

impl PointerHandler for StatusWidget {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wayland_client::protocol::wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let Some(surface_id) = self
            .layer_surface
            .as_ref()
            .map(|layer| layer.wl_surface().id())
        else {
            return;
        };
        let drag_frame_origin = self.window_position;
        let last_settings_motion = matches!(self.kind, StatusWidgetKind::Settings)
            .then(|| {
                events.iter().rposition(|event| {
                    event.surface.id() == surface_id
                        && matches!(&event.kind, PointerEventKind::Motion { .. })
                })
            })
            .flatten();

        for (event_index, event) in events.iter().enumerate() {
            let event_on_surface = event.surface.id() == surface_id;
            if matches!(
                &event.kind,
                PointerEventKind::Release {
                    button: BUTTON_LEFT,
                    ..
                }
            ) {
                let close_was_pressed = std::mem::replace(&mut self.pressed_close, false);
                self.audio_dragging = false;
                self.settings_drag_offset = None;
                if close_was_pressed {
                    self.redraw_pending = true;
                    if event_on_surface && self.close_button_at(event.position.0, event.position.1)
                    {
                        self.closed = true;
                    }
                }
                continue;
            }
            if matches!(&event.kind, PointerEventKind::Leave { .. }) {
                self.audio_dragging = false;
                if std::mem::replace(&mut self.pressed_close, false) {
                    self.redraw_pending = true;
                }
                continue;
            }
            if !event_on_surface {
                continue;
            }
            match &event.kind {
                PointerEventKind::Press {
                    button: BUTTON_LEFT,
                    ..
                } => {
                    if self.close_button_at(event.position.0, event.position.1) {
                        self.pressed_close = true;
                        self.audio_dragging = false;
                        self.redraw_pending = true;
                    } else {
                        self.pressed_close = false;
                        self.handle_pointer_press(event.position.0, event.position.1);
                    }
                }
                PointerEventKind::Motion { .. }
                    if should_apply_settings_motion(
                        matches!(self.kind, StatusWidgetKind::Settings),
                        last_settings_motion,
                        event_index,
                    ) =>
                {
                    self.handle_pointer_motion(
                        event.position.0,
                        event.position.1,
                        drag_frame_origin,
                    )
                }
                _ => {}
            }
        }
    }
}

impl LayerShellHandler for StatusWidget {
    fn configure(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        self.configured = true;
        self.redraw_pending = true;
    }

    fn closed(&mut self, _connection: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.closed = true;
    }
}

impl DmabufHandler for StatusWidget {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_feedback(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _proxy: &wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        _feedback: DmabufFeedback,
    ) {
    }

    fn created(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _params: &wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _buffer: WlBuffer,
    ) {
    }

    fn failed(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _params: &wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    ) {
    }

    fn released(&mut self, _connection: &Connection, _qh: &QueueHandle<Self>, buffer: &WlBuffer) {
        self.in_flight.remove(&buffer.id());
        buffer.destroy();
    }
}

smithay_client_toolkit::delegate_registry!(StatusWidget);
smithay_client_toolkit::delegate_compositor!(StatusWidget);
smithay_client_toolkit::delegate_layer!(StatusWidget);
smithay_client_toolkit::delegate_output!(StatusWidget);
smithay_client_toolkit::delegate_seat!(StatusWidget);
smithay_client_toolkit::delegate_keyboard!(StatusWidget);
smithay_client_toolkit::delegate_pointer!(StatusWidget);
smithay_client_toolkit::delegate_dmabuf!(StatusWidget);

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        apply_audio_action_to_snapshot, apply_audio_colors, apply_bluetooth_colors,
        apply_keyboard_colors, apply_named_font, apply_network_colors, audio_action_at,
        audio_output_icon_texture_key, audio_slider_action, audio_widget_icon_path, audio_window,
        bluetooth_action_at, bluetooth_window, connected_device_icon_asset_path,
        connected_devices_window, desktop_settings_action_at, desktop_settings_window,
        format_ping_latency, format_rate, is_waiting_for_audio_snapshot, keyboard_flag_asset_code,
        keyboard_flag_asset_for_layout, keyboard_flag_index_at, keyboard_flag_svg_path,
        keyboard_group_toggle_keys, keyboard_group_toggle_steps, keyboard_window, network_window,
        normalize_layout_label, notification_action_at, notifications_window,
        parse_keyboard_layout_list, rasterize_audio_widget_icon, settings_action_at,
        settings_drag_handle_at, settings_drag_position, settings_window,
        should_apply_settings_motion, status_close_button_at, widget_font_data,
        ydotool_keyboard_toggle_args, DesktopSettingsAction, NotificationWidgetAction,
        SettingsAction, SettingsNumericField, SettingsTab, StatusWidgetKind, WidgetSettings,
        AUDIO_INPUT_MICROPHONE_ICON, AUDIO_MUTED_MICROPHONE_ICON, AUDIO_MUTED_SPEAKER_ICON,
        AUDIO_OUTPUT_SPEAKERS_ICON, AUDIO_WIDGET_ICON_ASSETS, AUDIO_WIDGET_ICON_SIZE,
        CONNECTED_DEVICE_ICON_ASSETS, MAX_OUTPUT_VOLUME, STATUS_CLOSE_BUTTON_ID,
        WIDGET_FONT_FAMILY,
    };
    use library::app::network::{NetworkFaults, NetworkSnapshot};
    use library::gui::WindowElement;
    use library::models::{
        AudioAction, AudioDevice, AudioSnapshot, AudioStream, BluetoothAction, BluetoothDevice,
        BluetoothSnapshot,
    };
    use library::services::connected_devices::{ConnectedDevice, ConnectedDeviceKind};
    use library::services::notifications::{
        NotificationKind, NotificationRecord, NotificationSnapshot,
    };

    #[test]
    fn settings_controls_have_distinct_actions_and_panel_rows() {
        use library::config::{DockAnchor, DockConfig};

        let config = DockConfig::default();
        let window = settings_window(
            &config,
            true,
            Some("Saved, but restart Dock to apply"),
            SettingsTab::Dock,
            None,
            None,
        );
        assert_eq!(window.dimensions.width, 560.0);
        assert_eq!(window.dimensions.height, 520.0);
        assert!(settings_drag_handle_at(200.0, 20.0));
        assert!(!settings_drag_handle_at(200.0, 48.0));
        assert!(!settings_drag_handle_at(520.0, 20.0));
        let elements = &window.sections[0].elements;
        for id in [
            "settings-title",
            "settings-page-title",
            "settings-tab-dock",
            "settings-tab-systray",
            "settings-tab-notifications",
            "settings-anchor-title",
            "settings-auto-hide",
            "settings-icon-size-value",
            "settings-icon-size-smaller",
            "settings-icon-size-larger",
            "settings-apply",
            "settings-message",
            STATUS_CLOSE_BUTTON_ID,
        ] {
            assert!(
                elements.iter().any(|element| match element {
                    WindowElement::Label(label) => label.id == id,
                    WindowElement::Button(button) => button.id == id,
                    WindowElement::Image(image) => image.id == id,
                    _ => false,
                }),
                "missing Settings control {id}"
            );
        }

        assert_eq!(
            settings_action_at(170.0, 110.0, SettingsTab::Dock),
            Some(SettingsAction::SetAnchor(DockAnchor::Bottom))
        );
        assert_eq!(
            settings_action_at(280.0, 110.0, SettingsTab::Dock),
            Some(SettingsAction::SetAnchor(DockAnchor::Top))
        );
        assert_eq!(
            settings_action_at(170.0, 150.0, SettingsTab::Dock),
            Some(SettingsAction::SetAnchor(DockAnchor::Left))
        );
        assert_eq!(
            settings_action_at(280.0, 150.0, SettingsTab::Dock),
            Some(SettingsAction::SetAnchor(DockAnchor::Right))
        );
        assert_eq!(
            settings_action_at(200.0, 200.0, SettingsTab::Dock),
            Some(SettingsAction::ToggleAutoHide)
        );
        assert_eq!(
            settings_action_at(200.0, 100.0, SettingsTab::Desktop),
            Some(SettingsAction::ToggleDesktop)
        );
        assert_eq!(
            settings_action_at(200.0, 150.0, SettingsTab::Desktop),
            Some(SettingsAction::ToggleDesktopGridLines)
        );
        assert_eq!(
            settings_action_at(200.0, 200.0, SettingsTab::Desktop),
            Some(SettingsAction::OpenDesktopSettings)
        );
        assert_eq!(
            settings_action_at(450.0, 260.0, SettingsTab::Dock),
            Some(SettingsAction::DecreaseIconSize)
        );
        assert_eq!(
            settings_action_at(500.0, 260.0, SettingsTab::Dock),
            Some(SettingsAction::IncreaseIconSize)
        );
        assert_eq!(
            settings_action_at(300.0, 470.0, SettingsTab::Dock),
            Some(SettingsAction::Apply)
        );
        assert_eq!(settings_action_at(10.0, 470.0, SettingsTab::Dock), None);
        assert_eq!(
            settings_action_at(500.0, 90.0, SettingsTab::Layout),
            Some(SettingsAction::IncreaseDockMargin)
        );
        assert_eq!(
            settings_action_at(450.0, 142.0, SettingsTab::Layout),
            Some(SettingsAction::DecreaseDockSpacing)
        );
        assert_eq!(
            settings_action_at(500.0, 194.0, SettingsTab::Layout),
            Some(SettingsAction::IncreaseStatusStripGap)
        );
        assert_eq!(
            settings_action_at(450.0, 246.0, SettingsTab::Layout),
            Some(SettingsAction::DecreaseDateTimeGap)
        );
        assert_eq!(
            settings_action_at(200.0, 100.0, SettingsTab::User),
            Some(SettingsAction::ToggleAccountRow)
        );
        assert_eq!(
            settings_action_at(500.0, 148.0, SettingsTab::User),
            Some(SettingsAction::IncreaseAccountFontSize)
        );
        assert_eq!(
            settings_action_at(450.0, 200.0, SettingsTab::User),
            Some(SettingsAction::DecreaseAccountOffsetY)
        );
        assert_eq!(
            settings_action_at(500.0, 252.0, SettingsTab::User),
            Some(SettingsAction::IncreaseAccountOffsetX)
        );
        for (index, tab) in SettingsTab::ALL.into_iter().enumerate() {
            assert_eq!(
                settings_action_at(20.0, 55.0 + index as f64 * 26.0, SettingsTab::Dock),
                Some(SettingsAction::SelectTab(tab)),
                "tab {} should be selectable",
                tab.label()
            );
        }
        assert_eq!(
            settings_action_at(500.0, 80.0, SettingsTab::Network),
            Some(SettingsAction::IncreaseWidgetMargin)
        );
        assert_eq!(
            settings_action_at(500.0, 240.0, SettingsTab::Network),
            Some(SettingsAction::IncreaseNetworkWidth)
        );
        assert_eq!(
            settings_action_at(500.0, 240.0, SettingsTab::Notifications),
            Some(SettingsAction::IncreaseWidgetVisibleItems)
        );

        let widget_settings = WidgetSettings {
            panel_width: Some(200),
            panel_height: Some(240),
            panel_margin: Some(16),
            corner_radius: Some(14.0),
            font_scale: Some(1.1),
            refresh_interval_ms: Some(1_500),
            ..WidgetSettings::default()
        };
        let network_window = settings_window(
            &config,
            true,
            None,
            SettingsTab::Network,
            Some(&widget_settings),
            None,
        );
        let network_elements = &network_window.sections[0].elements;
        for id in [
            "settings-network-width-value",
            "settings-network-height-value",
            "settings-network-refresh-value",
            "settings-widget-corner-radius-value",
            "settings-widget-font-scale-value",
        ] {
            assert!(
                network_elements.iter().any(|element| match element {
                    WindowElement::Label(label) => label.id == id,
                    _ => false,
                }),
                "missing widget setting {id}"
            );
        }

        let desktop_window =
            settings_window(&config, false, None, SettingsTab::Desktop, None, None);
        assert!(desktop_window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Button(button)
                if button.id == "settings-desktop-enabled"
                    && button.label == "Desktop grid · Off")
        }));

        let layout_window = settings_window(&config, false, None, SettingsTab::Layout, None, None);
        let layout_elements = &layout_window.sections[0].elements;
        for id in [
            "settings-position-dock-margin",
            "settings-position-dock-spacing",
            "settings-position-status-strip-gap",
            "settings-position-date-time-gap",
            "settings-position-running-apps-gap",
            "settings-position-system-tray-gap",
        ] {
            assert!(layout_elements.iter().any(|element| {
                matches!(element, WindowElement::TextField(field) if field.id == id)
            }));
        }

        let user_window = settings_window(&config, false, None, SettingsTab::User, None, None);
        let user_elements = &user_window.sections[0].elements;
        assert!(user_elements.iter().any(|element| {
            matches!(element, WindowElement::Button(button)
                if button.id == "settings-account-row")
        }));
        assert!(user_elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label)
                if label.id == "settings-account-font-size-value")
        }));
        assert!(user_elements.iter().any(|element| {
            matches!(element, WindowElement::TextField(field)
                if field.id == "settings-position-account-offset-y"
                    && field.value
                        == config.date_time_block_account_offset_y_for_anchor().to_string())
        }));
        assert!(user_elements.iter().any(|element| {
            matches!(element, WindowElement::TextField(field)
                if field.id == "settings-position-account-offset-x"
                    && field.value == config.date_time_block_account_offset_x.to_string())
        }));
        let time_window = settings_window(&config, false, None, SettingsTab::Time, None, None);
        let time_elements = &time_window.sections[0].elements;
        for id in [
            "settings-position-time-offset-x",
            "settings-position-time-offset-y",
        ] {
            assert!(time_elements.iter().any(|element| {
                matches!(element, WindowElement::TextField(field) if field.id == id)
            }));
        }
        let date_window = settings_window(&config, false, None, SettingsTab::Date, None, None);
        let date_elements = &date_window.sections[0].elements;
        for id in [
            "settings-position-date-offset-x",
            "settings-position-date-offset-y",
        ] {
            assert!(date_elements.iter().any(|element| {
                matches!(element, WindowElement::TextField(field) if field.id == id)
            }));
        }
        assert_eq!(
            super::settings_numeric_field_at(360.0, 200.0, SettingsTab::User),
            Some(super::SettingsNumericField::AccountOffsetY)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 252.0, SettingsTab::User),
            Some(super::SettingsNumericField::AccountOffsetX)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 180.0, SettingsTab::User),
            None
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 200.0, SettingsTab::AppTray),
            Some(super::SettingsNumericField::RunningAppsGap)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 140.0, SettingsTab::Systray),
            Some(super::SettingsNumericField::SystemTrayGap)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 200.0, SettingsTab::Time),
            Some(super::SettingsNumericField::DateTimeGap)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 252.0, SettingsTab::Time),
            Some(super::SettingsNumericField::TimeOffsetX)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 304.0, SettingsTab::Time),
            Some(super::SettingsNumericField::TimeOffsetY)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 138.0, SettingsTab::Date),
            Some(super::SettingsNumericField::DateOffsetX)
        );
        assert_eq!(
            super::settings_numeric_field_at(360.0, 190.0, SettingsTab::Date),
            Some(super::SettingsNumericField::DateOffsetY)
        );
        assert_eq!(
            settings_action_at(500.0, 252.0, SettingsTab::Time),
            Some(SettingsAction::AdjustPosition(
                SettingsNumericField::TimeOffsetX,
                true
            ))
        );
        assert_eq!(
            settings_action_at(500.0, 200.0, SettingsTab::AppTray),
            Some(SettingsAction::IncreaseRunningAppsGap)
        );
        assert_eq!(
            settings_action_at(440.0, 140.0, SettingsTab::Systray),
            Some(SettingsAction::DecreaseSystemTrayGap)
        );
    }

    #[test]
    fn settings_drag_position_preserves_grab_offset_and_stays_on_output() {
        assert!(!should_apply_settings_motion(true, Some(1), 0));
        assert!(should_apply_settings_motion(true, Some(1), 1));
        assert!(should_apply_settings_motion(false, None, 0));
        assert_eq!(
            settings_drag_position(
                (100, 100),
                (20.0, 18.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (100, 100)
        );
        assert_eq!(
            settings_drag_position(
                (100, 100),
                (40.0, 28.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (120, 110)
        );
        assert_eq!(
            settings_drag_position(
                (100, 100),
                (50.0, 28.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (130, 110),
            "motions in one pointer frame must be computed from the same pre-frame origin"
        );
        assert_eq!(
            settings_drag_position(
                (120, 110),
                (20.0, 18.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (120, 110),
            "a pointer position relative to the moved window must not snap it back"
        );
        assert_eq!(
            settings_drag_position(
                (120, 110),
                (25.0, 18.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (125, 110),
            "movement after repositioning must continue from the current origin"
        );
        assert_eq!(
            settings_drag_position(
                (120, 110),
                (f64::NAN, 18.0),
                (20.0, 18.0),
                (1920, 1080),
                (560, 520),
            ),
            (120, 110),
            "invalid surface coordinates must not send the window to an output edge"
        );
        assert_eq!(
            settings_drag_position(
                (1350, 550),
                (30.0, 20.0),
                (20.0, 10.0),
                (1920, 1080),
                (560, 520),
            ),
            (1360, 560)
        );
    }

    #[test]
    fn desktop_settings_controls_follow_shared_widget_theme_and_actions() {
        let config = library::desktop_config::DesktopConfig::default();
        let window = desktop_settings_window(&config, None);
        assert_eq!(window.dimensions.width, 420.0);
        assert_eq!(window.dimensions.height, 440.0);
        let elements = &window.sections[0].elements;
        for id in [
            "desktop-settings-title",
            "desktop-settings-wallpaper-path",
            "desktop-settings-choose-wallpaper",
            "desktop-settings-clear-wallpaper",
            "desktop-settings-icon-size",
            "desktop-settings-columns",
            "desktop-settings-rows",
            "desktop-settings-show-trash",
            "desktop-settings-apply",
            STATUS_CLOSE_BUTTON_ID,
        ] {
            assert!(
                elements.iter().any(|element| match element {
                    WindowElement::Label(label) => label.id == id,
                    WindowElement::Button(button) => button.id == id,
                    WindowElement::Image(image) => image.id == id,
                    _ => false,
                }),
                "missing desktop settings control {id}"
            );
        }
        assert_eq!(
            desktop_settings_action_at(35.0, 80.0),
            Some(DesktopSettingsAction::ChooseWallpaper)
        );
        assert_eq!(
            desktop_settings_action_at(320.0, 148.0),
            Some(DesktopSettingsAction::DecreaseIconSize)
        );
        assert_eq!(
            desktop_settings_action_at(370.0, 202.0),
            Some(DesktopSettingsAction::IncreaseColumns)
        );
        assert_eq!(
            desktop_settings_action_at(320.0, 260.0),
            Some(DesktopSettingsAction::DecreaseRows)
        );
        assert_eq!(
            desktop_settings_action_at(210.0, 315.0),
            Some(DesktopSettingsAction::ToggleTrash)
        );
        assert_eq!(
            desktop_settings_action_at(210.0, 372.0),
            Some(DesktopSettingsAction::Apply)
        );
        assert_eq!(
            StatusWidgetKind::DesktopSettings.config_name(),
            "desktop-settings-widget"
        );

        let selected_config = library::desktop_config::DesktopConfig {
            wallpaper_path: Some(PathBuf::from("/config/desktop-wallpaper.png")),
            wallpaper_display_name: Some("family-photo.jpg".to_owned()),
            ..library::desktop_config::DesktopConfig::default()
        };
        let selected_window = desktop_settings_window(&selected_config, None);
        assert!(selected_window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label)
                if label.id == "desktop-settings-wallpaper-path"
                    && label.text == "Wallpaper · family-photo.jpg")
        }));
    }

    #[test]
    fn audio_widget_waits_for_its_first_snapshot_before_rendering() {
        assert!(is_waiting_for_audio_snapshot(
            StatusWidgetKind::AudioMixer,
            false
        ));
        assert!(!is_waiting_for_audio_snapshot(
            StatusWidgetKind::AudioMixer,
            true
        ));
        assert!(!is_waiting_for_audio_snapshot(
            StatusWidgetKind::Bluetooth,
            false
        ));
    }

    #[test]
    fn status_widgets_use_bundled_noto_serif_font() {
        let font_data = widget_font_data().expect("bundled Noto Serif font should be available");

        assert!(font_data.starts_with(b"OTTO") || font_data.starts_with(b"\0\x01\0\0"));
        assert_eq!(WIDGET_FONT_FAMILY, "Noto Serif");
    }

    #[test]
    fn network_text_commands_use_noto_serif_without_changing_other_commands() {
        let mut commands = vec![
            wgpu_api::DrawCommand::Text {
                position: wgpu_api::Point::new(1.0, 2.0),
                content: "Network".to_owned(),
                font_size: 16.0,
                color: wgpu_api::Color::WHITE,
                align: 0.0,
            },
            wgpu_api::DrawCommand::PopClip,
        ];

        apply_named_font(&mut commands, WIDGET_FONT_FAMILY);

        assert!(matches!(
            &commands[0],
            wgpu_api::DrawCommand::TextWithFont {
                position,
                content,
                font_size,
                align,
                font_family,
                ..
            } if position.x == 1.0
                && position.y == 2.0
                && content == "Network"
                && *font_size == 16.0
                && *align == 0.0
                && font_family == WIDGET_FONT_FAMILY
        ));
        assert!(matches!(commands[1], wgpu_api::DrawCommand::PopClip));
    }

    #[test]
    fn network_widget_colors_status_rates_and_ping() {
        let default_color = wgpu_api::Color::WHITE;
        let mut commands = [
            ("Network", default_color),
            ("Link · Online", default_color),
            ("Link · Offline", default_color),
            ("↓ 1.0 MB/s", default_color),
            ("↑ 2.0 MB/s", default_color),
            ("Ping · 1.3 ms", default_color),
            ("IF · wlan0", default_color),
        ]
        .into_iter()
        .map(|(content, color)| wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(0.0, 0.0),
            content: content.to_owned(),
            font_size: 16.0,
            color,
            align: 0.0,
        })
        .collect::<Vec<_>>();

        apply_network_colors(&mut commands);

        let colors = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::Text { content, color, .. } => (content.as_str(), *color),
                _ => panic!("expected text command"),
            })
            .collect::<Vec<_>>();
        assert_eq!(colors[0].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[1].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[2].1, wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0));
        assert_eq!(colors[3].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[4].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[5].1, wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0));
        assert_eq!(colors[6].1, default_color);
    }

    #[test]
    fn keyboard_widget_colors_available_blue_and_selected_green() {
        let default_color = wgpu_api::Color::WHITE;
        let mut commands = [
            ("Keyboard Layout", default_color),
            ("Available · US, RU", default_color),
            ("Selected · RU", default_color),
        ]
        .into_iter()
        .map(|(content, color)| wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(0.0, 0.0),
            content: content.to_owned(),
            font_size: 11.0,
            color,
            align: 0.0,
        })
        .collect::<Vec<_>>();

        apply_keyboard_colors(&mut commands);

        let colors = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::Text { content, color, .. } => (content.as_str(), *color),
                _ => panic!("expected text command"),
            })
            .collect::<Vec<_>>();
        assert_eq!(colors[0].1, default_color);
        assert_eq!(colors[1].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[2].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
    }

    #[test]
    fn audio_widget_uses_the_shared_status_color_palette() {
        let default_color = wgpu_api::Color::WHITE;
        let mut commands = [
            ("Volume Mixer", default_color),
            ("PipeWire audio controls", default_color),
            ("Audio service unavailable", default_color),
            ("Output · Speakers", default_color),
            ("Input · Microphone", default_color),
            ("Application streams · 2", default_color),
            ("Browser · 75%", default_color),
        ]
        .into_iter()
        .map(|(content, color)| wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(0.0, 0.0),
            content: content.to_owned(),
            font_size: 16.0,
            color,
            align: 0.0,
        })
        .collect::<Vec<_>>();

        apply_audio_colors(&mut commands);

        let colors = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::Text { content, color, .. } => (content.as_str(), *color),
                _ => panic!("expected text command"),
            })
            .collect::<Vec<_>>();
        assert_eq!(colors[0].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[1].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[2].1, wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0));
        assert_eq!(colors[3].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[4].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[5].1, wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0));
        assert_eq!(colors[6].1, default_color);
    }

    #[test]
    fn keyboard_layout_flags_use_safe_codes_and_bundled_assets() {
        assert_eq!(keyboard_flag_asset_code("US").as_deref(), Some("us"));
        assert_eq!(keyboard_flag_asset_code("ENG").as_deref(), Some("gb-eng"));
        assert_eq!(keyboard_flag_asset_code("../../us"), None);
        assert!(keyboard_flag_svg_path("us").unwrap().is_file());
        assert!(keyboard_flag_svg_path("ru").unwrap().is_file());
    }

    #[test]
    fn keyboard_flag_hits_select_only_visible_available_flags() {
        let layouts = vec![
            "US".to_owned(),
            "not-a-real-flag".to_owned(),
            "RU".to_owned(),
        ];

        assert_eq!(keyboard_flag_index_at(&layouts, 9.0, 57.0), Some(0));
        assert_eq!(keyboard_flag_index_at(&layouts, 33.0, 57.0), Some(2));
        assert_eq!(keyboard_flag_index_at(&layouts, 9.0, 77.0), None);
        assert_eq!(keyboard_flag_index_at(&layouts, 130.0, 57.0), None);
        assert_eq!(keyboard_flag_asset_for_layout("not-a-real-flag"), None);
    }

    #[test]
    fn keyboard_flag_selection_cycles_from_the_live_layout_to_target() {
        let layouts = vec!["US".to_owned(), "RU".to_owned(), "DE".to_owned()];

        assert_eq!(keyboard_group_toggle_steps(&layouts, "US", 1), Some(1));
        assert_eq!(keyboard_group_toggle_steps(&layouts, "RU", 0), Some(2));
        assert_eq!(keyboard_group_toggle_steps(&layouts, "DE", 1), Some(2));
        assert_eq!(keyboard_group_toggle_steps(&layouts, "US", 0), Some(0));
        assert_eq!(keyboard_group_toggle_steps(&layouts, "XX", 1), None);
    }

    #[test]
    fn keyboard_widget_reuses_the_configured_alt_shift_group_toggle() {
        assert_eq!(
            keyboard_group_toggle_keys("compose:ralt,grp:alt_shift_toggle"),
            Some((56, 42))
        );
        assert_eq!(keyboard_group_toggle_keys("grp:ctrl_shift_toggle"), None);
        assert_eq!(
            ydotool_keyboard_toggle_args(1, (56, 42)),
            ["key", "--key-delay=20", "56:1", "42:1", "42:0", "56:0"]
        );
    }

    fn sample_audio() -> AudioSnapshot {
        AudioSnapshot {
            available: true,
            outputs: vec![AudioDevice {
                id: 42,
                name: "Speakers".to_owned(),
                volume: 0.5,
                muted: false,
                is_default: true,
            }],
            inputs: vec![AudioDevice {
                id: 7,
                name: "Microphone".to_owned(),
                volume: 0.25,
                muted: false,
                is_default: true,
            }],
            streams: vec![AudioStream {
                id: 99,
                name: "Browser".to_owned(),
                application_id: None,
                process_id: None,
                window_title: None,
                volume: 0.75,
                muted: false,
            }],
            default_output: Some(42),
            default_input: Some(7),
            output_volume: 0.5,
            input_volume: 0.25,
            ..AudioSnapshot::default()
        }
    }

    fn sample_bluetooth() -> BluetoothSnapshot {
        BluetoothSnapshot {
            available: true,
            adapter_name: "Adapter".to_owned(),
            powered: true,
            devices: vec![
                BluetoothDevice {
                    path: "/org/bluez/hci0/dev_01".to_owned(),
                    address: "00:00:00:00:00:01".to_owned(),
                    name: "Headphones".to_owned(),
                    paired: true,
                    connected: false,
                    trusted: false,
                },
                BluetoothDevice {
                    path: "/org/bluez/hci0/dev_02".to_owned(),
                    address: "00:00:00:00:00:02".to_owned(),
                    name: "Speaker".to_owned(),
                    paired: false,
                    connected: false,
                    trusted: false,
                },
                BluetoothDevice {
                    path: "/org/bluez/hci0/dev_03".to_owned(),
                    address: "00:00:00:00:00:03".to_owned(),
                    name: "Keyboard".to_owned(),
                    paired: true,
                    connected: true,
                    trusted: true,
                },
            ],
            ..BluetoothSnapshot::default()
        }
    }

    #[test]
    fn compact_network_surface_omits_zero_fault_badge() {
        let window = network_window(&NetworkSnapshot::default());
        let labels = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some(label.id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(labels.len(), 7);
        assert!(!labels.contains(&"network-faults"));
        assert_eq!(
            StatusWidgetKind::Network
                .dimensions(&WidgetSettings::default())
                .width,
            163.0
        );
        assert_eq!(
            StatusWidgetKind::Network
                .dimensions(&WidgetSettings::default())
                .height,
            192.0
        );
        let last_label_bottom = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some(label.position.y + label.dimensions.height),
                _ => None,
            })
            .fold(0.0, f64::max);
        assert!(window.dimensions.height - last_label_bottom <= 6.0);
    }

    #[test]
    fn network_surface_shows_internet_ping_without_ip_addresses() {
        let snapshot = NetworkSnapshot {
            ping_latency_micros: Some(1_280),
            ..NetworkSnapshot::default()
        };
        let window = network_window(&snapshot);
        let labels = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some((label.id.as_str(), label.text.as_str())),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(labels.iter().any(|(id, _)| *id == "network-ping"));
        assert!(!labels
            .iter()
            .any(|(_, text)| text.starts_with("IPv4") || text.starts_with("IPv6")));
        assert!(labels
            .iter()
            .any(|(id, text)| *id == "network-ping" && *text == "Ping · 1.3 ms"));
        assert_eq!(
            StatusWidgetKind::Network
                .dimensions(&WidgetSettings::default())
                .width,
            163.0
        );
        assert_eq!(
            StatusWidgetKind::Network
                .dimensions(&WidgetSettings::default())
                .height,
            192.0
        );
        for element in &window.sections[0].elements {
            if let WindowElement::Label(label) = element {
                assert!(label.position.y + label.dimensions.height <= 192.0);
                assert_eq!(label.dimensions.height, 30.0);
                if label.id == "network-title" {
                    assert_eq!(label.position.x, 10.0);
                    assert_eq!(label.dimensions.width, 90.0);
                } else {
                    assert_eq!(label.position.x + label.dimensions.width, 153.0);
                }
                assert_eq!(
                    label.font_size,
                    match label.id.as_str() {
                        "network-title" => 22.0,
                        "network-faults" => 12.0,
                        _ => 16.0,
                    }
                );
            }
        }
    }

    #[test]
    fn every_status_widget_renders_a_top_right_close_control() {
        let windows = [
            (
                StatusWidgetKind::Network,
                network_window(&NetworkSnapshot::default()),
            ),
            (StatusWidgetKind::Keyboard, keyboard_window(None)),
            (
                StatusWidgetKind::AudioMixer,
                audio_window(&AudioSnapshot::default()),
            ),
            (
                StatusWidgetKind::Bluetooth,
                bluetooth_window(&BluetoothSnapshot::default()),
            ),
            (
                StatusWidgetKind::ConnectedDevices,
                connected_devices_window(None, &WidgetSettings::default()),
            ),
            (
                StatusWidgetKind::Settings,
                settings_window(
                    &library::config::DockConfig::default(),
                    true,
                    None,
                    SettingsTab::Dock,
                    None,
                    None,
                ),
            ),
        ];

        for (kind, window) in windows {
            let close = window.sections[0]
                .elements
                .iter()
                .find_map(|element| match element {
                    WindowElement::Image(image) if image.id == STATUS_CLOSE_BUTTON_ID => {
                        Some(image)
                    }
                    _ => None,
                })
                .expect("status widget should render a close control");
            let close_right = close.position.x + close.dimensions.width;
            let close_bottom = close.position.y + close.dimensions.height;
            assert!(close.position.x >= 0.0 && close.position.y >= 0.0);
            assert!(close_right <= window.dimensions.width);
            assert!(close_bottom <= window.dimensions.height);
            assert!(status_close_button_at(
                kind,
                &WidgetSettings::default(),
                (
                    close.position.x + close.dimensions.width / 2.0,
                    close.position.y + close.dimensions.height / 2.0,
                ),
            ));
            assert!(!status_close_button_at(
                kind,
                &WidgetSettings::default(),
                (0.0, 0.0),
            ));
            for element in &window.sections[0].elements {
                if let WindowElement::Label(label) = element {
                    let label_right = label.position.x + label.dimensions.width;
                    let label_bottom = label.position.y + label.dimensions.height;
                    let overlaps_close = label.position.x < close_right
                        && close.position.x < label_right
                        && label.position.y < close_bottom
                        && close.position.y < label_bottom;
                    assert!(!overlaps_close, "close control overlaps {}", label.id);
                }
            }
        }
    }

    #[test]
    fn network_surface_adds_fault_badge_only_for_nonzero_recent_faults() {
        let snapshot = NetworkSnapshot {
            recent_faults: NetworkFaults {
                dropped_packets: 2,
                ..NetworkFaults::default()
            },
            ..NetworkSnapshot::default()
        };
        let window = network_window(&snapshot);
        assert!(window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "network-faults")
        }));
        for element in &window.sections[0].elements {
            if let WindowElement::Label(label) = element {
                if label.id == "network-faults" {
                    assert_eq!(label.position.y, 4.0);
                    assert!(label.position.x > 90.0);
                    assert!(label.position.y + label.dimensions.height <= 192.0);
                }
            }
        }
    }

    #[test]
    fn keyboard_panel_reports_unavailable_without_a_live_helper() {
        let window = keyboard_window(None);
        let labels = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some(label.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(labels.contains(&"Available · Unavailable"));
        assert!(labels.contains(&"Selected · Unavailable"));
        assert_eq!(labels.len(), 3);
        assert_eq!(window.dimensions.width, 148.0);
        assert_eq!(window.dimensions.height, 104.0);
        assert_eq!(
            StatusWidgetKind::Keyboard.dimensions(&WidgetSettings::default()),
            library::gui::WindowDimensions::new(148.0, 104.0)
        );
    }

    #[test]
    fn keyboard_panel_lists_available_layouts_and_marks_the_selected_one() {
        let layouts = vec!["US".to_owned(), "RU".to_owned()];
        let window =
            super::keyboard_window_with_settings(&layouts, Some("RU"), &WidgetSettings::default());
        let labels = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some((label.text.as_str(), label.font_size)),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(labels.contains(&("Available · US, RU", 11.0)));
        assert!(labels.contains(&("Selected · RU", 11.0)));
        assert!(labels.contains(&("Keyboard Layout", 12.0)));
        assert!(labels.iter().all(|(text, _)| !text.contains("Read-only")));

        let flags = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Image(image) if image.id.starts_with("keyboard-") => Some(image),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(flags.len(), 3);
        assert!(flags.iter().any(|image| {
            image
                .texture
                .as_ref()
                .is_some_and(|texture| texture.key == "keyboard-widget:flag:us")
        }));
        assert!(flags.iter().any(|image| {
            image
                .texture
                .as_ref()
                .is_some_and(|texture| texture.key == "keyboard-widget:flag:ru")
        }));
        assert!(flags.iter().all(|image| {
            image.position.y + image.dimensions.height <= window.dimensions.height
        }));
    }

    #[test]
    fn available_keyboard_layouts_are_normalized_and_deduplicated() {
        assert_eq!(
            parse_keyboard_layout_list("English (US), Russian, us"),
            vec!["US", "RU"]
        );
    }

    #[test]
    fn keyboard_layout_labels_are_short_and_known_codes_are_preserved() {
        assert_eq!(
            normalize_layout_label("English (US)"),
            Some("US".to_owned())
        );
        assert_eq!(normalize_layout_label("Russian"), Some("RU".to_owned()));
        assert_eq!(normalize_layout_label("Colemak"), Some("COL".to_owned()));
        assert_eq!(normalize_layout_label("   "), None);
    }

    #[test]
    fn throughput_uses_binary_units_and_keeps_directions_separate() {
        assert_eq!(format_rate(0), "0 B/s");
        assert_eq!(format_rate(1536), "2 KiB/s");
        assert_eq!(format_rate(1_572_864), "1.5 MiB/s");
        assert_eq!(format_ping_latency(Some(0)), "<1 ms");
        assert_eq!(format_ping_latency(None), "N/A");
    }

    #[test]
    fn audio_panel_shows_default_devices_and_active_streams() {
        let window = audio_window(&sample_audio());
        let labels = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some(label.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(labels.contains(&"Output · Speakers"));
        assert!(labels.contains(&"Input · Microphone"));
        assert!(labels.contains(&"50%"));
        assert!(labels.contains(&"25%"));
        assert!(labels.contains(&"Browser · 75%"));
        let elements = &window.sections[0].elements;
        let title = elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "audio-title" => Some(label),
                _ => None,
            })
            .expect("audio title should be present");
        assert_eq!(title.font_size, 22.0);
        assert_eq!(title.position.y, 4.0);
        let output = elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "audio-output-name" => Some(label),
                _ => None,
            })
            .expect("output device label should be present");
        assert_eq!(output.font_size, 16.0);
        assert_eq!(
            StatusWidgetKind::AudioMixer
                .dimensions(&WidgetSettings::default())
                .width,
            380.0
        );
    }

    #[test]
    fn audio_panel_uses_matching_icons_for_output_input_and_application_streams() {
        let window = audio_window(&sample_audio());
        let icons = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Image(image) => Some((
                    image.id.as_str(),
                    image.texture.as_ref().map(|texture| texture.key.as_str()),
                )),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(icons.contains(&("audio-output-icon", Some("audio-widget:output-speakers"))));
        assert!(icons.contains(&("audio-input-icon", Some("audio-widget:input-microphone"))));
        assert!(icons.contains(&(
            "audio-streams-icon",
            Some("audio-widget:application-stream")
        )));
    }

    #[test]
    fn audio_mute_icons_reflect_output_input_and_stream_mute_states() {
        let mut snapshot = sample_audio();
        let icon_keys = |snapshot: &AudioSnapshot| {
            let window = audio_window(snapshot);
            window.sections[0]
                .elements
                .iter()
                .filter_map(|element| match element {
                    WindowElement::Image(image)
                        if matches!(
                            image.id.as_str(),
                            "audio-output-mute" | "audio-input-mute" | "audio-stream-mute-0"
                        ) =>
                    {
                        Some((image.id.clone(), image.texture.as_ref()?.key.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let unmuted_keys = icon_keys(&snapshot);
        assert!(unmuted_keys
            .iter()
            .any(|(id, key)| { id == "audio-output-mute" && key == AUDIO_OUTPUT_SPEAKERS_ICON }));
        assert!(unmuted_keys
            .iter()
            .any(|(id, key)| { id == "audio-input-mute" && key == AUDIO_INPUT_MICROPHONE_ICON }));
        assert!(unmuted_keys
            .iter()
            .any(|(id, key)| { id == "audio-stream-mute-0" && key == AUDIO_OUTPUT_SPEAKERS_ICON }));

        snapshot.output_muted = true;
        snapshot.input_muted = true;
        snapshot.streams[0].muted = true;
        let muted_keys = icon_keys(&snapshot);
        assert!(muted_keys
            .iter()
            .any(|(id, key)| { id == "audio-output-mute" && key == AUDIO_MUTED_SPEAKER_ICON }));
        assert!(muted_keys
            .iter()
            .any(|(id, key)| { id == "audio-input-mute" && key == AUDIO_MUTED_MICROPHONE_ICON }));
        assert!(muted_keys
            .iter()
            .any(|(id, key)| { id == "audio-stream-mute-0" && key == AUDIO_MUTED_SPEAKER_ICON }));
    }

    #[test]
    fn application_stream_rows_use_distinct_app_icon_keys() {
        let mut snapshot = sample_audio();
        snapshot.streams.push(AudioStream {
            id: 100,
            name: "Chat".to_owned(),
            application_id: None,
            process_id: None,
            window_title: None,
            volume: 0.6,
            muted: false,
        });
        let window = audio_window(&snapshot);
        let stream_icons = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Image(image) if image.id.starts_with("audio-stream-icon-") => {
                    Some((
                        image.id.as_str(),
                        image.texture.as_ref().map(|texture| texture.key.as_str()),
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(stream_icons.len(), 2);
        assert_ne!(stream_icons[0].1, stream_icons[1].1);
        assert!(stream_icons.iter().all(|(_, key)| {
            key.is_some_and(|key| key.starts_with("audio-widget:application-stream:"))
        }));
    }

    #[test]
    fn audio_widget_icons_resolve_from_the_bundled_folder_and_rasterize() {
        for (_, filename) in AUDIO_WIDGET_ICON_ASSETS {
            let path = audio_widget_icon_path(filename)
                .unwrap_or_else(|| panic!("missing audio widget asset {filename}"));
            let svg = std::fs::read(path).expect("audio widget icon should be readable");
            let pixels = rasterize_audio_widget_icon(&svg)
                .unwrap_or_else(|| panic!("invalid audio widget SVG {filename}"));

            assert_eq!(
                pixels.len(),
                (AUDIO_WIDGET_ICON_SIZE * AUDIO_WIDGET_ICON_SIZE * 4) as usize
            );
            assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        }
        assert!(audio_widget_icon_path("../flags/us.svg").is_none());
    }

    #[test]
    fn connected_device_icons_resolve_from_the_bundled_devices_folder_and_rasterize() {
        for (_, filename) in CONNECTED_DEVICE_ICON_ASSETS {
            let path = connected_device_icon_asset_path(filename)
                .unwrap_or_else(|| panic!("missing connected-device icon asset {filename}"));
            let svg = std::fs::read(path).expect("connected-device icon should be readable");
            let pixels = rasterize_audio_widget_icon(&svg)
                .unwrap_or_else(|| panic!("invalid connected-device icon SVG {filename}"));
            assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        }
        assert!(connected_device_icon_asset_path("../flags/us.svg").is_none());
    }

    #[test]
    fn connected_device_panel_shows_usb_labels_and_bundled_category_icon() {
        let snapshot = Ok(vec![ConnectedDevice {
            id: "1-2".to_owned(),
            name: "Dock Labs Keyboard".to_owned(),
            kind: ConnectedDeviceKind::Keyboard,
        }]);
        let window = connected_devices_window(Some(&snapshot), &WidgetSettings::default());
        let elements = &window.sections[0].elements;
        assert!(elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "devices-name-0" && label.text == "Dock Labs Keyboard")
        }));
        assert!(elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "devices-kind-0" && label.text == "Keyboard")
        }));
        assert!(elements.iter().any(|element| {
            matches!(element, WindowElement::Image(image) if image.id == "devices-icon-0" && image.texture.as_ref().is_some_and(|texture| texture.key == "devices-widget:input-keyboard.svg"))
        }));

        let empty = Ok(Vec::new());
        let empty_window = connected_devices_window(Some(&empty), &WidgetSettings::default());
        assert!(empty_window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.text == "No USB devices found")
        }));
    }

    #[test]
    fn audio_output_icon_tracks_headphone_device_names() {
        let mut snapshot = sample_audio();
        assert_eq!(
            audio_output_icon_texture_key(&snapshot),
            "audio-widget:output-speakers"
        );

        snapshot.outputs[0].name = "Bluetooth Headphones".to_owned();
        assert_eq!(
            audio_output_icon_texture_key(&snapshot),
            "audio-widget:output-headphones"
        );
    }

    #[test]
    fn audio_mixer_slider_pins_are_round_and_follow_clamped_volume() {
        let mut snapshot = sample_audio();
        snapshot.output_volume = 1.25;
        snapshot.input_volume = -0.25;
        let window = audio_window(&snapshot);
        let elements = &window.sections[0].elements;

        let percentages = elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label)
                    if matches!(
                        label.id.as_str(),
                        "audio-output-percent" | "audio-input-percent"
                    ) =>
                {
                    Some((label.id.as_str(), label.text.as_str(), label.position.y))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(percentages.contains(&("audio-output-percent", "125%", 101.0)));
        assert!(percentages.contains(&("audio-input-percent", "0%", 161.0)));

        let pins = elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Button(button)
                    if matches!(
                        button.id.as_str(),
                        "audio-output-volume-pin" | "audio-input-volume-pin"
                    ) =>
                {
                    Some((
                        button.id.as_str(),
                        button.position.x,
                        button.position.y,
                        button.corner_radius,
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let pin_labels = elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Button(button)
                    if matches!(
                        button.id.as_str(),
                        "audio-output-volume-pin" | "audio-input-volume-pin"
                    ) =>
                {
                    Some(button.label.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(pins.iter().any(|(id, x, y, radius)| {
            *id == "audio-output-volume-pin"
                && (*x - (20.0 + 270.0 * (1.25 / MAX_OUTPUT_VOLUME as f64) - 7.0)).abs() < 0.01
                && *y == 88.5
                && *radius == 7.0
        }));
        assert!(pins.contains(&("audio-input-volume-pin", 13.0, 148.5, 7.0)));
        assert_eq!(pin_labels, ["", ""]);
    }

    #[test]
    fn output_mixer_reaches_153_percent_and_marks_100_percent() {
        let mut snapshot = sample_audio();
        snapshot.output_volume = 1.53;
        let window = audio_window(&snapshot);
        let elements = &window.sections[0].elements;

        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Label(label)
                if label.id == "audio-output-percent" && label.text == "153%"
        )));
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::ProgressBar(bar)
                if bar.id == "audio-output-volume" && (bar.value - 1.0).abs() < 0.001
        )));
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Button(button)
                if button.id == "audio-output-100-percent-marker"
                    && (button.position.x - (20.0 + 270.0 / 1.53 - 1.0)).abs() < 0.01
        )));
        assert!(matches!(
            audio_slider_action(&snapshot, 290.0, 94.0),
            Some(AudioAction::SetOutputVolume { node_id: 42, volume })
                if (volume - 1.53).abs() < 0.01
        ));
    }

    #[test]
    fn application_stream_mixer_preserves_headroom_and_uses_200_percent_range() {
        let mut snapshot = sample_audio();
        let stream = &mut snapshot.streams[0];
        stream.name = "Firefox".to_owned();
        stream.volume = 1.53;

        let window = audio_window(&snapshot);
        let elements = &window.sections[0].elements;
        let stream_label = elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "audio-stream-0" => Some(label),
                _ => None,
            })
            .expect("Firefox application stream should be shown");
        assert_eq!(stream_label.text, "Firefox · 153%");
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::ProgressBar(bar)
                if bar.id == "audio-stream-volume-0" && (bar.value - 0.765).abs() < 0.001
        )));
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Button(button)
                if button.id == "audio-stream-volume-pin-0"
                    && (button.position.x - 219.55).abs() < 0.01
        )));

        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 225.0),
            Some(AudioAction::SetStreamVolume { node_id: 99, volume })
                if (volume - 1.0).abs() < 0.01
        ));
        assert!(matches!(
            audio_slider_action(&snapshot, 290.0, 225.0),
            Some(AudioAction::SetStreamVolume { node_id: 99, volume })
                if (volume - 2.0).abs() < 0.01
        ));
    }

    #[test]
    fn audio_panel_shortens_pipewire_device_ids_and_keeps_mute_buttons_clear() {
        let mut snapshot = sample_audio();
        snapshot.outputs[0].name = "alsa_output.pci-0000_00_1b.0.analog-stereo".to_owned();
        snapshot.inputs[0].name = "alsa_input.pci-0000_00_1b.0.analog-stereo".to_owned();
        let window = audio_window(&snapshot);
        let elements = &window.sections[0].elements;

        let output = elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "audio-output-name" => Some(label),
                _ => None,
            })
            .expect("output device label should be present");
        let input = elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "audio-input-name" => Some(label),
                _ => None,
            })
            .expect("input device label should be present");

        assert_eq!(output.text, "Output · Built-in speakers");
        assert_eq!(input.text, "Input · Built-in mic");
        assert!(output.position.x + output.dimensions.width < 302.0);
        assert!(input.position.x + input.dimensions.width < 302.0);
    }

    #[test]
    fn audio_slider_and_mute_controls_target_the_selected_nodes() {
        let snapshot = sample_audio();
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 94.0),
            Some(AudioAction::SetOutputVolume { node_id: 42, volume })
                if (volume - 0.5 * MAX_OUTPUT_VOLUME).abs() < 0.01
        ));
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 154.0),
            Some(AudioAction::SetInputVolume { node_id: 7, volume }) if (volume - 0.5).abs() < 0.01
        ));
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 225.0),
            Some(AudioAction::SetStreamVolume { node_id: 99, volume }) if (volume - 1.0).abs() < 0.01
        ));
        assert!(matches!(
            audio_action_at(&snapshot, 320.0, 90.0),
            Some(AudioAction::SetOutputMute {
                node_id: 42,
                muted: true
            })
        ));
        assert!(matches!(
            audio_action_at(&snapshot, 320.0, 205.0),
            Some(AudioAction::SetStreamMute {
                node_id: 99,
                muted: true
            })
        ));
        assert!(matches!(
            audio_action_at(&snapshot, 320.0, 154.0),
            Some(AudioAction::SetInputMute {
                node_id: 7,
                muted: true
            })
        ));
        assert!(matches!(
            audio_action_at(&snapshot, 30.0, 350.0),
            Some(AudioAction::LaunchMixer)
        ));
    }

    #[test]
    fn audio_mixer_applies_volume_changes_to_the_local_snapshot_immediately() {
        let mut snapshot = sample_audio();

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetOutputVolume {
                node_id: 42,
                volume: 1.2,
            }
        ));
        assert_eq!(snapshot.output_volume, 1.2);
        assert_eq!(snapshot.outputs[0].volume, 1.2);

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetInputVolume {
                node_id: 7,
                volume: 0.75,
            }
        ));
        assert_eq!(snapshot.input_volume, 0.75);
        assert_eq!(snapshot.inputs[0].volume, 0.75);

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetStreamVolume {
                node_id: 99,
                volume: 1.5,
            }
        ));
        assert_eq!(snapshot.streams[0].volume, 1.5);

        let elements = audio_window(&snapshot).sections[0].elements.clone();
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Label(label)
                if label.id == "audio-output-percent" && label.text == "120%"
        )));
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Label(label)
                if label.id == "audio-input-percent" && label.text == "75%"
        )));
        assert!(elements.iter().any(|element| matches!(
            element,
            WindowElement::Label(label)
                if label.id == "audio-stream-0" && label.text.ends_with("150%")
        )));
    }

    #[test]
    fn audio_mixer_applies_mute_changes_to_the_local_snapshot_immediately() {
        let mut snapshot = sample_audio();

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetOutputMute {
                node_id: 42,
                muted: true,
            }
        ));
        assert!(snapshot.output_muted);
        assert!(snapshot.outputs[0].muted);

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetInputMute {
                node_id: 7,
                muted: true,
            }
        ));
        assert!(snapshot.input_muted);
        assert!(snapshot.inputs[0].muted);

        assert!(apply_audio_action_to_snapshot(
            &mut snapshot,
            &AudioAction::SetStreamMute {
                node_id: 99,
                muted: true,
            }
        ));
        assert!(snapshot.streams[0].muted);
    }

    #[test]
    fn bluetooth_panel_routes_power_scan_pair_and_connect_actions() {
        let snapshot = sample_bluetooth();
        assert!(matches!(
            bluetooth_action_at(&snapshot, 20.0, 80.0),
            Some(BluetoothAction::SetPowered(false))
        ));
        assert!(matches!(
            bluetooth_action_at(&snapshot, 200.0, 80.0),
            Some(BluetoothAction::SetDiscovering(true))
        ));
        assert!(matches!(
            bluetooth_action_at(&snapshot, 320.0, 150.0),
            Some(BluetoothAction::Connect(path)) if path == "/org/bluez/hci0/dev_01"
        ));
        assert!(matches!(
            bluetooth_action_at(&snapshot, 320.0, 188.0),
            Some(BluetoothAction::Pair(path)) if path == "/org/bluez/hci0/dev_02"
        ));
        assert!(matches!(
            bluetooth_action_at(&snapshot, 320.0, 226.0),
            Some(BluetoothAction::Disconnect(path)) if path == "/org/bluez/hci0/dev_03"
        ));
        let window = bluetooth_window(&snapshot);
        assert!(window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "bluetooth-device-0")
        }));
        assert!(window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "bluetooth-device-1")
        }));
        let label_sizes = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                WindowElement::Label(label) => Some((label.id.as_str(), label.font_size)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(label_sizes.contains(&("bluetooth-title", 22.0)));
        assert!(label_sizes.contains(&("bluetooth-adapter", 16.0)));
        assert!(label_sizes.contains(&("bluetooth-device-0", 16.0)));
        assert_eq!(
            StatusWidgetKind::Bluetooth
                .dimensions(&WidgetSettings::default())
                .height,
            360.0
        );
    }

    #[test]
    fn bluetooth_widget_uses_shared_semantic_status_colors() {
        let default_color = wgpu_api::Color::WHITE;
        let mut commands = [
            "Bluetooth",
            "Bluetooth service unavailable",
            "Built-in adapter · On",
            "Built-in adapter · Off",
            "Headphones · Connected",
            "Keyboard · Paired",
            "Mouse · Available",
            "Ready",
            "Scanning",
            "Error: adapter unavailable",
        ]
        .into_iter()
        .map(|content| wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(0.0, 0.0),
            content: content.to_owned(),
            font_size: 16.0,
            color: default_color,
            align: 0.0,
        })
        .collect::<Vec<_>>();

        apply_bluetooth_colors(&mut commands);

        let colors = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::Text { content, color, .. } => (content.as_str(), *color),
                _ => panic!("expected text command"),
            })
            .collect::<Vec<_>>();
        assert_eq!(colors[0].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[1].1, wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0));
        assert_eq!(colors[2].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[3].1, wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0));
        assert_eq!(colors[4].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[5].1, wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0));
        assert_eq!(colors[6].1, wgpu_api::Color::rgba(0.45, 0.75, 1.0, 1.0));
        assert_eq!(colors[7].1, wgpu_api::Color::rgba(0.30, 0.85, 0.48, 1.0));
        assert_eq!(colors[8].1, wgpu_api::Color::rgba(1.0, 0.84, 0.35, 1.0));
        assert_eq!(colors[9].1, wgpu_api::Color::rgba(1.0, 0.37, 0.37, 1.0));
    }

    #[test]
    fn bluetooth_panel_does_not_take_over_another_clients_discovery_session() {
        let snapshot = BluetoothSnapshot {
            discovering: true,
            discovery_owned: false,
            ..sample_bluetooth()
        };

        assert!(bluetooth_action_at(&snapshot, 200.0, 80.0).is_none());
        let window = bluetooth_window(&snapshot);
        assert!(window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Button(button) if button.label == "Scanning elsewhere")
        }));
    }

    #[test]
    fn notification_panel_exposes_service_setting_history_close_and_dismiss_actions() {
        let snapshot = NotificationSnapshot {
            notifications: vec![NotificationRecord {
                id: 17,
                timestamp_ms: 10,
                source: "Mail".to_owned(),
                title: "A new message".to_owned(),
                body: "Hello from a test".to_owned(),
                kind: NotificationKind::Email,
                dismissed: false,
            }],
            replace_existing: true,
            owns_notification_service: true,
            service_status: "Dock owns org.freedesktop.Notifications".to_owned(),
        };
        let window =
            notifications_window(Some(&snapshot), None, None, 0, &WidgetSettings::default());
        assert_eq!(window.dimensions.width, 460.0);
        assert_eq!(window.dimensions.height, 480.0);
        let elements = &window.sections[0].elements;
        for id in [
            "notifications-title",
            "notifications-replace-toggle",
            "notifications-service-status",
            "notifications-clear-history",
            "notification-title-0",
            "notification-body-0",
            "notification-dismiss-0",
            STATUS_CLOSE_BUTTON_ID,
        ] {
            assert!(
                elements.iter().any(|element| match element {
                    WindowElement::Label(label) => label.id == id,
                    WindowElement::Button(button) => button.id == id,
                    WindowElement::Image(image) => image.id == id,
                    _ => false,
                }),
                "missing notification control {id}"
            );
        }
        assert_eq!(
            notification_action_at(Some(&snapshot), 0, 100.0, 60.0),
            Some(NotificationWidgetAction::SetReplaceExisting(false))
        );
        assert_eq!(
            notification_action_at(Some(&snapshot), 0, 420.0, 170.0),
            Some(NotificationWidgetAction::Dismiss(17))
        );
        assert_eq!(
            notification_action_at(Some(&snapshot), 0, 360.0, 120.0),
            Some(NotificationWidgetAction::ClearHistory)
        );

        let paged_snapshot = NotificationSnapshot {
            notifications: (1..=3)
                .map(|id| NotificationRecord {
                    id,
                    timestamp_ms: id as u64,
                    source: "Mail".to_owned(),
                    title: format!("Message {id}"),
                    body: String::new(),
                    kind: NotificationKind::Email,
                    dismissed: false,
                })
                .collect(),
            replace_existing: false,
            owns_notification_service: true,
            service_status: "Dock owns org.freedesktop.Notifications".to_owned(),
        };
        let page_settings = WidgetSettings {
            max_visible_items: Some(2),
            ..WidgetSettings::default()
        };
        let paged_window =
            notifications_window(Some(&paged_snapshot), None, None, 0, &page_settings);
        let paged_elements = &paged_window.sections[0].elements;
        assert!(paged_elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "notification-title-0")
        }));
        assert!(paged_elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "notification-title-1")
        }));
        assert!(!paged_elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "notification-title-2")
        }));
        assert!(paged_elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.id == "notifications-page")
        }));
    }
}
