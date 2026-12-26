//! Standalone Wayland layer-shell panel for mounted storage and capacity.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;

use anyhow::{Context, Result};
use library::config::{DockConfig, MountedVolumesWidgetConfig};
use library::geometry::Point;
use library::gui::{
    build_draw_commands, Button, ButtonClickBehavior, CustomTexture, GuiTheme, GuiVisualState,
    GuiWindow, Image, Label, ProgressBar, ProgressBarOrientation, WindowDimensions, WindowElement,
    WindowSection,
};
use library::services::mounted_volumes::{
    format_bytes, spawn_mounted_volume_monitor, MountedVolume, VolumeKind,
};
use library::widget_config::{load_widget_settings, user_widget_config_path};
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

#[path = "shared/widget_placement.rs"]
mod widget_placement;
#[path = "shared/widget_style.rs"]
mod widget_style;

const PANEL_WIDTH: u32 = 420;
const PANEL_HEIGHT: u32 = 360;
const PANEL_MARGIN: i32 = 12;
const MAX_VISIBLE_VOLUMES: usize = 5;
const UI_SCALE: f64 = 1.5;
const HORIZONTAL_SCALE: f64 = PANEL_WIDTH as f64 / 240.0;
const ROW_TOP: f64 = 27.0 * UI_SCALE;
const ROW_HEIGHT: f64 = 42.0 * UI_SCALE;
const MAX_IN_FLIGHT_BUFFERS: usize = 3;
const ICON_SIZE: u32 = 36;
const ICON_LEFT: f64 = 7.0 * HORIZONTAL_SCALE;
const CONTENT_LEFT: f64 = ICON_LEFT + ICON_SIZE as f64 + 10.0;
const PANEL_BACKGROUND_TEXTURE: &str = "volume-panel-background";
const PROGRESS_TRACK_TEXTURE: &str = "volume-progress-track";
const PANEL_CORNER_RADIUS: f64 = 12.0 * UI_SCALE;
const PANEL_BORDER_WIDTH: f64 = 1.0 * UI_SCALE;
const SCROLLBAR_WIDTH: f64 = 4.0 * HORIZONTAL_SCALE;
const SCROLLBAR_RIGHT_MARGIN: f64 = 4.0 * HORIZONTAL_SCALE;
const SCROLLBAR_MIN_THUMB_HEIGHT: f64 = 16.0 * UI_SCALE;
const CONTENT_WIDTH: f64 =
    PANEL_WIDTH as f64 - CONTENT_LEFT - SCROLLBAR_WIDTH - SCROLLBAR_RIGHT_MARGIN;
const USAGE_BAR_WIDTH: f64 = 185.0 * HORIZONTAL_SCALE;
const VOLUME_TITLE_MAX_CHARS: usize = 64;
const DOUBLE_CLICK_INTERVAL_MS: u32 = 400;
const CLICK_DRAG_THRESHOLD_SQUARED: f64 = 25.0;
const BTN_LEFT: u32 = 0x110;
const VOLUME_DISK_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/volume-widget/drive-harddisk.svg"
));
const VOLUME_REMOTE_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/volume-widget/icloud.svg"
));
fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("creating the renderer runtime")?;
    let renderer = runtime
        .block_on(wgpu_api::Renderer::new())
        .map_err(|error| anyhow::anyhow!("initializing GPU renderer: {error}"))?;
    library::services::resource_monitor::start_resource_monitor();

    let connection = Connection::connect_to_env().context("connecting to the Wayland display")?;
    let (globals, mut event_queue) = registry_queue_init::<VolumeWidget>(&connection)
        .context("initializing the Wayland registry")?;
    let qh = event_queue.handle();
    let settings = load_widget_settings("volume-widget");
    let has_widget_override =
        user_widget_config_path("volume-widget").is_some_and(|path| path.is_file());
    let widget_config = if has_widget_override {
        settings.mounted_volumes_widget.unwrap_or_default()
    } else {
        DockConfig::load().mounted_volumes_widget
    };
    let event_fd = Arc::new(create_eventfd()?);
    let (volume_tx, volume_rx) = mpsc::sync_channel(1);
    let scan_interval = std::time::Duration::from_millis(widget_config.refresh_interval_ms);
    let volume_monitor =
        spawn_mounted_volume_monitor(volume_tx, Arc::clone(&event_fd), scan_interval)
            .context("starting the mounted-volume monitor")?;

    let mut widget = VolumeWidget::new(&globals, &qh, renderer, widget_config)?;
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

    let raw_surface = widget.compositor_state.create_surface(&qh);
    let layer = widget.layer_shell.create_layer_surface(
        &qh,
        raw_surface,
        Layer::Top,
        Some("mounted-volumes"),
        Some(&output),
    );
    layer.set_size(PANEL_WIDTH, PANEL_HEIGHT);
    widget_placement::configure_layer_position(
        &layer,
        settings.panel_margin.unwrap_or(PANEL_MARGIN),
    );
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(
        smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
    );
    layer.wl_surface().commit();
    widget.layer_surface = Some(layer);

    while !widget.closed {
        event_queue.dispatch_pending(&mut widget)?;
        if widget.take_refresh_request() {
            volume_monitor.request_refresh();
        }
        drain_volume_updates(&volume_rx, &mut widget);
        if widget.closed {
            break;
        }
        widget.render_if_needed(&qh)?;
        connection.flush()?;

        let Some(read_guard) = connection.prepare_read() else {
            continue;
        };
        let connection_fd = read_guard.connection_fd();
        let mut fds = [
            libc::pollfd {
                fd: connection_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: event_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let poll_result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if poll_result < 0 {
            let error = std::io::Error::last_os_error();
            drop(read_guard);
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("waiting for Wayland or volume-monitor events");
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!(
                "Wayland connection closed while the widget was running"
            ));
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!("volume monitor eventfd became unavailable"));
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

struct VolumeWidget {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    layer_shell: LayerShell,
    seat_state: SeatState,
    dmabuf_state: DmabufState,
    layer_surface: Option<LayerSurface>,
    renderer: wgpu_api::Renderer,
    font_family: Option<&'static str>,
    textures: HashMap<String, wgpu_api::TextureId>,
    config: MountedVolumesWidgetConfig,
    volumes: Vec<MountedVolume>,
    status: String,
    scroll_offset: usize,
    scroll_remainder: i32,
    scrollbar_drag_offset: Option<f64>,
    pressed_volume: Option<(String, (f64, f64))>,
    pressed_control: Option<HeaderControl>,
    hovered_control: Option<HeaderControl>,
    refresh_requested: bool,
    last_volume_click: Option<(String, u32)>,
    in_flight: HashMap<ObjectId, WlBuffer>,
    output_id: Option<ObjectId>,
    configured: bool,
    redraw_pending: bool,
    closed: bool,
}

impl VolumeWidget {
    fn new(
        globals: &wayland_client::globals::GlobalList,
        qh: &QueueHandle<Self>,
        mut renderer: wgpu_api::Renderer,
        config: MountedVolumesWidgetConfig,
    ) -> Result<Self> {
        let registry_state = RegistryState::new(globals);
        let compositor_state =
            CompositorState::bind(globals, qh).context("binding wl_compositor")?;
        let output_state = OutputState::new(globals, qh);
        let layer_shell = LayerShell::bind(globals, qh)
            .context("binding wlr-layer-shell; this compositor must support it")?;
        let seat_state = SeatState::new(globals, qh);
        let dmabuf_state = DmabufState::new(globals, qh);
        let font_family = widget_style::register_font(&mut renderer);
        let textures = upload_volume_icons(&mut renderer)?;

        Ok(Self {
            registry_state,
            compositor_state,
            output_state,
            layer_shell,
            seat_state,
            dmabuf_state,
            layer_surface: None,
            renderer,
            font_family,
            textures,
            config,
            volumes: Vec::new(),
            status: "Scanning mounted filesystems…".to_owned(),
            scroll_offset: 0,
            scroll_remainder: 0,
            scrollbar_drag_offset: None,
            pressed_volume: None,
            pressed_control: None,
            hovered_control: None,
            refresh_requested: false,
            last_volume_click: None,
            in_flight: HashMap::new(),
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

        let window = volume_window(
            &self.volumes,
            &self.status,
            self.scroll_offset,
            &self.config,
        );
        let mut theme = GuiTheme::default();
        theme.window = wgpu_api::Color::rgba(0.0, 0.0, 0.0, 0.0);
        theme.surface = wgpu_api::Color::rgba(0.0, 0.0, 0.0, 0.0);
        theme.muted_text = wgpu_api::Color::rgba(0.66, 0.70, 0.77, 1.0);
        theme.accent = widget_style::green();
        theme.button = gui_color(&self.config.button_color);
        theme.highlight = gui_color(&self.config.button_hover_color);
        theme.text = wgpu_api::Color::rgba(0.94, 0.95, 0.98, 1.0);
        theme.border = wgpu_api::Color::rgba(0.0, 0.0, 0.0, 0.0);
        let visual = GuiVisualState {
            hovered: self
                .hovered_control
                .map(header_control_id)
                .map(str::to_owned),
            pressed: self
                .pressed_control
                .map(header_control_id)
                .map(str::to_owned),
            ..GuiVisualState::default()
        };
        let mut commands = build_draw_commands(&window, &visual, &theme, |key| {
            self.textures.get(key).copied()
        })
        .map_err(|errors| anyhow::anyhow!("validating volume widget model: {errors:?}"))?;
        apply_volume_widget_style(&mut commands, self.font_family);
        let export = self
            .renderer
            .render_to_dmabuf_scaled(PANEL_WIDTH, PANEL_HEIGHT, 1.0, &commands)
            .map_err(|error| anyhow::anyhow!("rendering volume widget: {error}"))?;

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
            PANEL_WIDTH as i32,
            PANEL_HEIGHT as i32,
            export.fourcc as u32,
            wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
        );

        let layer = self
            .layer_surface
            .as_ref()
            .context("layer surface is not initialized")?;
        let surface = layer.wl_surface();
        surface.set_buffer_scale(1);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, PANEL_WIDTH as i32, PANEL_HEIGHT as i32);
        surface.commit();
        self.in_flight.insert(buffer.id(), buffer);
        self.redraw_pending = false;
        Ok(())
    }

    fn apply_snapshot(&mut self, update: Result<Vec<MountedVolume>, String>) {
        match update {
            Ok(volumes) => {
                self.status.clear();
                self.volumes = volumes;
                self.scroll_offset = self
                    .scroll_offset
                    .min(self.volumes.len().saturating_sub(MAX_VISIBLE_VOLUMES));
                if self.volumes.len() <= MAX_VISIBLE_VOLUMES {
                    self.scrollbar_drag_offset = None;
                }
            }
            Err(error) => {
                self.status = format!("Mount scan failed: {}", shorten(&error, 36));
            }
        }
        self.redraw_pending = true;
    }

    /// Returns and clears the queued refresh-button request for the monitor thread.
    fn take_refresh_request(&mut self) -> bool {
        std::mem::take(&mut self.refresh_requested)
    }

    fn begin_scrollbar_drag(&mut self, position: (f64, f64)) -> bool {
        let Some(scrollbar) = scrollbar_geometry(self.volumes.len(), self.scroll_offset) else {
            return false;
        };
        if position.0 < scrollbar.x
            || position.0 > scrollbar.x + scrollbar.width
            || position.1 < scrollbar.track_y
            || position.1 > scrollbar.track_y + scrollbar.track_height
        {
            return false;
        }

        self.scrollbar_drag_offset = Some(
            if position.1 >= scrollbar.thumb_y
                && position.1 <= scrollbar.thumb_y + scrollbar.thumb_height
            {
                position.1 - scrollbar.thumb_y
            } else {
                scrollbar.thumb_height * 0.5
            },
        );
        self.update_scrollbar_drag(position.1);
        true
    }

    fn update_scrollbar_drag(&mut self, pointer_y: f64) {
        let (Some(drag_offset), Some(scrollbar)) = (
            self.scrollbar_drag_offset,
            scrollbar_geometry(self.volumes.len(), self.scroll_offset),
        ) else {
            return;
        };
        let thumb_range = (scrollbar.track_height - scrollbar.thumb_height).max(0.0);
        let max_offset = self.volumes.len().saturating_sub(MAX_VISIBLE_VOLUMES);
        let thumb_top = (pointer_y - drag_offset - scrollbar.track_y).clamp(0.0, thumb_range);
        let new_offset = if thumb_range > 0.0 {
            (thumb_top / thumb_range * max_offset as f64).round() as usize
        } else {
            0
        };
        if new_offset != self.scroll_offset {
            self.scroll_offset = new_offset.min(max_offset);
            self.redraw_pending = true;
        }
    }
}

fn drain_volume_updates(
    receiver: &mpsc::Receiver<Result<Vec<MountedVolume>, String>>,
    widget: &mut VolumeWidget,
) {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(update) => latest = Some(update),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    if let Some(update) = latest {
        widget.apply_snapshot(update);
    }
}

fn volume_window(
    volumes: &[MountedVolume],
    status: &str,
    scroll_offset: usize,
    config: &MountedVolumesWidgetConfig,
) -> GuiWindow {
    let panel_width = PANEL_WIDTH as f64;
    let panel_height = PANEL_HEIGHT as f64;
    let mut window = GuiWindow::new(
        Point::new(0.0, 0.0),
        WindowDimensions::new(panel_width, panel_height),
    );
    window.id = Some("mounted-volumes".to_owned());
    window.texture = Some(CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new(
        "volume-content",
        Point::new(0.0, 0.0),
        WindowDimensions::new(panel_width, panel_height),
    );
    section.elements.push(WindowElement::Label(label(
        "volume-heading",
        if status.is_empty() {
            if volumes.len() > MAX_VISIBLE_VOLUMES {
                format!("Mounted drives ({}) · scroll", volumes.len())
            } else {
                format!("Mounted drives ({})", volumes.len())
            }
        } else {
            "Mounted drives".to_owned()
        },
        9.0 * HORIZONTAL_SCALE,
        4.0 * UI_SCALE,
        header_title_width(config),
        18.0 * UI_SCALE,
        13.0 * UI_SCALE,
    )));
    add_header_button(&mut section, HeaderControl::Refresh, config);
    add_header_button(&mut section, HeaderControl::Close, config);

    if !status.is_empty() {
        section.elements.push(WindowElement::Label(label(
            "volume-status",
            status.to_owned(),
            9.0 * HORIZONTAL_SCALE,
            30.0 * UI_SCALE,
            222.0 * HORIZONTAL_SCALE,
            28.0 * UI_SCALE,
            9.0 * UI_SCALE,
        )));
    } else if volumes.is_empty() {
        section.elements.push(WindowElement::Label(label(
            "volume-empty",
            "No mounted drives".to_owned(),
            9.0 * HORIZONTAL_SCALE,
            32.0 * UI_SCALE,
            222.0 * HORIZONTAL_SCALE,
            20.0 * UI_SCALE,
            10.0 * UI_SCALE,
        )));
    } else {
        let visible_end = (scroll_offset + MAX_VISIBLE_VOLUMES).min(volumes.len());
        for (visible_row, volume) in volumes[scroll_offset..visible_end].iter().enumerate() {
            let row_y = ROW_TOP + visible_row as f64 * ROW_HEIGHT;
            let icon_key = icon_key(volume.kind);
            section.elements.push(WindowElement::Image(Image::new(
                format!("volume-icon-{}", volume.id),
                volume.name.clone(),
                Point::new(ICON_LEFT, row_y + 8.0 * UI_SCALE),
                WindowDimensions::new(ICON_SIZE as f64, ICON_SIZE as f64),
                icon_key,
            )));
            section.elements.push(WindowElement::Label(label(
                format!("volume-name-{}", volume.id),
                shorten(
                    &format!("{} | {}", volume.name, volume.mount_point),
                    VOLUME_TITLE_MAX_CHARS,
                ),
                CONTENT_LEFT,
                row_y + 2.0 * UI_SCALE,
                CONTENT_WIDTH,
                13.0 * UI_SCALE,
                11.0 * UI_SCALE,
            )));

            let (capacity_text, fraction) = match volume.capacity {
                Some(capacity) => (
                    format!(
                        "{} / {} used · {} free",
                        format_bytes(capacity.used_bytes),
                        format_bytes(capacity.total_bytes),
                        format_bytes(capacity.free_bytes)
                    ),
                    if capacity.total_bytes == 0 {
                        0.0
                    } else {
                        (capacity.used_bytes as f64 / capacity.total_bytes as f64).clamp(0.0, 1.0)
                    },
                ),
                None => ("Space information unavailable".to_owned(), 0.0),
            };
            section.elements.push(WindowElement::Label(label(
                format!("volume-capacity-{}", volume.id),
                shorten(&capacity_text, 42),
                CONTENT_LEFT,
                row_y + 16.0 * UI_SCALE,
                CONTENT_WIDTH,
                11.0 * UI_SCALE,
                8.5 * UI_SCALE,
            )));
            section.elements.push(WindowElement::Image(Image::new(
                format!("volume-usage-track-{}", volume.id),
                "",
                Point::new(CONTENT_LEFT, row_y + 31.0 * UI_SCALE),
                WindowDimensions::new(USAGE_BAR_WIDTH, 5.0 * UI_SCALE),
                PROGRESS_TRACK_TEXTURE,
            )));
            section
                .elements
                .push(WindowElement::ProgressBar(ProgressBar::new(
                    format!("volume-usage-{}", volume.id),
                    fraction,
                    Point::new(CONTENT_LEFT, row_y + 31.0 * UI_SCALE),
                    WindowDimensions::new(USAGE_BAR_WIDTH, 5.0 * UI_SCALE),
                )));
        }
        if let Some(scrollbar) = scrollbar_geometry(volumes.len(), scroll_offset) {
            section.elements.push(WindowElement::Image(Image::new(
                "volume-scroll-track",
                "",
                Point::new(scrollbar.x, scrollbar.track_y),
                WindowDimensions::new(scrollbar.width, scrollbar.track_height),
                PROGRESS_TRACK_TEXTURE,
            )));

            let mut thumb = ProgressBar::new(
                "volume-scroll-thumb",
                1.0,
                Point::new(scrollbar.x, scrollbar.thumb_y),
                WindowDimensions::new(scrollbar.width, scrollbar.thumb_height),
            );
            thumb.orientation = ProgressBarOrientation::Vertical;
            section.elements.push(WindowElement::ProgressBar(thumb));
        }
    }

    window.sections.push(section);
    window
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderControl {
    Refresh,
    Close,
}

fn header_control_id(control: HeaderControl) -> &'static str {
    match control {
        HeaderControl::Refresh => "volume-refresh",
        HeaderControl::Close => "volume-close",
    }
}

/// Returns the configured header-control bounds in logical panel coordinates.
fn header_control_rect(
    control: HeaderControl,
    config: &MountedVolumesWidgetConfig,
) -> Option<(f64, f64, f64, f64)> {
    let size = config.button_size as f64;
    let right = PANEL_WIDTH as f64 - 8.0;
    let has_close = config.close_button_enabled;
    let has_refresh = config.refresh_button_enabled;
    let x = match control {
        HeaderControl::Close if has_close => right - size,
        HeaderControl::Refresh if has_refresh => {
            right
                - size
                - if has_close {
                    config.button_gap as f64 + size
                } else {
                    0.0
                }
        }
        _ => return None,
    };
    Some((x, 4.0 * UI_SCALE, size, size))
}

/// Resolves header hit-testing from the same rectangles used by the renderer.
fn header_control_at(
    position: (f64, f64),
    config: &MountedVolumesWidgetConfig,
) -> Option<HeaderControl> {
    [HeaderControl::Refresh, HeaderControl::Close]
        .into_iter()
        .find(|control| {
            header_control_rect(*control, config).is_some_and(|(x, y, width, height)| {
                position.0 >= x
                    && position.0 < x + width
                    && position.1 >= y
                    && position.1 < y + height
            })
        })
}

fn header_title_width(config: &MountedVolumesWidgetConfig) -> f64 {
    let controls =
        usize::from(config.close_button_enabled) + usize::from(config.refresh_button_enabled);
    let controls_width = controls as f64 * config.button_size as f64
        + controls.saturating_sub(1) as f64 * config.button_gap as f64;
    let title_x = 9.0 * HORIZONTAL_SCALE;
    (PANEL_WIDTH as f64 - title_x - 16.0 - controls_width).max(0.0)
}

/// Adds a declarative header button; the Wayland host dispatches its action.
fn add_header_button(
    section: &mut WindowSection<WindowElement>,
    control: HeaderControl,
    config: &MountedVolumesWidgetConfig,
) {
    let Some((x, y, width, height)) = header_control_rect(control, config) else {
        return;
    };
    let (id, label) = match control {
        HeaderControl::Refresh => ("volume-refresh", "↻"),
        HeaderControl::Close => ("volume-close", "×"),
    };
    let mut button =
        Button::new(id, Point::new(x, y), WindowDimensions::new(width, height)).with_label(label);
    button.clickable = Some(ButtonClickBehavior::Bounce);
    section.elements.push(WindowElement::Button(button));
}

fn gui_color(color: &str) -> wgpu_api::Color {
    let (red, green, blue) = DockConfig::parse_hex_color(color);
    wgpu_api::Color::rgba(
        red as f32 / 255.0,
        green as f32 / 255.0,
        blue as f32 / 255.0,
        1.0,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollbarGeometry {
    x: f64,
    width: f64,
    track_y: f64,
    track_height: f64,
    thumb_y: f64,
    thumb_height: f64,
}

fn scrollbar_geometry(item_count: usize, scroll_offset: usize) -> Option<ScrollbarGeometry> {
    let max_offset = item_count.saturating_sub(MAX_VISIBLE_VOLUMES);
    if max_offset == 0 {
        return None;
    }

    let track_height = ROW_HEIGHT * MAX_VISIBLE_VOLUMES as f64;
    let thumb_height = (track_height * MAX_VISIBLE_VOLUMES as f64 / item_count as f64)
        .max(SCROLLBAR_MIN_THUMB_HEIGHT)
        .min(track_height);
    let thumb_range = (track_height - thumb_height).max(0.0);
    let offset_fraction = scroll_offset.min(max_offset) as f64 / max_offset as f64;

    Some(ScrollbarGeometry {
        x: PANEL_WIDTH as f64 - SCROLLBAR_RIGHT_MARGIN - SCROLLBAR_WIDTH,
        width: SCROLLBAR_WIDTH,
        track_y: ROW_TOP,
        track_height,
        thumb_y: ROW_TOP + offset_fraction * thumb_range,
        thumb_height,
    })
}

fn volume_row_at(
    position: (f64, f64),
    item_count: usize,
    scroll_offset: usize,
    status_visible: bool,
) -> Option<usize> {
    if status_visible
        || item_count == 0
        || position.0 < 0.0
        || position.0 >= PANEL_WIDTH as f64 - SCROLLBAR_RIGHT_MARGIN
        || position.1 < ROW_TOP
    {
        return None;
    }

    if scrollbar_geometry(item_count, scroll_offset).is_some_and(|scrollbar| {
        position.0 >= scrollbar.x && position.0 <= scrollbar.x + scrollbar.width
    }) {
        return None;
    }

    let offset = scroll_offset.min(item_count.saturating_sub(MAX_VISIBLE_VOLUMES));
    let visible_count = item_count.saturating_sub(offset).min(MAX_VISIBLE_VOLUMES);
    let relative_y = position.1 - ROW_TOP;
    if relative_y >= visible_count as f64 * ROW_HEIGHT {
        return None;
    }

    Some(offset + (relative_y / ROW_HEIGHT).floor() as usize)
}

fn record_volume_click(
    last_click: &mut Option<(String, u32)>,
    volume_id: &str,
    time_ms: u32,
) -> bool {
    let is_double_click = last_click
        .as_ref()
        .is_some_and(|(previous_id, previous_time)| {
            previous_id == volume_id
                && time_ms.wrapping_sub(*previous_time) <= DOUBLE_CLICK_INTERVAL_MS
        });

    if is_double_click {
        *last_click = None;
    } else {
        *last_click = Some((volume_id.to_owned(), time_ms));
    }
    is_double_click
}

fn open_mount_point(mount_point: &str) {
    if let Err(error) = mount_open_command(mount_point)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        tracing::warn!(mount_point, %error, "Could not open mounted volume in file manager");
    }
}

fn mount_open_command(mount_point: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(mount_point);
    command
}

fn label(
    id: impl Into<String>,
    text: impl Into<String>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    font_size: f64,
) -> Label {
    let mut label = Label::new(
        id,
        text,
        Point::new(x, y),
        WindowDimensions::new(width, height),
    );
    label.font_size = font_size;
    label
}

fn apply_volume_widget_style(commands: &mut [wgpu_api::DrawCommand], font_family: Option<&str>) {
    widget_style::apply_text_style(commands, font_family, volume_label_color);
}

fn volume_label_color(content: &str) -> Option<wgpu_api::Color> {
    match content {
        text if text.starts_with("Mounted drives") || text.contains(" | ") => {
            Some(widget_style::light_blue())
        }
        text if text.starts_with("Mount scan failed:")
            || text == "Space information unavailable" =>
        {
            Some(widget_style::red())
        }
        text if text.contains(" used · ") => Some(widget_style::green()),
        "Scanning mounted filesystems…" | "No mounted drives" => Some(widget_style::yellow()),
        _ => None,
    }
}

fn shorten(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut shortened = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() && max_chars > 0 {
        shortened.pop();
        shortened.push('…');
    }
    shortened
}

fn icon_key(kind: VolumeKind) -> &'static str {
    match kind {
        VolumeKind::Disk | VolumeKind::Removable | VolumeKind::Optical => "volume-disk",
        VolumeKind::Remote => "volume-remote",
    }
}

fn volume_icon_svg(kind: VolumeKind) -> &'static [u8] {
    match kind {
        VolumeKind::Disk | VolumeKind::Removable | VolumeKind::Optical => VOLUME_DISK_ICON_SVG,
        VolumeKind::Remote => VOLUME_REMOTE_ICON_SVG,
    }
}

fn upload_volume_icons(
    renderer: &mut wgpu_api::Renderer,
) -> Result<HashMap<String, wgpu_api::TextureId>> {
    let mut textures = HashMap::with_capacity(4);
    let panel_pixels = rounded_panel_pixels();
    let panel_texture = renderer
        .upload_texture_from_pixels_cached(
            PANEL_BACKGROUND_TEXTURE,
            &panel_pixels,
            PANEL_WIDTH,
            PANEL_HEIGHT,
        )
        .context("uploading the rounded volume panel background")?;
    textures.insert(PANEL_BACKGROUND_TEXTURE.to_owned(), panel_texture);
    let track_pixels = [31, 38, 50, 255];
    let track_texture = renderer
        .upload_texture_from_pixels_cached(PROGRESS_TRACK_TEXTURE, &track_pixels, 1, 1)
        .context("uploading the progress-track texture")?;
    textures.insert(PROGRESS_TRACK_TEXTURE.to_owned(), track_texture);
    for (key, kind) in [
        ("volume-disk", VolumeKind::Disk),
        ("volume-remote", VolumeKind::Remote),
    ] {
        let pixels = volume_icon_pixels(kind)?;
        let texture = renderer
            .upload_texture_from_pixels_cached(key, &pixels, ICON_SIZE, ICON_SIZE)
            .with_context(|| format!("uploading {key} icon texture"))?;
        textures.insert(key.to_owned(), texture);
    }
    Ok(textures)
}

fn rounded_panel_pixels() -> Vec<u8> {
    let mut pixels = vec![0; (PANEL_WIDTH * PANEL_HEIGHT * 4) as usize];
    let background = [14.0, 17.0, 22.0];
    let border = [71.0, 87.0, 110.0];
    let background_alpha = 0.97;

    for y in 0..PANEL_HEIGHT {
        for x in 0..PANEL_WIDTH {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let outer = rounded_rect_coverage(
                px,
                py,
                PANEL_WIDTH as f64,
                PANEL_HEIGHT as f64,
                PANEL_CORNER_RADIUS,
            );
            let inner = rounded_rect_coverage(
                px - PANEL_BORDER_WIDTH,
                py - PANEL_BORDER_WIDTH,
                PANEL_WIDTH as f64 - PANEL_BORDER_WIDTH * 2.0,
                PANEL_HEIGHT as f64 - PANEL_BORDER_WIDTH * 2.0,
                PANEL_CORNER_RADIUS - PANEL_BORDER_WIDTH,
            );
            let fill_coverage = inner * background_alpha;
            let border_coverage = (outer - inner).max(0.0);
            let alpha = fill_coverage + border_coverage;
            if alpha <= 0.0 {
                continue;
            }

            let index = ((y * PANEL_WIDTH + x) * 4) as usize;
            for channel in 0..3 {
                pixels[index + channel] = ((background[channel] * fill_coverage
                    + border[channel] * border_coverage)
                    / alpha)
                    .round() as u8;
            }
            pixels[index + 3] = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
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

fn volume_icon_pixels(kind: VolumeKind) -> Result<Vec<u8>> {
    use resvg::tiny_skia::{Pixmap, Transform};
    use resvg::usvg::{Options, Tree};

    let tree = Tree::from_data(volume_icon_svg(kind), &Options::default())
        .context("parsing a bundled mounted-volume SVG icon")?;
    let mut pixmap = Pixmap::new(ICON_SIZE, ICON_SIZE)
        .context("allocating a mounted-volume icon pixel buffer")?;
    let transform = Transform::from_scale(
        ICON_SIZE as f32 / tree.size().width(),
        ICON_SIZE as f32 / tree.size().height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(pixmap.data().to_vec())
}

fn create_eventfd() -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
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

impl RegistryHandler<Self> for VolumeWidget {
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

impl ProvidesRegistryState for VolumeWidget {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    smithay_client_toolkit::registry_handlers!(OutputState, SeatState);
}

impl CompositorHandler for VolumeWidget {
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

impl OutputHandler for VolumeWidget {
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

impl LayerShellHandler for VolumeWidget {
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

impl SeatHandler for VolumeWidget {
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
    }
}

impl PointerHandler for VolumeWidget {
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
            if matches!(event.kind, PointerEventKind::Leave { .. }) {
                self.scrollbar_drag_offset = None;
                self.pressed_volume = None;
                self.pressed_control = None;
                if self.hovered_control.take().is_some() {
                    self.redraw_pending = true;
                }
                self.last_volume_click = None;
                continue;
            }

            let event_on_surface = event.surface.id() == surface_id;
            if let PointerEventKind::Release {
                button: BTN_LEFT,
                time,
                ..
            } = &event.kind
            {
                self.scrollbar_drag_offset = None;
                if !event_on_surface {
                    self.pressed_volume = None;
                    self.pressed_control = None;
                    self.last_volume_click = None;
                    continue;
                }

                if let Some(pressed_control) = self.pressed_control.take() {
                    self.redraw_pending = true;
                    if header_control_at(event.position, &self.config) == Some(pressed_control) {
                        match pressed_control {
                            HeaderControl::Close => self.closed = true,
                            HeaderControl::Refresh => {
                                self.refresh_requested = true;
                                self.redraw_pending = true;
                            }
                        }
                    }
                    self.pressed_volume = None;
                    self.last_volume_click = None;
                    continue;
                }

                let pressed_volume = self.pressed_volume.take();
                let released_volume_id = volume_row_at(
                    event.position,
                    self.volumes.len(),
                    self.scroll_offset,
                    !self.status.is_empty(),
                )
                .and_then(|row| self.volumes.get(row))
                .map(|volume| volume.id.clone());

                if let (Some((pressed_id, press_position)), Some(released_id)) =
                    (pressed_volume, released_volume_id)
                {
                    let dx = event.position.0 - press_position.0;
                    let dy = event.position.1 - press_position.1;
                    if pressed_id == released_id
                        && dx * dx + dy * dy <= CLICK_DRAG_THRESHOLD_SQUARED
                        && record_volume_click(&mut self.last_volume_click, &released_id, *time)
                    {
                        if let Some(volume) =
                            self.volumes.iter().find(|volume| volume.id == released_id)
                        {
                            open_mount_point(&volume.mount_point);
                        }
                    }
                }
                continue;
            }

            if !event_on_surface {
                continue;
            }
            if matches!(event.kind, PointerEventKind::Motion { .. }) {
                let hovered_control = header_control_at(event.position, &self.config);
                if self.hovered_control != hovered_control {
                    self.hovered_control = hovered_control;
                    self.redraw_pending = true;
                }
            }
            match &event.kind {
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    if let Some(control) = header_control_at(event.position, &self.config) {
                        self.pressed_control = Some(control);
                        self.pressed_volume = None;
                        self.scrollbar_drag_offset = None;
                        self.last_volume_click = None;
                        self.redraw_pending = true;
                    } else if self.begin_scrollbar_drag(event.position) {
                        self.pressed_volume = None;
                    } else {
                        self.pressed_volume = volume_row_at(
                            event.position,
                            self.volumes.len(),
                            self.scroll_offset,
                            !self.status.is_empty(),
                        )
                        .and_then(|row| self.volumes.get(row))
                        .map(|volume| (volume.id.clone(), event.position));
                    }
                }
                PointerEventKind::Motion { .. } if self.scrollbar_drag_offset.is_some() => {
                    self.update_scrollbar_drag(event.position.1);
                }
                PointerEventKind::Motion { .. } => {
                    if self
                        .pressed_volume
                        .as_ref()
                        .is_some_and(|(_, press_position)| {
                            let dx = event.position.0 - press_position.0;
                            let dy = event.position.1 - press_position.1;
                            dx * dx + dy * dy > CLICK_DRAG_THRESHOLD_SQUARED
                        })
                    {
                        self.pressed_volume = None;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete
                    } else if vertical.value120 != 0 {
                        self.scroll_remainder =
                            self.scroll_remainder.saturating_add(vertical.value120);
                        let steps = self.scroll_remainder / 120;
                        self.scroll_remainder %= 120;
                        steps
                    } else {
                        vertical.absolute.round() as i32
                    };
                    if delta == 0 {
                        continue;
                    }
                    let max_offset = self.volumes.len().saturating_sub(MAX_VISIBLE_VOLUMES);
                    self.scroll_offset = if delta < 0 {
                        self.scroll_offset
                            .saturating_sub(delta.unsigned_abs() as usize)
                    } else {
                        self.scroll_offset
                            .saturating_add(delta as usize)
                            .min(max_offset)
                    };
                    self.redraw_pending = true;
                }
                _ => {}
            }
        }
    }
}

impl DmabufHandler for VolumeWidget {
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

smithay_client_toolkit::delegate_registry!(VolumeWidget);
smithay_client_toolkit::delegate_compositor!(VolumeWidget);
smithay_client_toolkit::delegate_layer!(VolumeWidget);
smithay_client_toolkit::delegate_output!(VolumeWidget);
smithay_client_toolkit::delegate_seat!(VolumeWidget);
smithay_client_toolkit::delegate_pointer!(VolumeWidget);
smithay_client_toolkit::delegate_dmabuf!(VolumeWidget);

#[cfg(test)]
mod tests {
    use super::widget_style;
    use super::{
        apply_volume_widget_style, header_control_at, header_control_rect, icon_key,
        mount_open_command, record_volume_click, rounded_panel_pixels, scrollbar_geometry, shorten,
        volume_icon_pixels, volume_icon_svg, volume_row_at, volume_window, HeaderControl,
        WindowElement, CONTENT_LEFT, CONTENT_WIDTH, DOUBLE_CLICK_INTERVAL_MS, ICON_LEFT, ICON_SIZE,
        MAX_VISIBLE_VOLUMES, PANEL_HEIGHT, PANEL_WIDTH, ROW_HEIGHT, ROW_TOP, USAGE_BAR_WIDTH,
        VOLUME_TITLE_MAX_CHARS,
    };
    use library::config::MountedVolumesWidgetConfig;
    use library::services::mounted_volumes::{MountedVolume, VolumeCapacity, VolumeKind};
    use std::ffi::OsStr;

    #[test]
    fn standalone_widget_model_shows_names_capacity_and_a_usage_meter() {
        let volume = MountedVolume {
            id: "/dev/sda1\n/run/media/user/Work".to_owned(),
            name: "Work".to_owned(),
            source: "/dev/sda1".to_owned(),
            mount_point: "/run/media/user/Work".to_owned(),
            filesystem: "ext4".to_owned(),
            capacity: Some(VolumeCapacity {
                total_bytes: 1000,
                used_bytes: 650,
                free_bytes: 350,
            }),
            kind: VolumeKind::Removable,
        };

        let config = MountedVolumesWidgetConfig::default();
        let window = volume_window(&[volume], "", 0, &config);
        assert_eq!(window.dimensions.width, 420.0);
        assert_eq!(window.dimensions.height, 360.0);
        let ids = window.sections[0]
            .elements
            .iter()
            .map(|element| element.id())
            .collect::<Vec<_>>();
        assert!(ids.contains(&"volume-name-/dev/sda1\n/run/media/user/Work"));
        assert!(ids.contains(&"volume-capacity-/dev/sda1\n/run/media/user/Work"));
        assert!(ids.contains(&"volume-usage-/dev/sda1\n/run/media/user/Work"));

        let title = window.sections[0]
            .elements
            .iter()
            .find(|element| element.id() == "volume-name-/dev/sda1\n/run/media/user/Work")
            .unwrap();
        let WindowElement::Label(title) = title else {
            panic!("volume title should be a label");
        };
        assert_eq!(title.text, "Work | /run/media/user/Work");
        assert_eq!(title.font_size, 16.5);
        assert_eq!(title.position.x, CONTENT_LEFT);
        assert_eq!(title.dimensions.width, CONTENT_WIDTH);
        assert!(CONTENT_LEFT + CONTENT_WIDTH <= PANEL_WIDTH as f64);

        let icon = window.sections[0]
            .elements
            .iter()
            .find(|element| element.id() == "volume-icon-/dev/sda1\n/run/media/user/Work")
            .unwrap();
        let WindowElement::Image(icon) = icon else {
            panic!("volume icon should be an image");
        };
        assert_eq!(icon.dimensions.width, 36.0);
        assert_eq!(icon.dimensions.height, 36.0);
        assert_eq!(CONTENT_LEFT - (ICON_LEFT + icon.dimensions.width), 10.0);

        let track = window.sections[0]
            .elements
            .iter()
            .find(|element| element.id() == "volume-usage-track-/dev/sda1\n/run/media/user/Work")
            .unwrap();
        let WindowElement::Image(track) = track else {
            panic!("volume usage track should be an image");
        };
        assert_eq!(track.position.x, CONTENT_LEFT);
        assert_eq!(track.dimensions.width, USAGE_BAR_WIDTH);
        assert!(track.dimensions.width <= CONTENT_WIDTH);
        assert_eq!(track.dimensions.height, 7.5);

        let bar = window.sections[0]
            .elements
            .iter()
            .find(|element| element.id() == "volume-usage-/dev/sda1\n/run/media/user/Work")
            .unwrap();
        let WindowElement::ProgressBar(bar) = bar else {
            panic!("volume usage meter should be a progress bar");
        };
        assert_eq!(bar.dimensions.width, USAGE_BAR_WIDTH);
        assert_eq!(bar.dimensions.height, 7.5);
    }

    #[test]
    fn mounted_volume_label_keeps_long_mount_paths_within_the_wider_panel() {
        let mount_point = "/home/resdon/Development/workspace";
        let volume = MountedVolume {
            id: "nvme0n1".to_owned(),
            name: "nvme0n1".to_owned(),
            source: "/dev/nvme0n1".to_owned(),
            mount_point: mount_point.to_owned(),
            filesystem: "ext4".to_owned(),
            capacity: None,
            kind: VolumeKind::Disk,
        };
        let window = volume_window(&[volume], "", 0, &MountedVolumesWidgetConfig::default());
        let label = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                WindowElement::Label(label) if label.id == "volume-name-nvme0n1" => Some(label),
                _ => None,
            })
            .expect("drive name label should be rendered");

        assert_eq!(label.text, format!("nvme0n1 | {mount_point}"));
        assert!(label.text.chars().count() < VOLUME_TITLE_MAX_CHARS);
        assert!(label.dimensions.width >= 340.0);
    }

    #[test]
    fn mounted_volume_widget_uses_final_draft_and_shared_status_colors() {
        let contents = [
            "Mounted drives (2)",
            "Work | /run/media/user/Work",
            "5 GiB / 10 GiB used · 5 GiB free",
            "No mounted drives",
            "Scanning mounted filesystems…",
            "Mount scan failed: permission denied",
            "Space information unavailable",
            "ext4",
        ];
        let mut commands = contents
            .into_iter()
            .map(|content| wgpu_api::DrawCommand::Text {
                position: wgpu_api::Point::new(0.0, 0.0),
                content: content.to_owned(),
                font_size: 16.0,
                color: wgpu_api::Color::WHITE,
                align: 0.0,
            })
            .collect::<Vec<_>>();

        apply_volume_widget_style(&mut commands, Some(widget_style::FONT_FAMILY));

        let labels = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::TextWithFont {
                    content,
                    font_family,
                    color,
                    font_size,
                    ..
                } => (content.as_str(), font_family.as_str(), *color, *font_size),
                _ => panic!("expected named-font text command"),
            })
            .collect::<Vec<_>>();
        let blue = widget_style::light_blue();
        let green = widget_style::green();
        let yellow = widget_style::yellow();
        let red = widget_style::red();
        assert_eq!(labels[0].1, widget_style::FONT_FAMILY);
        assert_eq!(labels[0].2, blue);
        assert_eq!(labels[1].2, blue);
        assert_eq!(labels[2].2, green);
        assert_eq!(labels[3].2, yellow);
        assert_eq!(labels[4].2, yellow);
        assert_eq!(labels[5].2, red);
        assert_eq!(labels[6].2, red);
        assert_eq!(labels[7].2, wgpu_api::Color::WHITE);
        assert!(labels.iter().all(|label| label.3 == 16.0));
    }

    #[test]
    fn mounted_volume_widget_bundled_font_is_available() {
        let font_data = widget_style::font_data().expect("Final Draft font should be available");

        assert!(font_data.starts_with(b"OTTO") || font_data.starts_with(b"\0\x01\0\0"));
        assert_eq!(widget_style::FONT_FAMILY, "Final Draft");
    }

    #[test]
    fn volume_icons_use_the_bundled_local_and_remote_svg_assets() {
        let pixels = volume_icon_pixels(VolumeKind::Disk).unwrap();
        assert_eq!(pixels.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        let center =
            ((ICON_SIZE as usize / 2 * ICON_SIZE as usize + ICON_SIZE as usize / 2) * 4) as usize;
        assert_ne!(&pixels[center..center + 4], &[0, 0, 0, 0]);
        assert_eq!(
            volume_icon_svg(VolumeKind::Disk),
            volume_icon_svg(VolumeKind::Removable)
        );
        assert_eq!(
            volume_icon_svg(VolumeKind::Disk),
            volume_icon_svg(VolumeKind::Optical)
        );
        assert_eq!(
            volume_icon_svg(VolumeKind::Remote),
            super::VOLUME_REMOTE_ICON_SVG
        );
        assert_ne!(pixels, volume_icon_pixels(VolumeKind::Remote).unwrap());
        assert_eq!(icon_key(VolumeKind::Remote), "volume-remote");
        assert_eq!(icon_key(VolumeKind::Disk), "volume-disk");
    }

    #[test]
    fn long_volume_labels_are_truncated_without_splitting_utf8() {
        assert_eq!(shorten("System drive", 28), "System drive");
        assert_eq!(shorten("Очень длинное название диска", 10), "Очень дли…");
    }

    #[test]
    fn scrollbar_is_hidden_when_all_volumes_fit_and_tracks_scroll_offset() {
        assert!(scrollbar_geometry(MAX_VISIBLE_VOLUMES, 0).is_none());

        let start = scrollbar_geometry(10, 0).unwrap();
        let end = scrollbar_geometry(10, usize::MAX).unwrap();

        assert!(start.thumb_height < start.track_height);
        assert_eq!(start.thumb_y, start.track_y);
        assert!(end.thumb_y + end.thumb_height <= end.track_y + end.track_height);
        assert!(end.thumb_y > start.thumb_y);
    }

    #[test]
    fn volume_window_adds_scrollbar_only_when_rows_overflow() {
        let volumes = (0..=MAX_VISIBLE_VOLUMES)
            .map(|index| MountedVolume {
                id: format!("volume-{index}"),
                name: format!("Volume {index}"),
                source: format!("/dev/test{index}"),
                mount_point: format!("/mnt/test{index}"),
                filesystem: "ext4".to_owned(),
                capacity: None,
                kind: VolumeKind::Disk,
            })
            .collect::<Vec<_>>();

        let window = volume_window(&volumes, "", 0, &MountedVolumesWidgetConfig::default());
        let ids = window.sections[0]
            .elements
            .iter()
            .map(|element| element.id())
            .collect::<Vec<_>>();

        assert!(ids.contains(&"volume-scroll-track"));
        assert!(ids.contains(&"volume-scroll-thumb"));
    }

    #[test]
    fn header_buttons_render_and_use_matching_pointer_hit_regions() {
        let config = MountedVolumesWidgetConfig::default();
        let window = volume_window(&[], "", 0, &config);
        let elements = &window.sections[0].elements;
        let refresh = elements
            .iter()
            .find(|element| element.id() == "volume-refresh")
            .expect("refresh control should render");
        let WindowElement::Button(refresh) = refresh else {
            panic!("refresh control should be a button");
        };
        assert_eq!(refresh.label, "↻");

        let close = elements
            .iter()
            .find(|element| element.id() == "volume-close")
            .expect("close control should render");
        let WindowElement::Button(close) = close else {
            panic!("close control should be a button");
        };
        assert_eq!(close.label, "×");

        for control in [HeaderControl::Refresh, HeaderControl::Close] {
            let (x, y, width, height) = header_control_rect(control, &config).unwrap();
            assert_eq!(
                header_control_at((x + width / 2.0, y + height / 2.0), &config),
                Some(control)
            );
        }
    }

    #[test]
    fn disabled_header_controls_are_not_rendered_or_hit_testable() {
        let config = MountedVolumesWidgetConfig {
            close_button_enabled: false,
            refresh_button_enabled: false,
            ..MountedVolumesWidgetConfig::default()
        };
        let window = volume_window(&[], "", 0, &config);
        assert!(window.sections[0]
            .elements
            .iter()
            .all(|element| { element.id() != "volume-refresh" && element.id() != "volume-close" }));
        assert_eq!(header_control_at((270.0, 10.0), &config), None);
    }

    #[test]
    fn panel_background_has_antialiased_rounded_transparent_corners() {
        let pixels = rounded_panel_pixels();
        assert_eq!(pixels.len(), (PANEL_WIDTH * PANEL_HEIGHT * 4) as usize);
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        let center = ((PANEL_HEIGHT as usize / 2 * PANEL_WIDTH as usize + PANEL_WIDTH as usize / 2)
            * 4) as usize;
        assert_eq!(&pixels[center..center + 4], &[14, 17, 22, 247]);
    }

    #[test]
    fn volume_rows_map_visible_coordinates_through_the_scroll_offset() {
        assert_eq!(volume_row_at((100.0, ROW_TOP), 8, 2, false), Some(2));
        assert_eq!(
            volume_row_at((100.0, ROW_TOP + 4.0 * ROW_HEIGHT), 8, 2, false),
            Some(6)
        );
        assert_eq!(
            volume_row_at((100.0, ROW_TOP + 5.0 * ROW_HEIGHT), 8, 2, false),
            None
        );
        assert_eq!(
            volume_row_at((PANEL_WIDTH as f64 - 7.0, ROW_TOP), 8, 2, false),
            None
        );
        assert_eq!(volume_row_at((100.0, ROW_TOP), 8, 2, true), None);
    }

    #[test]
    fn volume_double_click_requires_same_mount_within_wayland_time_window() {
        let mut last_click = None;
        assert!(!record_volume_click(&mut last_click, "/mnt/drive", 100));
        assert!(!record_volume_click(&mut last_click, "/mnt/other", 200));
        assert!(!record_volume_click(&mut last_click, "/mnt/drive", 300));
        assert!(record_volume_click(
            &mut last_click,
            "/mnt/drive",
            300 + DOUBLE_CLICK_INTERVAL_MS
        ));
        assert!(!record_volume_click(
            &mut last_click,
            "/mnt/drive",
            u32::MAX - 100
        ));
        assert!(record_volume_click(&mut last_click, "/mnt/drive", 50));
    }

    #[test]
    fn mount_open_uses_xdg_open_with_mount_path_as_a_single_argument() {
        let command = mount_open_command("/run/media/user/My Drive");
        assert_eq!(command.get_program(), OsStr::new("xdg-open"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsStr::new("/run/media/user/My Drive")]
        );
    }
}
