//! Asynchronous launch orchestration, bounded observation tracking, and matching.

use super::{WorkerEvent, WorkerEventSender};
use crate::models::system::{ResolutionConfidence, ResolutionEvidence, ResolutionTrace, WindowId};
use launch_core::{
    ActivationContext, DispatchOutcome, LaunchId, LaunchRequest, LaunchStatus, LaunchTarget,
    LaunchTracker, MatchHints, PinId, ProcessMetadata, ProcessRole,
};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const ACTIVATION_TOKEN_WAIT: Duration = Duration::from_millis(80);
const WINDOW_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(8);
const LATE_OBSERVATION_RETENTION: Duration = Duration::from_secs(30);
const COMPLETED_RETENTION: Duration = Duration::from_secs(60);
const MAX_RECENT_WINDOWS: usize = 64;

static NEXT_LAUNCH_ID: AtomicU64 = AtomicU64::new(1);

/// A compact observation of a compositor-reported window for launch matching.
#[derive(Debug, Clone)]
pub struct WindowObservation {
    /// App ID reported by the foreign-toplevel protocol.
    pub app_id: String,
    /// Optional X11 WM_CLASS when another source provides it.
    pub wm_class: Option<String>,
    /// Process ID when Dock can associate one with the window.
    pub process_id: Option<u32>,
    /// Executable identity from supplemental process resolution, if available.
    pub executable: Option<String>,
    /// Existing confidence-ranked evidence for this window's identity.
    pub resolution: ResolutionTrace,
}

/// Launch correlated with a window and the confidence of that association.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowLaunchMatch {
    /// Request whose identity was correlated with the new window.
    pub launch_id: LaunchId,
    /// Stable pin that originated the request.
    pub pin_id: PinId,
    /// Strength of the available matching evidence.
    pub confidence: ResolutionConfidence,
}

/// Failure to queue a launch because the manager worker is no longer available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchManagerError;

impl std::fmt::Display for LaunchManagerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("launch worker is unavailable")
    }
}

impl std::error::Error for LaunchManagerError {}

struct AwaitingToken {
    request: LaunchRequest,
    deadline: Instant,
}

struct PendingLaunch {
    pin_id: PinId,
    target: LaunchTarget,
    match_hints: MatchHints,
    direct_child: Option<ProcessMetadata>,
    observation_deadline: Option<Instant>,
    retain_until: Option<Instant>,
}

/// Owns the launch worker and correlates later application/window observations.
///
/// Calls to this type are made on Dock's state thread; activation and native
/// dispatch run on the worker, so GIO, filesystem scans, and process operations
/// do not block Wayland dispatch or rendering.
pub struct LaunchManager {
    request_tx: Sender<LaunchRequest>,
    event_rx: Receiver<WorkerEvent>,
    notify_fd: Option<Arc<OwnedFd>>,
    tracker: LaunchTracker,
    awaiting_tokens: HashMap<LaunchId, AwaitingToken>,
    pending: HashMap<LaunchId, PendingLaunch>,
    recent_windows: HashMap<WindowId, (WindowObservation, Instant)>,
    window_matches: HashMap<WindowId, WindowLaunchMatch>,
    early_process_exits: HashMap<LaunchId, (ProcessMetadata, bool, Option<i32>)>,
}

impl Default for LaunchManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LaunchManager {
    /// Starts the Linux native launch worker and initializes launch tracking.
    ///
    /// Dispatch runs off the Dock state thread; callers drive result processing
    /// through [`Self::poll`] and register [`Self::wake_fd`] when available.
    pub fn new() -> Self {
        let backend = super::linux::LinuxLaunchBackend::default();
        let notify_fd = match create_eventfd() {
            Ok(fd) => Some(Arc::new(fd)),
            Err(error) => {
                tracing::warn!(%error, "Launch result wakeup is unavailable; using bounded event-loop polling");
                None
            }
        };
        Self::with_dispatcher_and_notify(
            move |request, events| backend.dispatch_for_worker(request, events),
            notify_fd,
        )
    }

    #[cfg(test)]
    fn with_dispatcher(
        dispatch: impl FnMut(&LaunchRequest, &WorkerEventSender) -> launch_core::LaunchResult
            + Send
            + 'static,
    ) -> Self {
        Self::with_dispatcher_and_notify(dispatch, None)
    }

    fn with_dispatcher_and_notify(
        mut dispatch: impl FnMut(&LaunchRequest, &WorkerEventSender) -> launch_core::LaunchResult
            + Send
            + 'static,
        notify_fd: Option<Arc<OwnedFd>>,
    ) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<LaunchRequest>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let worker_events = WorkerEventSender::new(event_tx, notify_fd.clone());
        thread::Builder::new()
            .name("dock-launch-worker".to_owned())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    let result = dispatch(&request, &worker_events);
                    let _ = worker_events.send(WorkerEvent::Completed {
                        launch_id: request.launch_id.clone(),
                        result,
                    });
                }
            })
            .expect("launch worker thread should start");

        Self {
            request_tx,
            event_rx,
            notify_fd,
            tracker: LaunchTracker::default(),
            awaiting_tokens: HashMap::new(),
            pending: HashMap::new(),
            recent_windows: HashMap::new(),
            window_matches: HashMap::new(),
            early_process_exits: HashMap::new(),
        }
    }

    /// Queues a typed launch request and returns its generated correlation ID.
    ///
    /// When `await_activation_token` is true, the request waits for the optional
    /// compositor token for at most 80ms, then proceeds without it. A token that
    /// arrives after timeout is ignored and cannot cause a second dispatch.
    ///
    /// # Errors
    /// Returns [`LaunchManagerError`] if the launch worker is no longer available.
    pub fn submit(
        &mut self,
        mut request: LaunchRequest,
        await_activation_token: bool,
    ) -> Result<LaunchId, LaunchManagerError> {
        let launch_id = new_launch_id();
        request.launch_id = launch_id.clone();
        self.tracker.begin(launch_id.clone());
        self.pending.insert(
            launch_id.clone(),
            PendingLaunch {
                pin_id: request.pin_id.clone(),
                target: request.target.clone(),
                match_hints: request.match_hints.clone(),
                direct_child: None,
                observation_deadline: None,
                retain_until: None,
            },
        );

        if await_activation_token {
            self.awaiting_tokens.insert(
                launch_id.clone(),
                AwaitingToken {
                    request,
                    deadline: Instant::now() + ACTIVATION_TOKEN_WAIT,
                },
            );
        } else if self.dispatch_request(request).is_err() {
            self.forget_launch(&launch_id);
            return Err(LaunchManagerError);
        }
        Ok(launch_id)
    }

    /// Supplies a compositor token to a request still waiting for activation.
    ///
    /// Returns `false` for an unknown, already dispatched, or expired request.
    /// If this call notices the expiry before the event loop does, it still
    /// queues the launch without the token; the return value is not a cancel
    /// result.
    pub fn provide_activation_token(&mut self, launch_id: &LaunchId, token: String) -> bool {
        let Some(mut pending) = self.awaiting_tokens.remove(launch_id) else {
            return false;
        };
        if pending.deadline <= Instant::now() {
            if self.dispatch_request(pending.request).is_err() {
                self.forget_launch(launch_id);
            }
            return false;
        }
        pending.request.activation = Some(ActivationContext { token: Some(token) });
        if self.dispatch_request(pending.request).is_err() {
            self.forget_launch(launch_id);
            return false;
        }
        true
    }

    /// Polls worker outcomes, dispatches requests whose token wait expired, and
    /// records observation timeouts without retrying accepted launches.
    ///
    /// # Returns
    /// `true` if polling changed launch state or dispatched an expired request.
    pub fn poll(&mut self) -> bool {
        self.poll_at(Instant::now())
    }

    /// Returns the eventfd that wakes Dock when a worker event is queued.
    ///
    /// The descriptor is borrowed from this manager and remains valid only
    /// while the manager is alive. `None` means eventfd setup failed; in that
    /// case callers must use [`Self::next_timeout`] for bounded polling.
    pub fn wake_fd(&self) -> Option<RawFd> {
        self.notify_fd.as_ref().map(|fd| fd.as_raw_fd())
    }

    /// Drains the eventfd counter after the main loop observes [`Self::wake_fd`]
    /// as readable. The receiver must still call [`Self::poll`] afterward;
    /// eventfd counts may coalesce multiple queued worker events.
    pub fn drain_wakeup(&self) {
        let Some(fd) = self.wake_fd() else {
            return;
        };
        let mut value = 0_u64;
        loop {
            // SAFETY: `fd` is borrowed from this manager's owned eventfd, and
            // `value` is writable, aligned storage for the requested 8 bytes.
            let read = unsafe {
                libc::read(
                    fd,
                    (&mut value as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if read > 0 {
                continue;
            }
            if read == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                tracing::debug!(%error, "Could not drain launch result eventfd");
            }
            break;
        }
    }

    /// Delay until the next token or observation deadline, if one is pending.
    pub fn next_timeout(&self) -> Option<Duration> {
        let next_deadline = self
            .awaiting_tokens
            .values()
            .map(|pending| pending.deadline)
            .chain(
                self.pending
                    .values()
                    .filter_map(|pending| pending.observation_deadline),
            )
            .min()?;
        Some(next_deadline.saturating_duration_since(Instant::now()))
    }

    fn poll_at(&mut self, now: Instant) -> bool {
        let mut changed = self.dispatch_expired_tokens(now);
        loop {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    self.apply_worker_event(event, now);
                    changed = true;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        changed |= self.expire_observations(now);
        self.prune_completed(now);
        changed
    }

    /// Returns the latest lifecycle status for an in-memory launch record.
    pub fn status(&self, launch_id: &LaunchId) -> Option<LaunchStatus> {
        self.tracker.status(launch_id)
    }

    /// Marks an application identity as observed without implying a window.
    pub fn observe_application(&mut self, launch_id: &LaunchId) -> bool {
        let Some(current) = self.tracker.status(launch_id) else {
            return false;
        };
        if self
            .tracker
            .transition(launch_id, LaunchStatus::ApplicationObserved)
            .is_err()
        {
            return false;
        }
        if let Some(pending) = self.pending.get_mut(launch_id) {
            pending.observation_deadline = Some(Instant::now() + WINDOW_OBSERVATION_TIMEOUT);
        }
        tracing::debug!(%launch_id, ?current, "Launch application identity observed");
        true
    }

    /// Correlates a newly resolved window with the best matching pending launch.
    /// Exact app-ID/process evidence outranks executable-based heuristics; ties
    /// between distinct launches are left unmatched rather than guessed.
    pub fn observe_window(
        &mut self,
        window_id: WindowId,
        observation: &WindowObservation,
    ) -> Option<WindowLaunchMatch> {
        let mut best: Option<(LaunchId, ResolutionConfidence)> = None;
        let mut ambiguous = false;
        for (launch_id, pending) in &self.pending {
            let Some(status) = self.tracker.status(launch_id) else {
                continue;
            };
            if !matches!(
                status,
                LaunchStatus::Accepted
                    | LaunchStatus::ProcessObserved
                    | LaunchStatus::ApplicationObserved
                    | LaunchStatus::EarlyExit
                    | LaunchStatus::ObservationTimedOut
            ) {
                continue;
            }
            let Some(confidence) = match_window(pending, observation) else {
                continue;
            };
            match best {
                None => {
                    best = Some((launch_id.clone(), confidence));
                    ambiguous = false;
                }
                Some((_, current)) if confidence > current => {
                    best = Some((launch_id.clone(), confidence));
                    ambiguous = false;
                }
                Some((ref current_id, current))
                    if confidence == current && current_id != launch_id =>
                {
                    ambiguous = true;
                }
                _ => {}
            }
        }
        if ambiguous || best.is_none() {
            self.cache_recent_window(window_id, observation);
            return None;
        }
        let (launch_id, confidence) = best?;
        if self.tracker.status(&launch_id) != Some(LaunchStatus::ApplicationObserved)
            && self
                .tracker
                .transition(&launch_id, LaunchStatus::ApplicationObserved)
                .is_err()
        {
            return None;
        }
        if self
            .tracker
            .transition(&launch_id, LaunchStatus::WindowObserved)
            .is_err()
        {
            return None;
        }
        self.recent_windows.remove(&window_id);
        let pending = self.pending.get_mut(&launch_id)?;
        pending.observation_deadline = None;
        pending.retain_until = Some(Instant::now() + COMPLETED_RETENTION);
        let matched = WindowLaunchMatch {
            launch_id: launch_id.clone(),
            pin_id: pending.pin_id.clone(),
            confidence,
        };
        self.window_matches
            .insert(window_id.clone(), matched.clone());
        tracing::debug!(
            %launch_id,
            pin_id = %matched.pin_id,
            window_id = window_id.0.protocol_id(),
            ?confidence,
            "Observed window correlated with launch"
        );
        Some(matched)
    }

    /// Returns the launch correlation associated with a currently open window.
    pub fn launch_for_window(&self, window_id: &WindowId) -> Option<&WindowLaunchMatch> {
        self.window_matches.get(window_id)
    }

    /// Removes correlation state when a compositor-reported window closes.
    pub fn forget_window(&mut self, window_id: &WindowId) {
        self.window_matches.remove(window_id);
    }

    fn dispatch_request(&mut self, request: LaunchRequest) -> Result<(), LaunchManagerError> {
        self.request_tx
            .send(request)
            .map_err(|_| LaunchManagerError)
    }

    fn dispatch_expired_tokens(&mut self, now: Instant) -> bool {
        let expired: Vec<_> = self
            .awaiting_tokens
            .iter()
            .filter_map(|(id, pending)| (pending.deadline <= now).then(|| id.clone()))
            .collect();
        for launch_id in &expired {
            if let Some(pending) = self.awaiting_tokens.remove(launch_id) {
                if self.dispatch_request(pending.request).is_err() {
                    tracing::error!(%launch_id, "Could not dispatch launch after activation-token timeout");
                    self.forget_launch(launch_id);
                }
            }
        }
        !expired.is_empty()
    }

    fn apply_worker_event(&mut self, event: WorkerEvent, now: Instant) {
        match event {
            WorkerEvent::Dispatching { launch_id } => {
                self.transition(&launch_id, LaunchStatus::Dispatching);
            }
            WorkerEvent::Completed { launch_id, result } => {
                for diagnostic in &result.diagnostics {
                    tracing::warn!(%launch_id, diagnostic, "Launch diagnostic");
                }
                match result.outcome {
                    DispatchOutcome::Accepted => {
                        self.transition(&launch_id, LaunchStatus::Accepted);
                        if let Some(process) = result.direct_child {
                            if let Some(pending) = self.pending.get_mut(&launch_id) {
                                pending.direct_child = Some(process.clone());
                                pending.observation_deadline =
                                    Some(now + WINDOW_OBSERVATION_TIMEOUT);
                                pending.retain_until = Some(
                                    now + WINDOW_OBSERVATION_TIMEOUT + LATE_OBSERVATION_RETENTION,
                                );
                            }
                            self.transition(&launch_id, LaunchStatus::ProcessObserved);
                            if let Some((exited, success, exit_code)) =
                                self.early_process_exits.remove(&launch_id)
                            {
                                self.process_exited(&launch_id, exited, success, exit_code);
                            }
                        } else if let Some(pending) = self.pending.get_mut(&launch_id) {
                            pending.observation_deadline = Some(now + WINDOW_OBSERVATION_TIMEOUT);
                            pending.retain_until =
                                Some(now + WINDOW_OBSERVATION_TIMEOUT + LATE_OBSERVATION_RETENTION);
                        }
                    }
                    DispatchOutcome::Failed { diagnostic } => {
                        self.transition(&launch_id, LaunchStatus::DefinitiveFailure);
                        if let Some(pending) = self.pending.get_mut(&launch_id) {
                            pending.retain_until = Some(now + COMPLETED_RETENTION);
                        }
                        tracing::error!(%launch_id, %diagnostic, "Application launch dispatch failed");
                    }
                }
                self.reconcile_recent_windows(now);
            }
            WorkerEvent::Diagnostic {
                launch_id,
                message,
                is_error,
            } => {
                if is_error {
                    tracing::error!(%launch_id, diagnostic = %message, "Application runtime error");
                } else {
                    tracing::warn!(%launch_id, diagnostic = %message, "Application runtime warning");
                }
            }
            WorkerEvent::ProcessExited {
                launch_id,
                process,
                success,
                exit_code,
            } => {
                if self
                    .pending
                    .get(&launch_id)
                    .and_then(|pending| pending.direct_child.as_ref())
                    .is_some()
                {
                    self.process_exited(&launch_id, process, success, exit_code);
                } else {
                    // The watcher may report exit before dispatch completion
                    // supplies child metadata; classify it after both events arrive.
                    self.early_process_exits
                        .insert(launch_id, (process, success, exit_code));
                }
            }
        }
    }

    fn process_exited(
        &mut self,
        launch_id: &LaunchId,
        process: ProcessMetadata,
        success: bool,
        exit_code: Option<i32>,
    ) {
        if process.role == ProcessRole::LauncherHelper {
            tracing::debug!(%launch_id, pid = process.pid, success, exit_code, "Legacy launcher helper exited");
            return;
        }
        if let Some(status) = self.tracker.status(launch_id) {
            if matches!(
                status,
                LaunchStatus::Accepted | LaunchStatus::ProcessObserved
            ) {
                self.transition(launch_id, LaunchStatus::EarlyExit);
            }
        }
        if success {
            tracing::debug!(%launch_id, pid = process.pid, exit_code, "Direct child exited");
        } else {
            tracing::warn!(%launch_id, pid = process.pid, exit_code, "Direct child exited before application/window observation");
        }
    }

    fn expire_observations(&mut self, now: Instant) -> bool {
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(id, pending)| {
                pending
                    .observation_deadline
                    .filter(|deadline| *deadline <= now)
                    .map(|_| id.clone())
            })
            .collect();
        for launch_id in &expired {
            let transitioned = self
                .tracker
                .transition(launch_id, LaunchStatus::ObservationTimedOut)
                .is_ok();
            if let Some(pending) = self.pending.get_mut(launch_id) {
                pending.observation_deadline = None;
                if transitioned {
                    // The compositor may publish a window after this deadline,
                    // so keep the accepted request briefly matchable.
                    pending.retain_until = Some(now + LATE_OBSERVATION_RETENTION);
                }
            }
            if transitioned {
                if let Some(pending) = self.pending.get(&launch_id) {
                    tracing::warn!(
                        %launch_id,
                        pin_id = %pending.pin_id,
                        target = ?pending.target,
                        "Launch was accepted but no matching window was observed before timeout; the timeout alone does not trigger a retry"
                    );
                }
            }
        }
        !expired.is_empty()
    }

    fn prune_completed(&mut self, now: Instant) {
        self.recent_windows
            .retain(|_, (_, deadline)| *deadline > now);
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(id, pending)| {
                pending
                    .retain_until
                    .filter(|deadline| *deadline <= now)
                    .map(|_| id.clone())
            })
            .collect();
        for launch_id in expired {
            self.pending.remove(&launch_id);
            self.awaiting_tokens.remove(&launch_id);
            self.early_process_exits.remove(&launch_id);
            self.tracker.forget(&launch_id);
        }
    }

    fn transition(&mut self, launch_id: &LaunchId, status: LaunchStatus) {
        if let Err(error) = self.tracker.transition(launch_id, status) {
            tracing::debug!(%launch_id, %error, "Ignored out-of-order launch lifecycle event");
            return;
        }
        if let Some(pending) = self.pending.get_mut(launch_id) {
            if status == LaunchStatus::DefinitiveFailure {
                pending.observation_deadline = None;
            }
        }
    }

    fn forget_launch(&mut self, launch_id: &LaunchId) {
        self.awaiting_tokens.remove(launch_id);
        self.pending.remove(launch_id);
        self.early_process_exits.remove(launch_id);
        self.tracker.forget(launch_id);
    }

    fn cache_recent_window(&mut self, window_id: WindowId, observation: &WindowObservation) {
        if !self.recent_windows.contains_key(&window_id)
            && self.recent_windows.len() >= MAX_RECENT_WINDOWS
        {
            if let Some(oldest) = self
                .recent_windows
                .iter()
                .min_by_key(|(_, (_, deadline))| *deadline)
                .map(|(id, _)| id.clone())
            {
                self.recent_windows.remove(&oldest);
            }
        }
        self.recent_windows.entry(window_id).or_insert_with(|| {
            (
                observation.clone(),
                Instant::now() + WINDOW_OBSERVATION_TIMEOUT,
            )
        });
    }

    fn reconcile_recent_windows(&mut self, now: Instant) {
        let recent: Vec<_> = self
            .recent_windows
            .iter()
            .filter(|(_, (_, deadline))| *deadline > now)
            .map(|(window_id, (observation, _))| (window_id.clone(), observation.clone()))
            .collect();
        for (window_id, observation) in recent {
            self.observe_window(window_id, &observation);
        }
    }
}

fn new_launch_id() -> LaunchId {
    LaunchId::new(format!(
        "{}-{}",
        std::process::id(),
        NEXT_LAUNCH_ID.fetch_add(1, Ordering::Relaxed)
    ))
}

fn create_eventfd() -> io::Result<OwnedFd> {
    // SAFETY: `eventfd` has no pointer arguments and returns a fresh descriptor
    // on success; ownership is transferred to `OwnedFd` exactly once below.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call above returned a new descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn match_window(
    pending: &PendingLaunch,
    window: &WindowObservation,
) -> Option<ResolutionConfidence> {
    if pending.direct_child.as_ref().is_some_and(|process| {
        process.role == ProcessRole::ApplicationCandidate && window.process_id == Some(process.pid)
    }) {
        return Some(ResolutionConfidence::Exact);
    }

    let observed_ids = std::iter::once(window.app_id.as_str())
        .chain(window.wm_class.as_deref())
        .collect::<Vec<_>>();
    let expected_ids = expected_ids(&pending.target, &pending.match_hints);
    if observed_ids.iter().any(|observed| {
        expected_ids
            .iter()
            .any(|expected| normalized_identity(observed) == normalized_identity(expected))
    }) {
        return Some(ResolutionConfidence::Exact);
    }

    let Some(executable) = window.executable.as_deref() else {
        return None;
    };
    let executable = executable_name(executable);
    let expected_executables = expected_executables(&pending.target, &pending.match_hints);
    if !expected_executables
        .iter()
        .any(|expected| executable_name(expected).eq_ignore_ascii_case(executable))
    {
        return None;
    }
    if window.resolution.has(ResolutionEvidence::ExecutableName)
        || window.resolution.has(ResolutionEvidence::ExecutablePath)
    {
        Some(
            window
                .resolution
                .confidence
                .max(ResolutionConfidence::Probable)
                .min(ResolutionConfidence::Strong),
        )
    } else {
        Some(ResolutionConfidence::Heuristic)
    }
}

fn expected_ids<'a>(target: &'a LaunchTarget, hints: &'a MatchHints) -> Vec<&'a str> {
    let mut ids = hints
        .linux
        .app_ids
        .iter()
        .chain(&hints.linux.wm_classes)
        .chain(&hints.linux.desktop_ids)
        .map(String::as_str)
        .collect::<Vec<_>>();
    match target {
        LaunchTarget::Desktop { desktop_id } => ids.push(desktop_id),
        LaunchTarget::DesktopFile { path } => {
            if let Some(stem) = Path::new(path).file_stem().and_then(|stem| stem.to_str()) {
                ids.push(stem);
            }
        }
        LaunchTarget::LegacyAppId { app_id } => ids.push(app_id),
        LaunchTarget::Uri { .. } | LaunchTarget::Command { .. } => {}
    }
    ids
}

fn expected_executables<'a>(target: &'a LaunchTarget, hints: &'a MatchHints) -> Vec<&'a str> {
    let mut executables = hints
        .linux
        .executables
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    if let LaunchTarget::Command { argv } = target {
        if let Some(program) = argv.first() {
            executables.push(program);
        }
    }
    executables
}

fn normalized_identity(identity: &str) -> String {
    identity
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(identity.trim())
        .to_ascii_lowercase()
}

fn executable_name(executable: &str) -> &str {
    Path::new(executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use launch_core::{DispatchOutcome, EnvironmentPolicy, LaunchResult, PinDocument};
    use std::sync::mpsc;

    fn request() -> LaunchRequest {
        LaunchRequest {
            launch_id: LaunchId::new("placeholder"),
            pin_id: PinId::new("pin-a"),
            target: LaunchTarget::Desktop {
                desktop_id: "org.example.Editor.desktop".to_owned(),
            },
            desktop_action: None,
            match_hints: MatchHints::default(),
            files: Vec::new(),
            environment: EnvironmentPolicy::default(),
            activation: None,
            cwd: None,
        }
    }

    fn accepted() -> LaunchResult {
        LaunchResult {
            outcome: DispatchOutcome::Accepted,
            direct_child: None,
            diagnostics: Vec::new(),
        }
    }

    fn wait_for_status(manager: &mut LaunchManager, launch_id: &LaunchId, expected: LaunchStatus) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            manager.poll();
            if manager.status(launch_id) == Some(expected) {
                return;
            }
            thread::yield_now();
        }
        assert_eq!(manager.status(launch_id), Some(expected));
    }

    #[test]
    fn accepted_dispatch_times_out_without_retrying() {
        let (count_tx, count_rx) = mpsc::channel();
        let mut manager = LaunchManager::with_dispatcher(move |request, events| {
            count_tx.send(()).unwrap();
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            accepted()
        });
        let launch_id = manager.submit(request(), false).unwrap();
        count_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        wait_for_status(&mut manager, &launch_id, LaunchStatus::Accepted);
        manager.expire_observations(
            Instant::now() + WINDOW_OBSERVATION_TIMEOUT + Duration::from_millis(1),
        );

        assert_eq!(
            manager.status(&launch_id),
            Some(LaunchStatus::ObservationTimedOut)
        );
        assert!(count_rx.try_recv().is_err());
    }

    #[test]
    fn late_window_after_timeout_is_correlated_without_redispatch() {
        let (count_tx, count_rx) = mpsc::channel();
        let mut manager = LaunchManager::with_dispatcher(move |request, events| {
            count_tx.send(()).unwrap();
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            accepted()
        });
        let launch_id = manager.submit(request(), false).unwrap();
        count_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        wait_for_status(&mut manager, &launch_id, LaunchStatus::Accepted);
        manager.expire_observations(
            Instant::now() + WINDOW_OBSERVATION_TIMEOUT + Duration::from_millis(1),
        );

        let window_id = WindowId(wayland_client::backend::ObjectId::null());
        let matched = manager
            .observe_window(
                window_id.clone(),
                &observation("org.example.Editor", None, ResolutionTrace::default()),
            )
            .expect("late matching window should still correlate to the accepted launch");

        assert_eq!(matched.launch_id, launch_id);
        assert_eq!(matched.pin_id, PinId::new("pin-a"));
        assert_eq!(matched.confidence, ResolutionConfidence::Exact);
        assert_eq!(
            manager.status(&matched.launch_id),
            Some(LaunchStatus::WindowObserved)
        );
        assert_eq!(
            manager.launch_for_window(&window_id),
            Some(&matched),
            "the window correlation should remain available to Dock state"
        );
        assert!(
            count_rx.try_recv().is_err(),
            "late observation must not retry dispatch"
        );
    }

    fn wezterm_request() -> LaunchRequest {
        let pins = PinDocument::from_legacy_app_ids(&["org.wezfurlong.wezterm".to_owned()]);
        super::super::request_for_app(&pins, "org.wezfurlong.wezterm", Vec::new())
    }

    #[test]
    fn wezterm_bad_display_diagnostic_and_timeout_never_redispatch() {
        let (dispatch_tx, dispatch_rx) = mpsc::channel();
        let mut manager = LaunchManager::with_dispatcher(move |request, events| {
            dispatch_tx.send(request.launch_id.clone()).unwrap();
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            accepted()
        });
        let launch_id = manager.submit(wezterm_request(), false).unwrap();
        assert_eq!(
            dispatch_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            launch_id
        );
        wait_for_status(&mut manager, &launch_id, LaunchStatus::Accepted);

        manager.apply_worker_event(
            WorkerEvent::Diagnostic {
                launch_id: launch_id.clone(),
                message: "wezterm_gui::frontend > Failed to create window: egl GetConfigs to count possible number of configurations: BAD_DISPLAY".to_owned(),
                is_error: true,
            },
            Instant::now(),
        );
        assert_eq!(manager.status(&launch_id), Some(LaunchStatus::Accepted));
        assert!(dispatch_rx.try_recv().is_err());

        manager.expire_observations(
            Instant::now() + WINDOW_OBSERVATION_TIMEOUT + Duration::from_millis(1),
        );
        assert_eq!(
            manager.status(&launch_id),
            Some(LaunchStatus::ObservationTimedOut)
        );
        assert!(dispatch_rx.try_recv().is_err());
    }

    #[test]
    fn activation_token_wait_dispatches_once_with_token_or_after_timeout_without_it() {
        let (seen_tx, seen_rx) = mpsc::channel();
        let mut manager = LaunchManager::with_dispatcher(move |request, events| {
            seen_tx.send(request.activation.clone()).unwrap();
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            accepted()
        });
        let request_id = manager.submit(request(), true).unwrap();
        assert!(seen_rx.try_recv().is_err());
        assert!(manager.provide_activation_token(&request_id, "token-value".to_owned()));
        assert!(matches!(
            seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Some(ActivationContext { token: Some(token) }) if token == "token-value"
        ));
        wait_for_status(&mut manager, &request_id, LaunchStatus::Accepted);
        assert!(!manager.provide_activation_token(&request_id, "late-token".to_owned()));

        let timeout_id = manager.submit(request(), true).unwrap();
        manager.dispatch_expired_tokens(
            Instant::now() + ACTIVATION_TOKEN_WAIT + Duration::from_millis(1),
        );
        assert_eq!(seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(), None);
        wait_for_status(&mut manager, &timeout_id, LaunchStatus::Accepted);

        let late_id = manager.submit(request(), true).unwrap();
        manager.awaiting_tokens.get_mut(&late_id).unwrap().deadline =
            Instant::now() - Duration::from_millis(1);
        assert!(!manager.provide_activation_token(&late_id, "too-late".to_owned()));
        assert_eq!(seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(), None);
        wait_for_status(&mut manager, &late_id, LaunchStatus::Accepted);
    }

    #[test]
    fn direct_child_exit_is_tracked_separately_from_dispatch_acceptance() {
        let mut manager = LaunchManager::with_dispatcher(|request, events| {
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            let process = ProcessMetadata {
                pid: 44,
                start_time: None,
                role: ProcessRole::ApplicationCandidate,
            };
            events
                .send(WorkerEvent::ProcessExited {
                    launch_id: request.launch_id.clone(),
                    process: process.clone(),
                    success: false,
                    exit_code: Some(1),
                })
                .unwrap();
            LaunchResult {
                outcome: DispatchOutcome::Accepted,
                direct_child: Some(process),
                diagnostics: Vec::new(),
            }
        });
        let launch_id = manager.submit(request(), false).unwrap();
        wait_for_status(&mut manager, &launch_id, LaunchStatus::EarlyExit);
    }

    #[test]
    fn a_window_seen_before_dispatch_completion_is_correlated_after_acceptance() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut manager = LaunchManager::with_dispatcher(move |request, events| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            events
                .send(WorkerEvent::Dispatching {
                    launch_id: request.launch_id.clone(),
                })
                .unwrap();
            accepted()
        });
        let launch_id = manager.submit(request(), false).unwrap();
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let window_id = WindowId(wayland_client::backend::ObjectId::null());
        let observation = observation("org.example.Editor", None, ResolutionTrace::default());

        assert!(manager
            .observe_window(window_id.clone(), &observation)
            .is_none());
        release_tx.send(()).unwrap();
        wait_for_status(&mut manager, &launch_id, LaunchStatus::WindowObserved);

        assert_eq!(
            manager
                .launch_for_window(&window_id)
                .map(|matched| matched.launch_id.clone()),
            Some(launch_id)
        );
    }

    fn pending(
        target: LaunchTarget,
        hints: MatchHints,
        direct_child: Option<ProcessMetadata>,
    ) -> PendingLaunch {
        PendingLaunch {
            pin_id: PinId::new("pin-a"),
            target,
            match_hints: hints,
            direct_child,
            observation_deadline: None,
            retain_until: None,
        }
    }

    fn observation(
        app_id: &str,
        executable: Option<&str>,
        resolution: ResolutionTrace,
    ) -> WindowObservation {
        WindowObservation {
            app_id: app_id.to_owned(),
            wm_class: None,
            process_id: None,
            executable: executable.map(str::to_owned),
            resolution,
        }
    }

    #[test]
    fn confidence_ranks_exact_ids_above_resolver_supported_executable_matches() {
        let exact = pending(
            LaunchTarget::Desktop {
                desktop_id: "org.example.Editor.desktop".to_owned(),
            },
            MatchHints::default(),
            None,
        );
        assert_eq!(
            match_window(
                &exact,
                &observation("org.example.Editor", None, ResolutionTrace::default())
            ),
            Some(ResolutionConfidence::Exact)
        );

        let mut hints = MatchHints::default();
        hints.linux.executables.push("editor".to_owned());
        let executable = pending(
            LaunchTarget::LegacyAppId {
                app_id: "old-editor-pin".to_owned(),
            },
            hints,
            None,
        );
        let trace = ResolutionTrace::new(
            ResolutionConfidence::Probable,
            [ResolutionEvidence::ExecutableName],
        );
        assert_eq!(
            match_window(
                &executable,
                &observation("unrelated-id", Some("/usr/bin/editor"), trace)
            ),
            Some(ResolutionConfidence::Probable)
        );
    }

    #[test]
    fn wezterm_process_app_id_matches_its_legacy_pin_launch() {
        let pins = PinDocument::from_legacy_app_ids(&["org.wezfurlong.wezterm".to_owned()]);
        let request = super::super::request_for_app(&pins, "org.wezfurlong.wezterm", Vec::new());
        let expected = pending(request.target, request.match_hints, None);

        assert_eq!(
            match_window(
                &expected,
                &observation("wezterm-gui", None, ResolutionTrace::default())
            ),
            Some(ResolutionConfidence::Exact)
        );
    }

    #[test]
    fn wezterm_canonical_app_id_matches_its_command_launch() {
        let pins = PinDocument::from_legacy_app_ids(&["org.wezfurlong.wezterm".to_owned()]);
        let request = super::super::request_for_app(&pins, "org.wezfurlong.wezterm", Vec::new());
        let expected = pending(request.target, request.match_hints, None);

        assert_eq!(
            match_window(
                &expected,
                &observation("org.wezfurlong.wezterm", None, ResolutionTrace::default())
            ),
            Some(ResolutionConfidence::Exact)
        );
    }

    #[test]
    fn process_identity_is_exact_and_name_only_is_heuristic() {
        let process = ProcessMetadata {
            pid: 77,
            start_time: None,
            role: ProcessRole::ApplicationCandidate,
        };
        let expected = pending(
            LaunchTarget::Command {
                argv: vec!["/opt/example/editor".to_owned()],
            },
            MatchHints::default(),
            Some(process),
        );
        let mut by_pid = observation("unknown", None, ResolutionTrace::default());
        by_pid.process_id = Some(77);
        assert_eq!(
            match_window(&expected, &by_pid),
            Some(ResolutionConfidence::Exact)
        );

        let no_trace = pending(
            LaunchTarget::Command {
                argv: vec!["/opt/example/editor".to_owned()],
            },
            MatchHints::default(),
            None,
        );
        assert_eq!(
            match_window(
                &no_trace,
                &observation("unknown", Some("editor"), ResolutionTrace::default())
            ),
            Some(ResolutionConfidence::Heuristic)
        );
    }
}
