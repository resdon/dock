//! Persisted settings for the full-screen desktop file grid.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const CONFIG_FILE: &str = "desktop.json";

/// Appearance and capacity settings for the desktop grid.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct DesktopConfig {
    /// Whether the full-output desktop file grid is enabled.
    pub enabled: bool,
    /// Base desktop icon size in reference logical pixels.
    pub icon_size: u32,
    /// Number of desktop cells across each output.
    pub grid_columns: usize,
    /// Number of desktop cells down each output.
    pub grid_rows: usize,
    /// Whether a virtual Trash item is shown in the desktop grid.
    pub show_trash: bool,
    /// Optional image drawn behind desktop files on the bottom layer surface.
    pub wallpaper_path: Option<PathBuf>,
    /// Original filename shown for the wallpaper, independent of its managed copy path.
    pub wallpaper_display_name: Option<String>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            icon_size: 12,
            grid_columns: 20,
            grid_rows: 13,
            show_trash: true,
            wallpaper_path: None,
            wallpaper_display_name: None,
        }
    }
}

impl DesktopConfig {
    /// Load the user's separate desktop config, falling back to defaults.
    pub fn load() -> Self {
        let Some(path) = user_config_path() else {
            return Self::default();
        };
        let cache_dir = wallpaper_cache_directory();
        Self::load_from_path(&path, cache_dir.as_deref())
    }

    fn load_from_path(path: &Path, cache_dir: Option<&Path>) -> Self {
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&contents) {
            Ok(config) => {
                let mut config = config.validate();
                if config.wallpaper_path.is_some() {
                    let Some(cache_dir) = cache_dir else {
                        tracing::warn!(
                            "Could not load desktop wallpaper: cache directory is unavailable"
                        );
                        config.wallpaper_path = None;
                        config.wallpaper_display_name = None;
                        return config;
                    };
                    match ensure_wallpaper_cached(&mut config, cache_dir) {
                        Ok(true) => {
                            if let Err(error) = save_to_path(path, &config) {
                                tracing::warn!(%error, "Could not save migrated desktop wallpaper path");
                            }
                        }
                        Ok(false) => {}
                        Err(error) => {
                            tracing::warn!(%error, "Could not load desktop wallpaper from Dock cache");
                            config.wallpaper_path = None;
                            config.wallpaper_display_name = None;
                        }
                    }
                }
                config
            }
            Err(error) => {
                tracing::warn!(%error, "Ignoring invalid desktop settings");
                Self::default()
            }
        }
    }

    /// Load the separate settings file, migrating the previous dock-level icon size if absent.
    pub fn load_with_legacy_icon_size(legacy_icon_size: u32) -> Self {
        if user_config_path().is_some_and(|path| path.exists()) {
            Self::load()
        } else {
            Self {
                icon_size: legacy_icon_size,
                ..Self::default()
            }
            .validate()
        }
    }

    /// Clamp geometry to values supported by the desktop-grid renderer.
    pub fn validate(mut self) -> Self {
        self.icon_size = self.icon_size.clamp(4, 48);
        self.grid_columns = self.grid_columns.clamp(4, 40);
        self.grid_rows = self.grid_rows.clamp(3, 30);
        if self.wallpaper_path.is_none() {
            self.wallpaper_display_name = None;
        }
        self
    }

    /// Total number of cells available in the configured desktop grid.
    pub fn grid_capacity(&self) -> usize {
        self.grid_columns.saturating_mul(self.grid_rows)
    }

    /// Save this desktop config to `$XDG_CONFIG_HOME/dock/desktop.json`.
    pub fn save_checked(&self) -> io::Result<()> {
        let Some(path) = user_config_path() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the user configuration directory is unavailable",
            ));
        };
        let mut config = self.clone().validate();
        if config.wallpaper_path.is_some() {
            let cache_dir = wallpaper_cache_directory().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "the user wallpaper cache directory is unavailable",
                )
            })?;
            ensure_wallpaper_cached(&mut config, &cache_dir)?;
        }
        save_to_path(&path, &config)
    }
}

/// Returns the separate per-user desktop settings path.
pub fn user_config_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("dock").join(CONFIG_FILE))
}

fn wallpaper_cache_directory() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("dock"))
}

/// Copies a selected wallpaper into Dock's cache directory and returns its managed path.
///
/// Keeping a private copy makes the saved desktop setting independent of the source
/// file's later movement or removal. The copy is replaced atomically within Dock's
/// cache directory, and the original file is never modified.
pub fn persist_wallpaper(source: &Path) -> io::Result<PathBuf> {
    let directory = wallpaper_cache_directory().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the user wallpaper cache directory is unavailable",
        )
    })?;
    persist_wallpaper_in(source, &directory)
}

fn ensure_wallpaper_cached(config: &mut DesktopConfig, directory: &Path) -> io::Result<bool> {
    let Some(source) = config.wallpaper_path.as_deref() else {
        return Ok(false);
    };
    let cached = cached_wallpaper_path(source, directory)?;
    let changed = cached != source;
    config.wallpaper_path = Some(cached);
    Ok(changed)
}

fn cached_wallpaper_path(source: &Path, directory: &Path) -> io::Result<PathBuf> {
    let extension = wallpaper_extension(source)?;
    let destination = directory.join(format!("desktop-wallpaper.{extension}"));
    if source == destination && source.is_file() {
        Ok(destination)
    } else {
        persist_wallpaper_in(source, directory)
    }
}

fn persist_wallpaper_in(source: &Path, directory: &Path) -> io::Result<PathBuf> {
    if !source.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "selected wallpaper is not a regular file",
        ));
    }
    let extension = wallpaper_extension(source)?;

    fs::create_dir_all(directory)?;
    let destination = directory.join(format!("desktop-wallpaper.{extension}"));
    let temporary = directory.join(format!(
        ".desktop-wallpaper-{}-{extension}.tmp",
        std::process::id()
    ));
    if let Err(error) = fs::copy(source, &temporary) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, &destination) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(destination)
}

fn wallpaper_extension(source: &Path) -> io::Result<String> {
    source
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 16
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "selected wallpaper must have a simple file extension",
            )
        })
        .map(str::to_ascii_lowercase)
}

fn save_to_path(path: &Path, config: &DesktopConfig) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "desktop config path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let contents =
        serde_json::to_string_pretty(&config.clone().validate()).map_err(io::Error::other)?;
    fs::write(path, contents)
}

#[cfg(test)]
mod tests {
    use super::{persist_wallpaper_in, save_to_path, DesktopConfig};
    use std::path::PathBuf;

    #[test]
    fn desktop_settings_defaults_and_validate_bounds() {
        assert_eq!(DesktopConfig::default().grid_capacity(), 260);
        assert!(DesktopConfig::default().enabled);

        let config = DesktopConfig {
            enabled: false,
            icon_size: u32::MAX,
            grid_columns: 0,
            grid_rows: usize::MAX,
            show_trash: false,
            wallpaper_path: Some(PathBuf::from("/tmp/wallpaper.png")),
            wallpaper_display_name: None,
        }
        .validate();

        assert_eq!(config.icon_size, 48);
        assert_eq!(config.grid_columns, 4);
        assert_eq!(config.grid_rows, 30);
        assert_eq!(
            config.wallpaper_path,
            Some(PathBuf::from("/tmp/wallpaper.png"))
        );
    }

    #[test]
    fn older_desktop_settings_fill_new_fields_from_defaults() {
        let config: DesktopConfig = serde_json::from_str(r#"{"icon_size":18}"#).unwrap();

        assert!(config.enabled);
        assert_eq!(config.icon_size, 18);
        assert_eq!(config.grid_columns, 20);
        assert_eq!(config.grid_rows, 13);
        assert!(config.show_trash);
        assert_eq!(config.wallpaper_path, None);
        assert_eq!(config.wallpaper_display_name, None);
    }

    #[test]
    fn desktop_enabled_setting_round_trips() {
        let config: DesktopConfig = serde_json::from_str(r#"{"enabled":false}"#).unwrap();

        assert!(!config.enabled);
        let decoded: DesktopConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(!decoded.enabled);
    }

    #[test]
    fn wallpaper_display_name_round_trips_with_desktop_settings() {
        let config: DesktopConfig = serde_json::from_str(
            r#"{"wallpaper_path":"/config/desktop-wallpaper.png","wallpaper_display_name":"family-photo.jpg"}"#,
        )
        .unwrap();

        assert_eq!(
            config.wallpaper_display_name.as_deref(),
            Some("family-photo.jpg")
        );
        let decoded: DesktopConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn desktop_trash_visibility_round_trips_in_settings() {
        let config: DesktopConfig = serde_json::from_str(r#"{"show_trash":false}"#).unwrap();

        assert!(!config.show_trash);
        let encoded = serde_json::to_string(&config).unwrap();
        let decoded: DesktopConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn save_checked_config_creates_parent_and_writes_validated_values() {
        let path = std::env::temp_dir()
            .join(format!("dock-desktop-config-{}", std::process::id()))
            .join("desktop.json");
        let config = DesktopConfig {
            icon_size: 100,
            grid_columns: 1,
            ..DesktopConfig::default()
        };

        save_to_path(&path, &config).unwrap();
        let written: DesktopConfig =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written.icon_size, 48);
        assert_eq!(written.grid_columns, 4);

        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn wallpaper_is_copied_into_cache_and_replaced_atomically() {
        let directory = std::env::temp_dir().join(format!(
            "dock-wallpaper-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = directory.join("source.png");
        let cache = directory.join("cache/dock");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&source, b"first wallpaper").unwrap();

        let saved = persist_wallpaper_in(&source, &cache).unwrap();
        assert_eq!(saved, cache.join("desktop-wallpaper.png"));
        assert_eq!(std::fs::read(&saved).unwrap(), b"first wallpaper");
        assert_ne!(saved, source);

        std::fs::write(&source, b"replacement wallpaper").unwrap();
        assert_eq!(persist_wallpaper_in(&source, &cache).unwrap(), saved);
        assert_eq!(std::fs::read(&saved).unwrap(), b"replacement wallpaper");
        assert!(!cache
            .join(format!(".desktop-wallpaper-{}-png.tmp", std::process::id()))
            .exists());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn loading_legacy_wallpaper_migrates_it_to_cache_and_saves_the_cached_path() {
        let directory = std::env::temp_dir().join(format!(
            "dock-wallpaper-migration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = directory.join("originals/family-photo.PNG");
        let config_path = directory.join("config/dock/desktop.json");
        let cache = directory.join("cache/dock");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"wallpaper bytes").unwrap();
        save_to_path(
            &config_path,
            &DesktopConfig {
                wallpaper_path: Some(source.clone()),
                wallpaper_display_name: Some("family-photo.PNG".to_owned()),
                ..DesktopConfig::default()
            },
        )
        .unwrap();

        let loaded = DesktopConfig::load_from_path(&config_path, Some(&cache));
        let cached = cache.join("desktop-wallpaper.png");
        assert_eq!(loaded.wallpaper_path.as_deref(), Some(cached.as_path()));
        assert_eq!(
            loaded.wallpaper_display_name.as_deref(),
            Some("family-photo.PNG")
        );
        assert_eq!(std::fs::read(&cached).unwrap(), b"wallpaper bytes");
        assert_eq!(std::fs::read(&source).unwrap(), b"wallpaper bytes");
        let persisted: DesktopConfig =
            serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
        assert_eq!(persisted.wallpaper_path.as_deref(), Some(cached.as_path()));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn loading_wallpaper_with_missing_source_disables_it_in_memory() {
        let directory = std::env::temp_dir().join(format!(
            "dock-wallpaper-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config_path = directory.join("config/dock/desktop.json");
        let cache = directory.join("cache/dock");
        save_to_path(
            &config_path,
            &DesktopConfig {
                wallpaper_path: Some(directory.join("missing/wallpaper.png")),
                wallpaper_display_name: Some("wallpaper.png".to_owned()),
                ..DesktopConfig::default()
            },
        )
        .unwrap();

        let loaded = DesktopConfig::load_from_path(&config_path, Some(&cache));
        assert_eq!(loaded.wallpaper_path, None);
        assert_eq!(loaded.wallpaper_display_name, None);

        std::fs::remove_dir_all(directory).unwrap();
    }
}
