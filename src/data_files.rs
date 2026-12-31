use std::path::{Path, PathBuf};

fn data_roots(
    dock_data_dir: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut roots = Vec::with_capacity(5);
    if let Some(root) = dock_data_dir {
        roots.push(root);
    }

    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));

    let data_home = xdg_data_home.or_else(|| home.map(|path| path.join(".local/share")));
    if let Some(data_home) = data_home {
        roots.push(data_home.join("dock"));
    }

    roots.extend([
        PathBuf::from("/usr/local/share/dock"),
        PathBuf::from("/usr/share/dock"),
    ]);
    roots.dedup();
    roots
}

/// Finds a Dock data file in configured, user-local, system, or source-tree locations.
///
/// `relative_path` is resolved beneath `DOCK_DATA_DIR`, the source `assets`
/// directory used by development builds, `XDG_DATA_HOME/dock`, and the
/// conventional system data directories. A path is returned only when it
/// names an existing file.
pub fn find_dock_data_file(relative_path: impl AsRef<Path>) -> Option<PathBuf> {
    let relative_path = relative_path.as_ref();
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }

    let roots = data_roots(
        std::env::var_os("DOCK_DATA_DIR").map(PathBuf::from),
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute()),
        std::env::var_os("HOME").map(PathBuf::from),
    );
    roots
        .into_iter()
        .map(|root| root.join(relative_path))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::data_roots;
    use std::path::PathBuf;

    #[test]
    fn configured_data_directory_precedes_user_and_system_locations() {
        let roots = data_roots(
            Some(PathBuf::from("/opt/dock/share/dock")),
            Some(PathBuf::from("/home/user/data")),
            Some(PathBuf::from("/home/user")),
        );

        assert_eq!(roots[0], PathBuf::from("/opt/dock/share/dock"));
        assert_eq!(
            roots[1],
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")
        );
        assert_eq!(roots[2], PathBuf::from("/home/user/data/dock"));
        assert_eq!(roots[3], PathBuf::from("/usr/local/share/dock"));
        assert_eq!(roots[4], PathBuf::from("/usr/share/dock"));
    }

    #[test]
    fn user_local_data_directory_is_used_when_xdg_data_home_is_unset() {
        let roots = data_roots(None, None, Some(PathBuf::from("/home/user")));

        assert_eq!(roots[1], PathBuf::from("/home/user/.local/share/dock"));
    }

    #[test]
    fn data_file_lookup_rejects_paths_that_escape_the_data_roots() {
        assert!(super::find_dock_data_file("../Cargo.toml").is_none());
        assert!(super::find_dock_data_file("/etc/passwd").is_none());
    }
}
