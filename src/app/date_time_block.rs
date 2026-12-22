//! Date/time block widget.
//!
//! Renders a configurable block displaying time, weekday, and date/year via wgpu GPU.

use crate::state::AppState;
use smithay_client_toolkit::{dmabuf::DmabufState, shell::WaylandSurface, shm::slot::SlotPool};
use wayland_client::Proxy;
use wayland_client::QueueHandle;

use crate::config::DockConfig;
use crate::types::DockInstance;
use std::sync::Mutex;
use wgpu_api::Renderer as WgpuRenderer;

#[derive(Clone, Default)]
struct CachedDateTime {
    minute_key: Option<(i32, i32, i32, i32, i32)>,
    day_key: Option<(i32, i32, i32)>,
    time: String,
    weekday: String,
    date: String,
}

static DATE_TIME_CACHE: Mutex<CachedDateTime> = Mutex::new(CachedDateTime {
    minute_key: None,
    day_key: None,
    time: String::new(),
    weekday: String::new(),
    date: String::new(),
});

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

fn format_clock_time(local: &libc::tm) -> String {
    let hour = local.tm_hour.rem_euclid(24);
    let hour_12 = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    let meridiem = if hour < 12 { "AM" } else { "PM" };
    format!("{hour_12:02}:{:02} {meridiem}", local.tm_min)
}

fn cached_date_time_strings() -> (String, String, String) {
    let Some(local) = current_local_tm() else {
        return (String::new(), String::new(), String::new());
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
            format!("{day_month} '{year}")
        };
        cache.day_key = Some(day_key);
    }
    (
        cache.time.clone(),
        cache.weekday.clone(),
        cache.date.clone(),
    )
}

fn fit_text_font_size(text: &str, preferred_size: f32, block_width: f32) -> f32 {
    let available_width = (block_width - 8.0).max(1.0);
    let estimated_char_width = text.chars().count().max(1) as f32 * 0.6;
    preferred_size
        .min(available_width / estimated_char_width)
        .max(4.0)
}

fn fit_row_font_size(text: &str, preferred_size: f32, block_width: f32, row_gap: f32) -> f32 {
    fit_text_font_size(text, preferred_size, block_width).min((row_gap.max(0.0) / 1.2).max(4.0))
}

fn fit_time_font_size(text: &str, preferred_size: f32, block_width: f32, weekday_y: f32) -> f32 {
    let available_width = (block_width - 8.0).max(1.0);
    let estimated_char_width = text.chars().count().max(1) as f32 * 0.55;
    preferred_size
        .min(available_width / estimated_char_width)
        .min((weekday_y.max(0.0) / 1.8).max(4.0))
}

fn fit_time_baseline(
    text: &str,
    preferred_size: f32,
    block_width: f32,
    configured_y: f32,
    weekday_y: f32,
) -> (f32, f32) {
    let font_size = fit_time_font_size(text, preferred_size, block_width, weekday_y);
    let baseline_y = configured_y.min(weekday_y - font_size * 0.8).max(font_size);
    (font_size, baseline_y)
}

/// Draws the date/time block widget and commits the buffer.
///
/// The layer surface is pre-created during init; this function renders the
/// dashed border pattern with the current time, weekday, and date/year,
/// then attaches the buffer when its displayed minute changes. The time uses a
/// 12-hour clock with an AM/PM suffix, followed by the weekday and date/year.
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
    qh: &QueueHandle<AppState>,
    _pool: &mut SlotPool,
    alpha: f32,
    config: &DockConfig,
    mut gpu_context: Option<&mut WgpuRenderer>,
    dmabuf_state: &DmabufState,
    dmabuf_pool: &crate::render::dmabuf_export::DmabufPool,
) {
    // Skip rendering if the date/time block is disabled in config
    if !config.date_time_block_enabled {
        return;
    }

    let block = match &mut dock.date_time_block_surface {
        Some(b) => b,
        None => return,
    };

    // Use configured dimensions, falling back to defaults for the surface size constants
    let block_width = config.date_time_block_width.max(1) as i32;
    let block_height = config.date_time_block_height.max(1) as i32;
    let scale = dock.scale_factor.max(0.25);
    let phys_width = (block_width as f64 * scale).round().max(1.0) as i32;
    let phys_height = (block_height as f64 * scale).round().max(1.0) as i32;
    let a = alpha.clamp(0.0, 1.0);

    // Skip rendering if the minute hasn't changed — the date/time widget only updates once per minute.
    let minute_key =
        current_local_tm().map(|l| (l.tm_year, l.tm_mon, l.tm_mday, l.tm_hour, l.tm_min));
    if minute_key == dock.last_date_time_key && dock.last_date_time_alpha == alpha {
        return;
    }
    // Update tracking after successful render
    dock.last_date_time_key = minute_key;
    dock.last_date_time_alpha = alpha;

    // Try GPU rendering via DMA-BUF first
    if let Some(ref mut renderer) = gpu_context {
        let mut draw_commands = Vec::with_capacity(3);

        // Text: time with meridiem, weekday, then day/month with abbreviated year.
        let text_color = DockConfig::parse_hex_color(&config.date_time_block_text_color);
        let tr = text_color.0 as f32 / 255.0;
        let tg = text_color.1 as f32 / 255.0;
        let tb = text_color.2 as f32 / 255.0;
        let text_col = wgpu_api::Color::rgba(tr, tg, tb, a);

        // Text coordinates use logical-pixel baselines. Leave enough vertical
        // room between rows, even when older config files retain the old values.
        let (time_str, weekday_str, date_str) = cached_date_time_strings();
        let weekday_text_y = config.date_time_block_day_month_y as f32;
        let date_text_y = config.date_time_block_year_y as f32;
        let date_font_size = fit_text_font_size(
            &date_str,
            config.date_time_block_date_font_size as f32,
            block_width as f32,
        )
        .min((block_height as f32 / 1.2).max(4.0));
        let date_text_y = date_text_y.clamp(
            date_font_size,
            (block_height as f32 - date_font_size * 0.2).max(date_font_size),
        );
        let weekday_font_size = fit_row_font_size(
            &weekday_str,
            config.date_time_block_date_font_size as f32,
            block_width as f32,
            date_text_y - weekday_text_y,
        );
        let (time_font_size, time_text_y) = fit_time_baseline(
            &time_str,
            config.date_time_block_time_font_size as f32,
            block_width as f32,
            config.date_time_block_time_text_y as f32 + config.date_time_block_time_offset_y as f32,
            weekday_text_y,
        );

        if !time_str.is_empty() {
            draw_commands.push(wgpu_api::DrawCommand::Text {
                content: time_str,
                position: wgpu_api::Point::new(block_width as f32 / 2.0, time_text_y),
                font_size: time_font_size,
                color: text_col,
                align: 0.5,
            });
        }

        // Weekday — centered below the time.
        if !weekday_str.is_empty() {
            draw_commands.push(wgpu_api::DrawCommand::Text {
                content: weekday_str,
                position: wgpu_api::Point::new(block_width as f32 / 2.0, weekday_text_y),
                font_size: weekday_font_size,
                color: text_col,
                align: 0.5,
            });
        }

        // Date and abbreviated year — centered below the weekday.
        if !date_str.is_empty() {
            draw_commands.push(wgpu_api::DrawCommand::Text {
                content: date_str,
                position: wgpu_api::Point::new(block_width as f32 / 2.0, date_text_y),
                font_size: date_font_size,
                color: text_col,
                align: 0.5,
            });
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
    use super::{fit_row_font_size, fit_text_font_size, fit_time_baseline, format_clock_time};

    #[test]
    fn clock_uses_twelve_hour_time_and_meridiem() {
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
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
        let size = fit_text_font_size("22 December '26", 16.0, 104.0);
        assert!(size < 16.0);
        assert!(size >= 4.0);
        assert_eq!(fit_text_font_size("22 December '26", 16.0, 256.0), 16.0);
    }

    #[test]
    fn date_rows_fit_between_their_configured_baselines() {
        let weekday_size = fit_row_font_size("Tuesday", 16.0, 104.0, 16.0);
        assert!(weekday_size * 1.2 <= 16.0);

        let (time_size, time_y) = fit_time_baseline("08:47 PM", 32.0, 104.0, 32.0, 43.0);
        assert!(time_y >= time_size);
        assert!(time_y + time_size * 0.8 <= 43.0);
    }

    #[test]
    fn default_and_legacy_layouts_render_a_larger_clock_without_overlapping_weekday() {
        let config = crate::config::DockConfig::default();
        let (time_size, time_y) = fit_time_baseline(
            "08:47 PM",
            config.date_time_block_time_font_size as f32,
            config.date_time_block_width as f32,
            config.date_time_block_time_text_y as f32 + config.date_time_block_time_offset_y as f32,
            config.date_time_block_day_month_y as f32,
        );

        assert!(time_size > 26.0);
        assert!(time_y + time_size * 0.8 <= config.date_time_block_day_month_y as f32);
        assert!(config.date_time_block_year_y < config.date_time_block_height);

        let (legacy_size, legacy_y) = fit_time_baseline("08:47 PM", 32.0, 104.0, 32.0, 43.0);
        assert!(legacy_size > 21.0);
        assert!(legacy_y + legacy_size * 0.8 <= 43.0);
    }
}
