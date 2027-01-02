//! Interaction state helpers.
//!
//! Utility methods for querying and updating interaction state.

use super::AppState;
use crate::models::system::WindowId;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wayland_client::backend::ObjectId;
use wayland_client::QueueHandle;

use crate::geometry::popup::{PopupGeometry, PopupPlacement, PopupType};

fn migrate_steam_game_pin(pinned_apps: &mut Vec<String>, source_pin: &str, steam_id: &str) -> bool {
    let Some(source_index) = pinned_apps
        .iter()
        .position(|pinned| pinned.eq_ignore_ascii_case(source_pin))
    else {
        return false;
    };

    let target_already_pinned = pinned_apps
        .iter()
        .enumerate()
        .any(|(index, pinned)| index != source_index && pinned.eq_ignore_ascii_case(steam_id));
    if target_already_pinned {
        pinned_apps.remove(source_index);
    } else {
        pinned_apps[source_index] = steam_id.to_string();
    }
    true
}

impl AppState {
    pub fn update_focus_timer(&mut self) {
        if self.focus_action_performed {
            if let Some(time) = self.focus_action_time {
                if time.elapsed() >= std::time::Duration::from_secs(1) {
                    self.focus_action_performed = false;
                    self.focus_action_time = None;
                }
            }
        }
    }

    pub fn update_dnd_hover_target(&mut self, x: f64, y: f64) {
        let new_app = self.get_app_id_at_location(x, y);
        let apps_in_dock = self.get_apps_in_dock();
        let new_index = new_app.and_then(|app_id| apps_in_dock.iter().position(|id| id == &app_id));

        if self.dnd_state.hovered_dock_index != new_index {
            self.dnd_state.hovered_dock_index = new_index;
            self.needs_redraw = true;
        }
    }

    pub fn handle_file_drop_on_icon(&mut self, x: f64, y: f64, file_paths: Vec<PathBuf>) {
        if file_paths.is_empty() {
            return;
        }

        if let Some(app_id) = self.get_app_id_at_location(x, y) {
            self.launch_application(&app_id, &file_paths);
        }
    }

    /// Builds a request from the stable pin record and queues it through the
    /// native LaunchManager; paths that cannot be represented losslessly are
    /// rejected rather than changed through a lossy UTF-8 conversion.
    pub fn launch_application(&mut self, app_id: &str, file_paths: &[PathBuf]) {
        let normalized_app_id = crate::handlers::dock::normalize_app_id(app_id);
        let mut files = Vec::with_capacity(file_paths.len());
        for path in file_paths {
            let Some(path) = path.to_str() else {
                tracing::error!(app_id = %normalized_app_id, path = %path.display(), "Cannot pass non-UTF-8 path through launch request");
                return;
            };
            files.push(path.to_owned());
        }
        let request = crate::launch::request_for_app(&self.pin_document, &normalized_app_id, files);
        if let Err(error) = self.submit_launch_request(request) {
            tracing::error!(app_id = %normalized_app_id, %error, "Could not queue application launch");
        }
    }

    /// Queues a named desktop action through GIO's desktop-action API.
    pub fn launch_desktop_action(&mut self, app_id: &str, action_id: &str) {
        let normalized_app_id = crate::handlers::dock::normalize_app_id(app_id);
        let mut request =
            crate::launch::request_for_app(&self.pin_document, &normalized_app_id, Vec::new());
        crate::launch::prepare_desktop_action_request(&mut request, &normalized_app_id, action_id);
        if let Err(error) = self.submit_launch_request(request) {
            tracing::error!(app_id = %normalized_app_id, action_id, %error, "Could not queue desktop action");
        }
    }

    /// Opens a file using the selected GIO URI handler, or directly activates a
    /// selected `.desktop` entry through its GIO desktop application metadata.
    pub fn launch_file_path(&mut self, path: &Path) {
        if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("desktop"))
        {
            let Some(path) = path.to_str() else {
                tracing::error!(path = %path.display(), "Cannot launch a non-UTF-8 desktop entry path");
                return;
            };
            let request = launch_request(
                launch_core::PinId::new(format!("transient-desktop-file:{path}")),
                launch_core::LaunchTarget::DesktopFile {
                    path: path.to_owned(),
                },
            );
            if let Err(error) = self.submit_launch_request(request) {
                tracing::error!(path, %error, "Could not queue desktop-file activation");
            }
        } else {
            use gio::prelude::*;
            let uri = gio::File::for_path(path).uri().to_string();
            self.launch_uri(&uri);
        }
    }

    /// Opens a URI with its selected GIO handler through the launch manager.
    pub fn launch_uri(&mut self, uri: &str) {
        let request = launch_request(
            launch_core::PinId::new(format!("transient-uri:{uri}")),
            launch_core::LaunchTarget::Uri {
                uri: uri.to_owned(),
            },
        );
        if let Err(error) = self.submit_launch_request(request) {
            tracing::error!(uri, %error, "Could not queue URI activation");
        }
    }

    /// Reconciles the existing UI projection with persisted pin records before
    /// atomically saving order and identity metadata.
    pub fn persist_pin_document(&mut self) -> io::Result<()> {
        self.pin_document
            .reconcile_app_id_projection(&self.pinned_apps);
        crate::cache::persistence::save_pin_document(&self.pin_document)
    }

    /// Computes window-list bounds in the dock surface's physical coordinate space.
    /// Popup subsurfaces are children of the dock, so y=0 is the top of the dock.
    pub fn get_window_list_bounds(
        &self,
        phys_width: i32,
        phys_height: i32,
        scale_factor: f32,
    ) -> (i32, i32, i32, i32) {
        let dock = self.docks.first();
        let dock_width = dock
            .map(|d| (d.width as f64 * d.scale_factor).round() as i32)
            .unwrap_or(phys_width.max(1));
        let dock_height = dock
            .map(|d| (d.height as f64 * d.scale_factor).round() as i32)
            .unwrap_or(phys_height.max(1));
        let scale = dock.map(|d| d.scale_factor as f32).unwrap_or(scale_factor);

        let target = self
            .window_list_state
            .target_app_id
            .as_deref()
            .unwrap_or_default();
        let apps = self.get_apps_in_dock();
        let is_vertical = crate::app::dock_layout::is_vertical(&self.config.anchor);
        let anchor_axis = crate::pointer::coordinates::calculate_popup_anchor(
            self,
            target,
            &apps,
            if is_vertical { dock_height } else { dock_width },
            scale as f64,
            (60, 48, 8, 0),
        );
        let item_count = self.window_count_for_app(target) as i32;
        let (anchor_x, anchor_y) = if is_vertical {
            (0, anchor_axis)
        } else {
            (anchor_axis, 0)
        };
        let geom = PopupGeometry::compute_bounds_for_anchor(
            PopupType::WindowList,
            PopupPlacement {
                anchor_x,
                anchor_y,
                dock_width,
                dock_height,
                item_count,
                scale_factor: scale,
                anchor: self.config.anchor.clone(),
            },
        );
        (geom.x, geom.y, geom.phys_width, geom.phys_height)
    }

    /// Computes context-menu bounds in the dock surface's physical coordinate space.
    pub fn get_context_menu_bounds(
        &self,
        phys_width: i32,
        phys_height: i32,
        scale_factor: f32,
    ) -> (i32, i32, i32, i32) {
        let dock = self.docks.first();
        let dock_width = dock
            .map(|d| (d.width as f64 * d.scale_factor).round() as i32)
            .unwrap_or(phys_width.max(1));
        let dock_height = dock
            .map(|d| (d.height as f64 * d.scale_factor).round() as i32)
            .unwrap_or(phys_height.max(1));
        let scale = dock.map(|d| d.scale_factor as f32).unwrap_or(scale_factor);

        let (anchor_x, anchor_y) = if let Some((x, y)) = self.menu_state.anchor_override {
            (
                (x as f64 * scale as f64).round() as i32,
                (y as f64 * scale as f64).round() as i32,
            )
        } else {
            let target = self.menu_state.target_app_id.as_deref().unwrap_or_default();
            let apps = self.get_apps_in_dock();
            let is_vertical = crate::app::dock_layout::is_vertical(&self.config.anchor);
            let anchor_axis = crate::pointer::coordinates::calculate_popup_anchor(
                self,
                target,
                &apps,
                if is_vertical { dock_height } else { dock_width },
                scale as f64,
                (60, 48, 8, 0),
            );
            if is_vertical {
                (0, anchor_axis)
            } else {
                (anchor_axis, 0)
            }
        };
        let item_count = self.menu_state.items.len() as i32;
        let geom = PopupGeometry::compute_bounds_for_anchor(
            PopupType::ContextMenu,
            PopupPlacement {
                anchor_x,
                anchor_y,
                dock_width,
                dock_height,
                item_count,
                scale_factor: scale,
                anchor: self.config.anchor.clone(),
            },
        );
        (geom.x, geom.y, geom.phys_width, geom.phys_height)
    }

    /// Sends an icon load request to the background worker pool asynchronously
    pub fn request_icon_load(&mut self, app_id: String) {
        if self.icon_cache.contains_key(&app_id) {
            crate::diagnostics::icon_debug(format_args!(
                "request skipped app_id={app_id}: already cached"
            ));
            return;
        }
        if !self.pending_icon_searches.insert(app_id.clone()) {
            crate::diagnostics::icon_debug(format_args!(
                "request skipped app_id={app_id}: already pending"
            ));
            return;
        }

        // Present a loading/fallback result as soon as the background request
        // completes, without creating a periodic animation on the main thread.
        self.needs_redraw = true;

        // Push into the channel queue instantly with zero thread-spawn overhead
        crate::diagnostics::icon_debug(format_args!(
            "request queued app_id={app_id} size={}",
            self.config.icon_size
        ));
        self.icon_load
            .request(app_id.clone(), app_id, self.config.icon_size);
    }

    /// Queues a Steam artwork override when a window's own process or exact title
    /// identifies an installed Steam game, and retains its launch ID for pinning.
    pub fn request_steam_icon_for_window(&mut self, window_id: &crate::models::system::WindowId) {
        let Some((app_id, title, process_id)) = self.windows.get(window_id).map(|window| {
            (
                window.app_id.as_ref().map(|app_id| app_id.0.clone()),
                window.title.clone(),
                window.process_id,
            )
        }) else {
            return;
        };
        let Some(app_id) = app_id else {
            return;
        };
        let process_id = process_id.map(|process_id| sysinfo::Pid::from_u32(process_id.0));
        let Some(steam_icon_id) = crate::resolvers::steam::resolve_steam_icon_id_for_window(
            &app_id,
            &title,
            &self.sys_scanner,
            process_id,
        ) else {
            if self.steam_launch_targets.remove(window_id).is_some() {
                self.invalidate_dock_app_cache();
                self.needs_redraw = true;
            }
            return;
        };

        let previous_target = self
            .steam_launch_targets
            .insert(window_id.clone(), steam_icon_id.clone());
        if previous_target.as_deref() != Some(steam_icon_id.as_str()) {
            self.invalidate_dock_app_cache();
            self.needs_redraw = true;
        }

        // Earlier versions stored a Steam game's compositor app ID (often
        // `gamescope`) as the pin. Replace that pin once its exact game AppID is
        // known so it remains launchable after the window closes.
        let source_pin = crate::handlers::dock::normalize_app_id(&app_id);
        if migrate_steam_game_pin(&mut self.pinned_apps, &source_pin, &steam_icon_id) {
            self.pin_document
                .migrate_app_id_projection(&source_pin, &steam_icon_id);
            if let Err(error) = self.persist_pin_document() {
                tracing::warn!("failed to migrate Steam game pin: {error}");
            }
            self.invalidate_dock_app_cache();
            self.needs_redraw = true;
        }

        let request_identity = (app_id.clone(), steam_icon_id.clone());
        if !self.steam_icon_requests.insert(request_identity) {
            return;
        }

        crate::diagnostics::icon_debug(format_args!(
            "Steam window association app_id={} title={:?} pid={:?} lookup_app_id={}",
            app_id,
            title,
            process_id.map(|pid| pid.as_u32()),
            steam_icon_id
        ));
        self.pending_icon_searches.insert(app_id.clone());
        self.needs_redraw = true;
        self.icon_load
            .request(app_id, steam_icon_id, self.config.icon_size);
    }

    /// Returns the Steam game's launch ID associated with a live Wayland window.
    pub fn steam_launch_target_for_window(&self, object_id: &ObjectId) -> Option<&str> {
        self.steam_launch_targets
            .get(&WindowId(object_id.clone()))
            .map(String::as_str)
    }

    /// Polls background load queue and returns true if any new icons were inserted
    pub fn process_loaded_icons(&mut self) -> bool {
        let mut updated = false;

        while let Ok(result) = self.icon_rx.try_recv() {
            self.pending_icon_searches.remove(&result.app_id);
            let app_id = result.app_id.clone();
            crate::diagnostics::icon_debug(format_args!(
                "result received app_id={app_id} size={}",
                result.size
            ));
            // Store icon pixels as Arc<[u8]> so rendering consumers can share
            // the cached data instead of copying it.
            self.icon_cache.insert(
                app_id.clone(),
                (Arc::from(result.rgba.as_slice()), result.size),
            );
            if let Some(anim) = result.animation {
                self.animations.insert(app_id, anim);
            } else {
                // A previously animated icon can become static after a reload.
                // Remove the old clock so it cannot keep the main loop awake.
                self.animations.remove(&app_id);
            }
            updated = true;
        }

        updated
    }

    pub fn update_hover_and_hide_timers(&mut self) -> bool {
        let state_changed = false;
        /*
        // 1. Immediately dismiss hover popup when pointer leaves surface
        if !self.interaction.pointer_inside && self.hover_state.is_visible {
            self.hover_state.is_visible = false;
            self.hover_state.app_id = None;
            self.hover_state.last_leave_time = None;
            self.needs_redraw = true;
            state_changed = true;
        }
        */

        // 2. Evaluate proximity (sole authority for proximity updates)
        let is_near = self.check_dock_proximity();
        self.interaction.is_pointer_near = is_near;

        // Hide animation timing is owned by interaction::update(). This legacy
        // helper only evaluates proximity; it must never become a second clock.
        state_changed
    }

    /// Advances animation timers and updates compositor input regions on visibility changes.
    pub fn update_animations(&mut self, qh: &QueueHandle<AppState>) {
        // Do not tick hide_state here.  interaction::update() is the sole owner
        // of the hide animation clock. This method only applies edge transitions
        // to the Wayland input region.
        // Full surface horizontal bounds
        let container_start_x = 0;

        // Synchronize Wayland input regions when transitioning between hidden and visible.
        // A zero width means each DockInstance's negotiated width is used.
        if self.hide_state.just_became_hidden {
            self.set_dock_input_region(
                true,
                container_start_x,
                0,
                self.dock_manually_hidden,
                &self.config.anchor,
                qh,
            );
            self.hide_state.just_became_hidden = false;
        } else if self.hide_state.just_became_visible {
            self.set_dock_input_region(
                false,
                0,
                0,
                self.dock_manually_hidden,
                &self.config.anchor,
                qh,
            );
            self.hide_state.just_became_visible = false;
        }

        // No redraw is requested here: the caller already observes the animation
        // transition from interaction::update().
    }
}

fn launch_request(
    pin_id: launch_core::PinId,
    target: launch_core::LaunchTarget,
) -> launch_core::LaunchRequest {
    launch_core::LaunchRequest {
        launch_id: launch_core::LaunchId::new(String::new()),
        pin_id,
        target,
        desktop_action: None,
        match_hints: launch_core::MatchHints::default(),
        files: Vec::new(),
        environment: launch_core::EnvironmentPolicy::default(),
        activation: None,
        cwd: None,
    }
}

#[cfg(test)]
mod tests {
    use super::migrate_steam_game_pin;

    #[test]
    fn migrates_legacy_gamescope_pin_without_changing_its_order() {
        let mut pinned = vec![
            "steam".to_string(),
            "gamescope".to_string(),
            "firefox".to_string(),
        ];

        assert!(migrate_steam_game_pin(
            &mut pinned,
            "gamescope",
            "steam_icon_730"
        ));
        assert_eq!(pinned, ["steam", "steam_icon_730", "firefox"]);
    }

    #[test]
    fn removes_legacy_pin_when_game_id_is_already_pinned() {
        let mut pinned = vec!["gamescope".to_string(), "steam_icon_730".to_string()];

        assert!(migrate_steam_game_pin(
            &mut pinned,
            "gamescope",
            "steam_icon_730"
        ));
        assert_eq!(pinned, ["steam_icon_730"]);
    }
}
