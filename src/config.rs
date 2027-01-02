//! Dock configuration.
//!
//! Loads and saves user preferences from ~/.config/dock/config.json.
//! All UI parameters (colors, sizes, animations) are configurable.

use serde::{Deserialize, Serialize};
use std::fs;

/// Bound event-loop deadlines created from user-provided timeout settings.
const MAX_CONFIG_TIMEOUT_MS: u64 = 3_600_000;
/// Bound animation durations and scale multipliers from edited JSON values.
const MAX_CONFIG_FLOAT: f32 = 10.0;

fn get_config_dir() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    format!("{}/.config/dock", home)
}

fn get_config_path() -> String {
    format!("{}/config.json", get_config_dir())
}

/// Dock alignment anchor point
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum DockAnchor {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

/// Popup border style
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PopupBorderStyle {
    Full,
    #[default]
    Dashes,
    None,
}

/// Dock configuration settings.
///
/// Organized into logical sections:
/// - **Dock**: layout, appearance, hover, activity dashes
/// - **Animations**: click, bounce, minimize
/// - **Window List Popup**: sizes, colors, borders, PipeWire capture
/// - **Context Menu**: sizes, action colors
/// - **Timing**: fade-in durations, auto-close timeouts
/// - **Icon Badge**: notification indicators
/// - **Time Box**: date/time display (right side of dock)
/// - **Tray Box**: status icons and keyboard layout (left side of dock)
/// - **Desktop Grid**: Desktop-file grid line and icon appearance
/// - **Mounted Volumes Widget**: panel controls and mount refresh timing
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockConfig {
    // ═══════════════════════════════════════════════════════════
    // DOCK — Main dock layout and appearance
    // ═══════════════════════════════════════════════════════════
    /// The anchor point for the dock on the screen
    #[serde(default)]
    pub anchor: DockAnchor,
    /// Dock height in pixels (logical)
    #[serde(default = "default_dock_height")]
    pub dock_height: u32,
    /// Icon size in pixels
    #[serde(default = "default_icon_size")]
    pub icon_size: u32,
    /// Spacing between icons in pixels
    #[serde(default = "default_spacing")]
    pub spacing: u32,
    /// Margin from the anchored edge in pixels (floating dock)
    #[serde(default = "default_margin")]
    pub margin: i32,
    /// Dock background color in hex format (e.g., "#1D1C22")
    #[serde(default = "default_background_color")]
    pub background_color: String,
    /// Dock background transparency (0.0 = fully transparent, 1.0 = fully opaque)
    #[serde(default = "default_background_alpha")]
    pub background_alpha: f32,
    /// Dock border color in hex format (e.g., "#4C4954")
    #[serde(default = "default_border_color")]
    pub border_color: String,
    /// Dock border transparency (0.0 = fully transparent, 1.0 = fully opaque)
    #[serde(default = "default_border_alpha")]
    pub border_alpha: f32,
    /// Dock border radius in pixels (0 = square corners)
    #[serde(default = "default_border_radius")]
    pub border_radius: u32,

    // ── Dock hover ──
    /// Enable hover highlight outline on icons
    #[serde(default = "default_hover_highlight")]
    pub hover_highlight: bool,
    /// Hover highlight color in hex format (e.g., "#00E5FF")
    #[serde(default = "default_hover_color")]
    pub hover_color: String,
    /// Hover highlight border thickness in pixels
    #[serde(default = "default_hover_border_thickness")]
    pub hover_border_thickness: u32,

    // ── Dock activity dashes (running indicators) ──
    /// Dash color for focused/active apps in hex format.
    /// Default: #DC2626 (red) — matches the Minimize button color.
    #[serde(default = "default_dash_focused_color")]
    pub dash_focused_color: String,
    /// Dash color for inactive apps in hex format
    #[serde(default = "default_dash_inactive_color")]
    pub dash_inactive_color: String,
    /// Dash line thickness in pixels
    #[serde(default = "default_dash_thickness")]
    pub dash_thickness: u32,
    /// Dash segment length in pixels
    #[serde(default = "default_dash_segment_length")]
    pub dash_segment_length: u32,
    /// Dash gap length in pixels
    #[serde(default = "default_dash_gap_length")]
    pub dash_gap_length: u32,

    // ═══════════════════════════════════════════════════════════
    // ANIMATIONS — Icon click, bounce, and minimize effects
    // ═══════════════════════════════════════════════════════════

    // ── Click animation ──
    /// Enable click animation (scale up and back)
    #[serde(default = "default_click_animation")]
    pub click_animation: bool,
    /// Click animation scale factor (e.g., 1.15 = 115% size)
    #[serde(default = "default_click_animation_scale")]
    pub click_animation_scale: f32,
    /// Click animation scale-up duration in seconds
    #[serde(default = "default_click_animation_up_duration")]
    pub click_animation_up_duration: f32,
    /// Click animation scale-down duration in seconds
    #[serde(default = "default_click_animation_down_duration")]
    pub click_animation_down_duration: f32,

    // ── Bounce (launch) animation ──
    /// Enable bounce animation when launching apps
    #[serde(default = "default_bounce_animation")]
    pub bounce_animation: bool,
    /// Bounce animation scale factor (e.g., 1.2 = 120% size)
    #[serde(default = "default_bounce_animation_scale")]
    pub bounce_animation_scale: f32,
    /// Bounce animation duration in seconds
    #[serde(default = "default_bounce_animation_duration")]
    pub bounce_animation_duration: f32,

    // ── Minimize animation ──
    /// Minimize animation: scale factor (1.0 = no change, 0.7 = shrink to 70%)
    #[serde(default = "default_minimize_animation_scale")]
    pub minimize_animation_scale: f32,
    /// Minimize animation duration in seconds
    #[serde(default = "default_minimize_animation_duration")]
    pub minimize_animation_duration: f32,

    // ═══════════════════════════════════════════════════════════
    // WINDOW LIST POPUP — Window list popup sizes and styling
    // ═══════════════════════════════════════════════════════════

    // ── Window list sizes ──
    /// Popup window list width in pixels
    #[serde(default = "default_popup_width")]
    pub popup_width: u32,
    /// Popup row height in pixels
    #[serde(default = "default_popup_row_height")]
    pub popup_row_height: u32,
    /// Popup PipeWire capture frame height in pixels (logical)
    #[serde(default = "default_popup_frame_height")]
    pub popup_frame_height: u32,
    /// Popup font size in pixels
    #[serde(default = "default_popup_font_size")]
    pub popup_font_size: u32,
    /// Popup close button size in pixels
    #[serde(default = "default_popup_close_button_size")]
    pub popup_close_button_size: u32,
    /// Popup close-button background opacity (0.0 = transparent, 1.0 = opaque).
    #[serde(default = "default_popup_close_button_alpha")]
    pub popup_close_button_alpha: f32,
    /// Popup close-button corner radius in logical pixels.
    #[serde(default = "default_popup_close_button_radius")]
    pub popup_close_button_radius: u32,
    /// Popup text padding from left edge in pixels
    #[serde(default = "default_popup_text_padding")]
    pub popup_text_padding: u32,
    /// Popup row padding (top/bottom) in pixels
    #[serde(default = "default_popup_row_padding")]
    pub popup_row_padding: u32,
    /// Popup text truncation length (characters)
    #[serde(default = "default_popup_text_truncate")]
    pub popup_text_truncate: u32,
    /// Popup frame border thickness in pixels
    #[serde(default = "default_popup_frame_border")]
    pub popup_frame_border: u32,
    /// Popup preview frame background opacity (0.0 = transparent, 1.0 = opaque).
    #[serde(default = "default_popup_frame_bg_alpha")]
    pub popup_frame_bg_alpha: f32,
    /// Popup close button margin from right edge in pixels
    #[serde(default = "default_popup_close_button_margin")]
    pub popup_close_button_margin: u32,
    /// Window list popup text size multiplier relative to `popup_font_size`.
    /// A value of 1.2 means the window title text is 1.2× the base popup font size.
    #[serde(default = "default_popup_window_list_text_scale")]
    pub popup_window_list_text_scale: f32,
    /// Additional vertical shift for window-list labels, in logical pixels.
    /// Positive values move labels down; both render paths scale this value for the output scale.
    /// Keep the default at 5px to place labels three pixels lower than the former baseline.
    #[serde(default = "default_popup_window_list_text_offset_y")]
    pub popup_window_list_text_offset_y: i32,

    // ── Window list colors ──
    /// Popup background color in hex format (default: "#4A0000").
    #[serde(default = "default_popup_bg_color")]
    pub popup_bg_color: String,
    /// Window-list popup background opacity (0.0 = transparent, 1.0 = opaque).
    #[serde(default = "default_popup_bg_alpha")]
    pub popup_bg_alpha: f32,
    /// Popup window list text color in hex format.
    /// Default: #007AFF (blue) — matches the dashed block text color.
    #[serde(default = "default_popup_text_color")]
    pub popup_text_color: String,
    /// Popup row hover border color in hex format
    #[serde(default = "default_popup_hover_border_color")]
    pub popup_hover_border_color: String,
    /// Popup close button hover row highlight color in hex format
    #[serde(default = "default_popup_close_hover_color")]
    pub popup_close_hover_color: String,
    /// Popup close button default color in hex format (e.g., "#DC2626")
    #[serde(default = "default_popup_close_button_color")]
    pub popup_close_button_color: String,
    /// Popup close button hover color in hex format
    #[serde(default = "default_popup_close_button_hover_color")]
    pub popup_close_button_hover_color: String,
    /// Popup close button cross mark color in hex format
    #[serde(default = "default_popup_close_cross_color")]
    pub popup_close_cross_color: String,
    /// Popup frame background color in hex format (e.g., "#000000")
    #[serde(default = "default_popup_frame_bg_color")]
    pub popup_frame_bg_color: String,

    // ── Window list borders ──
    /// Popup border style: "full", "dashes", or "none"
    #[serde(default)]
    pub popup_border_style: PopupBorderStyle,
    /// Popup border color in hex format
    #[serde(default = "default_popup_border_color")]
    pub popup_border_color: String,
    /// Popup border dash gap size in pixels
    #[serde(default = "default_popup_dash_gap")]
    pub popup_dash_gap: u32,
    /// Popup outer-border thickness in logical pixels.
    #[serde(default = "default_popup_border_thickness")]
    pub popup_border_thickness: u32,
    /// Window-list hovered-row perimeter thickness in logical pixels.
    #[serde(default = "default_popup_hover_border_thickness")]
    pub popup_hover_border_thickness: u32,
    /// Inset of the window-list hovered-row perimeter from the row edge.
    #[serde(default = "default_popup_hover_border_inset")]
    pub popup_hover_border_inset: u32,

    // ── PipeWire capture ──
    /// PipeWire capture frame maximum quality cap (0.01–1.0).
    /// The frame is automatically downscaled to match the popup's display area.
    /// This value acts as an upper bound: even if the display area is large, the
    /// frame won't exceed `source × pipewire_scale_factor`. Set to 1.0 for full
    /// quality, or lower (e.g., 0.25) to cap memory usage for very large windows.
    /// Clamped to [0.01, 1.0] during config validation.
    #[serde(default = "default_pipewire_scale_factor")]
    pub pipewire_scale_factor: f32,

    /// Optional app ID aliases used during dock canonicalization.
    /// Keys are matched case-insensitively against normalized/raw window app IDs.
    /// Values should be canonical pinned app IDs.
    #[serde(default = "default_app_id_aliases")]
    pub app_id_aliases: std::collections::HashMap<String, String>,

    // ═══════════════════════════════════════════════════════════
    // CONTEXT MENU — Right-click menu sizes and action colors
    // ═══════════════════════════════════════════════════════════
    /// Context menu width in pixels
    #[serde(default = "default_context_menu_width")]
    pub context_menu_width: u32,
    /// Context menu row height in pixels
    #[serde(default = "default_context_menu_row_height")]
    pub context_menu_row_height: u32,
    /// Context-menu label padding from the left edge in logical pixels.
    #[serde(default = "default_context_menu_text_padding")]
    pub context_menu_text_padding: u32,
    /// Additional vertical shift for context-menu labels, in logical pixels.
    /// Positive values move labels down; both render paths scale this value for the output scale.
    /// Keep the default at 6px to preserve the established label alignment.
    #[serde(default = "default_context_menu_text_offset_y")]
    pub context_menu_text_offset_y: i32,
    /// Context menu text size multiplier relative to `popup_font_size`.
    /// A value of 1.2 means the context menu text is 1.2× the base popup font size.
    #[serde(default = "default_context_menu_text_scale")]
    pub context_menu_text_scale: f32,
    /// Context-menu hovered-row perimeter color in hex format.
    #[serde(default = "default_context_menu_hover_border_color")]
    pub context_menu_hover_border_color: String,
    /// Context-menu hovered-row perimeter thickness in logical pixels.
    #[serde(default = "default_context_menu_hover_border_thickness")]
    pub context_menu_hover_border_thickness: u32,
    /// Context menu background color in hex format.
    #[serde(default = "default_context_menu_bg_color")]
    pub context_menu_bg_color: String,
    /// Context-menu background opacity (0.0 = transparent, 1.0 = opaque).
    #[serde(default = "default_context_menu_bg_alpha")]
    pub context_menu_bg_alpha: f32,
    /// Context menu text color in hex format (default action text)
    #[serde(default = "default_context_menu_text_color")]
    pub context_menu_text_color: String,
    /// Context menu Focus action text color in hex format.
    /// Default: #00E5FF (cyan) — brings a window to front.
    #[serde(default = "default_popup_focus_color")]
    pub popup_focus_color: String,
    /// Context menu Unpin/TogglePin action text color in hex format.
    /// Default: #E6E664 (yellow) — toggles pin state.
    #[serde(default = "default_popup_unpin_color")]
    pub popup_unpin_color: String,
    /// Context menu Launch action text color in hex format.
    /// Default: #6495E6 (blue) — starts a new instance.
    #[serde(default = "default_popup_launch_color")]
    pub popup_launch_color: String,
    /// Context menu Quit/CloseApp action text color in hex format.
    /// Default: #E66464 (red) — closes the application.
    #[serde(default = "default_popup_quit_color")]
    pub popup_quit_color: String,

    // ═══════════════════════════════════════════════════════════
    // TIMING — Fade-in durations and auto-close timeouts
    // ═══════════════════════════════════════════════════════════
    /// Enable dock auto-hide fade animation. When enabled, the dock fades to
    /// reduced opacity after a period of inactivity, and only a thin trigger
    /// strip at the edge remains clickable. When disabled, the dock stays fully
    /// opaque and fully clickable at all times.
    #[serde(default = "default_auto_hide_enabled")]
    pub auto_hide_enabled: bool,
    /// Window list popup fade-in duration in seconds
    #[serde(default = "default_popup_fade_in")]
    pub popup_fade_in: f32,
    /// Context menu fade-in duration in seconds
    #[serde(default = "default_context_menu_fade_in")]
    pub context_menu_fade_in: f32,
    /// Window list popup auto-close timeout in milliseconds
    #[serde(default = "default_popup_timeout")]
    pub popup_timeout: u64,
    /// Context menu auto-close timeout in milliseconds
    #[serde(default = "default_context_menu_timeout")]
    pub context_menu_timeout: u64,
    /// Dock hard inactivity timeout in milliseconds (closes all popups)
    #[serde(default = "default_hard_timeout")]
    pub hard_timeout: u64,
    /// **FIX (v1.5.5)**: Cursor idle timeout in milliseconds — closes all popups
    /// when the cursor hasn't moved for this duration, regardless of cursor position.
    /// Replaced the 2-second hard idle timeout with border-based closing for the
    /// window list, but retained for the context menu and as a fallback.
    #[serde(default = "default_cursor_idle_timeout")]
    pub cursor_idle_timeout: u64,

    // ═══════════════════════════════════════════════════════════
    // ICON BADGE — Notification indicators on dock icons
    // ═══════════════════════════════════════════════════════════
    /// Badge notification number text color in hex format.
    /// Default: #00FF00 (green) — displayed on the red badge circle (#DC2626).
    #[serde(default = "default_badge_text_color")]
    pub badge_text_color: String,
    /// Badge background color in hex format
    #[serde(default = "default_badge_bg_color")]
    pub badge_bg_color: String,
    /// Badge font size in pixels
    #[serde(default = "default_badge_font_size")]
    pub badge_font_size: u32,

    // ═══════════════════════════════════════════════════════════
    // TIME BOX — Date/time display (right side of dock)
    // ═══════════════════════════════════════════════════════════
    /// Enable the date/time block widget floating to the right of the dock.
    /// The block displays the 12-hour time on the left and weekday/date on the right.
    #[serde(default = "default_date_time_block_enabled")]
    pub date_time_block_enabled: bool,
    /// Enable the dashed border around the date/time block.
    #[serde(default = "default_date_time_block_border_enabled")]
    pub date_time_block_border_enabled: bool,
    /// Date/time block width in logical pixels (48–512).
    #[serde(default = "default_date_time_block_width")]
    pub date_time_block_width: u32,
    /// Fraction of the date/time block width assigned to the clock column (0.2–0.8).
    #[serde(default = "default_date_time_block_time_column_ratio")]
    pub date_time_block_time_column_ratio: f32,
    /// Total horizontal inset deducted from each date/time text column, in logical pixels (0–64).
    #[serde(default = "default_date_time_block_column_padding")]
    pub date_time_block_column_padding: u32,
    /// Date/time block height in pixels (logical)
    #[serde(default = "default_date_time_block_height")]
    pub date_time_block_height: u32,
    /// Date/time block fill color in hex format; its default opacity is transparent.
    #[serde(default = "default_date_time_block_bg_color")]
    pub date_time_block_bg_color: String,
    /// Date/time block background opacity (0.0 = transparent, 1.0 = opaque); defaults to transparent.
    #[serde(default = "default_date_time_block_bg_alpha")]
    pub date_time_block_bg_alpha: f32,
    /// Date/time block border color in hex format
    #[serde(default = "default_date_time_block_border_color")]
    pub date_time_block_border_color: String,
    /// Date/time block border thickness in pixels
    #[serde(default = "default_date_time_block_border_thickness")]
    pub date_time_block_border_thickness: u32,
    /// Date/time block dash segment length in pixels
    #[serde(default = "default_date_time_block_dash_length")]
    pub date_time_block_dash_length: u32,
    /// Date/time block dash gap length in pixels
    #[serde(default = "default_date_time_block_gap_length")]
    pub date_time_block_gap_length: u32,
    /// Date/time block text color in hex format; defaults to white.
    #[serde(default = "default_date_time_block_text_color")]
    pub date_time_block_text_color: String,
    /// Date/time block time font size in points
    #[serde(default = "default_date_time_block_time_font_size")]
    pub date_time_block_time_font_size: u32,
    /// Font family used by the clock, defaulting to the bundled Noto Serif font.
    #[serde(default = "default_date_time_block_time_font_family")]
    pub date_time_block_time_font_family: String,
    /// Clock baseline position relative to the default dock-aligned baseline.
    #[serde(default = "default_date_time_block_time_text_y")]
    pub date_time_block_time_text_y: u32,
    /// Additional horizontal shift for the time label in logical pixels.
    #[serde(default = "default_date_time_block_time_offset_x")]
    pub date_time_block_time_offset_x: i32,
    /// Additional vertical shift for the time label, in logical pixels.
    /// Positive values move it down; this is separate from the configured base y-position.
    /// The default +11px retains the established dock-aligned baseline.
    #[serde(default = "default_date_time_block_time_offset_y")]
    pub date_time_block_time_offset_y: i32,
    /// Top-dock clock offset; `None` keeps legacy/default values compatible.
    #[serde(default)]
    pub date_time_block_top_time_offset_y: Option<i32>,
    /// Date/time block date font size in points
    #[serde(default = "default_date_time_block_date_font_size")]
    pub date_time_block_date_font_size: u32,
    /// Font family used by the weekday and date, defaulting to the bundled Noto Serif font.
    #[serde(default = "default_date_time_block_date_font_family")]
    pub date_time_block_date_font_family: String,
    /// Additional horizontal shift for both date labels in logical pixels.
    #[serde(default = "default_date_time_block_date_offset_x")]
    pub date_time_block_date_offset_x: i32,
    /// Additional vertical shift for both date labels in logical pixels.
    #[serde(default = "default_date_time_block_date_offset_y")]
    pub date_time_block_date_offset_y: i32,
    /// Date-row baseline offset in the right column (legacy JSON key: date_time_block_day_month_y).
    #[serde(default = "default_date_time_block_day_month_y")]
    pub date_time_block_day_month_y: u32,
    /// Weekday-row baseline offset relative to the dock-aligned clock baseline.
    #[serde(default = "default_date_time_block_year_y")]
    pub date_time_block_year_y: u32,
    /// Date/time block gap from the dock's right edge in pixels.
    #[serde(default = "default_date_time_block_gap_from_dock")]
    pub date_time_block_gap_from_dock: u32,
    /// Gap between the main dock and the separate system tray surface, in logical pixels.
    #[serde(default = "default_system_tray_gap_from_dock")]
    pub system_tray_gap_from_dock: u32,
    /// Show the interactive account row above the clock.
    #[serde(default = "default_date_time_block_account_enabled")]
    pub date_time_block_account_enabled: bool,
    /// Username font size in logical pixels.
    #[serde(default = "default_date_time_block_account_font_size")]
    pub date_time_block_account_font_size: u32,
    /// Additional horizontal shift for the account row in logical pixels.
    #[serde(default = "default_date_time_block_account_offset_x")]
    pub date_time_block_account_offset_x: i32,
    /// Additional vertical shift for the account row in logical pixels.
    #[serde(default = "default_date_time_block_account_offset_y")]
    pub date_time_block_account_offset_y: i32,
    /// Top-dock account-row offset; `None` keeps legacy/default values compatible.
    #[serde(default)]
    pub date_time_block_top_account_offset_y: Option<i32>,

    // ═══════════════════════════════════════════════════════════
    // TRAY BOX — Status icons and keyboard layout (left side)
    // ═══════════════════════════════════════════════════════════
    /// Enable the dashed block widget floating to the left of the dock.
    /// The block displays status icons and keyboard layout indicator.
    #[serde(default = "default_dashed_block_enabled")]
    pub dashed_block_enabled: bool,
    /// Dashed block width in pixels (logical)
    #[serde(default = "default_dashed_block_width")]
    pub dashed_block_width: u32,
    /// Dashed block height in pixels (logical)
    #[serde(default = "default_dashed_block_height")]
    pub dashed_block_height: u32,
    /// Dashed block border color in hex format
    #[serde(default = "default_dashed_block_border_color")]
    pub dashed_block_border_color: String,
    /// Dashed block border thickness in pixels
    #[serde(default = "default_dashed_block_border_thickness")]
    pub dashed_block_border_thickness: u32,
    /// Dashed block dash segment length in pixels
    #[serde(default = "default_dashed_block_dash_length")]
    pub dashed_block_dash_length: u32,
    /// Dashed block dash gap length in pixels
    #[serde(default = "default_dashed_block_gap_length")]
    pub dashed_block_gap_length: u32,
    /// Dashed block text color in hex format
    #[serde(default = "default_dashed_block_text_color")]
    pub dashed_block_text_color: String,
    /// Dashed block icon size in pixels
    #[serde(default = "default_dashed_block_icon_size")]
    pub dashed_block_icon_size: u32,
    /// Dashed block icon gap in pixels
    #[serde(default = "default_dashed_block_icon_gap")]
    pub dashed_block_icon_gap: u32,
    /// Dashed block icon row gap in pixels
    #[serde(default = "default_dashed_block_row_gap")]
    pub dashed_block_row_gap: u32,
    /// Dashed block top icon row y-position in pixels (from top)
    #[serde(default = "default_dashed_block_top_row_y")]
    pub dashed_block_top_row_y: u32,
    /// Dashed block row x-offset in pixels
    #[serde(default = "default_dashed_block_row_offset")]
    pub dashed_block_row_offset: u32,
    /// Dashed block keyboard layout font size in points
    #[serde(default = "default_dashed_block_kb_font_size")]
    pub dashed_block_kb_font_size: u32,
    /// Dashed block keyboard layout text (e.g., "ENG")
    #[serde(default = "default_dashed_block_kb_layout")]
    pub dashed_block_kb_layout: String,
    /// Additional vertical shift for the keyboard-layout label, in logical pixels.
    /// Positive values move it down; the CPU renderer scales this value for the output scale.
    /// Keep the default at 6px to preserve the established alignment with the icon row.
    #[serde(default = "default_dashed_block_kb_text_offset_y")]
    pub dashed_block_kb_text_offset_y: i32,
    /// Dashed block gap from the dock's left edge in pixels
    #[serde(default = "default_dashed_block_gap_from_dock")]
    pub dashed_block_gap_from_dock: u32,
    /// Gap between the main dock and the running-app grid, in logical pixels.
    #[serde(default = "default_running_apps_block_gap_from_dock")]
    pub running_apps_block_gap_from_dock: u32,

    // ── Running-app grid dashed border ──
    /// Show the dashed outline around the running-app grid.
    #[serde(default = "default_running_apps_block_border_enabled")]
    pub running_apps_block_border_enabled: bool,
    /// Running-app grid border color in hex format.
    #[serde(default = "default_running_apps_block_border_color")]
    pub running_apps_block_border_color: String,
    /// Running-app grid border thickness in logical pixels.
    #[serde(default = "default_running_apps_block_border_thickness")]
    pub running_apps_block_border_thickness: u32,
    /// Running-app grid dash segment length in logical pixels.
    #[serde(default = "default_running_apps_block_dash_length")]
    pub running_apps_block_dash_length: u32,
    /// Running-app grid gap between dash segments in logical pixels.
    #[serde(default = "default_running_apps_block_gap_length")]
    pub running_apps_block_gap_length: u32,

    // ── Desktop-file grid ──
    /// Show cell boundary lines on the full-screen Desktop grid.
    #[serde(default = "default_desktop_grid_lines_enabled")]
    pub desktop_grid_lines_enabled: bool,
    /// Desktop-grid line color in hex format.
    #[serde(default = "default_desktop_grid_line_color")]
    pub desktop_grid_line_color: String,
    /// Desktop-grid line opacity in the range 0–255.
    #[serde(default = "default_desktop_grid_line_alpha")]
    pub desktop_grid_line_alpha: u32,
    /// Base Desktop-file icon size in reference logical pixels.
    #[serde(default = "default_desktop_grid_icon_size")]
    pub desktop_grid_icon_size: u32,
    /// Marquee selection rectangle border color in hex format.
    #[serde(default = "default_desktop_grid_selection_border_color")]
    pub desktop_grid_selection_border_color: String,
    /// Marquee selection rectangle border opacity in the range 0–255.
    #[serde(default = "default_desktop_grid_selection_border_alpha")]
    pub desktop_grid_selection_border_alpha: u32,
    /// Drag destination rectangle border color in hex format.
    #[serde(default = "default_desktop_grid_drop_border_color")]
    pub desktop_grid_drop_border_color: String,
    /// Drag destination rectangle border opacity in the range 0–255.
    #[serde(default = "default_desktop_grid_drop_border_alpha")]
    pub desktop_grid_drop_border_alpha: u32,
    /// Shared marquee and drag destination border thickness in reference logical pixels.
    #[serde(default = "default_desktop_grid_rectangle_border_thickness")]
    pub desktop_grid_rectangle_border_thickness: u32,
    /// Shared rectangle dash length in reference logical pixels.
    #[serde(default = "default_desktop_grid_rectangle_dash_length")]
    pub desktop_grid_rectangle_dash_length: u32,
    /// Shared rectangle dash gap in reference logical pixels.
    #[serde(default = "default_desktop_grid_rectangle_dash_gap")]
    pub desktop_grid_rectangle_dash_gap: u32,
    /// Marquee selection fill color in hex format.
    #[serde(default = "default_desktop_grid_selection_fill_color")]
    pub desktop_grid_selection_fill_color: String,
    /// Marquee selection fill opacity in the range 0–255.
    #[serde(default = "default_desktop_grid_selection_fill_alpha")]
    pub desktop_grid_selection_fill_alpha: u32,

    /// Settings for the standalone mounted-volumes panel.
    #[serde(default)]
    pub mounted_volumes_widget: MountedVolumesWidgetConfig,
}

/// Appearance and refresh policy for the standalone mounted-volumes panel.
///
/// This object is nested under `mounted_volumes_widget` in the shared Dock
/// configuration file. Missing fields use these defaults for older configs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MountedVolumesWidgetConfig {
    /// Show a control that closes the standalone widget.
    pub close_button_enabled: bool,
    /// Show a control that immediately requests a fresh mount/capacity scan.
    pub refresh_button_enabled: bool,
    /// Header control width and height in logical pixels.
    pub button_size: u32,
    /// Gap between adjacent header controls in logical pixels.
    pub button_gap: u32,
    /// Default header-control fill color in `#RRGGBB` format.
    pub button_color: String,
    /// Header-control hover fill color in `#RRGGBB` format.
    pub button_hover_color: String,
    /// Automatic mount and capacity scan interval in milliseconds.
    pub refresh_interval_ms: u64,
}

impl Default for MountedVolumesWidgetConfig {
    fn default() -> Self {
        Self {
            close_button_enabled: true,
            refresh_button_enabled: true,
            button_size: 24,
            button_gap: 6,
            button_color: "#263244".to_owned(),
            button_hover_color: "#40536C".to_owned(),
            refresh_interval_ms: 1_000,
        }
    }
}

impl MountedVolumesWidgetConfig {
    /// Clamp button geometry, validate colors, and bound filesystem scan cadence.
    pub(crate) fn validate(self) -> Self {
        let defaults = Self::default();
        Self {
            close_button_enabled: self.close_button_enabled,
            refresh_button_enabled: self.refresh_button_enabled,
            button_size: DockConfig::validate_size(
                self.button_size,
                "mounted_volumes_widget.button_size",
                16,
                40,
                defaults.button_size,
            ),
            button_gap: self.button_gap.min(24),
            button_color: DockConfig::validate_color(
                &self.button_color,
                "mounted_volumes_widget.button_color",
                &defaults.button_color,
            ),
            button_hover_color: DockConfig::validate_color(
                &self.button_hover_color,
                "mounted_volumes_widget.button_hover_color",
                &defaults.button_hover_color,
            ),
            refresh_interval_ms: self.refresh_interval_ms.clamp(250, 60_000),
        }
    }
}

fn default_dock_height() -> u32 {
    60
}

fn default_icon_size() -> u32 {
    48
}

fn default_spacing() -> u32 {
    8
}

fn default_margin() -> i32 {
    10
}

fn default_hover_highlight() -> bool {
    true
}

fn default_click_animation() -> bool {
    true
}

fn default_hover_color() -> String {
    "#00E5FF".to_string()
}

fn default_dash_focused_color() -> String {
    // Match Minimize button color for visual consistency
    "#DC2626".to_string()
}

fn default_dash_inactive_color() -> String {
    "#9CA3AF".to_string()
}

fn default_click_animation_scale() -> f32 {
    1.10
}

fn default_click_animation_up_duration() -> f32 {
    0.30
}

fn default_click_animation_down_duration() -> f32 {
    0.30
}

fn default_bounce_animation_scale() -> f32 {
    1.2
}

fn default_bounce_animation_duration() -> f32 {
    0.8
}

fn default_bounce_animation() -> bool {
    true
}

fn default_minimize_animation_scale() -> f32 {
    0.85
}

fn default_minimize_animation_duration() -> f32 {
    0.8
}

fn default_background_color() -> String {
    "#1D1C22".to_string()
}

fn default_background_alpha() -> f32 {
    0.0
}

fn default_border_color() -> String {
    "#4C4954".to_string()
}

fn default_border_alpha() -> f32 {
    0.0
}

fn default_popup_width() -> u32 {
    320
}

fn default_popup_row_height() -> u32 {
    30
}

fn default_popup_frame_height() -> u32 {
    480
}

fn default_popup_font_size() -> u32 {
    14
}

fn default_popup_close_button_size() -> u32 {
    16
}
fn default_popup_close_button_alpha() -> f32 {
    0.5
}
fn default_popup_close_button_radius() -> u32 {
    4
}

fn default_popup_hover_border_color() -> String {
    "#6495E6".to_string()
}

fn default_popup_close_hover_color() -> String {
    "#DC3232".to_string()
}

fn default_popup_close_button_color() -> String {
    "#DC2626".to_string()
}

fn default_popup_close_button_hover_color() -> String {
    "#1919AE".to_string()
}

fn default_popup_close_cross_color() -> String {
    "#FFE6F6".to_string()
}

fn default_popup_frame_bg_color() -> String {
    "#000000".to_string()
}

/// Default color for popup window list text labels.
/// Blue (#007AFF) matches the dashed block text color.
fn default_popup_text_color() -> String {
    "#007AFF".to_string()
}

fn default_popup_border_color() -> String {
    "#6495E6".to_string()
}

/// Default text color for context menu Focus action item.
/// Cyan (#00E5FF) distinguishes the Focus action.
fn default_popup_focus_color() -> String {
    "#00E5FF".to_string()
}

/// Default text color for context menu Unpin/TogglePin action item.
/// Yellow (#E6E664) distinguishes the Unpin action.
fn default_popup_unpin_color() -> String {
    "#E6E664".to_string()
}

/// Default text color for context menu Launch action item.
/// Blue (#6495E6) distinguishes the Launch action.
fn default_popup_launch_color() -> String {
    "#6495E6".to_string()
}

/// Default text color for context menu Quit/CloseApp action item.
/// Red (#E66464) distinguishes the Quit action.
fn default_popup_quit_color() -> String {
    "#E66464".to_string()
}

fn default_border_radius() -> u32 {
    0
}
fn default_hover_border_thickness() -> u32 {
    2
}
fn default_dash_thickness() -> u32 {
    2
}
fn default_dash_segment_length() -> u32 {
    4
}
fn default_dash_gap_length() -> u32 {
    4
}
fn default_popup_text_padding() -> u32 {
    12
}
fn default_popup_row_padding() -> u32 {
    3
}
fn default_popup_text_truncate() -> u32 {
    22
}
fn default_popup_frame_border() -> u32 {
    4
}
fn default_popup_frame_bg_alpha() -> f32 {
    0.0
}
fn default_popup_close_button_margin() -> u32 {
    8
}
/// Default: 1.4 — window list text is 1.4× the base popup font size (20px at 14px base).
fn default_popup_window_list_text_scale() -> f32 {
    1.4
}
/// Default: +5 logical px — shifts window-list labels three pixels below the former baseline.
fn default_popup_window_list_text_offset_y() -> i32 {
    5
}
fn default_popup_dash_gap() -> u32 {
    4
}
fn default_popup_border_thickness() -> u32 {
    1
}
fn default_popup_hover_border_thickness() -> u32 {
    1
}
fn default_popup_hover_border_inset() -> u32 {
    1
}

fn default_popup_bg_color() -> String {
    "#4A0000".to_string()
}

fn default_popup_bg_alpha() -> f32 {
    0.0
}

fn default_context_menu_width() -> u32 {
    156
}
fn default_context_menu_row_height() -> u32 {
    29
}
fn default_context_menu_text_padding() -> u32 {
    default_popup_text_padding()
}
/// Default: +6 logical px — shifts context-menu labels down to the established visual baseline.
fn default_context_menu_text_offset_y() -> i32 {
    6
}
/// Default: 1.2 — context menu text is 1.2× the base popup font size (17px at 14px base).
fn default_context_menu_text_scale() -> f32 {
    1.2
}
fn default_context_menu_hover_border_color() -> String {
    default_popup_border_color()
}
fn default_context_menu_hover_border_thickness() -> u32 {
    1
}
fn default_context_menu_bg_color() -> String {
    "#4A0000".to_string()
}
fn default_context_menu_bg_alpha() -> f32 {
    0.0
}
fn default_context_menu_text_color() -> String {
    "#CCCCCC".to_string()
}
pub fn default_popup_fade_in() -> f32 {
    0.15
}
fn default_auto_hide_enabled() -> bool {
    false
}
fn default_context_menu_fade_in() -> f32 {
    0.25
}
fn default_popup_timeout() -> u64 {
    5000
}
fn default_context_menu_timeout() -> u64 {
    1000
}
fn default_hard_timeout() -> u64 {
    10000
}
/// **FIX (v1.5.5)**: Default cursor idle timeout is 2 seconds.
fn default_cursor_idle_timeout() -> u64 {
    2000
}
/// Default text color for icon badge notification numbers.
/// Green (#00FF00) provides high contrast against the red badge background.
fn default_badge_text_color() -> String {
    "#00FF00".to_string()
}
fn default_badge_bg_color() -> String {
    "#DC2626".to_string()
}
fn default_badge_font_size() -> u32 {
    10
}
fn default_pipewire_scale_factor() -> f32 {
    1.0
}

fn default_app_id_aliases() -> std::collections::HashMap<String, String> {
    std::collections::HashMap::new()
}

// === Date/time block widget defaults (right side of dock) ===

/// Default: true — the date/time block widget is enabled by default.
fn default_date_time_block_enabled() -> bool {
    true
}
/// Default: false — the dashed border is disabled by default.
fn default_date_time_block_border_enabled() -> bool {
    false
}
/// Default: 384px — gives the date column room to render the full date larger.
fn default_date_time_block_width() -> u32 {
    384
}
/// Default: 0.5 — split the date/time block evenly between the clock and details.
fn default_date_time_block_time_column_ratio() -> f32 {
    0.5
}
/// Default: 8 logical pixels of total horizontal inset for each text column.
fn default_date_time_block_column_padding() -> u32 {
    8
}
/// Default: 108px — 50% taller to accommodate the enlarged clock and two date rows.
fn default_date_time_block_height() -> u32 {
    108
}
/// Default: #000000 — fill color when background opacity is enabled.
fn default_date_time_block_bg_color() -> String {
    "#000000".to_string()
}
/// Default: 0.0 — leave the date/time widget background transparent.
fn default_date_time_block_bg_alpha() -> f32 {
    0.0
}
/// Default: #00FF00 (green) — matches the dock's text color scheme.
fn default_date_time_block_border_color() -> String {
    "#00FF00".to_string()
}
/// Default: 2px — visible border without overwhelming the content.
fn default_date_time_block_border_thickness() -> u32 {
    2
}
/// Default: 6px — each dash segment is 6 pixels long.
fn default_date_time_block_dash_length() -> u32 {
    6
}
/// Default: 4px — gap between dash segments.
fn default_date_time_block_gap_length() -> u32 {
    4
}
/// Default: #FFFFFF (white) — used for time, weekday, and date text.
fn default_date_time_block_text_color() -> String {
    "#FFFFFF".to_string()
}
/// Default: 48pt — 50% larger time display (HH:MM).
fn default_date_time_block_time_font_size() -> u32 {
    48
}
fn default_date_time_block_time_font_family() -> String {
    "Noto Serif".to_owned()
}
/// Default: 91px — combined with the default +11px offset, aligns the clock to dock icons.
fn default_date_time_block_time_text_y() -> u32 {
    91
}
fn default_date_time_block_time_offset_x() -> i32 {
    0
}
/// Default: +11 logical px — alignment correction in the larger layout.
fn default_date_time_block_time_offset_y() -> i32 {
    11
}
/// Default: 24pt — 50% larger date and weekday text.
fn default_date_time_block_date_font_size() -> u32 {
    24
}
fn default_date_time_block_date_font_family() -> String {
    "Noto Serif".to_owned()
}
fn default_date_time_block_date_offset_x() -> i32 {
    0
}
fn default_date_time_block_date_offset_y() -> i32 {
    0
}
/// Default: 78px — date baseline 24px above the dock-aligned clock.
fn default_date_time_block_day_month_y() -> u32 {
    78
}
/// Default: 98px — weekday baseline four pixels above the dock-aligned clock.
fn default_date_time_block_year_y() -> u32 {
    98
}
/// Default: 4px — gap from the dock's right edge to the date/time block.
fn default_date_time_block_gap_from_dock() -> u32 {
    4
}
fn default_system_tray_gap_from_dock() -> u32 {
    4
}
fn default_date_time_block_account_enabled() -> bool {
    true
}
fn default_date_time_block_account_font_size() -> u32 {
    24
}
fn default_date_time_block_account_offset_x() -> i32 {
    12
}
fn default_date_time_block_account_offset_y() -> i32 {
    24
}

// === Dashed block widget defaults (icons and keyboard layout, left side of dock) ===

/// Default: true — the dashed block widget is enabled by default.
fn default_dashed_block_enabled() -> bool {
    true
}
/// Default: 84px — fits the enlarged 2×2 icon grid and keyboard-layout flag.
fn default_dashed_block_width() -> u32 {
    84
}
/// Default: 56px — accommodates two rows of 20px icons and the keyboard flag.
fn default_dashed_block_height() -> u32 {
    56
}
/// Default: #00FF00 (green) — matches the dock's text color scheme.
fn default_dashed_block_border_color() -> String {
    "#00FF00".to_string()
}
/// Default: 2px — visible border without overwhelming the content.
fn default_dashed_block_border_thickness() -> u32 {
    2
}
/// Default: 6px — each dash segment is 6 pixels long.
fn default_dashed_block_dash_length() -> u32 {
    6
}
/// Default: 4px — gap between dash segments.
fn default_dashed_block_gap_length() -> u32 {
    4
}
/// Default: #007AFF (blue) — used for keyboard layout text.
fn default_dashed_block_text_color() -> String {
    "#007AFF".to_string()
}
/// Default: 20px — each status icon is 20×20 pixels, matching the flag height.
fn default_dashed_block_icon_size() -> u32 {
    20
}
/// Default: 4px — horizontal gap between icons in a row.
fn default_dashed_block_icon_gap() -> u32 {
    4
}
/// Default: 4px — vertical gap between icon rows.
fn default_dashed_block_row_gap() -> u32 {
    4
}
/// Default: 6px — inset for the enlarged top icon row.
fn default_dashed_block_top_row_y() -> u32 {
    6
}
/// Default: 16px — icon rows offset 16px to the right from center.
fn default_dashed_block_row_offset() -> u32 {
    16
}
/// Default: 12pt — smaller font for keyboard layout indicator.
fn default_dashed_block_kb_font_size() -> u32 {
    12
}
/// Default: "ENG" — placeholder keyboard layout text.
fn default_dashed_block_kb_layout() -> String {
    "ENG".to_string()
}
/// Default: +6 logical px — aligns the keyboard-layout label with the bottom icon row.
fn default_dashed_block_kb_text_offset_y() -> i32 {
    6
}
/// Default: 4px — gap from the dock's left edge to the block.
fn default_dashed_block_gap_from_dock() -> u32 {
    4
}
fn default_running_apps_block_gap_from_dock() -> u32 {
    4
}

// === Running-app grid border defaults ===

fn default_running_apps_block_border_enabled() -> bool {
    false
}
fn default_running_apps_block_border_color() -> String {
    default_dashed_block_border_color()
}
fn default_running_apps_block_border_thickness() -> u32 {
    default_dashed_block_border_thickness()
}
fn default_running_apps_block_dash_length() -> u32 {
    default_dashed_block_dash_length()
}
fn default_running_apps_block_gap_length() -> u32 {
    default_dashed_block_gap_length()
}

fn default_desktop_grid_lines_enabled() -> bool {
    false
}
fn default_desktop_grid_line_color() -> String {
    "#00FF00".to_string()
}
fn default_desktop_grid_line_alpha() -> u32 {
    150
}
fn default_desktop_grid_icon_size() -> u32 {
    12
}
fn default_desktop_grid_selection_border_color() -> String {
    "#69B1FF".to_string()
}
fn default_desktop_grid_selection_border_alpha() -> u32 {
    220
}
fn default_desktop_grid_drop_border_color() -> String {
    "#FFDC50".to_string()
}
fn default_desktop_grid_drop_border_alpha() -> u32 {
    150
}
fn default_desktop_grid_rectangle_border_thickness() -> u32 {
    1
}
fn default_desktop_grid_rectangle_dash_length() -> u32 {
    6
}
fn default_desktop_grid_rectangle_dash_gap() -> u32 {
    4
}
fn default_desktop_grid_selection_fill_color() -> String {
    "#488EE6".to_string()
}
fn default_desktop_grid_selection_fill_alpha() -> u32 {
    48
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            // Dock layout
            anchor: DockAnchor::default(),
            dock_height: default_dock_height(),
            icon_size: default_icon_size(),
            spacing: default_spacing(),
            margin: default_margin(),
            // Dock appearance
            background_color: default_background_color(),
            background_alpha: default_background_alpha(),
            border_color: default_border_color(),
            border_alpha: default_border_alpha(),
            border_radius: default_border_radius(),
            // Dock hover
            hover_highlight: default_hover_highlight(),
            hover_color: default_hover_color(),
            hover_border_thickness: default_hover_border_thickness(),
            // Dock activity dashes
            dash_focused_color: default_dash_focused_color(),
            dash_inactive_color: default_dash_inactive_color(),
            dash_thickness: default_dash_thickness(),
            dash_segment_length: default_dash_segment_length(),
            dash_gap_length: default_dash_gap_length(),
            // Click animation
            click_animation: default_click_animation(),
            click_animation_scale: default_click_animation_scale(),
            click_animation_up_duration: default_click_animation_up_duration(),
            click_animation_down_duration: default_click_animation_down_duration(),
            // Bounce animation
            bounce_animation: default_bounce_animation(),
            bounce_animation_scale: default_bounce_animation_scale(),
            bounce_animation_duration: default_bounce_animation_duration(),
            minimize_animation_scale: default_minimize_animation_scale(),
            minimize_animation_duration: default_minimize_animation_duration(),
            // Popup window list
            popup_width: default_popup_width(),
            popup_row_height: default_popup_row_height(),
            popup_frame_height: default_popup_frame_height(),
            popup_font_size: default_popup_font_size(),
            popup_close_button_size: default_popup_close_button_size(),
            popup_close_button_alpha: default_popup_close_button_alpha(),
            popup_close_button_radius: default_popup_close_button_radius(),
            popup_text_padding: default_popup_text_padding(),
            popup_row_padding: default_popup_row_padding(),
            popup_text_truncate: default_popup_text_truncate(),
            popup_frame_border: default_popup_frame_border(),
            popup_frame_bg_alpha: default_popup_frame_bg_alpha(),
            popup_close_button_margin: default_popup_close_button_margin(),
            popup_window_list_text_scale: default_popup_window_list_text_scale(),
            popup_window_list_text_offset_y: default_popup_window_list_text_offset_y(),
            // Window list colors
            popup_bg_color: default_popup_bg_color(),
            popup_bg_alpha: default_popup_bg_alpha(),
            popup_text_color: default_popup_text_color(),
            popup_hover_border_color: default_popup_hover_border_color(),
            popup_close_hover_color: default_popup_close_hover_color(),
            popup_close_button_color: default_popup_close_button_color(),
            popup_close_button_hover_color: default_popup_close_button_hover_color(),
            popup_close_cross_color: default_popup_close_cross_color(),
            popup_frame_bg_color: default_popup_frame_bg_color(),
            // Window list borders
            popup_border_style: PopupBorderStyle::default(),
            popup_border_color: default_popup_border_color(),
            popup_dash_gap: default_popup_dash_gap(),
            popup_border_thickness: default_popup_border_thickness(),
            popup_hover_border_thickness: default_popup_hover_border_thickness(),
            popup_hover_border_inset: default_popup_hover_border_inset(),
            // PipeWire capture
            pipewire_scale_factor: default_pipewire_scale_factor(),
            app_id_aliases: default_app_id_aliases(),
            // Context menu
            context_menu_width: default_context_menu_width(),
            context_menu_row_height: default_context_menu_row_height(),
            context_menu_text_padding: default_context_menu_text_padding(),
            context_menu_text_offset_y: default_context_menu_text_offset_y(),
            context_menu_text_scale: default_context_menu_text_scale(),
            context_menu_hover_border_color: default_context_menu_hover_border_color(),
            context_menu_hover_border_thickness: default_context_menu_hover_border_thickness(),
            context_menu_bg_color: default_context_menu_bg_color(),
            context_menu_bg_alpha: default_context_menu_bg_alpha(),
            context_menu_text_color: default_context_menu_text_color(),
            popup_focus_color: default_popup_focus_color(),
            popup_unpin_color: default_popup_unpin_color(),
            popup_launch_color: default_popup_launch_color(),
            popup_quit_color: default_popup_quit_color(),
            // Fade/timing
            auto_hide_enabled: default_auto_hide_enabled(),
            popup_fade_in: default_popup_fade_in(),
            context_menu_fade_in: default_context_menu_fade_in(),
            popup_timeout: default_popup_timeout(),
            context_menu_timeout: default_context_menu_timeout(),
            hard_timeout: default_hard_timeout(),
            // **FIX (v1.5.5)**: Cursor idle timeout for popup auto-close.
            cursor_idle_timeout: default_cursor_idle_timeout(),
            // Icon badge
            badge_text_color: default_badge_text_color(),
            badge_bg_color: default_badge_bg_color(),
            badge_font_size: default_badge_font_size(),
            // Date/time block widget (right side of dock)
            date_time_block_enabled: default_date_time_block_enabled(),
            date_time_block_border_enabled: default_date_time_block_border_enabled(),
            date_time_block_width: default_date_time_block_width(),
            date_time_block_time_column_ratio: default_date_time_block_time_column_ratio(),
            date_time_block_column_padding: default_date_time_block_column_padding(),
            date_time_block_height: default_date_time_block_height(),
            date_time_block_bg_color: default_date_time_block_bg_color(),
            date_time_block_bg_alpha: default_date_time_block_bg_alpha(),
            date_time_block_border_color: default_date_time_block_border_color(),
            date_time_block_border_thickness: default_date_time_block_border_thickness(),
            date_time_block_dash_length: default_date_time_block_dash_length(),
            date_time_block_gap_length: default_date_time_block_gap_length(),
            date_time_block_text_color: default_date_time_block_text_color(),
            date_time_block_time_font_size: default_date_time_block_time_font_size(),
            date_time_block_time_font_family: default_date_time_block_time_font_family(),
            date_time_block_time_text_y: default_date_time_block_time_text_y(),
            date_time_block_time_offset_x: default_date_time_block_time_offset_x(),
            date_time_block_time_offset_y: default_date_time_block_time_offset_y(),
            date_time_block_top_time_offset_y: None,
            date_time_block_date_font_size: default_date_time_block_date_font_size(),
            date_time_block_date_font_family: default_date_time_block_date_font_family(),
            date_time_block_date_offset_x: default_date_time_block_date_offset_x(),
            date_time_block_date_offset_y: default_date_time_block_date_offset_y(),
            date_time_block_day_month_y: default_date_time_block_day_month_y(),
            date_time_block_year_y: default_date_time_block_year_y(),
            date_time_block_gap_from_dock: default_date_time_block_gap_from_dock(),
            system_tray_gap_from_dock: default_system_tray_gap_from_dock(),
            date_time_block_account_enabled: default_date_time_block_account_enabled(),
            date_time_block_account_font_size: default_date_time_block_account_font_size(),
            date_time_block_account_offset_x: default_date_time_block_account_offset_x(),
            date_time_block_account_offset_y: default_date_time_block_account_offset_y(),
            date_time_block_top_account_offset_y: None,
            // Dashed block widget (icons and keyboard layout, left side of dock)
            dashed_block_enabled: default_dashed_block_enabled(),
            dashed_block_width: default_dashed_block_width(),
            dashed_block_height: default_dashed_block_height(),
            dashed_block_border_color: default_dashed_block_border_color(),
            dashed_block_border_thickness: default_dashed_block_border_thickness(),
            dashed_block_dash_length: default_dashed_block_dash_length(),
            dashed_block_gap_length: default_dashed_block_gap_length(),
            dashed_block_text_color: default_dashed_block_text_color(),
            dashed_block_icon_size: default_dashed_block_icon_size(),
            dashed_block_icon_gap: default_dashed_block_icon_gap(),
            dashed_block_row_gap: default_dashed_block_row_gap(),
            dashed_block_top_row_y: default_dashed_block_top_row_y(),
            dashed_block_row_offset: default_dashed_block_row_offset(),
            dashed_block_kb_font_size: default_dashed_block_kb_font_size(),
            dashed_block_kb_layout: default_dashed_block_kb_layout(),
            dashed_block_kb_text_offset_y: default_dashed_block_kb_text_offset_y(),
            dashed_block_gap_from_dock: default_dashed_block_gap_from_dock(),
            running_apps_block_gap_from_dock: default_running_apps_block_gap_from_dock(),
            // Running-app grid border
            running_apps_block_border_enabled: default_running_apps_block_border_enabled(),
            running_apps_block_border_color: default_running_apps_block_border_color(),
            running_apps_block_border_thickness: default_running_apps_block_border_thickness(),
            running_apps_block_dash_length: default_running_apps_block_dash_length(),
            running_apps_block_gap_length: default_running_apps_block_gap_length(),
            // Desktop-file grid appearance
            desktop_grid_lines_enabled: default_desktop_grid_lines_enabled(),
            desktop_grid_line_color: default_desktop_grid_line_color(),
            desktop_grid_line_alpha: default_desktop_grid_line_alpha(),
            desktop_grid_icon_size: default_desktop_grid_icon_size(),
            desktop_grid_selection_border_color: default_desktop_grid_selection_border_color(),
            desktop_grid_selection_border_alpha: default_desktop_grid_selection_border_alpha(),
            desktop_grid_drop_border_color: default_desktop_grid_drop_border_color(),
            desktop_grid_drop_border_alpha: default_desktop_grid_drop_border_alpha(),
            desktop_grid_rectangle_border_thickness:
                default_desktop_grid_rectangle_border_thickness(),
            desktop_grid_rectangle_dash_length: default_desktop_grid_rectangle_dash_length(),
            desktop_grid_rectangle_dash_gap: default_desktop_grid_rectangle_dash_gap(),
            desktop_grid_selection_fill_color: default_desktop_grid_selection_fill_color(),
            desktop_grid_selection_fill_alpha: default_desktop_grid_selection_fill_alpha(),
            mounted_volumes_widget: MountedVolumesWidgetConfig::default(),
        }
    }
}

impl DockConfig {
    /// Returns the configured clock vertical offset for the active dock anchor.
    ///
    /// Values are logical pixels. Top docks use their own optional offset and
    /// otherwise retain legacy custom values or the top-dock default.
    pub fn date_time_block_time_offset_y_for_anchor(&self) -> i32 {
        if self.anchor == DockAnchor::Top {
            self.date_time_block_top_time_offset_y.unwrap_or_else(|| {
                if self.date_time_block_time_offset_y == default_date_time_block_time_offset_y() {
                    -19
                } else {
                    self.date_time_block_time_offset_y
                }
            })
        } else {
            self.date_time_block_time_offset_y
        }
    }

    /// Returns the configured account-row vertical offset for the active dock anchor.
    ///
    /// Values are logical pixels. Top docks use their own optional offset and
    /// otherwise retain legacy custom values or the top-dock default.
    pub fn date_time_block_account_offset_y_for_anchor(&self) -> i32 {
        if self.anchor == DockAnchor::Top {
            self.date_time_block_top_account_offset_y
                .unwrap_or_else(|| {
                    if self.date_time_block_account_offset_y
                        == default_date_time_block_account_offset_y()
                    {
                        16
                    } else {
                        self.date_time_block_account_offset_y
                    }
                })
        } else {
            self.date_time_block_account_offset_y
        }
    }

    /// Returns the clock's rendered vertical offset, including side-dock placement.
    pub fn date_time_block_time_position_offset_y_for_anchor(&self) -> i32 {
        match &self.anchor {
            DockAnchor::Left => self
                .date_time_block_time_offset_y_for_anchor()
                .saturating_add(24),
            DockAnchor::Right => self
                .date_time_block_time_offset_y_for_anchor()
                .saturating_add(32),
            DockAnchor::Top | DockAnchor::Bottom => self.date_time_block_time_offset_y_for_anchor(),
        }
    }

    /// Returns the date column's rendered horizontal offset for the active dock anchor.
    pub fn date_time_block_date_position_offset_x_for_anchor(&self) -> i32 {
        self.date_time_block_date_offset_x
            .saturating_add(match &self.anchor {
                DockAnchor::Left => 12,
                DockAnchor::Right => 16,
                DockAnchor::Top | DockAnchor::Bottom => 0,
            })
    }

    /// Returns the date column's rendered vertical offset, including side-dock placement.
    pub fn date_time_block_date_position_offset_y_for_anchor(&self) -> i32 {
        match &self.anchor {
            DockAnchor::Left => self.date_time_block_date_offset_y.saturating_add(18),
            DockAnchor::Right => self.date_time_block_date_offset_y.saturating_add(20),
            DockAnchor::Top | DockAnchor::Bottom => self.date_time_block_date_offset_y,
        }
    }

    /// Returns the account row's rendered vertical offset, including side-dock placement.
    pub fn date_time_block_account_position_offset_y_for_anchor(&self) -> i32 {
        if self.anchor == DockAnchor::Left || self.anchor == DockAnchor::Right {
            self.date_time_block_account_offset_y_for_anchor()
                .saturating_add(20)
        } else {
            self.date_time_block_account_offset_y_for_anchor()
        }
    }

    /// Parse a hex color string like "#RRGGBB" or "RRGGBB" into (R, G, B) tuple.
    /// Returns None if the format is invalid.
    pub fn parse_hex_color_opt(hex: &str) -> Option<(u8, u8, u8)> {
        let hex = hex.trim_start_matches('#');
        if hex.len() == 6 {
            if let Ok(rgb) = u32::from_str_radix(hex, 16) {
                return Some((
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                ));
            }
        }

        None
    }

    /// Parse a hex color string like "#RRGGBB" or "RRGGBB" into (R, G, B) tuple
    pub fn parse_hex_color(hex: &str) -> (u8, u8, u8) {
        Self::parse_hex_color_opt(hex).unwrap_or((255, 255, 255))
    }

    /// Parse a hex color string into BGRA array for canvas rendering [B, G, R, A]
    pub fn parse_hex_color_bgra(hex: &str) -> [u8; 4] {
        let (r, g, b) = Self::parse_hex_color(hex);
        [b, g, r, 255]
    }

    /// Validate a color field, returning the default value if invalid
    fn validate_color(value: &str, _field: &str, default: &str) -> String {
        if Self::parse_hex_color_opt(value).is_some() {
            value.to_string()
        } else {
            default.to_string()
        }
    }

    fn validate_font_family(value: &str, default: &str) -> String {
        let value = value.trim();
        if value.is_empty() || value.chars().count() > 128 {
            default.to_owned()
        } else {
            value.to_owned()
        }
    }

    /// Validate a size field, clamping to reasonable bounds
    fn validate_size(value: u32, _field: &str, min: u32, max: u32, default: u32) -> u32 {
        if value == 0 && min > 0 {
            return default;
        }
        if value > max {
            max
        } else {
            value
        }
    }

    /// Validate an alpha value, clamping to [0.0, 1.0]
    fn validate_alpha(value: f32, _field: &str, default: f32) -> f32 {
        if value.is_nan() || value.is_infinite() {
            default
        } else {
            value.clamp(0.0, 1.0)
        }
    }

    /// Validate a positive duration/scale value and cap it to the UI-safe maximum.
    fn validate_positive_float(value: f32, _field: &str, default: f32) -> f32 {
        if value.is_nan() || value.is_infinite() || value <= 0.0 {
            default
        } else {
            value.min(MAX_CONFIG_FLOAT)
        }
    }

    fn validate_float_range(value: f32, min: f32, max: f32, default: f32) -> f32 {
        if value.is_finite() {
            value.clamp(min, max)
        } else {
            default
        }
    }

    /// Validate and fix all config values, returning a corrected config
    fn validate(self) -> Self {
        let default_cfg = Self::default();

        Self {
            // Dock layout
            anchor: self.anchor,
            dock_height: Self::validate_size(
                self.dock_height,
                "dock_height",
                20,
                200,
                default_cfg.dock_height,
            ),
            icon_size: Self::validate_size(
                self.icon_size,
                "icon_size",
                16,
                128,
                default_cfg.icon_size,
            ),
            spacing: self.spacing.min(128),
            margin: self.margin.clamp(-512, 512),

            // Dock appearance
            background_color: Self::validate_color(
                &self.background_color,
                "background_color",
                &default_cfg.background_color,
            ),
            background_alpha: Self::validate_alpha(
                self.background_alpha,
                "background_alpha",
                default_cfg.background_alpha,
            ),
            border_color: Self::validate_color(
                &self.border_color,
                "border_color",
                &default_cfg.border_color,
            ),
            border_alpha: Self::validate_alpha(
                self.border_alpha,
                "border_alpha",
                default_cfg.border_alpha,
            ),
            border_radius: self.border_radius.min(128),

            // Dock hover
            hover_highlight: self.hover_highlight,
            hover_color: Self::validate_color(
                &self.hover_color,
                "hover_color",
                &default_cfg.hover_color,
            ),
            hover_border_thickness: Self::validate_size(
                self.hover_border_thickness,
                "hover_border_thickness",
                1,
                10,
                default_cfg.hover_border_thickness,
            ),

            // Dock activity dashes
            dash_focused_color: Self::validate_color(
                &self.dash_focused_color,
                "dash_focused_color",
                &default_cfg.dash_focused_color,
            ),
            dash_inactive_color: Self::validate_color(
                &self.dash_inactive_color,
                "dash_inactive_color",
                &default_cfg.dash_inactive_color,
            ),
            dash_thickness: Self::validate_size(
                self.dash_thickness,
                "dash_thickness",
                1,
                10,
                default_cfg.dash_thickness,
            ),
            dash_segment_length: Self::validate_size(
                self.dash_segment_length,
                "dash_segment_length",
                1,
                50,
                default_cfg.dash_segment_length,
            ),
            dash_gap_length: Self::validate_size(
                self.dash_gap_length,
                "dash_gap_length",
                1,
                50,
                default_cfg.dash_gap_length,
            ),

            // Click animation
            click_animation: self.click_animation,
            click_animation_scale: Self::validate_positive_float(
                self.click_animation_scale,
                "click_animation_scale",
                default_cfg.click_animation_scale,
            ),
            click_animation_up_duration: Self::validate_positive_float(
                self.click_animation_up_duration,
                "click_animation_up_duration",
                default_cfg.click_animation_up_duration,
            ),
            click_animation_down_duration: Self::validate_positive_float(
                self.click_animation_down_duration,
                "click_animation_down_duration",
                default_cfg.click_animation_down_duration,
            ),

            // Bounce animation
            bounce_animation: self.bounce_animation,
            bounce_animation_scale: Self::validate_positive_float(
                self.bounce_animation_scale,
                "bounce_animation_scale",
                default_cfg.bounce_animation_scale,
            ),
            bounce_animation_duration: Self::validate_positive_float(
                self.bounce_animation_duration,
                "bounce_animation_duration",
                default_cfg.bounce_animation_duration,
            ),
            minimize_animation_scale: Self::validate_positive_float(
                self.minimize_animation_scale,
                "minimize_animation_scale",
                default_cfg.minimize_animation_scale,
            ),
            minimize_animation_duration: Self::validate_positive_float(
                self.minimize_animation_duration,
                "minimize_animation_duration",
                default_cfg.minimize_animation_duration,
            ),

            // Popup window list
            popup_width: Self::validate_size(
                self.popup_width,
                "popup_width",
                100,
                800,
                default_cfg.popup_width,
            ),
            popup_row_height: Self::validate_size(
                self.popup_row_height,
                "popup_row_height",
                16,
                80,
                default_cfg.popup_row_height,
            ),
            popup_frame_height: Self::validate_size(
                self.popup_frame_height,
                "popup_frame_height",
                50,
                500,
                default_cfg.popup_frame_height,
            ),
            popup_font_size: Self::validate_size(
                self.popup_font_size,
                "popup_font_size",
                8,
                32,
                default_cfg.popup_font_size,
            ),
            popup_close_button_size: Self::validate_size(
                self.popup_close_button_size,
                "popup_close_button_size",
                8,
                40,
                default_cfg.popup_close_button_size,
            ),
            popup_close_button_alpha: Self::validate_alpha(
                self.popup_close_button_alpha,
                "popup_close_button_alpha",
                default_cfg.popup_close_button_alpha,
            ),
            popup_close_button_radius: Self::validate_size(
                self.popup_close_button_radius,
                "popup_close_button_radius",
                0,
                20,
                default_cfg.popup_close_button_radius,
            ),
            popup_text_padding: self.popup_text_padding.min(128),
            popup_row_padding: self.popup_row_padding.min(80),
            popup_text_truncate: Self::validate_size(
                self.popup_text_truncate,
                "popup_text_truncate",
                5,
                100,
                default_cfg.popup_text_truncate,
            ),
            popup_frame_border: self.popup_frame_border.min(8),
            popup_frame_bg_alpha: Self::validate_alpha(
                self.popup_frame_bg_alpha,
                "popup_frame_bg_alpha",
                default_cfg.popup_frame_bg_alpha,
            ),
            popup_close_button_margin: self.popup_close_button_margin.min(128),
            popup_window_list_text_scale: Self::validate_positive_float(
                self.popup_window_list_text_scale,
                "popup_window_list_text_scale",
                default_cfg.popup_window_list_text_scale,
            ),
            popup_window_list_text_offset_y: self.popup_window_list_text_offset_y.clamp(-128, 128),

            // Window list colors
            popup_bg_color: Self::validate_color(
                &self.popup_bg_color,
                "popup_bg_color",
                &default_cfg.popup_bg_color,
            ),
            popup_bg_alpha: Self::validate_alpha(
                self.popup_bg_alpha,
                "popup_bg_alpha",
                default_cfg.popup_bg_alpha,
            ),
            popup_text_color: Self::validate_color(
                &self.popup_text_color,
                "popup_text_color",
                &default_cfg.popup_text_color,
            ),
            popup_hover_border_color: Self::validate_color(
                &self.popup_hover_border_color,
                "popup_hover_border_color",
                &default_cfg.popup_hover_border_color,
            ),
            popup_close_hover_color: Self::validate_color(
                &self.popup_close_hover_color,
                "popup_close_hover_color",
                &default_cfg.popup_close_hover_color,
            ),
            popup_close_button_color: Self::validate_color(
                &self.popup_close_button_color,
                "popup_close_button_color",
                &default_cfg.popup_close_button_color,
            ),
            popup_close_button_hover_color: Self::validate_color(
                &self.popup_close_button_hover_color,
                "popup_close_button_hover_color",
                &default_cfg.popup_close_button_hover_color,
            ),
            popup_close_cross_color: Self::validate_color(
                &self.popup_close_cross_color,
                "popup_close_cross_color",
                &default_cfg.popup_close_cross_color,
            ),
            popup_frame_bg_color: Self::validate_color(
                &self.popup_frame_bg_color,
                "popup_frame_bg_color",
                &default_cfg.popup_frame_bg_color,
            ),
            popup_border_style: self.popup_border_style,
            popup_border_color: Self::validate_color(
                &self.popup_border_color,
                "popup_border_color",
                &default_cfg.popup_border_color,
            ),
            popup_dash_gap: self.popup_dash_gap.min(50),
            popup_border_thickness: Self::validate_size(
                self.popup_border_thickness,
                "popup_border_thickness",
                1,
                8,
                default_cfg.popup_border_thickness,
            ),
            popup_hover_border_thickness: Self::validate_size(
                self.popup_hover_border_thickness,
                "popup_hover_border_thickness",
                1,
                8,
                default_cfg.popup_hover_border_thickness,
            ),
            popup_hover_border_inset: Self::validate_size(
                self.popup_hover_border_inset,
                "popup_hover_border_inset",
                0,
                8,
                default_cfg.popup_hover_border_inset,
            ),

            // PipeWire capture
            pipewire_scale_factor: Self::validate_float_range(
                self.pipewire_scale_factor,
                0.01,
                1.0,
                default_cfg.pipewire_scale_factor,
            ),
            app_id_aliases: self.app_id_aliases.clone(),

            // Context menu
            context_menu_width: Self::validate_size(
                self.context_menu_width,
                "context_menu_width",
                80,
                400,
                default_cfg.context_menu_width,
            ),
            context_menu_row_height: Self::validate_size(
                self.context_menu_row_height,
                "context_menu_row_height",
                16,
                60,
                default_cfg.context_menu_row_height,
            ),
            context_menu_text_padding: Self::validate_size(
                self.context_menu_text_padding,
                "context_menu_text_padding",
                0,
                64,
                default_cfg.context_menu_text_padding,
            ),
            context_menu_text_offset_y: self.context_menu_text_offset_y.clamp(-128, 128),
            context_menu_text_scale: Self::validate_positive_float(
                self.context_menu_text_scale,
                "context_menu_text_scale",
                default_cfg.context_menu_text_scale,
            ),
            context_menu_hover_border_color: Self::validate_color(
                &self.context_menu_hover_border_color,
                "context_menu_hover_border_color",
                &default_cfg.context_menu_hover_border_color,
            ),
            context_menu_hover_border_thickness: Self::validate_size(
                self.context_menu_hover_border_thickness,
                "context_menu_hover_border_thickness",
                1,
                8,
                default_cfg.context_menu_hover_border_thickness,
            ),
            context_menu_bg_color: Self::validate_color(
                &self.context_menu_bg_color,
                "context_menu_bg_color",
                &default_cfg.context_menu_bg_color,
            ),
            context_menu_bg_alpha: Self::validate_alpha(
                self.context_menu_bg_alpha,
                "context_menu_bg_alpha",
                default_cfg.context_menu_bg_alpha,
            ),
            context_menu_text_color: Self::validate_color(
                &self.context_menu_text_color,
                "context_menu_text_color",
                &default_cfg.context_menu_text_color,
            ),
            popup_focus_color: Self::validate_color(
                &self.popup_focus_color,
                "popup_focus_color",
                &default_cfg.popup_focus_color,
            ),
            popup_unpin_color: Self::validate_color(
                &self.popup_unpin_color,
                "popup_unpin_color",
                &default_cfg.popup_unpin_color,
            ),
            popup_launch_color: Self::validate_color(
                &self.popup_launch_color,
                "popup_launch_color",
                &default_cfg.popup_launch_color,
            ),
            popup_quit_color: Self::validate_color(
                &self.popup_quit_color,
                "popup_quit_color",
                &default_cfg.popup_quit_color,
            ),

            // Fade/timing
            auto_hide_enabled: self.auto_hide_enabled,
            popup_fade_in: Self::validate_positive_float(
                self.popup_fade_in,
                "popup_fade_in",
                default_cfg.popup_fade_in,
            ),
            context_menu_fade_in: Self::validate_positive_float(
                self.context_menu_fade_in,
                "context_menu_fade_in",
                default_cfg.context_menu_fade_in,
            ),
            popup_timeout: if self.popup_timeout == 0 {
                default_cfg.popup_timeout
            } else {
                self.popup_timeout.min(MAX_CONFIG_TIMEOUT_MS)
            },
            context_menu_timeout: if self.context_menu_timeout == 0 {
                default_cfg.context_menu_timeout
            } else {
                self.context_menu_timeout.min(MAX_CONFIG_TIMEOUT_MS)
            },
            hard_timeout: if self.hard_timeout == 0 {
                default_cfg.hard_timeout
            } else {
                self.hard_timeout.min(MAX_CONFIG_TIMEOUT_MS)
            },
            // **FIX (v1.5.5)**: Cursor idle timeout merge with fallback to default.
            cursor_idle_timeout: if self.cursor_idle_timeout == 0 {
                default_cfg.cursor_idle_timeout
            } else {
                self.cursor_idle_timeout.min(MAX_CONFIG_TIMEOUT_MS)
            },

            // Icon badge
            badge_text_color: Self::validate_color(
                &self.badge_text_color,
                "badge_text_color",
                &default_cfg.badge_text_color,
            ),
            badge_bg_color: Self::validate_color(
                &self.badge_bg_color,
                "badge_bg_color",
                &default_cfg.badge_bg_color,
            ),
            badge_font_size: Self::validate_size(
                self.badge_font_size,
                "badge_font_size",
                6,
                24,
                default_cfg.badge_font_size,
            ),

            // Date/time block widget (right side of dock)
            date_time_block_enabled: self.date_time_block_enabled,
            date_time_block_border_enabled: self.date_time_block_border_enabled,
            date_time_block_width: Self::validate_size(
                self.date_time_block_width,
                "date_time_block_width",
                48,
                512,
                default_cfg.date_time_block_width,
            ),
            date_time_block_time_column_ratio: Self::validate_float_range(
                self.date_time_block_time_column_ratio,
                0.2,
                0.8,
                default_cfg.date_time_block_time_column_ratio,
            ),
            date_time_block_column_padding: Self::validate_size(
                self.date_time_block_column_padding,
                "date_time_block_column_padding",
                0,
                64,
                default_cfg.date_time_block_column_padding,
            ),
            date_time_block_height: Self::validate_size(
                self.date_time_block_height,
                "date_time_block_height",
                32,
                256,
                default_cfg.date_time_block_height,
            ),
            date_time_block_bg_color: Self::validate_color(
                &self.date_time_block_bg_color,
                "date_time_block_bg_color",
                &default_cfg.date_time_block_bg_color,
            ),
            date_time_block_bg_alpha: Self::validate_alpha(
                self.date_time_block_bg_alpha,
                "date_time_block_bg_alpha",
                default_cfg.date_time_block_bg_alpha,
            ),
            date_time_block_border_color: Self::validate_color(
                &self.date_time_block_border_color,
                "date_time_block_border_color",
                &default_cfg.date_time_block_border_color,
            ),
            date_time_block_border_thickness: Self::validate_size(
                self.date_time_block_border_thickness,
                "date_time_block_border_thickness",
                1,
                8,
                default_cfg.date_time_block_border_thickness,
            ),
            date_time_block_dash_length: Self::validate_size(
                self.date_time_block_dash_length,
                "date_time_block_dash_length",
                1,
                20,
                default_cfg.date_time_block_dash_length,
            ),
            date_time_block_gap_length: Self::validate_size(
                self.date_time_block_gap_length,
                "date_time_block_gap_length",
                1,
                20,
                default_cfg.date_time_block_gap_length,
            ),
            date_time_block_text_color: Self::validate_color(
                &self.date_time_block_text_color,
                "date_time_block_text_color",
                &default_cfg.date_time_block_text_color,
            ),
            date_time_block_time_font_size: Self::validate_size(
                self.date_time_block_time_font_size,
                "date_time_block_time_font_size",
                8,
                64,
                default_cfg.date_time_block_time_font_size,
            ),
            date_time_block_time_font_family: Self::validate_font_family(
                &self.date_time_block_time_font_family,
                &default_cfg.date_time_block_time_font_family,
            ),
            date_time_block_time_text_y: self.date_time_block_time_text_y.min(512),
            date_time_block_time_offset_x: self.date_time_block_time_offset_x.clamp(-128, 128),
            date_time_block_time_offset_y: self.date_time_block_time_offset_y.clamp(-128, 128),
            date_time_block_top_time_offset_y: self
                .date_time_block_top_time_offset_y
                .map(|value| value.clamp(-128, 128)),
            date_time_block_date_font_size: Self::validate_size(
                self.date_time_block_date_font_size,
                "date_time_block_date_font_size",
                8,
                32,
                default_cfg.date_time_block_date_font_size,
            ),
            date_time_block_date_font_family: Self::validate_font_family(
                &self.date_time_block_date_font_family,
                &default_cfg.date_time_block_date_font_family,
            ),
            date_time_block_date_offset_x: self.date_time_block_date_offset_x.clamp(-128, 128),
            date_time_block_date_offset_y: self.date_time_block_date_offset_y.clamp(-128, 128),
            date_time_block_day_month_y: self.date_time_block_day_month_y.min(512),
            date_time_block_year_y: self.date_time_block_year_y.min(512),
            date_time_block_gap_from_dock: self.date_time_block_gap_from_dock.min(512),
            system_tray_gap_from_dock: self.system_tray_gap_from_dock.min(512),
            date_time_block_account_enabled: self.date_time_block_account_enabled,
            date_time_block_account_font_size: Self::validate_size(
                self.date_time_block_account_font_size,
                "date_time_block_account_font_size",
                8,
                32,
                default_cfg.date_time_block_account_font_size,
            ),
            date_time_block_account_offset_x: self.date_time_block_account_offset_x.clamp(-32, 32),
            date_time_block_account_offset_y: self.date_time_block_account_offset_y.clamp(-32, 32),
            date_time_block_top_account_offset_y: self
                .date_time_block_top_account_offset_y
                .map(|value| value.clamp(-32, 32)),

            // Dashed block widget (icons and keyboard layout, left side of dock)
            dashed_block_enabled: self.dashed_block_enabled,
            dashed_block_width: Self::validate_size(
                self.dashed_block_width,
                "dashed_block_width",
                32,
                256,
                default_cfg.dashed_block_width,
            ),
            dashed_block_height: Self::validate_size(
                self.dashed_block_height,
                "dashed_block_height",
                32,
                256,
                default_cfg.dashed_block_height,
            ),
            dashed_block_border_color: Self::validate_color(
                &self.dashed_block_border_color,
                "dashed_block_border_color",
                &default_cfg.dashed_block_border_color,
            ),
            dashed_block_border_thickness: Self::validate_size(
                self.dashed_block_border_thickness,
                "dashed_block_border_thickness",
                1,
                8,
                default_cfg.dashed_block_border_thickness,
            ),
            dashed_block_dash_length: Self::validate_size(
                self.dashed_block_dash_length,
                "dashed_block_dash_length",
                1,
                20,
                default_cfg.dashed_block_dash_length,
            ),
            dashed_block_gap_length: Self::validate_size(
                self.dashed_block_gap_length,
                "dashed_block_gap_length",
                1,
                20,
                default_cfg.dashed_block_gap_length,
            ),
            dashed_block_text_color: Self::validate_color(
                &self.dashed_block_text_color,
                "dashed_block_text_color",
                &default_cfg.dashed_block_text_color,
            ),
            dashed_block_icon_size: Self::validate_size(
                self.dashed_block_icon_size,
                "dashed_block_icon_size",
                8,
                32,
                default_cfg.dashed_block_icon_size,
            ),
            dashed_block_icon_gap: self.dashed_block_icon_gap.min(128),
            dashed_block_row_gap: self.dashed_block_row_gap.min(128),
            dashed_block_top_row_y: self.dashed_block_top_row_y.min(512),
            dashed_block_row_offset: self.dashed_block_row_offset.min(512),
            dashed_block_kb_font_size: Self::validate_size(
                self.dashed_block_kb_font_size,
                "dashed_block_kb_font_size",
                6,
                24,
                default_cfg.dashed_block_kb_font_size,
            ),
            dashed_block_kb_layout: self.dashed_block_kb_layout,
            dashed_block_kb_text_offset_y: self.dashed_block_kb_text_offset_y.clamp(-128, 128),
            dashed_block_gap_from_dock: self.dashed_block_gap_from_dock.min(512),
            running_apps_block_gap_from_dock: self.running_apps_block_gap_from_dock.min(512),
            // Running-app grid border
            running_apps_block_border_enabled: self.running_apps_block_border_enabled,
            running_apps_block_border_color: Self::validate_color(
                &self.running_apps_block_border_color,
                "running_apps_block_border_color",
                &default_cfg.running_apps_block_border_color,
            ),
            running_apps_block_border_thickness: Self::validate_size(
                self.running_apps_block_border_thickness,
                "running_apps_block_border_thickness",
                1,
                8,
                default_cfg.running_apps_block_border_thickness,
            ),
            running_apps_block_dash_length: Self::validate_size(
                self.running_apps_block_dash_length,
                "running_apps_block_dash_length",
                1,
                20,
                default_cfg.running_apps_block_dash_length,
            ),
            running_apps_block_gap_length: Self::validate_size(
                self.running_apps_block_gap_length,
                "running_apps_block_gap_length",
                1,
                20,
                default_cfg.running_apps_block_gap_length,
            ),
            // Desktop-file grid appearance
            desktop_grid_lines_enabled: self.desktop_grid_lines_enabled,
            desktop_grid_line_color: Self::validate_color(
                &self.desktop_grid_line_color,
                "desktop_grid_line_color",
                &default_cfg.desktop_grid_line_color,
            ),
            desktop_grid_line_alpha: Self::validate_size(
                self.desktop_grid_line_alpha,
                "desktop_grid_line_alpha",
                0,
                255,
                default_cfg.desktop_grid_line_alpha,
            ),
            desktop_grid_icon_size: if self.desktop_grid_icon_size == 0 {
                default_cfg.desktop_grid_icon_size
            } else {
                self.desktop_grid_icon_size.clamp(4, 48)
            },
            desktop_grid_selection_border_color: Self::validate_color(
                &self.desktop_grid_selection_border_color,
                "desktop_grid_selection_border_color",
                &default_cfg.desktop_grid_selection_border_color,
            ),
            desktop_grid_selection_border_alpha: Self::validate_size(
                self.desktop_grid_selection_border_alpha,
                "desktop_grid_selection_border_alpha",
                0,
                255,
                default_cfg.desktop_grid_selection_border_alpha,
            ),
            desktop_grid_drop_border_color: Self::validate_color(
                &self.desktop_grid_drop_border_color,
                "desktop_grid_drop_border_color",
                &default_cfg.desktop_grid_drop_border_color,
            ),
            desktop_grid_drop_border_alpha: Self::validate_size(
                self.desktop_grid_drop_border_alpha,
                "desktop_grid_drop_border_alpha",
                0,
                255,
                default_cfg.desktop_grid_drop_border_alpha,
            ),
            desktop_grid_rectangle_border_thickness: Self::validate_size(
                self.desktop_grid_rectangle_border_thickness,
                "desktop_grid_rectangle_border_thickness",
                1,
                8,
                default_cfg.desktop_grid_rectangle_border_thickness,
            ),
            desktop_grid_rectangle_dash_length: Self::validate_size(
                self.desktop_grid_rectangle_dash_length,
                "desktop_grid_rectangle_dash_length",
                1,
                20,
                default_cfg.desktop_grid_rectangle_dash_length,
            ),
            desktop_grid_rectangle_dash_gap: Self::validate_size(
                self.desktop_grid_rectangle_dash_gap,
                "desktop_grid_rectangle_dash_gap",
                1,
                20,
                default_cfg.desktop_grid_rectangle_dash_gap,
            ),
            desktop_grid_selection_fill_color: Self::validate_color(
                &self.desktop_grid_selection_fill_color,
                "desktop_grid_selection_fill_color",
                &default_cfg.desktop_grid_selection_fill_color,
            ),
            desktop_grid_selection_fill_alpha: Self::validate_size(
                self.desktop_grid_selection_fill_alpha,
                "desktop_grid_selection_fill_alpha",
                0,
                255,
                default_cfg.desktop_grid_selection_fill_alpha,
            ),
            mounted_volumes_widget: self.mounted_volumes_widget.validate(),
        }
    }

    fn migrate_legacy_popup_background_colors(&mut self) {
        if self.popup_bg_color.eq_ignore_ascii_case("#000000") {
            self.popup_bg_color = default_popup_bg_color();
        }
        if self.context_menu_bg_color.eq_ignore_ascii_case("#000000") {
            self.context_menu_bg_color = default_context_menu_bg_color();
        }
        if self.popup_bg_color.eq_ignore_ascii_case("#4A0000") && self.popup_bg_alpha == 1.0 {
            self.popup_bg_alpha = default_popup_bg_alpha();
        }
        if self.context_menu_bg_color.eq_ignore_ascii_case("#4A0000")
            && self.context_menu_bg_alpha == 1.0
        {
            self.context_menu_bg_alpha = default_context_menu_bg_alpha();
        }
        if self.popup_frame_bg_color.eq_ignore_ascii_case("#000000")
            && self.popup_frame_bg_alpha == 1.0
        {
            self.popup_frame_bg_alpha = default_popup_frame_bg_alpha();
        }
    }

    fn migrate_legacy_context_menu_width(&mut self) {
        if self.context_menu_width == 144 {
            self.context_menu_width = default_context_menu_width();
        }
    }

    fn migrate_legacy_popup_text_offset(&mut self) {
        if self.popup_window_list_text_offset_y == 2 {
            self.popup_window_list_text_offset_y = default_popup_window_list_text_offset_y();
        }
    }

    fn migrate_legacy_date_time_font_families(&mut self) {
        if matches!(
            self.date_time_block_time_font_family.as_str(),
            "7LED"
                | "Final Draft"
                | "Karmatic Arcade"
                | "Pixel Gamer Personal use"
                | "Typo Draft Demo"
        ) {
            self.date_time_block_time_font_family = default_date_time_block_time_font_family();
        }
        if matches!(
            self.date_time_block_date_font_family.as_str(),
            "Final Draft"
                | "Karmatic Arcade"
                | "Polarized"
                | "Typo Draft Demo"
                | "Pixel Gamer Personal use"
        ) {
            self.date_time_block_date_font_family = default_date_time_block_date_font_family();
        }
    }

    fn migrate_legacy_date_time_block_layout(&mut self) {
        let legacy_transparent_black_background = self
            .date_time_block_bg_color
            .eq_ignore_ascii_case("#000000")
            && self.date_time_block_bg_alpha == 0.0;
        if legacy_transparent_black_background
            && (self
                .date_time_block_text_color
                .eq_ignore_ascii_case("#007AFF")
                || self
                    .date_time_block_text_color
                    .eq_ignore_ascii_case("#000000"))
        {
            self.date_time_block_text_color = default_date_time_block_text_color();
        }
        if self
            .date_time_block_bg_color
            .eq_ignore_ascii_case("#000000")
            && self.date_time_block_bg_alpha == 1.0
            && self
                .date_time_block_text_color
                .eq_ignore_ascii_case("#FFFFFF")
        {
            self.date_time_block_bg_alpha = default_date_time_block_bg_alpha();
        }
        if self.date_time_block_width == 128
            || self.date_time_block_width == 104
            || self.date_time_block_width == 192
        {
            self.date_time_block_width = default_date_time_block_width();
        }
        if self.date_time_block_width == 320
            && self.date_time_block_height == default_date_time_block_height()
            && self.date_time_block_time_font_size == default_date_time_block_time_font_size()
            && (self.date_time_block_time_text_y == default_date_time_block_time_text_y()
                || self.date_time_block_time_text_y == 64
                || self.date_time_block_time_text_y == 53)
            && self.date_time_block_time_offset_y == default_date_time_block_time_offset_y()
            && self.date_time_block_date_font_size == default_date_time_block_date_font_size()
            && matches!(self.date_time_block_day_month_y, 73 | 78 | 79)
            && matches!(self.date_time_block_year_y, 102 | 103)
        {
            self.date_time_block_width = default_date_time_block_width();
        }
        if self.date_time_block_height == 72 || self.date_time_block_height == 62 {
            self.date_time_block_height = default_date_time_block_height();
        }
        if self.date_time_block_time_font_size == 32 {
            self.date_time_block_time_font_size = default_date_time_block_time_font_size();
        }
        if self.date_time_block_time_offset_y == 7 {
            self.date_time_block_time_offset_y = default_date_time_block_time_offset_y();
        }
        if self.date_time_block_time_text_y == 25
            || self.date_time_block_time_text_y == 38
            || ((self.date_time_block_time_text_y == 53 || self.date_time_block_time_text_y == 64)
                && self.date_time_block_time_offset_y == default_date_time_block_time_offset_y())
        {
            self.date_time_block_time_text_y = default_date_time_block_time_text_y();
        }
        if self.date_time_block_date_font_size == 16 {
            self.date_time_block_date_font_size = default_date_time_block_date_font_size();
        }
        if self.date_time_block_day_month_y == 40
            || self.date_time_block_day_month_y == 43
            || self.date_time_block_day_month_y == 52
            || self.date_time_block_day_month_y == 73
            || self.date_time_block_day_month_y == 78
            || self.date_time_block_day_month_y == 79
        {
            self.date_time_block_day_month_y = default_date_time_block_day_month_y();
        }
        if self.date_time_block_year_y == 59
            || self.date_time_block_year_y == 68
            || self.date_time_block_year_y == 75
            || self.date_time_block_year_y == 102
            || self.date_time_block_year_y == 103
        {
            self.date_time_block_year_y = default_date_time_block_year_y();
        }
    }

    fn from_json(data: &str) -> Self {
        let Ok(config) = serde_json::from_str::<DockConfig>(data) else {
            return Self::default();
        };

        let mut config = config.validate();
        config.migrate_legacy_popup_background_colors();
        config.migrate_legacy_context_menu_width();
        config.migrate_legacy_popup_text_offset();
        config.migrate_legacy_date_time_block_layout();
        config.migrate_legacy_date_time_font_families();
        config
    }

    /// Load config from file, or return defaults if file doesn't exist or is invalid.
    pub fn load() -> Self {
        fs::read_to_string(get_config_path())
            .map(|data| Self::from_json(&data))
            .unwrap_or_default()
    }

    /// Save config to file
    pub fn save(&self) {
        let _ = self.save_checked();
    }

    /// Persist the complete configuration and report filesystem failures.
    pub fn save_checked(&self) -> std::io::Result<()> {
        let dir = get_config_dir();
        let path = get_config_path();
        fs::create_dir_all(dir)?;
        let data = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        fs::write(path, data)
    }
}

#[cfg(test)]
mod tests {
    use super::{DockAnchor, DockConfig, MountedVolumesWidgetConfig};
    use serde_json::Value;

    fn config_leaf_paths(value: &Value, prefix: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        if let Some(fields) = value.as_object().filter(|fields| !fields.is_empty()) {
            for (name, value) in fields {
                prefix.push(name.clone());
                config_leaf_paths(value, prefix, paths);
                prefix.pop();
            }
        } else {
            paths.push(prefix.clone());
        }
    }

    fn value_at_path<'a>(value: &'a Value, path: &[String]) -> &'a Value {
        path.iter().fold(value, |value, segment| {
            value
                .as_object()
                .and_then(|fields| fields.get(segment))
                .expect("serialized config path should exist")
        })
    }

    fn value_at_path_mut<'a>(value: &'a mut Value, path: &[String]) -> &'a mut Value {
        path.iter().fold(value, |value, segment| {
            value
                .as_object_mut()
                .and_then(|fields| fields.get_mut(segment))
                .expect("serialized config path should exist")
        })
    }

    fn assert_numeric_values_are_bounded(value: &Value, path: &mut Vec<String>) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    path.push(name.clone());
                    assert_numeric_values_are_bounded(value, path);
                    path.pop();
                }
            }
            Value::Number(number) => {
                let number = number
                    .as_f64()
                    .expect("validated config number should be representable");
                assert!(number.is_finite(), "non-finite config value at {path:?}");
                assert!(
                    number.abs() <= super::MAX_CONFIG_TIMEOUT_MS as f64,
                    "unbounded config value {number} at {path:?}"
                );
            }
            _ => {}
        }
    }

    #[test]
    fn top_date_time_offsets_have_anchor_specific_defaults_and_keep_custom_values() {
        let top_defaults = DockConfig {
            anchor: DockAnchor::Top,
            ..DockConfig::default()
        };
        assert_eq!(top_defaults.date_time_block_time_offset_y_for_anchor(), -19);
        assert_eq!(
            top_defaults.date_time_block_account_offset_y_for_anchor(),
            16
        );

        let bottom_defaults = DockConfig::default();
        assert_eq!(
            bottom_defaults.date_time_block_time_offset_y_for_anchor(),
            11
        );
        assert_eq!(
            bottom_defaults.date_time_block_account_offset_y_for_anchor(),
            24
        );

        let old_custom_top = DockConfig {
            anchor: DockAnchor::Top,
            date_time_block_time_offset_y: -7,
            date_time_block_account_offset_y: 9,
            ..DockConfig::default()
        };
        assert_eq!(
            old_custom_top.date_time_block_time_offset_y_for_anchor(),
            -7
        );
        assert_eq!(
            old_custom_top.date_time_block_account_offset_y_for_anchor(),
            9
        );

        let explicit_top = DockConfig {
            anchor: DockAnchor::Top,
            date_time_block_top_time_offset_y: Some(11),
            date_time_block_top_account_offset_y: Some(24),
            ..DockConfig::default()
        };
        assert_eq!(explicit_top.date_time_block_time_offset_y_for_anchor(), 11);
        assert_eq!(
            explicit_top.date_time_block_account_offset_y_for_anchor(),
            24
        );
    }

    #[test]
    fn side_date_time_positions_apply_requested_offsets_without_changing_settings_values() {
        let left = DockConfig {
            anchor: DockAnchor::Left,
            ..DockConfig::default()
        };
        assert_eq!(left.date_time_block_time_offset_y_for_anchor(), 11);
        assert_eq!(left.date_time_block_time_position_offset_y_for_anchor(), 35);
        assert_eq!(left.date_time_block_date_position_offset_x_for_anchor(), 12);
        assert_eq!(left.date_time_block_date_position_offset_y_for_anchor(), 18);
        assert_eq!(left.date_time_block_account_offset_y_for_anchor(), 24);
        assert_eq!(
            left.date_time_block_account_position_offset_y_for_anchor(),
            44
        );

        let right = DockConfig {
            anchor: DockAnchor::Right,
            ..DockConfig::default()
        };
        assert_eq!(
            right.date_time_block_time_position_offset_y_for_anchor(),
            43
        );
        assert_eq!(
            right.date_time_block_date_position_offset_x_for_anchor(),
            16
        );
        assert_eq!(
            right.date_time_block_date_position_offset_y_for_anchor(),
            20
        );
        assert_eq!(
            right.date_time_block_account_position_offset_y_for_anchor(),
            44
        );

        let bottom = DockConfig::default();
        assert_eq!(
            bottom.date_time_block_time_position_offset_y_for_anchor(),
            11
        );
        assert_eq!(
            bottom.date_time_block_date_position_offset_x_for_anchor(),
            0
        );
        assert_eq!(
            bottom.date_time_block_date_position_offset_y_for_anchor(),
            0
        );
        assert_eq!(
            bottom.date_time_block_account_position_offset_y_for_anchor(),
            24
        );
    }

    #[test]
    fn context_menu_width_increases_and_migrates_only_the_old_default() {
        assert_eq!(DockConfig::default().context_menu_width, 156);

        let mut legacy_default = DockConfig {
            context_menu_width: 144,
            ..DockConfig::default()
        };
        legacy_default.migrate_legacy_context_menu_width();
        assert_eq!(legacy_default.context_menu_width, 156);

        let mut custom = DockConfig {
            context_menu_width: 180,
            ..DockConfig::default()
        };
        custom.migrate_legacy_context_menu_width();
        assert_eq!(custom.context_menu_width, 180);
    }

    #[test]
    fn popup_text_offset_moves_down_three_pixels_and_preserves_custom_values() {
        assert_eq!(DockConfig::default().popup_window_list_text_offset_y, 5);

        let mut legacy_default = DockConfig {
            popup_window_list_text_offset_y: 2,
            ..DockConfig::default()
        };
        legacy_default.migrate_legacy_popup_text_offset();
        assert_eq!(legacy_default.popup_window_list_text_offset_y, 5);

        let mut custom = DockConfig {
            popup_window_list_text_offset_y: 9,
            ..DockConfig::default()
        };
        custom.migrate_legacy_popup_text_offset();
        assert_eq!(custom.popup_window_list_text_offset_y, 9);
    }

    #[test]
    fn popup_background_settings_default_and_support_legacy_configs() {
        let defaults = DockConfig::default();
        assert_eq!(defaults.popup_bg_color, "#4A0000");
        assert_eq!(defaults.popup_bg_alpha, 0.0);
        assert_eq!(defaults.context_menu_bg_color, "#4A0000");
        assert_eq!(defaults.context_menu_bg_alpha, 0.0);
        assert_eq!(defaults.popup_frame_bg_alpha, 0.0);
        assert_eq!(defaults.popup_close_button_alpha, 0.5);
        assert_eq!(defaults.popup_close_button_radius, 4);
        assert_eq!(
            defaults.context_menu_text_padding,
            defaults.popup_text_padding
        );

        let mut serialized = serde_json::to_value(defaults).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("popup_bg_alpha");
        fields.remove("context_menu_bg_alpha");
        fields.remove("popup_frame_bg_alpha");
        fields.remove("popup_close_button_alpha");
        fields.remove("popup_close_button_radius");
        fields.remove("popup_border_thickness");
        fields.remove("popup_hover_border_thickness");
        fields.remove("popup_hover_border_inset");
        fields.remove("context_menu_text_padding");
        fields.remove("context_menu_hover_border_color");
        fields.remove("context_menu_hover_border_thickness");

        let loaded: DockConfig = serde_json::from_value(serialized)
            .expect("load config without background opacity fields");
        assert_eq!(loaded.popup_bg_alpha, 0.0);
        assert_eq!(loaded.context_menu_bg_alpha, 0.0);
        assert_eq!(loaded.popup_frame_bg_alpha, 0.0);
        assert_eq!(loaded.popup_close_button_alpha, 0.5);
        assert_eq!(loaded.popup_close_button_radius, 4);
        assert_eq!(loaded.popup_border_thickness, 1);
        assert_eq!(loaded.popup_hover_border_thickness, 1);
        assert_eq!(loaded.popup_hover_border_inset, 1);
        assert_eq!(loaded.context_menu_text_padding, loaded.popup_text_padding);
        assert_eq!(loaded.context_menu_hover_border_thickness, 1);
    }

    #[test]
    fn legacy_black_popup_backgrounds_migrate_and_custom_colors_are_preserved() {
        let mut legacy = DockConfig {
            popup_bg_color: "#000000".to_owned(),
            context_menu_bg_color: "#000000".to_owned(),
            ..DockConfig::default()
        };
        legacy.migrate_legacy_popup_background_colors();
        assert_eq!(legacy.popup_bg_color, "#4A0000");
        assert_eq!(legacy.context_menu_bg_color, "#4A0000");

        let mut custom = DockConfig {
            popup_bg_color: "#123456".to_owned(),
            context_menu_bg_color: "#ABCDEF".to_owned(),
            ..DockConfig::default()
        };
        custom.migrate_legacy_popup_background_colors();
        assert_eq!(custom.popup_bg_color, "#123456");
        assert_eq!(custom.context_menu_bg_color, "#ABCDEF");
    }

    #[test]
    fn legacy_opaque_default_popup_backgrounds_migrate_to_transparent() {
        let mut legacy = DockConfig {
            popup_bg_alpha: 1.0,
            context_menu_bg_alpha: 1.0,
            popup_frame_bg_alpha: 1.0,
            ..DockConfig::default()
        };

        legacy.migrate_legacy_popup_background_colors();

        assert_eq!(legacy.popup_bg_alpha, 0.0);
        assert_eq!(legacy.context_menu_bg_alpha, 0.0);
        assert_eq!(legacy.popup_frame_bg_alpha, 0.0);
    }

    #[test]
    fn popup_appearance_settings_validate_and_preserve_custom_values() {
        let validated = DockConfig {
            popup_close_button_alpha: 0.75,
            popup_close_button_radius: 7,
            popup_border_thickness: 3,
            popup_hover_border_thickness: 2,
            popup_hover_border_inset: 4,
            context_menu_text_padding: 9,
            context_menu_hover_border_color: "#123456".to_owned(),
            context_menu_hover_border_thickness: 3,
            ..DockConfig::default()
        }
        .validate();
        assert_eq!(validated.popup_close_button_alpha, 0.75);
        assert_eq!(validated.popup_close_button_radius, 7);
        assert_eq!(validated.popup_border_thickness, 3);
        assert_eq!(validated.popup_hover_border_thickness, 2);
        assert_eq!(validated.popup_hover_border_inset, 4);
        assert_eq!(validated.context_menu_text_padding, 9);
        assert_eq!(validated.context_menu_hover_border_color, "#123456");
        assert_eq!(validated.context_menu_hover_border_thickness, 3);

        let clamped = DockConfig {
            popup_close_button_alpha: 1.5,
            popup_close_button_radius: 100,
            popup_border_thickness: 0,
            context_menu_hover_border_color: "invalid".to_owned(),
            ..DockConfig::default()
        }
        .validate();
        assert_eq!(clamped.popup_close_button_alpha, 1.0);
        assert_eq!(clamped.popup_close_button_radius, 20);
        assert_eq!(clamped.popup_border_thickness, 1);
        assert_eq!(
            clamped.context_menu_hover_border_color,
            DockConfig::default().context_menu_hover_border_color
        );
    }

    #[test]
    fn popup_background_settings_validate_custom_colors_and_opacity() {
        let defaults = DockConfig::default();
        let validated = DockConfig {
            popup_bg_color: "#123456".to_owned(),
            popup_bg_alpha: 0.4,
            context_menu_bg_color: "#ABCDEF".to_owned(),
            context_menu_bg_alpha: 0.65,
            ..defaults
        }
        .validate();

        assert_eq!(validated.popup_bg_color, "#123456");
        assert_eq!(validated.popup_bg_alpha, 0.4);
        assert_eq!(validated.context_menu_bg_color, "#ABCDEF");
        assert_eq!(validated.context_menu_bg_alpha, 0.65);

        let clamped = DockConfig {
            popup_bg_alpha: 1.5,
            context_menu_bg_alpha: -0.5,
            ..DockConfig::default()
        }
        .validate();
        assert_eq!(clamped.popup_bg_alpha, 1.0);
        assert_eq!(clamped.context_menu_bg_alpha, 0.0);
    }

    #[test]
    fn text_alignment_offsets_default_and_load_from_older_config() {
        let defaults = DockConfig::default();
        assert_eq!(defaults.context_menu_text_offset_y, 6);
        assert_eq!(defaults.date_time_block_time_offset_y, 11);
        assert_eq!(defaults.dashed_block_kb_text_offset_y, 6);

        let mut serialized = serde_json::to_value(defaults).expect("serialize default config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("context_menu_text_offset_y");
        fields.remove("date_time_block_time_offset_y");
        fields.remove("dashed_block_kb_text_offset_y");

        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load config without new optional fields");
        assert_eq!(loaded.context_menu_text_offset_y, 6);
        assert_eq!(loaded.date_time_block_time_offset_y, 11);
        assert_eq!(loaded.dashed_block_kb_text_offset_y, 6);
    }

    #[test]
    fn date_time_background_defaults_transparent_and_loads_older_configs() {
        let defaults = DockConfig::default();
        assert_eq!(defaults.date_time_block_bg_color, "#000000");
        assert_eq!(defaults.date_time_block_bg_alpha, 0.0);
        assert_eq!(defaults.date_time_block_text_color, "#FFFFFF");

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("date_time_block_bg_color");
        fields.remove("date_time_block_bg_alpha");

        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load config without background fields");
        assert_eq!(loaded.date_time_block_bg_color, "#000000");
        assert_eq!(loaded.date_time_block_bg_alpha, 0.0);

        let validated = DockConfig {
            date_time_block_bg_color: "#123456".to_owned(),
            date_time_block_bg_alpha: 0.4,
            ..defaults.clone()
        }
        .validate();
        assert_eq!(validated.date_time_block_bg_color, "#123456");
        assert_eq!(validated.date_time_block_bg_alpha, 0.4);

        let clamped = DockConfig {
            date_time_block_bg_alpha: 1.5,
            ..defaults
        }
        .validate();
        assert_eq!(clamped.date_time_block_bg_alpha, 1.0);
    }

    #[test]
    fn date_time_layout_settings_default_validate_and_support_legacy_configs() {
        let defaults = DockConfig::default();
        assert_eq!(defaults.date_time_block_width, 384);
        assert_eq!(defaults.date_time_block_time_column_ratio, 0.5);
        assert_eq!(defaults.date_time_block_column_padding, 8);
        assert!(defaults.date_time_block_account_enabled);
        assert_eq!(defaults.date_time_block_account_font_size, 24);
        assert_eq!(defaults.date_time_block_account_offset_x, 12);
        assert_eq!(defaults.date_time_block_account_offset_y, 24);
        assert_eq!(defaults.date_time_block_time_offset_x, 0);
        assert_eq!(defaults.date_time_block_date_offset_x, 0);
        assert_eq!(defaults.date_time_block_date_offset_y, 0);

        let validated = defaults.clone().validate();
        assert_eq!(validated.date_time_block_width, 384);

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("date_time_block_time_column_ratio");
        fields.remove("date_time_block_column_padding");
        fields.remove("date_time_block_account_enabled");
        fields.remove("date_time_block_account_font_size");
        fields.remove("date_time_block_account_offset_x");
        fields.remove("date_time_block_account_offset_y");
        fields.remove("date_time_block_time_offset_x");
        fields.remove("date_time_block_time_offset_y");
        fields.remove("date_time_block_date_offset_x");
        fields.remove("date_time_block_date_offset_y");
        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load config without new layout fields");
        assert_eq!(loaded.date_time_block_time_column_ratio, 0.5);
        assert_eq!(loaded.date_time_block_column_padding, 8);
        assert!(loaded.date_time_block_account_enabled);
        assert_eq!(loaded.date_time_block_account_font_size, 24);
        assert_eq!(loaded.date_time_block_account_offset_x, 12);
        assert_eq!(loaded.date_time_block_account_offset_y, 24);
        assert_eq!(loaded.date_time_block_time_offset_x, 0);
        assert_eq!(loaded.date_time_block_time_offset_y, 11);
        assert_eq!(loaded.date_time_block_date_offset_x, 0);
        assert_eq!(loaded.date_time_block_date_offset_y, 0);

        let custom = DockConfig {
            date_time_block_width: 500,
            date_time_block_time_column_ratio: 0.65,
            date_time_block_column_padding: 12,
            date_time_block_account_enabled: false,
            date_time_block_account_font_size: 20,
            date_time_block_account_offset_x: -12,
            date_time_block_account_offset_y: -6,
            date_time_block_time_offset_x: 20,
            date_time_block_time_offset_y: -18,
            date_time_block_date_offset_x: 35,
            date_time_block_date_offset_y: -42,
            ..defaults.clone()
        }
        .validate();
        assert_eq!(custom.date_time_block_width, 500);
        assert_eq!(custom.date_time_block_time_column_ratio, 0.65);
        assert_eq!(custom.date_time_block_column_padding, 12);
        assert!(!custom.date_time_block_account_enabled);
        assert_eq!(custom.date_time_block_account_font_size, 20);
        assert_eq!(custom.date_time_block_account_offset_x, -12);
        assert_eq!(custom.date_time_block_account_offset_y, -6);
        assert_eq!(custom.date_time_block_time_offset_x, 20);
        assert_eq!(custom.date_time_block_time_offset_y, -18);
        assert_eq!(custom.date_time_block_date_offset_x, 35);
        assert_eq!(custom.date_time_block_date_offset_y, -42);

        let clamped = DockConfig {
            date_time_block_width: 900,
            date_time_block_time_column_ratio: 1.0,
            date_time_block_column_padding: 100,
            date_time_block_account_font_size: 40,
            date_time_block_account_offset_x: 40,
            date_time_block_account_offset_y: 40,
            date_time_block_time_offset_x: 200,
            date_time_block_time_offset_y: -200,
            date_time_block_date_offset_x: -200,
            date_time_block_date_offset_y: 200,
            ..defaults
        }
        .validate();
        assert_eq!(clamped.date_time_block_width, 512);
        assert_eq!(clamped.date_time_block_time_column_ratio, 0.8);
        assert_eq!(clamped.date_time_block_column_padding, 64);
        assert_eq!(clamped.date_time_block_account_font_size, 32);
        assert_eq!(clamped.date_time_block_account_offset_x, 32);
        assert_eq!(clamped.date_time_block_account_offset_y, 32);
        assert_eq!(clamped.date_time_block_time_offset_x, 128);
        assert_eq!(clamped.date_time_block_time_offset_y, -128);
        assert_eq!(clamped.date_time_block_date_offset_x, -128);
        assert_eq!(clamped.date_time_block_date_offset_y, 128);
    }

    #[test]
    fn date_time_font_family_defaults_validate_and_support_legacy_config() {
        let defaults = DockConfig::default();
        assert_eq!(defaults.date_time_block_time_font_family, "Noto Serif");
        assert_eq!(defaults.date_time_block_date_font_family, "Noto Serif");

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("date_time_block_time_font_family");
        fields.remove("date_time_block_date_font_family");
        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load legacy config without font fields");
        assert_eq!(loaded.date_time_block_time_font_family, "Noto Serif");
        assert_eq!(loaded.date_time_block_date_font_family, "Noto Serif");

        let custom = DockConfig {
            date_time_block_time_font_family: "  Custom Clock  ".to_owned(),
            date_time_block_date_font_family: String::new(),
            ..defaults
        }
        .validate();
        assert_eq!(custom.date_time_block_time_font_family, "Custom Clock");
        assert_eq!(custom.date_time_block_date_font_family, "Noto Serif");
    }

    #[test]
    fn legacy_date_time_font_families_migrate_without_overriding_custom_fonts() {
        let mut removed_bundled_font = DockConfig {
            date_time_block_time_font_family: "Final Draft".to_owned(),
            date_time_block_date_font_family: "Final Draft".to_owned(),
            ..DockConfig::default()
        };
        removed_bundled_font.migrate_legacy_date_time_font_families();
        assert_eq!(
            removed_bundled_font.date_time_block_time_font_family,
            "Noto Serif"
        );
        assert_eq!(
            removed_bundled_font.date_time_block_date_font_family,
            "Noto Serif"
        );

        let mut older_legacy = DockConfig {
            date_time_block_time_font_family: "7LED".to_owned(),
            date_time_block_date_font_family: "Polarized".to_owned(),
            ..DockConfig::default()
        };
        older_legacy.migrate_legacy_date_time_font_families();
        assert_eq!(older_legacy.date_time_block_time_font_family, "Noto Serif");
        assert_eq!(older_legacy.date_time_block_date_font_family, "Noto Serif");

        let mut previous_default = DockConfig {
            date_time_block_time_font_family: "Pixel Gamer Personal use".to_owned(),
            date_time_block_date_font_family: "Pixel Gamer Personal use".to_owned(),
            ..DockConfig::default()
        };
        previous_default.migrate_legacy_date_time_font_families();
        assert_eq!(
            previous_default.date_time_block_time_font_family,
            "Noto Serif"
        );
        assert_eq!(
            previous_default.date_time_block_date_font_family,
            "Noto Serif"
        );

        let mut older_default = DockConfig {
            date_time_block_time_font_family: "Typo Draft Demo".to_owned(),
            date_time_block_date_font_family: "Typo Draft Demo".to_owned(),
            ..DockConfig::default()
        };
        older_default.migrate_legacy_date_time_font_families();
        assert_eq!(older_default.date_time_block_time_font_family, "Noto Serif");
        assert_eq!(older_default.date_time_block_date_font_family, "Noto Serif");

        let mut previous_clock_default = DockConfig {
            date_time_block_time_font_family: "Karmatic Arcade".to_owned(),
            date_time_block_date_font_family: "Karmatic Arcade".to_owned(),
            ..DockConfig::default()
        };
        previous_clock_default.migrate_legacy_date_time_font_families();
        assert_eq!(
            previous_clock_default.date_time_block_time_font_family,
            "Noto Serif"
        );
        assert_eq!(
            previous_clock_default.date_time_block_date_font_family,
            "Noto Serif"
        );

        let mut custom = DockConfig {
            date_time_block_time_font_family: "Custom Clock".to_owned(),
            date_time_block_date_font_family: "Custom Date".to_owned(),
            ..DockConfig::default()
        };
        custom.migrate_legacy_date_time_font_families();
        assert_eq!(custom.date_time_block_time_font_family, "Custom Clock");
        assert_eq!(custom.date_time_block_date_font_family, "Custom Date");
    }

    #[test]
    fn old_default_date_time_layouts_migrate_and_custom_values_are_preserved() {
        let mut legacy = DockConfig {
            date_time_block_width: 128,
            date_time_block_height: 72,
            date_time_block_time_font_size: 32,
            date_time_block_time_text_y: 25,
            date_time_block_time_offset_y: 7,
            date_time_block_date_font_size: 16,
            date_time_block_day_month_y: 52,
            date_time_block_year_y: 68,
            ..DockConfig::default()
        };
        legacy.migrate_legacy_date_time_block_layout();
        assert_eq!(legacy.date_time_block_width, 384);
        assert_eq!(legacy.date_time_block_height, 108);
        assert_eq!(legacy.date_time_block_time_font_size, 48);
        assert_eq!(legacy.date_time_block_time_text_y, 91);
        assert_eq!(legacy.date_time_block_time_offset_y, 11);
        assert_eq!(legacy.date_time_block_date_font_size, 24);
        assert_eq!(legacy.date_time_block_day_month_y, 78);
        assert_eq!(legacy.date_time_block_year_y, 98);

        let mut older_legacy = DockConfig {
            date_time_block_width: 104,
            date_time_block_height: 62,
            date_time_block_day_month_y: 43,
            date_time_block_year_y: 59,
            ..DockConfig::default()
        };
        older_legacy.migrate_legacy_date_time_block_layout();
        assert_eq!(older_legacy.date_time_block_width, 384);
        assert_eq!(older_legacy.date_time_block_height, 108);
        assert_eq!(older_legacy.date_time_block_day_month_y, 78);
        assert_eq!(older_legacy.date_time_block_year_y, 98);

        let mut previous_default = DockConfig {
            date_time_block_time_text_y: 64,
            date_time_block_time_offset_y: 11,
            date_time_block_day_month_y: 79,
            date_time_block_year_y: 103,
            date_time_block_width: 320,
            ..DockConfig::default()
        };
        previous_default.migrate_legacy_date_time_block_layout();
        assert_eq!(previous_default.date_time_block_time_text_y, 91);
        assert_eq!(previous_default.date_time_block_day_month_y, 78);
        assert_eq!(previous_default.date_time_block_year_y, 98);
        assert_eq!(previous_default.date_time_block_width, 384);

        let mut older_time_default = DockConfig {
            date_time_block_time_text_y: 53,
            date_time_block_time_offset_y: 11,
            ..DockConfig::default()
        };
        older_time_default.migrate_legacy_date_time_block_layout();
        assert_eq!(older_time_default.date_time_block_time_text_y, 91);

        let mut custom = DockConfig {
            date_time_block_width: 220,
            date_time_block_height: 96,
            date_time_block_time_font_size: 40,
            date_time_block_time_text_y: 48,
            date_time_block_time_offset_y: 13,
            date_time_block_date_font_size: 20,
            date_time_block_day_month_y: 84,
            date_time_block_year_y: 101,
            date_time_block_text_color: "#123456".to_owned(),
            ..DockConfig::default()
        };
        custom.migrate_legacy_date_time_block_layout();
        assert_eq!(custom.date_time_block_width, 220);
        assert_eq!(custom.date_time_block_height, 96);
        assert_eq!(custom.date_time_block_time_font_size, 40);
        assert_eq!(custom.date_time_block_time_text_y, 48);
        assert_eq!(custom.date_time_block_time_offset_y, 13);
        assert_eq!(custom.date_time_block_date_font_size, 20);
        assert_eq!(custom.date_time_block_day_month_y, 84);
        assert_eq!(custom.date_time_block_year_y, 101);
        assert_eq!(custom.date_time_block_text_color, "#123456");

        let mut legacy_color = DockConfig {
            date_time_block_bg_alpha: 0.0,
            date_time_block_text_color: "#007aff".to_owned(),
            ..DockConfig::default()
        };
        legacy_color.migrate_legacy_date_time_block_layout();
        assert_eq!(legacy_color.date_time_block_text_color, "#FFFFFF");

        let mut opaque_default = DockConfig {
            date_time_block_bg_color: "#000000".to_owned(),
            date_time_block_bg_alpha: 1.0,
            date_time_block_text_color: "#FFFFFF".to_owned(),
            ..DockConfig::default()
        };
        opaque_default.migrate_legacy_date_time_block_layout();
        assert_eq!(opaque_default.date_time_block_bg_alpha, 0.0);

        let mut legacy_palette = DockConfig {
            date_time_block_bg_color: "#000000".to_owned(),
            date_time_block_bg_alpha: 0.0,
            date_time_block_text_color: "#000000".to_owned(),
            ..DockConfig::default()
        };
        legacy_palette.migrate_legacy_date_time_block_layout();
        assert_eq!(legacy_palette.date_time_block_bg_alpha, 0.0);
        assert_eq!(legacy_palette.date_time_block_text_color, "#FFFFFF");

        let mut custom_black_text = DockConfig {
            date_time_block_bg_color: "#FFFFFF".to_owned(),
            date_time_block_text_color: "#000000".to_owned(),
            ..DockConfig::default()
        };
        custom_black_text.migrate_legacy_date_time_block_layout();
        assert_eq!(custom_black_text.date_time_block_text_color, "#000000");
    }

    #[test]
    fn running_apps_grid_border_config_defaults_and_loads_older_configs() {
        let defaults = DockConfig::default();
        assert!(!defaults.running_apps_block_border_enabled);
        assert_eq!(defaults.running_apps_block_border_color, "#00FF00");
        assert_eq!(defaults.running_apps_block_border_thickness, 2);
        assert_eq!(defaults.running_apps_block_dash_length, 6);
        assert_eq!(defaults.running_apps_block_gap_length, 4);

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("running_apps_block_border_enabled");
        fields.remove("running_apps_block_border_color");
        fields.remove("running_apps_block_border_thickness");
        fields.remove("running_apps_block_dash_length");
        fields.remove("running_apps_block_gap_length");

        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load config without grid border fields");
        assert!(!loaded.running_apps_block_border_enabled);
        assert_eq!(loaded.running_apps_block_border_color, "#00FF00");
        assert_eq!(loaded.running_apps_block_border_thickness, 2);
        assert_eq!(loaded.running_apps_block_dash_length, 6);
        assert_eq!(loaded.running_apps_block_gap_length, 4);

        let validated = DockConfig {
            running_apps_block_border_enabled: true,
            running_apps_block_border_color: "#123456".to_owned(),
            running_apps_block_border_thickness: 3,
            running_apps_block_dash_length: 8,
            running_apps_block_gap_length: 5,
            ..defaults
        }
        .validate();
        assert!(validated.running_apps_block_border_enabled);
        assert_eq!(validated.running_apps_block_border_color, "#123456");
        assert_eq!(validated.running_apps_block_border_thickness, 3);
        assert_eq!(validated.running_apps_block_dash_length, 8);
        assert_eq!(validated.running_apps_block_gap_length, 5);
    }

    #[test]
    fn desktop_grid_settings_default_hidden_and_load_older_configs() {
        let defaults = DockConfig::default();
        assert!(!defaults.desktop_grid_lines_enabled);
        assert_eq!(defaults.desktop_grid_line_color, "#00FF00");
        assert_eq!(defaults.desktop_grid_line_alpha, 150);
        assert_eq!(defaults.desktop_grid_icon_size, 12);
        assert_eq!(defaults.desktop_grid_selection_border_color, "#69B1FF");
        assert_eq!(defaults.desktop_grid_selection_border_alpha, 220);
        assert_eq!(defaults.desktop_grid_drop_border_color, "#FFDC50");
        assert_eq!(defaults.desktop_grid_drop_border_alpha, 150);
        assert_eq!(defaults.desktop_grid_rectangle_border_thickness, 1);
        assert_eq!(defaults.desktop_grid_rectangle_dash_length, 6);
        assert_eq!(defaults.desktop_grid_rectangle_dash_gap, 4);
        assert_eq!(defaults.desktop_grid_selection_fill_color, "#488EE6");
        assert_eq!(defaults.desktop_grid_selection_fill_alpha, 48);

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        let fields = serialized
            .as_object_mut()
            .expect("serialized config should be an object");
        fields.remove("desktop_grid_lines_enabled");
        fields.remove("desktop_grid_line_color");
        fields.remove("desktop_grid_line_alpha");
        fields.remove("desktop_grid_icon_size");
        fields.remove("desktop_grid_selection_border_color");
        fields.remove("desktop_grid_selection_border_alpha");
        fields.remove("desktop_grid_drop_border_color");
        fields.remove("desktop_grid_drop_border_alpha");
        fields.remove("desktop_grid_rectangle_border_thickness");
        fields.remove("desktop_grid_rectangle_dash_length");
        fields.remove("desktop_grid_rectangle_dash_gap");
        fields.remove("desktop_grid_selection_fill_color");
        fields.remove("desktop_grid_selection_fill_alpha");

        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load config without Desktop-grid settings");
        assert!(!loaded.desktop_grid_lines_enabled);
        assert_eq!(loaded.desktop_grid_line_color, "#00FF00");
        assert_eq!(loaded.desktop_grid_line_alpha, 150);
        assert_eq!(loaded.desktop_grid_icon_size, 12);
        assert_eq!(loaded.desktop_grid_selection_border_color, "#69B1FF");
        assert_eq!(loaded.desktop_grid_selection_border_alpha, 220);
        assert_eq!(loaded.desktop_grid_drop_border_color, "#FFDC50");
        assert_eq!(loaded.desktop_grid_drop_border_alpha, 150);
        assert_eq!(loaded.desktop_grid_rectangle_border_thickness, 1);
        assert_eq!(loaded.desktop_grid_rectangle_dash_length, 6);
        assert_eq!(loaded.desktop_grid_rectangle_dash_gap, 4);
        assert_eq!(loaded.desktop_grid_selection_fill_color, "#488EE6");
        assert_eq!(loaded.desktop_grid_selection_fill_alpha, 48);

        let validated = DockConfig {
            desktop_grid_lines_enabled: true,
            desktop_grid_line_color: "#123456".to_owned(),
            desktop_grid_line_alpha: 300,
            desktop_grid_icon_size: 2,
            desktop_grid_selection_border_color: "invalid".to_owned(),
            desktop_grid_selection_border_alpha: 300,
            desktop_grid_drop_border_color: "#123456".to_owned(),
            desktop_grid_drop_border_alpha: 256,
            desktop_grid_rectangle_border_thickness: 100,
            desktop_grid_rectangle_dash_length: 0,
            desktop_grid_rectangle_dash_gap: 30,
            desktop_grid_selection_fill_color: "#654321".to_owned(),
            desktop_grid_selection_fill_alpha: 0,
            ..defaults
        }
        .validate();
        assert!(validated.desktop_grid_lines_enabled);
        assert_eq!(validated.desktop_grid_line_color, "#123456");
        assert_eq!(validated.desktop_grid_line_alpha, 255);
        assert_eq!(validated.desktop_grid_icon_size, 4);
        assert_eq!(validated.desktop_grid_selection_border_color, "#69B1FF");
        assert_eq!(validated.desktop_grid_selection_border_alpha, 255);
        assert_eq!(validated.desktop_grid_drop_border_color, "#123456");
        assert_eq!(validated.desktop_grid_drop_border_alpha, 255);
        assert_eq!(validated.desktop_grid_rectangle_border_thickness, 8);
        assert_eq!(validated.desktop_grid_rectangle_dash_length, 6);
        assert_eq!(validated.desktop_grid_rectangle_dash_gap, 20);
        assert_eq!(validated.desktop_grid_selection_fill_color, "#654321");
        assert_eq!(validated.desktop_grid_selection_fill_alpha, 0);
    }

    #[test]
    fn mounted_volumes_widget_settings_default_validate_and_support_older_configs() {
        let defaults = DockConfig::default();
        let widget = &defaults.mounted_volumes_widget;
        assert!(widget.close_button_enabled);
        assert!(widget.refresh_button_enabled);
        assert_eq!(widget.button_size, 24);
        assert_eq!(widget.button_gap, 6);
        assert_eq!(widget.button_color, "#263244");
        assert_eq!(widget.button_hover_color, "#40536C");
        assert_eq!(widget.refresh_interval_ms, 1_000);

        let mut serialized = serde_json::to_value(defaults.clone()).expect("serialize config");
        serialized
            .as_object_mut()
            .expect("serialized config should be an object")
            .remove("mounted_volumes_widget");
        let loaded: DockConfig =
            serde_json::from_value(serialized).expect("load legacy config without widget settings");
        assert_eq!(loaded.mounted_volumes_widget.refresh_interval_ms, 1_000);
        assert!(loaded.mounted_volumes_widget.close_button_enabled);

        let partial: MountedVolumesWidgetConfig = serde_json::from_value(serde_json::json!({
            "refresh_interval_ms": 2_500
        }))
        .expect("load partial widget settings");
        assert_eq!(partial.refresh_interval_ms, 2_500);
        assert_eq!(partial.button_size, 24);

        let validated = DockConfig {
            mounted_volumes_widget: MountedVolumesWidgetConfig {
                button_size: 100,
                button_gap: 100,
                button_color: "invalid".to_owned(),
                button_hover_color: "#123456".to_owned(),
                refresh_interval_ms: 1,
                ..MountedVolumesWidgetConfig::default()
            },
            ..defaults
        }
        .validate()
        .mounted_volumes_widget;
        assert_eq!(validated.button_size, 40);
        assert_eq!(validated.button_gap, 24);
        assert_eq!(validated.button_color, "#263244");
        assert_eq!(validated.button_hover_color, "#123456");
        assert_eq!(validated.refresh_interval_ms, 250);
    }

    #[test]
    fn validation_bounds_extreme_layout_and_timing_values() {
        let validated = DockConfig {
            spacing: u32::MAX,
            margin: i32::MIN,
            border_radius: u32::MAX,
            popup_text_padding: u32::MAX,
            popup_timeout: u64::MAX,
            date_time_block_time_text_y: u32::MAX,
            dashed_block_icon_gap: u32::MAX,
            click_animation_scale: f32::MAX,
            pipewire_scale_factor: f32::NAN,
            ..DockConfig::default()
        }
        .validate();

        assert_eq!(validated.spacing, 128);
        assert_eq!(validated.margin, -512);
        assert_eq!(validated.border_radius, 128);
        assert_eq!(validated.popup_text_padding, 128);
        assert_eq!(validated.popup_timeout, 3_600_000);
        assert_eq!(validated.date_time_block_time_text_y, 512);
        assert_eq!(validated.dashed_block_icon_gap, 128);
        assert_eq!(validated.click_animation_scale, 10.0);
        assert_eq!(
            validated.pipewire_scale_factor,
            DockConfig::default().pipewire_scale_factor
        );
    }

    #[test]
    fn loading_invalid_json_field_types_falls_back_without_panicking() {
        let defaults = DockConfig::default();
        let default_json = serde_json::to_value(&defaults).expect("serialize defaults");
        let mut paths = Vec::new();
        config_leaf_paths(&default_json, &mut Vec::new(), &mut paths);
        assert!(paths.len() >= 150, "expected to cover every config field");

        for path in paths {
            let mut invalid_json = default_json.clone();
            let field = value_at_path_mut(&mut invalid_json, &path);
            *field = if field.is_null() {
                Value::String("wrong-type".to_owned())
            } else {
                Value::Null
            };

            let loaded = DockConfig::from_json(&invalid_json.to_string());
            assert_eq!(
                serde_json::to_value(loaded).expect("serialize recovered config"),
                default_json,
                "invalid field type at {path:?} should recover to defaults"
            );
        }

        assert_eq!(
            serde_json::to_value(DockConfig::from_json("{}"))
                .expect("serialize config with all defaults"),
            default_json
        );

        for invalid_json in [
            "",
            "{",
            "[]",
            "null",
            r#"{"anchor":"unknown"}"#,
            r#"{"popup_border_style":"invalid"}"#,
            r#"{"click_animation_scale":1e999}"#,
        ] {
            assert_eq!(
                serde_json::to_value(DockConfig::from_json(invalid_json))
                    .expect("serialize recovered config"),
                default_json,
                "malformed config should recover to defaults: {invalid_json:?}"
            );
        }
    }

    #[test]
    fn loading_extreme_numeric_values_keeps_every_config_field_bounded() {
        let defaults = serde_json::to_value(DockConfig::default()).expect("serialize defaults");
        let mut paths = Vec::new();
        config_leaf_paths(&defaults, &mut Vec::new(), &mut paths);
        let numeric_paths: Vec<_> = paths
            .into_iter()
            .filter(|path| value_at_path(&defaults, path).is_number())
            .collect();
        assert!(
            numeric_paths.len() >= 50,
            "expected to cover numeric config fields"
        );

        for path in numeric_paths {
            let original = value_at_path(&defaults, &path);
            let extremes = if original.as_number().is_some_and(|number| number.is_f64()) {
                [serde_json::json!(f32::MIN), serde_json::json!(f32::MAX)]
            } else {
                [serde_json::json!(i64::MIN), serde_json::json!(u64::MAX)]
            };

            for extreme in extremes {
                let mut config_json = defaults.clone();
                *value_at_path_mut(&mut config_json, &path) = extreme;
                let loaded = DockConfig::from_json(&config_json.to_string());
                let sanitized = serde_json::to_value(loaded).expect("serialize validated config");
                assert_numeric_values_are_bounded(&sanitized, &mut Vec::new());
            }
        }
    }
}
