//! Small edge control for toggling the dock's visibility.

use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::protocol::{wl_shm::Format, wl_surface::WlSurface};
use wayland_client::QueueHandle;

use crate::config::DockAnchor;
use crate::types::DockHandleSurface;
use crate::AppState;

pub const HANDLE_WIDTH: i32 = 44;
pub const HANDLE_HEIGHT: i32 = 5;
pub const HANDLE_SURFACE_WIDTH: i32 = 80;
pub const HANDLE_SURFACE_HEIGHT: i32 = 20;
pub const SETTINGS_ICON_SIZE: u32 = 8;
pub const SETTINGS_ICON_X: usize = HANDLE_SURFACE_WIDTH as usize - SETTINGS_ICON_SIZE as usize - 4;
const VERTICAL_SETTINGS_ICON_Y: usize = 58;
const SETTINGS_ICON_SVG: &[u8] =
    include_bytes!("../../assets/svg/buttons/applications-system-symbolic.svg");

/// Returns the handle's position relative to the dock surface.
///
/// Top and bottom docks place the handle at their corresponding output edge.
/// Left and right docks place it flush with that side and center it vertically.
pub fn subsurface_position(
    output_size: (i32, i32),
    dock_width: i32,
    dock_height: i32,
    margin: i32,
    anchor: &DockAnchor,
) -> (i32, i32) {
    let (surface_width, surface_height) = surface_size(anchor);
    let output_width = output_size.0.max(surface_width);
    let output_height = output_size.1.max(surface_height);
    if crate::app::dock_layout::is_vertical(anchor) {
        let parent_x = match anchor {
            DockAnchor::Left => margin,
            DockAnchor::Right => output_width - margin - dock_width,
            DockAnchor::Top | DockAnchor::Bottom => unreachable!(),
        };
        let parent_y = (output_height - dock_height) / 2;
        let target_x = match anchor {
            DockAnchor::Left => 0,
            DockAnchor::Right => output_width - surface_width,
            DockAnchor::Top | DockAnchor::Bottom => unreachable!(),
        };
        let target_y = (output_height - surface_height) / 2;
        return (target_x - parent_x, target_y - parent_y);
    }

    let parent_y = match anchor {
        DockAnchor::Bottom => output_height - margin - dock_height,
        DockAnchor::Top => margin,
        DockAnchor::Left | DockAnchor::Right => unreachable!(),
    };

    let target_y = match anchor {
        DockAnchor::Top => 0,
        DockAnchor::Bottom => output_height - surface_height,
        DockAnchor::Left | DockAnchor::Right => unreachable!(),
    };

    ((dock_width - HANDLE_WIDTH) / 2, target_y - parent_y)
}

fn surface_size(anchor: &DockAnchor) -> (i32, i32) {
    if crate::app::dock_layout::is_vertical(anchor) {
        (HANDLE_SURFACE_HEIGHT, HANDLE_SURFACE_WIDTH)
    } else {
        (HANDLE_SURFACE_WIDTH, HANDLE_SURFACE_HEIGHT)
    }
}

pub(crate) fn set_input_region(
    surface: &WlSurface,
    compositor_state: &CompositorState,
    qh: &QueueHandle<AppState>,
    anchor: &DockAnchor,
) {
    let region = compositor_state.wl_compositor().create_region(qh, ());
    let (grip_x, grip_y, grip_width, grip_height) = handle_shape_rect(anchor);
    region.add(
        grip_x as i32,
        grip_y as i32,
        grip_width as i32,
        grip_height as i32,
    );
    let (icon_x, icon_y) = settings_icon_position(anchor);
    region.add(
        icon_x as i32,
        icon_y as i32,
        SETTINGS_ICON_SIZE as i32,
        SETTINGS_ICON_SIZE as i32,
    );
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn settings_icon_position(anchor: &DockAnchor) -> (usize, usize) {
    if crate::app::dock_layout::is_vertical(anchor) {
        (
            match anchor {
                DockAnchor::Left => 0,
                DockAnchor::Right => HANDLE_SURFACE_HEIGHT as usize - SETTINGS_ICON_SIZE as usize,
                DockAnchor::Top | DockAnchor::Bottom => unreachable!(),
            },
            VERTICAL_SETTINGS_ICON_Y,
        )
    } else {
        let y = match anchor {
            DockAnchor::Top => 0,
            DockAnchor::Bottom => HANDLE_SURFACE_HEIGHT as usize - SETTINGS_ICON_SIZE as usize,
            DockAnchor::Left | DockAnchor::Right => unreachable!(),
        };
        (SETTINGS_ICON_X, y)
    }
}

pub(crate) fn settings_icon_contains(x: f64, y: f64, anchor: &DockAnchor) -> bool {
    let (icon_x, icon_y) = settings_icon_position(anchor);
    x >= icon_x as f64
        && x < (icon_x + SETTINGS_ICON_SIZE as usize) as f64
        && y >= icon_y as f64
        && y < (icon_y + SETTINGS_ICON_SIZE as usize) as f64
}

/// Returns whether a pointer position maps to a non-transparent rendered handle pixel.
pub(crate) fn handle_contains(x: f64, y: f64, scale_factor: f64, anchor: &DockAnchor) -> bool {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
        return false;
    }

    let scale = scale_factor.round().max(1.0) as i32;
    let (surface_width, surface_height) = surface_size(anchor);
    let pixel_x = (x * scale as f64).floor() as usize;
    let pixel_y = (y * scale as f64).floor() as usize;
    if pixel_x >= surface_width as usize * scale as usize
        || pixel_y >= surface_height as usize * scale as usize
    {
        return false;
    }

    handle_pixel_alpha(pixel_x, pixel_y, scale, anchor) > 0
}

fn handle_shape_rect(anchor: &DockAnchor) -> (f32, f32, f32, f32) {
    if crate::app::dock_layout::is_vertical(anchor) {
        (
            match anchor {
                DockAnchor::Left => 0.0,
                DockAnchor::Right => (HANDLE_SURFACE_HEIGHT - HANDLE_HEIGHT) as f32,
                DockAnchor::Top | DockAnchor::Bottom => unreachable!(),
            },
            10.0,
            HANDLE_HEIGHT as f32,
            HANDLE_WIDTH as f32,
        )
    } else {
        (
            (HANDLE_SURFACE_WIDTH - HANDLE_WIDTH) as f32 / 2.0,
            match anchor {
                DockAnchor::Top => 0.0,
                DockAnchor::Bottom => (HANDLE_SURFACE_HEIGHT - HANDLE_HEIGHT) as f32,
                DockAnchor::Left | DockAnchor::Right => unreachable!(),
            },
            HANDLE_WIDTH as f32,
            HANDLE_HEIGHT as f32,
        )
    }
}

/// Renders the static handle once, or again if the output scale changes.
pub fn draw(
    handle: &mut DockHandleSurface,
    pool: &mut SlotPool,
    scale_factor: f64,
    anchor: &DockAnchor,
) {
    if handle.current_buffer.is_some() && (handle.scale_factor - scale_factor).abs() < f64::EPSILON
    {
        return;
    }

    let buffer_scale = scale_factor.round().max(1.0) as i32;
    let (logical_width, logical_height) = surface_size(anchor);
    let width = logical_width * buffer_scale;
    let height = logical_height * buffer_scale;
    let stride = width.saturating_mul(4);
    let Ok((buffer, mut canvas)) = pool.create_buffer(width, height, stride, Format::Argb8888)
    else {
        tracing::error!("Failed to allocate shared memory for dock handle");
        return;
    };

    render_handle_pixels(
        &mut canvas,
        width as usize,
        height as usize,
        buffer_scale,
        anchor,
    );
    handle.surface.set_buffer_scale(buffer_scale);
    buffer
        .attach_to(&handle.surface)
        .expect("Failed to attach dock handle buffer");
    handle.surface.damage_buffer(0, 0, width, height);
    handle.surface.commit();
    handle.current_buffer = Some(buffer);
    handle.scale_factor = scale_factor;
}

fn render_handle_pixels(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    scale: i32,
    anchor: &DockAnchor,
) {
    pixels.fill(0);
    if width == 0 || height == 0 || scale <= 0 {
        return;
    }

    for y in 0..height {
        for x in 0..width {
            let alpha = handle_pixel_alpha(x, y, scale, anchor);
            if alpha == 0 {
                continue;
            }

            let offset = (y * width + x) * 4;
            // ARGB8888 shared-memory buffers use premultiplied BGRA bytes on
            // little-endian Linux systems.
            pixels[offset] = (45_u16 * alpha as u16 / 255) as u8;
            pixels[offset + 1] = (175_u16 * alpha as u16 / 255) as u8;
            pixels[offset + 2] = (110_u16 * alpha as u16 / 255) as u8;
            pixels[offset + 3] = alpha;
        }
    }

    render_settings_icon(pixels, width, height, scale as u32, anchor);
}

fn handle_pixel_alpha(x: usize, y: usize, scale: i32, anchor: &DockAnchor) -> u8 {
    let scale_f = scale as f32;
    let (shape_x, shape_y, shape_width, shape_height) = handle_shape_rect(anchor);
    let radius = shape_width.min(shape_height) / 2.0;
    let center_x = shape_x + shape_width / 2.0;
    let center_y = shape_y + shape_height / 2.0;
    let half_width = shape_width / 2.0;
    let half_height = shape_height / 2.0;
    let px = (x as f32 + 0.5) / scale_f;
    let py = (y as f32 + 0.5) / scale_f;
    let dx = (px - center_x).abs() - half_width + radius;
    let dy = (py - center_y).abs() - half_height + radius;
    let outside = dx.max(0.0).hypot(dy.max(0.0));
    let distance = outside + dx.max(dy).min(0.0) - radius;
    let coverage = (0.5 - distance * scale_f).clamp(0.0, 1.0);
    (coverage * 230.0 + 0.5) as u8
}

fn render_settings_icon(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    scale: u32,
    anchor: &DockAnchor,
) {
    use resvg::tiny_skia::{Pixmap, Transform};
    use resvg::usvg::{Options, Tree};

    let size = SETTINGS_ICON_SIZE.saturating_mul(scale.max(1));
    let Some(mut pixmap) = Pixmap::new(size, size) else {
        return;
    };
    let Ok(tree) = Tree::from_data(SETTINGS_ICON_SVG, &Options::default()) else {
        tracing::warn!("Failed to parse bundled Settings icon SVG");
        return;
    };
    let svg_size = tree.size();
    let icon_scale = (size as f32 / svg_size.width()).min(size as f32 / svg_size.height());
    let rendered_width = svg_size.width() * icon_scale;
    let rendered_height = svg_size.height() * icon_scale;
    let transform = Transform::from_scale(icon_scale, icon_scale).post_translate(
        (size as f32 - rendered_width) / 2.0,
        (size as f32 - rendered_height) / 2.0,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let (icon_x, icon_y) = settings_icon_position(anchor);
    let x_offset = icon_x.saturating_mul(scale as usize);
    let y_offset = icon_y.saturating_mul(scale as usize);
    for y in 0..size as usize {
        for x in 0..size as usize {
            let target_x = x_offset + x;
            let target_y = y_offset + y;
            if target_x >= width || target_y >= height {
                continue;
            }
            let alpha = pixmap.data()[(y * size as usize + x) * 4 + 3];
            let target = (target_y * width + target_x) * 4;
            // Render a high-contrast white symbolic glyph in ARGB8888's
            // premultiplied BGRA byte order.
            pixels[target..target + 4].copy_from_slice(&[alpha, alpha, alpha, alpha]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        render_handle_pixels, subsurface_position, HANDLE_HEIGHT, HANDLE_SURFACE_HEIGHT,
        HANDLE_SURFACE_WIDTH, HANDLE_WIDTH, SETTINGS_ICON_SIZE, SETTINGS_ICON_X,
    };
    use crate::config::DockAnchor;

    #[test]
    fn handle_is_centered_on_the_main_surface_and_screen_bottom() {
        let position = subsurface_position((1920, 1080), 900, 72, 20, &DockAnchor::Bottom);

        assert_eq!(
            position,
            ((900 - HANDLE_WIDTH) / 2, 72 + 20 - HANDLE_SURFACE_HEIGHT)
        );
    }

    #[test]
    fn top_handle_is_flush_with_the_screen_top() {
        let (_, y) = subsurface_position((1920, 1080), 600, 72, 20, &DockAnchor::Top);
        assert_eq!(y, -20);
    }

    #[test]
    fn horizontal_controls_touch_the_screen_edge_for_top_and_bottom_docks() {
        for (anchor, expected_grip_y, expected_settings_y) in [
            (DockAnchor::Top, 0.0, 0),
            (
                DockAnchor::Bottom,
                (HANDLE_SURFACE_HEIGHT - HANDLE_HEIGHT) as f32,
                HANDLE_SURFACE_HEIGHT as usize - SETTINGS_ICON_SIZE as usize,
            ),
        ] {
            let (_, grip_y, _, grip_height) = super::handle_shape_rect(&anchor);
            let (_, settings_y) = super::settings_icon_position(&anchor);
            assert_eq!(grip_y, expected_grip_y, "grip for {anchor:?}");
            assert_eq!(
                grip_y + grip_height,
                if anchor == DockAnchor::Top {
                    5.0
                } else {
                    HANDLE_SURFACE_HEIGHT as f32
                },
                "grip edge for {anchor:?}"
            );
            assert_eq!(settings_y, expected_settings_y, "settings for {anchor:?}");
            assert_eq!(
                settings_y + SETTINGS_ICON_SIZE as usize,
                if anchor == DockAnchor::Top {
                    SETTINGS_ICON_SIZE as usize
                } else {
                    HANDLE_SURFACE_HEIGHT as usize
                },
                "settings edge for {anchor:?}"
            );
        }
    }

    #[test]
    fn vertical_handle_is_flush_with_its_anchor_edge_and_screen_center() {
        let output = (1920, 1080);
        let dock_width = 60;
        let dock_height = 296;
        let margin = 10;
        let vertical_width = HANDLE_SURFACE_HEIGHT;
        let vertical_height = HANDLE_SURFACE_WIDTH;

        for (anchor, dock_x) in [
            (DockAnchor::Left, margin),
            (DockAnchor::Right, output.0 - margin - dock_width),
        ] {
            let position = subsurface_position(output, dock_width, dock_height, margin, &anchor);
            let screen_x = dock_x + position.0;
            let screen_y = (output.1 - vertical_height) / 2;

            let expected_x = match anchor {
                DockAnchor::Left => 0,
                DockAnchor::Right => output.0 - vertical_width,
                DockAnchor::Top | DockAnchor::Bottom => unreachable!(),
            };
            assert_eq!(screen_x, expected_x);
            assert_eq!(position.1, screen_y - (output.1 - dock_height) / 2);
        }
    }

    #[test]
    fn vertical_controls_touch_their_screen_edge_and_settings_is_below_the_grip() {
        for (anchor, expected_x) in [(DockAnchor::Left, 0.0), (DockAnchor::Right, 15.0)] {
            let settings = super::settings_icon_position(&anchor);
            let (grip_x, grip_y, grip_width, grip_height) = super::handle_shape_rect(&anchor);
            let expected_icon_x = if anchor == DockAnchor::Left {
                0
            } else {
                HANDLE_SURFACE_HEIGHT as usize - SETTINGS_ICON_SIZE as usize
            };

            assert_eq!(settings, (expected_icon_x, 58));
            assert_eq!(grip_x, expected_x);
            assert_eq!(grip_y + grip_height, 54.0);
            assert_eq!(
                grip_x + grip_width,
                if anchor == DockAnchor::Left {
                    5.0
                } else {
                    20.0
                }
            );
            assert!(super::settings_icon_contains(
                expected_icon_x as f64,
                58.0,
                &anchor
            ));
            assert!(!super::settings_icon_contains(
                expected_icon_x as f64,
                10.0,
                &anchor
            ));
        }
    }

    #[test]
    fn handle_and_settings_icon_use_compact_dimensions() {
        assert_eq!((HANDLE_SURFACE_WIDTH, HANDLE_SURFACE_HEIGHT), (80, 20));
        assert_eq!((HANDLE_WIDTH, HANDLE_HEIGHT), (44, 5));
        assert_eq!(SETTINGS_ICON_SIZE, 8);
        assert_eq!(
            SETTINGS_ICON_X + SETTINGS_ICON_SIZE as usize,
            HANDLE_SURFACE_WIDTH as usize - 4
        );
    }

    #[test]
    fn indicator_has_rounded_transparent_corners_and_visible_center() {
        let width = HANDLE_SURFACE_WIDTH as usize;
        let height = HANDLE_SURFACE_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];

        render_handle_pixels(&mut pixels, width, height, 1, &DockAnchor::Bottom);

        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        let center = (17 * width + 40) * 4;
        assert!(pixels[center + 3] > 200);
        assert!(pixels[center] > 0);
        let (_, settings_icon_y) = super::settings_icon_position(&DockAnchor::Bottom);
        let icon_visible = (settings_icon_y..settings_icon_y + SETTINGS_ICON_SIZE as usize)
            .flat_map(|y| {
                (SETTINGS_ICON_X..SETTINGS_ICON_X + SETTINGS_ICON_SIZE as usize)
                    .map(move |x| (y * width + x) * 4 + 3)
            })
            .any(|alpha| pixels[alpha] > 0);
        assert!(icon_visible);
    }

    #[test]
    fn handle_hit_test_matches_rendered_pixels_at_each_scale_and_anchor() {
        for anchor in [
            DockAnchor::Top,
            DockAnchor::Bottom,
            DockAnchor::Left,
            DockAnchor::Right,
        ] {
            let (logical_width, logical_height) = if crate::app::dock_layout::is_vertical(&anchor) {
                (
                    HANDLE_SURFACE_HEIGHT as usize,
                    HANDLE_SURFACE_WIDTH as usize,
                )
            } else {
                (
                    HANDLE_SURFACE_WIDTH as usize,
                    HANDLE_SURFACE_HEIGHT as usize,
                )
            };

            for scale in [1_i32, 2, 3] {
                let width = logical_width * scale as usize;
                let height = logical_height * scale as usize;
                let mut pixels = vec![0; width * height * 4];
                render_handle_pixels(&mut pixels, width, height, scale, &anchor);

                for y in 0..height {
                    for x in 0..width {
                        let pointer_x = (x as f64 + 0.5) / scale as f64;
                        let pointer_y = (y as f64 + 0.5) / scale as f64;
                        if super::settings_icon_contains(pointer_x, pointer_y, &anchor) {
                            continue;
                        }

                        let rendered_alpha = pixels[(y * width + x) * 4 + 3];
                        assert_eq!(
                            super::handle_contains(pointer_x, pointer_y, scale as f64, &anchor,),
                            rendered_alpha > 0,
                            "pixel ({x}, {y}) at scale {scale} for {anchor:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn vertical_handle_buffer_uses_portrait_geometry() {
        let width = HANDLE_SURFACE_HEIGHT as usize;
        let height = HANDLE_SURFACE_WIDTH as usize;
        let mut pixels = vec![0; width * height * 4];

        render_handle_pixels(&mut pixels, width, height, 1, &DockAnchor::Left);

        let grip_center = (32 * width + 2) * 4;
        assert!(pixels[grip_center + 3] > 200);
        assert!(pixels[0..4].iter().all(|channel| *channel == 0));
        let icon_visible = (58..58 + SETTINGS_ICON_SIZE as usize)
            .flat_map(|y| (0..SETTINGS_ICON_SIZE as usize).map(move |x| (y * width + x) * 4 + 3))
            .any(|alpha| pixels[alpha] > 0);
        assert!(icon_visible);
    }

    #[test]
    fn right_vertical_handle_draws_grip_and_settings_at_the_right_edge() {
        let width = HANDLE_SURFACE_HEIGHT as usize;
        let height = HANDLE_SURFACE_WIDTH as usize;
        let mut pixels = vec![0; width * height * 4];

        render_handle_pixels(&mut pixels, width, height, 1, &DockAnchor::Right);

        let grip_center = (32 * width + 17) * 4;
        assert!(pixels[grip_center + 3] > 200);
        let edge_icon_visible = (58..58 + SETTINGS_ICON_SIZE as usize)
            .flat_map(|y| {
                (width - SETTINGS_ICON_SIZE as usize..width).map(move |x| (y * width + x) * 4 + 3)
            })
            .any(|alpha| pixels[alpha] > 0);
        assert!(edge_icon_visible);
    }
}
