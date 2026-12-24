use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use library::app::audio::spawn_audio_monitor;
use library::app::bluetooth::spawn_bluetooth_monitor;
use library::app::network::{spawn_network_monitor, NetworkSnapshot};
use library::geometry::Point;
use library::gui::{
    build_draw_commands, Button, GuiTheme, GuiVisualState, GuiWindow, Label, ProgressBar,
    WindowBorderStyle, WindowDimensions, WindowElement, WindowSection,
};
use library::models::{
    AudioAction, AudioSliderTarget, AudioSnapshot, BluetoothAction, BluetoothSnapshot,
};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dmabuf::{DmabufFeedback, DmabufHandler, DmabufState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryHandler, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::backend::ObjectId;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::{Transform, WlOutput};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Proxy, QueueHandle};

#[path = "widget_placement.rs"]
mod widget_placement;

const NETWORK_PANEL_WIDTH: u32 = 360;
const NETWORK_PANEL_HEIGHT: u32 = 252;
const KEYBOARD_PANEL_WIDTH: u32 = 320;
const KEYBOARD_PANEL_HEIGHT: u32 = 154;
const AUDIO_PANEL_WIDTH: u32 = 380;
const AUDIO_PANEL_HEIGHT: u32 = 384;
const BLUETOOTH_PANEL_WIDTH: u32 = 380;
const BLUETOOTH_PANEL_HEIGHT: u32 = 360;
const PANEL_MARGIN: i32 = 12;
const MAX_IN_FLIGHT_BUFFERS: usize = 3;
const PANEL_CORNER_RADIUS: f64 = 12.0;
const PANEL_BACKGROUND_TEXTURE: &str = "standalone-status-background";
const NETWORK_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const EVENT_POLL_TIMEOUT_MS: i32 = 250;
const MEDIA_POLL_TIMEOUT_MS: i32 = 1000;
const BUTTON_LEFT: u32 = 0x110;
const MAX_VISIBLE_AUDIO_STREAMS: usize = 3;
const MAX_VISIBLE_BLUETOOTH_DEVICES: usize = 5;

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub(super) enum StatusWidgetKind {
    Network,
    Keyboard,
    AudioMixer,
    Bluetooth,
}

impl StatusWidgetKind {
    fn dimensions(&self) -> WindowDimensions {
        let (width, height) = match self {
            Self::Network => (NETWORK_PANEL_WIDTH, NETWORK_PANEL_HEIGHT),
            Self::Keyboard => (KEYBOARD_PANEL_WIDTH, KEYBOARD_PANEL_HEIGHT),
            Self::AudioMixer => (AUDIO_PANEL_WIDTH, AUDIO_PANEL_HEIGHT),
            Self::Bluetooth => (BLUETOOTH_PANEL_WIDTH, BLUETOOTH_PANEL_HEIGHT),
        };
        WindowDimensions::new(width as f64, height as f64)
    }

    fn layer_namespace(&self) -> &'static str {
        match self {
            Self::Network => "network-widget",
            Self::Keyboard => "keyboard-widget",
            Self::AudioMixer => "audio-widget",
            Self::Bluetooth => "bluetooth-widget",
        }
    }

    fn poll_timeout_ms(&self) -> i32 {
        match self {
            Self::AudioMixer | Self::Bluetooth => MEDIA_POLL_TIMEOUT_MS,
            Self::Network | Self::Keyboard => -1,
        }
    }
}

pub(super) fn run(kind: StatusWidgetKind) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("creating the renderer runtime")?;
    let renderer = runtime
        .block_on(wgpu_api::Renderer::new())
        .map_err(|error| anyhow::anyhow!("initializing GPU renderer: {error}"))?;

    let connection = Connection::connect_to_env().context("connecting to the Wayland display")?;
    let (globals, mut event_queue) = registry_queue_init::<StatusWidget>(&connection)
        .context("initializing the Wayland registry")?;
    let qh = event_queue.handle();
    let event_fd = Arc::new(create_eventfd()?);
    let (network_tx, network_rx) = mpsc::sync_channel(1);
    let (keyboard_tx, keyboard_rx) = mpsc::sync_channel(1);
    let (audio_tx, audio_rx) = mpsc::channel();
    let (audio_action_tx, audio_action_rx) = mpsc::channel();
    let (bluetooth_tx, bluetooth_rx) = mpsc::channel();
    let (bluetooth_action_tx, bluetooth_action_rx) = tokio::sync::mpsc::unbounded_channel();
    let _network_monitor = match kind {
        StatusWidgetKind::Network => Some(
            spawn_network_monitor(network_tx, Arc::clone(&event_fd), NETWORK_REFRESH_INTERVAL)
                .context("starting the network monitor")?,
        ),
        StatusWidgetKind::Keyboard => None,
        StatusWidgetKind::AudioMixer | StatusWidgetKind::Bluetooth => None,
    };
    let _keyboard_monitor = match kind {
        StatusWidgetKind::Network => None,
        StatusWidgetKind::Keyboard => {
            Some(KeyboardMonitor::spawn(keyboard_tx, Arc::clone(&event_fd))?)
        }
        StatusWidgetKind::AudioMixer | StatusWidgetKind::Bluetooth => None,
    };
    if matches!(kind, StatusWidgetKind::AudioMixer) {
        spawn_audio_monitor(audio_tx, audio_action_rx);
    }
    if matches!(kind, StatusWidgetKind::Bluetooth) {
        spawn_bluetooth_monitor(bluetooth_tx, bluetooth_action_rx);
    }

    let mut widget = StatusWidget::new(
        &globals,
        &qh,
        renderer,
        kind,
        audio_action_tx,
        bluetooth_action_tx,
    )?;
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
    let dimensions = kind.dimensions();
    layer.set_size(dimensions.width as u32, dimensions.height as u32);
    widget_placement::configure_layer_position(&layer, PANEL_MARGIN);
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(
        smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
    );
    layer.wl_surface().commit();
    widget.layer_surface = Some(layer);

    while !widget.closed {
        event_queue.dispatch_pending(&mut widget)?;
        match widget.kind {
            StatusWidgetKind::Network => drain_network_updates(&network_rx, &mut widget),
            StatusWidgetKind::Keyboard => drain_keyboard_updates(&keyboard_rx, &mut widget),
            StatusWidgetKind::AudioMixer => drain_audio_updates(&audio_rx, &mut widget),
            StatusWidgetKind::Bluetooth => drain_bluetooth_updates(&bluetooth_rx, &mut widget),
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
    dmabuf_state: DmabufState,
    layer_surface: Option<LayerSurface>,
    renderer: wgpu_api::Renderer,
    textures: HashMap<String, wgpu_api::TextureId>,
    kind: StatusWidgetKind,
    network_snapshot: NetworkSnapshot,
    keyboard_layout: Option<String>,
    audio_snapshot: AudioSnapshot,
    bluetooth_snapshot: BluetoothSnapshot,
    audio_action_tx: mpsc::Sender<AudioAction>,
    bluetooth_action_tx: tokio::sync::mpsc::UnboundedSender<BluetoothAction>,
    audio_dragging: bool,
    in_flight: HashMap<ObjectId, WlBuffer>,
    output_id: Option<ObjectId>,
    configured: bool,
    redraw_pending: bool,
    closed: bool,
}

impl StatusWidget {
    fn new(
        globals: &wayland_client::globals::GlobalList,
        qh: &QueueHandle<Self>,
        mut renderer: wgpu_api::Renderer,
        kind: StatusWidgetKind,
        audio_action_tx: mpsc::Sender<AudioAction>,
        bluetooth_action_tx: tokio::sync::mpsc::UnboundedSender<BluetoothAction>,
    ) -> Result<Self> {
        let registry_state = RegistryState::new(globals);
        let compositor_state =
            CompositorState::bind(globals, qh).context("binding wl_compositor")?;
        let output_state = OutputState::new(globals, qh);
        let layer_shell = LayerShell::bind(globals, qh)
            .context("binding wlr-layer-shell; this compositor must support it")?;
        let seat_state = SeatState::new(globals, qh);
        let dmabuf_state = DmabufState::new(globals, qh);
        let dimensions = kind.dimensions();
        let (width, height) = (dimensions.width as u32, dimensions.height as u32);
        let pixels = panel_background_pixels(width, height);
        let background = renderer
            .upload_texture_from_pixels_cached(PANEL_BACKGROUND_TEXTURE, &pixels, width, height)
            .context("uploading standalone widget background")?;
        let mut textures = HashMap::with_capacity(1);
        textures.insert(PANEL_BACKGROUND_TEXTURE.to_owned(), background);
        Ok(Self {
            registry_state,
            compositor_state,
            output_state,
            layer_shell,
            seat_state,
            dmabuf_state,
            layer_surface: None,
            renderer,
            textures,
            kind,
            network_snapshot: NetworkSnapshot::default(),
            keyboard_layout: None,
            audio_snapshot: AudioSnapshot::default(),
            bluetooth_snapshot: BluetoothSnapshot::default(),
            audio_action_tx,
            bluetooth_action_tx,
            audio_dragging: false,
            in_flight: HashMap::with_capacity(MAX_IN_FLIGHT_BUFFERS),
            output_id: None,
            configured: false,
            redraw_pending: true,
            closed: false,
        })
    }

    fn render_if_needed(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        if !self.configured || !self.redraw_pending || self.in_flight.len() >= MAX_IN_FLIGHT_BUFFERS
        {
            return Ok(());
        }
        let window = match self.kind {
            StatusWidgetKind::Network => network_window(&self.network_snapshot),
            StatusWidgetKind::Keyboard => keyboard_window(self.keyboard_layout.as_deref()),
            StatusWidgetKind::AudioMixer => audio_window(&self.audio_snapshot),
            StatusWidgetKind::Bluetooth => bluetooth_window(&self.bluetooth_snapshot),
        };
        let theme = status_theme();
        let commands = build_draw_commands(&window, &GuiVisualState::default(), &theme, |key| {
            self.textures.get(key).copied()
        })
        .map_err(|errors| anyhow::anyhow!("validating standalone widget model: {errors:?}"))?;
        let dimensions = self.kind.dimensions();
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
            StatusWidgetKind::AudioMixer => {
                self.audio_dragging = (20.0..=290.0).contains(&x)
                    && audio_slider_target_at(&self.audio_snapshot, y).is_some();
                if let Some(action) = audio_action_at(&self.audio_snapshot, x, y) {
                    let _ = self.audio_action_tx.send(action);
                }
            }
            StatusWidgetKind::Bluetooth => {
                if let Some(action) = bluetooth_action_at(&self.bluetooth_snapshot, x, y) {
                    let _ = self.bluetooth_action_tx.send(action);
                }
            }
            StatusWidgetKind::Network | StatusWidgetKind::Keyboard => {}
        }
    }

    fn handle_pointer_motion(&self, x: f64, y: f64) {
        if self.audio_dragging {
            if let Some(action) = audio_slider_action(&self.audio_snapshot, x, y) {
                let _ = self.audio_action_tx.send(action);
            }
        }
    }
}

fn drain_network_updates(receiver: &Receiver<NetworkSnapshot>, widget: &mut StatusWidget) {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(snapshot) => latest = Some(snapshot),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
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
    loop {
        match receiver.try_recv() {
            Ok(layout) => latest = Some(layout),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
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
    loop {
        match receiver.try_recv() {
            Ok(snapshot) => latest = Some(snapshot),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    if let Some(snapshot) = latest {
        if widget.audio_snapshot != snapshot {
            widget.audio_snapshot = snapshot;
            widget.redraw_pending = true;
        }
    }
}

fn drain_bluetooth_updates(receiver: &Receiver<BluetoothSnapshot>, widget: &mut StatusWidget) {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(snapshot) => latest = Some(snapshot),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    if let Some(snapshot) = latest {
        if widget.bluetooth_snapshot != snapshot {
            widget.bluetooth_snapshot = snapshot;
            widget.redraw_pending = true;
        }
    }
}

fn network_window(snapshot: &NetworkSnapshot) -> GuiWindow {
    let dimensions = WindowDimensions::new(NETWORK_PANEL_WIDTH as f64, NETWORK_PANEL_HEIGHT as f64);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("network-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("network-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    let link = if snapshot.online {
        "Online"
    } else if snapshot.link_up {
        "Link up · no default route"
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
        .unwrap_or_else(|| "No active interface".to_owned());
    let faults = snapshot.recent_faults;
    let mut rows = vec![
        ("network-title", "Network".to_owned(), 15.0),
        ("network-link", format!("Link · {link}"), 48.0),
        (
            "network-interface",
            format!("Interface · {interface}"),
            75.0,
        ),
        (
            "network-ipv4",
            format!("IPv4 · {}", short_address(snapshot.ipv4.as_deref())),
            102.0,
        ),
        (
            "network-ipv6",
            format!("IPv6 · {}", short_address(snapshot.ipv6.as_deref())),
            129.0,
        ),
        (
            "network-throughput",
            format!(
                "↓ {}  ·  ↑ {}",
                format_rate(snapshot.rx_bytes_per_sec),
                format_rate(snapshot.tx_bytes_per_sec)
            ),
            156.0,
        ),
        (
            "network-quality",
            format!(
                "Quality · {}",
                snapshot.quality.as_deref().unwrap_or("Unavailable")
            ),
            183.0,
        ),
    ];
    if !faults.is_empty() {
        let mut details = Vec::new();
        if faults.dropped_packets > 0 {
            details.push(format!("{} drops", faults.dropped_packets));
        }
        if faults.errors > 0 {
            details.push(format!("{} errors", faults.errors));
        }
        if faults.carrier_flaps > 0 {
            details.push(format!("{} carrier changes", faults.carrier_flaps));
        }
        rows.push((
            "network-faults",
            format!("Recent faults · {}", details.join(" · ")),
            210.0,
        ));
    }
    append_labels(&mut section, rows, NETWORK_PANEL_WIDTH);
    window.sections.push(section);
    window
}

fn keyboard_window(layout: Option<&str>) -> GuiWindow {
    let dimensions =
        WindowDimensions::new(KEYBOARD_PANEL_WIDTH as f64, KEYBOARD_PANEL_HEIGHT as f64);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("keyboard-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("keyboard-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;
    append_labels(
        &mut section,
        vec![
            ("keyboard-title", "Keyboard Layout".to_owned(), 15.0),
            (
                "keyboard-current",
                format!("Active layout · {}", layout.unwrap_or("Unavailable")),
                53.0,
            ),
            (
                "keyboard-status",
                if layout.is_some() {
                    "Live status · read-only".to_owned()
                } else {
                    "No live layout source".to_owned()
                },
                83.0,
            ),
            (
                "keyboard-note",
                "labwc does not expose layout switching to clients".to_owned(),
                111.0,
            ),
        ],
        KEYBOARD_PANEL_WIDTH,
    );
    window.sections.push(section);
    window
}

fn append_labels(
    section: &mut WindowSection<WindowElement<String>>,
    rows: Vec<(&str, String, f64)>,
    panel_width: u32,
) {
    for (id, text, y) in rows {
        let mut label = Label::new(
            id,
            text,
            Point::new(16.0, y),
            WindowDimensions::new(panel_width as f64 - 32.0, 23.0),
        );
        label.font_size = if id.ends_with("title") { 15.0 } else { 12.0 };
        section.elements.push(WindowElement::Label(label));
    }
}

fn audio_window(snapshot: &AudioSnapshot) -> GuiWindow {
    let dimensions = WindowDimensions::new(AUDIO_PANEL_WIDTH as f64, AUDIO_PANEL_HEIGHT as f64);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("audio-widget".to_owned());
    window.texture = Some(library::gui::CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("audio-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    let output_name = default_audio_device_name(&snapshot.outputs, snapshot.default_output)
        .unwrap_or("Unavailable");
    let input_name = default_audio_device_name(&snapshot.inputs, snapshot.default_input)
        .unwrap_or("Unavailable");
    append_labels(
        &mut section,
        vec![
            ("audio-title", "Volume Mixer".to_owned(), 15.0),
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
        snapshot.output_volume,
        20.0,
        91.0,
        270.0,
        9.0,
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
    append_control_button(
        &mut section,
        "audio-output-mute",
        if snapshot.output_muted {
            "Unmute"
        } else {
            "Mute"
        },
        302.0,
        82.0,
        60.0,
        27.0,
    );
    append_control_button(
        &mut section,
        "audio-input-mute",
        if snapshot.input_muted {
            "Unmute"
        } else {
            "Mute"
        },
        302.0,
        142.0,
        60.0,
        27.0,
    );

    if snapshot.streams.is_empty() {
        append_label_at(
            &mut section,
            "audio-streams-empty",
            "No active application streams",
            20.0,
            207.0,
            280.0,
            22.0,
        );
    } else {
        for (index, stream) in snapshot
            .streams
            .iter()
            .take(MAX_VISIBLE_AUDIO_STREAMS)
            .enumerate()
        {
            let y = 198.0 + index as f64 * 43.0;
            append_label_at(
                &mut section,
                &format!("audio-stream-{index}"),
                format!(
                    "{} · {:.0}%",
                    stream.name,
                    stream.volume.clamp(0.0, 1.0) * 100.0
                ),
                20.0,
                y,
                275.0,
                20.0,
            );
            append_progress(
                &mut section,
                &format!("audio-stream-volume-{index}"),
                stream.volume,
                20.0,
                y + 22.0,
                270.0,
                8.0,
            );
            append_control_button(
                &mut section,
                &format!("audio-stream-mute-{index}"),
                if stream.muted { "Unmute" } else { "Mute" },
                302.0,
                y + 3.0,
                60.0,
                25.0,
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
    window.sections.push(section);
    window
}

fn bluetooth_window(snapshot: &BluetoothSnapshot) -> GuiWindow {
    let dimensions =
        WindowDimensions::new(BLUETOOTH_PANEL_WIDTH as f64, BLUETOOTH_PANEL_HEIGHT as f64);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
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
            .take(MAX_VISIBLE_BLUETOOTH_DEVICES)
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
    window.sections.push(section);
    window
}

fn default_audio_device_name<'a>(
    devices: &'a [library::models::AudioDevice],
    default_id: Option<u32>,
) -> Option<&'a str> {
    devices
        .iter()
        .find(|device| Some(device.id) == default_id)
        .map(|device| device.name.as_str())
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
    label.font_size = 12.0;
    section.elements.push(WindowElement::Label(label));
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
    let volume = ((x - 20.0) / 270.0).clamp(0.0, 1.0) as f32;
    match target {
        AudioSliderTarget::Output => snapshot
            .default_output
            .map(|node_id| AudioAction::SetOutputVolume { node_id, volume }),
        AudioSliderTarget::Input => snapshot
            .default_input
            .map(|node_id| AudioAction::SetInputVolume { node_id, volume }),
        AudioSliderTarget::Stream(node_id) => {
            Some(AudioAction::SetStreamVolume { node_id, volume })
        }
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

fn short_address(address: Option<&str>) -> String {
    let Some(address) = address else {
        return "Unavailable".to_owned();
    };
    let mut chars = address.chars();
    let shortened = chars.by_ref().take(40).collect::<String>();
    if chars.next().is_some() {
        format!("{shortened}…")
    } else {
        shortened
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
    let mut theme = GuiTheme::default();
    theme.window = wgpu_api::Color::rgba(0.055, 0.067, 0.086, 0.0);
    theme.surface = wgpu_api::Color::rgba(0.105, 0.13, 0.17, 0.0);
    theme.text = wgpu_api::Color::rgba(0.91, 0.94, 0.98, 1.0);
    theme.muted_text = wgpu_api::Color::rgba(0.67, 0.73, 0.80, 1.0);
    theme.accent = wgpu_api::Color::rgba(0.32, 0.72, 0.98, 1.0);
    theme.highlight = wgpu_api::Color::rgba(0.18, 0.25, 0.33, 1.0);
    theme.selected = wgpu_api::Color::rgba(0.12, 0.20, 0.28, 1.0);
    theme.border = wgpu_api::Color::rgba(0.20, 0.25, 0.32, 0.78);
    theme
}

fn panel_background_pixels(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![0; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let coverage = rounded_rect_coverage(
                x as f64 + 0.5,
                y as f64 + 0.5,
                width as f64,
                height as f64,
                PANEL_CORNER_RADIUS,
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
    fn spawn(sender: SyncSender<Option<String>>, notify_fd: Arc<OwnedFd>) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("keyboard-layout-monitor".to_owned())
            .spawn(move || keyboard_monitor_loop(sender, notify_fd, worker_stop))?;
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

fn keyboard_monitor_loop(
    sender: SyncSender<Option<String>>,
    notify_fd: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
) {
    let mut child = match Command::new("xkb-monitor")
        .arg("-n")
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
    if helper_failed || stop.load(Ordering::Acquire) {
        if last_layout.is_some() {
            send_keyboard_update(&sender, &notify_fd, None);
        }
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
        }
    }

    fn remove_capability(
        &mut self,
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: WlSeat,
        _capability: Capability,
    ) {
        self.audio_dragging = false;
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

        for event in events {
            if event.surface.id() != surface_id {
                if matches!(event.kind, PointerEventKind::Leave { .. }) {
                    self.audio_dragging = false;
                }
                continue;
            }
            match &event.kind {
                PointerEventKind::Press {
                    button: BUTTON_LEFT,
                    ..
                } => self.handle_pointer_press(event.position.0, event.position.1),
                PointerEventKind::Motion { .. } => {
                    self.handle_pointer_motion(event.position.0, event.position.1)
                }
                PointerEventKind::Release {
                    button: BUTTON_LEFT,
                    ..
                }
                | PointerEventKind::Leave { .. } => self.audio_dragging = false,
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
smithay_client_toolkit::delegate_pointer!(StatusWidget);
smithay_client_toolkit::delegate_dmabuf!(StatusWidget);

#[cfg(test)]
mod tests {
    use super::{
        audio_action_at, audio_slider_action, audio_window, bluetooth_action_at, bluetooth_window,
        format_rate, keyboard_window, network_window, normalize_layout_label, StatusWidgetKind,
    };
    use library::app::network::{NetworkFaults, NetworkSnapshot};
    use library::gui::WindowElement;
    use library::models::{
        AudioAction, AudioDevice, AudioSnapshot, AudioStream, BluetoothAction, BluetoothDevice,
        BluetoothSnapshot,
    };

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
        assert_eq!(StatusWidgetKind::Network.dimensions().width, 360.0);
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
    }

    #[test]
    fn keyboard_panel_reports_unavailable_without_a_live_helper() {
        let window = keyboard_window(None);
        assert!(window.sections[0].elements.iter().any(|element| {
            matches!(element, WindowElement::Label(label) if label.text.contains("Unavailable"))
        }));
        assert_eq!(StatusWidgetKind::Keyboard.dimensions().height, 154.0);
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
        assert!(labels.contains(&"Browser · 75%"));
        assert_eq!(StatusWidgetKind::AudioMixer.dimensions().width, 380.0);
    }

    #[test]
    fn audio_slider_and_mute_controls_target_the_selected_nodes() {
        let snapshot = sample_audio();
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 94.0),
            Some(AudioAction::SetOutputVolume { node_id: 42, volume }) if (volume - 0.5).abs() < 0.01
        ));
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 154.0),
            Some(AudioAction::SetInputVolume { node_id: 7, volume }) if (volume - 0.5).abs() < 0.01
        ));
        assert!(matches!(
            audio_slider_action(&snapshot, 155.0, 225.0),
            Some(AudioAction::SetStreamVolume { node_id: 99, volume }) if (volume - 0.5).abs() < 0.01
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
        assert_eq!(StatusWidgetKind::Bluetooth.dimensions().height, 360.0);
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
}
