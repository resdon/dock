//! Optional xdg-activation token requests tied to an application launch ID.

use crate::state::AppState;
use launch_core::{LaunchId, LaunchRequest, LaunchTarget};
use smithay_client_toolkit::activation::{ActivationHandler, RequestDataExt};
use wayland_client::protocol::{wl_seat::WlSeat, wl_surface::WlSurface};

/// Opaque metadata returned unchanged with one activation-token event.
#[derive(Clone, Debug)]
pub struct LaunchActivationRequestData {
    launch_id: LaunchId,
    seat_and_serial: Option<(WlSeat, u32)>,
    surface: Option<WlSurface>,
    app_id: Option<String>,
}

impl RequestDataExt for LaunchActivationRequestData {
    fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    fn seat_and_serial(&self) -> Option<(&WlSeat, u32)> {
        self.seat_and_serial
            .as_ref()
            .map(|(seat, serial)| (seat, *serial))
    }

    fn surface(&self) -> Option<&WlSurface> {
        self.surface.as_ref()
    }
}

impl AppState {
    /// Queues a request through LaunchManager and requests activation metadata
    /// only when both the protocol and a fresh pointer serial are available.
    pub fn submit_launch_request(
        &mut self,
        request: LaunchRequest,
    ) -> Result<LaunchId, crate::launch::LaunchManagerError> {
        let input = self.launch_pointer_input.clone();
        let seat = self.wl_seat.clone();
        let can_request_token = should_request_activation_token(
            &request.target,
            self.xdg_activation.is_some(),
            input.is_some(),
            seat.is_some(),
        );
        let app_id = target_app_id(&request.target);
        let launch_id = self.launch_manager.submit(request, can_request_token)?;

        if can_request_token {
            if let (Some(activation), Some(input), Some(seat)) =
                (self.xdg_activation.as_ref(), input, seat)
            {
                activation.request_token_with_data::<AppState, LaunchActivationRequestData>(
                    &self.qh,
                    LaunchActivationRequestData {
                        launch_id: launch_id.clone(),
                        seat_and_serial: Some((seat, input.serial)),
                        surface: Some(input.surface),
                        app_id,
                    },
                );
            }
        }
        Ok(launch_id)
    }
}

fn should_request_activation_token(
    target: &LaunchTarget,
    protocol_available: bool,
    input_available: bool,
    seat_available: bool,
) -> bool {
    protocol_available
        && input_available
        && seat_available
        && !super::is_wezterm_command_target(target)
        && !super::is_pcmanfm_command_target(target)
}

impl ActivationHandler for AppState {
    type RequestData = LaunchActivationRequestData;

    fn new_token(&mut self, token: String, data: &Self::RequestData) {
        if !self
            .launch_manager
            .provide_activation_token(&data.launch_id, token)
        {
            tracing::debug!(launch_id = %data.launch_id, "Ignored late or untracked activation token");
        }
    }
}

fn target_app_id(target: &LaunchTarget) -> Option<String> {
    match target {
        LaunchTarget::Desktop { desktop_id } => Some(desktop_id.clone()),
        LaunchTarget::DesktopFile { path } => std::path::Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned),
        LaunchTarget::LegacyAppId { app_id } => Some(app_id.clone()),
        LaunchTarget::Command { argv } => argv.first().cloned(),
        LaunchTarget::Uri { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labwc_style_wezterm_command_does_not_add_activation_token() {
        let target = LaunchTarget::Command {
            argv: vec!["wezterm".to_owned()],
        };

        assert!(!should_request_activation_token(&target, true, true, true));
        assert!(should_request_activation_token(
            &LaunchTarget::Desktop {
                desktop_id: "org.example.App.desktop".to_owned(),
            },
            true,
            true,
            true,
        ));
    }

    #[test]
    fn labwc_style_pcmanfm_command_does_not_add_activation_token() {
        let target = LaunchTarget::Command {
            argv: vec!["pcmanfm-qt".to_owned()],
        };

        assert!(!should_request_activation_token(&target, true, true, true));
    }
}

smithay_client_toolkit::delegate_activation!(AppState, LaunchActivationRequestData);
