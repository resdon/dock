//! Shared geometry helpers for horizontal and vertical dock rows.

use crate::config::DockAnchor;

/// Whether the configured side anchor lays applications along the vertical axis.
pub fn is_vertical(anchor: &DockAnchor) -> bool {
    matches!(anchor, DockAnchor::Left | DockAnchor::Right)
}

/// Returns the layer-surface dimensions for a centered app row.
pub fn surface_size(app_count: usize, cross_axis_size: u32, anchor: &DockAnchor) -> (u32, u32) {
    let items = app_count.max(1) as u32;
    let row_length = (items.saturating_mul(56).saturating_sub(8) + 24).max(72);
    if is_vertical(anchor) {
        (cross_axis_size, row_length)
    } else {
        (row_length, cross_axis_size)
    }
}

/// Returns the app-row extent within a dock surface in logical pixels.
pub(crate) fn surface_row_length(width: u32, height: u32, anchor: &DockAnchor) -> i32 {
    if is_vertical(anchor) {
        height as i32
    } else {
        width as i32
    }
}

/// Maps physical surface coordinates to the horizontal virtual row used by
/// existing icon layout and interaction logic.
pub fn pointer_to_row(x: f32, y: f32, surface_width: f32, anchor: &DockAnchor) -> (f32, f32) {
    if is_vertical(anchor) {
        (y, surface_width - x)
    } else {
        (x, y)
    }
}

/// Maps virtual row coordinates back to their layer-surface coordinates.
pub fn pointer_to_surface(x: f32, y: f32, surface_width: f32, anchor: &DockAnchor) -> (f32, f32) {
    if is_vertical(anchor) {
        (surface_width - y, x)
    } else {
        (x, y)
    }
}

/// Checks a pointer in virtual row coordinates against a rectangle in surface coordinates.
pub fn pointer_in_surface_rect(
    x: f32,
    y: f32,
    surface_width: f32,
    anchor: &DockAnchor,
    rect: (f32, f32, f32, f32),
) -> bool {
    let (x, y) = pointer_to_surface(x, y, surface_width, anchor);
    x >= rect.0 && x < rect.0 + rect.2 && y >= rect.1 && y < rect.1 + rect.3
}

/// Transforms an axis-aligned virtual-row rectangle into a vertical surface.
pub fn vertical_rect(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    surface_width: f32,
) -> (f32, f32, f32, f32) {
    (surface_width - y - height, x, height, width)
}

/// Transforms a point from virtual-row coordinates into a vertical surface.
pub fn vertical_point(x: f32, y: f32, surface_width: f32) -> (f32, f32) {
    pointer_to_surface(x, y, surface_width, &DockAnchor::Left)
}

#[cfg(test)]
mod tests {
    use super::{
        is_vertical, pointer_in_surface_rect, pointer_to_row, pointer_to_surface,
        surface_row_length, surface_size, vertical_point, vertical_rect,
    };
    use crate::config::DockAnchor;

    #[test]
    fn side_docks_use_a_vertical_surface_and_edge_anchors_remain_horizontal() {
        assert_eq!(surface_size(5, 60, &DockAnchor::Left), (60, 296));
        assert_eq!(surface_size(5, 60, &DockAnchor::Right), (60, 296));
        assert_eq!(surface_size(5, 60, &DockAnchor::Top), (296, 60));
        assert_eq!(surface_size(5, 60, &DockAnchor::Bottom), (296, 60));
        assert!(is_vertical(&DockAnchor::Left));
        assert!(is_vertical(&DockAnchor::Right));
        assert!(!is_vertical(&DockAnchor::Top));
        assert!(!is_vertical(&DockAnchor::Bottom));
    }

    #[test]
    fn surface_input_extent_tracks_growth_to_the_ninth_icon() {
        let old_size = surface_size(8, 72, &DockAnchor::Bottom);
        let new_size = surface_size(9, 72, &DockAnchor::Bottom);
        let vertical_size = surface_size(9, 72, &DockAnchor::Left);

        assert_eq!(
            surface_row_length(old_size.0, old_size.1, &DockAnchor::Bottom),
            464
        );
        assert_eq!(
            surface_row_length(new_size.0, new_size.1, &DockAnchor::Bottom),
            520
        );
        assert_eq!(
            surface_row_length(vertical_size.0, vertical_size.1, &DockAnchor::Left),
            520
        );
    }

    #[test]
    fn vertical_surface_pointer_and_draw_coordinates_are_inverse_axes() {
        assert_eq!(
            pointer_to_row(8.0, 100.0, 60.0, &DockAnchor::Left),
            (100.0, 52.0)
        );
        assert_eq!(
            vertical_rect(12.0, 6.0, 48.0, 48.0, 60.0),
            (6.0, 12.0, 48.0, 48.0)
        );
        assert_eq!(vertical_point(12.0, 6.0, 60.0), (54.0, 12.0));
        assert_eq!(
            pointer_to_surface(100.0, 52.0, 60.0, &DockAnchor::Left),
            (8.0, 100.0)
        );
    }

    #[test]
    fn parent_routed_vertical_popup_pointer_hits_surface_rect() {
        let surface_point = (84.0, 130.0);
        let row_point = pointer_to_row(surface_point.0, surface_point.1, 60.0, &DockAnchor::Left);

        assert!(pointer_in_surface_rect(
            row_point.0,
            row_point.1,
            60.0,
            &DockAnchor::Left,
            (60.0, 100.0, 200.0, 60.0),
        ));
    }
}
