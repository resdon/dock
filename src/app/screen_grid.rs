//! A transparent 20×13 Desktop-file grid spanning an output.

use super::desktop_files::{
    DesktopFile, DesktopFileContextMenu, DesktopFileCreation, DesktopFileDrag, DesktopFileGrid,
    DesktopFileRename, DesktopFileSelection,
};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::seat::pointer::PointerEvent;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use std::collections::HashSet;
use std::path::PathBuf;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::QueueHandle;

use crate::config::DockConfig;
use crate::state::AppState;
use crate::types::DockInstance;

/// Reference logical-pixel width used to scale grid contents.
pub const GRID_WIDTH: u32 = 480;
/// Reference logical-pixel height used to scale grid contents.
pub const GRID_HEIGHT: u32 = 270;
/// Number of grid cells across.
pub const GRID_COLUMNS: usize = 20;
/// Number of grid cells down.
pub const GRID_ROWS: usize = 13;
/// Maximum number of Desktop entries that fit in the grid.
pub const GRID_CAPACITY: usize = GRID_COLUMNS * GRID_ROWS;
#[cfg(test)]
const FILE_ICON_LOGICAL_SIZE: usize = 12;
const DRAG_THUMBNAIL_LOGICAL_SIZE: usize = 28;

/// Return the full output dimensions in logical pixels, clamped to nonzero values.
pub fn output_dimensions(output_size: (i32, i32)) -> (u32, u32) {
    (output_size.0.max(1) as u32, output_size.1.max(1) as u32)
}

/// Match pointer input to the full-output grid surface.
pub fn configure_input_region(
    surface: &WlSurface,
    compositor: &CompositorState,
    qh: &QueueHandle<AppState>,
    width: u32,
    height: u32,
) {
    let region = compositor.wl_compositor().create_region(qh, ());
    region.add(0, 0, width as i32, height as i32);
    surface.set_input_region(Some(&region));
    region.destroy();
}

/// Return the output-sized logical dimensions for the grid surface receiving an event.
pub fn dimensions_for_surface(state: &AppState, surface: &WlSurface) -> Option<(u32, u32)> {
    state.docks.iter().find_map(|dock| {
        dock.screen_grid_surface.as_ref().and_then(|grid| {
            (grid.surface.wl_surface() == surface).then_some((grid.width, grid.height))
        })
    })
}

/// Returns whether a pointer event belongs to a screen-grid surface.
pub fn is_screen_grid_surface(state: &AppState, surface: &WlSurface) -> bool {
    dimensions_for_surface(state, surface).is_some()
}

/// Route pointer events from the screen grid to its selection and drag/drop state.
pub fn handle_pointer_events(state: &mut AppState, events: &[PointerEvent]) -> bool {
    super::desktop_files::handle_pointer_events(state, events)
}

fn grid_content_scale(width: usize, height: usize, buffer_scale: f64) -> f64 {
    let safe_buffer_scale = if buffer_scale.is_finite() {
        buffer_scale.max(1.0)
    } else {
        1.0
    };
    let logical_width = width as f64 / safe_buffer_scale;
    let logical_height = height as f64 / safe_buffer_scale;
    let layout_scale = (logical_width / GRID_WIDTH as f64)
        .min(logical_height / GRID_HEIGHT as f64)
        .max(0.0);
    (safe_buffer_scale * layout_scale).round().max(1.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileCellLayout {
    icon_size: usize,
    icon_y_offset: usize,
    label_gap: usize,
    label_scale: usize,
}

#[derive(Clone, Copy, Default)]
struct GridInteraction<'a> {
    selected_paths: Option<&'a HashSet<PathBuf>>,
    drag: Option<&'a DesktopFileDrag>,
    selection: Option<&'a DesktopFileSelection>,
    context_menu: Option<&'a DesktopFileContextMenu>,
    rename: Option<&'a DesktopFileRename>,
    creation: Option<&'a DesktopFileCreation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridAppearance {
    lines_enabled: bool,
    line_color: (u8, u8, u8),
    line_alpha: u8,
    icon_size: usize,
    selection_border_color: (u8, u8, u8),
    selection_border_alpha: u8,
    drop_border_color: (u8, u8, u8),
    drop_border_alpha: u8,
    rectangle_border_thickness: usize,
    rectangle_dash_length: usize,
    rectangle_dash_gap: usize,
    selection_fill_color: (u8, u8, u8),
    selection_fill_alpha: u8,
}

impl GridAppearance {
    fn from_config(config: &DockConfig) -> Self {
        Self {
            lines_enabled: config.desktop_grid_lines_enabled,
            line_color: DockConfig::parse_hex_color(&config.desktop_grid_line_color),
            line_alpha: config.desktop_grid_line_alpha.min(255) as u8,
            icon_size: config.desktop_grid_icon_size.clamp(4, 48) as usize,
            selection_border_color: DockConfig::parse_hex_color(
                &config.desktop_grid_selection_border_color,
            ),
            selection_border_alpha: config.desktop_grid_selection_border_alpha.min(255) as u8,
            drop_border_color: DockConfig::parse_hex_color(&config.desktop_grid_drop_border_color),
            drop_border_alpha: config.desktop_grid_drop_border_alpha.min(255) as u8,
            rectangle_border_thickness: config.desktop_grid_rectangle_border_thickness.clamp(1, 8)
                as usize,
            rectangle_dash_length: config.desktop_grid_rectangle_dash_length.clamp(1, 20) as usize,
            rectangle_dash_gap: config.desktop_grid_rectangle_dash_gap.clamp(1, 20) as usize,
            selection_fill_color: DockConfig::parse_hex_color(
                &config.desktop_grid_selection_fill_color,
            ),
            selection_fill_alpha: config.desktop_grid_selection_fill_alpha.min(255) as u8,
        }
    }

    #[cfg(test)]
    fn without_lines(line_color: (u8, u8, u8)) -> Self {
        let mut appearance = Self::from_config(&DockConfig::default());
        appearance.lines_enabled = false;
        appearance.line_color = line_color;
        appearance.icon_size = FILE_ICON_LOGICAL_SIZE;
        appearance
    }
}

#[cfg(test)]
fn file_cell_layout(cell_width: usize, cell_height: usize, scale: usize) -> FileCellLayout {
    file_cell_layout_with_icon_size(cell_width, cell_height, scale, FILE_ICON_LOGICAL_SIZE)
}

fn file_cell_layout_with_icon_size(
    cell_width: usize,
    cell_height: usize,
    scale: usize,
    icon_size: usize,
) -> FileCellLayout {
    let label_scale = (scale / 2).max(1);
    let label_height = 2 * 5 * label_scale;
    let icon_y_offset = scale.min(cell_height);
    let label_gap = label_scale;
    let icon_available = cell_height.saturating_sub(icon_y_offset + label_gap + label_height);

    FileCellLayout {
        icon_size: (icon_size * scale).min(cell_width).min(icon_available),
        icon_y_offset,
        label_gap,
        label_scale,
    }
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    ((channel as u16 * alpha as u16 + 127) / 255) as u8
}

fn color_cache_key(color: (u8, u8, u8)) -> u32 {
    (u32::from(color.0) << 16) | (u32::from(color.1) << 8) | u32::from(color.2)
}

fn draw_vertical_line(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    thickness: usize,
    color: (u8, u8, u8),
    alpha: u8,
) {
    for line_x in x..x.saturating_add(thickness).min(width) {
        for y in 0..height {
            let offset = (y * width + line_x) * 4;
            pixels[offset..offset + 4].copy_from_slice(&[
                premultiply(color.2, alpha),
                premultiply(color.1, alpha),
                premultiply(color.0, alpha),
                alpha,
            ]);
        }
    }
}

fn draw_horizontal_line(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    y: usize,
    thickness: usize,
    color: (u8, u8, u8),
    alpha: u8,
) {
    for line_y in y..y.saturating_add(thickness).min(height) {
        for x in 0..width {
            let offset = (line_y * width + x) * 4;
            pixels[offset..offset + 4].copy_from_slice(&[
                premultiply(color.2, alpha),
                premultiply(color.1, alpha),
                premultiply(color.0, alpha),
                alpha,
            ]);
        }
    }
}

#[cfg(test)]
fn render_grid_pixels(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    buffer_scale: f64,
    color: (u8, u8, u8),
    files: &[DesktopFile],
    interaction: GridInteraction<'_>,
) {
    render_grid_pixels_with_appearance(
        pixels,
        width,
        height,
        buffer_scale,
        GridAppearance::without_lines(color),
        files,
        interaction,
    );
}

fn render_grid_pixels_with_appearance(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    buffer_scale: f64,
    appearance: GridAppearance,
    files: &[DesktopFile],
    interaction: GridInteraction<'_>,
) {
    let Some(required_len) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if width == 0 || height == 0 || pixels.len() < required_len {
        return;
    }
    pixels[..required_len].fill(0);

    let content_scale = grid_content_scale(width, height, buffer_scale);
    let dragging = interaction.drag.is_some_and(|drag| drag.dragging)
        || interaction
            .selection
            .is_some_and(|selection| selection.dragging);
    if appearance.lines_enabled && appearance.line_alpha > 0 && !dragging {
        let thickness = content_scale.ceil() as usize;
        for column in 0..=GRID_COLUMNS {
            let boundary = width * column / GRID_COLUMNS;
            let x = if column == GRID_COLUMNS {
                width.saturating_sub(thickness)
            } else {
                boundary.saturating_sub(thickness / 2)
            };
            draw_vertical_line(
                pixels,
                width,
                height,
                x,
                thickness,
                appearance.line_color,
                appearance.line_alpha,
            );
        }
        for row in 0..=GRID_ROWS {
            let boundary = height * row / GRID_ROWS;
            let y = if row == GRID_ROWS {
                height.saturating_sub(thickness)
            } else {
                boundary.saturating_sub(thickness / 2)
            };
            draw_horizontal_line(
                pixels,
                width,
                height,
                y,
                thickness,
                appearance.line_color,
                appearance.line_alpha,
            );
        }
    }

    let mut label_characters = Vec::new();
    for file in files {
        if file.slot >= GRID_CAPACITY {
            continue;
        }
        if interaction
            .selected_paths
            .is_some_and(|selected| selected.contains(&file.path))
        {
            draw_selected_cell(pixels, width, height, file.slot, content_scale);
        }
        let rename = interaction
            .rename
            .filter(|rename| rename.path.as_path() == file.path.as_path());
        draw_file(
            pixels,
            width,
            height,
            content_scale,
            appearance.icon_size,
            file,
            rename,
            &mut label_characters,
        );
    }
    if let Some(creation) = interaction
        .creation
        .filter(|creation| creation.slot < GRID_CAPACITY)
    {
        draw_creation(
            pixels,
            width,
            height,
            content_scale,
            appearance.icon_size,
            creation,
        );
    }
    if let Some(drag) = interaction.drag.filter(|drag| drag.dragging) {
        let target_slot = drag.target_slot.filter(|slot| *slot < GRID_CAPACITY);
        let anchor_slot = files
            .iter()
            .find(|file| file.path == drag.path)
            .map(|file| file.slot);
        let valid_destinations = target_slot.zip(anchor_slot).filter(|(target, anchor)| {
            !drag.paths.is_empty()
                && drag.paths.iter().all(|path| {
                    files
                        .iter()
                        .find(|file| file.path == *path)
                        .and_then(|file| translated_slot(file.slot, *anchor, *target))
                        .is_some()
                })
        });
        if let Some((target_slot, anchor_slot)) = valid_destinations {
            for path in &drag.paths {
                if let Some(file) = files.iter().find(|file| file.path == *path) {
                    if let Some(destination) = translated_slot(file.slot, anchor_slot, target_slot)
                    {
                        draw_cell_highlight(
                            pixels,
                            width,
                            height,
                            destination,
                            content_scale,
                            appearance,
                        );
                    }
                }
            }
        } else if !drag
            .paths
            .iter()
            .any(|path| files.iter().any(|file| file.path == *path))
        {
            if let Some(slot) = drag.target_slot.filter(|slot| *slot < GRID_CAPACITY) {
                draw_cell_highlight(pixels, width, height, slot, content_scale, appearance);
            }
        }
        if let Some(file) = files.iter().find(|file| file.path == drag.path) {
            draw_drag_thumbnail(
                pixels,
                width,
                height,
                buffer_scale,
                content_scale,
                file,
                drag.cursor_x,
                drag.cursor_y,
            );
        }
    }
    if let Some(selection) = interaction.selection.filter(|selection| selection.dragging) {
        draw_selection_box(
            pixels,
            width,
            height,
            buffer_scale,
            content_scale,
            selection,
            appearance,
        );
    }
    if let Some(menu) = interaction.context_menu {
        draw_context_menu(pixels, width, height, buffer_scale, content_scale, menu);
    }
}

fn blend_pixel(pixels: &mut [u8], width: usize, x: usize, y: usize, color: (u8, u8, u8, u8)) {
    if width == 0 || x >= width || (y * width + x) * 4 + 3 >= pixels.len() {
        return;
    }
    let offset = (y * width + x) * 4;
    let alpha = color.3 as u16;
    let inverse_alpha = 255 - alpha;
    let source = [color.2, color.1, color.0];
    for (channel, source_channel) in source.into_iter().enumerate() {
        pixels[offset + channel] = ((source_channel as u16 * alpha
            + pixels[offset + channel] as u16 * inverse_alpha
            + 127)
            / 255) as u8;
    }
    pixels[offset + 3] =
        (alpha + (pixels[offset + 3] as u16 * inverse_alpha + 127) / 255).min(255) as u8;
}

fn draw_file(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    scale: f64,
    icon_size: usize,
    file: &DesktopFile,
    rename: Option<&DesktopFileRename>,
    label_characters: &mut Vec<char>,
) {
    let columns = file.slot % GRID_COLUMNS;
    let rows = file.slot / GRID_COLUMNS;
    let cell_x = width * columns / GRID_COLUMNS;
    let cell_y = height * rows / GRID_ROWS;
    let cell_width = width * (columns + 1) / GRID_COLUMNS - cell_x;
    let cell_height = height * (rows + 1) / GRID_ROWS - cell_y;
    let scale = scale.round().max(1.0) as usize;
    let mut layout = file_cell_layout_with_icon_size(cell_width, cell_height, scale, icon_size);
    if rename.is_some() {
        let label_height = 2 * 5 * layout.label_scale;
        let editor_height = scale.min(cell_height);
        layout.icon_size = layout.icon_size.min(cell_height.saturating_sub(
            layout.icon_y_offset + layout.label_gap + label_height + editor_height,
        ));
    }
    let icon_x = cell_x + (cell_width.saturating_sub(layout.icon_size)) / 2;
    let icon_y = cell_y + layout.icon_y_offset;

    if layout.icon_size > 0 {
        draw_file_icon(pixels, width, icon_x, icon_y, layout.icon_size, file, 255);
    }

    let label_y = cell_y + layout.icon_y_offset + layout.icon_size + layout.label_gap;
    if let Some(rename) = rename {
        draw_inline_rename(
            pixels,
            width,
            height,
            cell_x,
            cell_y,
            cell_width,
            cell_height,
            label_y,
            layout.label_scale,
            scale,
            rename,
        );
    } else {
        let chars_per_line =
            (cell_width.saturating_add(layout.label_scale) / (4 * layout.label_scale)).max(1);
        display_characters_into(
            &file.display_name,
            chars_per_line.saturating_mul(2),
            label_characters,
        );
        for line in 0..2 {
            let line_start = (line * chars_per_line).min(label_characters.len());
            let line_end = line_start
                .saturating_add(chars_per_line)
                .min(label_characters.len());
            draw_label_line(
                pixels,
                width,
                height,
                cell_x,
                cell_y,
                cell_width,
                cell_height,
                label_y + line * 5 * layout.label_scale,
                layout.label_scale,
                &label_characters[line_start..line_end],
            );
        }
    }
}

fn draw_inline_rename(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    cell_x: usize,
    cell_y: usize,
    cell_width: usize,
    cell_height: usize,
    label_y: usize,
    label_scale: usize,
    content_scale: usize,
    rename: &DesktopFileRename,
) {
    draw_inline_text_entry(
        pixels,
        width,
        height,
        cell_x,
        cell_y,
        cell_width,
        cell_height,
        label_y,
        label_scale,
        content_scale,
        &rename.name,
        rename.error,
    );
}

fn draw_creation(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    scale: f64,
    icon_size: usize,
    creation: &DesktopFileCreation,
) {
    let columns = creation.slot % GRID_COLUMNS;
    let rows = creation.slot / GRID_COLUMNS;
    let cell_x = width * columns / GRID_COLUMNS;
    let cell_y = height * rows / GRID_ROWS;
    let cell_width = width * (columns + 1) / GRID_COLUMNS - cell_x;
    let cell_height = height * (rows + 1) / GRID_ROWS - cell_y;
    let scale = scale.round().max(1.0) as usize;
    let layout = file_cell_layout_with_icon_size(cell_width, cell_height, scale, icon_size);
    let label_y = cell_y + layout.icon_y_offset + layout.icon_size + layout.label_gap;
    let value = if creation.value.is_empty() {
        creation.prompt()
    } else {
        &creation.value
    };
    draw_inline_text_entry(
        pixels,
        width,
        height,
        cell_x,
        cell_y,
        cell_width,
        cell_height,
        label_y,
        layout.label_scale,
        scale,
        value,
        creation.error,
    );
}

fn draw_inline_text_entry(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    cell_x: usize,
    cell_y: usize,
    cell_width: usize,
    cell_height: usize,
    label_y: usize,
    label_scale: usize,
    content_scale: usize,
    value: &str,
    error: Option<&str>,
) {
    let label_height = 2 * 5 * label_scale;
    let cell_bottom = cell_y.saturating_add(cell_height).min(height);
    let available_height = cell_bottom.saturating_sub(label_y);
    let entry_height = label_height
        .saturating_add(content_scale)
        .min(available_height);
    if entry_height == 0 {
        return;
    }
    fill_rect(
        pixels,
        width,
        height,
        cell_x,
        label_y,
        cell_width,
        entry_height,
        (18, 22, 30, 224),
    );

    let chars_per_line = (cell_width.saturating_sub(2 * label_scale) / (4 * label_scale)).max(1);
    let max_chars = chars_per_line.saturating_mul(2);
    let mut characters = display_characters(value, max_chars);
    if characters.len() > max_chars {
        characters.drain(..characters.len() - max_chars);
    }

    let line_count = characters.len().div_ceil(chars_per_line).max(1);
    let cursor_line = line_count - 1;
    let mut cursor_x = cell_x + cell_width / 2;
    for line in 0..2 {
        let start = line * chars_per_line;
        let line_chars = characters
            .iter()
            .skip(start)
            .take(chars_per_line)
            .copied()
            .collect::<Vec<_>>();
        let text_width = line_chars
            .len()
            .saturating_mul(4 * label_scale)
            .saturating_sub(label_scale);
        let text_x = cell_x + cell_width.saturating_sub(text_width) / 2;
        draw_label_line(
            pixels,
            width,
            height,
            cell_x,
            cell_y,
            cell_width,
            cell_height,
            label_y + line * 5 * label_scale,
            label_scale,
            &line_chars,
        );
        if line == cursor_line {
            cursor_x = text_x.saturating_add(line_chars.len() * 4 * label_scale);
        }
    }

    let entry_line_y = label_y
        .saturating_add(label_height)
        .min(cell_bottom.saturating_sub(1));
    let line_thickness = content_scale
        .min(cell_bottom.saturating_sub(entry_line_y))
        .max(1);
    let line_color = if error.is_some() {
        (240, 92, 92, 255)
    } else {
        (105, 177, 255, 255)
    };
    let inset = content_scale.min(cell_width / 2);
    fill_rect(
        pixels,
        width,
        height,
        cell_x + inset,
        entry_line_y,
        cell_width.saturating_sub(inset * 2),
        line_thickness,
        line_color,
    );

    let cursor_width = label_scale.min(cell_x.saturating_add(cell_width).saturating_sub(cursor_x));
    let cursor_y = label_y + cursor_line * 5 * label_scale + label_scale;
    fill_rect(
        pixels,
        width,
        height,
        cursor_x,
        cursor_y,
        cursor_width,
        (3 * label_scale).min(entry_line_y.saturating_sub(cursor_y)),
        (255, 255, 255, 255),
    );
}

fn draw_file_icon(
    pixels: &mut [u8],
    width: usize,
    x: usize,
    y: usize,
    size: usize,
    file: &DesktopFile,
    opacity: u8,
) {
    if let Some(icon) = &file.icon {
        let source_size = icon.size as usize;
        let required = source_size.saturating_mul(source_size).saturating_mul(4);
        if source_size > 0 && icon.rgba.len() >= required {
            for dest_y in 0..size {
                for dest_x in 0..size {
                    let source_x = dest_x * source_size / size.max(1);
                    let source_y = dest_y * source_size / size.max(1);
                    let source_offset = (source_y * source_size + source_x) * 4;
                    blend_pixel(
                        pixels,
                        width,
                        x + dest_x,
                        y + dest_y,
                        (
                            icon.rgba[source_offset],
                            icon.rgba[source_offset + 1],
                            icon.rgba[source_offset + 2],
                            ((icon.rgba[source_offset + 3] as u16 * opacity as u16 + 127) / 255)
                                as u8,
                        ),
                    );
                }
            }
        } else {
            draw_fallback_icon(pixels, width, x, y, size, file.fallback_color, opacity);
        }
    } else {
        draw_fallback_icon(pixels, width, x, y, size, file.fallback_color, opacity);
    }
}

fn draw_fallback_icon(
    pixels: &mut [u8],
    width: usize,
    x: usize,
    y: usize,
    size: usize,
    color: (u8, u8, u8),
    opacity: u8,
) {
    if size == 0 {
        return;
    }
    for icon_y in 0..size {
        for icon_x in 0..size {
            let lighter = icon_y == 0 || icon_x == 0;
            let factor = if lighter { 1.15 } else { 1.0 };
            blend_pixel(
                pixels,
                width,
                x + icon_x,
                y + icon_y,
                (
                    (color.0 as f32 * factor).min(255.0) as u8,
                    (color.1 as f32 * factor).min(255.0) as u8,
                    (color.2 as f32 * factor).min(255.0) as u8,
                    opacity,
                ),
            );
        }
    }
}

fn draw_drag_thumbnail(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    buffer_scale: f64,
    content_scale: f64,
    file: &DesktopFile,
    cursor_x: f64,
    cursor_y: f64,
) {
    if !buffer_scale.is_finite()
        || !content_scale.is_finite()
        || !cursor_x.is_finite()
        || !cursor_y.is_finite()
    {
        return;
    }
    let buffer_scale = buffer_scale.round().max(1.0) as usize;
    let content_scale = content_scale.round().max(1.0) as usize;
    let cell_size = (width / GRID_COLUMNS).min(height / GRID_ROWS);
    let max_cell_size = cell_size.saturating_mul(3) / 4;
    let size = (DRAG_THUMBNAIL_LOGICAL_SIZE * content_scale)
        .min(max_cell_size)
        .min(width)
        .min(height);
    if size < 3 {
        return;
    }
    let center_x = (cursor_x * buffer_scale as f64).round() as isize;
    let center_y = (cursor_y * buffer_scale as f64).round() as isize;
    let left =
        (center_x - size as isize / 2).clamp(0, width.saturating_sub(size) as isize) as usize;
    let top =
        (center_y - size as isize / 2).clamp(0, height.saturating_sub(size) as isize) as usize;

    for y in 0..size {
        for x in 0..size {
            let border = x == 0 || y == 0 || x + 1 == size || y + 1 == size;
            blend_pixel(
                pixels,
                width,
                left + x,
                top + y,
                if border {
                    (255, 220, 80, 240)
                } else {
                    (18, 20, 24, 220)
                },
            );
        }
    }
    let icon_size = size - 4;
    draw_file_icon(pixels, width, left + 2, top + 2, icon_size, file, 230);
}

fn fill_rect(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    rect_width: usize,
    rect_height: usize,
    color: (u8, u8, u8, u8),
) {
    if color.3 == 0 {
        return;
    }
    let right = x.saturating_add(rect_width).min(width);
    let bottom = y.saturating_add(rect_height).min(height);
    let left = x.min(width);
    let top = y.min(height);
    if left >= right || top >= bottom {
        return;
    }

    let alpha = color.3 as u16;
    let inverse_alpha = 255 - alpha;
    let source_b = color.2 as u16 * alpha;
    let source_g = color.1 as u16 * alpha;
    let source_r = color.0 as u16 * alpha;
    let source_pixel = [
        premultiply(color.2, color.3),
        premultiply(color.1, color.3),
        premultiply(color.0, color.3),
        color.3,
    ];

    for row in top..bottom {
        let row_start = row * width * 4;
        let start = row_start + left * 4;
        let end = (row_start + right * 4).min(pixels.len());
        let Some(row_pixels) = pixels.get_mut(start..end) else {
            continue;
        };

        for pixel in row_pixels.chunks_exact_mut(4) {
            if alpha == 255 || (pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0 && pixel[3] == 0) {
                pixel.copy_from_slice(&source_pixel);
                continue;
            }

            pixel[0] = ((source_b + pixel[0] as u16 * inverse_alpha + 127) / 255) as u8;
            pixel[1] = ((source_g + pixel[1] as u16 * inverse_alpha + 127) / 255) as u8;
            pixel[2] = ((source_r + pixel[2] as u16 * inverse_alpha + 127) / 255) as u8;
            pixel[3] = (alpha + (pixel[3] as u16 * inverse_alpha + 127) / 255).min(255) as u8;
        }
    }
}

fn draw_selected_cell(pixels: &mut [u8], width: usize, height: usize, slot: usize, scale: f64) {
    if slot >= GRID_CAPACITY {
        return;
    }
    let column = slot % GRID_COLUMNS;
    let row = slot / GRID_COLUMNS;
    let x = width * column / GRID_COLUMNS;
    let y = height * row / GRID_ROWS;
    let cell_width = width * (column + 1) / GRID_COLUMNS - x;
    let cell_height = height * (row + 1) / GRID_ROWS - y;
    let inset = scale.round().max(1.0) as usize;
    fill_rect(
        pixels,
        width,
        height,
        x.saturating_add(inset),
        y.saturating_add(inset),
        cell_width.saturating_sub(inset.saturating_mul(2)),
        cell_height.saturating_sub(inset.saturating_mul(2)),
        (55, 125, 210, 72),
    );
}

fn draw_selection_box(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    buffer_scale: f64,
    content_scale: f64,
    selection: &DesktopFileSelection,
    appearance: GridAppearance,
) {
    if !buffer_scale.is_finite()
        || !content_scale.is_finite()
        || !selection.start_x.is_finite()
        || !selection.start_y.is_finite()
        || !selection.cursor_x.is_finite()
        || !selection.cursor_y.is_finite()
    {
        return;
    }
    let buffer_scale = buffer_scale.round().max(1.0);
    let left = (selection.start_x.min(selection.cursor_x) * buffer_scale)
        .floor()
        .clamp(0.0, width as f64) as usize;
    let top = (selection.start_y.min(selection.cursor_y) * buffer_scale)
        .floor()
        .clamp(0.0, height as f64) as usize;
    let right = (selection.start_x.max(selection.cursor_x) * buffer_scale)
        .ceil()
        .clamp(0.0, width as f64) as usize;
    let bottom = (selection.start_y.max(selection.cursor_y) * buffer_scale)
        .ceil()
        .clamp(0.0, height as f64) as usize;
    if left >= right || top >= bottom {
        return;
    }

    if appearance.selection_fill_alpha > 0 {
        fill_rect(
            pixels,
            width,
            height,
            left,
            top,
            right - left,
            bottom - top,
            (
                appearance.selection_fill_color.0,
                appearance.selection_fill_color.1,
                appearance.selection_fill_color.2,
                appearance.selection_fill_alpha,
            ),
        );
    }
    draw_dashed_rect_border(
        pixels,
        width,
        height,
        left,
        top,
        right,
        bottom,
        scaled_rectangle_size(appearance.rectangle_border_thickness, content_scale),
        scaled_rectangle_size(appearance.rectangle_dash_length, content_scale),
        scaled_rectangle_size(appearance.rectangle_dash_gap, content_scale),
        (
            appearance.selection_border_color.0,
            appearance.selection_border_color.1,
            appearance.selection_border_color.2,
            appearance.selection_border_alpha,
        ),
    );
}

fn scaled_rectangle_size(value: usize, scale: f64) -> usize {
    (value as f64 * scale.round().max(1.0)).round().max(1.0) as usize
}

fn draw_dashed_rect_border(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    thickness: usize,
    dash_length: usize,
    gap_length: usize,
    color: (u8, u8, u8, u8),
) {
    if left >= right || top >= bottom || thickness == 0 || color.3 == 0 {
        return;
    }
    let thickness = thickness
        .min(((right - left) / 2).max(1))
        .min(((bottom - top) / 2).max(1));
    let dash_length = dash_length.max(1);
    let step = dash_length.saturating_add(gap_length.max(1));
    draw_dashed_horizontal(
        pixels,
        width,
        height,
        left,
        top,
        right - left,
        thickness,
        step,
        dash_length,
        color,
    );
    if bottom - top >= thickness.saturating_mul(2) {
        draw_dashed_horizontal(
            pixels,
            width,
            height,
            left,
            bottom - thickness,
            right - left,
            thickness,
            step,
            dash_length,
            color,
        );
    }
    let vertical_length = (bottom - top).saturating_sub(thickness.saturating_mul(2));
    if vertical_length > 0 {
        draw_dashed_vertical(
            pixels,
            width,
            height,
            left,
            top + thickness,
            vertical_length,
            thickness,
            step,
            dash_length,
            color,
        );
        if right - left >= thickness.saturating_mul(2) {
            draw_dashed_vertical(
                pixels,
                width,
                height,
                right - thickness,
                top + thickness,
                vertical_length,
                thickness,
                step,
                dash_length,
                color,
            );
        }
    }
}

fn draw_dashed_horizontal(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    length: usize,
    thickness: usize,
    step: usize,
    dash_length: usize,
    color: (u8, u8, u8, u8),
) {
    let mut offset = 0;
    while offset < length {
        let segment_length = dash_length.min(length - offset);
        fill_rect(
            pixels,
            width,
            height,
            x.saturating_add(offset),
            y,
            segment_length,
            thickness,
            color,
        );
        offset = offset.saturating_add(step);
    }
}

fn draw_dashed_vertical(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    length: usize,
    thickness: usize,
    step: usize,
    dash_length: usize,
    color: (u8, u8, u8, u8),
) {
    let mut offset = 0;
    while offset < length {
        let segment_length = dash_length.min(length - offset);
        fill_rect(
            pixels,
            width,
            height,
            x,
            y.saturating_add(offset),
            thickness,
            segment_length,
            color,
        );
        offset = offset.saturating_add(step);
    }
}

fn draw_context_menu(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    buffer_scale: f64,
    content_scale: f64,
    menu: &DesktopFileContextMenu,
) {
    if !buffer_scale.is_finite() || !content_scale.is_finite() {
        return;
    }
    let buffer_scale = buffer_scale.round().max(1.0) as usize;
    let content_scale = content_scale.round().max(1.0) as usize;
    let (menu_width, row_height) = menu.dimensions();
    let left = menu.x.saturating_mul(buffer_scale);
    let top = menu.y.saturating_mul(buffer_scale);
    let menu_width = menu_width.saturating_mul(buffer_scale);
    let row_height = row_height.saturating_mul(buffer_scale);
    let menu_height = row_height.saturating_mul(menu.row_count());

    fill_rect(
        pixels,
        width,
        height,
        left,
        top,
        menu_width,
        menu_height,
        (24, 27, 34, 238),
    );
    if let Some(row) = menu.hovered_row.filter(|row| *row < menu.row_count()) {
        fill_rect(
            pixels,
            width,
            height,
            left + content_scale,
            top + row * row_height,
            menu_width.saturating_sub(content_scale * 2),
            row_height,
            (72, 86, 108, 230),
        );
    }

    let border = (164, 174, 193, 255);
    fill_rect(
        pixels,
        width,
        height,
        left,
        top,
        menu_width,
        content_scale,
        border,
    );
    fill_rect(
        pixels,
        width,
        height,
        left,
        top + menu_height.saturating_sub(content_scale),
        menu_width,
        content_scale,
        border,
    );
    fill_rect(
        pixels,
        width,
        height,
        left,
        top,
        content_scale,
        menu_height,
        border,
    );
    fill_rect(
        pixels,
        width,
        height,
        left + menu_width.saturating_sub(content_scale),
        top,
        content_scale,
        menu_height,
        border,
    );

    for row in 0..menu.row_count() {
        let Some(label) = menu.label(row) else {
            continue;
        };
        let characters = label.chars().collect::<Vec<_>>();
        let cell_top = top + row * row_height;
        draw_label_line(
            pixels,
            width,
            height,
            left + content_scale * 2,
            cell_top,
            menu_width.saturating_sub(content_scale * 4),
            row_height,
            cell_top + (row_height.saturating_sub(content_scale * 5)) / 2,
            content_scale,
            &characters,
        );
    }
}

fn draw_label_line(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    cell_x: usize,
    cell_y: usize,
    cell_width: usize,
    cell_height: usize,
    y: usize,
    scale: usize,
    text: &[char],
) {
    let glyph_width = 3 * scale;
    let glyph_gap = scale;
    let text_width = text
        .len()
        .saturating_mul(glyph_width + glyph_gap)
        .saturating_sub(glyph_gap);
    let x = cell_x + cell_width.saturating_sub(text_width) / 2;
    for (index, character) in text.iter().enumerate() {
        let glyph_x = x + index * (glyph_width + glyph_gap);
        let rows = glyph_rows(*character);
        for (glyph_y, row_bits) in rows.iter().enumerate() {
            for glyph_column in 0..3 {
                if row_bits & (1 << (2 - glyph_column)) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = glyph_x + glyph_column * scale + dx;
                        let py = y + glyph_y * scale + dy;
                        if px < cell_x + cell_width
                            && py < cell_y + cell_height
                            && px < width
                            && py < height
                        {
                            if px + 1 < (cell_x + cell_width).min(width)
                                && py + 1 < (cell_y + cell_height).min(height)
                            {
                                blend_pixel(pixels, width, px + 1, py + 1, (0, 0, 0, 180));
                            }
                            blend_pixel(pixels, width, px, py, (255, 255, 255, 255));
                        }
                    }
                }
            }
        }
    }
}

fn display_characters(text: &str, max_chars: usize) -> Vec<char> {
    let mut characters = Vec::new();
    display_characters_into(text, max_chars, &mut characters);
    characters
}

fn display_characters_into(text: &str, max_chars: usize, characters: &mut Vec<char>) {
    characters.clear();
    characters.extend(
        text.chars()
            .flat_map(char::to_uppercase)
            .take(max_chars)
            .map(|character| {
                if character.is_ascii() || ('\u{0400}'..='\u{04FF}').contains(&character) {
                    character
                } else {
                    '?'
                }
            }),
    );
}

fn glyph_rows(character: char) -> [u8; 5] {
    match character {
        ' ' => [0, 0, 0, 0, 0],
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b101, 0b111, 0b111, 0b111, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        'А' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'Б' => [0b110, 0b100, 0b110, 0b101, 0b110],
        'В' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'Г' => [0b111, 0b100, 0b100, 0b100, 0b100],
        'Д' => [0b010, 0b010, 0b101, 0b111, 0b101],
        'Е' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'Ё' => [0b101, 0b111, 0b100, 0b110, 0b100],
        'Ж' => [0b101, 0b111, 0b010, 0b111, 0b101],
        'З' => [0b110, 0b001, 0b010, 0b001, 0b110],
        'И' => [0b101, 0b111, 0b111, 0b111, 0b101],
        'Й' => [0b010, 0b101, 0b111, 0b111, 0b101],
        'К' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'Л' => [0b001, 0b010, 0b010, 0b101, 0b101],
        'М' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'Н' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'О' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'П' => [0b111, 0b101, 0b101, 0b101, 0b101],
        'Р' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'С' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'Т' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'У' => [0b101, 0b101, 0b010, 0b010, 0b100],
        'Ф' => [0b010, 0b111, 0b101, 0b111, 0b010],
        'Х' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Ц' => [0b101, 0b101, 0b101, 0b111, 0b001],
        'Ч' => [0b101, 0b101, 0b111, 0b001, 0b001],
        'Ш' => [0b101, 0b101, 0b111, 0b111, 0b111],
        'Щ' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'Ъ' => [0b110, 0b100, 0b110, 0b101, 0b110],
        'Ы' => [0b101, 0b101, 0b110, 0b101, 0b110],
        'Ь' => [0b100, 0b100, 0b110, 0b101, 0b110],
        'Э' => [0b011, 0b100, 0b110, 0b100, 0b011],
        'Ю' => [0b101, 0b111, 0b101, 0b111, 0b101],
        'Я' => [0b011, 0b101, 0b011, 0b101, 0b101],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b110, 0b001, 0b010, 0b100, 0b111],
        '3' => [0b110, 0b001, 0b010, 0b001, 0b110],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b110, 0b001, 0b110],
        '6' => [0b011, 0b100, 0b110, 0b101, 0b010],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b010, 0b101, 0b010, 0b101, 0b010],
        '9' => [0b010, 0b101, 0b011, 0b001, 0b110],
        '.' => [0, 0, 0, 0, 0b010],
        '_' => [0, 0, 0, 0, 0b111],
        '-' => [0, 0, 0b111, 0, 0],
        _ => [0b111, 0b001, 0b010, 0, 0b010],
    }
}

fn draw_cell_highlight(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    slot: usize,
    scale: f64,
    appearance: GridAppearance,
) {
    let column = slot % GRID_COLUMNS;
    let row = slot / GRID_COLUMNS;
    let x0 = width * column / GRID_COLUMNS;
    let x1 = width * (column + 1) / GRID_COLUMNS;
    let y0 = height * row / GRID_ROWS;
    let y1 = height * (row + 1) / GRID_ROWS;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    draw_dashed_rect_border(
        pixels,
        width,
        height,
        x0,
        y0,
        x1,
        y1,
        scaled_rectangle_size(appearance.rectangle_border_thickness, scale),
        scaled_rectangle_size(appearance.rectangle_dash_length, scale),
        scaled_rectangle_size(appearance.rectangle_dash_gap, scale),
        (
            appearance.drop_border_color.0,
            appearance.drop_border_color.1,
            appearance.drop_border_color.2,
            appearance.drop_border_alpha,
        ),
    );
}

fn translated_slot(slot: usize, anchor_slot: usize, target_slot: usize) -> Option<usize> {
    if slot >= GRID_CAPACITY || anchor_slot >= GRID_CAPACITY || target_slot >= GRID_CAPACITY {
        return None;
    }

    let delta_column =
        target_slot as isize % GRID_COLUMNS as isize - anchor_slot as isize % GRID_COLUMNS as isize;
    let delta_row =
        target_slot as isize / GRID_COLUMNS as isize - anchor_slot as isize / GRID_COLUMNS as isize;
    let destination_column = slot as isize % GRID_COLUMNS as isize + delta_column;
    let destination_row = slot as isize / GRID_COLUMNS as isize + delta_row;
    if !(0..GRID_COLUMNS as isize).contains(&destination_column)
        || !(0..GRID_ROWS as isize).contains(&destination_row)
    {
        return None;
    }

    Some(destination_row as usize * GRID_COLUMNS + destination_column as usize)
}

/// Render and attach the transparent grid when its content, scale, or color changes.
///
/// The dimensions are specified in logical pixels; the shared-memory buffer is
/// scaled for the output and remains owned by this output's grid surface.
pub fn draw_screen_grid(
    dock: &mut DockInstance,
    pool: &mut SlotPool,
    config: &DockConfig,
    files: &DesktopFileGrid,
    output_size: (i32, i32),
    compositor: &CompositorState,
    qh: &QueueHandle<AppState>,
) {
    let Some(grid) = dock.screen_grid_surface.as_mut() else {
        return;
    };
    let (logical_width, logical_height) = output_dimensions(output_size);
    let output_resized = (grid.width, grid.height) != (logical_width, logical_height);
    if output_resized {
        configure_input_region(
            grid.surface.wl_surface(),
            compositor,
            qh,
            logical_width,
            logical_height,
        );
        grid.surface.wl_surface().commit();
        grid.width = logical_width;
        grid.height = logical_height;
        grid.cached_phys_width = 0;
        grid.cached_phys_height = 0;
        grid.cached_color = None;
    }
    let scale = dock.scale_factor.max(0.25);
    let buffer_scale = scale.round().max(1.0) as u32;
    let physical_width = (grid.width as f64 * buffer_scale as f64).round().max(1.0) as i32;
    let physical_height = (grid.height as f64 * buffer_scale as f64).round().max(1.0) as i32;
    let appearance = GridAppearance::from_config(config);
    let cache_style = [
        appearance.lines_enabled as u32,
        appearance.line_alpha as u32,
        appearance.icon_size as u32,
        color_cache_key(appearance.selection_border_color),
        appearance.selection_border_alpha as u32,
        color_cache_key(appearance.drop_border_color),
        appearance.drop_border_alpha as u32,
        appearance.rectangle_border_thickness as u32,
        appearance.rectangle_dash_length as u32,
        appearance.rectangle_dash_gap as u32,
        color_cache_key(appearance.selection_fill_color),
        appearance.selection_fill_alpha as u32,
    ];

    if grid.current_buffer.is_some()
        && grid.cached_phys_width == physical_width
        && grid.cached_phys_height == physical_height
        && grid.cached_color == Some(appearance.line_color)
        && grid.cached_style == Some(cache_style)
        && grid.cached_revision == files.revision
    {
        return;
    }
    let _ = attach_grid_buffer(
        grid,
        pool,
        physical_width,
        physical_height,
        buffer_scale,
        appearance,
        &files.items,
        GridInteraction {
            selected_paths: Some(&files.selected_paths),
            drag: files.pressed.as_ref(),
            selection: files.selection.as_ref(),
            context_menu: files.context_menu.as_ref(),
            rename: files.rename.as_ref(),
            creation: files.creation.as_ref(),
        },
        cache_style,
        files.revision,
    );
}

fn attach_grid_buffer(
    grid: &mut crate::types::ScreenGridSurface,
    pool: &mut SlotPool,
    physical_width: i32,
    physical_height: i32,
    buffer_scale: u32,
    appearance: GridAppearance,
    files: &[DesktopFile],
    interaction: GridInteraction<'_>,
    cache_style: [u32; 12],
    revision: u64,
) -> bool {
    let Ok(width) = usize::try_from(physical_width) else {
        return false;
    };
    let Ok(height) = usize::try_from(physical_height) else {
        return false;
    };
    let Some(pixel_len) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    let Some(stride) = physical_width.checked_mul(4) else {
        return false;
    };
    let Ok((buffer, canvas)) = pool.create_buffer(
        physical_width,
        physical_height,
        stride,
        wayland_client::protocol::wl_shm::Format::Argb8888,
    ) else {
        return false;
    };
    if canvas.len() < pixel_len {
        return false;
    }
    render_grid_pixels_with_appearance(
        &mut canvas[..pixel_len],
        width,
        height,
        buffer_scale as f64,
        appearance,
        files,
        interaction,
    );

    let _ = grid.surface.set_buffer_scale(buffer_scale);
    if buffer.attach_to(grid.surface.wl_surface()).is_err() {
        return false;
    }
    grid.surface
        .wl_surface()
        .damage_buffer(0, 0, physical_width, physical_height);
    grid.surface.wl_surface().commit();
    grid.cached_phys_width = physical_width;
    grid.cached_phys_height = physical_height;
    grid.cached_color = Some(appearance.line_color);
    grid.cached_style = Some(cache_style);
    grid.cached_revision = revision;
    grid.current_buffer = Some(buffer);
    true
}

#[cfg(test)]
mod tests {
    use super::{
        file_cell_layout, file_cell_layout_with_icon_size, fill_rect, grid_content_scale,
        output_dimensions, render_grid_pixels, render_grid_pixels_with_appearance, GridAppearance,
        GridInteraction, GRID_CAPACITY, GRID_COLUMNS, GRID_HEIGHT, GRID_ROWS, GRID_WIDTH,
    };
    use crate::app::desktop_files::{
        DesktopFile, DesktopFileContextMenu, DesktopFileCreation, DesktopFileCreationKind,
        DesktopFileDrag, DesktopFileIcon, DesktopFileMenuTarget, DesktopFileRename,
        DesktopFileSelection,
    };
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn grid_uses_the_requested_dimensions_and_cell_count() {
        assert_eq!((GRID_WIDTH, GRID_HEIGHT), (480, 270));
        assert_eq!((GRID_COLUMNS, GRID_ROWS), (20, 13));
        assert_eq!(GRID_COLUMNS * GRID_ROWS, 260);
    }

    #[test]
    fn grid_uses_the_entire_output_as_its_surface() {
        assert_eq!(output_dimensions((1920, 1080)), (1920, 1080));
        assert_eq!(output_dimensions((320, 240)), (320, 240));
        assert_eq!(output_dimensions((0, -1)), (1, 1));
    }

    #[test]
    fn desktop_content_scales_up_with_the_full_screen_canvas() {
        assert_eq!(grid_content_scale(480, 270, 1.0), 1.0);
        assert_eq!(grid_content_scale(1920, 1080, 1.0), 4.0);
        assert_eq!(grid_content_scale(3840, 2160, 2.0), 8.0);
        assert_eq!(grid_content_scale(3440, 1080, 1.0), 4.0);
    }

    #[test]
    fn desktop_grid_uses_larger_icons_and_compact_labels() {
        let full_hd_cell = file_cell_layout(96, 83, 4);
        assert_eq!(full_hd_cell.icon_size, 48);
        assert_eq!(full_hd_cell.label_scale, 2);

        let reference_cell = file_cell_layout(24, 20, 1);
        assert_eq!(reference_cell.icon_size, 8);
        assert_eq!(reference_cell.label_scale, 1);

        let configured_cell = file_cell_layout_with_icon_size(40, 40, 1, 16);
        assert_eq!(configured_cell.icon_size, 16);
    }

    #[test]
    fn russian_cyrillic_letters_have_their_own_bitmap_glyphs() {
        let replacement = super::glyph_rows('?');

        for character in "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ".chars()
        {
            assert_ne!(
                super::glyph_rows(character),
                replacement,
                "Cyrillic character {character} must not render as a question mark"
            );
        }
    }

    #[test]
    fn russian_lowercase_text_is_uppercased_without_replacement() {
        assert_eq!(
            super::display_characters("Привет ёж", 20),
            "ПРИВЕТ ЁЖ".chars().collect::<Vec<_>>()
        );
    }

    #[test]
    fn filename_character_buffer_is_reused_without_stale_text() {
        let mut characters = Vec::new();
        super::display_characters_into("Привет ёж", 20, &mut characters);
        assert_eq!(characters, "ПРИВЕТ ЁЖ".chars().collect::<Vec<_>>());

        super::display_characters_into("x", 20, &mut characters);
        assert_eq!(characters, ['X']);
    }

    #[test]
    fn grid_lines_are_disabled_by_default() {
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[],
            GridInteraction::default(),
        );

        let line = (10 * GRID_WIDTH as usize + 24) * 4;
        let cell = (10 * GRID_WIDTH as usize + 10) * 4;
        assert_eq!(&pixels[line..line + 4], &[0, 0, 0, 0]);
        assert_eq!(&pixels[cell..cell + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn rectangle_fill_fast_path_preserves_alpha_blending_and_clipping() {
        let mut pixels = vec![0; 3 * 2 * 4];
        pixels[4..8].copy_from_slice(&[10, 20, 30, 128]);

        fill_rect(&mut pixels, 3, 2, 1, 0, 5, 3, (100, 150, 200, 64));

        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        assert_eq!(&pixels[4..8], &[58, 53, 48, 160]);
        assert_eq!(&pixels[8..12], &[50, 38, 25, 64]);
        assert_eq!(&pixels[12..16], &[0, 0, 0, 0]);
        assert_eq!(&pixels[16..20], &[50, 38, 25, 64]);
        assert_eq!(&pixels[20..24], &[50, 38, 25, 64]);
    }

    #[test]
    fn configured_grid_lines_use_the_desktop_grid_color_and_opacity() {
        let config = crate::config::DockConfig {
            desktop_grid_lines_enabled: true,
            desktop_grid_line_color: "#FF0000".to_owned(),
            desktop_grid_line_alpha: 64,
            desktop_grid_icon_size: 20,
            ..crate::config::DockConfig::default()
        };
        let appearance = GridAppearance::from_config(&config);
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels_with_appearance(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            appearance,
            &[],
            GridInteraction::default(),
        );

        let line = (10 * GRID_WIDTH as usize + 24) * 4;
        assert_eq!(&pixels[line..line + 4], &[0, 0, 64, 64]);
        assert_eq!(appearance.icon_size, 20);
    }

    #[test]
    fn configured_marquee_rectangle_uses_its_border_and_fill_style() {
        let config = crate::config::DockConfig {
            desktop_grid_selection_border_color: "#123456".to_owned(),
            desktop_grid_selection_border_alpha: 128,
            desktop_grid_rectangle_border_thickness: 2,
            desktop_grid_rectangle_dash_length: 3,
            desktop_grid_rectangle_dash_gap: 2,
            desktop_grid_selection_fill_color: "#ABCDEF".to_owned(),
            desktop_grid_selection_fill_alpha: 0,
            ..crate::config::DockConfig::default()
        };
        let selection = DesktopFileSelection {
            start_x: 80.0,
            start_y: 45.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: true,
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels_with_appearance(
            &mut pixels,
            width,
            height,
            1.0,
            GridAppearance::from_config(&config),
            &[],
            GridInteraction {
                selection: Some(&selection),
                ..GridInteraction::default()
            },
        );

        let border_pixel = (10 * width + 10) * 4;
        let dash_gap_pixel = (10 * width + 13) * 4 + 3;
        assert_eq!(&pixels[border_pixel..border_pixel + 4], &[43, 26, 9, 128]);
        assert_eq!(pixels[dash_gap_pixel], 0);
    }

    #[test]
    fn marquee_drag_hides_grid_lines_but_keeps_selection_rectangle() {
        let config = crate::config::DockConfig {
            desktop_grid_lines_enabled: true,
            desktop_grid_line_alpha: 64,
            ..crate::config::DockConfig::default()
        };
        let selection = DesktopFileSelection {
            start_x: 80.0,
            start_y: 45.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: true,
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels_with_appearance(
            &mut pixels,
            width,
            height,
            1.0,
            GridAppearance::from_config(&config),
            &[],
            GridInteraction {
                selection: Some(&selection),
                ..GridInteraction::default()
            },
        );

        let grid_line_outside_rectangle = (60 * width + 24) * 4 + 3;
        let rectangle_border_dash = (25 * width + 10) * 4 + 3;
        assert_eq!(pixels[grid_line_outside_rectangle], 0);
        assert!(pixels[rectangle_border_dash] >= 220);
    }

    #[test]
    fn marquee_rectangle_border_has_configurable_dash_gaps() {
        let selection = DesktopFileSelection {
            start_x: 80.0,
            start_y: 45.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: true,
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels(
            &mut pixels,
            width,
            height,
            1.0,
            (0, 255, 0),
            &[],
            GridInteraction {
                selection: Some(&selection),
                ..GridInteraction::default()
            },
        );

        let top_border_dash_gap = (10 * width + 17) * 4 + 3;
        assert_eq!(pixels[top_border_dash_gap], 48);
    }

    #[test]
    fn file_drag_hides_grid_lines_but_keeps_drop_target_rectangle() {
        let config = crate::config::DockConfig {
            desktop_grid_lines_enabled: true,
            desktop_grid_line_alpha: 64,
            ..crate::config::DockConfig::default()
        };
        let drag = DesktopFileDrag {
            path: PathBuf::from("/home/user/Desktop/notes.txt"),
            paths: vec![PathBuf::from("/home/user/Desktop/notes.txt")],
            source_slot: 0,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 130.0,
            cursor_y: 10.0,
            dragging: true,
            target_slot: Some(5),
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels_with_appearance(
            &mut pixels,
            width,
            height,
            1.0,
            GridAppearance::from_config(&config),
            &[],
            GridInteraction {
                drag: Some(&drag),
                ..GridInteraction::default()
            },
        );

        let grid_line = (10 * width + 24) * 4 + 3;
        let target_border = (5 * width + 120) * 4 + 3;
        let target_dash_gap = 127 * 4 + 3;
        let target_vertical_extension = (40 * width + 120) * 4 + 3;
        let target_horizontal_extension = 10 * 4 + 3;
        assert_eq!(pixels[grid_line], 0);
        assert_eq!(pixels[target_border], 150);
        assert_eq!(pixels[target_dash_gap], 0);
        assert_eq!(pixels[target_vertical_extension], 0);
        assert_eq!(pixels[target_horizontal_extension], 0);
    }

    #[test]
    fn group_drag_draws_a_bounded_rectangle_for_each_selected_destination() {
        let first = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/first.txt"),
            display_name: String::new(),
            slot: 2,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let second = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/second.txt"),
            display_name: String::new(),
            slot: 22,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let drag = DesktopFileDrag {
            path: first.path.clone(),
            paths: vec![first.path.clone(), second.path.clone()],
            source_slot: 2,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 400.0,
            cursor_y: 250.0,
            dragging: true,
            target_slot: Some(5),
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels(
            &mut pixels,
            width,
            height,
            1.0,
            (0, 255, 0),
            &[first, second],
            GridInteraction {
                drag: Some(&drag),
                ..GridInteraction::default()
            },
        );

        let first_old_border = 49 * 4 + 3;
        let second_old_border = (20 * width + 49) * 4 + 3;
        let first_destination_border = 121 * 4 + 3;
        let second_destination_border = (20 * width + 121) * 4 + 3;
        assert_eq!(pixels[first_old_border], 0);
        assert_eq!(pixels[second_old_border], 0);
        assert_eq!(pixels[first_destination_border], 150);
        assert_eq!(pixels[second_destination_border], 150);
    }

    #[test]
    fn group_drag_does_not_preview_partial_out_of_bounds_destinations() {
        let first = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/first.txt"),
            display_name: String::new(),
            slot: 18,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let second = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/second.txt"),
            display_name: String::new(),
            slot: 19,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let drag = DesktopFileDrag {
            path: first.path.clone(),
            paths: vec![first.path.clone(), second.path.clone()],
            source_slot: 18,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 400.0,
            cursor_y: 250.0,
            dragging: true,
            target_slot: Some(19),
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut pixels = vec![0; width * height * 4];
        render_grid_pixels(
            &mut pixels,
            width,
            height,
            1.0,
            (0, 255, 0),
            &[first, second],
            GridInteraction {
                drag: Some(&drag),
                ..GridInteraction::default()
            },
        );

        let first_source_border = 433 * 4 + 3;
        let second_source_border = 457 * 4 + 3;
        assert_eq!(pixels[first_source_border], 0);
        assert_eq!(pixels[second_source_border], 0);
    }

    #[test]
    fn file_icon_and_last_cell_render_inside_surface() {
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        let file = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/notes.txt"),
            display_name: "notes.txt".to_string(),
            slot: GRID_CAPACITY - 1,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[file],
            GridInteraction::default(),
        );
        assert!(pixels.iter().any(|pixel| *pixel != 0));
    }

    #[test]
    fn dragged_file_thumbnail_tracks_the_latest_cursor_position() {
        let file = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/notes.txt"),
            display_name: "notes.txt".to_string(),
            slot: 0,
            icon: Some(DesktopFileIcon {
                rgba: Arc::from(vec![220, 80, 40, 255].repeat(16 * 16)),
                size: 16,
            }),
            fallback_color: (100, 154, 207),
        };
        let mut drag = DesktopFileDrag {
            path: file.path.clone(),
            paths: vec![file.path.clone()],
            source_slot: file.slot,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 115.0,
            cursor_y: 113.0,
            dragging: true,
            target_slot: Some(2),
        };
        let width = GRID_WIDTH as usize;
        let height = GRID_HEIGHT as usize;
        let mut first_frame = vec![0; width * height * 4];
        render_grid_pixels(
            &mut first_frame,
            width,
            height,
            1.0,
            (0, 255, 0),
            std::slice::from_ref(&file),
            GridInteraction {
                drag: Some(&drag),
                ..GridInteraction::default()
            },
        );
        let first_cursor_pixel = (113 * width + 115) * 4 + 3;
        assert!(first_frame[first_cursor_pixel] > 0);

        drag.cursor_x = 330.0;
        drag.cursor_y = 132.0;
        let mut second_frame = vec![0; width * height * 4];
        render_grid_pixels(
            &mut second_frame,
            width,
            height,
            1.0,
            (0, 255, 0),
            std::slice::from_ref(&file),
            GridInteraction {
                drag: Some(&drag),
                ..GridInteraction::default()
            },
        );
        let first_cursor_pixel = (113 * width + 115) * 4 + 3;
        let second_cursor_pixel = (132 * width + 330) * 4 + 3;
        assert_eq!(second_frame[first_cursor_pixel], 0);
        assert!(second_frame[second_cursor_pixel] > 0);
    }

    #[test]
    fn file_context_menu_is_rendered_over_the_grid_content() {
        let menu = DesktopFileContextMenu {
            target: DesktopFileMenuTarget::File(PathBuf::from("/home/user/Desktop/notes.txt")),
            x: 20,
            y: 30,
            width: 128,
            row_height: 18,
            hovered_row: Some(0),
            pressed_row: None,
            anchor_slot: None,
        };
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[],
            GridInteraction {
                context_menu: Some(&menu),
                ..GridInteraction::default()
            },
        );

        let menu_pixel = (30 * GRID_WIDTH as usize + 20) * 4 + 3;
        assert!(pixels[menu_pixel] > 0);
        assert!(pixels.iter().any(|alpha| *alpha > 0));
    }

    #[test]
    fn rename_editor_replaces_the_label_with_an_inline_text_entry() {
        let file = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/notes.txt"),
            display_name: "A".to_string(),
            slot: 0,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let rename = DesktopFileRename {
            path: file.path.clone(),
            name: "B".to_string(),
            replace_on_input: false,
            error: None,
        };
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[file],
            GridInteraction {
                rename: Some(&rename),
                ..GridInteraction::default()
            },
        );

        let typed_name_pixel = (11 * GRID_WIDTH as usize + 11) * 4 + 2;
        let cursor_pixel = (11 * GRID_WIDTH as usize + 14) * 4 + 2;
        let entry_line_pixel = (19 * GRID_WIDTH as usize + 2) * 4;
        let outside_entry_pixel = (19 * GRID_WIDTH as usize + 30) * 4 + 3;
        let old_center_overlay_pixel = (136 * GRID_WIDTH as usize + 220) * 4 + 3;
        assert_eq!(pixels[typed_name_pixel], 255);
        assert_eq!(pixels[cursor_pixel], 255);
        assert_eq!(
            &pixels[entry_line_pixel..entry_line_pixel + 4],
            &[255, 177, 105, 255]
        );
        assert_eq!(pixels[outside_entry_pixel], 0);
        assert_eq!(pixels[old_center_overlay_pixel], 0);
    }

    #[test]
    fn new_item_prompt_is_rendered_in_the_selected_empty_cell() {
        let creation = DesktopFileCreation {
            directory: PathBuf::from("/home/user/Desktop"),
            kind: DesktopFileCreationKind::File,
            slot: 1,
            value: String::new(),
            error: None,
        };
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[],
            GridInteraction {
                creation: Some(&creation),
                ..GridInteraction::default()
            },
        );

        let first_cell_has_content = (0..20)
            .flat_map(|y| (24..48).map(move |x| (y * GRID_WIDTH as usize + x) * 4 + 3))
            .any(|alpha| pixels[alpha] > 0);
        let neighboring_cell_is_clear = (0..20)
            .flat_map(|y| (48..72).map(move |x| (y * GRID_WIDTH as usize + x) * 4 + 3))
            .all(|alpha| pixels[alpha] == 0);
        assert!(first_cell_has_content);
        assert!(neighboring_cell_is_clear);
    }

    #[test]
    fn selection_rectangle_is_visible_until_release_and_clipped_to_canvas() {
        let selection = DesktopFileSelection {
            start_x: 80.0,
            start_y: 45.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: true,
        };
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[],
            GridInteraction {
                selection: Some(&selection),
                ..GridInteraction::default()
            },
        );

        let interior = (30 * GRID_WIDTH as usize + 30) * 4 + 3;
        let border_dash = (25 * GRID_WIDTH as usize + 10) * 4 + 3;
        let outside = (50 * GRID_WIDTH as usize + 90) * 4 + 3;
        assert_eq!(pixels[interior], 48);
        assert!(pixels[border_dash] >= 220);
        assert_eq!(pixels[outside], 0);
    }

    #[test]
    fn selected_file_stays_highlighted_after_the_marquee_is_released() {
        let file = DesktopFile {
            path: PathBuf::from("/home/user/Desktop/notes.txt"),
            display_name: String::new(),
            slot: 0,
            icon: None,
            fallback_color: (100, 154, 207),
        };
        let selected_paths = HashSet::from([file.path.clone()]);
        let mut pixels = vec![0; GRID_WIDTH as usize * GRID_HEIGHT as usize * 4];
        render_grid_pixels(
            &mut pixels,
            GRID_WIDTH as usize,
            GRID_HEIGHT as usize,
            1.0,
            (0, 255, 0),
            &[file],
            GridInteraction {
                selected_paths: Some(&selected_paths),
                ..GridInteraction::default()
            },
        );

        let selected_cell_pixel = (18 * GRID_WIDTH as usize + 2) * 4 + 3;
        assert_eq!(pixels[selected_cell_pixel], 72);
    }
}
