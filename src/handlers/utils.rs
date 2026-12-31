//! Handler utility functions.
//!
//! Shared helpers for event handlers.

use std::env;
use std::path::{Path, PathBuf};

/// Resolve the launcher script independently of the process working directory.
/// A dock started by a desktop entry commonly has $HOME as its CWD, so the old
/// ./scripts lookup silently selected an outdated /usr/share copy instead of
/// the script belonging to the source tree used for this build.
///
/// Returns `None` if no existing launcher script can be found.
pub fn get_launcher_path() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os("DOCK_LAUNCHER_PATH") {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Some(path);
        }
    }

    // Cargo embeds the package root at compile time. During development this
    // consistently selects the script that was built and tested, regardless
    // of whether the dock was started from a terminal, desktop entry or WM.
    let manifest_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/launcher.sh");
    if manifest_script.is_file() {
        return Some(manifest_script);
    }

    if let Some(installed_script) = crate::find_dock_data_file("launcher.sh") {
        return Some(installed_script);
    }

    // Last-resort development lookup, retained for manually copied binaries.
    let cwd_script = Path::new("./scripts/launcher.sh");
    if cwd_script.is_file() {
        return Some(cwd_script.to_path_buf());
    }

    None
}

pub use crate::events::utils::{parse_uri_list, parse_window_states, percent_decode};

#[cfg(test)]
mod launcher_path_tests {
    use super::*;

    #[test]
    fn source_build_uses_its_own_launcher_script() {
        let packaged_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/launcher.sh");
        if packaged_script.is_file() && env::var_os("DOCK_LAUNCHER_PATH").is_none() {
            assert_eq!(get_launcher_path(), Some(packaged_script));
        }
    }
}
