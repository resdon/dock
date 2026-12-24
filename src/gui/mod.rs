//! Reusable declarative GUI models with renderer and Wayland adapters.
//!
//! These types describe logical-pixel geometry, appearance, state, and possible
//! interactions. [`render`] adapts built-in models to renderer-owned `wgpu-api`
//! commands, while [`wayland`] binds models to app-owned surfaces and routes
//! pointer/keyboard events. Surface creation, texture allocation, presentation,
//! persistence, and application command execution remain with the host.
#![deny(missing_docs)]

pub mod generic_window;
pub mod render;
pub mod runtime;
pub mod wayland;

pub use generic_window::{
    AccessibilityMetadata, AnimationEasing, AnimationKeyframe, AnimationRepeat, AnimationSpec,
    AnimationTrigger, AxisDomain, BindingMode, Button, ButtonClickBehavior, ButtonDomain,
    ButtonHighlight, CommandArgument, CommandArgumentBinding, CommandBinding, CustomTexture,
    DataBinding, DataSource, DimensionMode, DragSelection, DynamicValue, ElementBehavior,
    EventBinding, GenericWindow, GuiValidationError, HitTestMode, Image, InteractionEvent, Label,
    LayoutPolicy, MAX_POPUP_MENU_DEPTH, PopupMenu, PopupMenuItem, PopupMenuItemKind, ProgressBar,
    ProgressBarOrientation, SelectionOperation, Table, TableBorderSides, TableBorders,
    TableCellAlignment, TableColumn, TableDomain, TableLength, TableRow, TableRowProperties,
    TableScrollbarMode, TableSelectionMode, TableSortDirection, TableSortMode, TextField,
    TextSelection, TextureRegion, TextureStates, WindowBorderStyle, WindowDimensions,
    WindowElement, WindowFooter, WindowHeader, WindowHeaderButton, WindowSection,
};

pub use render::{
    GuiTheme, GuiVisualState, GuiWindow, ValidatedGuiWindow, build_draw_commands, validate_window,
};
pub use runtime::{
    GuiAccessibilityAction, GuiAccessibilityNode, GuiAction, GuiOperation, GuiWindowRuntime,
};
pub use wayland::GuiSurfaceRegistry;
