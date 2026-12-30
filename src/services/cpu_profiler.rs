//! Opt-in process CPU creep detection and scoped CPU attribution.
//!
//! Enable with `--features cpu-profiler`. Process CPU is sampled from
//! `CLOCK_PROCESS_CPUTIME_ID`; scoped regions use per-thread CPU time. Nested
//! scopes are reported as exclusive CPU time so parent/child work is not
//! double-counted. Only explicitly scoped regions can be attributed.

/// A named code region measured by the optional CPU profiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Phase {
    /// Wayland event queue dispatch.
    WaylandDispatch = 0,
    /// Processing queued application/domain events.
    DomainEvents = 1,
    /// Draining background service channels and applying snapshots.
    BackgroundUpdates = 2,
    /// Interaction, animation, and frame-state updates.
    InteractionAndAnimation = 3,
    /// The complete application draw operation, excluding scoped child phases.
    AppStateDraw = 4,
    /// Main dock content rendering, excluding scoped child phases.
    MainDockDraw = 5,
    /// Wayland DMA-BUF buffer proxy creation.
    DmabufBufferCreate = 6,
    /// Main dock GPU texture rendering at the application call site.
    WgpuTextureRender = 7,
    /// Dock app cache refresh.
    DockCacheRefresh = 8,
    /// Event-loop poll preparation and wait.
    Poll = 9,
    /// Pointer and click interaction update.
    InteractionUpdate = 10,
    /// Time spent retrieving a PipeWire buffer from its stream.
    PipewireFrameAcquisition = 11,
    /// Copying, packing, and cropping borrowed PipeWire pixel data.
    PipewireFrameCopy = 12,
    /// Pixel format conversion and optional CPU downscaling.
    PipewireFrameConversion = 13,
    /// Publishing an owned frame into shared stream state.
    PipewireFramePublish = 14,
    /// Reading and returning a captured frame to the UI/render path.
    PipewireFrameDelivery = 15,
}

#[cfg(feature = "cpu-profiler")]
const PHASE_COUNT: usize = 16;
#[cfg(feature = "cpu-profiler")]
const PHASES: [Phase; PHASE_COUNT] = [
    Phase::WaylandDispatch,
    Phase::DomainEvents,
    Phase::BackgroundUpdates,
    Phase::InteractionAndAnimation,
    Phase::AppStateDraw,
    Phase::MainDockDraw,
    Phase::DmabufBufferCreate,
    Phase::WgpuTextureRender,
    Phase::DockCacheRefresh,
    Phase::Poll,
    Phase::InteractionUpdate,
    Phase::PipewireFrameAcquisition,
    Phase::PipewireFrameCopy,
    Phase::PipewireFrameConversion,
    Phase::PipewireFramePublish,
    Phase::PipewireFrameDelivery,
];
#[cfg(feature = "cpu-profiler")]
const PIPEWIRE_PHASES: [Phase; 5] = [
    Phase::PipewireFrameAcquisition,
    Phase::PipewireFrameCopy,
    Phase::PipewireFrameConversion,
    Phase::PipewireFramePublish,
    Phase::PipewireFrameDelivery,
];

#[cfg(feature = "cpu-profiler")]
impl Phase {
    const fn name(self) -> &'static str {
        match self {
            Self::WaylandDispatch => "wayland_dispatch",
            Self::DomainEvents => "domain_events",
            Self::BackgroundUpdates => "background_updates",
            Self::InteractionAndAnimation => "interaction_animation",
            Self::AppStateDraw => "app_state_draw",
            Self::MainDockDraw => "main_dock_draw",
            Self::DmabufBufferCreate => "dmabuf_buffer_create",
            Self::WgpuTextureRender => "wgpu_texture_render",
            Self::DockCacheRefresh => "dock_cache_refresh",
            Self::Poll => "poll",
            Self::InteractionUpdate => "interaction_update",
            Self::PipewireFrameAcquisition => "pipewire_acquire",
            Self::PipewireFrameCopy => "pipewire_copy",
            Self::PipewireFrameConversion => "pipewire_convert",
            Self::PipewireFramePublish => "pipewire_publish",
            Self::PipewireFrameDelivery => "pipewire_delivery",
        }
    }
}

/// A diagnostic event counted by the profiler without allocating on the hot path.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// A new Wayland `wl_buffer` proxy was successfully created.
    DmabufBufferCreated,
    /// The dock app/running-window caches were rebuilt.
    DockCacheRebuilt,
}

#[cfg(feature = "cpu-profiler")]
mod enabled {
    use super::{Event, Phase, PHASES, PHASE_COUNT, PIPEWIRE_PHASES};
    use std::cell::RefCell;
    use std::marker::PhantomData;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
    const BASELINE_WINDOWS: usize = 6;
    const RECENT_WINDOWS: usize = 3;
    const ALERT_WINDOWS: usize = 3;
    const HISTORY_LIMIT: usize = 24;
    const RELATIVE_RISE: f64 = 1.35;
    const MINIMUM_RISE_PERCENT_POINTS: f64 = 1.0;

    struct PhaseCounters {
        calls: AtomicU64,
        cpu_ns: AtomicU64,
        wall_ns: AtomicU64,
    }

    impl PhaseCounters {
        const fn new() -> Self {
            Self {
                calls: AtomicU64::new(0),
                cpu_ns: AtomicU64::new(0),
                wall_ns: AtomicU64::new(0),
            }
        }
    }

    static PHASE_COUNTERS: [PhaseCounters; PHASE_COUNT] = [
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
        PhaseCounters::new(),
    ];
    static BUFFER_CREATIONS: AtomicU64 = AtomicU64::new(0);
    static CACHE_REBUILDS: AtomicU64 = AtomicU64::new(0);
    static STARTED: AtomicBool = AtomicBool::new(false);

    struct ScopeFrame {
        phase: Phase,
        start_cpu_ns: u64,
        start_wall: Instant,
        child_cpu_ns: u64,
        child_wall_ns: u64,
    }

    thread_local! {
        static SCOPE_STACK: RefCell<Vec<ScopeFrame>> = RefCell::new(Vec::with_capacity(16));
    }

    /// RAII guard that records exclusive per-thread CPU time for a code region.
    pub struct Scope {
        active: bool,
        _not_send: PhantomData<Rc<()>>,
    }

    impl Scope {
        fn new(phase: Phase) -> Self {
            let Some(start_cpu_ns) = thread_cpu_time_ns() else {
                return Self {
                    active: false,
                    _not_send: PhantomData,
                };
            };
            SCOPE_STACK.with(|stack| {
                stack.borrow_mut().push(ScopeFrame {
                    phase,
                    start_cpu_ns,
                    start_wall: Instant::now(),
                    child_cpu_ns: 0,
                    child_wall_ns: 0,
                });
            });
            Self {
                active: true,
                _not_send: PhantomData,
            }
        }
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let end_cpu_ns = thread_cpu_time_ns();
            SCOPE_STACK.with(|stack| {
                let mut stack = stack.borrow_mut();
                let Some(frame) = stack.pop() else {
                    return;
                };
                let inclusive_wall_ns =
                    frame.start_wall.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                let inclusive_cpu_ns = end_cpu_ns
                    .map(|end| end.saturating_sub(frame.start_cpu_ns))
                    .unwrap_or_default();
                if let Some(parent) = stack.last_mut() {
                    parent.child_cpu_ns = parent.child_cpu_ns.saturating_add(inclusive_cpu_ns);
                    parent.child_wall_ns = parent.child_wall_ns.saturating_add(inclusive_wall_ns);
                }
                if end_cpu_ns.is_some() {
                    let counters = &PHASE_COUNTERS[frame.phase as usize];
                    counters.calls.fetch_add(1, Ordering::Relaxed);
                    counters.cpu_ns.fetch_add(
                        inclusive_cpu_ns.saturating_sub(frame.child_cpu_ns),
                        Ordering::Relaxed,
                    );
                    counters.wall_ns.fetch_add(
                        inclusive_wall_ns.saturating_sub(frame.child_wall_ns),
                        Ordering::Relaxed,
                    );
                }
            });
        }
    }

    #[derive(Clone, Copy, Default)]
    struct PhaseSample {
        calls: u64,
        cpu_ns: u64,
        wall_ns: u64,
    }

    #[derive(Clone, Copy)]
    struct WindowSample {
        process_cpu_percent: f64,
        phase_cpu_percent: [f64; PHASE_COUNT],
    }

    struct Alert {
        baseline: f64,
        recent_median: f64,
        threshold: f64,
        slope_per_window: f64,
        phase_deltas: [f64; PHASE_COUNT],
    }

    #[derive(Default)]
    struct DriftDetector {
        history: std::collections::VecDeque<WindowSample>,
        baseline_cpu_percent: Option<f64>,
        baseline_phase_percent: [f64; PHASE_COUNT],
        consecutive_elevated: usize,
        alert_active: bool,
    }

    impl DriftDetector {
        fn observe(&mut self, sample: WindowSample) -> Option<Alert> {
            if self.history.len() == HISTORY_LIMIT {
                self.history.pop_front();
            }
            self.history.push_back(sample);

            if self.baseline_cpu_percent.is_none() {
                if self.history.len() < BASELINE_WINDOWS {
                    return None;
                }
                let initial: Vec<_> = self
                    .history
                    .iter()
                    .take(BASELINE_WINDOWS)
                    .copied()
                    .collect();
                let mut cpu_values: Vec<_> = initial
                    .iter()
                    .map(|window| window.process_cpu_percent)
                    .collect();
                cpu_values.sort_by(f64::total_cmp);
                self.baseline_cpu_percent = Some(median_sorted(&cpu_values));
                for (phase_index, baseline) in self.baseline_phase_percent.iter_mut().enumerate() {
                    *baseline = initial
                        .iter()
                        .map(|window| window.phase_cpu_percent[phase_index])
                        .sum::<f64>()
                        / initial.len() as f64;
                }
                return None;
            }

            let baseline = self.baseline_cpu_percent.unwrap_or_default();
            let recent: Vec<_> = self.history.iter().rev().take(RECENT_WINDOWS).collect();
            let mut recent_values: Vec<_> = recent
                .iter()
                .map(|window| window.process_cpu_percent)
                .collect();
            recent_values.sort_by(f64::total_cmp);
            let recent_median = median_sorted(&recent_values);
            let threshold = (baseline * RELATIVE_RISE).max(baseline + MINIMUM_RISE_PERCENT_POINTS);
            let elevated = recent.len() == RECENT_WINDOWS && recent_median >= threshold;

            if elevated {
                self.consecutive_elevated += 1;
            } else {
                self.consecutive_elevated = 0;
                if recent_median < threshold * 0.9 {
                    self.alert_active = false;
                }
            }

            if !elevated || self.consecutive_elevated < ALERT_WINDOWS || self.alert_active {
                return None;
            }
            self.alert_active = true;

            let mut phase_deltas = [0.0; PHASE_COUNT];
            for (phase_index, delta) in phase_deltas.iter_mut().enumerate() {
                let recent_phase_average = recent
                    .iter()
                    .map(|window| window.phase_cpu_percent[phase_index])
                    .sum::<f64>()
                    / recent.len() as f64;
                *delta = recent_phase_average - self.baseline_phase_percent[phase_index];
            }

            Some(Alert {
                baseline,
                recent_median,
                threshold,
                slope_per_window: regression_slope(&self.history),
                phase_deltas,
            })
        }
    }

    fn median_sorted(values: &[f64]) -> f64 {
        if values.is_empty() {
            return 0.0;
        }
        let middle = values.len() / 2;
        if values.len().is_multiple_of(2) {
            (values[middle - 1] + values[middle]) / 2.0
        } else {
            values[middle]
        }
    }

    fn regression_slope(history: &std::collections::VecDeque<WindowSample>) -> f64 {
        let count = history.len().min(6);
        if count < 2 {
            return 0.0;
        }
        let values: Vec<_> = history
            .iter()
            .rev()
            .take(count)
            .map(|sample| sample.process_cpu_percent)
            .collect();
        let n = values.len() as f64;
        let mean_x = (n - 1.0) / 2.0;
        let mean_y = values.iter().sum::<f64>() / n;
        let (numerator, denominator) = values.iter().enumerate().fold(
            (0.0, 0.0),
            |(numerator, denominator), (index, value)| {
                let dx = (n - index as f64 - 1.0) - mean_x;
                (numerator + dx * (value - mean_y), denominator + dx * dx)
            },
        );
        if denominator == 0.0 {
            0.0
        } else {
            numerator / denominator
        }
    }

    fn thread_cpu_time_ns() -> Option<u64> {
        clock_time_ns(libc::CLOCK_THREAD_CPUTIME_ID)
    }

    fn process_cpu_time_ns() -> Option<u64> {
        clock_time_ns(libc::CLOCK_PROCESS_CPUTIME_ID)
    }

    fn clock_time_ns(clock_id: libc::clockid_t) -> Option<u64> {
        let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: `time` points to writable storage for a `timespec`.
        if unsafe { libc::clock_gettime(clock_id, time.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `clock_gettime` returned success and initialized `time`.
        let time = unsafe { time.assume_init() };
        let seconds = u64::try_from(time.tv_sec).ok()?;
        let nanoseconds = u64::try_from(time.tv_nsec).ok()?;
        seconds.checked_mul(1_000_000_000)?.checked_add(nanoseconds)
    }

    pub(super) fn scope(phase: Phase) -> Scope {
        Scope::new(phase)
    }

    pub(super) fn record_event(event: Event) {
        match event {
            Event::DmabufBufferCreated => &BUFFER_CREATIONS,
            Event::DockCacheRebuilt => &CACHE_REBUILDS,
        }
        .fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn start() {
        if STARTED.swap(true, Ordering::Relaxed) {
            return;
        }
        let _ = thread::Builder::new()
            .name("dock-cpu-profiler".into())
            .spawn(run_monitor);
    }

    fn take_phase_samples() -> [PhaseSample; PHASE_COUNT] {
        std::array::from_fn(|index| {
            let counters = &PHASE_COUNTERS[index];
            PhaseSample {
                calls: counters.calls.swap(0, Ordering::Relaxed),
                cpu_ns: counters.cpu_ns.swap(0, Ordering::Relaxed),
                wall_ns: counters.wall_ns.swap(0, Ordering::Relaxed),
            }
        })
    }

    fn run_monitor() {
        let Some(mut previous_cpu_ns) = process_cpu_time_ns() else {
            eprintln!("[CPU-PROFILE] process CPU clock unavailable; profiler stopped");
            return;
        };
        let mut previous_wall = Instant::now();
        let mut detector = DriftDetector::default();

        loop {
            thread::sleep(SAMPLE_INTERVAL);
            let Some(current_cpu_ns) = process_cpu_time_ns() else {
                eprintln!("[CPU-PROFILE] process CPU clock unavailable; profiler stopped");
                return;
            };
            let current_wall = Instant::now();
            let wall_ns = current_wall
                .duration_since(previous_wall)
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            let process_cpu_ns = current_cpu_ns.saturating_sub(previous_cpu_ns);
            previous_cpu_ns = current_cpu_ns;
            previous_wall = current_wall;
            if wall_ns == 0 {
                continue;
            }

            let phase_samples = take_phase_samples();
            let phase_cpu_percent = std::array::from_fn(|index| {
                phase_samples[index].cpu_ns as f64 / wall_ns as f64 * 100.0
            });
            let process_cpu_percent = cpu_percent_from_deltas(process_cpu_ns, wall_ns);
            let scoped_cpu_percent = phase_cpu_percent.iter().sum::<f64>();
            let unscoped_cpu_percent = (process_cpu_percent - scoped_cpu_percent).max(0.0);
            let buffers = BUFFER_CREATIONS.swap(0, Ordering::Relaxed);
            let cache_rebuilds = CACHE_REBUILDS.swap(0, Ordering::Relaxed);

            eprintln!(
                "[CPU-PROFILE] process={process_cpu_percent:.2}% scoped={scoped_cpu_percent:.2}% unscoped={unscoped_cpu_percent:.2}% buffers={buffers} cache_rebuilds={cache_rebuilds} pipewire=[{}] {}",
                format_pipewire_phases(&phase_samples, &phase_cpu_percent),
                format_top_phases(&phase_samples, &phase_cpu_percent)
            );

            let sample = WindowSample {
                process_cpu_percent,
                phase_cpu_percent,
            };
            if let Some(alert) = detector.observe(sample) {
                eprintln!(
                    "[CPU-CREEP] sustained process CPU rise: baseline={:.2}% recent_median={:.2}% threshold={:.2}% slope={:.3} percentage-points/window; largest scoped increases: {}",
                    alert.baseline,
                    alert.recent_median,
                    alert.threshold,
                    alert.slope_per_window,
                    format_phase_increases(&alert.phase_deltas)
                );
            }
        }
    }

    fn cpu_percent_from_deltas(cpu_ns: u64, wall_ns: u64) -> f64 {
        if wall_ns == 0 {
            0.0
        } else {
            cpu_ns as f64 / wall_ns as f64 * 100.0
        }
    }

    fn format_top_phases(
        samples: &[PhaseSample; PHASE_COUNT],
        cpu_percent: &[f64; PHASE_COUNT],
    ) -> String {
        let mut indexes: Vec<_> = (0..PHASE_COUNT).collect();
        indexes.sort_by(|left, right| cpu_percent[*right].total_cmp(&cpu_percent[*left]));
        indexes
            .into_iter()
            .take(4)
            .filter(|index| samples[*index].calls > 0)
            .map(|index| {
                format!(
                    "{}={:.2}%/{}calls/{:.2}ms",
                    PHASES[index].name(),
                    cpu_percent[index],
                    samples[index].calls,
                    samples[index].wall_ns as f64 / 1_000_000.0
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn format_pipewire_phases(
        samples: &[PhaseSample; PHASE_COUNT],
        cpu_percent: &[f64; PHASE_COUNT],
    ) -> String {
        PIPEWIRE_PHASES
            .iter()
            .map(|phase| {
                let index = *phase as usize;
                format!(
                    "{}={:.2}%/{}calls/{:.2}ms",
                    phase.name(),
                    cpu_percent[index],
                    samples[index].calls,
                    samples[index].wall_ns as f64 / 1_000_000.0
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn format_phase_increases(deltas: &[f64; PHASE_COUNT]) -> String {
        let mut indexes: Vec<_> = (0..PHASE_COUNT).collect();
        indexes.sort_by(|left, right| deltas[*right].total_cmp(&deltas[*left]));
        let entries = indexes
            .into_iter()
            .filter(|index| deltas[*index] > 0.05)
            .take(4)
            .map(|index| format!("{}=+{:.2}pp", PHASES[index].name(), deltas[index]))
            .collect::<Vec<_>>();
        if entries.is_empty() {
            "no scoped phase increased; inspect unscoped CPU with a sampling profiler".into()
        } else {
            entries.join(" ")
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{
            cpu_percent_from_deltas, format_pipewire_phases, DriftDetector, PhaseSample,
            WindowSample, PHASE_COUNT, PIPEWIRE_PHASES,
        };

        fn sample(cpu_percent: f64, draw_percent: f64) -> WindowSample {
            let mut phase_cpu_percent = [0.0; PHASE_COUNT];
            phase_cpu_percent[5] = draw_percent;
            WindowSample {
                process_cpu_percent: cpu_percent,
                phase_cpu_percent,
            }
        }

        #[test]
        fn steady_cpu_does_not_alert_after_baseline_warmup() {
            let mut detector = DriftDetector::default();
            for _ in 0..18 {
                assert!(detector.observe(sample(3.0, 0.5)).is_none());
            }
        }

        #[test]
        fn one_cpu_spike_does_not_alert() {
            let mut detector = DriftDetector::default();
            for _ in 0..6 {
                detector.observe(sample(3.0, 0.5));
            }
            assert!(detector.observe(sample(30.0, 20.0)).is_none());
            for _ in 0..8 {
                assert!(detector.observe(sample(3.0, 0.5)).is_none());
            }
        }

        #[test]
        fn sustained_rise_from_three_to_six_percent_alerts_and_attributes_draw() {
            let mut detector = DriftDetector::default();
            for _ in 0..6 {
                detector.observe(sample(3.0, 0.5));
            }
            let mut alert = None;
            for _ in 0..8 {
                alert = detector.observe(sample(6.0, 2.0)).or(alert);
                if alert.is_some() {
                    break;
                }
            }
            let alert = alert.expect("sustained CPU increase should alert");
            assert_eq!(alert.baseline, 3.0);
            assert!(alert.recent_median >= alert.threshold);
            assert!(alert.phase_deltas[5] > 0.0);
        }

        #[test]
        fn cumulative_cpu_values_are_not_used_as_window_samples() {
            let mut detector = DriftDetector::default();
            let mut previous_cpu_ns = 0;
            for _ in 0..18 {
                let current_cpu_ns = previous_cpu_ns + 300_000_000;
                let window_percent =
                    cpu_percent_from_deltas(current_cpu_ns - previous_cpu_ns, 10_000_000_000);
                previous_cpu_ns = current_cpu_ns;
                assert_eq!(window_percent, 3.0);
                assert!(detector.observe(sample(window_percent, 0.0)).is_none());
            }
        }

        #[test]
        fn pipewire_summary_reports_each_capture_stage() {
            let mut samples = [PhaseSample::default(); PHASE_COUNT];
            let mut cpu_percent = [0.0; PHASE_COUNT];
            for phase in PIPEWIRE_PHASES {
                let index = phase as usize;
                samples[index] = PhaseSample {
                    calls: 1,
                    cpu_ns: 500_000,
                    wall_ns: 500_000,
                };
                cpu_percent[index] = 0.5;
            }

            let summary = format_pipewire_phases(&samples, &cpu_percent);
            for phase in PIPEWIRE_PHASES {
                assert!(summary.contains(phase.name()));
            }
        }
    }
}

/// Create a scoped CPU timer. Without `cpu-profiler`, this is an inlined no-op.
#[cfg(feature = "cpu-profiler")]
#[inline]
pub fn scope(phase: Phase) -> enabled::Scope {
    enabled::scope(phase)
}

/// No-op timing guard used when CPU profiling is disabled.
#[cfg(not(feature = "cpu-profiler"))]
pub struct Scope {
    _private: (),
}

/// Create a scoped CPU timer. Without `cpu-profiler`, this is an inlined no-op.
#[cfg(not(feature = "cpu-profiler"))]
#[inline(always)]
pub fn scope(_phase: Phase) -> Scope {
    Scope { _private: () }
}

/// Record a low-cost event count for the profiler.
#[cfg(feature = "cpu-profiler")]
#[inline]
pub fn record_event(event: Event) {
    enabled::record_event(event);
}

/// Record a low-cost event count for the profiler.
#[cfg(not(feature = "cpu-profiler"))]
#[inline(always)]
pub fn record_event(_event: Event) {}

/// Start the bounded-window process CPU monitor when the feature is enabled.
#[cfg(feature = "cpu-profiler")]
pub fn start() {
    enabled::start();
}

/// No-op in ordinary builds.
#[cfg(not(feature = "cpu-profiler"))]
#[inline(always)]
pub fn start() {}
