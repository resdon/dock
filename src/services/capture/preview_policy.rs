//! Pure Dock-side decisions for selecting full-resolution frames and refreshing
//! bounded inactive-window preview snapshots.

use std::time::Duration;

/// Cadence for replacing snapshots of inactive capture streams.
pub(crate) const PREVIEW_SNAPSHOT_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Processes a full-resolution frame only for the selected stream while its
/// window-list popup is visible.
pub(crate) fn should_process_pipewire_frame(
    popup_open: bool,
    selected_node_id: u64,
    stream_node_id: u32,
) -> bool {
    popup_open && selected_node_id == u64::from(stream_node_id)
}

/// Determines whether a stream needs its first snapshot, a due refresh, or is
/// currently selected for full-resolution processing.
pub(crate) fn should_process_or_refresh_preview(
    is_selected: bool,
    has_preview_snapshot: bool,
    refresh_due: bool,
) -> bool {
    is_selected || !has_preview_snapshot || refresh_due
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_preview_snapshots_refresh_when_due() {
        assert!(should_process_or_refresh_preview(false, false, false));
        assert!(!should_process_or_refresh_preview(false, true, false));
        assert!(should_process_or_refresh_preview(false, true, true));
        assert!(should_process_or_refresh_preview(true, true, false));
        assert_eq!(PREVIEW_SNAPSHOT_REFRESH_INTERVAL, Duration::from_secs(1));
    }
}
