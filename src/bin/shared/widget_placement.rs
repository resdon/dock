use smithay_client_toolkit::shell::wlr_layer::{Anchor, LayerSurface};

const POSITION_X_ENV: &str = "DOCK_WIDGET_X";
const POSITION_Y_ENV: &str = "DOCK_WIDGET_Y";

pub(super) fn configure_layer_position(
    layer: &LayerSurface,
    fallback_margin: i32,
    output_size: (i32, i32),
    panel_size: (u32, u32),
) -> (i32, i32) {
    let position = std::env::var(POSITION_X_ENV)
        .ok()
        .and_then(|x| x.parse::<i32>().ok())
        .zip(
            std::env::var(POSITION_Y_ENV)
                .ok()
                .and_then(|y| y.parse::<i32>().ok()),
        );

    let max_x = (output_size.0 - panel_size.0 as i32).max(0);
    let max_y = (output_size.1 - panel_size.1 as i32).max(0);
    let position = position.unwrap_or((max_x - fallback_margin, fallback_margin));
    let position = (position.0.clamp(0, max_x), position.1.clamp(0, max_y));
    layer.set_anchor(Anchor::TOP | Anchor::LEFT);
    layer.set_margin(position.1, 0, 0, position.0);
    position
}

pub(super) fn requested_output_name() -> Option<String> {
    std::env::var("DOCK_WIDGET_OUTPUT_NAME").ok()
}
