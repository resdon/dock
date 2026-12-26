//! Dock-side launch orchestration and platform adapters.
//!
//! The reusable request and lifecycle contracts live in the standalone
//! `launch-core` crate. Platform modules perform activation; they do not own
//! Wayland window state or decide that an unobserved launch should be retried.

#[cfg(target_os = "linux")]
pub mod linux;

mod activation;
mod manager;

pub use activation::LaunchActivationRequestData;
use launch_core::{
    EnvironmentPolicy, LaunchId, LaunchRequest, LaunchTarget, MatchHints, PinDocument, PinId,
};
pub use manager::{LaunchManager, LaunchManagerError, WindowLaunchMatch, WindowObservation};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

pub(crate) const WEZTERM_MESA_EGL_VENDOR: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
pub(crate) const WEZTERM_EGL_VENDOR_ENV: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";

/// Builds a request for a UI app key using its persisted stable pin record when
/// available, or an explicit legacy identity for an unpinned window action.
///
/// The returned request has a placeholder launch ID; [`LaunchManager::submit`]
/// assigns the unique ID used to correlate dispatch and later observations.
pub fn request_for_app(pins: &PinDocument, app_id: &str, files: Vec<String>) -> LaunchRequest {
    let pin = pins.pins.iter().find(|pin| {
        let projected = pin.app_id_projection();
        projected
            .strip_suffix(".desktop")
            .unwrap_or(projected)
            .eq_ignore_ascii_case(app_id)
    });
    let (pin_id, mut target, mut match_hints, mut environment, cwd) = match pin {
        Some(pin) => (
            pin.id.clone(),
            pin.targets
                .linux
                .clone()
                .unwrap_or_else(|| LaunchTarget::LegacyAppId {
                    app_id: app_id.to_owned(),
                }),
            pin.match_hints.clone(),
            EnvironmentPolicy {
                set: pin.overrides.env_set.clone(),
                remove: pin.overrides.env_remove.clone(),
            },
            pin.overrides.cwd.clone(),
        ),
        None => (
            PinId::new(format!("transient-{app_id}")),
            LaunchTarget::LegacyAppId {
                app_id: app_id.to_owned(),
            },
            MatchHints::default(),
            EnvironmentPolicy::default(),
            None,
        ),
    };
    if is_wezterm_identity(app_id) {
        if files.is_empty()
            && !matches!(
                &target,
                LaunchTarget::Command { .. } | LaunchTarget::Uri { .. }
            )
        {
            target = LaunchTarget::Command {
                argv: vec!["wezterm".to_owned()],
            };
        }
        for alias in ["org.wezfurlong.wezterm", "wezterm", "wezterm-gui"] {
            if !match_hints
                .linux
                .app_ids
                .iter()
                .any(|hint| hint.eq_ignore_ascii_case(alias))
            {
                match_hints.linux.app_ids.push(alias.to_owned());
            }
        }
        for variable in [
            "WEZTERM_PANE",
            "WEZTERM_UNIX_SOCKET",
            "WEZTERM_EXECUTABLE",
            "XDG_ACTIVATION_TOKEN",
        ] {
            if !environment.set.contains_key(variable)
                && !environment.remove.iter().any(|removed| removed == variable)
            {
                environment.remove.push(variable.to_owned());
            }
        }
        if !environment.set.contains_key("WEZTERM_LOG")
            && !environment
                .remove
                .iter()
                .any(|removed| removed == "WEZTERM_LOG")
            && std::env::var_os("WEZTERM_LOG").is_none()
        {
            environment
                .set
                .insert("WEZTERM_LOG".to_owned(), "warn".to_owned());
        }
        if files.is_empty() && is_wezterm_command_target(&target) {
            environment.set.insert(
                WEZTERM_EGL_VENDOR_ENV.to_owned(),
                WEZTERM_MESA_EGL_VENDOR.to_owned(),
            );
        }
    }
    if is_pcmanfm_identity(app_id)
        && files.is_empty()
        && matches!(
            &target,
            LaunchTarget::Desktop { .. } | LaunchTarget::LegacyAppId { .. }
        )
    {
        target = LaunchTarget::Command {
            argv: vec!["pcmanfm-qt".to_owned()],
        };
    }
    LaunchRequest {
        launch_id: LaunchId::new(String::new()),
        pin_id,
        target,
        desktop_action: None,
        match_hints,
        files,
        environment,
        activation: None,
        cwd,
    }
}

pub(crate) fn is_wezterm_identity(app_id: &str) -> bool {
    matches!(
        app_id.strip_suffix(".desktop").unwrap_or(app_id),
        "org.wezfurlong.wezterm" | "wezterm" | "wezterm-gui"
    )
}

pub(crate) fn is_pcmanfm_identity(app_id: &str) -> bool {
    app_id
        .strip_suffix(".desktop")
        .unwrap_or(app_id)
        .eq_ignore_ascii_case("pcmanfm-qt")
}

pub(crate) fn is_wezterm_command_target(target: &LaunchTarget) -> bool {
    let LaunchTarget::Command { argv } = target else {
        return false;
    };
    argv.first()
        .and_then(|executable| std::path::Path::new(executable).file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "wezterm")
}

pub(crate) fn is_pcmanfm_command_target(target: &LaunchTarget) -> bool {
    let LaunchTarget::Command { argv } = target else {
        return false;
    };
    argv.first()
        .and_then(|executable| std::path::Path::new(executable).file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "pcmanfm-qt")
}

pub(crate) fn target_for_desktop_action(app_id: &str, target: LaunchTarget) -> LaunchTarget {
    if is_wezterm_identity(app_id) {
        LaunchTarget::Desktop {
            desktop_id: "org.wezfurlong.wezterm.desktop".to_owned(),
        }
    } else if is_pcmanfm_identity(app_id) {
        LaunchTarget::Desktop {
            desktop_id: "pcmanfm-qt.desktop".to_owned(),
        }
    } else {
        target
    }
}

pub(crate) fn prepare_desktop_action_request(
    request: &mut LaunchRequest,
    app_id: &str,
    action_id: &str,
) {
    request.target = target_for_desktop_action(app_id, request.target.clone());
    if is_wezterm_identity(app_id) {
        request.environment.set.remove(WEZTERM_EGL_VENDOR_ENV);
    }
    request.desktop_action = Some(action_id.to_owned());
}

#[derive(Debug)]
pub(crate) enum WorkerEvent {
    Dispatching {
        launch_id: launch_core::LaunchId,
    },
    Completed {
        launch_id: launch_core::LaunchId,
        result: launch_core::LaunchResult,
    },
    Diagnostic {
        launch_id: launch_core::LaunchId,
        message: String,
        is_error: bool,
    },
    ProcessExited {
        launch_id: launch_core::LaunchId,
        process: launch_core::ProcessMetadata,
        success: bool,
        exit_code: Option<i32>,
    },
}

#[derive(Clone)]
pub(crate) struct WorkerEventSender {
    sender: Sender<WorkerEvent>,
    notify_fd: Option<Arc<OwnedFd>>,
}

impl WorkerEventSender {
    pub(crate) fn new(sender: Sender<WorkerEvent>, notify_fd: Option<Arc<OwnedFd>>) -> Self {
        Self { sender, notify_fd }
    }

    pub(crate) fn send(&self, event: WorkerEvent) -> Result<(), mpsc::SendError<WorkerEvent>> {
        self.sender.send(event)?;
        if let Some(fd) = &self.notify_fd {
            signal_eventfd(fd.as_raw_fd());
        }
        Ok(())
    }
}

fn signal_eventfd(fd: std::os::fd::RawFd) {
    let value = 1_u64;
    // SAFETY: the caller holds the eventfd's `Arc<OwnedFd>` for this call, and
    // `value` points to initialized storage for the exact 8-byte eventfd write.
    let written = unsafe {
        libc::write(
            fd,
            (&value as *const u64).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    if written < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            tracing::debug!(%error, "Could not wake Dock for launch worker event");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wezterm_legacy_pin_uses_labwc_command_and_sanitizes_mux_context() {
        let pins = PinDocument::from_legacy_app_ids(&["org.wezfurlong.wezterm".to_owned()]);
        let request = request_for_app(&pins, "org.wezfurlong.wezterm", Vec::new());

        assert!(matches!(
            request.target,
            LaunchTarget::Command { ref argv } if argv == &["wezterm"]
        ));
        assert_eq!(
            request
                .environment
                .set
                .get("__EGL_VENDOR_LIBRARY_FILENAMES")
                .map(String::as_str),
            Some("/usr/share/glvnd/egl_vendor.d/50_mesa.json")
        );
        for variable in [
            "WEZTERM_PANE",
            "WEZTERM_UNIX_SOCKET",
            "WEZTERM_EXECUTABLE",
            "XDG_ACTIVATION_TOKEN",
        ] {
            assert!(request
                .environment
                .remove
                .iter()
                .any(|removed| removed == variable));
        }
        if std::env::var_os("WEZTERM_LOG").is_none() {
            assert_eq!(
                request
                    .environment
                    .set
                    .get("WEZTERM_LOG")
                    .map(String::as_str),
                Some("warn")
            );
        }
    }

    #[test]
    fn wezterm_desktop_pin_uses_bare_command_without_changing_file_launch() {
        let mut pins = PinDocument::default();
        pins.pins.push(launch_core::PinRecord {
            id: PinId::new("wezterm-pin"),
            targets: launch_core::PlatformTargets {
                linux: Some(LaunchTarget::Desktop {
                    desktop_id: "org.wezfurlong.wezterm.desktop".to_owned(),
                }),
                ..Default::default()
            },
            ..Default::default()
        });

        let regular = request_for_app(&pins, "org.wezfurlong.wezterm", Vec::new());
        let file_open = request_for_app(
            &pins,
            "org.wezfurlong.wezterm",
            vec!["/tmp/document.txt".to_owned()],
        );

        assert!(matches!(
            regular.target,
            LaunchTarget::Command { ref argv } if argv == &["wezterm"]
        ));
        assert!(matches!(
            file_open.target,
            LaunchTarget::Desktop { ref desktop_id }
                if desktop_id == "org.wezfurlong.wezterm.desktop"
        ));
        assert!(!file_open
            .environment
            .set
            .contains_key("__EGL_VENDOR_LIBRARY_FILENAMES"));

        let mut desktop_action = regular.clone();
        prepare_desktop_action_request(&mut desktop_action, "org.wezfurlong.wezterm", "new-window");
        assert!(matches!(
            desktop_action.target,
            LaunchTarget::Desktop { ref desktop_id }
                if desktop_id == "org.wezfurlong.wezterm.desktop"
        ));
        assert!(!desktop_action
            .environment
            .set
            .contains_key("__EGL_VENDOR_LIBRARY_FILENAMES"));

        assert!(matches!(
            target_for_desktop_action(
                "org.wezfurlong.wezterm",
                LaunchTarget::Command {
                    argv: vec!["wezterm".to_owned()],
                },
            ),
            LaunchTarget::Desktop { ref desktop_id }
                if desktop_id == "org.wezfurlong.wezterm.desktop"
        ));
    }

    #[test]
    fn ordinary_pcmanfm_pin_uses_labwc_command_and_keeps_gio_for_files() {
        let mut pins = PinDocument::default();
        pins.pins.push(launch_core::PinRecord {
            id: PinId::new("pcmanfm-pin"),
            targets: launch_core::PlatformTargets {
                linux: Some(LaunchTarget::Desktop {
                    desktop_id: "pcmanfm-qt.desktop".to_owned(),
                }),
                ..Default::default()
            },
            ..Default::default()
        });

        let regular = request_for_app(&pins, "pcmanfm-qt", Vec::new());
        let file_open = request_for_app(&pins, "pcmanfm-qt", vec!["/tmp/document.txt".to_owned()]);

        assert!(matches!(
            regular.target,
            LaunchTarget::Command { ref argv } if argv == &["pcmanfm-qt"]
        ));
        assert!(matches!(
            file_open.target,
            LaunchTarget::Desktop { ref desktop_id }
                if desktop_id == "pcmanfm-qt.desktop"
        ));

        let mut desktop_action = regular;
        prepare_desktop_action_request(&mut desktop_action, "pcmanfm-qt", "new-window");
        assert!(matches!(
            desktop_action.target,
            LaunchTarget::Desktop { ref desktop_id }
                if desktop_id == "pcmanfm-qt.desktop"
        ));
    }

    #[test]
    fn other_application_requests_do_not_change_environment_policy() {
        let request = request_for_app(&PinDocument::default(), "org.example.Editor", Vec::new());

        assert!(request.environment.set.is_empty());
        assert!(request.environment.remove.is_empty());
    }
}
