//! Main draw frame coordinator.
//!
//! Orchestrates rendering of all dock surfaces: main dock row, window list popup,
//! context menu, widget bars, audio player bar, and system status bar.

use std::collections::HashMap;

use wayland_client::backend::ObjectId;
use wayland_client::Proxy;
use wayland_client::QueueHandle;

use crate::config::DockConfig;
use crate::models::system::WindowId;
use crate::state::AppState;
use crate::state::WindowState;

use super::bluetooth_popup;
use super::context_menu;
use super::dock;
use super::window_list;

pub struct DrawFrameData<'a> {
    pub apps_in_dock: &'a [String],
    pub running_by_app: &'a HashMap<String, Vec<ObjectId>>,
    pub windows: &'a HashMap<WindowId, WindowState>,
    pub audio_snapshot: &'a crate::models::AudioSnapshot,
    pub browser_tabs: Option<&'a crate::services::browser_tabs::BrowserTabsBridge>,
    pub phys_width: u32,
    pub phys_height: u32,
    pub surface_height: u32,
    pub dock_width: u32,
    pub dock_height: u32,
    pub dock_scale: f64,
    pub box_size: i32,
    pub spacing: i32,
    pub dock_output: &'a ObjectId,
    pub config: &'a DockConfig,
}

/// Wayland and GPU resources shared by dock-owned surfaces during a frame.
pub struct RenderResources<'a> {
    /// Queue handle used to create Wayland objects.
    pub qh: &'a QueueHandle<AppState>,
    /// Optional renderer available for GPU-backed surface updates.
    pub gpu_context: Option<&'a mut wgpu_api::Renderer>,
    /// DMA-BUF state used to export renderer textures to Wayland.
    pub dmabuf_state: &'a smithay_client_toolkit::dmabuf::DmabufState,
    /// Reusable texture pool owned by the Dock state.
    pub dmabuf_pool: &'a crate::render::dmabuf_export::DmabufPool,
    /// Shared-memory buffer allocator owned by the Dock state.
    pub slot_pool: &'a mut smithay_client_toolkit::shm::slot::SlotPool,
    /// Compositor state used to create child surfaces.
    pub compositor_state: &'a smithay_client_toolkit::compositor::CompositorState,
    /// Optional subcompositor needed to position popup surfaces.
    pub subcompositor: Option<&'a wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    /// Output registry used for surface placement and dimensions.
    pub output_state: &'a smithay_client_toolkit::output::OutputState,
}

impl AppState {
    pub fn draw(&mut self, qh: &QueueHandle<Self>, render_dock: bool) {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::AppStateDraw,
        );
        let box_size = self.config.icon_size as i32;
        let spacing = self.config.spacing as i32;

        let apps_in_dock = self.take_apps_in_dock_cache();
        for app_id in &apps_in_dock {
            if !self.icon_cache.contains_key(app_id) {
                self.request_icon_load(app_id.to_string());
            }
        }

        // Do not consume the initial invalidation before the compositor has
        // configured at least one layer surface. The configure event will set
        // it again, but preserving it here makes the deferred path robust.
        if !self.docks.iter().any(|dock| dock.configured) {
            self.needs_redraw = true;
            return;
        }
        self.sync_dock_handle_position();
        // Consume this invalidation before drawing. Any state changes discovered
        // below may set it again to schedule a follow-up frame.
        self.needs_redraw = false;

        let running_by_app = self.take_running_by_app_cache();

        for dock_instance in &mut self.docks {
            if !dock_instance.configured {
                continue;
            }

            let is_animating = self.bounce_app_id.is_some()
                || self.click_app_id.is_some()
                || self.minimize_app_id.is_some()
                || dock::has_active_gpu_animation();

            let dock_output_id = dock_instance.output.id();

            // Width and surface height are negotiated once during initialization
            // and then remain stable. Never call LayerSurface::set_size() from
            // draw(): that schedules another configure and used to create an
            // endless configure -> redraw -> new-SHM-buffer cycle.
            let dock_width = dock_instance.width;
            let surface_height = dock_instance.height;
            let dock_height: u32 = if super::dock_layout::is_vertical(&self.config.anchor) {
                dock_width
            } else {
                surface_height
            };

            let dock_scale = dock_instance.scale_factor.max(0.25);
            let scale_int = dock_scale.round().max(1.0) as i32;
            let dock_alpha = if self.dock_manually_hidden {
                0.0
            } else {
                self.hide_state.current_alpha
            };

            let phys_width = (dock_width as f64 * dock_scale).round() as u32;
            let phys_height = (surface_height as f64 * dock_scale).round() as u32;

            if phys_width == 0 || phys_height == 0 {
                continue;
            }

            let frame = DrawFrameData {
                apps_in_dock: &apps_in_dock,
                running_by_app: &running_by_app,
                windows: &self.windows,
                audio_snapshot: &self.audio_snapshot,
                browser_tabs: self.browser_tabs_bridge.as_ref(),
                phys_width,
                phys_height,
                surface_height,
                dock_width,
                dock_height,
                dock_scale,
                box_size,
                spacing,
                dock_output: &dock_output_id,
                config: &self.config,
            };

            if let Some(handle) = dock_instance.dock_handle_surface.as_mut() {
                super::dock_handle::draw(handle, &mut self.pool, dock_scale, &frame.config.anchor);
            }

            // Popups
            // FIX (v1.5.5): Pass dmabuf_pool reference to all popup draw functions
            // so they can reuse pooled DMABUF textures instead of allocating new ones.
            window_list::draw_window_list_popup(
                dock_instance,
                &frame,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                &self.interaction,
                &self.window_list_state,
                self.pipewire_capture.as_ref(),
            );
            context_menu::draw_context_menu_popup(
                dock_instance,
                &frame,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                &self.menu_state,
                &self.interaction,
            );
            // audio_popup::draw_audio_popup(...);
            // Bluetooth popup — the BT icon on the dashed block opens a subsurface popup.
            // Render the Bluetooth popup through the wgpu GPU path.
            bluetooth_popup::draw_bluetooth_popup(
                dock_instance,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                self.bluetooth_panel_open,
                &self.bluetooth_snapshot,
                &self.config,
            );
            // rclone_popup::draw_rclone_popup(...);
            // process_popup::draw_process_popup(...);

            // The application row and utility surfaces are independent visual
            // regions. Only the app row is rendered into the top-level surface.
            let first_buffer = dock_instance.current_buffer.is_none();
            if render_dock || first_buffer {
                dock::draw_main_dock(
                    dock_instance,
                    &frame,
                    dock::MainDockRenderState {
                        manually_hidden: self.dock_manually_hidden,
                        visibility_alpha: dock_alpha,
                        icon_cache: &self.icon_cache,
                        badges: &self.badges,
                        is_dragging: self.is_dragging,
                        dragged_app_id: self.dragged_app_id.as_ref(),
                        interaction: &self.interaction,
                        is_animating,
                        scale_int,
                        bounce_app_id: self.bounce_app_id.take(),
                        click_app_id: self.click_app_id.take(),
                        minimize_app_id: self.minimize_app_id.take(),
                    },
                    RenderResources {
                        qh,
                        gpu_context: self.gpu_context.as_mut(),
                        dmabuf_state: &self.dmabuf_state,
                        dmabuf_pool: &self.dmabuf_pool,
                        slot_pool: &mut self.pool,
                        compositor_state: &self.compositor_state,
                        subcompositor: self.subcompositor.as_ref(),
                        output_state: &self.output_state,
                    },
                );
                // Verify pending focus action and trigger click animation if succeeded
                if let Some(ref app_id) = self.pending_focus_app_id {
                    let focus_verified = self.windows.values().any(|w| {
                        w.app_id.as_ref().map(|a| a.as_str() == app_id.as_str()) == Some(true)
                            && w.focused
                    });
                    if focus_verified {
                        self.click_app_id = Some(app_id.clone());
                    }
                }
                self.pending_focus_app_id = None;
            }

            // Side bars: remaining widgets are disabled.
            // super::widget_bar::draw_status_widget_bar(...);
            // side_bars::draw_bottom_system_bar(...);

            // Dashed block — separate layer surface to the left of the dock
            super::dashed_block::draw_dashed_block(
                dock_instance,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                dock_alpha,
                &self.config,
                &self.system_bar,
            );

            // Process-discovered background applications sit to the left of the keyboard block.
            super::running_apps_block::draw_running_apps_block(
                dock_instance,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                &self.background_apps,
                dock_alpha,
                &self.config,
            );

            // Desktop-file grid at the lower-left screen corner.
            let grid_output_size = self
                .output_state
                .info(&dock_instance.output)
                .and_then(|info| info.logical_size)
                .unwrap_or((1920, 1080));
            super::screen_grid::draw_screen_grid(
                dock_instance,
                &mut self.pool,
                &self.config,
                &self.desktop_file_grid,
                grid_output_size,
                &self.compositor_state,
                qh,
            );

            // Date/time block — separate layer surface to the right of the dock
            super::date_time_block::draw_date_time_block(
                dock_instance,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                dock_alpha,
                &self.config,
            );
            super::user_menu::draw_menu_popup(
                dock_instance,
                RenderResources {
                    qh,
                    gpu_context: self.gpu_context.as_mut(),
                    dmabuf_state: &self.dmabuf_state,
                    dmabuf_pool: &self.dmabuf_pool,
                    slot_pool: &mut self.pool,
                    compositor_state: &self.compositor_state,
                    subcompositor: self.subcompositor.as_ref(),
                    output_state: &self.output_state,
                },
                &self.config,
            );

            dock_instance.status_strip_rendered = true;
        }

        self.hide_state.just_became_visible = false;
        self.hide_state.just_became_hidden = false;

        // Return cached data to avoid rebuilding on next frame
        self.put_apps_in_dock_back(apps_in_dock);
        self.put_running_by_app_back(running_by_app);
    }
}
