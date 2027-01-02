//! Per-widget settings loaded from the user's Dock configuration directory.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::MountedVolumesWidgetConfig;

/// Configurable presentation and sampling settings shared by standalone widgets.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct WidgetSettings {
    /// Panel width in logical pixels, when this widget supports resizing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_width: Option<u32>,
    /// Panel height in logical pixels, when this widget supports resizing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_height: Option<u32>,
    /// Distance from the output edge in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_margin: Option<i32>,
    /// Rounded-corner radius in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corner_radius: Option<f64>,
    /// Background monitor refresh interval in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_interval_ms: Option<u64>,
    /// Maximum number of repeated devices or streams shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_visible_items: Option<usize>,
    /// Delay before applying a requested monitor sort, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_debounce_ms: Option<u64>,
    /// Text scaling multiplier; 1.0 preserves the widget's default typography.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_scale: Option<f64>,
    /// Per-widget keyboard-layout helper executable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_helper: Option<String>,
    /// Arguments passed to the keyboard-layout helper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_helper_args: Option<Vec<String>>,
    /// Mounted-volume controls and scan cadence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounted_volumes_widget: Option<MountedVolumesWidgetConfig>,
}

/// Loads a widget's bundled defaults and overlays its optional user JSON file.
///
/// # Ownership
/// The returned settings are owned by the caller. The user file is read from
/// `$XDG_CONFIG_HOME/dock/widgets/<widget-name>.json` (or the platform config
/// directory reported by `dirs`) and is never modified by this function.
pub fn load_widget_settings(widget_name: &str) -> WidgetSettings {
    let Some(defaults) = bundled_defaults(widget_name) else {
        return WidgetSettings::default();
    };
    let Ok(mut merged) = serde_json::from_str::<Value>(defaults) else {
        return WidgetSettings::default();
    };

    if let Some(path) = user_widget_config_path(widget_name) {
        if let Ok(contents) = fs::read_to_string(path) {
            match serde_json::from_str::<Value>(&contents) {
                Ok(overrides) => merge_json(&mut merged, overrides),
                Err(error) => eprintln!("Ignoring invalid {widget_name} config: {error}"),
            }
        }
    }

    let Ok(settings) = serde_json::from_value::<WidgetSettings>(merged) else {
        return default_widget_settings(widget_name);
    };
    finish_settings(widget_name, settings)
}

fn default_widget_settings(widget_name: &str) -> WidgetSettings {
    bundled_defaults(widget_name)
        .and_then(|defaults| serde_json::from_str::<WidgetSettings>(defaults).ok())
        .map(|settings| finish_settings(widget_name, settings))
        .unwrap_or_default()
}

fn finish_settings(widget_name: &str, mut settings: WidgetSettings) -> WidgetSettings {
    settings.validate();
    if widget_name == "network-widget" {
        settings.panel_width = Some(settings.panel_width.unwrap_or(163).max(163));
        settings.panel_height = Some(settings.panel_height.unwrap_or(192).max(192));
    }
    settings
}

/// Returns the path used for this widget's optional user-provided JSON file.
pub fn user_widget_config_path(widget_name: &str) -> Option<PathBuf> {
    if widget_name.is_empty()
        || !widget_name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return None;
    }
    Some(
        dirs::config_dir()?
            .join("dock")
            .join("widgets")
            .join(format!("{widget_name}.json")),
    )
}

/// Saves effective settings for one standalone widget without dropping other JSON keys.
///
/// The user configuration is written under `$XDG_CONFIG_HOME/dock/widgets/`; bundled
/// defaults remain untouched. Existing user-only keys are preserved while supported
/// fields from `settings` are updated.
pub fn save_widget_settings(widget_name: &str, settings: &WidgetSettings) -> io::Result<()> {
    let path = user_widget_config_path(widget_name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the widget configuration path is invalid or unavailable",
        )
    })?;
    let mut merged = bundled_defaults(widget_name)
        .and_then(|contents| serde_json::from_str::<Value>(contents).ok())
        .unwrap_or_else(|| Value::Object(Default::default()));
    if path.exists() {
        let contents = fs::read_to_string(&path)?;
        let overrides = serde_json::from_str(&contents).map_err(io::Error::other)?;
        merge_json(&mut merged, overrides);
    }

    let update = serde_json::to_value(settings).map_err(io::Error::other)?;
    merge_json(&mut merged, update);
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the widget configuration path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let contents = serde_json::to_string_pretty(&merged).map_err(io::Error::other)?;
    fs::write(path, contents)
}

fn bundled_defaults(widget_name: &str) -> Option<&'static str> {
    Some(match widget_name {
        "network-widget" => include_str!("../config/widgets/network-widget.json"),
        "keyboard-widget" => include_str!("../config/widgets/keyboard-widget.json"),
        "audio-widget" => include_str!("../config/widgets/audio-widget.json"),
        "bluetooth-widget" => include_str!("../config/widgets/bluetooth-widget.json"),
        "devices-widget" => include_str!("../config/widgets/devices-widget.json"),
        "notification-widget" => include_str!("../config/widgets/notification-widget.json"),
        "monitor-widget" => include_str!("../config/widgets/monitor-widget.json"),
        "volume-widget" => include_str!("../config/widgets/volume-widget.json"),
        _ => return None,
    })
}

fn merge_json(base: &mut Value, overrides: Value) {
    match (base, overrides) {
        (Value::Object(base), Value::Object(overrides)) => {
            for (key, value) in overrides {
                merge_json(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, overrides) => *base = overrides,
    }
}

impl WidgetSettings {
    fn validate(&mut self) {
        if let Some(width) = &mut self.panel_width {
            *width = (*width).clamp(80, 1200);
        }
        if let Some(height) = &mut self.panel_height {
            *height = (*height).clamp(80, 1200);
        }
        if let Some(margin) = &mut self.panel_margin {
            *margin = (*margin).clamp(0, 256);
        }
        if let Some(radius) = &mut self.corner_radius {
            *radius = if radius.is_finite() {
                radius.clamp(0.0, 128.0)
            } else {
                12.0
            };
        }
        if let Some(interval) = &mut self.refresh_interval_ms {
            *interval = (*interval).clamp(250, 60_000);
        }
        if let Some(items) = &mut self.max_visible_items {
            *items = (*items).clamp(1, 12);
        }
        if let Some(interval) = &mut self.sort_debounce_ms {
            *interval = (*interval).clamp(0, 10_000);
        }
        if let Some(scale) = &mut self.font_scale {
            *scale = if scale.is_finite() {
                scale.clamp(0.5, 2.0)
            } else {
                1.0
            };
        }
        if let Some(settings) = &mut self.mounted_volumes_widget {
            *settings = settings.clone().validate();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{bundled_defaults, merge_json, user_widget_config_path, WidgetSettings};
    use serde_json::json;

    #[test]
    fn bundled_configs_cover_all_standalone_widgets_and_network_is_20px_narrower() {
        for name in [
            "network-widget",
            "keyboard-widget",
            "audio-widget",
            "bluetooth-widget",
            "devices-widget",
            "notification-widget",
            "monitor-widget",
            "volume-widget",
        ] {
            let contents = bundled_defaults(name).expect("bundled widget config");
            serde_json::from_str::<WidgetSettings>(contents)
                .unwrap_or_else(|error| panic!("invalid config for {name}: {error}"));
        }
        let network: WidgetSettings =
            serde_json::from_str(bundled_defaults("network-widget").expect("network defaults"))
                .expect("parse network defaults");
        assert_eq!(network.panel_width, Some(163));
    }

    #[test]
    fn network_dimensions_keep_enough_room_for_the_fixed_rows() {
        let settings = super::finish_settings(
            "network-widget",
            WidgetSettings {
                panel_width: Some(80),
                panel_height: Some(80),
                ..WidgetSettings::default()
            },
        );

        assert_eq!(settings.panel_width, Some(163));
        assert_eq!(settings.panel_height, Some(192));
    }

    #[test]
    fn nested_config_overrides_preserve_other_defaults_and_validate_bounds() {
        let mut defaults = json!({
            "panel_width": 163,
            "mounted_volumes_widget": {"button_size": 24, "button_gap": 6}
        });
        merge_json(
            &mut defaults,
            json!({"panel_width": 200, "mounted_volumes_widget": {"button_size": 100}}),
        );
        let mut settings: WidgetSettings =
            serde_json::from_value(defaults).expect("parse merged config");
        settings.validate();
        assert_eq!(settings.panel_width, Some(200));
        let volume = settings
            .mounted_volumes_widget
            .expect("mounted-volume settings");
        assert_eq!(volume.button_size, 40);
        assert_eq!(volume.button_gap, 6);
    }

    #[test]
    fn serialized_widget_settings_omit_absent_values_and_preserve_unknown_json() {
        let mut existing = json!({
            "panel_margin": 12,
            "custom_option": "keep me"
        });
        let update = serde_json::to_value(WidgetSettings {
            panel_margin: Some(20),
            font_scale: Some(1.2),
            ..WidgetSettings::default()
        })
        .expect("serialize widget settings");
        merge_json(&mut existing, update);

        assert_eq!(existing["panel_margin"], 20);
        assert_eq!(existing["font_scale"], 1.2);
        assert_eq!(existing["custom_option"], "keep me");
        assert!(existing.get("panel_width").is_none());
    }

    #[test]
    fn config_path_rejects_names_that_could_escape_widget_directory() {
        assert!(user_widget_config_path("network-widget").is_some());
        assert!(user_widget_config_path("../config").is_none());
    }
}
