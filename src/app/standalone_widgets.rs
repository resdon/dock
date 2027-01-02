//! Launch and lifecycle management for the compact status widgets.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::config::{DockAnchor, DockConfig};

/// A standalone status widget launched from the dock's dashed icon strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandaloneWidget {
    /// Network link and throughput panel.
    Network,
    /// Keyboard layout status and selection panel.
    Keyboard,
    /// Process and system resource monitor.
    Monitor,
    /// Mounted volumes and filesystem capacity panel.
    MountedVolumes,
    /// Volume mixer panel.
    AudioMixer,
    /// Bluetooth device-management panel.
    Bluetooth,
    /// Read-only panel listing connected USB devices.
    ConnectedDevices,
    /// Persistent history of desktop and Dock-observed notifications.
    Notifications,
    /// Dock configuration and reconfigure panel.
    Settings,
    /// Desktop-grid, icon-size and wallpaper panel.
    DesktopSettings,
}

impl StandaloneWidget {
    /// Returns the executable associated with this status icon.
    pub fn executable_name(self) -> &'static str {
        match self {
            Self::Network => "network-widget",
            Self::Keyboard => "keyboard-widget",
            Self::Monitor => "monitor-widget",
            Self::MountedVolumes => "volume-widget",
            Self::AudioMixer => "audio-widget",
            Self::Bluetooth => "bluetooth-widget",
            Self::ConnectedDevices => "devices-widget",
            Self::Notifications => "notification-widget",
            Self::Settings => "settings-widget",
            Self::DesktopSettings => "desktop-settings-widget",
        }
    }

    fn panel_dimensions(self) -> (i32, i32) {
        let defaults = match self {
            Self::Network => (163, 192),
            Self::Keyboard => (148, 104),
            Self::Monitor => (440, 284),
            Self::MountedVolumes => (420, 360),
            Self::AudioMixer => (380, 384),
            Self::Bluetooth => (380, 360),
            Self::ConnectedDevices => (380, 360),
            Self::Notifications => (460, 480),
            Self::Settings => (420, 420),
            Self::DesktopSettings => (420, 380),
        };
        let settings = crate::widget_config::load_widget_settings(self.executable_name());
        let custom_dimensions = matches!(self, Self::Network);
        (
            if custom_dimensions {
                settings.panel_width.unwrap_or(defaults.0 as u32)
            } else {
                defaults.0 as u32
            } as i32,
            if custom_dimensions {
                settings.panel_height.unwrap_or(defaults.1 as u32)
            } else {
                defaults.1 as u32
            } as i32,
        )
    }
}

/// Calculates a standalone panel position adjacent to the tray on the clicked output.
///
/// Coordinates are logical pixels relative to the output's top-left corner. Panels
/// are centered over the tray for horizontal docks and placed inward from the tray
/// for vertical docks; positions are clamped to the output bounds.
pub fn popup_position(
    widget: StandaloneWidget,
    config: &DockConfig,
    dock_size: (i32, i32),
    output_size: (i32, i32),
) -> (i32, i32) {
    let output_width = output_size.0.max(1);
    let output_height = output_size.1.max(1);
    let (panel_width, panel_height) = widget.panel_dimensions();
    if widget == StandaloneWidget::Settings {
        return (
            ((output_width - panel_width) / 2).clamp(0, (output_width - panel_width).max(0)),
            (output_height - panel_height - crate::app::dock_handle::HANDLE_SURFACE_HEIGHT - 48)
                .clamp(0, (output_height - panel_height).max(0)),
        );
    }
    if widget == StandaloneWidget::DesktopSettings {
        return (
            ((output_width - panel_width) / 2).clamp(0, (output_width - panel_width).max(0)),
            ((output_height - panel_height) / 2).clamp(0, (output_height - panel_height).max(0)),
        );
    }
    let block_width = config.dashed_block_width as i32;
    let block_height = config.dashed_block_height as i32;
    let gap = config.dashed_block_gap_from_dock as i32;
    let margin = config.margin.max(0);

    let (tray_x, tray_y) = match config.anchor {
        DockAnchor::Bottom | DockAnchor::Top => {
            let dock_left = output_width / 2 - dock_size.0.max(0) / 2;
            let tray_x = (dock_left - gap - block_width).max(0);
            let tray_y = match config.anchor {
                DockAnchor::Bottom => (output_height - margin - block_height).max(0),
                _ => margin,
            };
            (tray_x, tray_y)
        }
        DockAnchor::Left | DockAnchor::Right => {
            let tray_x = match config.anchor {
                DockAnchor::Left => margin,
                _ => (output_width - margin - block_width).max(0),
            };
            let dock_bottom = output_height / 2 + dock_size.1.max(0) / 2;
            let bottom_margin = (output_height - dock_bottom - gap).max(0);
            let tray_y = output_height - bottom_margin - block_height;
            (tray_x, tray_y)
        }
    };

    let (panel_x, panel_y) = match config.anchor {
        DockAnchor::Bottom => (
            tray_x + (block_width - panel_width) / 2,
            tray_y - panel_height - gap,
        ),
        DockAnchor::Top => (
            tray_x + (block_width - panel_width) / 2,
            tray_y + block_height + gap,
        ),
        DockAnchor::Left => (
            tray_x + block_width + gap,
            tray_y + (block_height - panel_height) / 2,
        ),
        DockAnchor::Right => (
            tray_x - panel_width - gap,
            tray_y + (block_height - panel_height) / 2,
        ),
    };

    (
        panel_x.clamp(0, (output_width - panel_width).max(0)),
        panel_y.clamp(0, (output_height - panel_height).max(0)),
    )
}

/// Result of toggling one of the standalone widget processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetToggle {
    /// The requested widget process was started.
    Opened,
    /// The requested widget process was stopped.
    Closed,
}

/// Owns the single widget process launched through the dock's status strip.
///
/// Only one panel is launched at a time because the panel is positioned beside
/// the clicked status strip. Switching icons closes the current panel before
/// starting the selected one.
#[derive(Default)]
pub struct StandaloneWidgetProcesses {
    active: Option<(StandaloneWidget, Child)>,
}

impl StandaloneWidgetProcesses {
    /// Toggles a standalone panel at the supplied output-relative position,
    /// resolving its executable beside the dock binary first and through `PATH`
    /// as a fallback.
    pub fn toggle(
        &mut self,
        widget: StandaloneWidget,
        position: (i32, i32),
        output_name: Option<&str>,
    ) -> io::Result<WidgetToggle> {
        self.toggle_with_keyboard_state(widget, position, output_name, &[], None)
    }

    /// Toggles a standalone widget and supplies the current XKB layouts to the
    /// keyboard panel. Subsequent active-layout changes are streamed over the
    /// keyboard panel's standard input.
    pub fn toggle_with_keyboard_state(
        &mut self,
        widget: StandaloneWidget,
        position: (i32, i32),
        output_name: Option<&str>,
        layouts: &[String],
        selected_layout: Option<&str>,
    ) -> io::Result<WidgetToggle> {
        let executable = sibling_executable(widget.executable_name())
            .unwrap_or_else(|| PathBuf::from(widget.executable_name()));
        let mut command = Command::new(executable);
        command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env("DOCK_WIDGET_X", position.0.to_string())
            .env("DOCK_WIDGET_Y", position.1.to_string());
        if widget == StandaloneWidget::Keyboard {
            command
                .stdin(Stdio::piped())
                .env("DOCK_KEYBOARD_LAYOUTS", layouts.join(","))
                .env("DOCK_KEYBOARD_PARENT_UPDATES", "1");
            if let Some(selected_layout) = selected_layout {
                command.env("DOCK_KEYBOARD_SELECTED_LAYOUT", selected_layout);
            } else {
                command.env_remove("DOCK_KEYBOARD_SELECTED_LAYOUT");
            }
        } else {
            command.stdin(Stdio::null());
        }
        if let Some(output_name) = output_name {
            command.env("DOCK_WIDGET_OUTPUT_NAME", output_name);
        } else {
            command.env_remove("DOCK_WIDGET_OUTPUT_NAME");
        }
        if matches!(
            widget,
            StandaloneWidget::Settings | StandaloneWidget::DesktopSettings
        ) {
            if let Some(path) = crate::dock_control::socket_path_for_process(std::process::id()) {
                command.env("DOCK_CONTROL_SOCKET", path);
            } else {
                command.env_remove("DOCK_CONTROL_SOCKET");
            }
        } else {
            command.env_remove("DOCK_CONTROL_SOCKET");
        }
        self.toggle_with(widget, || command.spawn())
    }

    /// Sends the latest active layout to a running panel launched from Dock.
    pub fn update_keyboard_layout(&mut self, layout: &str) -> io::Result<()> {
        let Some((StandaloneWidget::Keyboard, child)) = self.active.as_mut() else {
            return Ok(());
        };
        if let Some(stdin) = child.stdin.as_mut() {
            writeln!(stdin, "{layout}")?;
            stdin.flush()?;
        }
        Ok(())
    }

    fn toggle_with(
        &mut self,
        widget: StandaloneWidget,
        spawn: impl FnOnce() -> io::Result<Child>,
    ) -> io::Result<WidgetToggle> {
        let active_state = match self.active.as_mut() {
            Some((active_widget, child)) => Some((*active_widget, child.try_wait()?)),
            None => None,
        };

        match active_state {
            Some((_, Some(_))) => self.active = None,
            Some((active_widget, None)) if active_widget == widget => {
                self.stop()?;
                return Ok(WidgetToggle::Closed);
            }
            Some((_, None)) => self.stop()?,
            None => {}
        }

        self.active = Some((widget, spawn()?));
        Ok(WidgetToggle::Opened)
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some((_, mut child)) = self.active.take() {
            if child.try_wait()?.is_none() {
                child.kill()?;
                child.wait()?;
            }
        }
        Ok(())
    }
}

impl Drop for StandaloneWidgetProcesses {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            tracing::warn!(%error, "Failed to stop standalone status widget");
        }
    }
}

fn sibling_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join(name);
    path.is_file().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::{popup_position, StandaloneWidget, StandaloneWidgetProcesses, WidgetToggle};
    use crate::config::{DockAnchor, DockConfig};
    use std::process::{Command, Stdio};

    fn widget_test_config(anchor: DockAnchor) -> DockConfig {
        DockConfig {
            anchor,
            margin: 10,
            dashed_block_gap_from_dock: 4,
            dashed_block_width: 84,
            dashed_block_height: 56,
            ..DockConfig::default()
        }
    }

    #[test]
    fn icons_resolve_to_their_standalone_widget_binaries() {
        assert_eq!(
            StandaloneWidget::Network.executable_name(),
            "network-widget"
        );
        assert_eq!(
            StandaloneWidget::Keyboard.executable_name(),
            "keyboard-widget"
        );
        assert_eq!(
            StandaloneWidget::Monitor.executable_name(),
            "monitor-widget"
        );
        assert_eq!(
            StandaloneWidget::MountedVolumes.executable_name(),
            "volume-widget"
        );
        assert_eq!(
            StandaloneWidget::AudioMixer.executable_name(),
            "audio-widget"
        );
        assert_eq!(
            StandaloneWidget::Bluetooth.executable_name(),
            "bluetooth-widget"
        );
        assert_eq!(
            StandaloneWidget::ConnectedDevices.executable_name(),
            "devices-widget"
        );
        assert_eq!(
            StandaloneWidget::Notifications.executable_name(),
            "notification-widget"
        );
    }

    #[test]
    fn toggling_the_active_widget_closes_its_child_process() {
        let mut processes = StandaloneWidgetProcesses::default();
        let spawn = || Command::new("sleep").arg("30").spawn();

        assert_eq!(
            processes
                .toggle_with(StandaloneWidget::Network, spawn)
                .unwrap(),
            WidgetToggle::Opened
        );
        assert_eq!(
            processes
                .toggle_with(StandaloneWidget::Network, || unreachable!())
                .unwrap(),
            WidgetToggle::Closed
        );
        assert!(processes.active.is_none());
    }

    #[test]
    fn selecting_another_widget_replaces_the_running_child() {
        let mut processes = StandaloneWidgetProcesses::default();

        assert_eq!(
            processes
                .toggle_with(StandaloneWidget::Network, || {
                    Command::new("sleep").arg("30").spawn()
                })
                .unwrap(),
            WidgetToggle::Opened
        );
        assert_eq!(
            processes
                .toggle_with(StandaloneWidget::Bluetooth, || {
                    Command::new("sleep").arg("30").spawn()
                })
                .unwrap(),
            WidgetToggle::Opened
        );
        assert_eq!(
            processes.active.as_ref().map(|(widget, _)| *widget),
            Some(StandaloneWidget::Bluetooth)
        );
    }

    #[test]
    fn active_keyboard_layout_is_forwarded_to_the_keyboard_child() {
        let mut processes = StandaloneWidgetProcesses::default();
        assert_eq!(
            processes
                .toggle_with(StandaloneWidget::Keyboard, || {
                    Command::new("sh")
                        .args(["-c", "IFS= read -r layout && [ \"$layout\" = RU ]"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                })
                .unwrap(),
            WidgetToggle::Opened
        );

        processes.update_keyboard_layout("RU").unwrap();
        let (_, mut child) = processes.active.take().unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn panels_open_inward_from_the_tray_for_each_dock_anchor() {
        let mut config = widget_test_config(DockAnchor::Bottom);
        assert_eq!(
            popup_position(StandaloneWidget::Network, &config, (72, 48), (1920, 1080)),
            (797, 818)
        );

        config.anchor = DockAnchor::Top;
        assert_eq!(
            popup_position(StandaloneWidget::Network, &config, (72, 48), (1920, 1080)),
            (797, 70)
        );

        config.anchor = DockAnchor::Left;
        assert_eq!(
            popup_position(StandaloneWidget::Network, &config, (72, 48), (1920, 1080)),
            (98, 444)
        );

        config.anchor = DockAnchor::Right;
        assert_eq!(
            popup_position(StandaloneWidget::Network, &config, (72, 48), (1920, 1080)),
            (1659, 444)
        );
    }

    #[test]
    fn keyboard_panel_uses_compact_dimensions_for_tray_alignment() {
        let config = widget_test_config(DockAnchor::Bottom);

        assert_eq!(
            popup_position(StandaloneWidget::Keyboard, &config, (72, 48), (1920, 1080),),
            (804, 906)
        );
    }

    #[test]
    fn mounted_volumes_panel_uses_tray_relative_position_for_each_anchor() {
        let mut config = widget_test_config(DockAnchor::Bottom);
        assert_eq!(
            popup_position(
                StandaloneWidget::MountedVolumes,
                &config,
                (72, 48),
                (1920, 1080),
            ),
            (668, 650)
        );

        config.anchor = DockAnchor::Top;
        assert_eq!(
            popup_position(
                StandaloneWidget::MountedVolumes,
                &config,
                (72, 48),
                (1920, 1080),
            ),
            (668, 70)
        );

        config.anchor = DockAnchor::Left;
        assert_eq!(
            popup_position(
                StandaloneWidget::MountedVolumes,
                &config,
                (72, 48),
                (1920, 1080),
            ),
            (98, 360)
        );

        config.anchor = DockAnchor::Right;
        assert_eq!(
            popup_position(
                StandaloneWidget::MountedVolumes,
                &config,
                (72, 48),
                (1920, 1080),
            ),
            (1402, 360)
        );
    }

    #[test]
    fn monitor_panel_uses_wide_tray_relative_position_for_each_anchor() {
        let mut config = widget_test_config(DockAnchor::Bottom);
        assert_eq!(
            popup_position(StandaloneWidget::Monitor, &config, (72, 48), (1920, 1080)),
            (658, 726)
        );

        config.anchor = DockAnchor::Top;
        assert_eq!(
            popup_position(StandaloneWidget::Monitor, &config, (72, 48), (1920, 1080)),
            (658, 70)
        );

        config.anchor = DockAnchor::Left;
        assert_eq!(
            popup_position(StandaloneWidget::Monitor, &config, (72, 48), (1920, 1080)),
            (98, 398)
        );

        config.anchor = DockAnchor::Right;
        assert_eq!(
            popup_position(StandaloneWidget::Monitor, &config, (72, 48), (1920, 1080)),
            (1382, 398)
        );
    }

    #[test]
    fn settings_panel_is_raised_and_centered_above_the_bottom_handle() {
        let position = popup_position(
            StandaloneWidget::Settings,
            &DockConfig::default(),
            (72, 48),
            (1920, 1080),
        );
        assert_eq!(position, (750, 592));
    }

    #[test]
    fn panel_position_is_clamped_on_small_outputs() {
        assert_eq!(
            popup_position(
                StandaloneWidget::Bluetooth,
                &DockConfig::default(),
                (72, 48),
                (320, 240),
            ),
            (0, 0)
        );
    }
}
