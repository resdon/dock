//! Shared text wrapping and variable-row geometry for popup surfaces.

use crate::config::DockConfig;

const WINDOW_LIST_WRAP_WIDTH_RATIO: f32 = 1.0;
const WINDOW_LIST_TEXT_WIDTH_RATIO: f32 = 0.85;
const WINDOW_LIST_TEXT_LEEWAY: f32 = 20.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WrappedPopupRow {
    pub text: String,
    pub line_count: usize,
    pub height: i32,
}

pub(crate) fn wrap_text(text: &str, max_width: f32, font_size: f32) -> (String, usize) {
    let max_width = if max_width.is_finite() {
        max_width.max(1.0)
    } else {
        1.0
    };
    let font_size = if font_size.is_finite() {
        font_size.max(1.0)
    } else {
        1.0
    };
    let max_em = max_width / font_size;
    let mut lines = Vec::new();

    for paragraph in text.split('\n') {
        if paragraph.trim().is_empty() {
            lines.push(String::new());
            continue;
        }

        let mut line = String::new();
        let mut line_width = 0.0;
        for word in paragraph.split_whitespace() {
            let word_width = word.chars().map(estimated_char_width_em).sum::<f32>();
            let space_width = if line.is_empty() {
                0.0
            } else {
                estimated_char_width_em(' ')
            };
            if !line.is_empty() && line_width + space_width + word_width <= max_em {
                line.push(' ');
                line_width += space_width;
            } else if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line_width = 0.0;
            }

            for ch in word.chars() {
                let char_width = estimated_char_width_em(ch);
                if !line.is_empty() && line_width + char_width > max_em {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0.0;
                }
                line.push(ch);
                line_width += char_width;
            }
        }

        if !line.is_empty() {
            lines.push(line);
        }
    }

    let line_count = lines.len().max(1);
    (lines.join("\n"), line_count)
}

fn estimated_char_width_em(ch: char) -> f32 {
    match ch {
        ' ' | '\t' => 0.34,
        'i' | 'j' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 0.34,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '&' => 0.88,
        ch if ch.is_ascii_uppercase() => 0.68,
        ch if ch.is_ascii_lowercase() || ch.is_ascii_digit() => 0.58,
        ch if ch.is_ascii_punctuation() => 0.5,
        _ => 0.9,
    }
}

fn wrapped_rows(
    labels: &[&str],
    max_width: f32,
    font_size: f32,
    min_height: i32,
    vertical_padding: f32,
) -> Vec<WrappedPopupRow> {
    labels
        .iter()
        .map(|label| {
            let (text, line_count) = wrap_text(label, max_width, font_size);
            let content_height = (line_count as f32 * font_size.max(1.0) * 1.2
                + vertical_padding.max(0.0) * 2.0)
                .ceil() as i32;
            WrappedPopupRow {
                text,
                line_count,
                height: min_height.max(content_height).max(1),
            }
        })
        .collect()
}

pub(crate) fn context_menu_font_size(config: &DockConfig) -> f32 {
    (config.popup_font_size as f32 * config.context_menu_text_scale)
        .min((config.context_menu_row_height as f32 - 4.0).max(1.0) / 1.2)
        .max(1.0)
}

pub(crate) fn context_menu_rows(labels: &[&str], config: &DockConfig) -> Vec<WrappedPopupRow> {
    let font_size = context_menu_font_size(config);
    let horizontal_padding = config.context_menu_text_padding as f32 * 2.0 + 4.0;
    let max_width = (config.context_menu_width as f32 - horizontal_padding).max(1.0);
    wrapped_rows(
        labels,
        max_width,
        font_size,
        config.context_menu_row_height as i32,
        2.0,
    )
}

pub(crate) fn window_list_font_size(config: &DockConfig) -> f32 {
    let row_padding = config.popup_row_padding as f32;
    (config.popup_font_size as f32 * config.popup_window_list_text_scale)
        .min((config.popup_row_height as f32 - row_padding * 2.0).max(1.0))
        .max(1.0)
}

pub(crate) fn window_list_text_width(config: &DockConfig) -> f32 {
    let close_controls =
        config.popup_close_button_size as f32 + config.popup_close_button_margin as f32 + 4.0;
    let available_width =
        (config.popup_width as f32 - config.popup_text_padding as f32 - close_controls).max(1.0);
    (available_width * WINDOW_LIST_TEXT_WIDTH_RATIO + WINDOW_LIST_TEXT_LEEWAY)
        .min(available_width)
        .max(1.0)
}

pub(crate) fn window_list_rows(titles: &[&str], config: &DockConfig) -> Vec<WrappedPopupRow> {
    wrapped_rows(
        titles,
        window_list_text_width(config) * WINDOW_LIST_WRAP_WIDTH_RATIO,
        window_list_font_size(config),
        config.popup_row_height as i32,
        config.popup_row_padding as f32,
    )
}

pub(crate) fn include_shaped_line_count(
    row: &mut WrappedPopupRow,
    shaped_line_count: usize,
    font_size: f32,
    vertical_padding: f32,
) {
    row.line_count = row.line_count.max(shaped_line_count).max(1);
    let content_height = (row.line_count as f32 * font_size.max(1.0) * 1.2
        + vertical_padding.max(0.0) * 2.0)
        .ceil() as i32;
    row.height = row.height.max(content_height).max(1);
}

pub(crate) fn total_row_height(rows: &[WrappedPopupRow]) -> i32 {
    rows.iter().map(|row| row.height).sum()
}

pub(crate) fn row_index_at_y(offset: i32, rows: &[WrappedPopupRow]) -> Option<usize> {
    if offset < 0 {
        return None;
    }

    let mut top: i32 = 0;
    for (index, row) in rows.iter().enumerate() {
        let bottom = top.saturating_add(row.height);
        if offset >= top && offset < bottom {
            return Some(index);
        }
        top = bottom;
    }
    None
}

pub(crate) fn row_index_at_scaled_y(
    offset: i32,
    scale: f32,
    rows: &[WrappedPopupRow],
) -> Option<usize> {
    if offset < 0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }

    let mut logical_top: i32 = 0;
    for (index, row) in rows.iter().enumerate() {
        let top = (logical_top as f32 * scale).round() as i32;
        logical_top = logical_top.saturating_add(row.height);
        let bottom = (logical_top as f32 * scale).round() as i32;
        if offset >= top && offset < bottom.max(top + 1) {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        context_menu_rows, row_index_at_scaled_y, row_index_at_y, total_row_height,
        window_list_rows, window_list_text_width, wrap_text,
    };
    use crate::config::DockConfig;

    #[test]
    fn wraps_at_word_boundaries_and_breaks_long_words() {
        let (wrapped, lines) = wrap_text("a longlabelthatmustbreak", 40.0, 10.0);

        assert_eq!(lines, wrapped.split('\n').count());
        assert!(lines >= 3);
        assert!(wrapped.contains('\n'));
    }

    #[test]
    fn explicit_newlines_are_retained_and_short_text_stays_one_line() {
        assert_eq!(
            wrap_text("one\ntwo", 200.0, 12.0),
            ("one\ntwo".to_owned(), 2)
        );
        assert_eq!(wrap_text("short label", 200.0, 12.0).1, 1);
    }

    #[test]
    fn context_menu_and_window_list_grow_only_rows_that_wrap() {
        let config = DockConfig::default();
        let menu = context_menu_rows(
            &[
                "Focus",
                "An action label that wraps across the narrow context menu",
            ],
            &config,
        );
        let windows = window_list_rows(
            &[
                "short",
                "A very long window title that needs multiple visible lines",
            ],
            &config,
        );

        assert_eq!(menu[0].height, config.context_menu_row_height as i32);
        assert!(menu[1].height > menu[0].height);
        assert_eq!(windows[0].height, config.popup_row_height as i32);
        assert!(windows[1].height > windows[0].height);
    }

    #[test]
    fn window_list_titles_wrap_beyond_two_lines_and_keep_close_button_clear() {
        let config = DockConfig::default();
        let title = "A very long window title that continues beyond two full rows ".repeat(4);
        let rows = window_list_rows(&[title.as_str()], &config);
        let font_size = super::window_list_font_size(&config);
        let max_width = window_list_text_width(&config);

        assert!(rows[0].line_count > 2);
        assert_eq!(rows[0].text.lines().count(), rows[0].line_count);
        assert!(!rows[0].text.ends_with('…'));
        assert_eq!(
            rows[0]
                .text
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>(),
            title
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect::<String>()
        );
        assert!(rows[0].text.lines().all(|line| line
            .chars()
            .map(super::estimated_char_width_em)
            .sum::<f32>()
            * font_size
            <= max_width + 0.01));
        let expected_height = (rows[0].line_count as f32 * font_size * 1.2
            + config.popup_row_padding as f32 * 2.0)
            .ceil() as i32;
        assert!(rows[0].height >= expected_height);
        assert_eq!(row_index_at_y(rows[0].height - 1, &rows), Some(0));
    }

    #[test]
    fn second_window_row_reserves_space_for_wide_glyph_wrapping() {
        let config = DockConfig::default();
        let second_title = "W".repeat(80);
        let rows = window_list_rows(&["First window", second_title.as_str()], &config);
        let font_size = super::window_list_font_size(&config);
        let renderer_width = window_list_text_width(&config);

        assert_eq!(rows.len(), 2);
        assert!(rows[1].line_count > 1);
        assert!(rows[1].text.lines().all(|line| {
            line.chars()
                .map(super::estimated_char_width_em)
                .sum::<f32>()
                * font_size
                <= renderer_width + 0.01
        }));
        assert!(
            rows[1].height
                >= (rows[1].line_count as f32 * font_size * 1.2
                    + config.popup_row_padding as f32 * 2.0)
                    .ceil() as i32
        );
        assert_eq!(row_index_at_y(rows[0].height, &rows), Some(1));
    }

    #[test]
    fn window_list_wrapping_leaves_a_safety_gap_before_the_close_button() {
        let config = DockConfig::default();
        let title = "W".repeat(200);
        let rows = window_list_rows(&[title.as_str()], &config);
        let font_size = super::window_list_font_size(&config);
        let close_controls =
            config.popup_close_button_size as f32 + config.popup_close_button_margin as f32 + 4.0;
        let available_width =
            config.popup_width as f32 - config.popup_text_padding as f32 - close_controls;
        let safe_width = (available_width * super::WINDOW_LIST_TEXT_WIDTH_RATIO
            + super::WINDOW_LIST_TEXT_LEEWAY)
            .min(available_width);

        let widest_line = rows[0]
            .text
            .lines()
            .map(|line| {
                line.chars()
                    .map(super::estimated_char_width_em)
                    .sum::<f32>()
                    * font_size
            })
            .fold(0.0, f32::max);

        assert!(widest_line > safe_width * 0.75);
        assert!(rows[0].text.lines().all(|line| {
            line.chars()
                .map(super::estimated_char_width_em)
                .sum::<f32>()
                * font_size
                <= safe_width + 0.01
        }));
    }

    #[test]
    fn window_list_text_width_adds_leeway_without_entering_close_controls() {
        let config = DockConfig::default();
        let close_controls =
            config.popup_close_button_size as f32 + config.popup_close_button_margin as f32 + 4.0;
        let available_width =
            config.popup_width as f32 - config.popup_text_padding as f32 - close_controls;

        assert_eq!(
            window_list_text_width(&config),
            (available_width * 0.85 + 20.0).min(available_width)
        );

        let narrow_config = DockConfig {
            popup_width: 100,
            popup_close_button_size: 40,
            ..DockConfig::default()
        };
        let narrow_available_width = (narrow_config.popup_width as f32
            - narrow_config.popup_text_padding as f32
            - narrow_config.popup_close_button_size as f32
            - narrow_config.popup_close_button_margin as f32
            - 4.0)
            .max(1.0);

        assert_eq!(
            window_list_text_width(&narrow_config),
            narrow_available_width
        );
    }

    #[test]
    fn extra_window_list_text_width_updates_wrapping_and_expanded_row_height() {
        let config = DockConfig::default();
        let long_title = "W".repeat(28);
        let rows = window_list_rows(&["short", long_title.as_str()], &config);
        let font_size = super::window_list_font_size(&config);
        let expected_height =
            (2.0 * font_size * 1.2 + config.popup_row_padding as f32 * 2.0).ceil() as i32;

        assert_eq!(rows[1].line_count, 2);
        assert_eq!(rows[1].height, expected_height);
        assert_eq!(row_index_at_y(rows[0].height, &rows), Some(1));
        assert_eq!(row_index_at_y(rows[0].height + rows[1].height, &rows), None);
    }

    #[test]
    fn shaped_fifth_line_expands_a_four_line_window_row() {
        let config = DockConfig::default();
        let mut row = window_list_rows(&["short title"], &config).remove(0);
        row.line_count = 4;
        row.height = (4.0 * super::window_list_font_size(&config) * 1.2
            + config.popup_row_padding as f32 * 2.0)
            .ceil() as i32;

        super::include_shaped_line_count(
            &mut row,
            5,
            super::window_list_font_size(&config),
            config.popup_row_padding as f32,
        );

        let expected_height = (5.0 * super::window_list_font_size(&config) * 1.2
            + config.popup_row_padding as f32 * 2.0)
            .ceil() as i32;
        assert_eq!(row.line_count, 5);
        assert!(row.height >= expected_height);
    }

    #[test]
    fn context_menu_three_line_rows_reserve_space_for_every_line() {
        let config = DockConfig::default();
        let rows = context_menu_rows(&["First line\nSecond line\nThird line"], &config);
        let row = &rows[0];
        let expected_content_height =
            (row.line_count as f32 * super::context_menu_font_size(&config) * 1.2 + 4.0).ceil()
                as i32;

        assert_eq!(row.line_count, 3);
        assert!(row.height >= expected_content_height);
        assert_eq!(row_index_at_y(row.height - 1, &rows), Some(0));
    }

    #[test]
    fn row_hit_testing_tracks_variable_heights_at_logical_and_scaled_positions() {
        let rows = context_menu_rows(
            &["short", "long label that wraps into extra lines"],
            &DockConfig::default(),
        );
        let first_height = rows[0].height;

        assert_eq!(row_index_at_y(first_height - 1, &rows), Some(0));
        assert_eq!(row_index_at_y(first_height, &rows), Some(1));
        assert_eq!(row_index_at_y(total_row_height(&rows), &rows), None);
        assert_eq!(row_index_at_scaled_y(first_height * 2, 2.0, &rows), Some(1));
    }
}
