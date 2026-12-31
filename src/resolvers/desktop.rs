//! Desktop file resolver.
//!
//! Parses .desktop files to find app IDs, icons, and launch commands.

// src/resolvers/desktop.rs

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// Named desktop action displayed in Dock's application context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopAction {
    /// Opaque action ID declared in the desktop file's `Actions` key.
    pub id: String,
    /// User-facing localized name parsed for display.
    pub name: String,
}

/// Legacy metadata helper; never use this to construct launch argument vectors.
pub fn clean_exec_field(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|arg| !arg.starts_with('%'))
        .collect::<Vec<&str>>()
        .join(" ")
}

/// Parses `Actions=` in the `[Desktop Entry]` section and `[Desktop Action <ID>]` sections.
pub fn parse_desktop_actions(desktop_path: &Path) -> Vec<DesktopAction> {
    let file = match File::open(desktop_path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };

    let reader = BufReader::new(file);
    let mut current_section = String::new();
    let mut action_keys: Vec<String> = Vec::new();
    let mut action_map: HashMap<String, (String, bool)> = HashMap::new();

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed[1..trimmed.len() - 1].to_string();
            continue;
        }

        if current_section == "Desktop Entry" {
            if let Some(actions_str) = trimmed.strip_prefix("Actions=") {
                action_keys = actions_str
                    .split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        } else if let Some(rest) = current_section.strip_prefix("Desktop Action ") {
            let action_id = rest.trim().to_string();

            if let Some((key, value)) = trimmed.split_once('=') {
                let key = key.trim();
                let value = value.trim();
                let entry = action_map
                    .entry(action_id)
                    .or_insert_with(|| (String::new(), false));
                if key == "Name" {
                    entry.0 = value.to_string();
                } else if key == "Exec" {
                    entry.1 = !value.is_empty();
                }
            }
        }
    }

    let mut actions = Vec::new();
    for action_id in action_keys {
        if let Some((name, has_exec)) = action_map.get(&action_id) {
            if !name.is_empty() && *has_exec {
                actions.push(DesktopAction {
                    id: action_id,
                    name: name.clone(),
                });
            }
        }
    }

    actions
}

/// Finds the .desktop file for app_id and returns all desktop actions
pub fn get_desktop_actions(app_id: &str) -> Vec<DesktopAction> {
    let mut search_id = app_id.to_string();
    if !search_id.starts_with("steam_icon_") {
        if let Some(idx) = search_id.rfind('_') {
            if search_id[idx + 1..].chars().all(|c| c.is_numeric()) {
                search_id = search_id[..idx].to_string();
            }
        }
    }
    if search_id.to_lowercase().contains("transmission") {
        search_id = "transmission-gtk".to_string();
    }

    let xdg_data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut search_paths: Vec<PathBuf> = xdg_data_dirs
        .split(':')
        .map(|s| Path::new(s).join("applications"))
        .collect();
    if let Ok(home) = std::env::var("HOME") {
        search_paths.insert(0, Path::new(&home).join(".local/share/applications"));
    }

    let candidates = [
        format!("{}.desktop", search_id),
        format!("{}.desktop", search_id.to_lowercase()),
        format!("org.gnome.{}.desktop", search_id),
        format!("org.kde.{}.desktop", search_id),
        format!("com.{}.desktop", search_id),
    ];

    for path in &search_paths {
        for candidate in &candidates {
            let desktop_path = path.join(candidate);
            if desktop_path.exists() {
                let actions = parse_desktop_actions(&desktop_path);
                if !actions.is_empty() {
                    return actions;
                }
            }
        }
    }

    if let Some(resolved_id) = find_desktop_file_by_exec(&search_id) {
        for path in &search_paths {
            let desktop_path = path.join(format!("{}.desktop", resolved_id));
            if desktop_path.exists() {
                let actions = parse_desktop_actions(&desktop_path);
                if !actions.is_empty() {
                    return actions;
                }
            }
        }
    }

    Vec::new()
}

pub fn find_desktop_file_by_name(search_name: &str) -> Option<String> {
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
                        for line in reader.lines().map_while(Result::ok) {
                            if let Some(rest) = line.strip_prefix("Name=") {
                                let name = rest.trim();
                                let title_lower = search_name.to_lowercase();
                                let name_lower = name.to_lowercase();

                                // 1. Substring match
                                if title_lower.contains(&name_lower)
                                    || name_lower.contains(&title_lower)
                                {
                                    return path
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .map(|s| s.to_string());
                                }

                                // 2. First word prefix match (e.g. "Task Manager" vs "Taskman")
                                let title_first =
                                    title_lower.split_whitespace().next().unwrap_or("");
                                let name_first = name_lower.split_whitespace().next().unwrap_or("");
                                if !title_first.is_empty()
                                    && (title_first.starts_with(name_first)
                                        || name_first.starts_with(title_first))
                                {
                                    return path
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .map(|s| s.to_string());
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

pub fn find_desktop_file_by_exec(app_id: &str) -> Option<String> {
    let mut dirs = vec![PathBuf::from("/usr/share/applications")];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }

    // Clean up app_id: many compositors append PIDs or random strings (e.g. app_1234)
    let app_id_clean = app_id.split('_').next().unwrap_or(app_id).to_lowercase();

    for dir in dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("desktop") {
                    if let Ok(file) = File::open(&path) {
                        let reader = BufReader::new(file);
                        for line in reader.lines().map_while(Result::ok) {
                            if let Some(rest) = line.strip_prefix("Exec=") {
                                let exec_line = rest.trim().to_lowercase();

                                if let Some(binary_path) = exec_line.split_whitespace().next() {
                                    let binary_name = Path::new(binary_path)
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or(binary_path);

                                    if binary_name.contains(&app_id_clean)
                                        || app_id_clean.contains(binary_name)
                                    {
                                        return path
                                            .file_stem()
                                            .and_then(|s| s.to_str())
                                            .map(|s| s.to_string());
                                    }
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

/// Parsed metadata from a single desktop entry. This is intentionally small:
/// the resolver pipeline can cache it and only read the desktop file once per
/// application identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopEntryMetadata {
    pub desktop_id: String,
    pub path: PathBuf,
    pub name: Option<String>,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub version: Option<String>,
    pub developer: Option<String>,
    pub categories: Vec<String>,
    pub startup_wm_class: Option<String>,
    pub actions: Vec<DesktopAction>,
}

/// Finds and parses one desktop entry without doing any work after the result
/// has been cached by the resolver pipeline.
pub fn find_desktop_entry(app_id: &str) -> Option<DesktopEntryMetadata> {
    let search_id = app_id.strip_suffix(".desktop").unwrap_or(app_id).trim();
    if search_id.is_empty() {
        return None;
    }

    let xdg_data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut search_paths: Vec<PathBuf> = xdg_data_dirs
        .split(':')
        .filter(|s| !s.is_empty())
        .map(|s| Path::new(s).join("applications"))
        .collect();
    if let Ok(home) = std::env::var("HOME") {
        search_paths.insert(0, Path::new(&home).join(".local/share/applications"));
    }

    let candidates = [
        format!("{}.desktop", search_id),
        format!("{}.desktop", search_id.to_lowercase()),
        format!("org.gnome.{}.desktop", search_id),
        format!("org.kde.{}.desktop", search_id),
        format!("com.{}.desktop", search_id),
    ];

    let mut path = search_paths
        .iter()
        .flat_map(|dir| candidates.iter().map(move |candidate| dir.join(candidate)))
        .find(|candidate| candidate.is_file());

    if path.is_none() {
        if let Some(id) = find_desktop_file_by_exec(search_id) {
            path = search_paths
                .iter()
                .map(|dir| dir.join(format!("{}.desktop", id)))
                .find(|candidate| candidate.is_file());
        }
    }

    let path = path?;
    parse_desktop_entry(&path)
}

fn parse_desktop_entry(path: &Path) -> Option<DesktopEntryMetadata> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut in_entry = false;
    let mut metadata = DesktopEntryMetadata {
        desktop_id: path.file_stem()?.to_string_lossy().to_string(),
        path: path.to_path_buf(),
        ..Default::default()
    };

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = &trimmed[1..trimmed.len() - 1] == "Desktop Entry";
            continue;
        }
        if !in_entry {
            continue;
        }

        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Name" => metadata.name = Some(value.to_string()),
            "GenericName" => metadata.generic_name = Some(value.to_string()),
            "Comment" => metadata.comment = Some(value.to_string()),
            "Icon" => metadata.icon = Some(value.to_string()),
            "Exec" => metadata.exec = Some(value.to_string()),
            "Version" => metadata.version = Some(value.to_string()),
            "X-Developer" | "Developer" => metadata.developer = Some(value.to_string()),
            "Categories" => {
                metadata.categories = value
                    .split(';')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "StartupWMClass" => metadata.startup_wm_class = Some(value.to_string()),
            _ => {}
        }
    }

    metadata.actions = parse_desktop_actions(path);
    Some(metadata)
}

#[cfg(test)]
mod tests {
    use super::parse_desktop_actions;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn desktop_actions_retain_ids_without_parsing_exec_as_a_shell_command() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/desktop-actions-test-{}-{}.desktop",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(
            &path,
            "[Desktop Entry]\nActions=NewWindow;Unsafe;\n[Desktop Action NewWindow]\nName=New Window\nExec=browser --new-window %u\n[Desktop Action Unsafe]\nName=No command\n",
        )
        .unwrap();

        let actions = parse_desktop_actions(&path);

        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "NewWindow");
        assert_eq!(actions[0].name, "New Window");
        let _ = fs::remove_file(path);
    }
}
