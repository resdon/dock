//! Linux desktop activation through GIO with explicit capability checks.
//!
//! Desktop entries are resolved using XDG data-directory precedence and parsed
//! by GIO; their `Exec` values are never split or interpreted by Dock. URI
//! requests use GIO's selected URI handler, while explicit command targets use
//! Rust argument vectors and never invoke a shell.

use super::{is_pcmanfm_command_target, WorkerEvent, WorkerEventSender};
use gio::prelude::*;
use launch_core::{
    DispatchOutcome, EnvironmentPolicy, LaunchCapabilities, LaunchRequest, LaunchRequirements,
    LaunchResult, LaunchTarget, ProcessMetadata, ProcessRole,
};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const SCALE_ENVIRONMENT: &[&str] = &[
    "GDK_SCALE",
    "GDK_DPI_SCALE",
    "GTK_SCALE",
    "GTK_DPI_SCALE",
    "QT_SCALE_FACTOR",
    "QT_SCREEN_SCALE_FACTORS",
    "QT_AUTO_SCREEN_SCALE_FACTOR",
    "QT_ENABLE_HIGHDPI_SCALING",
    "QT_FONT_DPI",
    "QT_DEVICE_PIXEL_RATIO",
    "ELM_SCALE",
    "WINIT_X11_SCALE_FACTOR",
    "FLTK_SCALING",
];
const MAX_WEZTERM_LOG_FILES_TO_SCAN: usize = 16;
const MAX_WEZTERM_LOG_BYTES_TO_SCAN: u64 = 1024 * 1024;

/// XDG desktop-entry resolver using user-before-system search precedence.
#[derive(Debug, Clone)]
pub struct XdgDesktopResolver {
    applications_dirs: Vec<PathBuf>,
}

impl Default for XdgDesktopResolver {
    fn default() -> Self {
        Self::from_environment()
    }
}

impl XdgDesktopResolver {
    /// Creates a resolver from the current `XDG_DATA_HOME` and `XDG_DATA_DIRS`.
    pub fn from_environment() -> Self {
        let mut data_dirs = Vec::new();
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        if let Some(data_home) = data_home {
            data_dirs.push(data_home);
        } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            data_dirs.push(home.join(".local").join("share"));
        }

        let system_dirs = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        data_dirs.extend(std::env::split_paths(&system_dirs).filter(|path| path.is_absolute()));
        Self::new(data_dirs)
    }

    /// Creates a resolver from ordered XDG data directories, primarily useful
    /// for deterministic resolution tests and injected launch environments.
    pub fn new(data_dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            applications_dirs: data_dirs
                .into_iter()
                .map(|dir| dir.join("applications"))
                .collect(),
        }
    }

    /// Resolves an application desktop ID to the first matching XDG entry.
    ///
    /// The ID is the desktop-file basename without or with `.desktop`; nested
    /// directory IDs are matched by the specification's slash-to-hyphen rule.
    pub fn resolve(&self, desktop_id: &str) -> Result<ResolvedDesktopEntry, ResolveError> {
        let wanted_id = normalize_desktop_id(desktop_id)?;
        for applications_dir in &self.applications_dirs {
            let Some(path) = find_desktop_file(applications_dir, &wanted_id)? else {
                continue;
            };
            let info = gio::DesktopAppInfo::from_filename(&path)
                .ok_or_else(|| ResolveError::InvalidEntry(path.clone()))?;
            if info.boolean("Hidden") {
                return Err(ResolveError::Hidden(path));
            }
            let canonical_id =
                desktop_id_for_path(applications_dir, &path).unwrap_or_else(|| wanted_id.clone());
            return Ok(ResolvedDesktopEntry {
                desktop_id: canonical_id,
                path,
                dbus_activatable: info.boolean("DBusActivatable"),
                info,
            });
        }
        Err(ResolveError::NotFound(wanted_id))
    }
}

/// A GIO-parsed desktop entry selected by the XDG resolver.
pub struct ResolvedDesktopEntry {
    /// Canonical desktop ID derived from the desktop file's relative path.
    pub desktop_id: String,
    /// Winning desktop file path, respecting user/system precedence.
    pub path: PathBuf,
    /// Whether GIO will use the desktop entry's D-Bus activation semantics.
    pub dbus_activatable: bool,
    info: gio::DesktopAppInfo,
}

/// Errors while resolving a canonical desktop ID.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// No desktop file matched the requested ID.
    #[error("desktop entry not found: {0}")]
    NotFound(String),
    /// The matching entry is a higher-precedence Hidden override.
    #[error("desktop entry is hidden: {0}")]
    Hidden(PathBuf),
    /// GIO rejected the winning desktop entry.
    #[error("GIO could not parse desktop entry: {0}")]
    InvalidEntry(PathBuf),
    /// The requested ID is unsafe or empty.
    #[error("invalid desktop ID: {0}")]
    InvalidId(String),
    /// The entry tree could not be enumerated.
    #[error("failed to inspect desktop entry directory {path}: {source}")]
    Io {
        /// Directory being searched.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: io::Error,
    },
}

fn normalize_desktop_id(value: &str) -> Result<String, ResolveError> {
    let value = value.trim();
    if value.is_empty()
        || value.starts_with('.')
        || value.contains('/')
        || value.contains('\\')
        || value.split('-').any(|part| part == "..")
    {
        return Err(ResolveError::InvalidId(value.to_owned()));
    }
    if value.ends_with(".desktop") {
        Ok(value.to_owned())
    } else {
        Ok(format!("{value}.desktop"))
    }
}

fn find_desktop_file(
    applications_dir: &Path,
    wanted_id: &str,
) -> Result<Option<PathBuf>, ResolveError> {
    let direct = applications_dir.join(wanted_id);
    if direct.is_file() {
        return Ok(Some(direct));
    }
    if !applications_dir.is_dir() {
        return Ok(None);
    }

    let mut files = Vec::new();
    collect_desktop_files(applications_dir, &mut files)?;
    files.sort();
    Ok(files
        .into_iter()
        .find(|path| desktop_id_for_path(applications_dir, path).as_deref() == Some(wanted_id)))
}

fn collect_desktop_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), ResolveError> {
    let entries = fs::read_dir(directory).map_err(|source| ResolveError::Io {
        path: directory.to_owned(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ResolveError::Io {
            path: directory.to_owned(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| ResolveError::Io {
            path: entry.path(),
            source,
        })?;
        if file_type.is_dir() {
            collect_desktop_files(&entry.path(), files)?;
        } else if (file_type.is_file() || file_type.is_symlink() && entry.path().is_file())
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "desktop")
        {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn desktop_id_for_path(applications_dir: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(applications_dir).ok()?;
    let id = relative
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("-");
    if !id.ends_with(".desktop") {
        return None;
    }
    Some(id)
}

/// Linux-native activation backend for desktop entries, URIs, and argv targets.
#[derive(Debug, Clone)]
pub struct LinuxLaunchBackend {
    resolver: XdgDesktopResolver,
}

impl Default for LinuxLaunchBackend {
    fn default() -> Self {
        Self::new(XdgDesktopResolver::default())
    }
}

impl LinuxLaunchBackend {
    /// Creates the backend with an explicit XDG desktop resolver.
    pub fn new(resolver: XdgDesktopResolver) -> Self {
        Self { resolver }
    }

    /// Resolves and dispatches exactly one typed request through its native route.
    ///
    /// This method does not retry another launch mechanism if dispatch is
    /// accepted or the application later fails to create a window.
    pub fn dispatch(&self, request: &LaunchRequest) -> LaunchResult {
        let (sender, _) = mpsc::channel();
        let events = WorkerEventSender::new(sender, None);
        self.dispatch_internal(request, &events, false)
    }

    pub(super) fn dispatch_for_worker(
        &self,
        request: &LaunchRequest,
        events: &WorkerEventSender,
    ) -> LaunchResult {
        self.dispatch_internal(request, events, true)
    }

    fn dispatch_internal(
        &self,
        request: &LaunchRequest,
        events: &WorkerEventSender,
        monitor_runtime_logs: bool,
    ) -> LaunchResult {
        dispatch_with_route(request, events, |route, events| match route {
            DispatchRoute::Desktop(desktop_id) => {
                self.dispatch_desktop(request, desktop_id, events, monitor_runtime_logs)
            }
            DispatchRoute::DesktopFile(path) => {
                self.dispatch_desktop_file(request, path, events, monitor_runtime_logs)
            }
            DispatchRoute::Uri(uri) => dispatch_uri(request, uri, events),
            DispatchRoute::Command(argv) => {
                dispatch_command(request, argv, events, monitor_runtime_logs)
            }
            DispatchRoute::LegacyAppId(app_id) => {
                self.dispatch_legacy_app_id(request, app_id, events, monitor_runtime_logs)
            }
        })
    }

    fn dispatch_desktop(
        &self,
        request: &LaunchRequest,
        desktop_id: &str,
        events: &WorkerEventSender,
        monitor_runtime_logs: bool,
    ) -> LaunchResult {
        let entry = match self.resolver.resolve(desktop_id) {
            Ok(entry) => entry,
            Err(error) => return failed(error.to_string()),
        };
        self.dispatch_resolved_desktop(request, entry, events, monitor_runtime_logs)
    }

    fn dispatch_resolved_desktop(
        &self,
        request: &LaunchRequest,
        entry: ResolvedDesktopEntry,
        events: &WorkerEventSender,
        monitor_runtime_logs: bool,
    ) -> LaunchResult {
        let home = std::env::var("HOME").ok();
        let files = match desktop_launch_file_arguments(request, &entry.desktop_id, home.as_deref())
        {
            Ok(files) => files,
            Err(error) => return failed(error),
        };
        let mut effective_request = request.clone();
        effective_request.files = files;
        let request = &effective_request;
        let capabilities = desktop_capabilities(
            entry.dbus_activatable,
            entry.info.supports_files(),
            entry.info.supports_uris(),
        );
        if let Some(result) = reject_unsupported(request, capabilities) {
            return result;
        }

        let scale_policy = desktop_scale_policy(&entry.desktop_id, app_scale_policy());
        let (context, mut diagnostics) = launch_context(request, scale_policy);
        if entry.dbus_activatable && scale_policy == AppScalePolicy::Normalize {
            diagnostics.push(
                "DBusActivatable entry accepted the scale policy in GIO launch context, but the service manager may not inherit those environment overrides".to_owned(),
            );
        }
        let files = request
            .files
            .iter()
            .map(|file| gio::File::for_path(Path::new(file)))
            .collect::<Vec<_>>();
        let _ = events.send(WorkerEvent::Dispatching {
            launch_id: request.launch_id.clone(),
        });
        if let Some(action) = &request.desktop_action {
            if !entry
                .info
                .list_actions()
                .iter()
                .any(|id| id.as_str() == action)
            {
                return failed(format!(
                    "desktop action {action} is not declared by {}",
                    entry.desktop_id
                ));
            }
            if !files.is_empty() {
                return failed("desktop actions do not accept file arguments".to_owned());
            }
            entry.info.launch_action(action, Some(&context));
            return accepted(None, diagnostics);
        }
        let wezterm_logs = (monitor_runtime_logs && is_wezterm_desktop_id(&entry.desktop_id))
            .then(wezterm_log_directory)
            .flatten()
            .map(|directory| {
                let existing_logs = snapshot_wezterm_log_files(&directory);
                (directory, existing_logs)
            });
        match entry.info.launch(&files, Some(&context)) {
            Ok(()) => {
                if let Some((directory, existing_logs)) = wezterm_logs {
                    schedule_wezterm_log_scan(
                        directory,
                        existing_logs,
                        None,
                        request.launch_id.clone(),
                        events.clone(),
                    );
                }
                accepted(None, diagnostics)
            }
            Err(error) => failed_with_diagnostics(
                format!(
                    "GIO failed to launch {} ({}): {error}",
                    entry.desktop_id,
                    entry.path.display()
                ),
                diagnostics,
            ),
        }
    }

    fn dispatch_desktop_file(
        &self,
        request: &LaunchRequest,
        path: &str,
        events: &WorkerEventSender,
        monitor_runtime_logs: bool,
    ) -> LaunchResult {
        let path = PathBuf::from(path);
        let Some(info) = gio::DesktopAppInfo::from_filename(&path) else {
            return failed(format!(
                "GIO could not parse desktop entry {}",
                path.display()
            ));
        };
        if info.boolean("Hidden") {
            return failed(format!("desktop entry is hidden: {}", path.display()));
        }
        let desktop_id = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("selected.desktop")
            .to_owned();
        let entry = ResolvedDesktopEntry {
            desktop_id,
            path,
            dbus_activatable: info.boolean("DBusActivatable"),
            info,
        };
        let mut desktop_request = request.clone();
        desktop_request.target = LaunchTarget::Desktop {
            desktop_id: entry.desktop_id.clone(),
        };
        self.dispatch_resolved_desktop(&desktop_request, entry, events, monitor_runtime_logs)
    }

    fn dispatch_legacy_app_id(
        &self,
        request: &LaunchRequest,
        app_id: &str,
        events: &WorkerEventSender,
        monitor_runtime_logs: bool,
    ) -> LaunchResult {
        if request.desktop_action.is_some() {
            return match self.resolver.resolve(app_id) {
                Ok(entry) => {
                    self.dispatch_resolved_desktop(request, entry, events, monitor_runtime_logs)
                }
                Err(error) => failed(format!(
                    "cannot resolve desktop action for legacy target {app_id}: {error}"
                )),
            };
        }
        if let Some(game_uri) = steam_game_uri(app_id) {
            let mut uri_request = request.clone();
            uri_request.target = LaunchTarget::Uri {
                uri: game_uri.clone(),
            };
            return dispatch_uri(&uri_request, &game_uri, events);
        }

        match self.resolver.resolve(app_id) {
            Ok(entry) => {
                self.dispatch_resolved_desktop(request, entry, events, monitor_runtime_logs)
            }
            Err(ResolveError::NotFound(_)) => dispatch_legacy_helper(request, app_id, events),
            Err(error) => failed(error.to_string()),
        }
    }
}

fn is_wezterm_desktop_id(desktop_id: &str) -> bool {
    matches!(
        desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id),
        "org.wezfurlong.wezterm" | "wezterm" | "wezterm-gui"
    )
}

fn wezterm_log_directory() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|runtime| runtime.join("wezterm"))
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local/share/wezterm"))
        })
}

fn is_wezterm_log_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.starts_with("wezterm") && name.contains("-log-") && name.ends_with(".txt")
        })
}

fn is_wezterm_gui_log_for_pid(path: &Path, pid: u32) -> bool {
    path.file_name().and_then(|name| name.to_str())
        == Some(format!("wezterm-gui-log-{pid}.txt").as_str())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WezTermLogSnapshot {
    length: u64,
    device: u64,
    inode: u64,
}

fn snapshot_wezterm_log_files(directory: &Path) -> HashMap<PathBuf, WezTermLogSnapshot> {
    let mut files = HashMap::new();
    let Ok(entries) = fs::read_dir(directory) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) || !is_wezterm_log_file(&path) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        files.insert(
            path,
            WezTermLogSnapshot {
                length: metadata.len(),
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        );
    }
    files
}

fn collect_new_wezterm_diagnostics(
    directory: &Path,
    existing_logs: &HashMap<PathBuf, WezTermLogSnapshot>,
    gui_pid: Option<u32>,
) -> Vec<(bool, String)> {
    let mut diagnostics = Vec::new();
    let mut changed_logs = snapshot_wezterm_log_files(directory)
        .into_iter()
        .filter_map(|(path, snapshot)| {
            if gui_pid.is_some_and(|pid| !is_wezterm_gui_log_for_pid(&path, pid)) {
                return None;
            }
            let previous = existing_logs.get(&path).copied();
            (previous != Some(snapshot)).then_some((path, snapshot, previous))
        })
        .collect::<Vec<_>>();
    changed_logs.sort_by(|left, right| left.0.cmp(&right.0));
    changed_logs.truncate(MAX_WEZTERM_LOG_FILES_TO_SCAN);
    for (path, current, previous) in changed_logs {
        let same_file = previous.is_some_and(|previous| {
            previous.device == current.device
                && previous.inode == current.inode
                && current.length >= previous.length
        });
        let previous_length = if same_file {
            previous.map_or(0, |previous| previous.length)
        } else {
            0
        };
        let Ok(contents) = read_wezterm_log_updates(&path, previous_length) else {
            continue;
        };
        diagnostics.extend(contents.lines().filter_map(|line| {
            let is_error = line.contains("ERROR");
            (is_error || line.contains("WARN")).then(|| (is_error, line.to_owned()))
        }));
    }
    diagnostics
}

fn read_wezterm_log_updates(path: &Path, previous_length: u64) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let previous_length = previous_length.min(length);
    let start = previous_length.max(length.saturating_sub(MAX_WEZTERM_LOG_BYTES_TO_SCAN));
    let discard_partial_line = start > previous_length;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(MAX_WEZTERM_LOG_BYTES_TO_SCAN)
        .read_to_end(&mut bytes)?;
    let contents = String::from_utf8_lossy(&bytes).into_owned();
    if discard_partial_line {
        return Ok(contents
            .split_once('\n')
            .map(|(_, rest)| rest.to_owned())
            .unwrap_or_default());
    }
    Ok(contents)
}

fn schedule_wezterm_log_scan(
    directory: PathBuf,
    existing_logs: HashMap<PathBuf, WezTermLogSnapshot>,
    gui_pid: Option<u32>,
    launch_id: launch_core::LaunchId,
    events: WorkerEventSender,
) {
    let scan = move || {
        std::thread::sleep(Duration::from_secs(2));
        for (is_error, message) in
            collect_new_wezterm_diagnostics(&directory, &existing_logs, gui_pid)
        {
            let _ = events.send(WorkerEvent::Diagnostic {
                launch_id: launch_id.clone(),
                message,
                is_error,
            });
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("dock-wezterm-log-scan".to_owned())
        .spawn(scan)
    {
        tracing::warn!(%error, "Could not schedule WezTerm runtime log scan");
    }
}

enum DispatchRoute<'a> {
    Desktop(&'a str),
    DesktopFile(&'a str),
    Uri(&'a str),
    Command(&'a [String]),
    LegacyAppId(&'a str),
}

fn dispatch_with_route(
    request: &LaunchRequest,
    events: &WorkerEventSender,
    dispatch: impl FnOnce(DispatchRoute<'_>, &WorkerEventSender) -> LaunchResult,
) -> LaunchResult {
    if let Err(error) = request.target.validate() {
        return failed(error.to_string());
    }
    dispatch(dispatch_route(&request.target), events)
}

fn dispatch_route(target: &LaunchTarget) -> DispatchRoute<'_> {
    match target {
        LaunchTarget::Desktop { desktop_id } => DispatchRoute::Desktop(desktop_id),
        LaunchTarget::DesktopFile { path } => DispatchRoute::DesktopFile(path),
        LaunchTarget::Uri { uri } => DispatchRoute::Uri(uri),
        LaunchTarget::Command { argv } => DispatchRoute::Command(argv),
        LaunchTarget::LegacyAppId { app_id } => DispatchRoute::LegacyAppId(app_id),
    }
}

fn steam_game_uri(app_id: &str) -> Option<String> {
    let digits = app_id
        .strip_prefix("steam_icon_")
        .or_else(|| app_id.strip_prefix("steam_app_"))?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(format!("steam://rungameid/{digits}"))
}

fn dispatch_legacy_helper(
    request: &LaunchRequest,
    app_id: &str,
    events: &WorkerEventSender,
) -> LaunchResult {
    let capabilities = LaunchCapabilities {
        custom_environment: true,
        working_directory: false,
        file_arguments: true,
        activation_context: true,
        process_handle: true,
        process_monitoring: true,
        uri_dispatch: false,
    };
    if let Some(result) = reject_unsupported(request, capabilities) {
        return result;
    }
    let Some(launcher_path) = crate::handlers::get_launcher_path() else {
        return failed(format!("legacy launcher script is missing for {app_id}"));
    };
    let mut command = Command::new("bash");
    command
        .arg(launcher_path)
        .arg(app_id)
        .args(&request.files)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let environment = launch_environment_policy(request);
    apply_command_environment(&mut command, &environment, app_scale_policy());
    if let Some(token) = request
        .activation
        .as_ref()
        .and_then(|activation| activation.token.as_deref())
    {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    let _ = events.send(WorkerEvent::Dispatching {
        launch_id: request.launch_id.clone(),
    });
    match command.spawn() {
        Ok(child) => {
            let pid = child.id();
            monitor_child(
                child,
                request.launch_id.clone(),
                events.clone(),
                ProcessRole::LauncherHelper,
                pid,
            );
            accepted(
                Some(ProcessMetadata {
                    pid,
                    start_time: None,
                    role: ProcessRole::LauncherHelper,
                }),
                vec![format!(
                    "using explicit legacy launcher compatibility adapter for {app_id}"
                )],
            )
        }
        Err(error) => failed(format!(
            "failed to start legacy launcher for {app_id}: {error}"
        )),
    }
}

fn dispatch_uri(request: &LaunchRequest, uri: &str, events: &WorkerEventSender) -> LaunchResult {
    if request.desktop_action.is_some() {
        return failed("desktop actions require a desktop-entry target".to_owned());
    }
    let Some((scheme, _)) = uri.split_once(':') else {
        return failed(format!("URI has no scheme: {uri}"));
    };
    let handler = if uri_dispatch_strategy(scheme) == UriDispatchStrategy::SchemeHandler {
        let Some(handler) = gio::AppInfo::default_for_uri_scheme(scheme) else {
            return failed(format!(
                "no GIO URI handler is registered for scheme {scheme}"
            ));
        };
        Some(handler)
    } else {
        None
    };
    let capabilities = LaunchCapabilities {
        // The default handler may use D-Bus activation, which cannot reliably
        // honor per-request environment or cwd overrides.
        custom_environment: false,
        working_directory: false,
        activation_context: true,
        uri_dispatch: true,
        ..Default::default()
    };
    if !request.files.is_empty() {
        return failed("URI dispatch does not accept additional file arguments".to_owned());
    }
    if let Some(result) = reject_unsupported(request, capabilities) {
        return result;
    }
    let (context, mut diagnostics) = launch_context(request, app_scale_policy());
    if app_scale_policy() == AppScalePolicy::Normalize {
        diagnostics.push(
            "GIO URI handler receives the scale policy in its launch context; a D-Bus activated handler may not inherit environment overrides".to_owned(),
        );
    }
    let _ = events.send(WorkerEvent::Dispatching {
        launch_id: request.launch_id.clone(),
    });
    let result = match handler {
        Some(handler) => handler.launch_uris(&[uri], Some(&context)),
        None => gio::AppInfo::launch_default_for_uri(uri, Some(&context)),
    };
    match result {
        Ok(()) => accepted(None, diagnostics),
        Err(error) => failed_with_diagnostics(
            format!("GIO URI dispatch failed for {uri}: {error}"),
            diagnostics,
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UriDispatchStrategy {
    SchemeHandler,
    ContentTypeDefault,
}

fn uri_dispatch_strategy(scheme: &str) -> UriDispatchStrategy {
    if scheme.eq_ignore_ascii_case("file") {
        UriDispatchStrategy::ContentTypeDefault
    } else {
        UriDispatchStrategy::SchemeHandler
    }
}

fn dispatch_command(
    request: &LaunchRequest,
    argv: &[String],
    events: &WorkerEventSender,
    monitor_runtime_logs: bool,
) -> LaunchResult {
    if request.desktop_action.is_some() {
        return failed("desktop actions require a desktop-entry target".to_owned());
    }
    let capabilities = LaunchCapabilities {
        custom_environment: true,
        working_directory: true,
        file_arguments: true,
        activation_context: true,
        process_handle: true,
        process_monitoring: true,
        uri_dispatch: false,
    };
    if let Some(result) = reject_unsupported(request, capabilities) {
        return result;
    }

    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .args(explicit_command_file_arguments(request));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(cwd) = &request.cwd {
        command.current_dir(cwd);
    }
    let scale_policy = command_scale_policy(&request.target, app_scale_policy());
    let environment = launch_environment_policy(request);
    apply_command_environment(&mut command, &environment, scale_policy);
    if let Some(token) = request
        .activation
        .as_ref()
        .and_then(|activation| activation.token.as_deref())
    {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    let _ = events.send(WorkerEvent::Dispatching {
        launch_id: request.launch_id.clone(),
    });
    let wezterm_logs = (monitor_runtime_logs && super::is_wezterm_command_target(&request.target))
        .then(wezterm_log_directory)
        .flatten()
        .map(|directory| {
            let existing_logs = snapshot_wezterm_log_files(&directory);
            (directory, existing_logs)
        });
    match command.spawn() {
        Ok(child) => {
            let pid = child.id();
            if let Some((directory, existing_logs)) = wezterm_logs {
                schedule_wezterm_log_scan(
                    directory,
                    existing_logs,
                    Some(pid),
                    request.launch_id.clone(),
                    events.clone(),
                );
            }
            monitor_child(
                child,
                request.launch_id.clone(),
                events.clone(),
                ProcessRole::ApplicationCandidate,
                pid,
            );
            accepted(
                Some(ProcessMetadata {
                    pid,
                    start_time: None,
                    role: ProcessRole::ApplicationCandidate,
                }),
                Vec::new(),
            )
        }
        Err(error) => failed(format!(
            "failed to spawn explicit command {}: {error}",
            argv[0]
        )),
    }
}

fn monitor_child(
    mut child: Child,
    launch_id: launch_core::LaunchId,
    events: WorkerEventSender,
    role: ProcessRole,
    pid: u32,
) {
    std::thread::spawn(move || {
        let status = child.wait();
        let process = ProcessMetadata {
            pid,
            start_time: None,
            role,
        };
        let _ = events.send(WorkerEvent::ProcessExited {
            launch_id,
            process,
            success: status.as_ref().is_ok_and(std::process::ExitStatus::success),
            exit_code: status.ok().and_then(|status| status.code()),
        });
    });
}

fn desktop_capabilities(
    dbus_activatable: bool,
    supports_files: bool,
    supports_uris: bool,
) -> LaunchCapabilities {
    LaunchCapabilities {
        custom_environment: !dbus_activatable,
        working_directory: false,
        file_arguments: supports_files || supports_uris,
        activation_context: true,
        process_handle: false,
        process_monitoring: false,
        uri_dispatch: false,
    }
}

fn desktop_launch_file_arguments(
    request: &LaunchRequest,
    desktop_id: &str,
    home: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut files = request.files.clone();
    let canonical_id = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
    if canonical_id.eq_ignore_ascii_case("pcmanfm-qt")
        && request.desktop_action.is_none()
        && files.is_empty()
    {
        let home = home
            .filter(|home| Path::new(home).is_absolute() && Path::new(home).is_dir())
            .ok_or_else(|| {
                "PCManFM-Qt launch requires HOME to identify an existing absolute directory"
                    .to_owned()
            })?;
        files.push(home.to_owned());
    }
    Ok(files)
}

fn requirements(request: &LaunchRequest) -> LaunchRequirements {
    LaunchRequirements {
        custom_environment: !request.environment.set.is_empty()
            || !request.environment.remove.is_empty(),
        working_directory: request.cwd.is_some(),
        file_arguments: !request.files.is_empty(),
        activation_context: request
            .activation
            .as_ref()
            .and_then(|activation| activation.token.as_ref())
            .is_some(),
        uri_dispatch: matches!(request.target, LaunchTarget::Uri { .. }),
    }
}

fn reject_unsupported(
    request: &LaunchRequest,
    capabilities: LaunchCapabilities,
) -> Option<LaunchResult> {
    let unsupported = capabilities.unsupported(requirements(request));
    (!unsupported.is_empty()).then(|| {
        failed(format!(
            "selected Linux backend cannot honor required capabilities: {}",
            unsupported.join(", ")
        ))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppScalePolicy {
    Normalize,
    Preserve,
}

fn command_scale_policy(target: &LaunchTarget, configured: AppScalePolicy) -> AppScalePolicy {
    if super::is_wezterm_command_target(target) || is_pcmanfm_command_target(target) {
        AppScalePolicy::Preserve
    } else {
        configured
    }
}

fn explicit_command_file_arguments(request: &LaunchRequest) -> &[String] {
    &request.files
}

fn launch_environment_policy(request: &LaunchRequest) -> EnvironmentPolicy {
    let theme = labwc_qt_platform_theme();
    launch_environment_policy_with_theme(request, theme.as_deref())
}

fn launch_environment_policy_with_theme(
    request: &LaunchRequest,
    labwc_theme: Option<&str>,
) -> EnvironmentPolicy {
    let mut environment = request.environment.clone();
    const QT_QPA_PLATFORMTHEME: &str = "QT_QPA_PLATFORMTHEME";
    if let Some(theme) = labwc_theme {
        if !environment.set.contains_key(QT_QPA_PLATFORMTHEME)
            && !environment
                .remove
                .iter()
                .any(|variable| variable == QT_QPA_PLATFORMTHEME)
        {
            environment
                .set
                .insert(QT_QPA_PLATFORMTHEME.to_owned(), theme.to_owned());
        }
    }
    environment
}

fn labwc_qt_platform_theme() -> Option<String> {
    let current_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok()?;
    if !is_labwc_session(&current_desktop) {
        return None;
    }

    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    let contents = fs::read_to_string(config_dir.join("labwc/environment")).ok()?;
    labwc_environment_value(&contents, "QT_QPA_PLATFORMTHEME")
}

fn is_labwc_session(current_desktop: &str) -> bool {
    current_desktop
        .split(':')
        .any(|desktop| desktop.eq_ignore_ascii_case("labwc"))
}

fn labwc_environment_value(contents: &str, variable: &str) -> Option<String> {
    contents.lines().rev().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (name, value) = line.split_once('=')?;
        (name.trim() == variable).then(|| value.trim().to_owned())
    })
}

fn app_scale_policy() -> AppScalePolicy {
    app_scale_policy_from_setting(std::env::var("DOCK_PRESERVE_APP_SCALE").ok().as_deref())
}

fn desktop_scale_policy(desktop_id: &str, configured: AppScalePolicy) -> AppScalePolicy {
    let canonical_id = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
    if canonical_id.eq_ignore_ascii_case("pcmanfm-qt") {
        AppScalePolicy::Preserve
    } else {
        configured
    }
}

fn app_scale_policy_from_setting(setting: Option<&str>) -> AppScalePolicy {
    if setting == Some("1") {
        AppScalePolicy::Preserve
    } else {
        AppScalePolicy::Normalize
    }
}

fn launch_context(
    request: &LaunchRequest,
    scale_policy: AppScalePolicy,
) -> (gio::AppLaunchContext, Vec<String>) {
    let context = gio::AppLaunchContext::new();
    let mut diagnostics = Vec::new();
    let environment = launch_environment_policy(request);
    if scale_policy == AppScalePolicy::Normalize {
        for variable in SCALE_ENVIRONMENT {
            context.unsetenv(variable);
        }
        context.setenv("GDK_SCALE", "1");
        context.setenv("GDK_DPI_SCALE", "1");
        context.setenv("QT_SCALE_FACTOR", "1");
        context.setenv("QT_AUTO_SCREEN_SCALE_FACTOR", "0");
    }
    if let Some(activation) = request.activation.as_ref() {
        if let Some(token) = activation.token.as_deref() {
            context.setenv("XDG_ACTIVATION_TOKEN", token);
        }
    }
    for variable in &environment.remove {
        context.unsetenv(variable);
    }
    for (variable, value) in &environment.set {
        context.setenv(variable, value);
    }
    if scale_policy == AppScalePolicy::Normalize
        && (request
            .environment
            .set
            .keys()
            .any(|key| SCALE_ENVIRONMENT.contains(&key.as_str()))
            || request
                .environment
                .remove
                .iter()
                .any(|key| SCALE_ENVIRONMENT.contains(&key.as_str())))
    {
        diagnostics.push(
            "explicit environment overrides replace Dock's normalized scale policy".to_owned(),
        );
    }
    (context, diagnostics)
}

fn apply_command_environment(
    command: &mut Command,
    environment: &EnvironmentPolicy,
    scale_policy: AppScalePolicy,
) {
    if scale_policy == AppScalePolicy::Normalize {
        for variable in SCALE_ENVIRONMENT {
            command.env_remove(variable);
        }
        command
            .env("GDK_SCALE", "1")
            .env("GDK_DPI_SCALE", "1")
            .env("QT_SCALE_FACTOR", "1")
            .env("QT_AUTO_SCREEN_SCALE_FACTOR", "0");
    }
    for variable in &environment.remove {
        command.env_remove(variable);
    }
    command.envs(&environment.set);
}

fn accepted(process: Option<ProcessMetadata>, diagnostics: Vec<String>) -> LaunchResult {
    LaunchResult {
        outcome: DispatchOutcome::Accepted,
        direct_child: process,
        diagnostics,
    }
}

fn failed(diagnostic: String) -> LaunchResult {
    failed_with_diagnostics(diagnostic, Vec::new())
}

fn failed_with_diagnostics(diagnostic: String, mut diagnostics: Vec<String>) -> LaunchResult {
    diagnostics.push(diagnostic.clone());
    LaunchResult {
        outcome: DispatchOutcome::Failed { diagnostic },
        direct_child: None,
        diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use launch_core::{ActivationContext, LaunchId, PinId};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "dock-launch-xdg-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn desktop_entry(path: &Path, name: &str, extra: &str) {
        desktop_entry_with_exec(path, name, "/bin/true", extra);
    }

    fn desktop_entry_with_exec(path: &Path, name: &str, exec: &str, extra: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n{extra}"),
        )
        .unwrap();
    }

    fn request(target: LaunchTarget) -> LaunchRequest {
        LaunchRequest {
            launch_id: LaunchId::new("test-launch"),
            pin_id: PinId::new("test-pin"),
            target,
            desktop_action: None,
            match_hints: Default::default(),
            files: Vec::new(),
            environment: EnvironmentPolicy::default(),
            activation: Some(ActivationContext::default()),
            cwd: None,
        }
    }

    #[test]
    fn labwc_style_wezterm_command_preserves_inherited_scale_environment() {
        let wezterm_target = LaunchTarget::Command {
            argv: vec!["wezterm".to_owned()],
        };
        let other_target = LaunchTarget::Command {
            argv: vec!["example-app".to_owned()],
        };

        assert_eq!(
            command_scale_policy(&wezterm_target, AppScalePolicy::Normalize),
            AppScalePolicy::Preserve
        );
        assert_eq!(
            command_scale_policy(&other_target, AppScalePolicy::Normalize),
            AppScalePolicy::Normalize
        );
    }

    #[test]
    fn labwc_style_pcmanfm_command_preserves_inherited_scale_environment() {
        let pcmanfm_target = LaunchTarget::Command {
            argv: vec!["pcmanfm-qt".to_owned()],
        };
        let other_target = LaunchTarget::Command {
            argv: vec!["example-app".to_owned()],
        };

        assert_eq!(
            command_scale_policy(&pcmanfm_target, AppScalePolicy::Normalize),
            AppScalePolicy::Preserve
        );
        assert_eq!(
            command_scale_policy(&other_target, AppScalePolicy::Normalize),
            AppScalePolicy::Normalize
        );
    }

    #[test]
    fn command_launch_forwards_only_explicit_file_arguments() {
        let mut launch = request(LaunchTarget::Command {
            argv: vec!["pcmanfm-qt".to_owned()],
        });
        assert!(explicit_command_file_arguments(&launch).is_empty());

        launch.files.push("/tmp/document.txt".to_owned());
        assert_eq!(
            explicit_command_file_arguments(&launch),
            vec!["/tmp/document.txt"]
        );
    }

    #[test]
    fn launch_environment_policy_applies_labwc_theme_and_preserves_overrides() {
        let target = LaunchTarget::Command {
            argv: vec!["pcmanfm-qt".to_owned()],
        };
        let mut launch = request(target.clone());
        let policy = launch_environment_policy_with_theme(&launch, Some("kvantum"));
        assert_eq!(
            policy.set.get("QT_QPA_PLATFORMTHEME").map(String::as_str),
            Some("kvantum")
        );
        assert!(!policy
            .remove
            .iter()
            .any(|variable| variable == "QT_STYLE_OVERRIDE"));

        launch
            .environment
            .set
            .insert("QT_STYLE_OVERRIDE".to_owned(), "kvantum-dark".to_owned());
        let policy = launch_environment_policy_with_theme(&launch, Some("kvantum"));
        assert_eq!(
            policy.set.get("QT_STYLE_OVERRIDE").map(String::as_str),
            Some("kvantum-dark")
        );

        launch
            .environment
            .set
            .insert("QT_QPA_PLATFORMTHEME".to_owned(), "qt6ct".to_owned());
        let policy = launch_environment_policy_with_theme(&launch, Some("kvantum"));
        assert_eq!(
            policy.set.get("QT_QPA_PLATFORMTHEME").map(String::as_str),
            Some("qt6ct")
        );

        let other = launch_environment_policy_with_theme(
            &request(LaunchTarget::Command {
                argv: vec!["example-app".to_owned()],
            }),
            Some("kvantum"),
        );
        assert_eq!(
            other.set.get("QT_QPA_PLATFORMTHEME").map(String::as_str),
            Some("kvantum")
        );

        let desktop = launch_environment_policy_with_theme(
            &request(LaunchTarget::Desktop {
                desktop_id: "org.example.QtApp.desktop".to_owned(),
            }),
            Some("kvantum"),
        );
        assert_eq!(
            desktop.set.get("QT_QPA_PLATFORMTHEME").map(String::as_str),
            Some("kvantum")
        );

        let other_session = launch_environment_policy_with_theme(
            &request(LaunchTarget::Command {
                argv: vec!["example-app".to_owned()],
            }),
            None,
        );
        assert!(other_session.set.get("QT_QPA_PLATFORMTHEME").is_none());

        let mut removed = request(LaunchTarget::Desktop {
            desktop_id: "org.example.QtApp.desktop".to_owned(),
        });
        removed
            .environment
            .remove
            .push("QT_QPA_PLATFORMTHEME".to_owned());
        let policy = launch_environment_policy_with_theme(&removed, Some("kvantum"));
        assert!(policy.set.get("QT_QPA_PLATFORMTHEME").is_none());
        assert!(policy
            .remove
            .iter()
            .any(|variable| variable == "QT_QPA_PLATFORMTHEME"));
    }

    #[test]
    fn labwc_theme_reader_uses_valid_assignment_not_shell_syntax() {
        let environment =
            "# Qt Theme Engine\nQT_QPA_PLATFORMTHEME=kvantum\nexport QT_QPA_PLATFORMTHEME=qt6ct\n";

        assert_eq!(
            labwc_environment_value(environment, "QT_QPA_PLATFORMTHEME").as_deref(),
            Some("kvantum")
        );
        assert_eq!(
            labwc_environment_value(
                "export QT_QPA_PLATFORMTHEME=qt6ct\n",
                "QT_QPA_PLATFORMTHEME"
            ),
            None
        );
        assert!(is_labwc_session("labwc:wlroots"));
        assert!(!is_labwc_session("KDE"));
    }

    #[test]
    fn wezterm_file_opens_and_desktop_actions_stay_on_gio_without_mesa_override() {
        let mut file_open = request(LaunchTarget::Desktop {
            desktop_id: "org.wezfurlong.wezterm.desktop".to_owned(),
        });
        file_open
            .match_hints
            .linux
            .app_ids
            .push("org.wezfurlong.wezterm".to_owned());
        file_open.files.push("/tmp/document.txt".to_owned());
        assert!(matches!(
            dispatch_route(&file_open.target),
            DispatchRoute::Desktop("org.wezfurlong.wezterm.desktop")
        ));
        assert!(!file_open
            .environment
            .set
            .contains_key("__EGL_VENDOR_LIBRARY_FILENAMES"));

        let mut action = file_open;
        action.files.clear();
        action.desktop_action = Some("new-window".to_owned());
        assert!(matches!(
            dispatch_route(&action.target),
            DispatchRoute::Desktop("org.wezfurlong.wezterm.desktop")
        ));
        assert!(!action
            .environment
            .set
            .contains_key("__EGL_VENDOR_LIBRARY_FILENAMES"));
    }

    #[test]
    fn desktop_resolution_uses_user_before_system_override() {
        let temp = TestDirectory::new();
        let user = temp.0.join("user");
        let system = temp.0.join("system");
        let user_entry = user.join("applications/example.desktop");
        desktop_entry(&user_entry, "User version", "");
        desktop_entry(
            &system.join("applications/example.desktop"),
            "System version",
            "",
        );

        let resolved = XdgDesktopResolver::new([user, system])
            .resolve("example")
            .unwrap();

        assert_eq!(resolved.path, user_entry);
        assert_eq!(resolved.desktop_id, "example.desktop");
        assert_eq!(resolved.info.name().as_str(), "User version");
    }

    #[test]
    fn ordinary_pcmanfm_launch_opens_home_but_preserves_explicit_file_requests() {
        let mut launch = request(LaunchTarget::Desktop {
            desktop_id: "pcmanfm-qt.desktop".to_owned(),
        });
        let temp = TestDirectory::new();
        let home = temp.0.to_str().unwrap();

        assert_eq!(
            desktop_launch_file_arguments(&launch, "pcmanfm-qt.desktop", Some(home)).unwrap(),
            vec![home]
        );

        launch.files.push("/tmp/document.txt".to_owned());
        assert_eq!(
            desktop_launch_file_arguments(&launch, "pcmanfm-qt.desktop", Some(home)).unwrap(),
            vec!["/tmp/document.txt"]
        );
    }

    #[test]
    fn pcmanfm_home_default_does_not_apply_to_actions_or_other_desktop_entries() {
        let home = TestDirectory::new();
        let home = home.0.to_str().unwrap();
        let mut action = request(LaunchTarget::Desktop {
            desktop_id: "pcmanfm-qt.desktop".to_owned(),
        });
        action.desktop_action = Some("new-window".to_owned());
        assert!(
            desktop_launch_file_arguments(&action, "pcmanfm-qt.desktop", Some(home))
                .unwrap()
                .is_empty()
        );

        let other = request(LaunchTarget::Desktop {
            desktop_id: "example.desktop".to_owned(),
        });
        assert!(
            desktop_launch_file_arguments(&other, "example.desktop", Some(home))
                .unwrap()
                .is_empty()
        );
        let pcmanfm = request(LaunchTarget::Desktop {
            desktop_id: "pcmanfm-qt.desktop".to_owned(),
        });
        assert!(desktop_launch_file_arguments(&pcmanfm, "pcmanfm-qt.desktop", None).is_err());
    }

    #[test]
    fn pcmanfm_uri_only_entry_accepts_its_home_default_through_gio() {
        let temp = TestDirectory::new();
        let data_dir = temp.0.join("data");
        let desktop_path = data_dir.join("applications/pcmanfm-qt.desktop");
        desktop_entry_with_exec(&desktop_path, "PCManFM-Qt", "/bin/true %U", "");
        let resolver = XdgDesktopResolver::new([data_dir]);
        let entry = resolver.resolve("pcmanfm-qt").unwrap();
        assert!(!entry.info.supports_files());
        assert!(entry.info.supports_uris());

        let mut launch = request(LaunchTarget::Desktop {
            desktop_id: "pcmanfm-qt.desktop".to_owned(),
        });
        launch.files =
            desktop_launch_file_arguments(&launch, "pcmanfm-qt.desktop", temp.0.to_str()).unwrap();
        assert_eq!(launch.files, [temp.0.to_str().unwrap()]);
        let backend = LinuxLaunchBackend::new(resolver);

        let result = backend.dispatch(&launch);

        assert!(matches!(result.outcome, DispatchOutcome::Accepted));
    }

    #[test]
    fn desktop_resolution_maps_nested_ids_and_reports_hidden_override() {
        let temp = TestDirectory::new();
        let user = temp.0.join("user");
        let system = temp.0.join("system");
        let nested = user.join("applications/kde/nested.desktop");
        desktop_entry(&nested, "Nested", "");
        desktop_entry(
            &system.join("applications/kde-nested.desktop"),
            "System",
            "",
        );
        let resolver = XdgDesktopResolver::new([user.clone(), system]);

        assert_eq!(resolver.resolve("kde-nested").unwrap().path, nested);
        desktop_entry(
            &user.join("applications/kde-nested.desktop"),
            "Mask",
            "Hidden=true\n",
        );
        assert!(matches!(
            resolver.resolve("kde-nested"),
            Err(ResolveError::Hidden(_))
        ));
    }

    #[test]
    fn unknown_and_invalid_ids_are_not_guessed_as_shell_commands() {
        let temp = TestDirectory::new();
        let resolver = XdgDesktopResolver::new([temp.0.clone()]);
        assert!(matches!(
            resolver.resolve("missing"),
            Err(ResolveError::NotFound(_))
        ));
        assert!(matches!(
            resolver.resolve("../missing"),
            Err(ResolveError::InvalidId(_))
        ));
    }

    #[test]
    fn desktop_dbus_activation_exposes_capability_limitations_explicitly() {
        let capabilities = desktop_capabilities(true, true, false);
        let request = LaunchRequest {
            environment: EnvironmentPolicy {
                set: [("CUSTOM".to_owned(), "value".to_owned())].into(),
                ..Default::default()
            },
            ..request(LaunchTarget::Desktop {
                desktop_id: "example.desktop".to_owned(),
            })
        };
        let result = reject_unsupported(&request, capabilities).unwrap();
        assert!(matches!(result.outcome, DispatchOutcome::Failed { .. }));
        assert!(result.diagnostics[0].contains("custom_environment"));
        assert!(!desktop_capabilities(false, false, false).file_arguments);
        assert!(desktop_capabilities(false, false, true).file_arguments);
    }

    #[test]
    fn legacy_steam_ids_map_to_typed_game_uris() {
        assert_eq!(
            steam_game_uri("steam_icon_730"),
            Some("steam://rungameid/730".to_owned())
        );
        assert_eq!(
            steam_game_uri("steam_app_1234"),
            Some("steam://rungameid/1234".to_owned())
        );
        assert_eq!(steam_game_uri("steam_icon_73x"), None);
    }

    #[test]
    fn legacy_app_id_with_resolved_wezterm_entry_uses_gio_without_shell_fallback() {
        let temp = TestDirectory::new();
        let data_dir = temp.0.join("data");
        desktop_entry(
            &data_dir
                .join("applications")
                .join("org.wezfurlong.wezterm.desktop"),
            "WezTerm",
            "",
        );
        let backend = LinuxLaunchBackend::new(XdgDesktopResolver::new([data_dir]));
        let request = request(LaunchTarget::LegacyAppId {
            app_id: "org.wezfurlong.wezterm".to_owned(),
        });

        let result = backend.dispatch(&request);

        assert!(matches!(result.outcome, DispatchOutcome::Accepted));
        assert!(
            result.direct_child.is_none(),
            "desktop activation must not report a shell compatibility helper as the app child"
        );
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| !diagnostic.contains("legacy launcher compatibility adapter")),
            "a resolved desktop entry must not select the shell adapter"
        );
    }

    #[test]
    fn wezterm_log_scan_forwards_only_new_warning_and_error_lines() {
        let temp = TestDirectory::new();
        let directory = temp.0.join("wezterm");
        fs::create_dir_all(&directory).unwrap();
        let old_log = directory.join("wezterm-gui-log-old.txt");
        fs::write(&old_log, "12:00:00 ERROR stale diagnostic\n").unwrap();
        let existing_logs = snapshot_wezterm_log_files(&directory);
        let new_log = directory.join("wezterm-gui-log-991.txt");
        let unrelated_log = directory.join("wezterm-gui-log-992.txt");
        fs::write(
            &new_log,
            "12:00:01 INFO routine output\n12:00:02 WARN fresh warning\n12:00:03 ERROR fresh error\n",
        )
        .unwrap();
        fs::write(&unrelated_log, "12:00:04 ERROR unrelated GUI failure\n").unwrap();

        let diagnostics = collect_new_wezterm_diagnostics(&directory, &existing_logs, Some(991));

        assert_eq!(
            diagnostics,
            [
                (false, "12:00:02 WARN fresh warning".to_owned()),
                (true, "12:00:03 ERROR fresh error".to_owned()),
            ]
        );
    }

    #[test]
    fn wezterm_log_scan_forwards_appended_errors_from_existing_gui_log() {
        let temp = TestDirectory::new();
        let directory = temp.0.join("wezterm");
        fs::create_dir_all(&directory).unwrap();
        let existing_log = directory.join("wezterm-gui-log-992.txt");
        fs::write(&existing_log, "12:00:00 ERROR stale BAD_DISPLAY\n").unwrap();
        let existing_logs = snapshot_wezterm_log_files(&directory);
        fs::OpenOptions::new()
            .append(true)
            .open(&existing_log)
            .unwrap()
            .write_all(b"12:00:01 ERROR fresh BAD_DISPLAY\n")
            .unwrap();

        let diagnostics = collect_new_wezterm_diagnostics(&directory, &existing_logs, Some(992));

        assert_eq!(
            diagnostics,
            [(true, "12:00:01 ERROR fresh BAD_DISPLAY".to_owned())]
        );
    }

    #[test]
    fn wezterm_log_scan_reads_truncated_log_from_its_start() {
        let temp = TestDirectory::new();
        let directory = temp.0.join("wezterm");
        fs::create_dir_all(&directory).unwrap();
        let existing_log = directory.join("wezterm-gui-log-993.txt");
        fs::write(
            &existing_log,
            "12:00:00 ERROR stale diagnostic that is longer than the new log\n",
        )
        .unwrap();
        let existing_logs = snapshot_wezterm_log_files(&directory);
        fs::write(&existing_log, "12:00:01 ERROR fresh after truncate\n").unwrap();

        let diagnostics = collect_new_wezterm_diagnostics(&directory, &existing_logs, Some(993));

        assert_eq!(
            diagnostics,
            [(true, "12:00:01 ERROR fresh after truncate".to_owned())]
        );
    }

    #[test]
    fn wezterm_log_scan_reads_replacement_log_without_replaying_old_lines() {
        let temp = TestDirectory::new();
        let directory = temp.0.join("wezterm");
        fs::create_dir_all(&directory).unwrap();
        let existing_log = directory.join("wezterm-gui-log-994.txt");
        fs::write(&existing_log, "12:00:00 ERROR stale startup failure\n").unwrap();
        let existing_logs = snapshot_wezterm_log_files(&directory);
        let rotated_log = directory.join("wezterm-gui-log-running.old");
        fs::rename(&existing_log, rotated_log).unwrap();
        fs::write(&existing_log, "12:00:01 ERROR fresh replacement failure\n").unwrap();

        let diagnostics = collect_new_wezterm_diagnostics(&directory, &existing_logs, Some(994));

        assert_eq!(
            diagnostics,
            [(true, "12:00:01 ERROR fresh replacement failure".to_owned())]
        );
    }

    #[test]
    fn typed_targets_select_one_native_dispatch_route() {
        let routes = [
            request(LaunchTarget::Desktop {
                desktop_id: "example.desktop".to_owned(),
            }),
            request(LaunchTarget::DesktopFile {
                path: "/home/example/Desktop/app.desktop".to_owned(),
            }),
            request(LaunchTarget::Uri {
                uri: "steam://rungameid/123".to_owned(),
            }),
            request(LaunchTarget::Command {
                argv: vec!["/bin/true".to_owned()],
            }),
            request(LaunchTarget::LegacyAppId {
                app_id: "old-pin".to_owned(),
            }),
        ]
        .into_iter()
        .map(|request| match dispatch_route(&request.target) {
            DispatchRoute::Desktop(_) => "desktop",
            DispatchRoute::DesktopFile(_) => "desktop-file",
            DispatchRoute::Uri(_) => "uri",
            DispatchRoute::Command(_) => "command",
            DispatchRoute::LegacyAppId(_) => "legacy-adapter",
        })
        .collect::<Vec<_>>();
        assert_eq!(
            routes,
            [
                "desktop",
                "desktop-file",
                "uri",
                "command",
                "legacy-adapter"
            ]
        );
    }

    #[test]
    fn file_uris_use_gios_content_type_default_while_protocol_uris_use_the_scheme_handler() {
        assert_eq!(
            uri_dispatch_strategy("file"),
            UriDispatchStrategy::ContentTypeDefault
        );
        assert_eq!(
            uri_dispatch_strategy("https"),
            UriDispatchStrategy::SchemeHandler
        );
    }

    #[test]
    fn injected_dispatch_is_called_once_for_the_selected_route() {
        let request = request(LaunchTarget::Desktop {
            desktop_id: "example.desktop".to_owned(),
        });
        let calls = std::cell::Cell::new(0);
        let (sender, _) = mpsc::channel();
        let events = WorkerEventSender::new(sender, None);
        let result = dispatch_with_route(&request, &events, |route, _| {
            assert!(matches!(route, DispatchRoute::Desktop("example.desktop")));
            calls.set(calls.get() + 1);
            accepted(None, Vec::new())
        });

        assert_eq!(calls.get(), 1);
        assert!(matches!(result.outcome, DispatchOutcome::Accepted));
    }

    #[test]
    fn invalid_typed_request_does_not_invoke_a_dispatch_route() {
        let request = request(LaunchTarget::Command { argv: Vec::new() });
        let (sender, _) = mpsc::channel();
        let events = WorkerEventSender::new(sender, None);
        let result = dispatch_with_route(&request, &events, |_, _| {
            panic!("invalid requests must not reach a backend")
        });

        assert!(matches!(result.outcome, DispatchOutcome::Failed { .. }));
    }

    #[test]
    fn scale_policy_is_named_and_can_be_explicitly_preserved() {
        assert!(!SCALE_ENVIRONMENT.is_empty());
        assert!(SCALE_ENVIRONMENT.contains(&"GDK_SCALE"));
        assert!(SCALE_ENVIRONMENT.contains(&"QT_SCALE_FACTOR"));
        let mut command = Command::new("/bin/true");
        apply_command_environment(
            &mut command,
            &EnvironmentPolicy::default(),
            AppScalePolicy::Normalize,
        );
        let environment = command
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_str()?, value?.to_str()?)))
            .collect::<Vec<_>>();
        assert!(environment.contains(&("GDK_SCALE", "1")));
        assert!(environment.contains(&("QT_AUTO_SCREEN_SCALE_FACTOR", "0")));
        assert_eq!(
            app_scale_policy_from_setting(None),
            AppScalePolicy::Normalize
        );
        assert_eq!(
            app_scale_policy_from_setting(Some("0")),
            AppScalePolicy::Normalize
        );
        assert_eq!(
            app_scale_policy_from_setting(Some("1")),
            AppScalePolicy::Preserve
        );
    }

    #[test]
    fn pcmanfm_desktop_launch_preserves_scale_while_other_desktops_keep_policy() {
        assert_eq!(
            desktop_scale_policy("pcmanfm-qt.desktop", AppScalePolicy::Normalize),
            AppScalePolicy::Preserve
        );
        assert_eq!(
            desktop_scale_policy("example.desktop", AppScalePolicy::Normalize),
            AppScalePolicy::Normalize
        );
    }
}
