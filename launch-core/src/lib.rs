//! Platform-neutral application launch contracts and lifecycle tracking.
//!
//! This crate deliberately has no Wayland, GIO, or operating-system launch
//! dependencies. Platform adapters interpret these requests and report their
//! results back through the shared contracts.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::path::Path;

/// Current on-disk version for Dock's ordered pin document.
pub const PIN_SCHEMA_VERSION: u32 = 3;

/// Stable identity for one pin; it is not the application's desktop ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PinId(pub String);

impl PinId {
    /// Creates a pin identity from its persisted opaque value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl Default for PinId {
    fn default() -> Self {
        Self(String::new())
    }
}

impl fmt::Display for PinId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Identity for one launch attempt, independent of the pin and process IDs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LaunchId(pub String);

impl LaunchId {
    /// Creates an identity for a launch attempt.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl fmt::Display for LaunchId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A platform-specific activation target, not a window or application identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LaunchTarget {
    /// Resolve and activate a desktop entry using native desktop semantics.
    Desktop {
        /// XDG desktop-file ID, with or without its `.desktop` suffix.
        desktop_id: String,
    },
    /// Activate a user-selected desktop entry by its explicit path.
    DesktopFile {
        /// Filesystem path to the selected desktop entry.
        path: String,
    },
    /// Dispatch a URI through the platform's selected URI handler.
    Uri {
        /// URI passed to the registered handler without shell interpretation.
        uri: String,
    },
    /// Execute an explicit argument vector without shell interpretation.
    Command {
        /// Non-empty argument vector; its first element names the executable.
        argv: Vec<String>,
    },
    /// Transitional target for pins loaded from Dock's former string-array
    /// format. Platform adapters resolve it to a native target first and retain
    /// the old launcher only as an explicit compatibility route.
    LegacyAppId {
        /// Former UI-facing application key retained during migration.
        app_id: String,
    },
}

impl LaunchTarget {
    /// Validates required target data without interpreting it as shell syntax.
    pub fn validate(&self) -> Result<(), TargetValidationError> {
        match self {
            Self::Desktop { desktop_id } if desktop_id.trim().is_empty() => {
                Err(TargetValidationError::EmptyDesktopId)
            }
            Self::DesktopFile { path } if path.trim().is_empty() => {
                Err(TargetValidationError::EmptyDesktopFilePath)
            }
            Self::Uri { uri } if !has_uri_scheme(uri) => Err(TargetValidationError::InvalidUri),
            Self::Command { argv } if argv.is_empty() || argv[0].is_empty() => {
                Err(TargetValidationError::EmptyCommand)
            }
            Self::LegacyAppId { app_id } if app_id.trim().is_empty() => {
                Err(TargetValidationError::EmptyLegacyAppId)
            }
            _ => Ok(()),
        }
    }
}

fn has_uri_scheme(uri: &str) -> bool {
    let Some((scheme, remainder)) = uri.split_once(':') else {
        return false;
    };
    !remainder.is_empty()
        && scheme.chars().enumerate().all(|(index, ch)| match ch {
            'a'..='z' | 'A'..='Z' => true,
            '0'..='9' | '+' | '-' | '.' => index > 0,
            _ => false,
        })
        && scheme
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
}

/// Reasons a typed launch target is incomplete or invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetValidationError {
    /// A desktop target has no desktop ID.
    EmptyDesktopId,
    /// An explicit desktop-file target has no path.
    EmptyDesktopFilePath,
    /// A URI target does not contain a valid scheme and value.
    InvalidUri,
    /// A command target has no executable in its argv.
    EmptyCommand,
    /// A compatibility target has no legacy application key.
    EmptyLegacyAppId,
}

impl fmt::Display for TargetValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::EmptyDesktopId => "desktop target has an empty desktop ID",
            Self::EmptyDesktopFilePath => "desktop-file target has an empty path",
            Self::InvalidUri => "URI target has no valid URI scheme or value",
            Self::EmptyCommand => "command target must contain a nonempty executable",
            Self::EmptyLegacyAppId => "legacy target has an empty application ID",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for TargetValidationError {}

/// Known Linux identities used to associate windows and processes with a pin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinuxMatchHints {
    /// Wayland application IDs reported by the compositor.
    pub app_ids: Vec<String>,
    /// X11 WM_CLASS values reported by compatibility window systems.
    pub wm_classes: Vec<String>,
    /// Executable basenames observed for the application.
    pub executables: Vec<String>,
    /// Additional desktop IDs that may identify the same application.
    pub desktop_ids: Vec<String>,
}

/// Platform-scoped window and process matching evidence stored with a pin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchHints {
    /// Linux-specific identities. Other operating-system hints can be added
    /// without changing the meanings of existing Linux entries.
    pub linux: LinuxMatchHints,
    /// Opaque hints for future platform adapters, preserved across Linux saves.
    #[serde(flatten)]
    pub other_platforms: BTreeMap<String, serde_json::Value>,
}

/// Explicit per-pin launch environment and working-directory overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchOverrides {
    /// Requested working directory, represented as a platform path string.
    pub cwd: Option<String>,
    /// Environment variables to set for a launch.
    pub env_set: HashMap<String, String>,
    /// Environment variables to remove for a launch.
    pub env_remove: Vec<String>,
}

/// Platform-scoped launch targets attached to a stable pin identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlatformTargets {
    /// Linux desktop, URI, or explicit argv target.
    pub linux: Option<LaunchTarget>,
    /// Opaque target records for future platform adapters, preserved on Linux.
    #[serde(flatten)]
    pub other_platforms: BTreeMap<String, serde_json::Value>,
}

/// One ordered pin record, independent from the identity resolved at launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinRecord {
    /// Stable identity used to preserve this pin across target resolution.
    pub id: PinId,
    /// Optional user-facing label override.
    pub display_name: Option<String>,
    /// Per-platform launch targets.
    pub targets: PlatformTargets,
    /// Optional identities used to match observed applications and windows.
    pub match_hints: MatchHints,
    /// Explicit environment and working-directory overrides.
    pub overrides: LaunchOverrides,
}

impl Default for PinRecord {
    fn default() -> Self {
        Self {
            id: PinId::new(String::new()),
            display_name: None,
            targets: PlatformTargets::default(),
            match_hints: MatchHints::default(),
            overrides: LaunchOverrides::default(),
        }
    }
}

impl PinRecord {
    /// Returns the current UI-facing application key for legacy Dock rendering.
    pub fn app_id_projection(&self) -> &str {
        match self.targets.linux.as_ref() {
            Some(LaunchTarget::Desktop { desktop_id }) => {
                desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id)
            }
            Some(LaunchTarget::DesktopFile { path }) => Path::new(path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(path),
            Some(LaunchTarget::Uri { uri }) => uri,
            Some(LaunchTarget::Command { argv }) => argv.first().map_or(&self.id.0, String::as_str),
            Some(LaunchTarget::LegacyAppId { app_id }) => app_id,
            None => &self.id.0,
        }
    }

    fn from_legacy_app_id(app_id: &str, occurrence: usize) -> Self {
        Self {
            id: PinId::new(legacy_pin_id(app_id, occurrence)),
            display_name: None,
            targets: PlatformTargets {
                linux: Some(LaunchTarget::LegacyAppId {
                    app_id: app_id.to_owned(),
                }),
                ..Default::default()
            },
            match_hints: MatchHints::default(),
            overrides: LaunchOverrides::default(),
        }
    }
}

/// Versioned, ordered representation of all pinned applications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinDocument {
    /// Schema version used to decode this document.
    pub schema_version: u32,
    /// Pins in their user-visible order.
    pub pins: Vec<PinRecord>,
}

impl Default for PinDocument {
    fn default() -> Self {
        Self {
            schema_version: PIN_SCHEMA_VERSION,
            pins: Vec::new(),
        }
    }
}

impl PinDocument {
    /// Converts the former ordered string-array format without dropping entries.
    pub fn from_legacy_app_ids(app_ids: &[String]) -> Self {
        let mut occurrences = HashMap::<&str, usize>::new();
        let mut identities = std::collections::HashSet::new();
        let pins = app_ids
            .iter()
            .map(|app_id| {
                let occurrence = occurrences.entry(app_id.as_str()).or_default();
                loop {
                    let record = PinRecord::from_legacy_app_id(app_id, *occurrence);
                    *occurrence += 1;
                    if identities.insert(record.id.clone()) {
                        break record;
                    }
                }
            })
            .collect();
        Self {
            schema_version: PIN_SCHEMA_VERSION,
            pins,
        }
    }

    /// Projects ordered records into the string IDs expected by existing UI code.
    pub fn app_id_projection(&self) -> Vec<String> {
        self.pins
            .iter()
            .map(|pin| pin.app_id_projection().to_owned())
            .collect()
    }

    /// Reorders/adds/removes pins from a legacy UI projection while retaining
    /// complete records and overrides for entries that remain present.
    pub fn reconcile_app_id_projection(&mut self, app_ids: &[String]) {
        let mut existing = HashMap::<String, VecDeque<PinRecord>>::new();
        let mut identities = std::collections::HashSet::new();
        for pin in std::mem::take(&mut self.pins) {
            identities.insert(pin.id.clone());
            existing
                .entry(pin.app_id_projection().to_owned())
                .or_default()
                .push_back(pin);
        }

        let mut occurrences = HashMap::<&str, usize>::new();
        self.pins = app_ids
            .iter()
            .map(|app_id| {
                if let Some(record) = existing.get_mut(app_id).and_then(VecDeque::pop_front) {
                    return record;
                }
                let occurrence = occurrences.entry(app_id.as_str()).or_default();
                loop {
                    let record = PinRecord::from_legacy_app_id(app_id, *occurrence);
                    *occurrence += 1;
                    if identities.insert(record.id.clone()) {
                        break record;
                    }
                }
            })
            .collect();
        self.schema_version = PIN_SCHEMA_VERSION;
    }

    /// Renames one projected app key while retaining its stable pin identity.
    /// If the destination already has a pin, the source pin is removed rather
    /// than creating two UI entries for one target.
    pub fn migrate_app_id_projection(&mut self, source: &str, target: &str) -> bool {
        let Some(source_index) = self
            .pins
            .iter()
            .position(|pin| pin.app_id_projection().eq_ignore_ascii_case(source))
        else {
            return false;
        };
        if self.pins.iter().enumerate().any(|(index, pin)| {
            index != source_index && pin.app_id_projection().eq_ignore_ascii_case(target)
        }) {
            self.pins.remove(source_index);
        } else {
            self.pins[source_index].targets.linux = Some(LaunchTarget::LegacyAppId {
                app_id: target.to_owned(),
            });
        }
        true
    }
}

fn legacy_pin_id(app_id: &str, occurrence: usize) -> String {
    // FNV-1a is used only to create a reproducible opaque migration key. It is
    // not a security primitive; the occurrence suffix keeps duplicate pins.
    let hash = app_id
        .as_bytes()
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    format!("legacy-{hash:016x}-{occurrence}")
}

/// Explicit environment modifications requested by one launch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentPolicy {
    /// Variables set for the launched application.
    pub set: HashMap<String, String>,
    /// Variables removed for the launched application.
    pub remove: Vec<String>,
}

/// Optional activation metadata originating from the user's input event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActivationContext {
    /// Opaque platform activation token, when the platform provides one.
    pub token: Option<String>,
}

/// A launch request passed from Dock policy to a platform adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRequest {
    /// Unique identity for correlating dispatch and later observations.
    pub launch_id: LaunchId,
    /// Stable identity of the pin that initiated the request.
    pub pin_id: PinId,
    /// Typed operation selected by the pin or user action.
    pub target: LaunchTarget,
    /// Optional named desktop action for a desktop-entry target.
    pub desktop_action: Option<String>,
    /// Platform-scoped identities used to correlate later observations.
    pub match_hints: MatchHints,
    /// Files or URI arguments to open, when applicable.
    pub files: Vec<String>,
    /// Explicit environment modifications; inherited session state is otherwise
    /// the platform backend's default.
    pub environment: EnvironmentPolicy,
    /// Optional per-request activation metadata.
    pub activation: Option<ActivationContext>,
    /// Optional working-directory override.
    pub cwd: Option<String>,
}

/// Operations a platform backend can honor for a launch request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchCapabilities {
    /// Honors explicit environment set/remove requests.
    pub custom_environment: bool,
    /// Honors an explicit working directory.
    pub working_directory: bool,
    /// Accepts files or URI arguments in addition to the target.
    pub file_arguments: bool,
    /// Accepts compositor/OS activation context.
    pub activation_context: bool,
    /// Provides a directly spawned process handle or PID.
    pub process_handle: bool,
    /// Can report process lifecycle observations.
    pub process_monitoring: bool,
    /// Dispatches a URI through the selected handler.
    pub uri_dispatch: bool,
}

/// Requirements that must be met before selecting a backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRequirements {
    /// A nonempty environment policy must be honored.
    pub custom_environment: bool,
    /// A working directory must be honored.
    pub working_directory: bool,
    /// File arguments must be passed to the target.
    pub file_arguments: bool,
    /// Activation context must be passed to the target.
    pub activation_context: bool,
    /// A URI must be dispatched by the selected URI handler.
    pub uri_dispatch: bool,
}

impl LaunchCapabilities {
    /// Returns required capabilities the backend cannot satisfy.
    pub fn unsupported(self, requirements: LaunchRequirements) -> Vec<&'static str> {
        let mut unsupported = Vec::new();
        if requirements.custom_environment && !self.custom_environment {
            unsupported.push("custom_environment");
        }
        if requirements.working_directory && !self.working_directory {
            unsupported.push("working_directory");
        }
        if requirements.file_arguments && !self.file_arguments {
            unsupported.push("file_arguments");
        }
        if requirements.activation_context && !self.activation_context {
            unsupported.push("activation_context");
        }
        if requirements.uri_dispatch && !self.uri_dispatch {
            unsupported.push("uri_dispatch");
        }
        unsupported
    }
}

/// Lifecycle state of one requested launch, distinct from application identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchStatus {
    /// Resolving the target and required identity.
    Resolving,
    /// Sending the selected native activation or process request.
    Dispatching,
    /// The OS activation endpoint accepted the request.
    Accepted,
    /// A process associated with the request was observed.
    ProcessObserved,
    /// The application identity was observed independently of its windows.
    ApplicationObserved,
    /// A matching window was observed.
    WindowObserved,
    /// A definitive resolution, dispatch, or correlated application runtime failure occurred.
    DefinitiveFailure,
    /// A directly monitored process exited before further application evidence.
    EarlyExit,
    /// The observation deadline elapsed without enough evidence; this is not a
    /// dispatch failure and must not trigger an automatic retry.
    ObservationTimedOut,
}

/// Invalid lifecycle transition requested for one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidLaunchTransition {
    /// State before the attempted transition.
    pub from: LaunchStatus,
    /// State requested by the caller.
    pub to: LaunchStatus,
}

impl fmt::Display for InvalidLaunchTransition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid launch transition {:?} -> {:?}",
            self.from, self.to
        )
    }
}

impl std::error::Error for InvalidLaunchTransition {}

/// In-memory launch lifecycle index keyed by opaque launch IDs.
#[derive(Debug, Default)]
pub struct LaunchTracker {
    statuses: HashMap<LaunchId, LaunchStatus>,
}

impl LaunchTracker {
    /// Starts tracking a launch in the resolving state.
    pub fn begin(&mut self, launch_id: LaunchId) -> bool {
        if self.statuses.contains_key(&launch_id) {
            return false;
        }
        self.statuses.insert(launch_id, LaunchStatus::Resolving);
        true
    }

    /// Returns the latest status for a launch, if it is being tracked.
    pub fn status(&self, launch_id: &LaunchId) -> Option<LaunchStatus> {
        self.statuses.get(launch_id).copied()
    }

    /// Forgets a completed launch so long-running docks can bound tracker state.
    pub fn forget(&mut self, launch_id: &LaunchId) -> Option<LaunchStatus> {
        self.statuses.remove(launch_id)
    }

    /// Advances a launch only through meaningful lifecycle transitions.
    pub fn transition(
        &mut self,
        launch_id: &LaunchId,
        next: LaunchStatus,
    ) -> Result<(), InvalidLaunchTransition> {
        let Some(current) = self.statuses.get(launch_id).copied() else {
            return Err(InvalidLaunchTransition {
                from: LaunchStatus::DefinitiveFailure,
                to: next,
            });
        };
        if !is_valid_transition(current, next) {
            return Err(InvalidLaunchTransition {
                from: current,
                to: next,
            });
        }
        self.statuses.insert(launch_id.clone(), next);
        Ok(())
    }
}

fn is_valid_transition(from: LaunchStatus, to: LaunchStatus) -> bool {
    use LaunchStatus::*;
    match from {
        Resolving => matches!(to, Dispatching | DefinitiveFailure),
        Dispatching => matches!(to, Accepted | DefinitiveFailure),
        Accepted => matches!(
            to,
            ProcessObserved
                | ApplicationObserved
                | WindowObserved
                | DefinitiveFailure
                | EarlyExit
                | ObservationTimedOut
        ),
        ProcessObserved => matches!(
            to,
            ApplicationObserved
                | WindowObserved
                | DefinitiveFailure
                | EarlyExit
                | ObservationTimedOut
        ),
        ApplicationObserved => matches!(
            to,
            ProcessObserved | WindowObserved | DefinitiveFailure | ObservationTimedOut
        ),
        ObservationTimedOut | EarlyExit => {
            matches!(
                to,
                ProcessObserved | ApplicationObserved | WindowObserved | DefinitiveFailure
            )
        }
        WindowObserved | DefinitiveFailure => false,
    }
}

/// Result of a backend dispatch, separate from later process/window evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DispatchOutcome {
    /// The platform accepted the activation request; application startup is not
    /// implied.
    Accepted,
    /// The backend definitively rejected or could not dispatch the request.
    Failed {
        /// Backend-provided reason for the definitive dispatch failure.
        diagnostic: String,
    },
}

/// Metadata about a child process directly observed by a backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessMetadata {
    /// Process identifier in the current operating system.
    pub pid: u32,
    /// Optional platform process start marker for PID-reuse-safe correlation.
    pub start_time: Option<u64>,
    /// What this directly spawned child represents; it may be a helper rather
    /// than the application process itself.
    pub role: ProcessRole,
}

/// Semantic role of a process handle returned by a launch backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessRole {
    /// The backend directly spawned the requested application command.
    ApplicationCandidate,
    /// The backend directly spawned a launcher/compatibility helper; the child
    /// process is not proof that the application itself started.
    LauncherHelper,
}

/// Dispatch outcome and any directly available process metadata or diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchResult {
    /// Native activation result; does not imply a window was created.
    pub outcome: DispatchOutcome,
    /// Present only when the selected backend exposes the started process.
    pub direct_child: Option<ProcessMetadata>,
    /// Nonfatal notes and capability/compatibility diagnostics.
    pub diagnostics: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_preserves_order_duplicates_and_separates_pin_identity() {
        let ids = vec![
            "app.desktop".to_owned(),
            "app.desktop".to_owned(),
            "odd id".to_owned(),
        ];
        let document = PinDocument::from_legacy_app_ids(&ids);

        assert_eq!(document.schema_version, PIN_SCHEMA_VERSION);
        assert_eq!(document.app_id_projection(), ids);
        assert_eq!(
            document.pins[0].targets.linux,
            Some(LaunchTarget::LegacyAppId {
                app_id: "app.desktop".to_owned()
            })
        );
        assert_ne!(document.pins[0].id, PinId::new("app.desktop"));
        assert_ne!(document.pins[0].id, document.pins[1].id);
    }

    #[test]
    fn pin_reconciliation_keeps_metadata_and_reorders_records() {
        let mut document =
            PinDocument::from_legacy_app_ids(&["one.desktop".to_owned(), "two.desktop".to_owned()]);
        document.pins[0].display_name = Some("First app".to_owned());
        document.pins[0]
            .overrides
            .env_set
            .insert("EXAMPLE".to_owned(), "yes".to_owned());
        let stable_id = document.pins[0].id.clone();

        document.reconcile_app_id_projection(&["two.desktop".to_owned(), "one.desktop".to_owned()]);

        assert_eq!(document.pins[1].id, stable_id);
        assert_eq!(document.pins[1].display_name.as_deref(), Some("First app"));
        assert_eq!(
            document.pins[1]
                .overrides
                .env_set
                .get("EXAMPLE")
                .map(String::as_str),
            Some("yes")
        );
    }

    #[test]
    fn identity_migration_keeps_stable_pin_id_and_metadata() {
        let mut document = PinDocument::from_legacy_app_ids(&["gamescope".to_owned()]);
        document.pins[0].display_name = Some("My Game".to_owned());
        let stable_id = document.pins[0].id.clone();

        assert!(document.migrate_app_id_projection("gamescope", "steam_icon_730"));

        assert_eq!(document.pins[0].id, stable_id);
        assert_eq!(document.pins[0].display_name.as_deref(), Some("My Game"));
        assert_eq!(document.app_id_projection(), ["steam_icon_730"]);
    }

    #[test]
    fn command_arguments_are_validated_without_shell_parsing() {
        let target = LaunchTarget::Command {
            argv: vec!["/usr/bin/example".to_owned(), "$(touch nope)".to_owned()],
        };
        assert_eq!(target.validate(), Ok(()));
        assert_eq!(
            LaunchTarget::Command { argv: Vec::new() }.validate(),
            Err(TargetValidationError::EmptyCommand)
        );
    }

    #[test]
    fn uri_targets_require_a_scheme_and_value() {
        assert_eq!(
            LaunchTarget::Uri {
                uri: "steam://rungameid/123".to_owned()
            }
            .validate(),
            Ok(())
        );
        assert_eq!(
            LaunchTarget::Uri {
                uri: "not a uri".to_owned()
            }
            .validate(),
            Err(TargetValidationError::InvalidUri)
        );
    }

    #[test]
    fn capability_validation_reports_only_unsupported_requirements() {
        let capabilities = LaunchCapabilities {
            file_arguments: true,
            ..Default::default()
        };
        let unsupported = capabilities.unsupported(LaunchRequirements {
            file_arguments: true,
            working_directory: true,
            ..Default::default()
        });
        assert_eq!(unsupported, ["working_directory"]);
    }

    #[test]
    fn accepted_launch_can_time_out_then_be_observed_without_retry() {
        let mut tracker = LaunchTracker::default();
        let id = LaunchId::new("launch-1");
        assert!(tracker.begin(id.clone()));
        tracker.transition(&id, LaunchStatus::Dispatching).unwrap();
        tracker.transition(&id, LaunchStatus::Accepted).unwrap();
        tracker
            .transition(&id, LaunchStatus::ObservationTimedOut)
            .unwrap();
        tracker
            .transition(&id, LaunchStatus::WindowObserved)
            .unwrap();
        assert_eq!(tracker.status(&id), Some(LaunchStatus::WindowObserved));
        assert!(tracker.begin(id.clone()) == false);
        assert!(tracker.transition(&id, LaunchStatus::Dispatching).is_err());
    }

    #[test]
    fn direct_process_exit_and_dispatch_failure_are_distinct() {
        let mut tracker = LaunchTracker::default();
        let process_launch = LaunchId::new("process");
        tracker.begin(process_launch.clone());
        tracker
            .transition(&process_launch, LaunchStatus::Dispatching)
            .unwrap();
        tracker
            .transition(&process_launch, LaunchStatus::Accepted)
            .unwrap();
        tracker
            .transition(&process_launch, LaunchStatus::ProcessObserved)
            .unwrap();
        tracker
            .transition(&process_launch, LaunchStatus::EarlyExit)
            .unwrap();

        let failed_launch = LaunchId::new("failed");
        tracker.begin(failed_launch.clone());
        tracker
            .transition(&failed_launch, LaunchStatus::DefinitiveFailure)
            .unwrap();
        assert_eq!(
            tracker.status(&process_launch),
            Some(LaunchStatus::EarlyExit)
        );
        assert_eq!(
            tracker.status(&failed_launch),
            Some(LaunchStatus::DefinitiveFailure)
        );
    }

    #[test]
    fn correlated_runtime_failure_can_finalize_an_accepted_or_timed_out_launch() {
        let mut tracker = LaunchTracker::default();
        let accepted = LaunchId::new("runtime-error-accepted");
        tracker.begin(accepted.clone());
        tracker
            .transition(&accepted, LaunchStatus::Dispatching)
            .unwrap();
        tracker
            .transition(&accepted, LaunchStatus::Accepted)
            .unwrap();
        tracker
            .transition(&accepted, LaunchStatus::DefinitiveFailure)
            .unwrap();

        let timed_out = LaunchId::new("runtime-error-timeout");
        tracker.begin(timed_out.clone());
        tracker
            .transition(&timed_out, LaunchStatus::Dispatching)
            .unwrap();
        tracker
            .transition(&timed_out, LaunchStatus::Accepted)
            .unwrap();
        tracker
            .transition(&timed_out, LaunchStatus::ObservationTimedOut)
            .unwrap();
        tracker
            .transition(&timed_out, LaunchStatus::DefinitiveFailure)
            .unwrap();

        assert_eq!(
            tracker.status(&accepted),
            Some(LaunchStatus::DefinitiveFailure)
        );
        assert_eq!(
            tracker.status(&timed_out),
            Some(LaunchStatus::DefinitiveFailure)
        );
    }
}
