//! Background scanning and persistent cell assignments for Desktop files.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(test)]
use super::screen_grid::GRID_CAPACITY;
use super::screen_grid::{GRID_COLUMNS, GRID_HEIGHT, GRID_ROWS, GRID_WIDTH};
use crate::desktop_config::DesktopConfig;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::wl_surface::WlSurface;

const SCAN_INTERVAL: Duration = Duration::from_secs(3);
const ICON_SIZE: u32 = 48;
const DRAG_THRESHOLD_SQUARED: f64 = 36.0;
const BTN_LEFT: u32 = 272;
const BTN_RIGHT: u32 = 273;
const DOUBLE_CLICK_INTERVAL_MS: u32 = 400;
const CONTEXT_MENU_WIDTH: usize = 56;
const CONTEXT_MENU_ROW_HEIGHT: usize = 8;
const MAX_FILE_NAME_BYTES: usize = 255;
const MAX_SYMLINK_TARGET_BYTES: usize = 4096;
const TRASH_URI: &str = "trash:///";

/// A Desktop file and the cell assigned to it in the screen grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopFile {
    /// Stable file path, or the Trash URI for the virtual desktop item.
    pub path: PathBuf,
    /// Name shown in the grid, shortened to fit its cell.
    pub display_name: String,
    /// Row-major cell index in `[0, grid_columns * grid_rows)`.
    pub slot: usize,
    /// Resolved icon pixels, when a matching XDG icon is installed.
    pub icon: Option<DesktopFileIcon>,
    /// Visible fallback color used when no icon is available.
    pub fallback_color: (u8, u8, u8),
}

/// Decoded square file-type icon held by the desktop-grid snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopFileIcon {
    /// Premultiplied conversion is performed by the SHM renderer.
    pub rgba: Arc<[u8]>,
    /// Width and height in pixels (the resolver loads square icons).
    pub size: u32,
}

/// Decoded wallpaper image shared by output grid surfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopWallpaper {
    /// RGBA8 pixels in row-major order.
    pub rgba: Arc<[u8]>,
    /// Source image width in pixels.
    pub width: u32,
    /// Source image height in pixels.
    pub height: u32,
}

#[derive(Clone, Debug)]
struct GridSnapshot {
    items: Vec<DesktopFile>,
    wallpaper: Option<DesktopWallpaper>,
}

/// One pending drag of a Desktop file between grid cells.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopFileDrag {
    /// Stable source path, retained even if a scan reorders the list.
    pub path: PathBuf,
    /// Selected paths moved together with the item under the pointer.
    pub paths: Vec<PathBuf>,
    /// Cell where the pointer press started.
    pub source_slot: usize,
    /// Surface-local logical coordinates where the press started.
    pub start_x: f64,
    /// Surface-local logical coordinates where the press started.
    pub start_y: f64,
    /// Latest surface-local logical x-coordinate while dragging.
    pub cursor_x: f64,
    /// Latest surface-local logical y-coordinate while dragging.
    pub cursor_y: f64,
    /// True once the pointer crosses the drag threshold.
    pub dragging: bool,
    /// Cell under the pointer while dragging.
    pub target_slot: Option<usize>,
}

/// A selection rectangle being drawn on the Desktop-file grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopFileSelection {
    /// Surface-local logical x-coordinate where the selection began.
    pub start_x: f64,
    /// Surface-local logical y-coordinate where the selection began.
    pub start_y: f64,
    /// Latest surface-local logical x-coordinate while selecting.
    pub cursor_x: f64,
    /// Latest surface-local logical y-coordinate while selecting.
    pub cursor_y: f64,
    /// True once the pointer crosses the drag threshold.
    pub dragging: bool,
}

#[derive(Clone, Copy)]
struct GridGeometry {
    width: u32,
    height: u32,
    columns: usize,
    rows: usize,
}

/// The object targeted by a Desktop-grid context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopFileMenuTarget {
    /// A file shown in the grid.
    File(PathBuf),
    /// The virtual Trash location.
    Trash,
    /// The Desktop directory, used when opening the menu over an empty cell.
    DesktopFolder(PathBuf),
}

/// An action available in the Desktop-grid context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopFileMenuAction {
    /// Open the selected item with its default XDG handler.
    Open,
    /// Ask the XDG portal to choose an application for the selected file.
    OpenWith,
    /// Open the selected item's parent directory.
    OpenContainingFolder,
    /// Edit the selected item's name in the grid.
    Rename,
    /// Move the selected items to the desktop environment's Trash.
    MoveToTrash,
    /// Open the desktop environment's Trash location.
    OpenTrash,
    /// Open the Desktop directory.
    OpenDesktopFolder,
    /// Create an empty regular file in the Desktop directory.
    NewFile,
    /// Create a directory in the Desktop directory.
    NewFolder,
    /// Create a symbolic link in the Desktop directory.
    NewSymlink,
    /// Open the desktop-specific settings panel.
    OpenSettings,
}

/// Kind of item being created from the empty-space context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopFileCreationKind {
    /// An empty regular file.
    File,
    /// A new directory.
    Folder,
}

/// Inline text-entry state for creating an item in the Desktop directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopFileCreation {
    /// Directory where the created item will be placed.
    pub directory: PathBuf,
    /// Item type selected from the context menu.
    pub kind: DesktopFileCreationKind,
    /// Empty grid cell where the input prompt is shown.
    pub slot: usize,
    /// Name for the new file or folder.
    pub value: String,
    /// Inline validation message shown while the entry is active.
    pub error: Option<&'static str>,
}

impl DesktopFileCreation {
    fn new(directory: PathBuf, kind: DesktopFileCreationKind, slot: usize) -> Self {
        Self {
            directory,
            kind,
            slot,
            value: String::new(),
            error: None,
        }
    }

    /// Prompt displayed until the user enters a value.
    pub fn prompt(&self) -> &'static str {
        match self.kind {
            DesktopFileCreationKind::File => "FILE NAME",
            DesktopFileCreationKind::Folder => "FOLDER NAME",
        }
    }
}

/// Text-entry state for renaming a Desktop-grid item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopFileRename {
    /// Original path, retained until the rename operation completes.
    pub path: PathBuf,
    /// Candidate file name, not including its parent directory.
    pub name: String,
    /// Replace the existing name when the first printable input arrives.
    pub replace_on_input: bool,
    /// Inline validation message shown above the entry field, if any.
    pub error: Option<&'static str>,
}

impl DesktopFileRename {
    fn new(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            path,
            name,
            replace_on_input: true,
            error: None,
        }
    }
}

/// A context menu drawn and hit-tested inside the full-screen Desktop surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopFileContextMenu {
    /// File or directory associated with the menu actions.
    pub target: DesktopFileMenuTarget,
    /// Menu's left edge in grid-local logical pixels.
    pub x: usize,
    /// Menu's top edge in grid-local logical pixels.
    pub y: usize,
    /// Menu width in grid-local logical pixels.
    pub width: usize,
    /// Action-row height in grid-local logical pixels.
    pub row_height: usize,
    /// Currently hovered action row.
    pub hovered_row: Option<usize>,
    /// Row pressed with the left button, activated only if released on it.
    pub pressed_row: Option<usize>,
    /// Empty cell where new-item prompts should appear.
    pub anchor_slot: Option<usize>,
}

impl DesktopFileContextMenu {
    fn new(
        target: DesktopFileMenuTarget,
        x: f64,
        y: f64,
        grid_width: u32,
        grid_height: u32,
        grid_columns: usize,
        grid_rows: usize,
    ) -> Self {
        let row_count = match &target {
            DesktopFileMenuTarget::File(_) => 5,
            DesktopFileMenuTarget::Trash => 1,
            DesktopFileMenuTarget::DesktopFolder(_) => 5,
        };
        let fit_scale =
            (grid_width as f64 / GRID_WIDTH as f64).min(grid_height as f64 / GRID_HEIGHT as f64);
        let width = ((CONTEXT_MENU_WIDTH as f64 * fit_scale).round().max(1.0) as usize)
            .min(grid_width as usize);
        let row_height = ((CONTEXT_MENU_ROW_HEIGHT as f64 * fit_scale)
            .round()
            .max(1.0) as usize)
            .min((grid_height as usize / row_count).max(1));
        let height = row_count * row_height;
        let max_x = (grid_width as usize).saturating_sub(width);
        let max_y = (grid_height as usize).saturating_sub(height);

        Self {
            target,
            x: if x.is_finite() {
                (x.floor().max(0.0) as usize).min(max_x)
            } else {
                0
            },
            y: if y.is_finite() {
                (y.floor().max(0.0) as usize).min(max_y)
            } else {
                0
            },
            width,
            row_height,
            hovered_row: None,
            pressed_row: None,
            anchor_slot: slot_at_grid_dimensions(
                x,
                y,
                grid_width,
                grid_height,
                grid_columns,
                grid_rows,
            ),
        }
    }

    /// Number of actions displayed by the menu.
    pub fn row_count(&self) -> usize {
        match &self.target {
            DesktopFileMenuTarget::File(_) => 5,
            DesktopFileMenuTarget::Trash => 1,
            DesktopFileMenuTarget::DesktopFolder(_) => 5,
        }
    }

    /// Logical width and row height used for both rendering and hit testing.
    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.row_height)
    }

    /// Return the visible label for a menu action row.
    pub fn label(&self, row: usize) -> Option<&'static str> {
        match (&self.target, row) {
            (DesktopFileMenuTarget::File(_), 0) => Some("OPEN"),
            (DesktopFileMenuTarget::File(_), 1) => Some("OPEN WITH"),
            (DesktopFileMenuTarget::File(_), 2) => Some("OPEN FOLDER"),
            (DesktopFileMenuTarget::File(_), 3) => Some("RENAME"),
            (DesktopFileMenuTarget::File(_), 4) => Some("MOVE TO TRASH"),
            (DesktopFileMenuTarget::Trash, 0) => Some("OPEN TRASH"),
            (DesktopFileMenuTarget::DesktopFolder(_), 0) => Some("OPEN DESKTOP"),
            (DesktopFileMenuTarget::DesktopFolder(_), 1) => Some("NEW FILE"),
            (DesktopFileMenuTarget::DesktopFolder(_), 2) => Some("NEW FOLDER"),
            (DesktopFileMenuTarget::DesktopFolder(_), 3) => Some("NEW SYMLINK"),
            (DesktopFileMenuTarget::DesktopFolder(_), 4) => Some("SETTINGS"),
            _ => None,
        }
    }

    /// Resolve a row to the operation it represents.
    pub fn action(&self, row: usize) -> Option<DesktopFileMenuAction> {
        match (&self.target, row) {
            (DesktopFileMenuTarget::File(_), 0) => Some(DesktopFileMenuAction::Open),
            (DesktopFileMenuTarget::File(_), 1) => Some(DesktopFileMenuAction::OpenWith),
            (DesktopFileMenuTarget::File(_), 2) => {
                Some(DesktopFileMenuAction::OpenContainingFolder)
            }
            (DesktopFileMenuTarget::File(_), 3) => Some(DesktopFileMenuAction::Rename),
            (DesktopFileMenuTarget::File(_), 4) => Some(DesktopFileMenuAction::MoveToTrash),
            (DesktopFileMenuTarget::Trash, 0) => Some(DesktopFileMenuAction::OpenTrash),
            (DesktopFileMenuTarget::DesktopFolder(_), 0) => {
                Some(DesktopFileMenuAction::OpenDesktopFolder)
            }
            (DesktopFileMenuTarget::DesktopFolder(_), 1) => Some(DesktopFileMenuAction::NewFile),
            (DesktopFileMenuTarget::DesktopFolder(_), 2) => Some(DesktopFileMenuAction::NewFolder),
            (DesktopFileMenuTarget::DesktopFolder(_), 3) => Some(DesktopFileMenuAction::NewSymlink),
            (DesktopFileMenuTarget::DesktopFolder(_), 4) => {
                Some(DesktopFileMenuAction::OpenSettings)
            }
            _ => None,
        }
    }

    /// Resolve a pointer coordinate to an action row, if it is inside the menu.
    pub fn hit_test(&self, x: f64, y: f64) -> Option<usize> {
        let (width, row_height) = self.dimensions();
        if !x.is_finite()
            || !y.is_finite()
            || x < self.x as f64
            || x >= (self.x + width) as f64
            || y < self.y as f64
            || y >= (self.y + self.row_count() * row_height) as f64
        {
            return None;
        }
        let row = ((y.floor() as usize - self.y) / row_height).min(self.row_count() - 1);
        Some(row)
    }

    /// Resolve an action row to the file or directory it targets.
    pub fn action_path(&self, row: usize) -> Option<PathBuf> {
        match (&self.target, row) {
            (DesktopFileMenuTarget::File(path), 0) => Some(path.clone()),
            (DesktopFileMenuTarget::File(path), 1) => Some(path.clone()),
            (DesktopFileMenuTarget::File(path), 2) => path.parent().map(Path::to_path_buf),
            (DesktopFileMenuTarget::File(path), 3) => Some(path.clone()),
            (DesktopFileMenuTarget::File(path), 4) => Some(path.clone()),
            (DesktopFileMenuTarget::Trash, _) => None,
            (DesktopFileMenuTarget::DesktopFolder(path), 0..=3) => Some(path.clone()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CachedPosition {
    path: PathBuf,
    slot: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PositionCache {
    version: u8,
    entries: Vec<CachedPosition>,
}

enum GridCommand {
    SavePositions(Vec<CachedPosition>),
    Rename {
        source: PathBuf,
        destination: PathBuf,
    },
    MoveToTrash(Vec<PathBuf>),
    CreateFile {
        path: PathBuf,
        slot: usize,
    },
    CreateFolder {
        path: PathBuf,
        slot: usize,
    },
    CreateSymlink {
        path: PathBuf,
        target: PathBuf,
        slot: usize,
    },
}

/// Main-thread state for the Desktop-file grid, fed by a non-blocking scanner.
pub struct DesktopFileGrid {
    /// Whether the full-output Desktop surface and scanner are enabled.
    pub enabled: bool,
    /// Currently visible files, ordered by saved cell index.
    pub items: Vec<DesktopFile>,
    /// Active press/drag, if any.
    pub pressed: Option<DesktopFileDrag>,
    /// Active empty-space selection gesture, if any.
    pub selection: Option<DesktopFileSelection>,
    /// Paths selected by the latest click or completed/active marquee gesture.
    pub selected_paths: HashSet<PathBuf>,
    /// Path and Wayland timestamp of the last click, used to recognize a double click.
    last_click: Option<(PathBuf, u32)>,
    /// Open Desktop-file context menu, if any.
    pub context_menu: Option<DesktopFileContextMenu>,
    /// Active rename editor, if the user selected Rename from the context menu.
    pub rename: Option<DesktopFileRename>,
    /// Active new-item input started from an empty-cell context menu.
    pub creation: Option<DesktopFileCreation>,
    /// Whether the Wayland keyboard currently focuses a Desktop-grid surface.
    pub keyboard_focused: bool,
    /// Configured number of columns and rows, shared with the pointer/render paths.
    pub grid_columns: usize,
    pub grid_rows: usize,
    /// Configured icon size in reference logical pixels.
    pub icon_size: u32,
    capacity: usize,
    /// Monotonically increasing render invalidation key.
    pub revision: u64,
    /// Decoded optional wallpaper sent with background scan results.
    pub wallpaper: Option<DesktopWallpaper>,
    snapshots: Receiver<GridSnapshot>,
    commands: Sender<GridCommand>,
}

impl DesktopFileGrid {
    /// Start a worker that scans `~/Desktop` and persists positions under the
    /// user's cache directory. All file and icon I/O stays off the Wayland thread.
    pub fn start(config: &DesktopConfig) -> Self {
        let config = config.clone().validate();
        let capacity = config.grid_capacity();
        let (snapshot_tx, snapshots) = mpsc::channel();
        let (commands, command_rx) = mpsc::channel();
        if config.enabled {
            thread::Builder::new()
                .name("dock-desktop-grid".to_string())
                .spawn(move || {
                    desktop_grid_worker(
                        snapshot_tx,
                        command_rx,
                        capacity,
                        config.show_trash,
                        config.wallpaper_path,
                    )
                })
                .expect("Failed to spawn Desktop grid scanner");
        }

        Self {
            enabled: config.enabled,
            items: Vec::new(),
            pressed: None,
            selection: None,
            selected_paths: HashSet::new(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: false,
            grid_columns: config.grid_columns,
            grid_rows: config.grid_rows,
            capacity,
            icon_size: config.icon_size,
            wallpaper: None,
            revision: 1,
            snapshots,
            commands,
        }
    }

    /// Apply the newest worker snapshot without blocking the event loop.
    pub fn poll_updates(&mut self) -> bool {
        let mut latest = None;
        while let Ok(snapshot) = self.snapshots.try_recv() {
            latest = Some(snapshot);
        }
        let Some(mut snapshot) = latest else {
            return false;
        };
        preserve_current_positions(&self.items, &mut snapshot.items, self.capacity);

        if self.items == snapshot.items && same_wallpaper(&self.wallpaper, &snapshot.wallpaper) {
            return false;
        }

        let pressed_path = self.pressed.as_ref().map(|press| press.path.clone());
        if let Some(pressed_path) = pressed_path {
            if let Some(item) = snapshot.items.iter().find(|item| item.path == pressed_path) {
                if let Some(press) = self.pressed.as_mut() {
                    press.source_slot = item.slot;
                }
            } else {
                self.pressed = None;
            }
        }
        self.items = snapshot.items;
        self.wallpaper = snapshot.wallpaper;
        self.selected_paths
            .retain(|path| self.items.iter().any(|item| item.path == *path));
        if self
            .last_click
            .as_ref()
            .is_some_and(|(path, _)| !self.items.iter().any(|item| item.path == *path))
        {
            self.last_click = None;
        }
        if self.context_menu.as_ref().is_some_and(|menu| {
            matches!(&menu.target, DesktopFileMenuTarget::File(path)
                if !self.items.iter().any(|item| item.path.as_path() == path.as_path()))
        }) {
            self.context_menu = None;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Expose the cell currently highlighted by an in-progress drag.
    pub fn drag_target(&self) -> Option<usize> {
        self.pressed
            .as_ref()
            .filter(|press| press.dragging)
            .and_then(|press| press.target_slot)
    }

    /// Reconcile the current positions and persist them on the worker thread.
    pub fn move_file(&mut self, source_slot: usize, target_slot: usize) -> bool {
        if target_slot >= self.capacity {
            return false;
        }
        if !move_slot(&mut self.items, source_slot, target_slot, self.capacity) {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        let entries = self
            .items
            .iter()
            .map(|item| CachedPosition {
                path: item.path.clone(),
                slot: item.slot,
            })
            .collect();
        let _ = self.commands.send(GridCommand::SavePositions(entries));
        true
    }

    /// Move the dragged item and its selected companions as a single group.
    pub fn move_files(
        &mut self,
        paths: &[PathBuf],
        anchor_path: &Path,
        target_slot: usize,
    ) -> bool {
        if target_slot >= self.capacity {
            return false;
        }
        if !move_paths(
            &mut self.items,
            paths,
            anchor_path,
            target_slot,
            self.grid_columns,
            self.grid_rows,
            self.capacity,
        ) {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        let entries = self
            .items
            .iter()
            .map(|item| CachedPosition {
                path: item.path.clone(),
                slot: item.slot,
            })
            .collect();
        let _ = self.commands.send(GridCommand::SavePositions(entries));
        true
    }

    /// Drop a dragged group onto a grid cell, moving it to Trash when the cell is the Trash item.
    pub fn drop_files(
        &mut self,
        paths: &[PathBuf],
        anchor_path: &Path,
        target_slot: usize,
    ) -> bool {
        if target_slot >= self.capacity {
            return false;
        }
        if let Some(paths) = trash_paths_for_drop(&self.items, paths, target_slot) {
            return !paths.is_empty()
                && self.commands.send(GridCommand::MoveToTrash(paths)).is_ok();
        }
        self.move_files(paths, anchor_path, target_slot)
    }
}

fn desktop_grid_worker(
    snapshot_tx: Sender<GridSnapshot>,
    command_rx: Receiver<GridCommand>,
    capacity: usize,
    show_trash: bool,
    wallpaper_path: Option<PathBuf>,
) {
    let desktop_dir = desktop_directory();
    let cache_path = dirs::cache_dir().map(|path| path.join("dock/desktop_grid_index.json"));
    let mut positions = cache_path
        .as_deref()
        .map(|path| load_positions(path, capacity))
        .unwrap_or_default();
    let wallpaper = wallpaper_path.as_deref().and_then(load_wallpaper);
    let mut last_snapshot: Option<GridSnapshot> = None;
    let mut icon_cache: HashMap<FileIconKind, Option<DesktopFileIcon>> = HashMap::new();

    loop {
        if let Some(desktop_dir) = desktop_dir.as_deref() {
            let saved_before = positions.clone();
            if let Some(items) = scan_desktop(
                desktop_dir,
                &mut positions,
                &mut icon_cache,
                capacity,
                show_trash,
            ) {
                if last_snapshot.as_ref().is_none_or(|last| {
                    last.items != items || !same_wallpaper(&last.wallpaper, &wallpaper)
                }) {
                    let snapshot = GridSnapshot {
                        items: items.clone(),
                        wallpaper: wallpaper.clone(),
                    };
                    if snapshot_tx.send(snapshot.clone()).is_err() {
                        return;
                    }
                    last_snapshot = Some(snapshot);
                }
                if positions != saved_before {
                    if let Some(path) = cache_path.as_deref() {
                        let _ = save_positions(path, &positions, capacity);
                    }
                }
            }
        }

        match command_rx.recv_timeout(SCAN_INTERVAL) {
            Ok(GridCommand::SavePositions(entries)) => {
                positions = positions_from_entries(entries, capacity);
                if let Some(path) = cache_path.as_deref() {
                    let _ = save_positions(path, &positions, capacity);
                }
                if let Some(snapshot) = last_snapshot.as_mut() {
                    for item in &mut snapshot.items {
                        if let Some(slot) = positions.get(&item.path) {
                            item.slot = *slot;
                        }
                    }
                    snapshot.items.sort_by_key(|item| item.slot);
                }
            }
            Ok(GridCommand::Rename {
                source,
                destination,
            }) => match rename_without_replacement(&source, &destination) {
                Ok(()) => {
                    if let Some(slot) = positions.remove(&source) {
                        positions.insert(destination, slot);
                    }
                    if let Some(path) = cache_path.as_deref() {
                        let _ = save_positions(path, &positions, capacity);
                    }
                }
                Err(error) => tracing::warn!(
                    path = %source.display(),
                    %error,
                    "Could not rename Desktop-grid item"
                ),
            },
            Ok(GridCommand::MoveToTrash(paths)) => {
                for path in paths {
                    if let Err(error) = move_to_trash(&path) {
                        tracing::warn!(
                            path = %path.display(),
                            %error,
                            "Could not move Desktop-grid item to Trash"
                        );
                    }
                }
            }
            Ok(GridCommand::CreateFile { path, slot }) => {
                if let Err(error) = create_empty_file(&path) {
                    tracing::warn!(path = %path.display(), %error, "Could not create Desktop-grid file");
                } else {
                    remember_created_position(&path, slot, &mut positions, capacity);
                    if let Some(cache_path) = cache_path.as_deref() {
                        let _ = save_positions(cache_path, &positions, capacity);
                    }
                }
            }
            Ok(GridCommand::CreateFolder { path, slot }) => {
                if let Err(error) = fs::create_dir(&path) {
                    tracing::warn!(path = %path.display(), %error, "Could not create Desktop-grid folder");
                } else {
                    remember_created_position(&path, slot, &mut positions, capacity);
                    if let Some(cache_path) = cache_path.as_deref() {
                        let _ = save_positions(cache_path, &positions, capacity);
                    }
                }
            }
            Ok(GridCommand::CreateSymlink { path, target, slot }) => {
                if let Err(error) = symlink(&target, &path) {
                    tracing::warn!(path = %path.display(), target = %target.display(), %error, "Could not create Desktop-grid symlink");
                } else {
                    remember_created_position(&path, slot, &mut positions, capacity);
                    if let Some(cache_path) = cache_path.as_deref() {
                        let _ = save_positions(cache_path, &positions, capacity);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn same_wallpaper(left: &Option<DesktopWallpaper>, right: &Option<DesktopWallpaper>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            left.width == right.width
                && left.height == right.height
                && Arc::ptr_eq(&left.rgba, &right.rgba)
        }
        (None, None) => true,
        _ => false,
    }
}

fn load_wallpaper(path: &Path) -> Option<DesktopWallpaper> {
    const MAX_WALLPAPER_PIXELS: u64 = 32_000_000;

    let (width, height) = match image::image_dimensions(path) {
        Ok(dimensions) => dimensions,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Could not inspect desktop wallpaper");
            return None;
        }
    };
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_WALLPAPER_PIXELS {
        tracing::warn!(path = %path.display(), width, height, "Desktop wallpaper dimensions exceed the supported limit");
        return None;
    }
    let image = match image::open(path) {
        Ok(image) => image.into_rgba8(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Could not decode desktop wallpaper");
            return None;
        }
    };

    Some(DesktopWallpaper {
        width: image.width(),
        height: image.height(),
        rgba: Arc::from(image.into_raw()),
    })
}

fn desktop_directory() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join("Desktop"))
}

fn remember_created_position(
    path: &Path,
    preferred_slot: usize,
    positions: &mut HashMap<PathBuf, usize>,
    capacity: usize,
) {
    let slot = if preferred_slot < capacity
        && !positions
            .iter()
            .any(|(existing, slot)| existing != path && *slot == preferred_slot)
    {
        Some(preferred_slot)
    } else {
        (0..capacity).find(|slot| !positions.values().any(|current| current == slot))
    };
    if let Some(slot) = slot {
        positions.insert(path.to_path_buf(), slot);
    }
}

fn scan_desktop(
    desktop_dir: &Path,
    positions: &mut HashMap<PathBuf, usize>,
    icon_cache: &mut HashMap<FileIconKind, Option<DesktopFileIcon>>,
    capacity: usize,
    show_trash: bool,
) -> Option<Vec<DesktopFile>> {
    let file_capacity = capacity.saturating_sub(usize::from(show_trash));
    let mut paths = fs::read_dir(desktop_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                return None;
            }
            let path = entry.path();
            let metadata = fs::metadata(&path).ok()?;
            (metadata.is_file() || metadata.is_dir()).then_some((path, name, metadata.is_dir()))
        })
        .collect::<Vec<_>>();
    paths.sort_by(|a, b| {
        a.1.to_string_lossy()
            .to_lowercase()
            .cmp(&b.1.to_string_lossy().to_lowercase())
    });
    paths.truncate(file_capacity);

    let path_set = paths
        .iter()
        .map(|(path, _, _)| path.clone())
        .collect::<HashSet<_>>();
    let trash_slot = show_trash.then(|| {
        positions
            .get(Path::new(TRASH_URI))
            .copied()
            .filter(|slot| *slot < capacity)
            .unwrap_or(file_capacity)
    });
    positions.retain(|path, slot| {
        if is_trash_path(path) {
            return trash_slot == Some(*slot);
        }
        path_set.contains(path) && *slot < capacity && trash_slot != Some(*slot)
    });

    let mut occupied = vec![false; capacity];
    if let Some(slot) = trash_slot {
        occupied[slot] = true;
    }
    let mut assigned = HashMap::with_capacity(paths.len());
    for (path, _, _) in &paths {
        if let Some(slot) = positions.get(path).copied() {
            if !occupied[slot] {
                occupied[slot] = true;
                assigned.insert(path.clone(), slot);
            }
        }
    }
    for (path, _, _) in &paths {
        if assigned.contains_key(path) {
            continue;
        }
        let Some(slot) = occupied.iter().position(|used| !used) else {
            break;
        };
        occupied[slot] = true;
        assigned.insert(path.clone(), slot);
    }
    if let Some(slot) = trash_slot {
        assigned.insert(PathBuf::from(TRASH_URI), slot);
    }
    *positions = assigned;

    let mut items: Vec<DesktopFile> = paths
        .into_iter()
        .filter_map(|(path, name, is_dir)| {
            let slot = *positions.get(&path)?;
            let kind = FileIconKind::from_path(&path, is_dir);
            let icon = icon_cache
                .entry(kind.clone())
                .or_insert_with(|| load_file_icon(&kind))
                .clone();
            Some(DesktopFile {
                display_name: name.to_string_lossy().into_owned(),
                path,
                slot,
                icon,
                fallback_color: kind.fallback_color(),
            })
        })
        .collect();

    if show_trash && file_capacity < capacity {
        let kind = FileIconKind::Trash;
        let icon = icon_cache
            .entry(kind.clone())
            .or_insert_with(|| load_file_icon(&kind))
            .clone();
        items.push(DesktopFile {
            path: PathBuf::from(TRASH_URI),
            display_name: "Trash".to_owned(),
            slot: trash_slot.unwrap_or(file_capacity),
            icon,
            fallback_color: kind.fallback_color(),
        });
    }

    Some(items)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum FileIconKind {
    Folder,
    Trash,
    Image,
    Audio,
    Video,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Text,
    Code,
    Font,
    Archive,
    Package,
    Executable,
    DiskImage,
    Torrent,
    Application,
    Desktop(String),
    Generic,
}

impl FileIconKind {
    fn from_path(path: &Path, is_dir: bool) -> Self {
        if is_dir {
            return Self::Folder;
        }
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if extension == "desktop" {
            return read_desktop_entry_icon(path)
                .map(Self::Desktop)
                .unwrap_or(Self::Application);
        }
        let extension_kind = Self::from_extension(&extension);
        let (content_type, _) = gio::content_type_guess(Some(path), None::<&[u8]>);
        match Self::from_mime_type(content_type.as_str()) {
            Some(Self::Text) if extension_kind == Self::Code => Self::Code,
            Some(kind) => kind,
            None => extension_kind,
        }
    }

    fn from_mime_type(mime_type: &str) -> Option<Self> {
        let mime_type = mime_type.to_ascii_lowercase();
        if mime_type.starts_with("image/") {
            return Some(Self::Image);
        }
        if mime_type.starts_with("audio/") {
            return Some(Self::Audio);
        }
        if mime_type.starts_with("video/") {
            return Some(Self::Video);
        }

        Some(match mime_type.as_str() {
            "application/pdf" | "application/x-pdf" => Self::Pdf,
            "application/msword"
            | "application/rtf"
            | "application/vnd.oasis.opendocument.text"
            | "application/vnd.oasis.opendocument.text-template"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.template"
            | "application/x-abiword" => Self::Document,
            "application/vnd.ms-excel"
            | "application/vnd.oasis.opendocument.spreadsheet"
            | "application/vnd.oasis.opendocument.spreadsheet-template"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.template"
            | "text/csv" => Self::Spreadsheet,
            "application/vnd.ms-powerpoint"
            | "application/vnd.oasis.opendocument.presentation"
            | "application/vnd.oasis.opendocument.presentation-template"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.openxmlformats-officedocument.presentationml.slideshow"
            | "application/vnd.openxmlformats-officedocument.presentationml.template" => {
                Self::Presentation
            }
            "text/html"
            | "text/css"
            | "text/javascript"
            | "application/javascript"
            | "application/x-shellscript"
            | "text/x-script" => Self::Code,
            "font/otf"
            | "font/ttf"
            | "font/woff"
            | "font/woff2"
            | "application/x-font-otf"
            | "application/x-font-ttf"
            | "application/font-sfnt" => Self::Font,
            "application/zip"
            | "application/x-7z-compressed"
            | "application/x-bzip"
            | "application/x-bzip2"
            | "application/x-compressed-tar"
            | "application/x-gzip"
            | "application/x-rar"
            | "application/x-tar"
            | "application/x-xz"
            | "application/zstd" => Self::Archive,
            "application/vnd.debian.binary-package"
            | "application/x-arch-package"
            | "application/x-rpm" => Self::Package,
            "application/x-executable"
            | "application/x-pie-executable"
            | "application/x-sharedlib"
            | "application/x-ms-dos-executable" => Self::Executable,
            "application/x-cd-image"
            | "application/x-iso9660-image"
            | "application/x-raw-disk-image" => Self::DiskImage,
            "application/x-bittorrent" => Self::Torrent,
            "application/x-desktop" => Self::Application,
            "application/json" | "application/xml" | "application/yaml" | "text/markdown"
            | "text/plain" | "text/xml" => Self::Text,
            _ if mime_type.starts_with("text/x-") => Self::Code,
            _ => return None,
        })
    }

    fn from_extension(extension: &str) -> Self {
        match extension {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" => Self::Image,
            "mp3" | "flac" | "ogg" | "wav" | "m4a" | "opus" => Self::Audio,
            "mp4" | "mkv" | "webm" | "mov" | "avi" => Self::Video,
            "pdf" => Self::Pdf,
            "doc" | "docx" | "odt" | "rtf" => Self::Document,
            "xls" | "xlsx" | "ods" | "csv" => Self::Spreadsheet,
            "ppt" | "pptx" | "odp" => Self::Presentation,
            "txt" | "md" | "rst" | "log" | "json" | "xml" | "yaml" | "yml" => Self::Text,
            "html" | "htm" | "css" | "js" | "ts" | "jsx" | "tsx" | "rs" | "c" | "h" | "cc"
            | "cpp" | "hpp" | "java" | "go" | "py" | "rb" | "php" | "sh" | "lua" | "pl" => {
                Self::Code
            }
            "ttf" | "otf" | "woff" | "woff2" => Self::Font,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => Self::Archive,
            "deb" | "rpm" | "pkg" => Self::Package,
            "appimage" | "run" | "bin" => Self::Executable,
            "iso" | "img" | "qcow2" | "vdi" | "vmdk" => Self::DiskImage,
            "torrent" => Self::Torrent,
            "app" => Self::Application,
            _ => Self::Generic,
        }
    }

    fn bundled_icon_filename(&self) -> Option<&'static str> {
        match self {
            Self::Folder => Some("folder-yellow.svg"),
            Self::Trash => Some("user-trash.svg"),
            Self::Image => Some("mimetypes/image-x-generic.svg"),
            Self::Audio => Some("mimetypes/audio-x-generic.svg"),
            Self::Video => Some("mimetypes/video-x-generic.svg"),
            Self::Pdf => Some("mimetypes/application-pdf.svg"),
            Self::Document => Some("mimetypes/application-msword.svg"),
            Self::Spreadsheet => Some("mimetypes/application-vnd.ms-excel.svg"),
            Self::Presentation => Some("mimetypes/application-vnd.ms-powerpoint.svg"),
            Self::Text => Some("mimetypes/text-x-generic.svg"),
            Self::Code => Some("mimetypes/text-x-script.svg"),
            Self::Font => Some("mimetypes/font-x-generic.svg"),
            Self::Archive | Self::Package => Some("mimetypes/application-x-archive.svg"),
            Self::Executable | Self::Application | Self::Desktop(_) => {
                Some("mimetypes/application-x-executable.svg")
            }
            Self::DiskImage => Some("mimetypes/application-x-cd-image.svg"),
            Self::Torrent => Some("mimetypes/application-x-bittorrent.svg"),
            Self::Generic => Some("mimetypes/application-x-generic.svg"),
        }
    }

    fn icon_names(&self) -> &'static [&'static str] {
        match self {
            Self::Folder => &["folder-yellow", "folder", "inode-directory"],
            Self::Trash => &["user-trash"],
            Self::Image => &["image-x-generic", "image"],
            Self::Audio => &["audio-x-generic", "audio"],
            Self::Video => &["video-x-generic", "video"],
            Self::Pdf => &["application-pdf", "pdf"],
            Self::Document => &[
                "x-office-document",
                "application-vnd.oasis.opendocument.text",
            ],
            Self::Spreadsheet => &["x-office-spreadsheet", "application-vnd.ms-excel"],
            Self::Presentation => &["x-office-presentation", "application-vnd.ms-powerpoint"],
            Self::Text => &["text-x-generic", "text"],
            Self::Code => &[
                "text-x-script",
                "application-x-source-code",
                "text-x-generic",
            ],
            Self::Font => &["font-x-generic", "font"],
            Self::Archive => &["package-x-generic", "application-x-archive"],
            Self::Package => &["package-x-generic", "application-x-package"],
            Self::Executable => &[
                "application-x-executable",
                "application-x-executable-script",
            ],
            Self::DiskImage => &["drive-harddisk", "application-x-cd-image"],
            Self::Torrent => &["application-x-bittorrent", "application-x-torrent"],
            Self::Application | Self::Desktop(_) => &[
                "application-x-desktop",
                "application-x-executable",
                "application-x-generic",
            ],
            Self::Generic => &["application-x-generic", "unknown"],
        }
    }

    fn fallback_color(&self) -> (u8, u8, u8) {
        match self {
            Self::Folder => (230, 184, 70),
            Self::Trash => (145, 155, 168),
            Self::Image => (91, 177, 139),
            Self::Audio => (155, 112, 203),
            Self::Video => (203, 91, 91),
            Self::Pdf => (190, 75, 75),
            Self::Document | Self::Spreadsheet | Self::Presentation => (100, 154, 207),
            Self::Text => (100, 154, 207),
            Self::Code => (104, 139, 184),
            Self::Font => (150, 117, 177),
            Self::Archive => (175, 139, 90),
            Self::Package
            | Self::Executable
            | Self::DiskImage
            | Self::Torrent
            | Self::Application
            | Self::Desktop(_) => (145, 145, 185),
            Self::Generic => (145, 155, 168),
        }
    }
}

fn read_desktop_entry_icon(path: &Path) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    parse_desktop_entry_icon(&contents)
}

fn parse_desktop_entry_icon(contents: &str) -> Option<String> {
    let mut in_desktop_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = &line[1..line.len() - 1] == "Desktop Entry";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "Icon" {
                let icon = value.trim();
                if !icon.is_empty() {
                    return Some(icon.to_string());
                }
            }
        }
    }
    None
}

fn load_file_icon(kind: &FileIconKind) -> Option<DesktopFileIcon> {
    if let FileIconKind::Desktop(icon_name) = kind {
        if let Some(icon) = load_icon_by_name(icon_name) {
            return Some(icon);
        }
    }
    if let Some(filename) = kind.bundled_icon_filename() {
        if let Some(icon) = load_bundled_desktop_icon(filename) {
            return Some(icon);
        }
    }
    kind.icon_names()
        .iter()
        .find_map(|name| load_icon_by_name(name))
}

fn load_bundled_desktop_icon(filename: &str) -> Option<DesktopFileIcon> {
    let path = crate::find_dock_data_file(Path::new("svg/desktop").join(filename))?;
    let (size, _, rgba) = crate::terminal_graphics::load_image_raw_rgba(&path, ICON_SIZE)?;
    Some(DesktopFileIcon {
        rgba: Arc::from(rgba),
        size,
    })
}

fn load_icon_by_name(name: &str) -> Option<DesktopFileIcon> {
    let icon_path = Path::new(name);
    let path = if icon_path.is_absolute() && icon_path.is_file() {
        icon_path.to_path_buf()
    } else {
        crate::resolvers::get_icon_path(name)?
    };
    let (size, _, rgba) = crate::terminal_graphics::load_image_raw_rgba(&path, ICON_SIZE)?;
    Some(DesktopFileIcon {
        rgba: Arc::from(rgba),
        size,
    })
}

fn preserve_current_positions(current: &[DesktopFile], next: &mut [DesktopFile], capacity: usize) {
    let current_slots = current
        .iter()
        .map(|item| (item.path.as_path(), item.slot))
        .collect::<HashMap<_, _>>();
    let mut used = vec![false; capacity];
    let mut assigned_paths = HashSet::with_capacity(next.len());

    for item in next.iter_mut().filter(|item| is_trash_path(&item.path)) {
        if let Some(slot) = current_slots
            .get(item.path.as_path())
            .copied()
            .filter(|slot| *slot < capacity && !used[*slot])
        {
            item.slot = slot;
            used[slot] = true;
        } else if item.slot < capacity && !used[item.slot] {
            used[item.slot] = true;
        }
        assigned_paths.insert(item.path.clone());
    }

    for item in next.iter_mut() {
        if is_trash_path(&item.path) {
            continue;
        }
        if let Some(slot) = current_slots
            .get(item.path.as_path())
            .copied()
            .filter(|slot| *slot < capacity)
        {
            if !used[slot] {
                item.slot = slot;
                used[slot] = true;
                assigned_paths.insert(item.path.clone());
            }
        }
    }
    for item in next.iter_mut() {
        if is_trash_path(&item.path) {
            continue;
        }
        if assigned_paths.contains(&item.path) {
            continue;
        }
        if item.slot < capacity && !used[item.slot] {
            used[item.slot] = true;
            assigned_paths.insert(item.path.clone());
            continue;
        }
        if let Some(slot) = used.iter().position(|occupied| !occupied) {
            item.slot = slot;
            used[slot] = true;
            assigned_paths.insert(item.path.clone());
        }
    }
    next.sort_by_key(|item| item.slot);
}

fn positions_from_entries(
    entries: Vec<CachedPosition>,
    capacity: usize,
) -> HashMap<PathBuf, usize> {
    let mut positions = HashMap::new();
    let mut used = vec![false; capacity];
    for entry in entries {
        if !positions.contains_key(&entry.path) && entry.slot < capacity && !used[entry.slot] {
            used[entry.slot] = true;
            positions.insert(entry.path, entry.slot);
        }
    }
    positions
}

fn load_positions(path: &Path, capacity: usize) -> HashMap<PathBuf, usize> {
    let Ok(data) = fs::read(path) else {
        return HashMap::new();
    };
    let Ok(cache) = serde_json::from_slice::<PositionCache>(&data) else {
        return HashMap::new();
    };
    if cache.version != 1 {
        return HashMap::new();
    }
    positions_from_entries(cache.entries, capacity)
}

fn save_positions(
    path: &Path,
    positions: &HashMap<PathBuf, usize>,
    capacity: usize,
) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let mut entries = positions
        .iter()
        .filter(|(_, slot)| **slot < capacity)
        .map(|(path, slot)| CachedPosition {
            path: path.clone(),
            slot: *slot,
        })
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.slot);
    let data = serde_json::to_vec(&PositionCache {
        version: 1,
        entries,
    })?;
    let temp_path = path.with_extension("json.tmp");
    fs::write(&temp_path, data)?;
    fs::rename(temp_path, path)
}

fn move_paths(
    items: &mut [DesktopFile],
    paths: &[PathBuf],
    anchor_path: &Path,
    target_slot: usize,
    grid_columns: usize,
    grid_rows: usize,
    capacity: usize,
) -> bool {
    let grid_capacity = grid_columns.saturating_mul(grid_rows);
    if target_slot >= capacity
        || capacity > grid_capacity
        || !paths.iter().any(|path| path == anchor_path)
    {
        return false;
    }

    let Some(anchor_slot) = items
        .iter()
        .find(|item| item.path == anchor_path)
        .map(|item| item.slot)
    else {
        return false;
    };
    if anchor_slot >= capacity {
        return false;
    }

    let selected_paths: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let mut selected: Vec<(usize, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| selected_paths.contains(item.path.as_path()))
        .map(|(index, item)| (index, item.slot))
        .collect();
    if selected.is_empty() {
        return false;
    }
    selected.sort_by_key(|(_, slot)| *slot);

    let delta_column =
        target_slot as isize % grid_columns as isize - anchor_slot as isize % grid_columns as isize;
    let delta_row =
        target_slot as isize / grid_columns as isize - anchor_slot as isize / grid_columns as isize;
    let mut destinations = Vec::with_capacity(selected.len());
    for (index, source) in &selected {
        let source_column = *source % grid_columns;
        let source_row = *source / grid_columns;
        let destination_column = source_column as isize + delta_column;
        let destination_row = source_row as isize + delta_row;
        if !(0..grid_columns as isize).contains(&destination_column)
            || !(0..grid_rows as isize).contains(&destination_row)
        {
            return false;
        }
        destinations.push((
            *index,
            destination_row as usize * grid_columns + destination_column as usize,
        ));
        if destinations
            .last()
            .is_some_and(|(_, destination)| *destination >= capacity)
        {
            return false;
        }
    }
    if destinations
        .iter()
        .all(|(index, destination)| items[*index].slot == *destination)
    {
        return false;
    }

    let selected_indices: HashSet<usize> = selected.iter().map(|(index, _)| *index).collect();
    let destination_slots: HashSet<usize> = destinations
        .iter()
        .map(|(_, destination)| *destination)
        .collect();
    let mut displaced: Vec<(usize, usize)> = items
        .iter()
        .enumerate()
        .filter(|(index, item)| {
            !selected_indices.contains(index) && destination_slots.contains(&item.slot)
        })
        .map(|(index, item)| (index, item.slot))
        .collect();
    displaced.sort_by_key(|(_, slot)| *slot);

    let mut vacated_slots: Vec<usize> = selected
        .iter()
        .map(|(_, slot)| *slot)
        .filter(|slot| !destination_slots.contains(slot))
        .collect();
    vacated_slots.sort_unstable();
    if displaced.len() > vacated_slots.len() {
        return false;
    }

    for (index, destination) in destinations {
        items[index].slot = destination;
    }
    for ((index, _), destination) in displaced.into_iter().zip(vacated_slots) {
        items[index].slot = destination;
    }
    items.sort_by_key(|item| item.slot);
    true
}

fn drag_paths_for_selection(selected_paths: &HashSet<PathBuf>, anchor_path: &Path) -> Vec<PathBuf> {
    if selected_paths.contains(anchor_path) {
        selected_paths.iter().cloned().collect()
    } else {
        vec![anchor_path.to_path_buf()]
    }
}

fn is_trash_path(path: &Path) -> bool {
    path == Path::new(TRASH_URI)
}

fn move_slot(
    items: &mut [DesktopFile],
    source_slot: usize,
    target_slot: usize,
    capacity: usize,
) -> bool {
    if source_slot >= capacity || target_slot >= capacity || source_slot == target_slot {
        return false;
    }
    let Some(source_index) = items.iter().position(|item| item.slot == source_slot) else {
        return false;
    };
    let target_index = items.iter().position(|item| item.slot == target_slot);
    items[source_index].slot = target_slot;
    if let Some(target_index) = target_index {
        items[target_index].slot = source_slot;
    }
    items.sort_by_key(|item| item.slot);
    true
}

/// Map surface-local logical coordinates to a row-major grid cell.
pub fn slot_at(x: f64, y: f64) -> Option<usize> {
    slot_at_dimensions(x, y, GRID_WIDTH, GRID_HEIGHT)
}

/// Map surface-local coordinates to a cell in a fitted grid.
pub fn slot_at_dimensions(x: f64, y: f64, width: u32, height: u32) -> Option<usize> {
    slot_at_grid_dimensions(x, y, width, height, GRID_COLUMNS, GRID_ROWS)
}

/// Map surface-local coordinates to a cell in a fitted, configurable grid.
pub fn slot_at_grid_dimensions(
    x: f64,
    y: f64,
    width: u32,
    height: u32,
    grid_columns: usize,
    grid_rows: usize,
) -> Option<usize> {
    if !x.is_finite()
        || !y.is_finite()
        || x < 0.0
        || y < 0.0
        || width == 0
        || height == 0
        || grid_columns == 0
        || grid_rows == 0
        || x >= width as f64
        || y >= height as f64
    {
        return None;
    }
    let column = (x * grid_columns as f64 / width as f64).floor() as usize;
    let row = (((y.floor() as usize + 1) * grid_rows - 1) / height as usize).min(grid_rows - 1);
    let column = column.min(grid_columns - 1);
    Some(row * grid_columns + column)
}

fn update_drag_position(
    press: &mut DesktopFileDrag,
    x: f64,
    y: f64,
    grid_width: u32,
    grid_height: u32,
    grid_columns: usize,
    grid_rows: usize,
) -> bool {
    let dx = x - press.start_x;
    let dy = y - press.start_y;
    let was_dragging = press.dragging;
    let old_target = press.target_slot;
    let old_cursor = (press.cursor_x, press.cursor_y);
    press.cursor_x = x;
    press.cursor_y = y;
    if !press.dragging && dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED {
        press.dragging = true;
    }
    if press.dragging {
        press.target_slot =
            slot_at_grid_dimensions(x, y, grid_width, grid_height, grid_columns, grid_rows);
    }
    was_dragging != press.dragging
        || old_target != press.target_slot
        || (press.dragging && old_cursor != (x, y))
}

fn selection_bounds(selection: &DesktopFileSelection) -> Option<(f64, f64, f64, f64)> {
    if !selection.start_x.is_finite()
        || !selection.start_y.is_finite()
        || !selection.cursor_x.is_finite()
        || !selection.cursor_y.is_finite()
    {
        return None;
    }
    Some((
        selection.start_x.min(selection.cursor_x),
        selection.start_y.min(selection.cursor_y),
        selection.start_x.max(selection.cursor_x),
        selection.start_y.max(selection.cursor_y),
    ))
}

fn update_selection_position(selection: &mut DesktopFileSelection, x: f64, y: f64) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let was_dragging = selection.dragging;
    let old_cursor = (selection.cursor_x, selection.cursor_y);
    selection.cursor_x = x;
    selection.cursor_y = y;
    let dx = x - selection.start_x;
    let dy = y - selection.start_y;
    if !selection.dragging && dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED {
        selection.dragging = true;
    }
    was_dragging != selection.dragging
        || (selection.dragging && old_cursor != (selection.cursor_x, selection.cursor_y))
}

#[cfg(test)]
fn selected_paths_in_rect(
    items: &[DesktopFile],
    selection: &DesktopFileSelection,
    grid_width: u32,
    grid_height: u32,
) -> HashSet<PathBuf> {
    selected_paths_in_rect_with_grid(
        items,
        selection,
        grid_width,
        grid_height,
        GRID_COLUMNS,
        GRID_ROWS,
    )
}

fn selected_paths_in_rect_with_grid(
    items: &[DesktopFile],
    selection: &DesktopFileSelection,
    grid_width: u32,
    grid_height: u32,
    grid_columns: usize,
    grid_rows: usize,
) -> HashSet<PathBuf> {
    let Some((left, top, right, bottom)) = selection_bounds(selection) else {
        return HashSet::new();
    };
    if !selection.dragging || right <= left || bottom <= top || grid_width == 0 || grid_height == 0
    {
        return HashSet::new();
    }

    items
        .iter()
        .filter(|item| {
            if item.slot >= grid_columns.saturating_mul(grid_rows) {
                return false;
            }
            let column = item.slot % grid_columns;
            let row = item.slot / grid_columns;
            let center_x = (column as f64 + 0.5) * grid_width as f64 / grid_columns as f64;
            let center_y = (row as f64 + 0.5) * grid_height as f64 / grid_rows as f64;
            center_x >= left && center_x <= right && center_y >= top && center_y <= bottom
        })
        .map(|item| item.path.clone())
        .collect()
}

#[cfg(test)]
fn clicked_file_path(
    items: &[DesktopFile],
    press: &DesktopFileDrag,
    x: f64,
    y: f64,
    grid_width: u32,
    grid_height: u32,
) -> Option<PathBuf> {
    clicked_file_path_with_grid(
        items,
        press,
        x,
        y,
        GridGeometry {
            width: grid_width,
            height: grid_height,
            columns: GRID_COLUMNS,
            rows: GRID_ROWS,
        },
    )
}

fn clicked_file_path_with_grid(
    items: &[DesktopFile],
    press: &DesktopFileDrag,
    x: f64,
    y: f64,
    geometry: GridGeometry,
) -> Option<PathBuf> {
    let dx = x - press.start_x;
    let dy = y - press.start_y;
    if press.dragging || dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED {
        return None;
    }
    let slot = slot_at_grid_dimensions(
        x,
        y,
        geometry.width,
        geometry.height,
        geometry.columns,
        geometry.rows,
    )?;
    items
        .iter()
        .find(|file| file.slot == slot && file.path == press.path)
        .map(|file| file.path.clone())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileClickAction {
    Select,
    Open,
}

fn record_file_click(
    last_click: &mut Option<(PathBuf, u32)>,
    selected_paths: &mut HashSet<PathBuf>,
    path: &Path,
    time_ms: u32,
) -> FileClickAction {
    let is_double_click = last_click
        .as_ref()
        .is_some_and(|(previous_path, previous_time)| {
            previous_path == path
                && time_ms.wrapping_sub(*previous_time) <= DOUBLE_CLICK_INTERVAL_MS
        });

    selected_paths.clear();
    selected_paths.insert(path.to_path_buf());

    if is_double_click {
        *last_click = None;
        FileClickAction::Open
    } else {
        *last_click = Some((path.to_path_buf(), time_ms));
        FileClickAction::Select
    }
}

fn open_with_default_handler(state: &mut crate::state::AppState, path: &Path) {
    if is_trash_path(path) {
        state.launch_uri(TRASH_URI);
    } else {
        state.launch_file_path(path);
    }
}

fn open_with_application_chooser(path: &Path) {
    let path = path.to_path_buf();
    let log_path = path.clone();
    let thread = thread::Builder::new()
        .name("desktop-file-open-with".to_string())
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
                .and_then(|runtime| {
                    runtime
                        .block_on(request_open_with(&path))
                        .map_err(|error| error.to_string())
                });
            if let Err(error) = result {
                tracing::warn!(path = %path.display(), %error, "Could not open Desktop-grid application chooser");
            }
        });

    if let Err(error) = thread {
        tracing::warn!(path = %log_path.display(), %error, "Could not start Desktop-grid application chooser");
    }
}

async fn request_open_with(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let file = std::fs::File::open(path)?;
    let owned_fd: std::os::fd::OwnedFd = file.into();
    let fd = zbus::OwnedFd::from(owned_fd);
    let connection = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.OpenURI",
    )
    .await?;
    let options = HashMap::from([("ask".to_string(), zbus::Variant::Bool(true))]);

    proxy.call_method("OpenFile", &("", fd, options)).await?;
    Ok(())
}

fn rename_destination_path(source: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > MAX_FILE_NAME_BYTES
        || name.contains('/')
        || name.contains('\0')
    {
        return None;
    }
    let destination = source.parent()?.join(name);
    (destination != source).then_some(destination)
}

fn rename_without_replacement(source: &Path, destination: &Path) -> io::Result<()> {
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

    // SAFETY: Both strings are NUL-terminated paths that remain alive for the
    // call; AT_FDCWD resolves them from the process working directory, and the
    // NOREPLACE flag prevents replacing an existing destination.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn trash_paths_for_selection(
    items: &[DesktopFile],
    selected_paths: &HashSet<PathBuf>,
    target_path: &Path,
) -> Vec<PathBuf> {
    if selected_paths.contains(target_path) {
        items
            .iter()
            .filter(|item| !is_trash_path(&item.path) && selected_paths.contains(&item.path))
            .map(|item| item.path.clone())
            .collect()
    } else {
        items
            .iter()
            .find(|item| item.path == target_path && !is_trash_path(&item.path))
            .map(|item| vec![item.path.clone()])
            .unwrap_or_default()
    }
}

fn trash_paths_for_drop(
    items: &[DesktopFile],
    dragged_paths: &[PathBuf],
    target_slot: usize,
) -> Option<Vec<PathBuf>> {
    if !items
        .iter()
        .any(|item| item.slot == target_slot && is_trash_path(&item.path))
    {
        return None;
    }

    let dragged_paths: HashSet<&Path> = dragged_paths.iter().map(PathBuf::as_path).collect();
    Some(
        items
            .iter()
            .filter(|item| {
                !is_trash_path(&item.path) && dragged_paths.contains(item.path.as_path())
            })
            .map(|item| item.path.clone())
            .collect(),
    )
}

fn move_to_trash(path: &Path) -> io::Result<()> {
    let status = Command::new("gio")
        .arg("trash")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("gio exited with status {status}")))
    }
}

fn creation_destination_path(directory: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > MAX_FILE_NAME_BYTES
        || name.contains('/')
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some(directory.join(name))
}

fn symlink_creation_paths(directory: &Path, target: &Path) -> Option<(PathBuf, PathBuf)> {
    let target_bytes = target.as_os_str().as_bytes();
    if target_bytes.is_empty()
        || target_bytes.len() > MAX_SYMLINK_TARGET_BYTES
        || target_bytes.iter().any(u8::is_ascii_control)
    {
        return None;
    }
    let link_name = target.file_name()?;
    let link_name_bytes = link_name.as_bytes();
    if link_name_bytes.is_empty()
        || link_name_bytes.len() > MAX_FILE_NAME_BYTES
        || link_name_bytes == b"."
        || link_name_bytes == b".."
        || link_name_bytes.iter().any(u8::is_ascii_control)
    {
        return None;
    }
    Some((target.to_path_buf(), directory.join(link_name)))
}

fn symlink_command_for_target(directory: &Path, target: &Path, slot: usize) -> Option<GridCommand> {
    let (target, path) = symlink_creation_paths(directory, target)?;
    Some(GridCommand::CreateSymlink { path, target, slot })
}

fn selected_path_from_zenity(stdout: &[u8]) -> Option<PathBuf> {
    let stdout = stdout.strip_suffix(b"\n").unwrap_or(stdout);
    let stdout = stdout.strip_suffix(b"\r").unwrap_or(stdout);
    (!stdout.is_empty()).then(|| PathBuf::from(OsString::from_vec(stdout.to_vec())))
}

fn choose_symlink_target() -> Result<Option<PathBuf>, String> {
    let output = Command::new("zenity")
        .args(["--file-selection", "--title=Choose desktop symlink target"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Could not start zenity: {error}"))?;
    if !output.status.success() {
        return if output.status.code() == Some(1) {
            Ok(None)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim();
            Err(if message.is_empty() {
                format!("zenity exited with status {}", output.status)
            } else {
                message.to_owned()
            })
        };
    }
    Ok(selected_path_from_zenity(&output.stdout))
}

fn start_symlink_target_picker(commands: Sender<GridCommand>, directory: PathBuf, slot: usize) {
    let spawn_result = thread::Builder::new()
        .name("dock-symlink-target-picker".to_owned())
        .spawn(move || match choose_symlink_target() {
            Ok(Some(target)) => {
                let Some(command) = symlink_command_for_target(&directory, &target, slot) else {
                    tracing::warn!(target = %target.display(), "Could not use selected Desktop symlink target");
                    return;
                };
                if commands.send(command).is_err() {
                    tracing::debug!("Desktop grid stopped before symlink creation could be queued");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "Could not choose Desktop symlink target"),
        });
    if let Err(error) = spawn_result {
        tracing::warn!(%error, "Could not start Desktop symlink target picker");
    }
}

fn create_empty_file(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(drop)
}

fn append_creation_input(creation: &mut DesktopFileCreation, text: &str) -> bool {
    if text.is_empty()
        || text
            .chars()
            .any(|character| character.is_control() || character == '/')
    {
        return false;
    }
    if creation.value.len().saturating_add(text.len()) > MAX_FILE_NAME_BYTES {
        return false;
    }
    creation.value.push_str(text);
    creation.error = None;
    true
}

fn delete_creation_character(creation: &mut DesktopFileCreation) -> bool {
    if creation.value.pop().is_some() {
        creation.error = None;
        true
    } else {
        false
    }
}

fn append_rename_input(rename: &mut DesktopFileRename, text: &str) -> bool {
    if text.is_empty()
        || text
            .chars()
            .any(|character| character == '/' || character.is_control())
    {
        return false;
    }
    let base_len = if rename.replace_on_input {
        0
    } else {
        rename.name.len()
    };
    if base_len.saturating_add(text.len()) > MAX_FILE_NAME_BYTES {
        return false;
    }
    if rename.replace_on_input {
        rename.name.clear();
        rename.replace_on_input = false;
    }
    rename.name.push_str(text);
    rename.error = None;
    true
}

fn delete_rename_character(rename: &mut DesktopFileRename) -> bool {
    if rename.replace_on_input {
        rename.name.clear();
        rename.replace_on_input = false;
        rename.error = None;
        return true;
    }
    if rename.name.pop().is_some() {
        rename.error = None;
        return true;
    }
    false
}

fn set_screen_grid_keyboard_interactivity(
    state: &mut crate::state::AppState,
    target: Option<&WlSurface>,
    interactivity: KeyboardInteractivity,
) {
    for dock in &mut state.docks {
        let Some(grid) = dock.screen_grid_surface.as_mut() else {
            continue;
        };
        if target.is_none_or(|target| grid.surface.wl_surface() == target) {
            grid.surface.set_keyboard_interactivity(interactivity);
            grid.surface.wl_surface().commit();
        }
    }
}

fn finish_text_entry(state: &mut crate::state::AppState) {
    state.desktop_file_grid.rename = None;
    state.desktop_file_grid.creation = None;
    state.desktop_file_grid.keyboard_focused = false;
    set_screen_grid_keyboard_interactivity(state, None, KeyboardInteractivity::None);
    state.desktop_file_grid.revision = state.desktop_file_grid.revision.wrapping_add(1);
    state.needs_redraw = true;
}

fn begin_rename(grid: &mut DesktopFileGrid, path: PathBuf) {
    grid.creation = None;
    grid.rename = Some(DesktopFileRename::new(path));
}

fn begin_creation(
    grid: &mut DesktopFileGrid,
    directory: PathBuf,
    kind: DesktopFileCreationKind,
    slot: usize,
) {
    grid.rename = None;
    grid.creation = Some(DesktopFileCreation::new(directory, kind, slot));
}

/// Update rename-mode keyboard focus when Wayland focus enters or leaves a surface.
pub fn handle_keyboard_focus(
    state: &mut crate::state::AppState,
    surface: &WlSurface,
    focused: bool,
) {
    let is_grid_surface = super::screen_grid::is_screen_grid_surface(state, surface);
    state.desktop_file_grid.keyboard_focused = focused && is_grid_surface;
    let has_text_entry =
        state.desktop_file_grid.rename.is_some() || state.desktop_file_grid.creation.is_some();
    if has_text_entry && ((!focused && is_grid_surface) || (focused && !is_grid_surface)) {
        finish_text_entry(state);
    }
}

fn submit_creation(state: &mut crate::state::AppState) {
    let Some(creation) = state.desktop_file_grid.creation.as_ref() else {
        return;
    };
    let (command, error) = match creation.kind {
        DesktopFileCreationKind::File => {
            creation_destination_path(&creation.directory, &creation.value)
                .map(|path| GridCommand::CreateFile {
                    path,
                    slot: creation.slot,
                })
                .map_or((None, Some("INVALID NAME")), |command| {
                    (Some(command), None)
                })
        }
        DesktopFileCreationKind::Folder => {
            creation_destination_path(&creation.directory, &creation.value)
                .map(|path| GridCommand::CreateFolder {
                    path,
                    slot: creation.slot,
                })
                .map_or((None, Some("INVALID NAME")), |command| {
                    (Some(command), None)
                })
        }
    };

    if let Some(command) = command {
        let _ = state.desktop_file_grid.commands.send(command);
        finish_text_entry(state);
    } else if let Some(creation) = state.desktop_file_grid.creation.as_mut() {
        creation.error = error;
        state.desktop_file_grid.revision = state.desktop_file_grid.revision.wrapping_add(1);
        state.needs_redraw = true;
    }
}

/// Apply a keyboard event to an active Desktop-grid text-entry mode.
pub fn handle_keyboard_event(state: &mut crate::state::AppState, event: &KeyEvent) {
    if !state.desktop_file_grid.keyboard_focused
        || (state.desktop_file_grid.rename.is_none() && state.desktop_file_grid.creation.is_none())
    {
        return;
    }

    if event.keysym == Keysym::Escape {
        finish_text_entry(state);
        return;
    }
    if event.keysym == Keysym::Return {
        if let Some(rename) = state.desktop_file_grid.rename.as_ref() {
            if rename.replace_on_input
                || rename.path.file_name().and_then(|name| name.to_str())
                    == Some(rename.name.as_str())
            {
                finish_text_entry(state);
                return;
            }
            let destination = rename_destination_path(&rename.path, &rename.name);
            if let Some(destination) = destination {
                let _ = state.desktop_file_grid.commands.send(GridCommand::Rename {
                    source: rename.path.clone(),
                    destination,
                });
                finish_text_entry(state);
            } else if let Some(rename) = state.desktop_file_grid.rename.as_mut() {
                rename.error = Some("INVALID NAME");
                state.desktop_file_grid.revision = state.desktop_file_grid.revision.wrapping_add(1);
                state.needs_redraw = true;
            }
        } else {
            submit_creation(state);
        }
        return;
    }

    let changed = if let Some(rename) = state.desktop_file_grid.rename.as_mut() {
        if event.keysym == Keysym::BackSpace {
            delete_rename_character(rename)
        } else {
            event
                .utf8
                .as_deref()
                .is_some_and(|text| append_rename_input(rename, text))
        }
    } else if let Some(creation) = state.desktop_file_grid.creation.as_mut() {
        if event.keysym == Keysym::BackSpace {
            delete_creation_character(creation)
        } else {
            event
                .utf8
                .as_deref()
                .is_some_and(|text| append_creation_input(creation, text))
        }
    } else {
        false
    };
    if changed {
        state.desktop_file_grid.revision = state.desktop_file_grid.revision.wrapping_add(1);
        state.needs_redraw = true;
    }
}

/// Route grid-surface events into selection and file reordering state.
pub fn handle_pointer_events(state: &mut crate::state::AppState, events: &[PointerEvent]) -> bool {
    let mut changed = false;
    let grid_columns = state.desktop_file_grid.grid_columns;
    let grid_rows = state.desktop_file_grid.grid_rows;
    for event in events {
        let Some((grid_width, grid_height)) =
            super::screen_grid::dimensions_for_surface(state, &event.surface)
        else {
            continue;
        };
        let x = event.position.0;
        let y = event.position.1;
        let slot = slot_at_grid_dimensions(x, y, grid_width, grid_height, grid_columns, grid_rows);
        if state.desktop_file_grid.rename.is_some() || state.desktop_file_grid.creation.is_some() {
            continue;
        }
        match event.kind {
            PointerEventKind::Leave { .. } => {
                let had_press = state.desktop_file_grid.pressed.take().is_some();
                let had_selection = state.desktop_file_grid.selection.take().is_some();
                let had_menu = state.desktop_file_grid.context_menu.take().is_some();
                state.desktop_file_grid.last_click = None;
                if had_menu {
                    set_screen_grid_keyboard_interactivity(
                        state,
                        Some(&event.surface),
                        KeyboardInteractivity::None,
                    );
                }
                if had_press || had_selection || had_menu {
                    state.desktop_file_grid.revision =
                        state.desktop_file_grid.revision.wrapping_add(1);
                    changed = true;
                }
            }
            PointerEventKind::Press { button, .. } if button == BTN_RIGHT => {
                let target = slot
                    .and_then(|slot| {
                        state
                            .desktop_file_grid
                            .items
                            .iter()
                            .find(|file| file.slot == slot)
                            .map(|file| {
                                if is_trash_path(&file.path) {
                                    DesktopFileMenuTarget::Trash
                                } else {
                                    DesktopFileMenuTarget::File(file.path.clone())
                                }
                            })
                    })
                    .or_else(|| desktop_directory().map(DesktopFileMenuTarget::DesktopFolder));
                if let Some(DesktopFileMenuTarget::File(path)) = target.as_ref() {
                    let selected_paths = &mut state.desktop_file_grid.selected_paths;
                    if !selected_paths.contains(path) {
                        selected_paths.clear();
                        selected_paths.insert(path.clone());
                    }
                }
                state.desktop_file_grid.pressed = None;
                state.desktop_file_grid.selection = None;
                state.desktop_file_grid.last_click = None;
                state.desktop_file_grid.context_menu = target.map(|target| {
                    DesktopFileContextMenu::new(
                        target,
                        x,
                        y,
                        grid_width,
                        grid_height,
                        grid_columns,
                        grid_rows,
                    )
                });
                if state.desktop_file_grid.context_menu.is_some() {
                    set_screen_grid_keyboard_interactivity(
                        state,
                        Some(&event.surface),
                        KeyboardInteractivity::OnDemand,
                    );
                }
                state.desktop_file_grid.revision = state.desktop_file_grid.revision.wrapping_add(1);
                changed = true;
            }
            PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                if state.desktop_file_grid.context_menu.is_some() {
                    state.desktop_file_grid.last_click = None;
                    let row = state
                        .desktop_file_grid
                        .context_menu
                        .as_ref()
                        .and_then(|menu| menu.hit_test(x, y));
                    if let Some(row) = row {
                        if let Some(menu) = state.desktop_file_grid.context_menu.as_mut() {
                            let before = (menu.hovered_row, menu.pressed_row);
                            menu.hovered_row = Some(row);
                            menu.pressed_row = Some(row);
                            if before != (menu.hovered_row, menu.pressed_row) {
                                state.desktop_file_grid.revision =
                                    state.desktop_file_grid.revision.wrapping_add(1);
                                changed = true;
                            }
                        }
                    } else {
                        state.desktop_file_grid.context_menu = None;
                        set_screen_grid_keyboard_interactivity(
                            state,
                            Some(&event.surface),
                            KeyboardInteractivity::None,
                        );
                        state.desktop_file_grid.revision =
                            state.desktop_file_grid.revision.wrapping_add(1);
                        changed = true;
                    }
                    continue;
                }
                let Some(slot) = slot else { continue };
                let file = state
                    .desktop_file_grid
                    .items
                    .iter()
                    .find(|file| file.slot == slot);
                if let Some(file) = file {
                    let path = file.path.clone();
                    let paths =
                        drag_paths_for_selection(&state.desktop_file_grid.selected_paths, &path);
                    state.desktop_file_grid.selection = None;
                    state.desktop_file_grid.pressed = Some(DesktopFileDrag {
                        path,
                        paths,
                        source_slot: slot,
                        start_x: x,
                        start_y: y,
                        cursor_x: x,
                        cursor_y: y,
                        dragging: false,
                        target_slot: Some(slot),
                    });
                } else {
                    state.desktop_file_grid.pressed = None;
                    state.desktop_file_grid.last_click = None;
                    state.desktop_file_grid.selection = Some(DesktopFileSelection {
                        start_x: x,
                        start_y: y,
                        cursor_x: x,
                        cursor_y: y,
                        dragging: false,
                    });
                }
            }
            PointerEventKind::Motion { .. } => {
                let interaction_changed =
                    if let Some(menu) = state.desktop_file_grid.context_menu.as_mut() {
                        let hovered_row = menu.hit_test(x, y);
                        if menu.hovered_row != hovered_row {
                            menu.hovered_row = hovered_row;
                            true
                        } else {
                            false
                        }
                    } else if let Some(press) = state.desktop_file_grid.pressed.as_mut() {
                        update_drag_position(
                            press,
                            x,
                            y,
                            grid_width,
                            grid_height,
                            grid_columns,
                            grid_rows,
                        )
                    } else if let Some(selection) = state.desktop_file_grid.selection.as_mut() {
                        let moved = update_selection_position(selection, x, y);
                        if selection.dragging {
                            let selected_paths = selected_paths_in_rect_with_grid(
                                &state.desktop_file_grid.items,
                                selection,
                                grid_width,
                                grid_height,
                                grid_columns,
                                grid_rows,
                            );
                            let selection_changed =
                                state.desktop_file_grid.selected_paths != selected_paths;
                            if selection_changed {
                                state.desktop_file_grid.selected_paths = selected_paths;
                            }
                            moved || selection_changed
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                if interaction_changed {
                    state.desktop_file_grid.revision =
                        state.desktop_file_grid.revision.wrapping_add(1);
                    changed = true;
                }
            }
            PointerEventKind::Release { button, time, .. } if button == BTN_LEFT => {
                if let Some(menu) = state.desktop_file_grid.context_menu.take() {
                    let released_row = menu.hit_test(x, y);
                    if let Some(row) = released_row.filter(|row| menu.pressed_row == Some(*row)) {
                        if let Some(action) = menu.action(row) {
                            let path = menu.action_path(row);
                            match action {
                                DesktopFileMenuAction::OpenWith => {
                                    if let Some(path) = path {
                                        open_with_application_chooser(&path);
                                    }
                                }
                                DesktopFileMenuAction::Rename => {
                                    if let Some(path) = path {
                                        begin_rename(&mut state.desktop_file_grid, path);
                                    }
                                }
                                DesktopFileMenuAction::MoveToTrash => {
                                    if let Some(path) = path {
                                        let paths = trash_paths_for_selection(
                                            &state.desktop_file_grid.items,
                                            &state.desktop_file_grid.selected_paths,
                                            &path,
                                        );
                                        if !paths.is_empty() {
                                            let _ = state
                                                .desktop_file_grid
                                                .commands
                                                .send(GridCommand::MoveToTrash(paths));
                                        }
                                    }
                                }
                                DesktopFileMenuAction::OpenTrash => {
                                    state.launch_uri(TRASH_URI);
                                }
                                DesktopFileMenuAction::Open
                                | DesktopFileMenuAction::OpenContainingFolder
                                | DesktopFileMenuAction::OpenDesktopFolder => {
                                    if let Some(path) = path {
                                        open_with_default_handler(state, &path);
                                    }
                                }
                                DesktopFileMenuAction::NewFile
                                | DesktopFileMenuAction::NewFolder => {
                                    if let Some(directory) = path {
                                        let kind = match action {
                                            DesktopFileMenuAction::NewFile => {
                                                DesktopFileCreationKind::File
                                            }
                                            DesktopFileMenuAction::NewFolder => {
                                                DesktopFileCreationKind::Folder
                                            }
                                            _ => unreachable!(),
                                        };
                                        begin_creation(
                                            &mut state.desktop_file_grid,
                                            directory,
                                            kind,
                                            menu.anchor_slot.unwrap_or(0),
                                        );
                                    }
                                }
                                DesktopFileMenuAction::NewSymlink => {
                                    if let Some(directory) = path {
                                        start_symlink_target_picker(
                                            state.desktop_file_grid.commands.clone(),
                                            directory,
                                            menu.anchor_slot.unwrap_or(0),
                                        );
                                    }
                                }
                                DesktopFileMenuAction::OpenSettings => {
                                    open_desktop_settings(state, &event.surface);
                                }
                            }
                        }
                    }
                    state.desktop_file_grid.revision =
                        state.desktop_file_grid.revision.wrapping_add(1);
                    if state.desktop_file_grid.rename.is_none()
                        && state.desktop_file_grid.creation.is_none()
                    {
                        set_screen_grid_keyboard_interactivity(
                            state,
                            Some(&event.surface),
                            KeyboardInteractivity::None,
                        );
                    }
                    changed = true;
                    continue;
                }
                if let Some(mut selection) = state.desktop_file_grid.selection.take() {
                    state.desktop_file_grid.last_click = None;
                    update_selection_position(&mut selection, x, y);
                    let selected_paths = if selection.dragging {
                        selected_paths_in_rect_with_grid(
                            &state.desktop_file_grid.items,
                            &selection,
                            grid_width,
                            grid_height,
                            grid_columns,
                            grid_rows,
                        )
                    } else {
                        HashSet::new()
                    };
                    let selection_changed =
                        state.desktop_file_grid.selected_paths != selected_paths;
                    if selection_changed {
                        state.desktop_file_grid.selected_paths = selected_paths;
                    }
                    if selection.dragging || selection_changed {
                        state.desktop_file_grid.revision =
                            state.desktop_file_grid.revision.wrapping_add(1);
                        changed = true;
                    }
                    continue;
                }
                let press = state.desktop_file_grid.pressed.take();
                if let Some(press) = press {
                    let dx = x - press.start_x;
                    let dy = y - press.start_y;
                    let is_dragging = press.dragging || dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED;
                    if is_dragging {
                        state.desktop_file_grid.last_click = None;
                        if let Some(target_slot) = slot {
                            changed |= state.desktop_file_grid.drop_files(
                                &press.paths,
                                &press.path,
                                target_slot,
                            );
                        }
                        let selected_paths: HashSet<PathBuf> =
                            press.paths.iter().cloned().collect();
                        if state.desktop_file_grid.selected_paths != selected_paths {
                            state.desktop_file_grid.selected_paths = selected_paths;
                            state.desktop_file_grid.revision =
                                state.desktop_file_grid.revision.wrapping_add(1);
                            changed = true;
                        }
                    } else if let Some(path) = clicked_file_path_with_grid(
                        &state.desktop_file_grid.items,
                        &press,
                        x,
                        y,
                        GridGeometry {
                            width: grid_width,
                            height: grid_height,
                            columns: grid_columns,
                            rows: grid_rows,
                        },
                    ) {
                        let selection_changed = state.desktop_file_grid.selected_paths.len() != 1
                            || !state.desktop_file_grid.selected_paths.contains(&path);
                        if record_file_click(
                            &mut state.desktop_file_grid.last_click,
                            &mut state.desktop_file_grid.selected_paths,
                            &path,
                            time,
                        ) == FileClickAction::Open
                        {
                            open_with_default_handler(state, &path);
                        }
                        if selection_changed {
                            state.desktop_file_grid.revision =
                                state.desktop_file_grid.revision.wrapping_add(1);
                            changed = true;
                        }
                    } else {
                        state.desktop_file_grid.last_click = None;
                    }
                    if is_dragging {
                        state.desktop_file_grid.revision =
                            state.desktop_file_grid.revision.wrapping_add(1);
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    }
    if changed {
        state.needs_redraw = true;
    }
    changed
}

fn open_desktop_settings(state: &mut crate::state::AppState, surface: &WlSurface) {
    let Some((dock_size, output_size, output_name)) = state.docks.iter().find_map(|dock| {
        let grid = dock.screen_grid_surface.as_ref()?;
        if grid.surface.wl_surface() != surface {
            return None;
        }
        let info = state.output_state.info(&dock.output);
        Some((
            (dock.width as i32, dock.height as i32),
            info.as_ref()
                .and_then(|output| output.logical_size)
                .unwrap_or((1920, 1080)),
            info.and_then(|output| output.name.clone()),
        ))
    }) else {
        tracing::warn!("Could not identify output for desktop settings widget");
        return;
    };

    let widget = crate::app::standalone_widgets::StandaloneWidget::DesktopSettings;
    let position = crate::app::standalone_widgets::popup_position(
        widget,
        &state.config,
        dock_size,
        output_size,
    );
    let keyboard_layouts = state
        .keyboard_layout_names
        .iter()
        .filter_map(|layout| crate::app::system_bar::normalize_layout_label(layout))
        .collect::<Vec<_>>();
    let selected_layout = (!state.system_bar.keyboard_layout.is_empty()
        && state.system_bar.keyboard_layout != "--")
        .then_some(state.system_bar.keyboard_layout.as_str());
    if let Err(error) = state
        .standalone_widget_processes
        .toggle_with_keyboard_state(
            widget,
            position,
            output_name.as_deref(),
            &keyboard_layouts,
            selected_layout,
        )
    {
        tracing::error!(%error, "Failed to open desktop settings widget");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_creation_input, append_rename_input, begin_creation, begin_rename,
        clicked_file_path, create_empty_file, creation_destination_path, delete_creation_character,
        delete_rename_character, drag_paths_for_selection, load_positions, move_paths, move_slot,
        parse_desktop_entry_icon, positions_from_entries, preserve_current_positions,
        record_file_click, remember_created_position, rename_destination_path,
        rename_without_replacement, save_positions, scan_desktop, selected_path_from_zenity,
        selected_paths_in_rect, slot_at, slot_at_dimensions, slot_at_grid_dimensions,
        symlink_command_for_target, symlink_creation_paths, trash_paths_for_selection,
        update_drag_position, update_selection_position, CachedPosition, DesktopFile,
        DesktopFileContextMenu, DesktopFileCreation, DesktopFileCreationKind, DesktopFileDrag,
        DesktopFileGrid, DesktopFileMenuAction, DesktopFileMenuTarget, DesktopFileRename,
        DesktopFileSelection, FileClickAction, FileIconKind, GridCommand, GRID_CAPACITY,
        GRID_COLUMNS, GRID_HEIGHT, GRID_ROWS, GRID_WIDTH,
    };
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn file(name: &str, slot: usize) -> DesktopFile {
        DesktopFile {
            path: PathBuf::from(format!("/desktop/{name}")),
            display_name: name.to_string(),
            slot,
            icon: None,
            fallback_color: (0, 0, 0),
        }
    }

    #[test]
    fn move_to_trash_uses_all_selected_items_in_grid_order() {
        let first = file("first.txt", 4);
        let target = file("target.txt", 2);
        let other = file("other.txt", 1);
        let items = vec![other.clone(), target.clone(), first.clone()];
        let selected = HashSet::from([
            first.path.clone(),
            target.path.clone(),
            PathBuf::from("/desktop/removed.txt"),
        ]);

        assert_eq!(
            trash_paths_for_selection(&items, &selected, &target.path),
            vec![target.path.clone(), first.path.clone()]
        );
    }

    #[test]
    fn move_to_trash_uses_clicked_item_when_it_is_not_selected() {
        let selected = file("selected.txt", 0);
        let target = file("target.txt", 1);
        let items = vec![selected.clone(), target.clone()];
        let selected_paths = HashSet::from([selected.path.clone()]);

        assert_eq!(
            trash_paths_for_selection(&items, &selected_paths, &target.path),
            vec![target.path]
        );
    }

    #[test]
    fn marquee_selection_includes_the_virtual_trash_item() {
        let mut trash = file("trash", 2);
        trash.path = PathBuf::from(super::TRASH_URI);
        let items = vec![file("first.txt", 0), file("second.txt", 1), trash];
        let selection = DesktopFileSelection {
            start_x: 0.0,
            start_y: 0.0,
            cursor_x: GRID_WIDTH as f64,
            cursor_y: GRID_HEIGHT as f64,
            dragging: true,
        };

        let selected = selected_paths_in_rect(&items, &selection, GRID_WIDTH, GRID_HEIGHT);

        assert!(selected.contains(Path::new(super::TRASH_URI)));
        assert_eq!(selected.len(), items.len());
        assert_eq!(
            trash_paths_for_selection(&items, &selected, Path::new(super::TRASH_URI)),
            vec![items[0].path.clone(), items[1].path.clone()]
        );
    }

    #[test]
    fn trash_context_menu_only_opens_the_virtual_location() {
        let menu = DesktopFileContextMenu::new(
            DesktopFileMenuTarget::Trash,
            0.0,
            0.0,
            GRID_WIDTH,
            GRID_HEIGHT,
            GRID_COLUMNS,
            GRID_ROWS,
        );

        assert_eq!(menu.row_count(), 1);
        assert_eq!(menu.label(0), Some("OPEN TRASH"));
        assert_eq!(menu.action(0), Some(DesktopFileMenuAction::OpenTrash));
        assert_eq!(menu.action_path(0), None);
    }

    #[test]
    fn desktop_scan_reserves_and_persists_a_cell_for_virtual_trash() {
        let root = std::env::temp_dir().join(format!(
            "dock-desktop-trash-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.join(name), "").unwrap();
        }

        let mut positions = HashMap::new();
        let mut icons = HashMap::from([(FileIconKind::Text, None)]);
        let items = scan_desktop(&root, &mut positions, &mut icons, 3, true).unwrap();
        assert_eq!(items.len(), 3);
        let trash = items
            .iter()
            .find(|item| item.path == Path::new(super::TRASH_URI))
            .expect("Trash should appear as a virtual desktop item");
        assert_eq!(trash.display_name, "Trash");
        assert_eq!(trash.slot, 2);
        assert!(positions
            .iter()
            .filter(|(path, _)| !super::is_trash_path(path))
            .all(|(_, slot)| *slot < 3 && *slot != trash.slot));
        assert_eq!(
            positions.get(Path::new(super::TRASH_URI)),
            Some(&trash.slot)
        );

        let mut hidden_positions = HashMap::new();
        let hidden = scan_desktop(&root, &mut hidden_positions, &mut icons, 3, false).unwrap();
        assert_eq!(hidden.len(), 3);
        assert!(hidden
            .iter()
            .all(|item| item.path != Path::new(super::TRASH_URI)));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn virtual_trash_can_be_moved_and_swaps_with_a_desktop_file() {
        let (_, snapshots) = std::sync::mpsc::channel();
        let (commands, _command_rx) = std::sync::mpsc::channel();
        let trash = DesktopFile {
            path: PathBuf::from(super::TRASH_URI),
            display_name: "Trash".to_owned(),
            slot: 3,
            icon: None,
            fallback_color: (0, 0, 0),
        };
        let mut grid = DesktopFileGrid {
            enabled: true,
            items: vec![file("notes.txt", 0), trash],
            pressed: None,
            selection: None,
            selected_paths: HashSet::new(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: false,
            grid_columns: 2,
            grid_rows: 2,
            icon_size: 12,
            capacity: 4,
            revision: 1,
            wallpaper: None,
            snapshots,
            commands,
        };

        assert!(grid.move_file(3, 0));
        assert_eq!(
            grid.items
                .iter()
                .find(|item| item.display_name == "Trash")
                .unwrap()
                .slot,
            0
        );
        assert_eq!(
            grid.items
                .iter()
                .find(|item| item.display_name == "notes.txt")
                .unwrap()
                .slot,
            3
        );
    }

    #[test]
    fn desktop_file_types_use_their_bundled_icons() {
        for (kind, filename) in [
            (FileIconKind::Folder, "folder-yellow.svg"),
            (FileIconKind::Trash, "user-trash.svg"),
            (FileIconKind::Image, "mimetypes/image-x-generic.svg"),
            (FileIconKind::Audio, "mimetypes/audio-x-generic.svg"),
            (FileIconKind::Video, "mimetypes/video-x-generic.svg"),
            (FileIconKind::Pdf, "mimetypes/application-pdf.svg"),
            (FileIconKind::Document, "mimetypes/application-msword.svg"),
            (
                FileIconKind::Spreadsheet,
                "mimetypes/application-vnd.ms-excel.svg",
            ),
            (
                FileIconKind::Presentation,
                "mimetypes/application-vnd.ms-powerpoint.svg",
            ),
            (FileIconKind::Text, "mimetypes/text-x-generic.svg"),
            (FileIconKind::Code, "mimetypes/text-x-script.svg"),
            (FileIconKind::Font, "mimetypes/font-x-generic.svg"),
            (FileIconKind::Archive, "mimetypes/application-x-archive.svg"),
            (FileIconKind::Package, "mimetypes/application-x-archive.svg"),
            (
                FileIconKind::Executable,
                "mimetypes/application-x-executable.svg",
            ),
            (
                FileIconKind::DiskImage,
                "mimetypes/application-x-cd-image.svg",
            ),
            (
                FileIconKind::Torrent,
                "mimetypes/application-x-bittorrent.svg",
            ),
            (
                FileIconKind::Application,
                "mimetypes/application-x-executable.svg",
            ),
            (FileIconKind::Generic, "mimetypes/application-x-generic.svg"),
        ] {
            let bundled = super::load_bundled_desktop_icon(filename)
                .unwrap_or_else(|| panic!("missing bundled desktop icon {filename}"));
            assert_eq!(bundled.size, super::ICON_SIZE);
            assert_eq!(
                super::load_file_icon(&kind),
                Some(bundled),
                "{kind:?} should resolve directly to its bundled asset {filename}"
            );
        }
    }

    #[test]
    fn mime_types_select_the_expected_desktop_icon_categories() {
        let cases = [
            ("image/png", FileIconKind::Image),
            ("audio/ogg", FileIconKind::Audio),
            ("video/mp4", FileIconKind::Video),
            ("application/pdf", FileIconKind::Pdf),
            (
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                FileIconKind::Document,
            ),
            ("application/vnd.ms-excel", FileIconKind::Spreadsheet),
            ("application/vnd.ms-powerpoint", FileIconKind::Presentation),
            ("text/plain", FileIconKind::Text),
            ("text/x-rust", FileIconKind::Code),
            ("font/ttf", FileIconKind::Font),
            ("application/zip", FileIconKind::Archive),
            (
                "application/vnd.debian.binary-package",
                FileIconKind::Package,
            ),
            ("application/x-executable", FileIconKind::Executable),
            ("application/x-iso9660-image", FileIconKind::DiskImage),
            ("application/x-bittorrent", FileIconKind::Torrent),
            ("application/x-desktop", FileIconKind::Application),
        ];

        for (mime_type, expected) in cases {
            assert_eq!(FileIconKind::from_mime_type(mime_type), Some(expected));
        }
        assert_eq!(
            FileIconKind::from_mime_type("application/octet-stream"),
            None
        );
    }

    #[test]
    fn desktop_launcher_icon_is_read_only_from_desktop_entry_section() {
        let contents = "\
[Desktop Action Open]
Icon=wrong-action-icon
[Desktop Entry]
Name=Test App
 Icon =  custom-launcher-icon \t
[Desktop Action Other]
Icon=another-wrong-icon
";

        assert_eq!(
            parse_desktop_entry_icon(contents).as_deref(),
            Some("custom-launcher-icon")
        );
        assert_eq!(
            parse_desktop_entry_icon("[Desktop Entry]\nName=No icon\n"),
            None
        );
    }

    #[test]
    fn desktop_launcher_loads_its_absolute_icon_file() {
        let root = std::env::temp_dir().join(format!(
            "dock-desktop-icon-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let icon_path = root.join("custom-launcher.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([25, 50, 75, 255]))
            .save(&icon_path)
            .unwrap();
        let desktop_path = root.join("custom.desktop");
        fs::write(
            &desktop_path,
            format!(
                "[Desktop Entry]\nType=Application\nName=Custom\nIcon={}\n",
                icon_path.display()
            ),
        )
        .unwrap();

        let kind = FileIconKind::from_path(&desktop_path, false);
        assert_eq!(
            kind,
            FileIconKind::Desktop(icon_path.to_string_lossy().into_owned())
        );
        let icon = super::load_file_icon(&kind).expect("absolute launcher icon should load");
        assert_eq!(icon.size, super::ICON_SIZE);
        assert_eq!(
            icon.rgba.len(),
            (super::ICON_SIZE * super::ICON_SIZE * 4) as usize
        );
        assert_eq!(&icon.rgba[..4], &[25, 50, 75, 255]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn common_file_extensions_select_specific_icon_categories() {
        let cases = [
            ("launcher.desktop", FileIconKind::Application),
            ("notes.docx", FileIconKind::Document),
            ("budget.ods", FileIconKind::Spreadsheet),
            ("slides.pptx", FileIconKind::Presentation),
            ("script.rs", FileIconKind::Code),
            ("font.woff2", FileIconKind::Font),
            ("system.iso", FileIconKind::DiskImage),
            ("download.torrent", FileIconKind::Torrent),
        ];

        for (name, expected) in cases {
            assert_eq!(FileIconKind::from_path(Path::new(name), false), expected);
        }
    }

    #[test]
    fn pointer_coordinates_map_to_grid_slots_and_reject_outside_points() {
        assert_eq!(slot_at(0.0, 0.0), Some(0));
        assert_eq!(slot_at(24.0, 20.0), Some(21));
        assert_eq!(slot_at(479.9, 269.9), Some(GRID_CAPACITY - 1));
        assert_eq!(slot_at(-1.0, 0.0), None);
        assert_eq!(slot_at(480.0, 0.0), None);
        assert_eq!(slot_at(f64::NAN, 1.0), None);
    }

    #[test]
    fn fitted_grid_pointer_coordinates_preserve_the_twenty_by_thirteen_layout() {
        assert_eq!(slot_at_dimensions(0.0, 0.0, 240, 135), Some(0));
        assert_eq!(slot_at_dimensions(12.0, 11.0, 240, 135), Some(21));
        assert_eq!(
            slot_at_dimensions(239.9, 134.9, 240, 135),
            Some(GRID_CAPACITY - 1)
        );
        assert_eq!(slot_at_dimensions(240.0, 0.0, 240, 135), None);
    }

    #[test]
    fn full_screen_pointer_coordinates_preserve_the_twenty_by_thirteen_layout() {
        assert_eq!(slot_at_dimensions(0.0, 0.0, 1920, 1080), Some(0));
        assert_eq!(slot_at_dimensions(96.0, 83.0, 1920, 1080), Some(21));
        assert_eq!(
            slot_at_dimensions(1919.9, 1079.9, 1920, 1080),
            Some(GRID_CAPACITY - 1)
        );
        assert_eq!(slot_at_dimensions(1920.0, 0.0, 1920, 1080), None);
    }

    #[test]
    fn configured_grid_maps_pointer_coordinates_to_its_own_cell_count() {
        assert_eq!(slot_at_grid_dimensions(0.0, 0.0, 100, 50, 5, 2), Some(0));
        assert_eq!(slot_at_grid_dimensions(40.0, 25.0, 100, 50, 5, 2), Some(7));
        assert_eq!(slot_at_grid_dimensions(99.9, 49.9, 100, 50, 5, 2), Some(9));
        assert_eq!(slot_at_grid_dimensions(100.0, 0.0, 100, 50, 5, 2), None);
    }

    #[test]
    fn drag_motion_within_a_cell_updates_the_thumbnail_position() {
        let mut drag = DesktopFileDrag {
            path: PathBuf::from("/desktop/one.txt"),
            paths: vec![PathBuf::from("/desktop/one.txt")],
            source_slot: 0,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: false,
            target_slot: Some(0),
        };

        assert!(update_drag_position(
            &mut drag,
            18.0,
            18.0,
            GRID_WIDTH,
            GRID_HEIGHT,
            GRID_COLUMNS,
            GRID_ROWS,
        ));
        assert!(drag.dragging);
        assert_eq!(drag.target_slot, Some(0));
        assert_eq!((drag.cursor_x, drag.cursor_y), (18.0, 18.0));
        assert!(!update_drag_position(
            &mut drag,
            18.0,
            18.0,
            GRID_WIDTH,
            GRID_HEIGHT,
            GRID_COLUMNS,
            GRID_ROWS,
        ));
    }

    #[test]
    fn selection_drag_uses_the_same_threshold_and_tracks_reversed_motion() {
        let mut selection = DesktopFileSelection {
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: false,
        };

        assert!(!update_selection_position(&mut selection, 12.0, 12.0));
        assert!(!selection.dragging);
        assert!(update_selection_position(&mut selection, 18.0, 14.0));
        assert!(selection.dragging);
        assert!(update_selection_position(&mut selection, 5.0, 4.0));
        assert_eq!((selection.cursor_x, selection.cursor_y), (5.0, 4.0));
    }

    #[test]
    fn marquee_selects_items_by_cell_center_in_either_drag_direction() {
        let items = [
            file("one.txt", 0),
            file("two.txt", 1),
            file("three.txt", 21),
            file("last.txt", GRID_CAPACITY - 1),
        ];
        let forward = DesktopFileSelection {
            start_x: 5.0,
            start_y: 5.0,
            cursor_x: 40.0,
            cursor_y: 15.0,
            dragging: true,
        };
        let reverse = DesktopFileSelection {
            start_x: 40.0,
            start_y: 15.0,
            cursor_x: 5.0,
            cursor_y: 5.0,
            dragging: true,
        };
        let expected = HashSet::from([
            PathBuf::from("/desktop/one.txt"),
            PathBuf::from("/desktop/two.txt"),
        ]);

        assert_eq!(
            selected_paths_in_rect(&items, &forward, GRID_WIDTH, GRID_HEIGHT),
            expected
        );
        assert_eq!(
            selected_paths_in_rect(&items, &reverse, GRID_WIDTH, GRID_HEIGHT),
            expected
        );
    }

    #[test]
    fn marquee_without_a_drag_or_with_invalid_dimensions_selects_nothing() {
        let item = file("one.txt", 0);
        let selection = DesktopFileSelection {
            start_x: 0.0,
            start_y: 0.0,
            cursor_x: 20.0,
            cursor_y: 20.0,
            dragging: false,
        };

        assert!(selected_paths_in_rect(
            std::slice::from_ref(&item),
            &selection,
            GRID_WIDTH,
            GRID_HEIGHT
        )
        .is_empty());
        let mut active_selection = selection;
        active_selection.dragging = true;
        assert!(selected_paths_in_rect(&[item], &active_selection, 0, GRID_HEIGHT).is_empty());
    }

    #[test]
    fn a_left_click_resolves_only_the_file_released_under_the_pointer() {
        let file = file("one.txt", 0);
        let press = DesktopFileDrag {
            path: file.path.clone(),
            paths: vec![file.path.clone()],
            source_slot: 0,
            start_x: 10.0,
            start_y: 10.0,
            cursor_x: 10.0,
            cursor_y: 10.0,
            dragging: false,
            target_slot: Some(0),
        };

        assert_eq!(
            clicked_file_path(
                std::slice::from_ref(&file),
                &press,
                11.0,
                11.0,
                GRID_WIDTH,
                GRID_HEIGHT,
            ),
            Some(file.path.clone())
        );
        assert_eq!(
            clicked_file_path(
                std::slice::from_ref(&file),
                &press,
                30.0,
                11.0,
                GRID_WIDTH,
                GRID_HEIGHT,
            ),
            None
        );

        let mut dragged_press = press;
        dragged_press.dragging = true;
        assert_eq!(
            clicked_file_path(&[file], &dragged_press, 11.0, 11.0, GRID_WIDTH, GRID_HEIGHT),
            None
        );
    }

    #[test]
    fn first_click_selects_and_second_click_on_same_file_opens() {
        let path = PathBuf::from("/desktop/one.txt");
        let mut last_click = None;
        let mut selected_paths = HashSet::new();

        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &path, 100),
            FileClickAction::Select
        );
        assert_eq!(selected_paths, HashSet::from([path.clone()]));
        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &path, 450),
            FileClickAction::Open
        );
        assert_eq!(selected_paths, HashSet::from([path]));
        assert_eq!(last_click, None);
    }

    #[test]
    fn clicks_on_different_files_or_after_timeout_only_select() {
        let first = PathBuf::from("/desktop/one.txt");
        let second = PathBuf::from("/desktop/two.txt");
        let mut last_click = None;
        let mut selected_paths = HashSet::new();

        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &first, 100),
            FileClickAction::Select
        );
        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &second, 200),
            FileClickAction::Select
        );
        assert_eq!(selected_paths, HashSet::from([second.clone()]));
        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &second, 601),
            FileClickAction::Select
        );
        assert_eq!(selected_paths, HashSet::from([second]));
    }

    #[test]
    fn double_click_detection_handles_wayland_timestamp_wraparound() {
        let path = PathBuf::from("/desktop/one.txt");
        let mut last_click = None;
        let mut selected_paths = HashSet::new();

        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &path, u32::MAX - 100,),
            FileClickAction::Select
        );
        assert_eq!(
            record_file_click(&mut last_click, &mut selected_paths, &path, 200),
            FileClickAction::Open
        );
    }

    #[test]
    fn file_context_menu_actions_and_bounds_match_the_target() {
        let file_path = PathBuf::from("/home/user/Desktop/one.txt");
        let menu = DesktopFileContextMenu::new(
            DesktopFileMenuTarget::File(file_path.clone()),
            479.0,
            269.0,
            GRID_WIDTH,
            GRID_HEIGHT,
            GRID_COLUMNS,
            GRID_ROWS,
        );

        assert_eq!((menu.x, menu.y), (424, 230));
        assert_eq!(menu.row_count(), 5);
        assert_eq!(menu.label(0), Some("OPEN"));
        assert_eq!(menu.label(1), Some("OPEN WITH"));
        assert_eq!(menu.label(2), Some("OPEN FOLDER"));
        assert_eq!(menu.label(3), Some("RENAME"));
        assert_eq!(menu.label(4), Some("MOVE TO TRASH"));
        assert_eq!(menu.hit_test(426.0, 230.0), Some(0));
        assert_eq!(menu.hit_test(426.0, 238.0), Some(1));
        assert_eq!(menu.hit_test(426.0, 246.0), Some(2));
        assert_eq!(menu.hit_test(426.0, 254.0), Some(3));
        assert_eq!(menu.hit_test(426.0, 262.0), Some(4));
        assert_eq!(menu.hit_test(423.0, 238.0), None);
        assert_eq!(menu.action_path(0), Some(file_path.clone()));
        assert_eq!(menu.action_path(1), Some(file_path.clone()));
        assert_eq!(menu.action(0), Some(DesktopFileMenuAction::Open));
        assert_eq!(menu.action(1), Some(DesktopFileMenuAction::OpenWith));
        assert_eq!(menu.action(3), Some(DesktopFileMenuAction::Rename));
        assert_eq!(menu.action(4), Some(DesktopFileMenuAction::MoveToTrash));
        assert_eq!(
            menu.action_path(2),
            Some(PathBuf::from("/home/user/Desktop"))
        );
        assert_eq!(menu.action_path(3), Some(file_path.clone()));
        assert_eq!(menu.action_path(4), Some(file_path));
        assert_eq!(menu.action(5), None);

        let folder_menu = DesktopFileContextMenu::new(
            DesktopFileMenuTarget::DesktopFolder(PathBuf::from("/home/user/Desktop")),
            10.0,
            20.0,
            GRID_WIDTH,
            GRID_HEIGHT,
            GRID_COLUMNS,
            GRID_ROWS,
        );
        assert_eq!(folder_menu.row_count(), 5);
        assert_eq!(folder_menu.label(0), Some("OPEN DESKTOP"));
        assert_eq!(folder_menu.label(1), Some("NEW FILE"));
        assert_eq!(folder_menu.label(2), Some("NEW FOLDER"));
        assert_eq!(folder_menu.label(3), Some("NEW SYMLINK"));
        assert_eq!(folder_menu.label(4), Some("SETTINGS"));
        assert_eq!(
            folder_menu.action_path(0),
            Some(PathBuf::from("/home/user/Desktop"))
        );
        assert_eq!(
            folder_menu.action(0),
            Some(DesktopFileMenuAction::OpenDesktopFolder)
        );
        assert_eq!(folder_menu.action(1), Some(DesktopFileMenuAction::NewFile));
        assert_eq!(
            folder_menu.action(2),
            Some(DesktopFileMenuAction::NewFolder)
        );
        assert_eq!(
            folder_menu.action(3),
            Some(DesktopFileMenuAction::NewSymlink)
        );
        assert_eq!(
            folder_menu.action(4),
            Some(DesktopFileMenuAction::OpenSettings)
        );
        assert_eq!(folder_menu.anchor_slot, Some(20));
        for row in 0..4 {
            assert_eq!(
                folder_menu.action_path(row),
                Some(PathBuf::from("/home/user/Desktop"))
            );
        }
        assert_eq!(folder_menu.action_path(4), None);
    }

    #[test]
    fn context_menu_scales_and_stays_inside_a_fitted_grid() {
        let menu = DesktopFileContextMenu::new(
            DesktopFileMenuTarget::File(PathBuf::from("/desktop/one.txt")),
            239.0,
            134.0,
            240,
            135,
            GRID_COLUMNS,
            GRID_ROWS,
        );

        assert_eq!(menu.dimensions(), (28, 4));
        assert_eq!((menu.x, menu.y), (212, 115));
        assert_eq!(menu.hit_test(212.0, 115.0), Some(0));
        assert_eq!(menu.hit_test(164.0, 135.0), None);
    }

    #[test]
    fn context_menu_scales_with_a_full_screen_grid() {
        let menu = DesktopFileContextMenu::new(
            DesktopFileMenuTarget::File(PathBuf::from("/desktop/one.txt")),
            1919.0,
            1079.0,
            1920,
            1080,
            GRID_COLUMNS,
            GRID_ROWS,
        );

        assert_eq!(menu.dimensions(), (224, 32));
        assert_eq!((menu.x, menu.y), (1696, 920));
        assert_eq!(menu.hit_test(1696.0, 920.0), Some(0));
        assert_eq!(menu.hit_test(1920.0, 920.0), None);
    }

    #[test]
    fn rename_editor_replaces_existing_name_and_rejects_path_separators() {
        let source = PathBuf::from("/home/user/Desktop/notes.txt");
        let mut rename = DesktopFileRename::new(source.clone());

        assert_eq!(rename.name, "notes.txt");
        assert!(append_rename_input(&mut rename, "draft"));
        assert_eq!(rename.name, "draft");
        assert!(!rename.replace_on_input);
        assert!(!append_rename_input(&mut rename, "/unsafe"));
        assert!(delete_rename_character(&mut rename));
        assert_eq!(rename.name, "draf");
        assert_eq!(
            rename_destination_path(&source, &rename.name),
            Some(PathBuf::from("/home/user/Desktop/draf"))
        );
    }

    #[test]
    fn starting_rename_preserves_keyboard_focus_granted_while_menu_was_open() {
        let (_, snapshots) = std::sync::mpsc::channel();
        let (commands, _command_rx) = std::sync::mpsc::channel();
        let mut grid = DesktopFileGrid {
            enabled: true,
            items: Vec::new(),
            pressed: None,
            selection: None,
            selected_paths: HashSet::new(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: true,
            grid_columns: GRID_COLUMNS,
            grid_rows: GRID_ROWS,
            icon_size: 12,
            capacity: GRID_CAPACITY,
            revision: 1,
            wallpaper: None,
            snapshots,
            commands,
        };

        begin_rename(&mut grid, PathBuf::from("/home/user/Desktop/notes.txt"));

        assert!(grid.rename.is_some());
        assert!(grid.keyboard_focused);
    }

    #[test]
    fn rename_destination_must_be_a_valid_single_file_name() {
        let source = Path::new("/home/user/Desktop/notes.txt");
        assert_eq!(
            rename_destination_path(source, "draft.txt"),
            Some(PathBuf::from("/home/user/Desktop/draft.txt"))
        );
        for invalid in ["", ".", "..", "folder/name", "nul\0name"] {
            assert_eq!(
                rename_destination_path(source, invalid),
                None,
                "{invalid:?}"
            );
        }
        assert_eq!(rename_destination_path(source, "notes.txt"), None);
        assert_eq!(rename_destination_path(source, &"x".repeat(256)), None);
    }

    #[test]
    fn new_file_and_folder_names_must_be_single_valid_path_components() {
        assert_eq!(
            creation_destination_path(Path::new("/home/user/Desktop"), "notes.txt"),
            Some(PathBuf::from("/home/user/Desktop/notes.txt"))
        );
        for invalid in ["", ".", "..", "folder/name", "nul\0name", "line\nfeed"] {
            assert_eq!(
                creation_destination_path(Path::new("/home/user/Desktop"), invalid),
                None,
                "{invalid:?}"
            );
        }
        assert_eq!(
            creation_destination_path(Path::new("/home/user/Desktop"), &"x".repeat(256)),
            None
        );
    }

    #[test]
    fn symlink_creation_uses_the_selected_target_basename() {
        let directory = Path::new("/home/user/Desktop");
        let target = Path::new("/home/user/Documents/notes.txt");
        assert_eq!(
            symlink_creation_paths(directory, target),
            Some((
                target.to_path_buf(),
                PathBuf::from("/home/user/Desktop/notes.txt")
            ))
        );
        let relative_target = Path::new("Documents/notes.txt");
        assert_eq!(
            symlink_creation_paths(directory, relative_target),
            Some((
                relative_target.to_path_buf(),
                PathBuf::from("/home/user/Desktop/notes.txt")
            ))
        );
        for invalid in ["", "/", ".", "..", "bad\0target", "line\ntarget"] {
            assert_eq!(
                symlink_creation_paths(directory, Path::new(invalid)),
                None,
                "{invalid:?}"
            );
        }
        assert_eq!(
            symlink_creation_paths(directory, Path::new(&format!("/tmp/{}", "x".repeat(256)))),
            None
        );
    }

    #[test]
    fn symlink_picker_selection_becomes_a_create_command() {
        let selected = selected_path_from_zenity(b"/home/user/Documents/notes.txt\n")
            .expect("zenity should return the selected path");
        let command = symlink_command_for_target(Path::new("/home/user/Desktop"), &selected, 7)
            .expect("selected target should create a symlink command");

        match command {
            GridCommand::CreateSymlink { path, target, slot } => {
                assert_eq!(target, PathBuf::from("/home/user/Documents/notes.txt"));
                assert_eq!(path, PathBuf::from("/home/user/Desktop/notes.txt"));
                assert_eq!(slot, 7);
            }
            _ => panic!("selected symlink target must enqueue symlink creation"),
        }
        assert_eq!(selected_path_from_zenity(b"\n"), None);
    }

    #[test]
    fn creation_text_is_limited_to_file_and_folder_names() {
        let mut file = DesktopFileCreation::new(
            PathBuf::from("/home/user/Desktop"),
            DesktopFileCreationKind::File,
            7,
        );
        assert!(append_creation_input(&mut file, "notes"));
        assert!(!append_creation_input(&mut file, "/unsafe"));
        assert!(delete_creation_character(&mut file));
        assert_eq!(file.value, "note");
    }

    #[test]
    fn new_items_never_replace_existing_entries_and_keep_the_requested_slot() {
        let root = std::env::temp_dir().join(format!(
            "dock-desktop-create-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let file_path = root.join("new.txt");
        create_empty_file(&file_path).unwrap();
        fs::write(&file_path, "preserve me").unwrap();
        assert!(create_empty_file(&file_path).is_err());
        assert_eq!(fs::read_to_string(&file_path).unwrap(), "preserve me");

        let folder_path = root.join("new-folder");
        fs::create_dir(&folder_path).unwrap();
        assert!(fs::create_dir(&folder_path).is_err());

        let target_path = root.join("target.txt");
        fs::write(&target_path, "target").unwrap();
        let link_path = root.join("target-link");
        super::symlink(&target_path, &link_path).unwrap();
        assert_eq!(fs::read_link(&link_path).unwrap(), target_path);
        assert!(super::symlink("another-target", &link_path).is_err());

        let mut positions = HashMap::from([(PathBuf::from("/desktop/other"), 4)]);
        remember_created_position(&file_path, 4, &mut positions, GRID_CAPACITY);
        assert_eq!(positions[&file_path], 0);
        let folder_slot = 8;
        remember_created_position(&folder_path, folder_slot, &mut positions, GRID_CAPACITY);
        assert_eq!(positions[&folder_path], folder_slot);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn starting_creation_preserves_keyboard_focus_granted_while_menu_was_open() {
        let (_, snapshots) = std::sync::mpsc::channel();
        let (commands, _command_rx) = std::sync::mpsc::channel();
        let mut grid = DesktopFileGrid {
            enabled: true,
            items: Vec::new(),
            pressed: None,
            selection: None,
            selected_paths: HashSet::new(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: true,
            grid_columns: GRID_COLUMNS,
            grid_rows: GRID_ROWS,
            icon_size: 12,
            capacity: GRID_CAPACITY,
            revision: 1,
            wallpaper: None,
            snapshots,
            commands,
        };

        begin_creation(
            &mut grid,
            PathBuf::from("/home/user/Desktop"),
            DesktopFileCreationKind::Folder,
            8,
        );

        assert_eq!(
            grid.creation.as_ref().map(|creation| creation.slot),
            Some(8)
        );
        assert!(grid.keyboard_focused);
    }

    #[test]
    fn rename_never_replaces_an_existing_destination() {
        let root = std::env::temp_dir().join(format!(
            "dock-desktop-rename-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.txt");
        let destination = root.join("existing.txt");
        let renamed = root.join("renamed.txt");
        fs::write(&source, "source contents").unwrap();
        fs::write(&destination, "keep existing contents").unwrap();

        assert!(rename_without_replacement(&source, &destination).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "source contents");
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            "keep existing contents"
        );
        rename_without_replacement(&source, &renamed).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read_to_string(&renamed).unwrap(), "source contents");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_paths_keep_their_user_assigned_slots_after_scan_updates() {
        let current = [file("one.txt", 8), file("two.png", 3)];
        let mut next = [file("one.txt", 0), file("two.png", 1), file("new.pdf", 2)];
        preserve_current_positions(&current, &mut next, GRID_CAPACITY);
        let slots = next
            .iter()
            .map(|item| (item.display_name.as_str(), item.slot))
            .collect::<HashMap<_, _>>();
        assert_eq!(slots["one.txt"], 8);
        assert_eq!(slots["two.png"], 3);
        assert_eq!(slots["new.pdf"], 2);
    }

    #[test]
    fn snapshot_reconciliation_preserves_moved_trash_and_avoids_its_cell() {
        let trash = DesktopFile {
            path: PathBuf::from(super::TRASH_URI),
            display_name: "Trash".to_owned(),
            slot: 2,
            icon: None,
            fallback_color: (145, 155, 168),
        };
        let current = [file("one.txt", 0), trash.clone()];
        let mut next = [file("one.txt", 1), file("two.txt", 0), trash];

        preserve_current_positions(&current, &mut next, 3);

        let one = next
            .iter()
            .find(|item| item.display_name == "one.txt")
            .unwrap();
        let two = next
            .iter()
            .find(|item| item.display_name == "two.txt")
            .unwrap();
        let trash = next
            .iter()
            .find(|item| item.display_name == "Trash")
            .unwrap();
        assert_eq!(one.slot, 0);
        assert_eq!(two.slot, 1);
        assert_eq!(trash.slot, 2);
    }

    #[test]
    fn dropping_on_an_occupied_cell_swaps_and_empty_cells_move() {
        let mut items = [file("one.txt", 0), file("two.png", 1)];
        assert!(move_slot(&mut items, 0, 1, GRID_CAPACITY));
        assert_eq!(items[0].display_name, "two.png");
        assert_eq!(items[0].slot, 0);
        assert_eq!(items[1].display_name, "one.txt");
        assert_eq!(items[1].slot, 1);

        assert!(move_slot(&mut items, 1, 12, GRID_CAPACITY));
        assert_eq!(items[0].display_name, "two.png");
        assert_eq!(items[1].display_name, "one.txt");
        assert_eq!(items[1].slot, 12);
        assert!(!move_slot(&mut items, 1, 1, GRID_CAPACITY));
        assert!(!move_slot(&mut items, 1, GRID_CAPACITY, GRID_CAPACITY));
    }

    #[test]
    fn dragging_a_selected_group_preserves_offsets_and_moves_displaced_files() {
        let mut items = [
            file("one.txt", 1),
            file("two.png", 21),
            file("three.pdf", 23),
            file("four.jpg", 5),
        ];
        let paths = vec![
            PathBuf::from("/desktop/two.png"),
            PathBuf::from("/desktop/one.txt"),
        ];

        assert!(move_paths(
            &mut items,
            &paths,
            Path::new("/desktop/one.txt"),
            3,
            GRID_COLUMNS,
            GRID_ROWS,
            GRID_CAPACITY,
        ));
        let slots = items
            .iter()
            .map(|item| (item.display_name.as_str(), item.slot))
            .collect::<HashMap<_, _>>();
        assert_eq!(slots["one.txt"], 3);
        assert_eq!(slots["two.png"], 23);
        assert_eq!(slots["three.pdf"], 1);
        assert_eq!(slots["four.jpg"], 5);
    }

    #[test]
    fn group_drag_rejects_out_of_grid_translation_without_partial_moves() {
        let mut items = [file("one.txt", 19), file("two.png", 0)];
        let before = items.clone();
        let paths = vec![
            PathBuf::from("/desktop/one.txt"),
            PathBuf::from("/desktop/two.png"),
        ];

        assert!(!move_paths(
            &mut items,
            &paths,
            Path::new("/desktop/one.txt"),
            18,
            GRID_COLUMNS,
            GRID_ROWS,
            GRID_CAPACITY,
        ));
        assert_eq!(items, before);
    }

    #[test]
    fn dragging_a_selected_group_including_trash_moves_every_selected_item() {
        let mut trash = file("trash", 1);
        trash.path = PathBuf::from(super::TRASH_URI);
        let selected = HashSet::from([
            PathBuf::from("/desktop/one.txt"),
            PathBuf::from(super::TRASH_URI),
            PathBuf::from("/desktop/two.png"),
        ]);
        let (_, snapshots) = std::sync::mpsc::channel();
        let (commands, _command_rx) = std::sync::mpsc::channel();
        let mut grid = DesktopFileGrid {
            enabled: true,
            items: vec![file("one.txt", 0), trash, file("two.png", 2)],
            pressed: None,
            selection: None,
            selected_paths: selected.clone(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: false,
            grid_columns: 4,
            grid_rows: 2,
            icon_size: 12,
            capacity: 8,
            revision: 1,
            wallpaper: None,
            snapshots,
            commands,
        };
        let paths = drag_paths_for_selection(&grid.selected_paths, Path::new(super::TRASH_URI));

        assert_eq!(paths.iter().cloned().collect::<HashSet<_>>(), selected);
        assert!(grid.drop_files(&paths, Path::new(super::TRASH_URI), 5));

        let slots = grid
            .items
            .iter()
            .map(|item| (item.path.as_path(), item.slot))
            .collect::<HashMap<_, _>>();
        assert_eq!(slots[Path::new("/desktop/one.txt")], 4);
        assert_eq!(slots[Path::new(super::TRASH_URI)], 5);
        assert_eq!(slots[Path::new("/desktop/two.png")], 6);
    }

    #[test]
    fn dropping_a_selected_group_on_trash_queues_trash_instead_of_swapping_cells() {
        let first = file("first.txt", 0);
        let mut trash = file("trash", 1);
        trash.path = PathBuf::from(super::TRASH_URI);
        let second = file("second.png", 2);
        let items = vec![first.clone(), trash.clone(), second.clone()];
        let (snapshot_tx, snapshots) = std::sync::mpsc::channel();
        drop(snapshot_tx);
        let (commands, command_rx) = std::sync::mpsc::channel();
        let mut grid = DesktopFileGrid {
            enabled: true,
            items: items.clone(),
            pressed: None,
            selection: None,
            selected_paths: HashSet::new(),
            last_click: None,
            context_menu: None,
            rename: None,
            creation: None,
            keyboard_focused: false,
            grid_columns: 4,
            grid_rows: 2,
            icon_size: 12,
            capacity: 8,
            revision: 1,
            wallpaper: None,
            snapshots,
            commands,
        };
        let dragged_paths = vec![
            first.path.clone(),
            PathBuf::from(super::TRASH_URI),
            second.path.clone(),
        ];

        assert!(grid.drop_files(&dragged_paths, &first.path, trash.slot));
        assert_eq!(grid.items, items);
        let Ok(GridCommand::MoveToTrash(paths)) = command_rx.try_recv() else {
            panic!("dropping a group on Trash must queue a trash operation");
        };
        assert_eq!(paths, vec![first.path, second.path]);
        assert!(command_rx.try_recv().is_err());
    }

    #[test]
    fn dragging_a_selected_file_captures_the_group_but_other_files_drag_alone() {
        let selected = HashSet::from([
            PathBuf::from("/desktop/one.txt"),
            PathBuf::from("/desktop/two.png"),
        ]);
        let selected_drag = drag_paths_for_selection(&selected, Path::new("/desktop/one.txt"));
        assert_eq!(selected_drag.into_iter().collect::<HashSet<_>>(), selected);
        assert_eq!(
            drag_paths_for_selection(&selected, Path::new("/desktop/three.pdf")),
            vec![PathBuf::from("/desktop/three.pdf")]
        );
    }

    #[test]
    fn saved_positions_are_unique_bounded_and_round_trip_as_index_cache() {
        let root = std::env::temp_dir().join(format!(
            "dock-desktop-grid-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("desktop_grid_index.json");
        let positions = positions_from_entries(
            vec![
                CachedPosition {
                    path: PathBuf::from("/desktop/a"),
                    slot: 7,
                },
                CachedPosition {
                    path: PathBuf::from("/desktop/b"),
                    slot: 7,
                },
                CachedPosition {
                    path: PathBuf::from("/desktop/c"),
                    slot: GRID_CAPACITY,
                },
                CachedPosition {
                    path: PathBuf::from(super::TRASH_URI),
                    slot: 12,
                },
            ],
            GRID_CAPACITY,
        );
        assert_eq!(positions.len(), 2);
        assert_eq!(positions.get(Path::new(super::TRASH_URI)), Some(&12));
        save_positions(&path, &positions, GRID_CAPACITY).unwrap();
        assert_eq!(load_positions(&path, GRID_CAPACITY), positions);
        std::fs::remove_dir_all(root).unwrap();
    }
}
