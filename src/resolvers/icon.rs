//! Icon path resolver.
//!
//! Resolves icon paths via XDG icon theme search.

// src/resolvers/icon.rs

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub use super::desktop::find_desktop_file_by_exec;
use super::steam::resolve_steam_icon_name;

/// Resolves default path for generated icon_list.txt
pub fn get_icon_list_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let cache_dir = PathBuf::from(format!("{}/.cache/dock", home));
    let _ = std::fs::create_dir_all(&cache_dir);
    cache_dir.join("icon_list.txt")
}

pub fn find_icon_by_name(search_name: &str) -> Option<String> {
    let mut dirs = vec![PathBuf::from("/usr/share/applications")];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }

    for dir in dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("desktop") {
                    if let Ok(file) = File::open(&path) {
                        let reader = BufReader::new(file);
                        let mut current_section = String::new();
                        let mut current_name = String::new();
                        let mut current_icon = String::new();

                        for line in reader.lines().map_while(Result::ok) {
                            let trimmed = line.trim();
                            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                                current_section = trimmed[1..trimmed.len() - 1].to_string();
                                continue;
                            }

                            if current_section == "Desktop Entry" {
                                if let Some(rest) = trimmed.strip_prefix("Name=") {
                                    current_name = rest.trim().to_string();
                                } else if let Some(rest) = trimmed.strip_prefix("Icon=") {
                                    current_icon = rest.trim().to_string();
                                }

                                if current_name.eq_ignore_ascii_case(search_name)
                                    && !current_icon.is_empty()
                                {
                                    return Some(current_icon);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn get_icon_from_desktop(desktop_id: &str) -> Option<String> {
    let xdg_data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut search_paths: Vec<PathBuf> = xdg_data_dirs
        .split(':')
        .map(|s| Path::new(s).join("applications"))
        .collect();
    if let Ok(home) = std::env::var("HOME") {
        search_paths.insert(0, Path::new(&home).join(".local/share/applications"));
    }

    for path in search_paths {
        let desktop_path = path.join(format!("{}.desktop", desktop_id));
        if desktop_path.exists() {
            if let Ok(file) = File::open(desktop_path) {
                let reader = BufReader::new(file);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(rest) = line.strip_prefix("Icon=") {
                        return Some(rest.trim().to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn extract_icon_name(app_id: &str) -> String {
    // The bluetooth-widget-complete app is canonicalized to "bluetooth" but has
    // no .desktop file. Use the dock's bundled bluetooth.svg icon directly.
    if app_id.eq_ignore_ascii_case("bluetooth") {
        crate::diagnostics::icon_debug(format_args!(
            "selected icon name app_id={app_id} icon_name=bluetooth source=special_case"
        ));
        return "bluetooth".to_string();
    }

    let lookup_id = strip_desktop_extension(app_id);
    if let Some(icon) = get_icon_from_desktop(lookup_id) {
        crate::diagnostics::icon_debug(format_args!(
            "selected icon name app_id={app_id} icon_name={icon} source=desktop_id"
        ));
        return icon;
    }

    let candidates = [
        format!("{}.desktop", lookup_id.to_lowercase()),
        format!("org.gnome.{}.desktop", lookup_id),
        format!("org.kde.{}.desktop", lookup_id),
        format!("com.{}.desktop", lookup_id),
    ];

    let xdg_data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut search_paths: Vec<PathBuf> = xdg_data_dirs
        .split(':')
        .map(|s| Path::new(s).join("applications"))
        .collect();
    if let Ok(home) = std::env::var("HOME") {
        search_paths.insert(0, Path::new(&home).join(".local/share/applications"));
    }

    for path in search_paths {
        for candidate in &candidates {
            let desktop_path = path.join(candidate);
            if desktop_path.exists() {
                if let Ok(file) = File::open(&desktop_path) {
                    let reader = BufReader::new(file);
                    for line in reader.lines().map_while(Result::ok) {
                        if let Some(rest) = line.strip_prefix("Icon=") {
                            let icon_name = rest.trim().to_string();
                            crate::diagnostics::icon_debug(format_args!(
                                "selected icon name app_id={app_id} desktop_id={candidate} path={} icon_name={icon_name} source=desktop_candidate",
                                desktop_path.display()
                            ));
                            return icon_name;
                        }
                    }
                }
            }
        }
    }

    if let Some(resolved_id) = find_desktop_file_by_exec(lookup_id) {
        if let Some(icon) = get_icon_from_desktop(&resolved_id) {
            crate::diagnostics::icon_debug(format_args!(
                "selected icon name app_id={app_id} desktop_id={resolved_id} icon_name={icon} source=desktop_exec_match"
            ));
            return icon;
        }
    }

    lookup_id.to_string()
}

fn strip_desktop_extension(app_id: &str) -> &str {
    app_id.strip_suffix(".desktop").unwrap_or(app_id)
}

pub fn find_icon_path(root_dir: &str, target_name: &str) -> Option<PathBuf> {
    for entry in WalkDir::new(root_dir).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
            if stem.eq_ignore_ascii_case(target_name) {
                return Some(path.to_path_buf());
            }
        }
    }
    None
}

pub fn search_icon_list_file(query: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();

    let mut candidate_paths = vec![
        get_icon_list_path(),
        PathBuf::from("./icon_list.txt"),
        PathBuf::from(format!("{}/.local/share/dock/icon_list.txt", home)),
    ];
    if let Some(installed_index) = crate::find_dock_data_file("icon_list.txt") {
        candidate_paths.push(installed_index);
    }

    let list_path = candidate_paths.into_iter().find(|p| p.exists())?;
    let file = File::open(list_path).ok()?;
    let reader = BufReader::new(file);

    let query_lower = query.to_lowercase();
    let mut best_fallback: Option<PathBuf> = None;

    for line in reader.lines().map_while(Result::ok) {
        let line_lower = line.trim().to_lowercase();

        if line_lower.contains(&query_lower) {
            let path = PathBuf::from(&line);

            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if stem.to_lowercase() == query_lower {
                    if line_lower.ends_with(".png") {
                        return Some(path);
                    }
                    best_fallback = Some(path.clone());
                }
            }

            if best_fallback.is_none() {
                best_fallback = Some(path);
            }
        }
    }

    best_fallback
}

pub fn get_icon_path(app_id: &str) -> Option<PathBuf> {
    if let Some(icon_path) = resolve_steam_icon_name(app_id) {
        crate::diagnostics::icon_debug(format_args!(
            "resolved icon path app_id={app_id} path={} source=steam_cache",
            icon_path.display()
        ));
        return Some(icon_path);
    }

    let name = extract_icon_name(app_id);
    if let Some(bundled) = find_bundled_ui_icon(&name) {
        crate::diagnostics::icon_debug(format_args!(
            "resolved icon path app_id={app_id} icon_name={name} path={} source=bundled_ui_asset",
            bundled.display()
        ));
        return Some(bundled);
    }

    // The bundled Bluetooth icon was checked above; keep the explicit legacy
    // theme paths as a fallback for installations without bundled assets.
    if app_id.eq_ignore_ascii_case("bluetooth") {
        // Try system icon themes
        for theme in [
            "/usr/share/icons/Adwaita/symbolic/devices/bluetooth-symbolic.svg",
            "/usr/share/icons/Papirus-Dark/48x48/devices/bluetooth.svg",
            "/usr/share/icons/Papirus-Light/48x48/devices/bluetooth.svg",
        ] {
            let p = PathBuf::from(theme);
            if p.exists() {
                crate::diagnostics::icon_debug(format_args!(
                    "resolved icon path app_id={app_id} path={} source=system_icon",
                    p.display()
                ));
                return Some(p);
            }
        }
    }

    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());

    let search_paths = [
        format!("{}/.local/share/icons/hicolor/scalable/apps", home),
        format!("{}/.local/share/icons/hicolor/512x512/apps", home),
        format!("{}/.local/share/icons/hicolor/256x256/apps", home),
        format!("{}/.local/share/icons/hicolor/128x128/apps", home),
        format!("{}/.local/share/icons/hicolor/48x48/apps", home),
        "/usr/share/icons/hicolor/scalable/apps".to_string(),
        "/usr/share/icons/hicolor/512x512/apps".to_string(),
        "/usr/share/icons/hicolor/256x256/apps".to_string(),
        "/usr/share/icons/hicolor/128x128/apps".to_string(),
        "/usr/share/pixmaps".to_string(),
    ];

    for path in &search_paths {
        if let Some(found) = find_icon_path(path, &name) {
            crate::diagnostics::icon_debug(format_args!(
                "resolved icon path app_id={app_id} icon_name={name} path={} source=standard_icon_directory",
                found.display()
            ));
            return Some(found);
        }
    }

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut theme_roots = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        theme_roots.push(data_home.join("icons"));
    } else if let Some(home) = home.as_deref() {
        theme_roots.push(home.join(".local/share/icons"));
    }
    if let Some(home) = home.as_deref() {
        theme_roots.push(home.join(".icons"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    theme_roots.extend(
        data_dirs
            .split(':')
            .filter(|directory| !directory.is_empty())
            .map(|directory| Path::new(directory).join("icons")),
    );
    if let Some(found) = find_icon_in_theme_roots(&name, theme_roots) {
        crate::diagnostics::icon_debug(format_args!(
            "resolved icon path app_id={app_id} icon_name={name} path={} source=xdg_icon_theme",
            found.display()
        ));
        return Some(found);
    }

    if let Some(found) = search_icon_list_file(&name) {
        crate::diagnostics::icon_debug(format_args!(
            "resolved icon path app_id={app_id} icon_name={name} path={} source=icon_list",
            found.display()
        ));
        return Some(found);
    }

    if let Some(found) = find_bundled_fallback_icon(&name) {
        crate::diagnostics::icon_debug(format_args!(
            "resolved icon path app_id={app_id} icon_name={name} path={} source=bundled_fallback_asset",
            found.display()
        ));
        return Some(found);
    }

    None
}

/// Searches the bundled SVG categories before relying on system icon themes.
fn find_bundled_ui_icon(icon_name: &str) -> Option<PathBuf> {
    // Keep this list explicit so unrelated nested assets, such as keyboard flags, are not scanned.
    let asset_dirs = ["systray", "systray/volume-widget", "buttons"];
    find_bundled_asset_icon(icon_name, &asset_dirs)
}

/// Searches app, device, desktop, and user icons only after system themes fail.
fn find_bundled_fallback_icon(icon_name: &str) -> Option<PathBuf> {
    let asset_dirs = ["devices", "apps", "desktop", "user"];
    find_bundled_asset_icon(icon_name, &asset_dirs)
}

fn find_bundled_asset_icon(icon_name: &str, asset_dirs: &[&str]) -> Option<PathBuf> {
    let icon_path = Path::new(icon_name);
    if icon_path.file_name()?.to_str()? != icon_name {
        return None;
    }
    let filename = match icon_path
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some("svg") => icon_path.file_name()?.to_os_string(),
        Some(_) => return None,
        None => format!("{icon_name}.svg").into(),
    };

    asset_dirs.iter().find_map(|directory| {
        crate::find_dock_data_file(Path::new("svg").join(directory).join(&filename))
    })
}

#[cfg(test)]
fn find_icon_in_roots(
    icon_name: &str,
    roots: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    let path = Path::new(icon_name);
    if path.file_name()?.to_str()? != icon_name {
        return None;
    }
    let filename = match path.extension().and_then(|extension| extension.to_str()) {
        Some("svg") => path.file_name()?.to_os_string(),
        Some(_) => return None,
        None => format!("{icon_name}.svg").into(),
    };

    roots
        .into_iter()
        .map(|root| root.join(&filename))
        .find(|candidate| candidate.is_file())
}

fn find_icon_in_theme_roots(
    name: &str,
    theme_roots: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    theme_roots
        .into_iter()
        .find_map(|root| find_icon_path(&root.to_string_lossy(), name))
}

#[cfg(test)]
mod tests {
    use super::{
        find_bundled_fallback_icon, find_bundled_ui_icon, find_icon_in_roots,
        find_icon_in_theme_roots, get_icon_path, strip_desktop_extension,
    };
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn desktop_entry_ids_are_normalized_before_icon_lookup() {
        assert_eq!(
            strip_desktop_extension("jetbrains-rustrover-abc.desktop"),
            "jetbrains-rustrover-abc"
        );
        assert_eq!(strip_desktop_extension("firefox"), "firefox");
    }

    #[test]
    fn installed_rustrover_desktop_entry_id_resolves_its_icon() {
        const DESKTOP_ID: &str = "jetbrains-rustrover-45dbd4a1-ddd0-4989-8f59-476ad4048c55.desktop";
        let Ok(home) = std::env::var("HOME") else {
            return;
        };
        let desktop_file = std::path::Path::new(&home)
            .join(".local/share/applications")
            .join(DESKTOP_ID);
        let expected_icon = std::path::Path::new(&home).join(
            ".local/share/icons/hicolor/scalable/apps/jetbrains-rustrover-45dbd4a1-ddd0-4989-8f59-476ad4048c55.svg",
        );
        if !desktop_file.exists() || !expected_icon.exists() {
            return;
        }

        assert_eq!(get_icon_path(DESKTOP_ID), Some(expected_icon));
    }

    #[test]
    fn named_icons_are_found_in_nested_xdg_theme_directories() {
        let root = std::env::temp_dir().join(format!(
            "dock-icon-theme-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let icon_path = root.join("Papirus/48x48/apps/custom-launcher.svg");
        fs::create_dir_all(icon_path.parent().unwrap()).unwrap();
        fs::write(&icon_path, "<svg/>").unwrap();

        assert_eq!(
            find_icon_in_theme_roots("custom-launcher", [root.clone()]),
            Some(icon_path)
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_systray_icons_are_found_by_name_or_svg_filename() {
        let root = std::env::temp_dir().join(format!(
            "dock-systray-icons-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let icon_path = root.join("network-wireless.svg");
        fs::write(&icon_path, "<svg/>").unwrap();

        assert_eq!(
            find_icon_in_roots("network-wireless", [root.clone()]),
            Some(icon_path.clone())
        );
        assert_eq!(
            find_icon_in_roots("network-wireless.svg", [root.clone()]),
            Some(icon_path)
        );
        assert_eq!(
            find_icon_in_roots("../network-wireless.svg", [root.clone()]),
            None
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_ui_assets_cover_the_dock_icon_names() {
        let asset_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/svg");
        for icon_name in [
            "applications-system-symbolic",
            "audio-volume-high",
            "audio-volume-high-danger",
            "audio-volume-high-warning",
            "audio-volume-low",
            "audio-volume-medium",
            "audio-volume-muted",
            "audio-speaker-left-side-testing",
            "audio-speaker-left-side",
            "bluetooth",
            "cpu",
            "drive-harddisk",
            "emblem-synchronizing",
            "emblem-system",
            "icloud",
            "network-wired",
            "network-mobile-available",
            "network-mobile-off",
            "network-mobile-on",
            "network-unavailable",
            "network-wired-activated-limited",
            "network-wired-activated-locked",
            "network-wired-available",
            "network-wireless",
            "network-wireless-disconnected",
            "vcs-added",
            "vcs-conflicting",
            "vcs-normal",
            "vcs-removed",
            "vcs-update-required",
        ] {
            let directory = match icon_name {
                "applications-system-symbolic"
                | "emblem-synchronizing"
                | "emblem-system"
                | "vcs-added"
                | "vcs-conflicting"
                | "vcs-normal"
                | "vcs-removed"
                | "vcs-update-required" => "buttons",
                "drive-harddisk" | "icloud" => "systray/volume-widget",
                _ => "systray",
            };
            assert_eq!(
                find_bundled_ui_icon(icon_name),
                Some(asset_root.join(directory).join(format!("{icon_name}.svg"))),
                "missing bundled UI icon {icon_name}"
            );
        }
    }

    #[test]
    fn bundled_app_device_and_desktop_icons_are_fallbacks() {
        for (icon_name, relative_path) in [
            ("cpu-x", "apps/cpu-x.svg"),
            ("cpu", "devices/cpu.svg"),
            ("folder-yellow", "desktop/folder-yellow.svg"),
            ("user-trash", "desktop/user-trash.svg"),
            ("avatar-default", "user/avatar-default.svg"),
        ] {
            assert_eq!(
                find_bundled_fallback_icon(icon_name)
                    .as_deref()
                    .map(|path| path.ends_with(relative_path)),
                Some(true),
                "missing bundled fallback icon {icon_name}"
            );
        }
        assert!(find_bundled_fallback_icon("../cpu-x").is_none());
    }
}
