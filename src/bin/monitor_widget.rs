//! Standalone Wayland process and system-resource monitor.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use library::geometry::Point;
use library::gui::{
    build_draw_commands, Button, ButtonClickBehavior, CustomTexture, GuiTheme, GuiVisualState,
    GuiWindow, Label, ProgressBar, ProgressBarOrientation, Table, TableBorderSides, TableBorders,
    TableCellAlignment, TableColumn, TableLength, TableRow, TableScrollbarMode, WindowBorderStyle,
    WindowDimensions, WindowElement, WindowSection,
};
use library::services::system_monitor::{
    spawn_system_monitor, HostResourceMetrics, MonitoredApplication, SystemMonitorSnapshot,
    DEFAULT_REFRESH_INTERVAL,
};
use library::widget_config::{load_widget_settings, WidgetSettings};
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

const PANEL_WIDTH: u32 = 440;
const PANEL_HEIGHT: u32 = 284;
const PANEL_MARGIN: i32 = 12;
const PANEL_CORNER_RADIUS: f64 = 12.0;
const MAX_IN_FLIGHT_BUFFERS: usize = 3;
const PANEL_BACKGROUND_TEXTURE: &str = "monitor-panel-background";
const APP_ICON_TEXTURE_PREFIX: &str = "monitor-app-icon:";
const APP_ICON_SIZE: u32 = 20;
const APP_ICON_LEFT_PADDING: u32 = 4;
#[cfg(test)]
const APP_ICON_TEXT_GAP: u32 = 5;
const APP_ICON_LABEL_INDENT: &str = "\u{2002}\u{2002}\u{2002}\u{2002}";
const TABLE_ID: &str = "process-monitor-table";
const TABLE_X: f64 = 12.0;
const TABLE_Y: f64 = 54.0;
const TABLE_WIDTH: f64 = PANEL_WIDTH as f64 - TABLE_X * 2.0;
const TABLE_SCROLLBAR_WIDTH: f64 = 5.0;
const TABLE_HEADER_HEIGHT: f64 = 24.0;
const TABLE_ROW_HEIGHT: f64 = 28.0;
const VISIBLE_APPLICATION_ROWS: usize = 5;
const TABLE_ROW_VIEWPORT: f64 = TABLE_ROW_HEIGHT * VISIBLE_APPLICATION_ROWS as f64;
const TABLE_HEIGHT: f64 = TABLE_HEADER_HEIGHT + TABLE_ROW_VIEWPORT;
const FOOTER_ROW_SPACING: f64 = 18.0;
const FOOTER_ROW_HEIGHT: f64 = 18.0;
const FOOTER_TOP: f64 = TABLE_Y + TABLE_HEIGHT + 12.0;
const FOOTER_COLUMN_WIDTH: f64 = (PANEL_WIDTH as f64 - 32.0) / 3.0;
const SORT_INTERVAL: Duration = Duration::from_secs(1);
const BUTTON_LEFT: u32 = 0x110;
const CLOSE_BUTTON_ID: &str = "monitor-close";
const CLOSE_BUTTON_RECT: (f64, f64, f64, f64) = (PANEL_WIDTH as f64 - 48.0, 10.0, 30.0, 30.0);
const APP_NAME_COLUMN_WIDTH: u32 = 150;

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

fn apply_monitor_widget_style(commands: &mut [wgpu_api::DrawCommand], font_family: Option<&str>) {
    widget_style::apply_text_style(commands, font_family, monitor_label_color);
}

fn monitor_label_color(content: &str) -> Option<wgpu_api::Color> {
    if content.starts_with("System Monitor") {
        return Some(widget_style::light_blue());
    }
    let header = content.strip_suffix(" ·").unwrap_or(content);
    match header {
        "NAME" | "CPU" | "PSS" | "GPU" | "VRAM" => Some(widget_style::light_blue()),
        "KILL" => Some(widget_style::red()),
        "N/A" => Some(widget_style::yellow()),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortColumn {
    Name,
    Cpu,
    Ram,
    Gpu,
    Vram,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortDirection {
    Ascending,
    Descending,
}

impl SortDirection {
    fn toggle(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }

    fn gui_direction(self) -> library::gui::TableSortDirection {
        match self {
            Self::Ascending => library::gui::TableSortDirection::Ascending,
            Self::Descending => library::gui::TableSortDirection::Descending,
        }
    }
}

#[derive(Clone, Copy)]
struct ColumnSpec {
    key: Option<SortColumn>,
    id: &'static str,
    title: &'static str,
    width: f64,
}

const COLUMNS: [ColumnSpec; 6] = [
    ColumnSpec {
        key: Some(SortColumn::Name),
        id: "process-name",
        title: "NAME",
        width: APP_NAME_COLUMN_WIDTH as f64,
    },
    ColumnSpec {
        key: Some(SortColumn::Cpu),
        id: "process-cpu",
        title: "CPU",
        width: 46.0,
    },
    ColumnSpec {
        key: Some(SortColumn::Ram),
        id: "process-ram",
        title: "PSS",
        width: 60.0,
    },
    ColumnSpec {
        key: Some(SortColumn::Gpu),
        id: "process-gpu",
        title: "GPU",
        width: 48.0,
    },
    ColumnSpec {
        key: Some(SortColumn::Vram),
        id: "process-vram",
        title: "VRAM",
        width: 70.0,
    },
    ColumnSpec {
        key: None,
        id: "process-kill",
        title: "KILL",
        width: 37.0,
    },
];
const KILL_BUTTON_WIDTH: f64 = 29.0;
const KILL_BUTTON_HEIGHT: f64 = 20.0;

fn main() -> Result<()> {
    let settings = load_widget_settings("monitor-widget");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("creating the renderer runtime")?;
    let renderer = runtime
        .block_on(wgpu_api::Renderer::new())
        .map_err(|error| anyhow::anyhow!("initializing GPU renderer: {error}"))?;
    library::services::resource_monitor::start_resource_monitor();

    let connection = Connection::connect_to_env().context("connecting to the Wayland display")?;
    let (globals, mut event_queue) = registry_queue_init::<MonitorWidget>(&connection)
        .context("initializing the Wayland registry")?;
    let qh = event_queue.handle();
    let event_fd = Arc::new(create_eventfd()?);
    let (snapshot_tx, snapshot_rx) = mpsc::sync_channel(1);
    let refresh_interval = std::time::Duration::from_millis(
        settings
            .refresh_interval_ms
            .unwrap_or(DEFAULT_REFRESH_INTERVAL.as_millis() as u64),
    );
    let _monitor = spawn_system_monitor(snapshot_tx, Arc::clone(&event_fd), refresh_interval)
        .context("starting the system monitor")?;

    let mut widget = MonitorWidget::new(&globals, &qh, renderer, settings)?;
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
        Some("system-monitor"),
        Some(&output),
    );
    layer.set_size(PANEL_WIDTH, PANEL_HEIGHT);
    widget_placement::configure_layer_position(
        &layer,
        widget.settings.panel_margin.unwrap_or(PANEL_MARGIN),
    );
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(
        smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
    );
    layer.wl_surface().commit();
    widget.layer_surface = Some(layer);

    while !widget.closed {
        event_queue.dispatch_pending(&mut widget)?;
        drain_monitor_updates(&snapshot_rx, &mut widget);
        widget.apply_due_sort();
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
        let timeout = widget
            .sort_due_at
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
            .map(|duration| duration.as_millis().min(i32::MAX as u128) as i32)
            .unwrap_or(-1);
        let poll_result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if poll_result < 0 {
            let error = std::io::Error::last_os_error();
            drop(read_guard);
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("waiting for Wayland or system-monitor events");
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!(
                "Wayland connection closed while the monitor was running"
            ));
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(read_guard);
            return Err(anyhow::anyhow!("system-monitor eventfd became unavailable"));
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

struct MonitorWidget {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    layer_shell: LayerShell,
    seat_state: SeatState,
    dmabuf_state: DmabufState,
    layer_surface: Option<LayerSurface>,
    renderer: wgpu_api::Renderer,
    font_family: Option<&'static str>,
    settings: WidgetSettings,
    textures: HashMap<String, wgpu_api::TextureId>,
    failed_app_icons: HashSet<String>,
    snapshot: SystemMonitorSnapshot,
    scroll_offset: f64,
    scroll_remainder: i32,
    scrollbar_drag_offset: Option<f64>,
    active_sort: SortColumn,
    active_direction: SortDirection,
    requested_sort: SortColumn,
    requested_direction: SortDirection,
    sort_pending: bool,
    sort_due_at: Option<Instant>,
    pressed_column: Option<SortColumn>,
    hovered_column: Option<SortColumn>,
    hovered_row: Option<String>,
    pressed_kill: Option<String>,
    hovered_kill: Option<String>,
    pressed_close: bool,
    hovered_close: bool,
    in_flight: HashMap<ObjectId, WlBuffer>,
    output_id: Option<ObjectId>,
    configured: bool,
    redraw_pending: bool,
    closed: bool,
}

impl MonitorWidget {
    fn new(
        globals: &wayland_client::globals::GlobalList,
        qh: &QueueHandle<Self>,
        mut renderer: wgpu_api::Renderer,
        settings: WidgetSettings,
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
        let pixels = monitor_panel_background_pixels();
        let background = renderer
            .upload_texture_from_pixels_cached(
                PANEL_BACKGROUND_TEXTURE,
                &pixels,
                PANEL_WIDTH,
                PANEL_HEIGHT,
            )
            .context("uploading monitor panel background")?;
        let mut textures = HashMap::with_capacity(VISIBLE_APPLICATION_ROWS + 1);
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
            font_family,
            settings,
            textures,
            failed_app_icons: HashSet::new(),
            snapshot: SystemMonitorSnapshot::default(),
            scroll_offset: 0.0,
            scroll_remainder: 0,
            scrollbar_drag_offset: None,
            active_sort: SortColumn::Ram,
            active_direction: SortDirection::Descending,
            requested_sort: SortColumn::Ram,
            requested_direction: SortDirection::Descending,
            sort_pending: false,
            sort_due_at: None,
            pressed_column: None,
            hovered_column: None,
            hovered_row: None,
            pressed_kill: None,
            hovered_kill: None,
            pressed_close: false,
            hovered_close: false,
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
        self.sync_visible_app_icons();
        let window = monitor_window(
            &self.snapshot,
            self.requested_sort,
            self.requested_direction,
            self.scroll_offset,
            self.hovered_row.as_deref(),
            self.hovered_column,
            self.hovered_close,
            self.pressed_close,
        );
        let theme = monitor_theme();
        let visual = GuiVisualState {
            hovered: self
                .hovered_kill
                .as_deref()
                .map(kill_button_id)
                .or_else(|| self.hovered_column.map(sort_column_id).map(str::to_owned)),
            pressed: self
                .pressed_kill
                .as_deref()
                .map(kill_button_id)
                .or_else(|| self.pressed_close.then(|| CLOSE_BUTTON_ID.to_owned())),
            ..GuiVisualState::default()
        };
        let mut commands = build_draw_commands(&window, &visual, &theme, |key| {
            self.textures.get(key).copied()
        })
        .map_err(|errors| anyhow::anyhow!("validating monitor widget model: {errors:?}"))?;
        apply_monitor_widget_style(&mut commands, self.font_family);
        apply_font_scale(&mut commands, self.settings.font_scale.unwrap_or(1.0));
        let export = self
            .renderer
            .render_to_dmabuf_scaled(PANEL_WIDTH, PANEL_HEIGHT, 1.0, &commands)
            .map_err(|error| anyhow::anyhow!("rendering monitor widget: {error}"))?;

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
            .context("monitor layer surface is not initialized")?;
        let surface = layer.wl_surface();
        surface.set_buffer_scale(1);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, PANEL_WIDTH as i32, PANEL_HEIGHT as i32);
        surface.commit();
        self.in_flight.insert(buffer.id(), buffer);
        self.redraw_pending = false;
        Ok(())
    }

    fn sync_visible_app_icons(&mut self) {
        let visible_ids = visible_applications(&self.snapshot.applications, self.scroll_offset)
            .iter()
            .map(|application| application.id.clone())
            .collect::<HashSet<_>>();
        let stale_keys = self
            .textures
            .keys()
            .filter(|key| {
                key.strip_prefix(APP_ICON_TEXTURE_PREFIX)
                    .is_some_and(|app_id| !visible_ids.contains(app_id))
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            self.textures.remove(&key);
            self.renderer.remove_cached_texture(&key);
        }
        self.failed_app_icons
            .retain(|app_id| visible_ids.contains(app_id));

        for app_id in visible_ids {
            let key = app_icon_texture_key(&app_id);
            if self.textures.contains_key(&key) || self.failed_app_icons.contains(&app_id) {
                continue;
            }
            let texture_id = library::get_icon_path(&app_id)
                .and_then(|path| library::load_image_raw_rgba(&path, APP_ICON_SIZE))
                .and_then(|(width, height, rgba)| {
                    compose_app_icon_cell_pixels(width, height, &rgba)
                })
                .and_then(|pixels| {
                    self.renderer.upload_texture_from_pixels_cached(
                        &key,
                        &pixels,
                        APP_NAME_COLUMN_WIDTH,
                        TABLE_ROW_HEIGHT as u32,
                    )
                });
            if let Some(texture_id) = texture_id {
                self.textures.insert(key, texture_id);
            } else {
                self.failed_app_icons.insert(app_id);
            }
        }
    }

    fn apply_snapshot(&mut self, snapshot: SystemMonitorSnapshot) {
        self.snapshot = snapshot;
        sort_applications(
            &mut self.snapshot.applications,
            self.active_sort,
            self.active_direction,
        );
        self.clamp_scroll();
        self.redraw_pending = true;
    }

    fn request_sort(&mut self, column: SortColumn) {
        if self.requested_sort == column {
            self.requested_direction = self.requested_direction.toggle();
        } else {
            self.requested_sort = column;
            self.requested_direction = if column == SortColumn::Name {
                SortDirection::Ascending
            } else {
                SortDirection::Descending
            };
        }
        self.sort_pending = true;
        self.sort_due_at = Some(
            Instant::now()
                + std::time::Duration::from_millis(
                    self.settings
                        .sort_debounce_ms
                        .unwrap_or(SORT_INTERVAL.as_millis() as u64),
                ),
        );
        self.redraw_pending = true;
    }

    fn apply_due_sort(&mut self) {
        if !self.sort_pending || !self.sort_due_at.is_some_and(|due| Instant::now() >= due) {
            return;
        }
        self.active_sort = self.requested_sort;
        self.active_direction = self.requested_direction;
        sort_applications(
            &mut self.snapshot.applications,
            self.active_sort,
            self.active_direction,
        );
        self.sort_pending = false;
        self.sort_due_at = None;
        self.clamp_scroll();
        self.redraw_pending = true;
    }

    fn clamp_scroll(&mut self) {
        self.scroll_offset = self
            .scroll_offset
            .clamp(0.0, maximum_scroll(self.snapshot.applications.len()));
    }

    fn scroll_by_rows(&mut self, rows: i32) {
        if rows == 0 {
            return;
        }
        let next = (self.scroll_offset + rows as f64 * TABLE_ROW_HEIGHT)
            .clamp(0.0, maximum_scroll(self.snapshot.applications.len()));
        if (next - self.scroll_offset).abs() > f64::EPSILON {
            self.scroll_offset = next;
            self.redraw_pending = true;
        }
    }

    fn begin_scrollbar_drag(&mut self, position: (f64, f64)) -> bool {
        let Some(geometry) =
            scrollbar_geometry(self.snapshot.applications.len(), self.scroll_offset)
        else {
            return false;
        };
        if position.0 < geometry.x
            || position.0 > geometry.x + geometry.width
            || position.1 < geometry.track_y
            || position.1 > geometry.track_y + geometry.track_height
        {
            return false;
        }
        self.scrollbar_drag_offset = Some(
            if position.1 >= geometry.thumb_y
                && position.1 <= geometry.thumb_y + geometry.thumb_height
            {
                position.1 - geometry.thumb_y
            } else {
                geometry.thumb_height * 0.5
            },
        );
        self.update_scrollbar_drag(position.1);
        true
    }

    fn update_scrollbar_drag(&mut self, pointer_y: f64) {
        let (Some(drag_offset), Some(geometry)) = (
            self.scrollbar_drag_offset,
            scrollbar_geometry(self.snapshot.applications.len(), self.scroll_offset),
        ) else {
            return;
        };
        let thumb_range = (geometry.track_height - geometry.thumb_height).max(0.0);
        let overflow = maximum_scroll(self.snapshot.applications.len());
        let thumb_y = (pointer_y - drag_offset - geometry.track_y).clamp(0.0, thumb_range);
        let next = if thumb_range > 0.0 {
            thumb_y / thumb_range * overflow
        } else {
            0.0
        };
        if (next - self.scroll_offset).abs() > f64::EPSILON {
            self.scroll_offset = next;
            self.redraw_pending = true;
        }
    }

    fn terminate_application(&mut self, application_id: &str) {
        let Some(application) = self
            .snapshot
            .applications
            .iter()
            .find(|application| application.id == application_id)
        else {
            return;
        };
        let application_name = application.name.clone();
        let targets = termination_targets(&application.process_ids, std::process::id());
        for pid in targets {
            let Ok(pid) = libc::pid_t::try_from(pid) else {
                continue;
            };
            if unsafe { libc::kill(pid, libc::SIGTERM) } == -1 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    eprintln!(
                        "[MONITOR] failed to terminate {application_name} process {pid}: {error}"
                    );
                }
            }
        }
    }
}

fn drain_monitor_updates(
    receiver: &mpsc::Receiver<SystemMonitorSnapshot>,
    widget: &mut MonitorWidget,
) {
    let mut latest = None;
    loop {
        match receiver.try_recv() {
            Ok(snapshot) => latest = Some(snapshot),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    if let Some(snapshot) = latest {
        widget.apply_snapshot(snapshot);
    }
}

fn monitor_window(
    snapshot: &SystemMonitorSnapshot,
    sort: SortColumn,
    direction: SortDirection,
    scroll_offset: f64,
    hovered_application: Option<&str>,
    hovered_column: Option<SortColumn>,
    hovered_close: bool,
    pressed_close: bool,
) -> GuiWindow {
    let dimensions = WindowDimensions::new(PANEL_WIDTH as f64, PANEL_HEIGHT as f64);
    let mut window =
        GuiWindow::new(Point::new(0.0, 0.0), dimensions).with_corner_radius(PANEL_CORNER_RADIUS);
    window.id = Some("system-monitor".to_owned());
    window.texture = Some(CustomTexture::new(PANEL_BACKGROUND_TEXTURE));
    let mut section = WindowSection::new("monitor-content", Point::new(0.0, 0.0), dimensions);
    section.border_style = WindowBorderStyle::None;

    let sort_label = sort_title(sort);
    section.elements.push(WindowElement::Label(label(
        "monitor-title",
        format!(
            "System Monitor · {} apps · {sort_label} {direction} · 1s",
            snapshot.applications.len(),
            direction = sort_arrow(direction)
        ),
        16.0,
        14.0,
        PANEL_WIDTH as f64 - 84.0,
        28.0,
        13.0,
    )));

    let mut close = Button::new(
        CLOSE_BUTTON_ID,
        Point::new(CLOSE_BUTTON_RECT.0, CLOSE_BUTTON_RECT.1),
        WindowDimensions::new(CLOSE_BUTTON_RECT.2, CLOSE_BUTTON_RECT.3),
    )
    .with_label("");
    close.clickable = Some(ButtonClickBehavior::Bounce);
    if hovered_close || pressed_close {
        close.behavior.opacity = if pressed_close { 0.78 } else { 1.0 };
    }
    section.elements.push(WindowElement::Button(close));

    let mut table = Table::new(
        TABLE_ID,
        Point::new(TABLE_X, TABLE_Y),
        TableLength::new(
            WindowDimensions::new(TABLE_WIDTH, TABLE_HEIGHT),
            Some(WindowDimensions::new(TABLE_WIDTH, TABLE_HEIGHT)),
            false,
        ),
    );
    table.header_visible = true;
    table.selection_mode = library::gui::TableSelectionMode::None;
    table.borders = TableBorders::new(WindowBorderStyle::Full, 1.0);
    table.length.scrollbar = TableScrollbarMode::Never;
    table.row_gap = 0.0;
    table.column_gap = 0.0;
    for spec in COLUMNS {
        let mut column = TableColumn::new(
            spec.id,
            if spec.key.is_some() && hovered_column == spec.key {
                format!("{} ·", spec.title)
            } else {
                spec.title.to_owned()
            },
            spec.width,
            TABLE_HEADER_HEIGHT,
        );
        column.sort = if spec.key.is_some() {
            library::gui::TableSortMode::Enabled
        } else {
            library::gui::TableSortMode::Disabled
        };
        column.sort_direction = (spec.key == Some(sort)).then_some(direction.gui_direction());
        column.borders = TableBorders::new(WindowBorderStyle::Full, 1.0)
            .with_sides(TableBorderSides::Horizontal);
        column.alignment = if spec.key == Some(SortColumn::Name) {
            TableCellAlignment::Start
        } else {
            TableCellAlignment::Center
        };
        table.columns.push(column);
    }
    for (application_index, application) in
        visible_applications(&snapshot.applications, scroll_offset)
            .iter()
            .enumerate()
    {
        let app_name = format!("{APP_ICON_LABEL_INDENT}{}", shorten(&application.name, 18));
        let mut row = TableRow::new(
            format!("app-row-{application_index}-{}", application.id),
            TABLE_WIDTH,
            TABLE_ROW_HEIGHT,
        );
        row.borders = Some(if hovered_application == Some(application.id.as_str()) {
            TableBorders::new(WindowBorderStyle::Dashed, 1.0)
        } else {
            TableBorders::new(WindowBorderStyle::Full, 1.0).with_sides(TableBorderSides::Horizontal)
        });
        row.cells = vec![
            app_name,
            format!("{:.1}%", application.cpu_percent),
            application
                .ram_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "N/A".to_owned()),
            format_percent(application.gpu_percent),
            application
                .vram_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "N/A".to_owned()),
            String::new(),
        ];
        row.cell_textures = vec![None; row.cells.len()];
        row.cell_textures[0] = Some(CustomTexture::new(app_icon_texture_key(&application.id)));
        row.properties.enabled = true;
        table.rows.push(row);
    }
    section.elements.push(WindowElement::Table(table));
    for (row_index, application) in visible_applications(&snapshot.applications, scroll_offset)
        .iter()
        .enumerate()
    {
        let (x, y, width, height) = kill_button_rect(row_index);
        let mut kill = Button::new(
            kill_button_id(&application.id),
            Point::new(x, y),
            WindowDimensions::new(width, height),
        )
        .with_label("Kill")
        .with_label_color(wgpu_api::Color::BLACK)
        .with_corner_radius(4.0);
        kill.clickable = Some(ButtonClickBehavior::Bounce);
        section.elements.push(WindowElement::Button(kill));
    }
    if let Some(scrollbar) = scrollbar_geometry(snapshot.applications.len(), scroll_offset) {
        section
            .elements
            .push(WindowElement::ProgressBar(ProgressBar::new(
                "monitor-scroll-track",
                0.0,
                Point::new(scrollbar.x, scrollbar.track_y),
                WindowDimensions::new(scrollbar.width, scrollbar.track_height),
            )));
        let mut thumb = ProgressBar::new(
            "monitor-scroll-thumb",
            1.0,
            Point::new(scrollbar.x, scrollbar.thumb_y),
            WindowDimensions::new(scrollbar.width, scrollbar.thumb_height),
        );
        thumb.orientation = ProgressBarOrientation::Vertical;
        section.elements.push(WindowElement::ProgressBar(thumb));
    }

    append_footer(&mut section, &snapshot.host);
    window.sections.push(section);
    window
}

fn visible_applications(
    applications: &[MonitoredApplication],
    scroll_offset: f64,
) -> &[MonitoredApplication] {
    let first = visible_application_start(scroll_offset, applications.len());
    let end = first
        .saturating_add(VISIBLE_APPLICATION_ROWS)
        .min(applications.len());
    &applications[first..end]
}

fn app_icon_texture_key(application_id: &str) -> String {
    format!("{APP_ICON_TEXTURE_PREFIX}{application_id}")
}

fn compose_app_icon_cell_pixels(
    icon_width: u32,
    icon_height: u32,
    icon_rgba: &[u8],
) -> Option<Vec<u8>> {
    if icon_width == 0
        || icon_height == 0
        || icon_width > APP_ICON_SIZE
        || icon_height > APP_ICON_SIZE
        || icon_width + APP_ICON_LEFT_PADDING > APP_NAME_COLUMN_WIDTH
        || icon_height > TABLE_ROW_HEIGHT as u32
    {
        return None;
    }
    let expected_len = (icon_width as usize)
        .checked_mul(icon_height as usize)?
        .checked_mul(4)?;
    if icon_rgba.len() != expected_len {
        return None;
    }

    let cell_width = APP_NAME_COLUMN_WIDTH as usize;
    let cell_height = TABLE_ROW_HEIGHT as usize;
    let mut pixels = vec![0; cell_width.checked_mul(cell_height)?.checked_mul(4)?];
    let top = (cell_height - icon_height as usize) / 2;
    for row in 0..icon_height as usize {
        let source_start = row * icon_width as usize * 4;
        let destination_start = ((top + row) * cell_width + APP_ICON_LEFT_PADDING as usize) * 4;
        let row_bytes = icon_width as usize * 4;
        pixels[destination_start..destination_start + row_bytes]
            .copy_from_slice(&icon_rgba[source_start..source_start + row_bytes]);
    }
    Some(pixels)
}

#[cfg(test)]
fn estimated_icon_text_gap() -> f64 {
    let row_font_size = (TABLE_ROW_HEIGHT * 0.42).clamp(8.0, 18.0);
    let en_space_width = row_font_size * 0.5;
    APP_ICON_LABEL_INDENT.chars().count() as f64 * en_space_width + 5.0
        - APP_ICON_LEFT_PADDING as f64
        - APP_ICON_SIZE as f64
}

fn visible_application_start(scroll_offset: f64, application_count: usize) -> usize {
    ((scroll_offset / TABLE_ROW_HEIGHT).round() as usize).min(application_count)
}

fn kill_button_id(application_id: &str) -> String {
    format!("monitor-kill-{application_id}")
}

fn kill_button_rect(row_index: usize) -> (f64, f64, f64, f64) {
    let kill_column = COLUMNS.last().expect("kill column is always present");
    let column_x = TABLE_X
        + COLUMNS[..COLUMNS.len() - 1]
            .iter()
            .map(|column| column.width)
            .sum::<f64>();
    (
        column_x + (kill_column.width - KILL_BUTTON_WIDTH) * 0.5,
        TABLE_Y
            + TABLE_HEADER_HEIGHT
            + row_index as f64 * TABLE_ROW_HEIGHT
            + (TABLE_ROW_HEIGHT - KILL_BUTTON_HEIGHT) * 0.5,
        KILL_BUTTON_WIDTH,
        KILL_BUTTON_HEIGHT,
    )
}

fn kill_button_at(
    applications: &[MonitoredApplication],
    scroll_offset: f64,
    position: (f64, f64),
) -> Option<&MonitoredApplication> {
    let row_y = position.1 - TABLE_Y - TABLE_HEADER_HEIGHT;
    if row_y < 0.0 {
        return None;
    }
    let row_index = (row_y / TABLE_ROW_HEIGHT).floor() as usize;
    if row_index >= VISIBLE_APPLICATION_ROWS {
        return None;
    }
    let (x, y, width, height) = kill_button_rect(row_index);
    if position.0 < x || position.0 >= x + width || position.1 < y || position.1 >= y + height {
        return None;
    }
    applications.get(visible_application_start(scroll_offset, applications.len()) + row_index)
}

fn application_row_at(
    applications: &[MonitoredApplication],
    scroll_offset: f64,
    position: (f64, f64),
) -> Option<&MonitoredApplication> {
    let rows_x_end = TABLE_X + TABLE_WIDTH - TABLE_SCROLLBAR_WIDTH;
    let rows_y_start = TABLE_Y + TABLE_HEADER_HEIGHT;
    let rows_y_end = TABLE_Y + TABLE_HEIGHT;
    if position.0 < TABLE_X
        || position.0 >= rows_x_end
        || position.1 < rows_y_start
        || position.1 >= rows_y_end
    {
        return None;
    }
    let row_index = ((position.1 - rows_y_start) / TABLE_ROW_HEIGHT).floor() as usize;
    visible_applications(applications, scroll_offset).get(row_index)
}

fn termination_targets(process_ids: &[u32], monitor_pid: u32) -> Vec<u32> {
    let mut targets = process_ids
        .iter()
        .copied()
        .filter(|pid| *pid > 1 && *pid != monitor_pid)
        .collect::<Vec<_>>();
    targets.sort_unstable();
    targets.dedup();
    targets
}

fn monitor_theme() -> GuiTheme {
    let mut theme = GuiTheme::default();
    theme.window = wgpu_api::Color::rgba(0.055, 0.067, 0.086, 0.0);
    theme.surface = wgpu_api::Color::rgba(0.105, 0.13, 0.17, 0.0);
    theme.text = wgpu_api::Color::rgba(0.91, 0.94, 0.98, 1.0);
    theme.muted_text = wgpu_api::Color::rgba(0.58, 0.65, 0.73, 1.0);
    theme.accent = widget_style::light_blue();
    theme.highlight = wgpu_api::Color::rgba(0.18, 0.25, 0.33, 1.0);
    theme.selected = wgpu_api::Color::rgba(0.12, 0.20, 0.28, 1.0);
    theme.button = wgpu_api::Color::rgba(0.48, 0.13, 0.16, 1.0);
    theme.border = wgpu_api::Color::rgba(0.20, 0.25, 0.32, 0.78);
    theme
}

fn append_footer(section: &mut WindowSection<WindowElement<String>>, host: &HostResourceMetrics) {
    let values = [
        format!("CPU max | {}", format_temperature(host.max_cpu_temp_c)),
        format!("GPU max | {}", format_temperature(host.max_gpu_temp_c)),
        format!("CPU | {}", format_percent(host.cpu_percent)),
        format!(
            "RAM | {}/{}",
            format_optional_compact_bytes(host.ram_used_bytes),
            format_optional_compact_bytes(host.ram_total_bytes)
        ),
        format!("GPU | {}", format_percent(host.gpu_percent)),
        format!(
            "VRAM | {}/{}",
            format_optional_compact_bytes(host.vram_used_bytes),
            format_optional_compact_bytes(host.vram_total_bytes)
        ),
        format!(
            "DISK | {}/{}",
            format_compact_rate(host.disk_read_bytes_per_sec),
            format_compact_rate(host.disk_write_bytes_per_sec)
        ),
        format!("DOWN | {}", format_rate(host.network_rx_bytes_per_sec)),
        format!("UP | {}", format_rate(host.network_tx_bytes_per_sec)),
    ];

    let stats_size = WindowDimensions::new(
        PANEL_WIDTH as f64 - 32.0,
        FOOTER_ROW_SPACING * 2.0 + FOOTER_ROW_HEIGHT,
    );
    let mut stats = Table::new(
        "monitor-host-stats",
        Point::new(16.0, FOOTER_TOP),
        TableLength::new(stats_size, Some(stats_size), false),
    );
    stats.header_visible = false;
    stats.selection_mode = library::gui::TableSelectionMode::None;
    stats.length.scrollbar = TableScrollbarMode::Never;
    stats.row_gap = FOOTER_ROW_SPACING - FOOTER_ROW_HEIGHT;
    stats.column_gap = 0.0;
    stats.borders = TableBorders::new(WindowBorderStyle::None, 0.0);
    for column_index in 0..3 {
        let mut column = TableColumn::new(
            format!("monitor-stats-column-{column_index}"),
            "",
            FOOTER_COLUMN_WIDTH,
            FOOTER_ROW_HEIGHT,
        );
        column.borders = TableBorders::new(WindowBorderStyle::None, 0.0);
        stats.columns.push(column);
    }
    for row_index in 0..3 {
        let mut row = TableRow::new(
            format!("monitor-footer-row-{row_index}"),
            stats_size.width,
            FOOTER_ROW_HEIGHT,
        );
        row.font_size = Some(10.0);
        row.borders = Some(TableBorders::new(WindowBorderStyle::None, 0.0));
        row.cells = values[row_index * 3..row_index * 3 + 3].to_vec();
        stats.rows.push(row);
    }
    section.elements.push(WindowElement::Table(stats));
}

fn monitor_panel_background_pixels() -> Vec<u8> {
    let mut pixels = vec![0; (PANEL_WIDTH * PANEL_HEIGHT * 4) as usize];
    for y in 0..PANEL_HEIGHT {
        for x in 0..PANEL_WIDTH {
            let coverage = rounded_rect_coverage(
                x as f64 + 0.5,
                y as f64 + 0.5,
                PANEL_WIDTH as f64,
                PANEL_HEIGHT as f64,
                PANEL_CORNER_RADIUS,
            );
            let offset = ((y * PANEL_WIDTH + x) * 4) as usize;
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

fn sort_title(sort: SortColumn) -> &'static str {
    match sort {
        SortColumn::Name => "name",
        SortColumn::Cpu => "CPU",
        SortColumn::Ram => "RAM",
        SortColumn::Gpu => "GPU",
        SortColumn::Vram => "VRAM",
    }
}

fn sort_arrow(direction: SortDirection) -> &'static str {
    match direction {
        SortDirection::Ascending => "↑",
        SortDirection::Descending => "↓",
    }
}

fn sort_column_id(sort: SortColumn) -> &'static str {
    COLUMNS
        .iter()
        .find(|column| column.key == Some(sort))
        .map(|column| column.id)
        .unwrap_or("process-table")
}

fn sort_applications(
    applications: &mut [MonitoredApplication],
    sort: SortColumn,
    direction: SortDirection,
) {
    applications.sort_by(|left, right| {
        let primary = match sort {
            SortColumn::Name => ordered(left.name.cmp(&right.name), direction),
            SortColumn::Cpu => ordered(left.cpu_percent.total_cmp(&right.cpu_percent), direction),
            SortColumn::Ram => compare_optional_u64(left.ram_bytes, right.ram_bytes, direction),
            SortColumn::Gpu => compare_optional_f32(left.gpu_percent, right.gpu_percent, direction),
            SortColumn::Vram => compare_optional_u64(left.vram_bytes, right.vram_bytes, direction),
        };
        primary
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn ordered(ordering: Ordering, direction: SortDirection) -> Ordering {
    match direction {
        SortDirection::Ascending => ordering,
        SortDirection::Descending => ordering.reverse(),
    }
}

fn compare_optional_u64(
    left: Option<u64>,
    right: Option<u64>,
    direction: SortDirection,
) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => ordered(left.cmp(&right), direction),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_optional_f32(
    left: Option<f32>,
    right: Option<f32>,
    direction: SortDirection,
) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => ordered(left.total_cmp(&right), direction),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn format_compact_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{}B", bytes)
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

fn format_compact_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_compact_bytes(bytes_per_second))
}

fn format_optional_compact_bytes(bytes: Option<u64>) -> String {
    bytes
        .map(format_compact_bytes)
        .unwrap_or_else(|| "N/A".to_owned())
}

fn column_at(position: (f64, f64)) -> Option<SortColumn> {
    if position.1 < TABLE_Y || position.1 >= TABLE_Y + TABLE_HEADER_HEIGHT {
        return None;
    }
    let mut x = TABLE_X;
    COLUMNS.iter().find_map(|column| {
        let hit = position.0 >= x && position.0 < x + column.width;
        x += column.width;
        hit.then_some(column.key).flatten()
    })
}

fn close_button_at(position: (f64, f64)) -> bool {
    let (x, y, width, height) = CLOSE_BUTTON_RECT;
    position.0 >= x && position.0 < x + width && position.1 >= y && position.1 < y + height
}

fn maximum_scroll(application_count: usize) -> f64 {
    application_count.saturating_sub(VISIBLE_APPLICATION_ROWS) as f64 * TABLE_ROW_HEIGHT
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

fn scrollbar_geometry(process_count: usize, scroll_offset: f64) -> Option<ScrollbarGeometry> {
    let max_scroll = maximum_scroll(process_count);
    if max_scroll <= 0.0 {
        return None;
    }
    let content_height = TABLE_HEADER_HEIGHT + process_count as f64 * TABLE_ROW_HEIGHT;
    let thumb_height = (TABLE_HEIGHT * TABLE_HEIGHT / content_height).clamp(14.0, TABLE_HEIGHT);
    let thumb_range = TABLE_HEIGHT - thumb_height;
    Some(ScrollbarGeometry {
        x: TABLE_X + TABLE_WIDTH - TABLE_SCROLLBAR_WIDTH,
        width: TABLE_SCROLLBAR_WIDTH,
        track_y: TABLE_Y,
        track_height: TABLE_HEIGHT,
        thumb_y: TABLE_Y + (scroll_offset / max_scroll).clamp(0.0, 1.0) * thumb_range,
        thumb_height,
    })
}

fn in_table(position: (f64, f64)) -> bool {
    position.0 >= TABLE_X
        && position.0 < TABLE_X + TABLE_WIDTH
        && position.1 >= TABLE_Y
        && position.1 < TABLE_Y + TABLE_HEIGHT
}

fn format_percent(value: Option<f32>) -> String {
    value
        .filter(|value| value.is_finite())
        .map(|value| format!("{value:.1}%"))
        .unwrap_or_else(|| "N/A".to_owned())
}

fn format_temperature(value: Option<f32>) -> String {
    value
        .filter(|value| value.is_finite())
        .map(|value| format!("{value:.0}°C"))
        .unwrap_or_else(|| "N/A".to_owned())
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn format_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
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

impl RegistryHandler<Self> for MonitorWidget {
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

impl ProvidesRegistryState for MonitorWidget {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    smithay_client_toolkit::registry_handlers!(OutputState, SeatState);
}

impl CompositorHandler for MonitorWidget {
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

impl OutputHandler for MonitorWidget {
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

impl LayerShellHandler for MonitorWidget {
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

impl SeatHandler for MonitorWidget {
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

impl PointerHandler for MonitorWidget {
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
                self.pressed_column = None;
                self.pressed_kill = None;
                self.pressed_close = false;
                self.last_pointer_leave();
                continue;
            }

            let event_on_surface = event.surface.id() == surface_id;
            if let PointerEventKind::Release {
                button: BUTTON_LEFT,
                ..
            } = &event.kind
            {
                self.scrollbar_drag_offset = None;
                if !event_on_surface {
                    self.pressed_column = None;
                    self.pressed_kill = None;
                    self.pressed_close = false;
                    continue;
                }
                if self.pressed_close {
                    let activate = close_button_at(event.position);
                    self.pressed_close = false;
                    if activate {
                        self.closed = true;
                    }
                    self.redraw_pending = true;
                    continue;
                }
                if let Some(application_id) = self.pressed_kill.take() {
                    if kill_button_at(
                        &self.snapshot.applications,
                        self.scroll_offset,
                        event.position,
                    )
                    .is_some_and(|application| application.id == application_id)
                    {
                        self.terminate_application(&application_id);
                    }
                    self.redraw_pending = true;
                    continue;
                }
                if let Some(column) = self.pressed_column.take() {
                    if column_at(event.position) == Some(column) {
                        self.request_sort(column);
                    } else {
                        self.redraw_pending = true;
                    }
                }
                continue;
            }
            if !event_on_surface {
                continue;
            }

            match &event.kind {
                PointerEventKind::Motion { .. } => {
                    let hovered_row = application_row_at(
                        &self.snapshot.applications,
                        self.scroll_offset,
                        event.position,
                    )
                    .map(|application| application.id.clone());
                    if self.hovered_row != hovered_row {
                        self.hovered_row = hovered_row;
                        self.redraw_pending = true;
                    }
                    if self.scrollbar_drag_offset.is_some() {
                        self.update_scrollbar_drag(event.position.1);
                        continue;
                    }
                    let column = column_at(event.position);
                    let close = close_button_at(event.position);
                    let kill = kill_button_at(
                        &self.snapshot.applications,
                        self.scroll_offset,
                        event.position,
                    )
                    .map(|application| application.id.clone());
                    if self.hovered_column != column
                        || self.hovered_close != close
                        || self.hovered_kill != kill
                    {
                        self.hovered_column = column;
                        self.hovered_close = close;
                        self.hovered_kill = kill;
                        self.redraw_pending = true;
                    }
                }
                PointerEventKind::Press {
                    button: BUTTON_LEFT,
                    ..
                } => {
                    if close_button_at(event.position) {
                        self.pressed_close = true;
                        self.pressed_column = None;
                        self.pressed_kill = None;
                        self.redraw_pending = true;
                    } else if let Some(application) = kill_button_at(
                        &self.snapshot.applications,
                        self.scroll_offset,
                        event.position,
                    ) {
                        self.pressed_kill = Some(application.id.clone());
                        self.pressed_column = None;
                        self.redraw_pending = true;
                    } else if self.begin_scrollbar_drag(event.position) {
                        self.pressed_kill = None;
                        self.pressed_column = None;
                    } else {
                        self.pressed_kill = None;
                        self.pressed_column = column_at(event.position);
                    }
                }
                PointerEventKind::Axis { vertical, .. } if in_table(event.position) => {
                    let steps = if vertical.discrete != 0 {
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
                    self.scroll_by_rows(steps.saturating_mul(3));
                }
                _ => {}
            }
        }
    }
}

impl MonitorWidget {
    fn last_pointer_leave(&mut self) {
        let had_hovered_column = self.hovered_column.take().is_some();
        let had_hovered_row = self.hovered_row.take().is_some();
        let had_hovered_kill = self.hovered_kill.take().is_some();
        let had_hovered_close = std::mem::take(&mut self.hovered_close);
        if had_hovered_column || had_hovered_row || had_hovered_kill || had_hovered_close {
            self.redraw_pending = true;
        }
    }
}

impl DmabufHandler for MonitorWidget {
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

smithay_client_toolkit::delegate_registry!(MonitorWidget);
smithay_client_toolkit::delegate_compositor!(MonitorWidget);
smithay_client_toolkit::delegate_layer!(MonitorWidget);
smithay_client_toolkit::delegate_output!(MonitorWidget);
smithay_client_toolkit::delegate_seat!(MonitorWidget);
smithay_client_toolkit::delegate_pointer!(MonitorWidget);
smithay_client_toolkit::delegate_dmabuf!(MonitorWidget);

#[cfg(test)]
mod tests {
    use super::widget_style;
    use super::{
        app_icon_texture_key, application_row_at, apply_monitor_widget_style, close_button_at,
        column_at, compose_app_icon_cell_pixels, estimated_icon_text_gap, format_bytes,
        format_compact_bytes, format_compact_rate, format_percent, format_rate, format_temperature,
        kill_button_at, kill_button_id, kill_button_rect, maximum_scroll,
        monitor_panel_background_pixels, monitor_theme, monitor_window, scrollbar_geometry,
        sort_applications, termination_targets, visible_applications, SortColumn, SortDirection,
        TableBorderSides, WindowBorderStyle, APP_ICON_LABEL_INDENT, APP_ICON_TEXT_GAP, COLUMNS,
        FOOTER_ROW_HEIGHT, FOOTER_ROW_SPACING, FOOTER_TOP, PANEL_CORNER_RADIUS, PANEL_HEIGHT,
        PANEL_WIDTH, TABLE_HEADER_HEIGHT, TABLE_HEIGHT, TABLE_ID, TABLE_ROW_HEIGHT,
        TABLE_ROW_VIEWPORT, TABLE_SCROLLBAR_WIDTH, TABLE_WIDTH, TABLE_X, TABLE_Y,
        VISIBLE_APPLICATION_ROWS,
    };
    use library::services::system_monitor::{
        HostResourceMetrics, MonitoredApplication, SystemMonitorSnapshot,
    };

    fn application(id: u32, name: &str, cpu: f32, ram: u64) -> MonitoredApplication {
        MonitoredApplication {
            id: format!("app-{id}"),
            name: name.to_owned(),
            process_count: 1,
            cpu_percent: cpu,
            ram_bytes: Some(ram),
            ..MonitoredApplication::default()
        }
    }

    #[test]
    fn table_columns_cover_requested_metrics_and_fit_panel_width() {
        let titles = COLUMNS
            .iter()
            .map(|column| column.title)
            .collect::<Vec<_>>();
        assert_eq!(titles, ["NAME", "CPU", "PSS", "GPU", "VRAM", "KILL"]);
        assert!(
            (COLUMNS.iter().map(|column| column.width).sum::<f64>()
                - (TABLE_WIDTH - TABLE_SCROLLBAR_WIDTH))
                .abs()
                < 0.01
        );
        assert!(TABLE_X + TABLE_WIDTH <= PANEL_WIDTH as f64);
        assert!(TABLE_Y + TABLE_HEIGHT < FOOTER_TOP);
        assert!(TABLE_ROW_VIEWPORT > TABLE_HEADER_HEIGHT);
        assert_eq!((PANEL_WIDTH, PANEL_HEIGHT), (440, 284));
        assert_eq!(VISIBLE_APPLICATION_ROWS, 5);
        assert_eq!(
            FOOTER_TOP + FOOTER_ROW_SPACING * 2.0 + FOOTER_ROW_HEIGHT,
            PANEL_HEIGHT as f64
        );
    }

    #[test]
    fn monitor_widget_uses_shared_font_and_semantic_colors() {
        let contents = [
            "System Monitor · 4 apps · RAM ↓ · 1s",
            "NAME",
            "CPU ·",
            "PSS",
            "VRAM",
            "KILL",
            "N/A",
            "browser",
        ];
        let mut commands = contents
            .into_iter()
            .map(|content| wgpu_api::DrawCommand::Text {
                position: wgpu_api::Point::new(0.0, 0.0),
                content: content.to_owned(),
                font_size: 12.0,
                color: wgpu_api::Color::WHITE,
                align: 0.0,
            })
            .collect::<Vec<_>>();

        apply_monitor_widget_style(&mut commands, Some(widget_style::FONT_FAMILY));

        let labels = commands
            .iter()
            .map(|command| match command {
                wgpu_api::DrawCommand::TextWithFont {
                    content,
                    font_family,
                    color,
                    ..
                } => (content.as_str(), font_family.as_str(), *color),
                _ => panic!("expected text command with shared font"),
            })
            .collect::<Vec<_>>();
        assert!(labels
            .iter()
            .all(|label| label.1 == widget_style::FONT_FAMILY));
        assert_eq!(labels[0].2, widget_style::light_blue());
        assert_eq!(labels[1].2, widget_style::light_blue());
        assert_eq!(labels[2].2, widget_style::light_blue());
        assert_eq!(labels[5].2, widget_style::red());
        assert_eq!(labels[6].2, widget_style::yellow());
        assert_eq!(labels[7].2, wgpu_api::Color::WHITE);
    }

    #[test]
    fn default_ram_sort_is_descending_and_all_column_directions_work() {
        let mut applications = vec![
            application(10, "zeta", 5.0, 100),
            application(20, "alpha", 60.0, 900),
        ];
        sort_applications(
            &mut applications,
            SortColumn::Ram,
            SortDirection::Descending,
        );
        assert_eq!(applications[0].id, "app-20");
        sort_applications(
            &mut applications,
            SortColumn::Name,
            SortDirection::Ascending,
        );
        assert_eq!(applications[0].name, "alpha");
        sort_applications(&mut applications, SortColumn::Cpu, SortDirection::Ascending);
        assert_eq!(applications[0].cpu_percent, 5.0);
    }

    #[test]
    fn unsupported_optional_values_sort_last_in_both_directions() {
        let mut applications = vec![
            MonitoredApplication {
                ram_bytes: None,
                ..application(1, "unavailable", 0.0, 0)
            },
            MonitoredApplication {
                gpu_percent: Some(50.0),
                ..application(2, "gpu", 0.0, 0)
            },
        ];
        sort_applications(
            &mut applications,
            SortColumn::Gpu,
            SortDirection::Descending,
        );
        assert_eq!(applications[0].name, "gpu");
        sort_applications(&mut applications, SortColumn::Gpu, SortDirection::Ascending);
        assert_eq!(applications[0].name, "gpu");
        sort_applications(
            &mut applications,
            SortColumn::Ram,
            SortDirection::Descending,
        );
        assert_eq!(applications[0].name, "gpu");
        sort_applications(&mut applications, SortColumn::Ram, SortDirection::Ascending);
        assert_eq!(applications[0].name, "gpu");
    }

    #[test]
    fn kill_buttons_map_to_visible_rows_and_exclude_the_monitor_process() {
        let applications = vec![
            application(1, "first", 0.0, 0),
            application(2, "second", 0.0, 0),
            application(3, "third", 0.0, 0),
            application(4, "fourth", 0.0, 0),
            application(5, "fifth", 0.0, 0),
            application(6, "sixth", 0.0, 0),
        ];
        let (x, y, width, height) = kill_button_rect(0);
        assert_eq!(
            kill_button_at(&applications, 0.0, (x + width / 2.0, y + height / 2.0))
                .map(|application| application.id.as_str()),
            Some("app-1")
        );
        assert_eq!(
            kill_button_at(
                &applications,
                TABLE_ROW_HEIGHT,
                (x + width / 2.0, y + height / 2.0),
            )
            .map(|application| application.id.as_str()),
            Some("app-2")
        );
        assert_eq!(kill_button_id("app-1"), "monitor-kill-app-1");
        assert_eq!(termination_targets(&[1, 44, 44, 55, 99], 55), [44, 99]);
        assert!(kill_button_at(&applications, 0.0, (x - 1.0, y + height / 2.0)).is_none());
    }

    #[test]
    fn kill_button_uses_black_text_and_rounded_corners() {
        let snapshot = SystemMonitorSnapshot {
            applications: vec![application(1, "first", 0.0, 0)],
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let button = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Button(button)
                    if button.id == "monitor-kill-app-1" =>
                {
                    Some(button)
                }
                _ => None,
            })
            .expect("visible application should have a Kill button");

        assert_eq!(button.label_color, Some(wgpu_api::Color::BLACK));
        assert_eq!(button.corner_radius, 4.0);
    }

    #[test]
    fn hovered_application_row_maps_to_visible_scrolled_row() {
        let applications = (0..7)
            .map(|index| application(index, "app", 0.0, 0))
            .collect::<Vec<_>>();
        let row_position = (
            TABLE_X + 10.0,
            TABLE_Y + TABLE_HEADER_HEIGHT + TABLE_ROW_HEIGHT * 2.5,
        );

        assert_eq!(
            application_row_at(&applications, 0.0, row_position).map(|app| app.id.as_str()),
            Some("app-2")
        );
        assert_eq!(
            application_row_at(&applications, TABLE_ROW_HEIGHT, row_position)
                .map(|app| app.id.as_str()),
            Some("app-3")
        );
        assert!(application_row_at(&applications, 0.0, (TABLE_X - 1.0, row_position.1)).is_none());
        assert!(application_row_at(
            &applications,
            0.0,
            (TABLE_X + TABLE_WIDTH - 1.0, row_position.1)
        )
        .is_none());
    }

    #[test]
    fn hovered_process_row_draws_a_dashed_perimeter_without_column_dividers() {
        let snapshot = SystemMonitorSnapshot {
            applications: vec![application(1, "first", 0.0, 0)],
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            Some("app-1"),
            None,
            false,
            false,
        );
        let process_table = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) if table.id == TABLE_ID => Some(table),
                _ => None,
            })
            .expect("process table should be present");
        let row_border = process_table.rows[0]
            .borders
            .expect("hovered row should have an explicit perimeter border");
        assert_eq!(row_border.style, WindowBorderStyle::Dashed);
        assert_eq!(row_border.sides, TableBorderSides::All);

        let theme = monitor_theme();
        let commands = library::gui::build_draw_commands(
            &window,
            &library::gui::GuiVisualState::default(),
            &theme,
            |_| None,
        )
        .unwrap();
        let dashed_vertical_edges = commands
            .iter()
            .filter_map(|command| match command {
                wgpu_api::DrawCommand::Rectangle {
                    rect,
                    color,
                    radius,
                    ..
                } if *color == theme.border
                    && *radius == 0.0
                    && rect.width == 1.0
                    && rect.height <= 6.0 =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!dashed_vertical_edges.is_empty());
        assert!(dashed_vertical_edges.iter().all(|rect| {
            rect.x == TABLE_X as f32 || rect.x == (TABLE_X + TABLE_WIDTH - 1.0) as f32
        }));
        for edge_y in [
            TABLE_Y + TABLE_HEADER_HEIGHT,
            TABLE_Y + TABLE_HEADER_HEIGHT + TABLE_ROW_HEIGHT - 1.0,
        ] {
            let horizontal_segments = commands
                .iter()
                .filter_map(|command| match command {
                    wgpu_api::DrawCommand::Rectangle {
                        rect,
                        color,
                        radius,
                        ..
                    } if *color == theme.border
                        && *radius == 0.0
                        && rect.y == edge_y as f32
                        && rect.height == 1.0
                        && rect.width > 1.0 =>
                    {
                        Some(*rect)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(!horizontal_segments.is_empty());
            assert!(horizontal_segments.iter().all(|rect| rect.width <= 6.0));
        }
    }

    #[test]
    fn table_model_contains_grouped_application_values_and_footer_metrics() {
        let snapshot = SystemMonitorSnapshot {
            host: HostResourceMetrics {
                cpu_percent: Some(12.5),
                ram_used_bytes: Some(2 * 1024 * 1024),
                max_cpu_temp_c: Some(61.0),
                max_gpu_temp_c: Some(72.0),
                ..HostResourceMetrics::default()
            },
            total_processes: 3,
            applications: vec![MonitoredApplication {
                process_count: 3,
                process_ids: vec![901, 902, 903],
                gpu_percent: Some(33.0),
                vram_bytes: Some(1024),
                disk_read_bytes_per_sec: 2048,
                disk_write_bytes_per_sec: 4096,
                ..application(9, "browser", 3.5, 2048)
            }],
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let elements = &window.sections[0].elements;
        let table = elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) => Some(table),
                _ => None,
            })
            .expect("process table should be rendered from the generic table model");
        assert_eq!(table.rows[0].cells.len(), 6);
        assert_eq!(
            table.rows[0].cells[0].strip_prefix(APP_ICON_LABEL_INDENT),
            Some("browser")
        );
        assert_eq!(table.rows[0].height, TABLE_ROW_HEIGHT);
        assert_eq!(table.rows[0].cells[3], "33.0%");
        assert_eq!(table.rows[0].cells[5], "");
        assert!(elements.iter().any(|element| matches!(
            element,
            library::gui::WindowElement::Button(button)
                if button.id == "monitor-kill-app-9" && button.label == "Kill"
        )));
        assert!(!elements.iter().any(|element| matches!(
            element,
            library::gui::WindowElement::Label(label)
                if label.id == "monitor-metrics-note"
        )));
        let stats_table = elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) if table.id == "monitor-host-stats" => {
                    Some(table)
                }
                _ => None,
            })
            .expect("host stats table should be present");
        assert_eq!(stats_table.rows[0].cells[0], "CPU max | 61°C");
        assert_eq!(stats_table.rows[0].cells[1], "GPU max | 72°C");
        assert_eq!(stats_table.rows[0].cells[2], "CPU | 12.5%");
        assert!(stats_table
            .rows
            .iter()
            .all(|row| row.font_size == Some(10.0)));
        let commands = library::gui::build_draw_commands(
            &window,
            &library::gui::GuiVisualState::default(),
            &monitor_theme(),
            |_| None,
        )
        .unwrap();
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Text {
                content,
                font_size,
                ..
            } if content == "CPU max | 61°C" && (*font_size - 10.0).abs() < 0.01
        )));
        let close_button = elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Button(button) if button.id == "monitor-close" => {
                    Some(button)
                }
                _ => None,
            })
            .expect("close button should remain available");
        assert!(close_button.label.is_empty());
        assert_eq!(snapshot.applications.len(), 1);
        assert_eq!(snapshot.total_processes, 3);
    }

    #[test]
    fn wider_name_column_keeps_short_application_names_untruncated() {
        let snapshot = SystemMonitorSnapshot {
            applications: vec![application(1, "RustRover", 0.0, 0)],
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let table = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) if table.id == TABLE_ID => Some(table),
                _ => None,
            })
            .expect("process table should be present");

        assert_eq!(
            table.rows[0].cells[0],
            format!("{APP_ICON_LABEL_INDENT}RustRover")
        );
    }

    #[test]
    fn monitor_panel_has_rounded_corners_and_separated_process_and_stats_tables() {
        let snapshot = SystemMonitorSnapshot::default();
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        assert_eq!(window.corner_radius, 12.0);

        let tables = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                library::gui::WindowElement::Table(table) => Some(table),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tables.len(), 2);

        let process_table = tables
            .iter()
            .find(|table| table.id == "process-monitor-table")
            .expect("application table should remain present");
        assert_eq!(
            process_table.borders.style,
            library::gui::WindowBorderStyle::Full
        );
        assert_eq!(process_table.borders.sides, TableBorderSides::All);
        assert!(process_table.columns.iter().all(|column| {
            column.borders.style == library::gui::WindowBorderStyle::Full
                && column.borders.sides == TableBorderSides::Horizontal
        }));

        let stats_table = tables
            .iter()
            .find(|table| table.id == "monitor-host-stats")
            .expect("host stats should be laid out as a bordered table");
        assert!(!stats_table.header_visible);
        assert_eq!(stats_table.columns.len(), 3);
        assert_eq!(stats_table.rows.len(), 3);
        assert_eq!(
            stats_table.borders.style,
            library::gui::WindowBorderStyle::None
        );
        assert!(stats_table
            .columns
            .iter()
            .all(|column| { column.borders.style == library::gui::WindowBorderStyle::None }));
        assert!(stats_table.rows.iter().all(|row| {
            row.borders
                .is_some_and(|borders| borders.style == library::gui::WindowBorderStyle::None)
        }));
        assert!(stats_table.rows.iter().all(|row| row.cells.len() == 3));

        let theme = monitor_theme();
        assert!(theme.border.a > 0.0);
        let commands = library::gui::build_draw_commands(
            &window,
            &library::gui::GuiVisualState::default(),
            &theme,
            |_| None,
        )
        .expect("valid monitor model should produce draw commands");
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { rect, color, radius, .. }
                if rect.width == PANEL_WIDTH as f32
                    && rect.height == PANEL_HEIGHT as f32
                    && *color == theme.window
                    && *radius == PANEL_CORNER_RADIUS as f32
        )));
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { rect, color, .. }
                if *color == theme.border
                    && (rect.width == 1.0 || rect.height == 1.0)
        )));
    }

    #[test]
    fn process_table_ends_after_visible_rows_and_footer_fills_panel() {
        let snapshot = SystemMonitorSnapshot {
            applications: (0..VISIBLE_APPLICATION_ROWS)
                .map(|id| application(id as u32, &format!("app-{id}"), 0.0, 0))
                .collect(),
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let tables = window.sections[0]
            .elements
            .iter()
            .filter_map(|element| match element {
                library::gui::WindowElement::Table(table) => Some(table),
                _ => None,
            })
            .collect::<Vec<_>>();
        let process_table = tables
            .iter()
            .find(|table| table.id == TABLE_ID)
            .expect("process table should be present");
        let stats_table = tables
            .iter()
            .find(|table| table.id == "monitor-host-stats")
            .expect("host stats table should be present");

        assert_eq!(
            process_table.length.size.height,
            TABLE_HEADER_HEIGHT + TABLE_ROW_HEIGHT * VISIBLE_APPLICATION_ROWS as f64
        );
        assert_eq!(
            stats_table.position.y,
            process_table.position.y + process_table.length.size.height + 12.0
        );
        assert_eq!(
            stats_table.position.y + stats_table.length.size.height,
            PANEL_HEIGHT as f64
        );
    }

    #[test]
    fn panel_background_has_transparent_rounded_corners() {
        let pixels = monitor_panel_background_pixels();
        let alpha_at = |x: u32, y: u32| pixels[((y * PANEL_WIDTH + x) * 4 + 3) as usize];

        assert_eq!(pixels.len(), (PANEL_WIDTH * PANEL_HEIGHT * 4) as usize);
        assert_eq!(alpha_at(0, 0), 0);
        assert!(alpha_at(8, 8) > 0);
        assert_eq!(alpha_at(PANEL_WIDTH / 2, PANEL_HEIGHT / 2), 248);
    }

    #[test]
    fn table_shows_na_when_application_pss_is_unavailable() {
        let application = MonitoredApplication {
            ram_bytes: None,
            ..application(1, "unreadable-app", 0.0, 0)
        };
        let snapshot = SystemMonitorSnapshot {
            applications: vec![application],
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let table = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) => Some(table),
                _ => None,
            })
            .expect("process table should be rendered from the generic table model");

        assert_eq!(table.rows[0].cells[2], "N/A");
    }

    #[test]
    fn application_rows_reserve_an_icon_before_the_name() {
        let snapshot = SystemMonitorSnapshot {
            applications: vec![application(1, "Firefox", 0.0, 1024)],
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let table = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) if table.id == TABLE_ID => Some(table),
                _ => None,
            })
            .expect("application table should be present");
        let row = &table.rows[0];

        assert!(row.cells[0].starts_with(APP_ICON_LABEL_INDENT));
        assert_eq!(
            row.cell_textures[0]
                .as_ref()
                .map(|texture| texture.key.as_str()),
            Some(app_icon_texture_key("app-1").as_str())
        );
    }

    #[test]
    fn app_icon_is_composited_into_a_transparent_name_cell() {
        let icon = [255, 0, 0, 255].repeat(4);
        let pixels = compose_app_icon_cell_pixels(2, 2, &icon).unwrap();
        let pixel_at = |x: usize, y: usize| {
            let offset = (y * COLUMNS[0].width as usize + x) * 4;
            &pixels[offset..offset + 4]
        };

        assert_eq!(
            pixels.len(),
            COLUMNS[0].width as usize * TABLE_ROW_HEIGHT as usize * 4
        );
        assert_eq!(pixel_at(0, 13), &[0, 0, 0, 0]);
        assert_eq!(pixel_at(4, 13), &[255, 0, 0, 255]);
        assert_eq!(pixel_at(5, 14), &[255, 0, 0, 255]);
        assert_eq!(pixel_at(6, 14), &[0, 0, 0, 0]);
        assert!(compose_app_icon_cell_pixels(2, 2, &[0; 4]).is_none());
    }

    #[test]
    fn app_title_has_five_pixels_of_space_after_its_icon() {
        assert!((estimated_icon_text_gap() - APP_ICON_TEXT_GAP as f64).abs() < 0.5);
    }

    #[test]
    fn host_stats_footer_has_no_horizontal_separators() {
        let window = monitor_window(
            &SystemMonitorSnapshot::default(),
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let stats = window.sections[0]
            .elements
            .iter()
            .find_map(|element| match element {
                library::gui::WindowElement::Table(table) if table.id == "monitor-host-stats" => {
                    Some(table)
                }
                _ => None,
            })
            .expect("host stats table should be present");

        assert!(stats.columns.iter().all(|column| {
            column.borders.style == WindowBorderStyle::None
                && column.borders.sides == TableBorderSides::All
        }));
        assert!(stats
            .rows
            .iter()
            .all(|row| row.borders.is_some_and(|borders| {
                borders.style == WindowBorderStyle::None && borders.sides == TableBorderSides::All
            })));
    }

    #[test]
    fn sort_hit_regions_and_close_button_do_not_overlap() {
        assert_eq!(
            column_at((TABLE_X + 2.0, TABLE_Y + 2.0)),
            Some(SortColumn::Name)
        );
        assert_eq!(
            column_at((TABLE_X + COLUMNS[0].width + 2.0, TABLE_Y + 2.0)),
            Some(SortColumn::Cpu)
        );
        let kill_header_x = TABLE_X + COLUMNS[..5].iter().map(|column| column.width).sum::<f64>();
        assert_eq!(column_at((kill_header_x + 2.0, TABLE_Y + 2.0)), None);
        assert_eq!(
            column_at((
                TABLE_X + TABLE_WIDTH - TABLE_SCROLLBAR_WIDTH + 1.0,
                TABLE_Y + 2.0
            )),
            None
        );
        assert_eq!(column_at((TABLE_X, TABLE_Y - 1.0)), None);
        assert!(close_button_at((PANEL_WIDTH as f64 - 30.0, 20.0)));
        assert!(!close_button_at((TABLE_X + 2.0, TABLE_Y + 2.0)));
        assert_eq!(TABLE_HEADER_HEIGHT, 24.0);
    }

    #[test]
    fn scrollbar_tracks_application_overflow_and_clamps_to_final_row() {
        assert_eq!(maximum_scroll(0), 0.0);
        let start = scrollbar_geometry(60, 0.0).unwrap();
        let end = scrollbar_geometry(60, f64::MAX).unwrap();
        assert_eq!(start.thumb_y, start.track_y);
        assert!(end.thumb_y + end.thumb_height <= end.track_y + end.track_height);
        assert!(end.thumb_y > start.thumb_y);
        assert_eq!(start.x + start.width, TABLE_X + TABLE_WIDTH);
        assert_eq!(start.width, TABLE_SCROLLBAR_WIDTH);
        assert_eq!(VISIBLE_APPLICATION_ROWS, 5);
        assert_eq!(maximum_scroll(VISIBLE_APPLICATION_ROWS), 0.0);
        assert!(maximum_scroll(VISIBLE_APPLICATION_ROWS + 1) > 0.0);
        assert!(TABLE_ROW_HEIGHT > 0.0);
    }

    #[test]
    fn table_render_model_is_limited_to_visible_rows_and_pages_all_applications() {
        let applications = (0..60)
            .map(|id| application(id, &format!("app-{id}"), id as f32, id as u64))
            .collect::<Vec<_>>();
        let first = visible_applications(&applications, 0.0);
        let last = visible_applications(&applications, maximum_scroll(applications.len()));
        assert_eq!(first.len(), VISIBLE_APPLICATION_ROWS);
        assert_eq!(first[0].id, "app-0");
        assert_eq!(last.len(), VISIBLE_APPLICATION_ROWS);
        assert_eq!(
            last[0].id,
            format!("app-{}", applications.len() - VISIBLE_APPLICATION_ROWS)
        );
        assert_eq!(last.last().unwrap().id, "app-59");

        let snapshot = SystemMonitorSnapshot {
            applications,
            ..SystemMonitorSnapshot::default()
        };
        let window = monitor_window(
            &snapshot,
            SortColumn::Ram,
            SortDirection::Descending,
            0.0,
            None,
            None,
            false,
            false,
        );
        let elements = &window.sections[0].elements;
        assert_eq!(
            elements
                .iter()
                .filter(|element| matches!(
                    element,
                    library::gui::WindowElement::Button(button)
                        if button.id.starts_with("monitor-kill-")
                ))
                .count(),
            VISIBLE_APPLICATION_ROWS
        );
        assert_eq!(
            elements
                .iter()
                .filter(|element| matches!(element, library::gui::WindowElement::ProgressBar(_)))
                .count(),
            2
        );
    }

    #[test]
    fn summary_formatters_show_unavailable_and_binary_units() {
        assert_eq!(format_percent(None), "N/A");
        assert_eq!(format_temperature(Some(71.4)), "71°C");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_rate(1024), "1.0 KiB/s");
        assert_eq!(format_compact_bytes(1024), "1.0K");
        assert_eq!(format_compact_rate(1024), "1.0K/s");
    }
}
