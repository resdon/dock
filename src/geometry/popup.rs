//! Popup geometry constants.
//!
//! Legacy constants for popup dimensions — use config values instead.

use crate::config::DockAnchor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupType {
    ContextMenu,
    WindowList,
    Custom { width: i32, height: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceGeometry {
    pub x: i32,
    pub y: i32,
    pub phys_width: i32,
    pub phys_height: i32,
    pub logical_width: i32,
    pub logical_height: i32,
}

/// Input values used to place a popup relative to its dock edge.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupPlacement {
    /// Horizontal anchor in physical pixels.
    pub anchor_x: i32,
    /// Vertical anchor in physical pixels.
    pub anchor_y: i32,
    /// Dock surface width in physical pixels.
    pub dock_width: i32,
    /// Dock surface height in physical pixels.
    pub dock_height: i32,
    /// Number of popup rows/items used to derive its height.
    pub item_count: i32,
    /// Logical-to-physical output scale.
    pub scale_factor: f32,
    /// Dock edge from which the popup opens.
    pub anchor: DockAnchor,
}

pub struct PopupGeometry;

impl PopupGeometry {
    /// Legacy constants — kept for backward compatibility. Use config values instead.
    pub const BASE_ITEM_HEIGHT: i32 = 29;
    pub const BASE_MENU_WIDTH: i32 = 144;
    pub const BASE_WINDOW_LIST_WIDTH: i32 = 160;
    /// Logical height of the PipeWire capture frame area (rendered as separate overlay)
    pub const WINDOW_LIST_FRAME_HEIGHT: i32 = 240;

    /// Computes popup bounding geometry, explicitly separating physical dimensions
    /// (for buffer allocation) and logical dimensions (for input regions and surface bounds).
    pub fn compute_bounds(
        popup_type: PopupType,
        anchor_x: i32,
        anchor_y: i32,
        dock_width: i32,
        _dock_height: i32,
        item_count: i32,
        scale_factor: f32,
    ) -> SurfaceGeometry {
        Self::compute_bounds_for_anchor(
            popup_type,
            PopupPlacement {
                anchor_x,
                anchor_y,
                dock_width,
                dock_height: _dock_height,
                item_count,
                scale_factor,
                anchor: DockAnchor::Bottom,
            },
        )
    }

    /// Computes popup bounds relative to a dock edge, opening out from that edge.
    pub fn compute_bounds_for_anchor(
        popup_type: PopupType,
        placement: PopupPlacement,
    ) -> SurfaceGeometry {
        let PopupPlacement {
            anchor_x,
            anchor_y,
            dock_width,
            dock_height,
            item_count,
            scale_factor,
            anchor,
        } = placement;
        let (base_width, item_height, extra_height) = match popup_type {
            PopupType::ContextMenu => (Self::BASE_MENU_WIDTH, Self::BASE_ITEM_HEIGHT, 0),
            // WindowList includes the PipeWire capture frame height at the top
            PopupType::WindowList => (
                Self::BASE_WINDOW_LIST_WIDTH,
                Self::BASE_ITEM_HEIGHT,
                Self::WINDOW_LIST_FRAME_HEIGHT,
            ),
            PopupType::Custom { width, height } => (width, height, 0),
        };

        // Convert inputs to f64 for precision during scaling math
        let scale = scale_factor as f64;

        let phys_item_h = (item_height as f64 * scale).round() as i32;
        let phys_w = (base_width as f64 * scale).round() as i32;
        let phys_extra_h = (extra_height as f64 * scale).round() as i32;
        let phys_h = (item_count * phys_item_h + phys_extra_h).max(0);

        let logical_width = (phys_w as f64 / scale).round() as i32;
        let logical_height = (phys_h as f64 / scale).round() as i32;

        let menu_y = match anchor {
            DockAnchor::Bottom => anchor_y - phys_h,
            DockAnchor::Top => anchor_y + dock_height,
            DockAnchor::Left | DockAnchor::Right => anchor_y - phys_h / 2,
        };

        let menu_x = match anchor {
            DockAnchor::Left => dock_width,
            DockAnchor::Right => -phys_w,
            DockAnchor::Bottom | DockAnchor::Top => {
                // App menus stay inside the main surface. A negative anchor denotes
                // the left-side SNI box, so allow its menu to extend outside the parent.
                let max_x = (dock_width - phys_w).max(0);
                if anchor_x < 0 {
                    anchor_x - phys_w / 2
                } else {
                    (anchor_x - phys_w / 2).clamp(0, max_x)
                }
            }
        };

        SurfaceGeometry {
            x: menu_x,
            y: menu_y,
            phys_width: phys_w,
            phys_height: phys_h,
            logical_width,
            logical_height,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PopupGeometry, PopupPlacement, PopupType};
    use crate::config::DockAnchor;

    #[test]
    fn popup_opens_outward_from_each_dock_anchor() {
        let popup = PopupType::Custom {
            width: 120,
            height: 40,
        };

        let top = PopupGeometry::compute_bounds_for_anchor(
            popup,
            PopupPlacement {
                anchor_x: 80,
                anchor_y: 0,
                dock_width: 300,
                dock_height: 60,
                item_count: 1,
                scale_factor: 1.0,
                anchor: DockAnchor::Top,
            },
        );
        assert_eq!((top.x, top.y), (20, 60));

        let bottom = PopupGeometry::compute_bounds_for_anchor(
            popup,
            PopupPlacement {
                anchor_x: 80,
                anchor_y: 0,
                dock_width: 300,
                dock_height: 60,
                item_count: 1,
                scale_factor: 1.0,
                anchor: DockAnchor::Bottom,
            },
        );
        assert_eq!((bottom.x, bottom.y), (20, -40));

        let left = PopupGeometry::compute_bounds_for_anchor(
            popup,
            PopupPlacement {
                anchor_x: 0,
                anchor_y: 100,
                dock_width: 60,
                dock_height: 300,
                item_count: 1,
                scale_factor: 1.0,
                anchor: DockAnchor::Left,
            },
        );
        assert_eq!((left.x, left.y), (60, 80));

        let right = PopupGeometry::compute_bounds_for_anchor(
            popup,
            PopupPlacement {
                anchor_x: 0,
                anchor_y: 100,
                dock_width: 60,
                dock_height: 300,
                item_count: 1,
                scale_factor: 1.0,
                anchor: DockAnchor::Right,
            },
        );
        assert_eq!((right.x, right.y), (-120, 80));
    }

    #[test]
    fn top_anchored_window_list_starts_below_the_dock_surface() {
        let popup = PopupGeometry::compute_bounds_for_anchor(
            PopupType::WindowList,
            PopupPlacement {
                anchor_x: 120,
                anchor_y: 0,
                dock_width: 400,
                dock_height: 60,
                item_count: 2,
                scale_factor: 1.0,
                anchor: DockAnchor::Top,
            },
        );

        assert_eq!(popup.y, 60);
    }
}
