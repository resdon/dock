//! Date/time block widget.
//!
//! Renders a configurable block displaying time, weekday, and date/year via wgpu GPU.

use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Proxy;

use crate::config::DockConfig;
use crate::types::{DateTimeRenderKey, DockInstance};
use std::sync::{Mutex, OnceLock};
use wgpu_api::Renderer as WgpuRenderer;

use super::draw::RenderResources;

#[derive(Clone, Default)]
struct CachedDateTime {
    minute_key: Option<(i32, i32, i32, i32, i32)>,
    day_key: Option<(i32, i32, i32)>,
    time: String,
    weekday: String,
    date: String,
    year: String,
}

static DATE_TIME_CACHE: Mutex<CachedDateTime> = Mutex::new(CachedDateTime {
    minute_key: None,
    day_key: None,
    time: String::new(),
    weekday: String::new(),
    date: String::new(),
    year: String::new(),
});

const DEFAULT_ALIGNED_TIME_BASELINE: f32 = 108.0 - 60.0 + (60.0 + 48.0) / 2.0;
const DEFAULT_DATE_TIME_BASELINE: f32 = DEFAULT_ALIGNED_TIME_BASELINE;
const DATE_TIME_FONT_FAMILY: &str = "Noto Serif";
const DATE_TIME_FONT_FILE: &str = "font.ttf";
const DATE_DETAILS_LEFT_SHIFT: f32 = 12.0;
static DATE_TIME_FONT_DATA: OnceLock<Option<Vec<u8>>> = OnceLock::new();
/// Conservative glyph-width estimates used only to choose a safe initial text size.
const TIME_GLYPH_WIDTH_EM: f32 = 0.65;
const DETAILS_GLYPH_WIDTH_EM: f32 = 0.70;

fn date_time_font_data() -> Option<&'static [u8]> {
    DATE_TIME_FONT_DATA
        .get_or_init(|| {
            let font_path = crate::find_dock_data_file(format!("fonts/{DATE_TIME_FONT_FILE}"))?;
            std::fs::read(font_path).ok()
        })
        .as_deref()
}

fn register_date_time_fonts(renderer: &mut WgpuRenderer) {
    super::popup_font::register(renderer);
    if let Some(font_data) = date_time_font_data() {
        renderer.register_font_data(DATE_TIME_FONT_FAMILY, font_data);
    }
}

fn date_time_text_command(
    content: String,
    position: wgpu_api::Point,
    font_size: f32,
    color: wgpu_api::Color,
    font_family: Option<&str>,
    max_width: f32,
    align: f32,
) -> wgpu_api::DrawCommand {
    super::popup_font::text_command_with_max_width(
        position,
        content,
        font_size,
        color,
        align,
        font_family,
        max_width,
    )
}

fn date_time_single_line_text_command(
    content: String,
    position: wgpu_api::Point,
    font_size: f32,
    color: wgpu_api::Color,
    font_family: Option<&str>,
    align: f32,
) -> wgpu_api::DrawCommand {
    super::popup_font::text_command(position, content, font_size, color, align, font_family)
}

fn date_time_background_command(
    width: i32,
    height: i32,
    color: &str,
    alpha: f32,
) -> Option<wgpu_api::DrawCommand> {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if alpha == 0.0 {
        return None;
    }

    let (r, g, b) = DockConfig::parse_hex_color(color);
    Some(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(0.0, 0.0, width.max(0) as f32, height.max(0) as f32),
        color: wgpu_api::Color::rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, alpha),
        radius: 0.0,
        stroke: None,
        stroke_width: 0.0,
    })
}

fn format_from_tm(local: &libc::tm, fmt: &[u8], buf_len: usize) -> String {
    let mut buf = vec![0i8; buf_len];
    let n = unsafe { libc::strftime(buf.as_mut_ptr(), buf.len(), fmt.as_ptr() as *const _, local) };
    if n == 0 {
        return String::new();
    }
    let bytes = &buf[..n as usize];
    let bytes_u8: &[u8] =
        unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u8, bytes.len()) };
    String::from_utf8_lossy(bytes_u8).trim().to_owned()
}

fn current_local_tm() -> Option<libc::tm> {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    if now == libc::time_t::MAX {
        return None;
    }
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut local) }.is_null() {
        None
    } else {
        Some(local)
    }
}

fn date_time_render_key(local: Option<libc::tm>, config: &DockConfig) -> Option<DateTimeRenderKey> {
    local.map(|local| DateTimeRenderKey {
        year: local.tm_year,
        month: local.tm_mon,
        day: local.tm_mday,
        hour: local.tm_hour,
        minute: local.tm_min,
        account_enabled: config.date_time_block_account_enabled,
        account_on_right: config.anchor == crate::config::DockAnchor::Right,
        account_font_size: config.date_time_block_account_font_size,
        account_offset_x: config.date_time_block_account_offset_x,
        account_offset_y: config.date_time_block_account_position_offset_y_for_anchor(),
        time_offset_x: config.date_time_block_time_offset_x,
        time_offset_y: config.date_time_block_time_position_offset_y_for_anchor(),
        date_offset_x: config.date_time_block_date_position_offset_x_for_anchor(),
        date_offset_y: config.date_time_block_date_position_offset_y_for_anchor(),
    })
}

fn format_clock_time(local: &libc::tm) -> String {
    let hour = local.tm_hour.rem_euclid(24);
    let hour_12 = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{hour_12:02}:{:02} {meridiem}", local.tm_min)
}

fn cached_date_time_strings() -> (String, String, String, String) {
    let Some(local) = current_local_tm() else {
        return (String::new(), String::new(), String::new(), String::new());
    };
    let minute_key = (
        local.tm_year,
        local.tm_mon,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
    );
    let day_key = (local.tm_year, local.tm_mon, local.tm_mday);
    let mut cache = DATE_TIME_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.minute_key != Some(minute_key) {
        cache.time = format_clock_time(&local);
        cache.minute_key = Some(minute_key);
    }
    if cache.day_key != Some(day_key) {
        cache.weekday = format_from_tm(&local, b"%A\0", 32);
        let day_month = format_from_tm(&local, b"%e %B\0", 32);
        let year = format_from_tm(&local, b"%y\0", 16);
        cache.date = if day_month.is_empty() || year.is_empty() {
            String::new()
        } else {
            day_month
        };
        cache.year = if cache.date.is_empty() {
            String::new()
        } else {
            format!("'{year}")
        };
        cache.day_key = Some(day_key);
    }
    (
        cache.time.clone(),
        cache.weekday.clone(),
        cache.date.clone(),
        cache.year.clone(),
    )
}

fn fit_text_font_size(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    column_padding: u32,
) -> f32 {
    let available_width = date_time_column_text_width(block_width, column_padding);
    let estimated_char_width = text.chars().count().max(1) as f32 * DETAILS_GLYPH_WIDTH_EM;
    preferred_size
        .min(available_width / estimated_char_width)
        .max(4.0)
}

fn fit_single_line_font_size(
    renderer: &mut WgpuRenderer,
    text: &str,
    preferred_size: f32,
    block_width: f32,
    column_padding: u32,
    font_family: Option<&str>,
) -> f32 {
    let max_width = date_time_column_text_width(block_width, column_padding);
    let font_size = fit_text_font_size(text, preferred_size, block_width, column_padding);

    reduce_font_size_until_single_line(font_size, |size| {
        renderer.measure_text_line_count(text, size, font_family, max_width)
    })
}

fn fit_single_line_time_font_size(
    renderer: &mut WgpuRenderer,
    text: &str,
    preferred_size: f32,
    block_width: f32,
    block_height: f32,
    column_padding: u32,
    font_family: Option<&str>,
) -> f32 {
    let max_width = date_time_column_text_width(block_width, column_padding);
    let font_size = fit_time_font_size(
        text,
        preferred_size,
        block_width,
        block_height,
        column_padding,
    );

    reduce_font_size_until_single_line(font_size, |size| {
        renderer.measure_text_line_count(text, size, font_family, max_width)
    })
}

fn reduce_font_size_until_single_line(
    mut font_size: f32,
    mut measure_line_count: impl FnMut(f32) -> Option<usize>,
) -> f32 {
    while font_size > 4.0 && measure_line_count(font_size).is_some_and(|line_count| line_count > 1)
    {
        font_size = (font_size - 0.5).max(4.0);
    }

    font_size
}

fn fit_row_font_size(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    row_gap: f32,
    column_padding: u32,
) -> f32 {
    fit_text_font_size(text, preferred_size, block_width, column_padding)
        .min((row_gap.max(0.0) / 1.2).max(4.0))
}

fn fit_time_font_size(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    block_height: f32,
    column_padding: u32,
) -> f32 {
    let available_width = date_time_column_text_width(block_width, column_padding);
    let estimated_char_width = text.chars().count().max(1) as f32 * TIME_GLYPH_WIDTH_EM;
    preferred_size
        .min(available_width / estimated_char_width)
        .min((block_height.max(0.0) / 1.8).max(4.0))
}

fn date_time_column_text_width(column_width: f32, column_padding: u32) -> f32 {
    (column_width - column_padding as f32).max(1.0)
}

fn dock_icon_bottom_baseline(block_height: f32, dock_height: f32, icon_size: f32) -> f32 {
    let dock_icon_bottom = (dock_height + icon_size) / 2.0;
    block_height - dock_height + dock_icon_bottom
}

fn top_dock_clock_baseline(font_size: f32) -> f32 {
    font_size.max(4.0)
}

fn aligned_date_baselines(
    time_baseline: f32,
    configured_date_y: u32,
    configured_weekday_y: u32,
) -> (f32, f32) {
    let date_baseline = time_baseline + configured_date_y as f32 - DEFAULT_DATE_TIME_BASELINE;
    let weekday_baseline = time_baseline + configured_weekday_y as f32 - DEFAULT_DATE_TIME_BASELINE;
    (weekday_baseline, date_baseline)
}

fn vertical_date_row_baselines(date_font_size: f32) -> (f32, f32) {
    let row_size = date_font_size.max(4.0);
    let date_baseline = row_size * 1.2;
    let weekday_baseline = date_baseline + row_size * 1.2;
    (weekday_baseline, date_baseline)
}

fn fit_time_baseline(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    configured_y: f32,
    block_height: f32,
    column_padding: u32,
) -> (f32, f32) {
    let font_size = fit_time_font_size(
        text,
        preferred_size,
        block_width,
        block_height,
        column_padding,
    );
    let baseline_y = configured_y.clamp(font_size, block_height.max(font_size));
    (font_size, baseline_y)
}

fn fit_time_baseline_with_post_clamp_offset(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    configured_y: f32,
    block_height: f32,
    column_padding: u32,
    post_clamp_offset_y: f32,
) -> (f32, f32) {
    let (font_size, baseline_y) = fit_time_baseline(
        text,
        preferred_size,
        block_width,
        configured_y,
        block_height,
        column_padding,
    );
    (
        font_size,
        (baseline_y + post_clamp_offset_y).clamp(font_size, block_height.max(font_size)),
    )
}

fn date_time_column_layout(block_width: f32, time_column_ratio: f32) -> (f32, f32, f32, f32) {
    let block_width = block_width.max(1.0);
    let time_column_ratio = if time_column_ratio.is_finite() {
        time_column_ratio.clamp(0.2, 0.8)
    } else {
        0.5
    };
    let time_column_width = block_width * time_column_ratio;
    let details_column_width = block_width - time_column_width;
    (
        time_column_width / 2.0,
        time_column_width,
        time_column_width + details_column_width / 2.0,
        details_column_width,
    )
}

fn date_time_details_column_layout(block_width: f32, time_column_ratio: f32) -> (f32, f32) {
    let (_, _, details_center_x, details_column_width) =
        date_time_column_layout(block_width, time_column_ratio);
    (
        details_center_x - DATE_DETAILS_LEFT_SHIFT,
        details_column_width,
    )
}

fn date_time_column_text_anchors(
    block_width: f32,
    time_column_ratio: f32,
    column_padding: u32,
    anchor: &crate::config::DockAnchor,
) -> (f32, f32, f32, f32) {
    let (_, time_width, _, _) = date_time_column_layout(block_width, time_column_ratio);
    let padding = column_padding as f32 * 0.5;
    match anchor {
        crate::config::DockAnchor::Left => (padding, 0.0, time_width + padding, 0.0),
        crate::config::DockAnchor::Right => (block_width - padding, 1.0, time_width - padding, 1.0),
        _ => {
            let (time_center, _, _, _) = date_time_column_layout(block_width, time_column_ratio);
            let (details_center, _) =
                date_time_details_column_layout(block_width, time_column_ratio);
            (time_center, 0.5, details_center, 0.5)
        }
    }
}

fn date_year_label(date: &str, year: &str) -> String {
    match (date.trim(), year.trim()) {
        ("", "") => String::new(),
        (date, "") => date.to_owned(),
        ("", year) => year.to_owned(),
        (date, year) => format!("{date} {year}"),
    }
}

/// Draws the date/time block widget and commits the buffer.
///
/// The layer surface is pre-created during init; this function renders the
/// dashed border pattern with the current time, weekday, and date/year,
/// then attaches the buffer when its displayed minute changes. The time uses a
/// 12-hour clock with an AM/PM suffix on the left; the date appears above the
/// weekday in the right column, with the abbreviated year beside the date.
///
/// # Parameters
///
/// - `dock` — dock instance containing the date/time block layer surface
/// - `pool` — shared memory buffer pool for allocating frame buffers
/// - `alpha` — global alpha multiplier (0.0 = fully transparent, 1.0 = fully opaque)
/// - `font_manager` — font cache for glyph rendering
/// - `config` — dock configuration with all date_time_block_* settings
pub fn draw_date_time_block(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    alpha: f32,
    config: &DockConfig,
) {
    let RenderResources {
        qh,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        compositor_state,
        ..
    } = resources;
    let block = match &mut dock.date_time_block_surface {
        Some(b) => b,
        None => return,
    };
    super::user_menu::update_account_input_region(block, qh, compositor_state, config, alpha > 0.0);
    // Skip rendering if the date/time block is disabled in config
    if !config.date_time_block_enabled {
        return;
    }

    // Use configured dimensions, falling back to defaults for the surface size constants
    let block_width = config.date_time_block_width.max(1) as i32;
    let block_height = config.date_time_block_height.max(1) as i32;
    let scale = dock.scale_factor.max(0.25);
    let phys_width = (block_width as f64 * scale).round().max(1.0) as i32;
    let phys_height = (block_height as f64 * scale).round().max(1.0) as i32;
    let a = alpha.clamp(0.0, 1.0);

    // Skip rendering if the minute hasn't changed — the date/time widget only updates once per minute.
    let render_key = date_time_render_key(current_local_tm(), config);
    if render_key == dock.last_date_time_key && dock.last_date_time_alpha == alpha {
        return;
    }
    // Update tracking after successful render
    dock.last_date_time_key = render_key;
    dock.last_date_time_alpha = alpha;

    // Try GPU rendering via DMA-BUF first
    if let Some(ref mut renderer) = gpu_context {
        register_date_time_fonts(renderer);
        let time_font_family = Some(config.date_time_block_time_font_family.as_str());
        let details_font_family = Some(config.date_time_block_date_font_family.as_str());
        let mut draw_commands = Vec::with_capacity(7);

        if let Some(background) = date_time_background_command(
            block_width,
            block_height,
            &config.date_time_block_bg_color,
            config.date_time_block_bg_alpha * a,
        ) {
            draw_commands.push(background);
        }

        // Text: time with meridiem on the left; date and weekday on the right.
        let text_color = DockConfig::parse_hex_color(&config.date_time_block_text_color);
        let tr = text_color.0 as f32 / 255.0;
        let tg = text_color.1 as f32 / 255.0;
        let tb = text_color.2 as f32 / 255.0;
        let text_col = wgpu_api::Color::rgba(tr, tg, tb, a);

        // Text coordinates use logical-pixel baselines. Leave enough vertical
        // room between rows, even when older config files retain the old values.
        let (time_str, weekday_str, date_str, year_str) = cached_date_time_strings();
        let (_, time_column_width, _, _) =
            date_time_column_layout(block_width as f32, config.date_time_block_time_column_ratio);
        let (_, details_column_width) = date_time_details_column_layout(
            block_width as f32,
            config.date_time_block_time_column_ratio,
        );
        let (time_text_x, time_text_align, details_text_x, details_text_align) =
            date_time_column_text_anchors(
                block_width as f32,
                config.date_time_block_time_column_ratio,
                config.date_time_block_column_padding,
                &config.anchor,
            );
        let (account_left, account_top, account_width, account_height) =
            super::user_menu::account_button_bounds_for_anchor(
                block_width as u32,
                block_height as u32,
                config.date_time_block_time_column_ratio,
                config.date_time_block_account_offset_x,
                config.date_time_block_account_position_offset_y_for_anchor(),
                &config.anchor,
            );
        let account_height = if config.date_time_block_account_enabled {
            account_height
        } else {
            0
        };
        if config.date_time_block_account_enabled {
            let account_icon_size = (account_height as f32 * 0.5).clamp(1.0, 16.0);
            let account_icon_x = if config.anchor == crate::config::DockAnchor::Right {
                (account_left + account_width) as f32 - account_icon_size
            } else {
                account_left as f32
            };
            let account_icon_y =
                account_top as f32 + (account_height as f32 - account_icon_size) / 2.0;
            if let Some((texture, _)) = super::user_menu::account_icon_texture(renderer, scale) {
                draw_commands.push(wgpu_api::DrawCommand::Image {
                    dest_rect: wgpu_api::Rect::new(
                        account_icon_x,
                        account_icon_y,
                        account_icon_size,
                        account_icon_size,
                    ),
                    texture,
                    source_uv: wgpu_api::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                    },
                    tint: text_col,
                });
            }
            let (account_label_x, account_label_align, account_label_width) =
                if config.anchor == crate::config::DockAnchor::Right {
                    let label_right = account_icon_x - 6.0;
                    (
                        label_right,
                        1.0,
                        (label_right - account_left as f32 - 8.0).max(1.0),
                    )
                } else {
                    let label_x = account_icon_x + account_icon_size + 6.0;
                    let account_right = (account_left + account_width) as f32;
                    (label_x, 0.0, (account_right - label_x - 8.0).max(1.0))
                };
            let account_name = super::user_menu::username();
            let account_font_size = fit_single_line_font_size(
                renderer,
                account_name,
                config.date_time_block_account_font_size.clamp(8, 32) as f32,
                account_label_width,
                0,
                time_font_family,
            );
            draw_commands.push(super::popup_font::text_command_with_max_width(
                wgpu_api::Point::new(
                    account_label_x,
                    account_top as f32 + account_height as f32 * 0.7,
                ),
                account_name.to_owned(),
                account_font_size,
                text_col,
                account_label_align,
                time_font_family,
                account_label_width,
            ));
        }
        let time_font_size = fit_single_line_time_font_size(
            renderer,
            &time_str,
            config.date_time_block_time_font_size as f32,
            time_column_width,
            block_height as f32,
            config.date_time_block_column_padding,
            time_font_family,
        );
        let aligned_time_baseline = if config.anchor == crate::config::DockAnchor::Top {
            top_dock_clock_baseline(time_font_size + account_height as f32)
        } else {
            dock_icon_bottom_baseline(
                block_height as f32,
                dock.height as f32,
                config.icon_size as f32,
            )
        };
        let is_vertical = crate::app::dock_layout::is_vertical(&config.anchor);
        let time_position_offset_y =
            config.date_time_block_time_position_offset_y_for_anchor() as f32;
        let (pre_clamp_offset_y, post_clamp_offset_y) = if is_vertical {
            (0.0, time_position_offset_y)
        } else {
            (time_position_offset_y, 0.0)
        };
        let (_, time_text_y) = fit_time_baseline_with_post_clamp_offset(
            &time_str,
            time_font_size,
            time_column_width,
            aligned_time_baseline + config.date_time_block_time_text_y as f32 + pre_clamp_offset_y
                - DEFAULT_ALIGNED_TIME_BASELINE,
            block_height as f32,
            config.date_time_block_column_padding,
            post_clamp_offset_y,
        );
        let date_label = date_year_label(&date_str, &year_str);
        let date_font_size = fit_single_line_font_size(
            renderer,
            &date_label,
            config.date_time_block_date_font_size as f32,
            details_column_width,
            config.date_time_block_column_padding,
            details_font_family,
        )
        .min((block_height as f32 / 1.2).max(4.0));
        let (weekday_text_y, date_text_y) = if config.anchor == crate::config::DockAnchor::Top
            || crate::app::dock_layout::is_vertical(&config.anchor)
        {
            vertical_date_row_baselines(date_font_size)
        } else {
            aligned_date_baselines(
                time_text_y,
                config.date_time_block_day_month_y,
                config.date_time_block_year_y,
            )
        };
        let date_offset_x = config.date_time_block_date_position_offset_x_for_anchor() as f32;
        let date_offset_y = config.date_time_block_date_position_offset_y_for_anchor() as f32;
        let weekday_text_y = (weekday_text_y + date_offset_y).clamp(
            date_font_size,
            (block_height as f32 - date_font_size * 0.2).max(date_font_size),
        );
        let date_text_y = (date_text_y + date_offset_y).clamp(
            date_font_size,
            (block_height as f32 - date_font_size * 0.2).max(date_font_size),
        );
        let weekday_font_size = fit_row_font_size(
            &weekday_str,
            config.date_time_block_date_font_size as f32,
            details_column_width,
            weekday_text_y - date_text_y,
            config.date_time_block_column_padding,
        );
        if !time_str.is_empty() {
            draw_commands.push(date_time_text_command(
                time_str,
                wgpu_api::Point::new(
                    time_text_x + config.date_time_block_time_offset_x as f32,
                    time_text_y,
                ),
                time_font_size,
                text_col,
                time_font_family,
                date_time_column_text_width(
                    time_column_width,
                    config.date_time_block_column_padding,
                ),
                time_text_align,
            ));
        }

        // Weekday — bottom row in the right-hand column.
        if !weekday_str.is_empty() {
            draw_commands.push(date_time_text_command(
                weekday_str,
                wgpu_api::Point::new(details_text_x + date_offset_x, weekday_text_y),
                weekday_font_size,
                text_col,
                details_font_family,
                date_time_column_text_width(
                    details_column_width,
                    config.date_time_block_column_padding,
                ),
                details_text_align,
            ));
        }

        // Keep day, month, and abbreviated year together on one fitted row.
        if !date_label.is_empty() {
            draw_commands.push(date_time_single_line_text_command(
                date_label,
                wgpu_api::Point::new(details_text_x + date_offset_x, date_text_y),
                date_font_size,
                text_col,
                details_font_family,
                details_text_align,
            ));
        }

        // FIX (v1.5.5): Use pooled DMABUF texture instead of allocating a new one.
        // The pool reuses textures across frames, eliminating per-frame Vulkan allocations.
        if let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) {
            if let Ok((texture, export_info, slot_handle)) = dmabuf_pool.acquire_texture(
                adapter,
                device,
                qh,
                dmabuf_state,
                phys_width as u32,
                phys_height as u32,
            ) {
                if renderer
                    .render_to_texture(
                        &texture,
                        phys_width as u32,
                        phys_height as u32,
                        scale as f32,
                        &draw_commands,
                    )
                    .is_ok()
                {
                    if let Ok(wl_buffer) =
                        crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
                            dmabuf_pool,
                            slot_handle,
                            dmabuf_state,
                            qh,
                            &export_info,
                        )
                    {
                        match slot_handle {
                            Some((k, idx)) => dmabuf_pool.set_buffer_id(k, idx, wl_buffer.id()),
                            None => dmabuf_pool.set_fallback_buffer_id(
                                wl_buffer.id(),
                                (phys_width as u64) * (phys_height as u64) * 4,
                            ),
                        }
                        block
                            .surface
                            .wl_surface()
                            .set_buffer_scale(scale.round().max(1.0) as i32);
                        block.surface.wl_surface().attach(Some(&wl_buffer), 0, 0);
                        block
                            .surface
                            .wl_surface()
                            .damage_buffer(0, 0, phys_width, phys_height);
                        block.surface.wl_surface().commit();
                        return;
                    }
                }
            }
        }
    }

    // GPU-only: no CPU fallback
    tracing::warn!("GPU rendering failed for date/time block; skipping frame");
}

#[cfg(test)]
mod tests {
    use super::{
        aligned_date_baselines, date_time_background_command, date_time_column_layout,
        date_time_column_text_anchors, date_time_column_text_width,
        date_time_details_column_layout, date_time_font_data, date_time_render_key,
        date_time_single_line_text_command, date_time_text_command, date_year_label,
        dock_icon_bottom_baseline, fit_row_font_size, fit_text_font_size, fit_time_baseline,
        fit_time_baseline_with_post_clamp_offset, fit_time_font_size, format_clock_time,
        reduce_font_size_until_single_line, top_dock_clock_baseline, vertical_date_row_baselines,
        DATE_TIME_FONT_FAMILY, DEFAULT_ALIGNED_TIME_BASELINE,
    };

    #[test]
    fn date_time_background_command_is_transparent_by_default_and_configurable() {
        assert!(date_time_background_command(192, 108, "#007AFF", 0.0).is_none());

        let command = date_time_background_command(192, 108, "#123456", 0.4)
            .expect("nonzero background opacity should draw a fill");
        assert!(matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { color, .. }
                if (color.r - 0x12 as f32 / 255.0).abs() < f32::EPSILON
                    && (color.g - 0x34 as f32 / 255.0).abs() < f32::EPSILON
                    && (color.b - 0x56 as f32 / 255.0).abs() < f32::EPSILON
                    && (color.a - 0.4).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn account_and_clock_offsets_invalidate_the_date_time_render_cache() {
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        local.tm_year = 127;
        local.tm_mon = 0;
        local.tm_mday = 1;
        local.tm_hour = 10;
        local.tm_min = 12;

        let mut config = crate::config::DockConfig::default();
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_account_offset_y += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.anchor = crate::config::DockAnchor::Right;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_account_offset_x += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_time_offset_x += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_time_offset_y += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_date_offset_x += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
        let initial = date_time_render_key(Some(local), &config);
        config.date_time_block_date_offset_y += 3;
        assert_ne!(initial, date_time_render_key(Some(local), &config));
    }

    #[test]
    fn date_time_text_commands_use_the_configured_font_families() {
        let config = crate::config::DockConfig::default();
        assert_eq!(config.date_time_block_time_font_family, "Noto Serif");

        let command = date_time_text_command(
            "08:47 PM".to_owned(),
            wgpu_api::Point::new(64.0, 36.0),
            28.0,
            wgpu_api::Color::WHITE,
            Some(config.date_time_block_time_font_family.as_str()),
            96.0,
            0.5,
        );

        assert!(matches!(
            command,
            wgpu_api::DrawCommand::TextWithMaxWidth {
                font_family: Some(font_family),
                max_width: 96.0,
                ..
            } if font_family == "Noto Serif"
        ));

        let date_command = date_time_text_command(
            "Tuesday".to_owned(),
            wgpu_api::Point::new(64.0, 36.0),
            20.0,
            wgpu_api::Color::WHITE,
            Some(config.date_time_block_date_font_family.as_str()),
            96.0,
            0.5,
        );
        assert!(matches!(
            date_command,
            wgpu_api::DrawCommand::TextWithMaxWidth {
                font_family: Some(font_family),
                max_width: 96.0,
                ..
            } if font_family == "Noto Serif"
        ));
    }

    #[test]
    fn bundled_noto_serif_font_is_available_to_the_date_column() {
        let font_data = date_time_font_data().expect("bundled Noto Serif font should be available");

        assert!(font_data.starts_with(b"OTTO") || font_data.starts_with(b"\0\x01\0\0"));
        assert_eq!(DATE_TIME_FONT_FAMILY, "Noto Serif");
    }

    #[test]
    fn clock_uses_twelve_hour_time_and_meridiem() {
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        local.tm_hour = 9;
        local.tm_min = 17;
        assert_eq!(format_clock_time(&local), "09:17 AM");

        local.tm_hour = 20;
        local.tm_min = 47;
        assert_eq!(format_clock_time(&local), "08:47 PM");

        local.tm_hour = 0;
        local.tm_min = 5;
        assert_eq!(format_clock_time(&local), "12:05 AM");

        local.tm_hour = 12;
        local.tm_min = 0;
        assert_eq!(format_clock_time(&local), "12:00 PM");
    }

    #[test]
    fn long_date_text_is_scaled_to_fit_the_widget_width() {
        let size = fit_text_font_size("22 December '26", 16.0, 104.0, 8);
        assert!(size < 16.0);
        assert!(size >= 4.0);
        assert_eq!(fit_text_font_size("22 December '26", 16.0, 256.0, 8), 16.0);
    }

    #[test]
    fn date_rows_fit_between_their_configured_baselines() {
        let weekday_size = fit_row_font_size("Tuesday", 16.0, 104.0, 16.0, 8);
        assert!(weekday_size * 1.2 <= 16.0);

        let (time_size, time_y) = fit_time_baseline("08:47 PM", 32.0, 104.0, 32.0, 43.0, 8);
        assert!(time_y >= time_size);
        assert!(time_y + time_size * 0.2 <= 43.0);
    }

    #[test]
    fn clock_font_shrinks_until_the_meridiem_stays_on_the_same_line() {
        let fitted = reduce_font_size_until_single_line(14.0, |font_size| {
            Some(if font_size > 12.0 { 2 } else { 1 })
        });

        assert_eq!(fitted, 12.0);
    }

    #[test]
    fn date_time_columns_keep_clock_and_details_side_by_side_and_fitted() {
        let (time_x, time_width, details_x, details_width) = date_time_column_layout(384.0, 0.5);
        assert_eq!(time_x, 96.0);
        assert_eq!(time_width, 192.0);
        assert_eq!(details_x, 288.0);
        assert_eq!(details_width, 192.0);

        let time_size = fit_time_font_size("08:47 PM", 48.0, time_width, 108.0, 8);
        let date_size = fit_text_font_size("23 December '26", 24.0, details_width, 8);
        let previous_date_size = fit_text_font_size("23 December '26", 24.0, 128.0, 8);
        assert!(time_x < details_x);
        assert!(time_size > 30.0);
        assert!(date_size >= previous_date_size * 1.5);
    }

    #[test]
    fn date_details_column_is_shifted_twelve_pixels_toward_the_clock() {
        let (_, _, original_center, original_width) = date_time_column_layout(384.0, 0.5);
        let (details_center, details_width) = date_time_details_column_layout(384.0, 0.5);

        assert_eq!(original_center - details_center, 12.0);
        assert_eq!(details_center, 276.0);
        assert_eq!(details_width, original_width);
    }

    #[test]
    fn date_label_keeps_month_between_day_and_year_without_wrapping_parts() {
        assert_eq!(date_year_label("23 December", "'26"), "23 December '26");
        assert_eq!(date_year_label(" 4 December", "'26"), "4 December '26");
        assert_eq!(date_year_label("23 December", ""), "23 December");

        let command = date_time_single_line_text_command(
            date_year_label("23 December", "'26"),
            wgpu_api::Point::new(288.0, 98.0),
            16.0,
            wgpu_api::Color::WHITE,
            Some("Noto Serif"),
            0.5,
        );
        assert!(matches!(
            command,
            wgpu_api::DrawCommand::TextWithFont {
                content,
                font_family,
                ..
            } if content == "23 December '26" && font_family == "Noto Serif"
        ));
    }

    #[test]
    fn date_time_font_sizes_fit_conservative_glyph_widths_inside_each_column() {
        let (_, time_width, _, details_width) = date_time_column_layout(384.0, 0.5);
        let time_size = fit_time_font_size("08:47 PM", 48.0, time_width, 108.0, 8);
        let date_size = fit_text_font_size("23 December '26", 24.0, details_width, 8);
        let time_available_width = date_time_column_text_width(time_width, 8);
        let details_available_width = date_time_column_text_width(details_width, 8);

        assert!(8.0 * 0.65 * time_size <= time_available_width);
        assert!(15.0 * 0.70 * date_size <= details_available_width);
    }

    #[test]
    fn configured_column_ratio_and_padding_control_text_layout() {
        let (time_center, time_width, details_center, details_width) =
            date_time_column_layout(400.0, 0.6);
        assert!((time_center - 120.0).abs() < 0.01);
        assert!((time_width - 240.0).abs() < 0.01);
        assert!((details_center - 320.0).abs() < 0.01);
        assert!((details_width - 160.0).abs() < 0.01);
        assert_eq!(date_time_column_text_width(160.0, 12), 148.0);

        let default_size = fit_text_font_size("Tuesday", 24.0, 100.0, 8);
        let inset_size = fit_text_font_size("Tuesday", 24.0, 100.0, 24);
        assert!(inset_size < default_size);
    }

    #[test]
    fn side_dock_clock_text_aligns_to_its_outer_screen_edge() {
        let left = date_time_column_text_anchors(384.0, 0.5, 8, &crate::config::DockAnchor::Left);
        let right = date_time_column_text_anchors(384.0, 0.5, 8, &crate::config::DockAnchor::Right);

        assert_eq!(left, (4.0, 0.0, 196.0, 0.0));
        assert_eq!(right, (380.0, 1.0, 188.0, 1.0));
    }

    #[test]
    fn clock_baseline_tracks_icon_bottom_when_dock_geometry_changes() {
        let block_height = 120.0;
        let dock_height = 80.0;
        let icon_size = 56.0;
        let baseline = dock_icon_bottom_baseline(block_height, dock_height, icon_size);
        let dock_icon_bottom = (dock_height + icon_size) / 2.0;

        assert_eq!(baseline + dock_height - block_height, dock_icon_bottom);
    }

    #[test]
    fn date_sits_above_clock_and_weekday_follows_the_date() {
        let clock_baseline = 102.0;
        let (weekday_baseline, date_baseline) = aligned_date_baselines(clock_baseline, 78, 98);

        assert_eq!(date_baseline, clock_baseline - 24.0);
        assert_eq!(weekday_baseline, clock_baseline - 4.0);

        let shifted = aligned_date_baselines(108.0, 80, 104);
        assert_eq!(shifted.1, 86.0);
        assert_eq!(shifted.0, 110.0);
    }

    #[test]
    fn vertical_date_and_weekday_rows_are_together_at_the_top() {
        let (weekday_baseline, date_baseline) = vertical_date_row_baselines(24.0);

        assert!((date_baseline - 28.8).abs() < 0.001);
        assert!((weekday_baseline - 57.6).abs() < 0.001);
        assert!(weekday_baseline > date_baseline);
        assert!(date_baseline >= 24.0);
        assert!(weekday_baseline + 24.0 * 0.2 < 108.0);
    }

    #[test]
    fn side_clock_offsets_survive_baseline_clamping() {
        let left = crate::config::DockConfig {
            anchor: crate::config::DockAnchor::Left,
            ..crate::config::DockConfig::default()
        };
        let right = crate::config::DockConfig {
            anchor: crate::config::DockAnchor::Right,
            ..crate::config::DockConfig::default()
        };
        let baseline = dock_icon_bottom_baseline(108.0, 296.0, left.icon_size as f32);
        let clock_y = |config: &crate::config::DockConfig| {
            fit_time_baseline_with_post_clamp_offset(
                "08:47 AM",
                config.date_time_block_time_font_size as f32,
                config.date_time_block_width as f32 / 2.0,
                baseline + config.date_time_block_time_text_y as f32
                    - DEFAULT_ALIGNED_TIME_BASELINE,
                config.date_time_block_height as f32,
                config.date_time_block_column_padding,
                config.date_time_block_time_position_offset_y_for_anchor() as f32,
            )
            .1
        };

        assert_eq!(clock_y(&right) - clock_y(&left), 8.0);
    }

    #[test]
    fn top_dock_clock_baseline_starts_at_the_top_edge() {
        let time_font_size = 32.0;
        let baseline = top_dock_clock_baseline(time_font_size);

        assert_eq!(baseline, time_font_size);
        assert_eq!(
            baseline + 91.0 + 11.0 - DEFAULT_ALIGNED_TIME_BASELINE,
            time_font_size
        );

        let (weekday, date) = vertical_date_row_baselines(24.0);
        assert!((date - 28.8).abs() < 0.001);
        assert!((weekday - 57.6).abs() < 0.001);
    }

    #[test]
    fn default_and_legacy_layouts_render_a_larger_clock_with_details_at_right() {
        let config = crate::config::DockConfig::default();
        assert_eq!(config.date_time_block_time_text_y, 91);
        assert_eq!(config.date_time_block_width, 384);
        assert_eq!(config.date_time_block_time_column_ratio, 0.5);
        assert_eq!(config.date_time_block_column_padding, 8);
        assert_eq!(config.date_time_block_day_month_y, 78);
        assert_eq!(config.date_time_block_year_y, 98);
        assert_eq!(
            config.date_time_block_year_y - config.date_time_block_day_month_y,
            20
        );
        let (_, time_width, _, details_width) = date_time_column_layout(
            config.date_time_block_width as f32,
            config.date_time_block_time_column_ratio,
        );
        let expected_time_baseline = dock_icon_bottom_baseline(
            config.date_time_block_height as f32,
            config.dock_height as f32,
            config.icon_size as f32,
        );
        let (time_size, time_y) = fit_time_baseline(
            "08:47 PM",
            config.date_time_block_time_font_size as f32,
            time_width,
            expected_time_baseline
                + config.date_time_block_time_text_y as f32
                + config.date_time_block_time_offset_y as f32
                - DEFAULT_ALIGNED_TIME_BASELINE,
            config.date_time_block_height as f32,
            config.date_time_block_column_padding,
        );

        let previous_size = fit_time_baseline("08:47 PM", 32.0, 128.0, 32.0, 52.0, 8).0;
        assert!(time_size >= previous_size * 1.5);
        assert!(
            (time_y - expected_time_baseline).abs() < 0.01,
            "clock baseline should align with the main dock icon bottoms"
        );
        let (weekday_baseline, date_baseline) = aligned_date_baselines(
            expected_time_baseline,
            config.date_time_block_day_month_y,
            config.date_time_block_year_y,
        );
        assert_eq!(date_baseline, expected_time_baseline - 24.0);
        assert_eq!(weekday_baseline, expected_time_baseline - 4.0);
        let rendered_date_size = fit_text_font_size(
            "23 December '26",
            config.date_time_block_date_font_size as f32,
            details_width,
            config.date_time_block_column_padding,
        )
        .min((config.date_time_block_height as f32 / 1.2).max(4.0));
        assert!(
            date_baseline + rendered_date_size * 0.2 <= config.date_time_block_height as f32,
            "date glyphs should fit within the bottom of the block"
        );

        let previous_weekday_size = fit_row_font_size("Tuesday", 16.0, 128.0, 16.0, 8);
        let weekday_size = fit_row_font_size(
            "Tuesday",
            config.date_time_block_date_font_size as f32,
            details_width,
            weekday_baseline - date_baseline,
            config.date_time_block_column_padding,
        );
        assert!(weekday_size >= previous_weekday_size * 1.2);

        let (legacy_size, legacy_y) = fit_time_baseline("08:47 PM", 32.0, 104.0, 32.0, 43.0, 8);
        assert!(
            8.0 * super::TIME_GLYPH_WIDTH_EM * legacy_size
                <= super::date_time_column_text_width(104.0, 8)
        );
        assert!(legacy_y >= legacy_size && legacy_y <= 43.0);
    }
}
