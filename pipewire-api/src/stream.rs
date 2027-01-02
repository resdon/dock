//! Renderer-neutral contracts for a future PipeWire stream transport.

use super::CapturedFrame;
use std::fmt;
use std::sync::{Arc, Mutex, TryLockError};

/// A non-empty preferred capture size in pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameSize {
    width: u32,
    height: u32,
}

impl FrameSize {
    /// Creates a size if both dimensions are non-zero.
    pub const fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            None
        } else {
            Some(Self { width, height })
        }
    }

    /// Returns the width in pixels.
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Returns the height in pixels.
    pub const fn height(self) -> u32 {
        self.height
    }
}

/// Low-level settings for connecting one PipeWire node.
///
/// The node identifier and preferred size are transport inputs only. Portal
/// sessions, Dock window identity, preview selection, and retry policy remain
/// owned by the application coordinator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamConfig {
    /// PipeWire node identifier returned by the portal.
    pub node_id: u32,
    /// Optional preferred size; the negotiated size may differ.
    pub preferred_size: Option<FrameSize>,
}

/// Stage or terminal outcome of a transport stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamState {
    /// A stream handle is being created.
    Starting,
    /// The transport is connecting to the remote PipeWire instance.
    Connecting,
    /// PipeWire is negotiating a supported raw video format.
    Negotiating,
    /// A format is active and buffers may be published.
    Streaming,
    /// Shutdown has been requested and is in progress.
    Stopping,
    /// The worker stopped and released its transport resources.
    Stopped,
    /// The worker failed and should be removed or restarted by its owner.
    Failed(StreamError),
}

impl StreamState {
    /// Returns whether this state cannot make further progress without a new stream.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped | Self::Failed(_))
    }
}

/// Category of a low-level stream failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamErrorKind {
    /// Process-wide PipeWire runtime setup failed.
    RuntimeInitialization,
    /// PipeWire context or main-loop setup failed.
    ContextCreation,
    /// The owned remote descriptor could not be connected.
    Connection,
    /// The node stream could not be created or connected.
    StreamCreation,
    /// The stream did not negotiate a supported video format.
    FormatNegotiation,
    /// An active stream disconnected or entered a terminal PipeWire state.
    Disconnected,
    /// A stream worker panicked before completing shutdown.
    WorkerPanicked,
}

/// Actionable low-level failure returned by the transport boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamError {
    /// Broad failure category for programmatic handling.
    pub kind: StreamErrorKind,
    /// Context from the underlying PipeWire operation, when available.
    pub message: String,
}

impl StreamError {
    /// Creates an error with a typed category and human-readable context.
    pub fn new(kind: StreamErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for StreamError {}

/// One immutable latest-frame result with its per-stream sequence number.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameSnapshot {
    /// Monotonically increasing sequence assigned on successful publication.
    pub sequence: u64,
    /// Owned renderer-neutral frame data.
    pub frame: Arc<CapturedFrame>,
}

#[derive(Default)]
struct LatestFrameState {
    last_sequence: u64,
    latest: Option<Arc<FrameSnapshot>>,
}

/// A bounded, single-slot frame store intended for one transport stream.
///
/// The store retains at most one snapshot. Consumers obtain a cloned `Arc` and
/// must not retain old snapshots indefinitely if a strict total memory bound is
/// required. All accessors use `try_lock`; they never wait behind another
/// publisher or reader. Sequence numbering begins at one and is not reset when
/// the slot is cleared.
#[derive(Default)]
pub struct LatestFrameStore {
    state: Mutex<LatestFrameState>,
}

impl LatestFrameStore {
    /// Creates an empty latest-frame slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the current snapshot without waiting for another access.
    ///
    /// Returns the newly assigned sequence, or an error if the slot is
    /// contended, poisoned, or its sequence counter is exhausted.
    pub fn try_publish(&self, frame: Arc<CapturedFrame>) -> Result<u64, LatestFrameError> {
        let mut state = self.state.try_lock().map_err(map_lock_error)?;
        let sequence = state
            .last_sequence
            .checked_add(1)
            .ok_or(LatestFrameError::SequenceExhausted)?;
        let snapshot = Arc::new(FrameSnapshot { sequence, frame });
        state.last_sequence = sequence;
        state.latest = Some(snapshot);
        Ok(sequence)
    }

    /// Returns the current snapshot without waiting for a publisher.
    pub fn try_latest(&self) -> Result<Option<Arc<FrameSnapshot>>, LatestFrameError> {
        self.state
            .try_lock()
            .map(|state| state.latest.clone())
            .map_err(map_lock_error)
    }

    /// Removes the current snapshot without resetting its sequence counter.
    pub fn try_clear(&self) -> Result<(), LatestFrameError> {
        let mut state = self.state.try_lock().map_err(map_lock_error)?;
        state.latest = None;
        Ok(())
    }
}

/// Nonblocking latest-frame slot access failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LatestFrameError {
    /// Another access currently holds the short-lived slot lock.
    Contended,
    /// A previous panic poisoned the slot lock.
    Poisoned,
    /// The per-stream sequence number cannot be incremented without wrapping.
    SequenceExhausted,
}

impl fmt::Display for LatestFrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contended => formatter.write_str("latest-frame slot is contended"),
            Self::Poisoned => formatter.write_str("latest-frame slot is poisoned"),
            Self::SequenceExhausted => formatter.write_str("frame sequence is exhausted"),
        }
    }
}

impl std::error::Error for LatestFrameError {}

fn map_lock_error<T>(error: TryLockError<T>) -> LatestFrameError {
    match error {
        TryLockError::WouldBlock => LatestFrameError::Contended,
        TryLockError::Poisoned(_) => LatestFrameError::Poisoned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: u8) -> Arc<CapturedFrame> {
        Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            pixel_format: super::super::PackedPixelFormat::Rgba32,
            pixels: Arc::from([value, 0, 0, 255]),
        })
    }

    #[test]
    fn preferred_frame_size_rejects_empty_dimensions() {
        assert!(FrameSize::new(0, 1).is_none());
        assert!(FrameSize::new(1, 0).is_none());
        assert_eq!(FrameSize::new(1280, 720).unwrap().width(), 1280);
        assert_eq!(FrameSize::new(1280, 720).unwrap().height(), 720);
    }

    #[test]
    fn stream_state_marks_only_stopped_and_failed_as_terminal() {
        assert!(!StreamState::Starting.is_terminal());
        assert!(!StreamState::Streaming.is_terminal());
        assert!(!StreamState::Stopping.is_terminal());
        assert!(StreamState::Stopped.is_terminal());
        assert!(StreamState::Failed(StreamError::new(
            StreamErrorKind::Disconnected,
            "remote closed",
        ))
        .is_terminal());
    }

    #[test]
    fn latest_frame_replaces_old_snapshot_and_increments_sequence() {
        let store = LatestFrameStore::new();
        let first = frame(1);
        let second = frame(2);

        assert_eq!(store.try_publish(first.clone()), Ok(1));
        let held_snapshot = store.try_latest().unwrap().unwrap();
        assert_eq!(held_snapshot.frame, first);

        assert_eq!(store.try_publish(second.clone()), Ok(2));
        let current = store.try_latest().unwrap().unwrap();
        assert_eq!(current.sequence, 2);
        assert_eq!(current.frame, second);
        assert_eq!(held_snapshot.sequence, 1);
        assert_eq!(held_snapshot.frame.pixels.as_ref(), &[1, 0, 0, 255]);
    }

    #[test]
    fn clearing_latest_frame_does_not_reset_sequence() {
        let store = LatestFrameStore::new();
        assert_eq!(store.try_publish(frame(1)), Ok(1));
        store.try_clear().unwrap();
        assert!(store.try_latest().unwrap().is_none());
        assert_eq!(store.try_publish(frame(2)), Ok(2));
    }

    #[test]
    fn latest_frame_access_is_nonblocking_when_contended() {
        let store = LatestFrameStore::new();
        let guard = store.state.lock().unwrap();
        assert_eq!(store.try_latest(), Err(LatestFrameError::Contended));
        assert_eq!(
            store.try_publish(frame(1)),
            Err(LatestFrameError::Contended)
        );
        drop(guard);
        assert!(store.try_latest().unwrap().is_none());
    }

    #[test]
    fn exhausted_sequence_does_not_replace_current_snapshot() {
        let store = LatestFrameStore::new();
        store.try_publish(frame(1)).unwrap();
        store.state.lock().unwrap().last_sequence = u64::MAX;

        assert_eq!(
            store.try_publish(frame(2)),
            Err(LatestFrameError::SequenceExhausted)
        );
        let latest = store.try_latest().unwrap().unwrap();
        assert_eq!(latest.sequence, 1);
        assert_eq!(latest.frame.pixels.as_ref(), &[1, 0, 0, 255]);
    }
}
