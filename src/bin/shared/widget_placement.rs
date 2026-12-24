use smithay_client_toolkit::shell::wlr_layer::{Anchor, LayerSurface};

const POSITION_X_ENV: &str = "DOCK_WIDGET_X";
const POSITION_Y_ENV: &str = "DOCK_WIDGET_Y";

pub(super) fn configure_layer_position(layer: &LayerSurface, fallback_margin: i32) {
    let position = std::env::var(POSITION_X_ENV)
        .ok()
        .and_then(|x| x.parse::<i32>().ok())
        .zip(
            std::env::var(POSITION_Y_ENV)
                .ok()
                .and_then(|y| y.parse::<i32>().ok()),
        );

    if let Some((x, y)) = position {
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_margin(y, 0, 0, x);
    } else {
        layer.set_anchor(Anchor::TOP | Anchor::RIGHT);
        layer.set_margin(fallback_margin, fallback_margin, 0, 0);
    }
}

pub(super) fn requested_output_name() -> Option<String> {
    std::env::var("DOCK_WIDGET_OUTPUT_NAME").ok()
}
