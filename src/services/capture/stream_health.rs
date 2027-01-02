//! Dock-side timing policy for detecting silent PipeWire streams.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(crate) const NO_PIPEWIRE_BUFFER_TIME: u64 = u64::MAX;
pub(crate) const PIPEWIRE_ACTIVITY_PROOF_WINDOW: Duration = Duration::from_secs(5);
pub(crate) const PIPEWIRE_STALL_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const PIPEWIRE_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// Monotonic buffer-arrival times used by Dock's selected-preview watchdog.
pub(crate) struct PipewireStreamActivity {
    started_at: Instant,
    first_buffer_at_ms: AtomicU64,
    last_buffer_at_ms: AtomicU64,
}

impl PipewireStreamActivity {
    pub(crate) fn new() -> Self {
        Self {
            started_at: Instant::now(),
            first_buffer_at_ms: AtomicU64::new(NO_PIPEWIRE_BUFFER_TIME),
            last_buffer_at_ms: AtomicU64::new(NO_PIPEWIRE_BUFFER_TIME),
        }
    }

    pub(crate) fn record_buffer(&self) {
        self.record_buffer_at(self.started_at.elapsed());
    }

    pub(crate) fn record_buffer_at(&self, elapsed: Duration) {
        let elapsed_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        let _ = self.first_buffer_at_ms.compare_exchange(
            NO_PIPEWIRE_BUFFER_TIME,
            elapsed_ms,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.last_buffer_at_ms.store(elapsed_ms, Ordering::Release);
    }

    pub(crate) fn is_stalled(&self) -> bool {
        let first = self.first_buffer_at_ms.load(Ordering::Acquire);
        let last = self.last_buffer_at_ms.load(Ordering::Acquire);
        should_recover_silent_pipewire_stream(
            (first != NO_PIPEWIRE_BUFFER_TIME).then(|| Duration::from_millis(first)),
            (last != NO_PIPEWIRE_BUFFER_TIME).then(|| Duration::from_millis(last)),
            self.started_at.elapsed(),
        )
    }

    #[cfg(test)]
    pub(crate) fn is_stalled_at(&self, now: Duration) -> bool {
        let first = self.first_buffer_at_ms.load(Ordering::Acquire);
        let last = self.last_buffer_at_ms.load(Ordering::Acquire);
        should_recover_silent_pipewire_stream(
            (first != NO_PIPEWIRE_BUFFER_TIME).then(|| Duration::from_millis(first)),
            (last != NO_PIPEWIRE_BUFFER_TIME).then(|| Duration::from_millis(last)),
            now,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_started_at(&mut self, started_at: Instant) {
        self.started_at = started_at;
    }
}

/// Requests recovery only after sustained activity followed by a silent interval.
pub(crate) fn should_recover_silent_pipewire_stream(
    first_buffer_at: Option<Duration>,
    last_buffer_at: Option<Duration>,
    now: Duration,
) -> bool {
    matches!((first_buffer_at, last_buffer_at), (Some(first), Some(last))
        if last.saturating_sub(first) >= PIPEWIRE_ACTIVITY_PROOF_WINDOW
            && now.saturating_sub(last) >= PIPEWIRE_STALL_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_activity_followed_by_a_stall_requests_recovery() {
        assert!(!should_recover_silent_pipewire_stream(
            None,
            None,
            Duration::from_secs(60)
        ));
        assert!(!should_recover_silent_pipewire_stream(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(4)),
            Duration::from_secs(30),
        ));
        assert!(!should_recover_silent_pipewire_stream(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(6)),
            Duration::from_secs(20),
        ));
        assert!(should_recover_silent_pipewire_stream(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(6)),
            Duration::from_secs(21),
        ));
    }

    #[test]
    fn stream_activity_records_first_and_latest_arrival_times() {
        let activity = PipewireStreamActivity::new();
        assert!(!activity.is_stalled_at(Duration::from_secs(30)));

        activity.record_buffer_at(Duration::from_secs(1));
        activity.record_buffer_at(Duration::from_secs(6));
        assert!(activity.is_stalled_at(Duration::from_secs(21)));

        activity.record_buffer_at(Duration::from_secs(20));
        assert!(!activity.is_stalled_at(Duration::from_secs(30)));
    }
}
