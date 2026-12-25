//! Renderer-independent GUI state, component composition, and interaction metadata.
//!
//! Geometry in these models uses logical pixels relative to the owning parent;
//! texture regions use normalized UV coordinates. The models own only ordinary
//! Rust data and texture keys, not renderer handles, surfaces, files, or tasks.
//! `is_valid` methods reject malformed in-memory values; they do not parse,
//! deserialize, normalize, or automatically repair external representations.
#![deny(missing_docs)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use wgpu_api::Color;

use crate::geometry::{Point, Rect};

/// Maximum submenu depth accepted by the built-in renderer and input runtime.
///
/// # Invariants
/// The bounded depth keeps nested submenu rendering and hit-testing stack use
/// finite even when public model fields are changed after initial validation.
pub const MAX_POPUP_MENU_DEPTH: usize = 32;

/// A path-qualified validation problem in a declarative GUI model.
///
/// Validation reports describe invalid in-memory values; they do not parse or
/// repair serialized data. The caller owns the model and decides how to correct it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiValidationError {
    /// Path to the invalid property, relative to the model being validated.
    pub path: String,
    /// Human-readable reason the property or its relationship is invalid.
    pub message: String,
}

impl GuiValidationError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for GuiValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for GuiValidationError {}

/// Logical-pixel dimensions for windows, sections, and table viewports.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowDimensions {
    /// Window width in logical pixels.
    pub width: f64,
    /// Window height in logical pixels.
    pub height: f64,
}

impl WindowDimensions {
    /// Creates dimensions in logical pixels.
    pub fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }

    /// Returns whether both dimensions are finite and non-negative.
    pub fn is_valid(self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width >= 0.0 && self.height >= 0.0
    }
}

fn logical_rect_has_finite_edges(position: Point, dimensions: WindowDimensions) -> bool {
    position.x.is_finite()
        && position.y.is_finite()
        && dimensions.is_valid()
        && (position.x + dimensions.width).is_finite()
        && (position.y + dimensions.height).is_finite()
}

fn finite_scroll_offset(offset: f64) -> f64 {
    if offset.is_finite() {
        offset.max(0.0)
    } else {
        0.0
    }
}

/// Normalized source-texture coordinates for a non-empty custom texture region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureRegion {
    /// Left UV coordinate in the inclusive `[0, 1]` range.
    pub u_min: f64,
    /// Top UV coordinate in the inclusive `[0, 1]` range.
    pub v_min: f64,
    /// Right UV coordinate in the inclusive `[0, 1]` range.
    pub u_max: f64,
    /// Bottom UV coordinate in the inclusive `[0, 1]` range.
    pub v_max: f64,
}

impl TextureRegion {
    /// Creates a normalized texture region.
    pub fn new(u_min: f64, v_min: f64, u_max: f64, v_max: f64) -> Self {
        Self {
            u_min,
            v_min,
            u_max,
            v_max,
        }
    }

    /// Returns whether UVs are finite, within `[0, 1]`, and form a non-empty rectangle.
    pub fn is_valid(self) -> bool {
        [self.u_min, self.v_min, self.u_max, self.v_max]
            .into_iter()
            .all(|coordinate| coordinate.is_finite() && (0.0..=1.0).contains(&coordinate))
            && self.u_min < self.u_max
            && self.v_min < self.v_max
    }
}

impl Default for TextureRegion {
    fn default() -> Self {
        Self::new(0.0, 0.0, 1.0, 1.0)
    }
}

/// Renderer-independent reference to a caller-provided texture resource.
///
/// `key` is resolved by the consuming application; this model never loads or
/// owns a texture or exposes renderer-specific resource handles.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomTexture {
    /// Application-defined resource key, such as an asset path or cache key.
    pub key: String,
    /// Normalized UV region to sample from the resolved texture.
    pub region: TextureRegion,
}

impl CustomTexture {
    /// Creates a reference to a complete caller-managed texture.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            region: TextureRegion::default(),
        }
    }

    /// Returns whether the resource key and normalized UV region are valid.
    pub fn is_valid(&self) -> bool {
        !self.key.trim().is_empty() && self.region.is_valid()
    }
}

/// A texture override for a component interaction or visual state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextureStates {
    /// Ordinary-state fallback used when the component has no base `texture`.
    pub normal: Option<CustomTexture>,
    /// Texture used while the pointer is over the component.
    pub hovered: Option<CustomTexture>,
    /// Texture used while the component is pressed.
    pub pressed: Option<CustomTexture>,
    /// Texture used while the component is disabled.
    pub disabled: Option<CustomTexture>,
    /// Texture used while the component has keyboard focus.
    pub focused: Option<CustomTexture>,
    /// Texture used while the component is selected.
    pub selected: Option<CustomTexture>,
}

impl TextureStates {
    /// Returns whether every supplied texture reference is valid.
    pub fn is_valid(&self) -> bool {
        [
            &self.normal,
            &self.hovered,
            &self.pressed,
            &self.disabled,
            &self.focused,
            &self.selected,
        ]
        .into_iter()
        .all(|texture| texture.as_ref().is_none_or(CustomTexture::is_valid))
    }
}

/// Easing function for a declarative animation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimationEasing {
    /// Progress changes linearly with time.
    Linear,
    /// Progress accelerates from rest.
    EaseIn,
    /// Progress decelerates toward rest.
    EaseOut,
    /// Progress accelerates and then decelerates.
    EaseInOut,
    /// Cubic Bézier control points; x values must be in `[0, 1]`.
    CubicBezier {
        /// First control-point x coordinate.
        x1: f64,
        /// First control-point y coordinate.
        y1: f64,
        /// Second control-point x coordinate.
        x2: f64,
        /// Second control-point y coordinate.
        y2: f64,
    },
}

impl Default for AnimationEasing {
    fn default() -> Self {
        Self::EaseInOut
    }
}

impl AnimationEasing {
    /// Returns whether this easing function has valid control points.
    pub fn is_valid(self) -> bool {
        match self {
            Self::CubicBezier { x1, y1, x2, y2 } => {
                x1.is_finite()
                    && y1.is_finite()
                    && x2.is_finite()
                    && y2.is_finite()
                    && (0.0..=1.0).contains(&x1)
                    && (0.0..=1.0).contains(&x2)
            }
            _ => true,
        }
    }
}

/// Cause that starts an animation on a component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnimationTrigger {
    /// Start when the component is created.
    Mount,
    /// Start when the component becomes visible.
    Show,
    /// Start when the component becomes hidden.
    Hide,
    /// Start when the pointer enters the component.
    Hover,
    /// Start when the component is pressed.
    Press,
    /// Start when the component receives keyboard focus.
    Focus,
    /// Start when bound data changes.
    DataChange,
    /// Start when the host explicitly requests it.
    #[default]
    Manual,
}

/// Number of times an animation should play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnimationRepeat {
    /// Play once.
    #[default]
    Once,
    /// Play the specified number of times; zero is invalid.
    Count(u32),
    /// Repeat until the consuming UI cancels the animation.
    Infinite,
}

/// One value at a normalized point in an animation timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimationKeyframe {
    /// Timeline position in the inclusive `[0, 1]` range.
    pub offset: f64,
    /// Numeric value for the configured target property.
    pub value: f64,
    /// Optional easing from this keyframe to the next one.
    pub easing: Option<AnimationEasing>,
}

/// Renderer-independent animation description for a component property.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationSpec {
    /// Stable identifier for this animation.
    pub id: String,
    /// Component property name that the consuming UI animates.
    pub property: String,
    /// Event that starts this animation.
    pub trigger: AnimationTrigger,
    /// Ordered keyframes; offsets must be strictly increasing.
    pub keyframes: Vec<AnimationKeyframe>,
    /// Duration in seconds.
    pub duration_seconds: f64,
    /// Delay before playback in seconds.
    pub delay_seconds: f64,
    /// Easing used when a keyframe does not specify one.
    pub easing: AnimationEasing,
    /// Playback count or repeat policy.
    pub repeat: AnimationRepeat,
    /// Whether alternate iterations reverse direction.
    pub alternate: bool,
}

impl AnimationSpec {
    /// Creates a one-shot animation with a caller-provided property and keyframes.
    pub fn new(
        id: impl Into<String>,
        property: impl Into<String>,
        trigger: AnimationTrigger,
        duration_seconds: f64,
        keyframes: Vec<AnimationKeyframe>,
    ) -> Self {
        Self {
            id: id.into(),
            property: property.into(),
            trigger,
            keyframes,
            duration_seconds,
            delay_seconds: 0.0,
            easing: AnimationEasing::default(),
            repeat: AnimationRepeat::default(),
            alternate: false,
        }
    }

    /// Returns whether its target, timing, easing, and keyframes are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && !self.property.trim().is_empty()
            && self.duration_seconds.is_finite()
            && self.duration_seconds >= 0.0
            && self.delay_seconds.is_finite()
            && self.delay_seconds >= 0.0
            && self.easing.is_valid()
            && !matches!(self.repeat, AnimationRepeat::Count(0))
            && !self.keyframes.is_empty()
            && self.keyframes.iter().all(|keyframe| {
                keyframe.offset.is_finite()
                    && (0.0..=1.0).contains(&keyframe.offset)
                    && keyframe.value.is_finite()
                    && keyframe.easing.is_none_or(AnimationEasing::is_valid)
            })
            && self
                .keyframes
                .windows(2)
                .all(|pair| pair[0].offset < pair[1].offset)
    }
}

/// Sizing behavior for one layout axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DimensionMode {
    /// Keep the component's preferred dimension.
    #[default]
    Fixed,
    /// Keep the host-measured content dimension, subject to min/max constraints.
    FitContent,
    /// Request the full available dimension, subject to min/max constraints.
    Fill,
    /// Use a fraction of available space in the inclusive `[0, 1]` range.
    Percent(f64),
}

impl DimensionMode {
    /// Returns whether this sizing mode is valid.
    pub fn is_valid(self) -> bool {
        match self {
            Self::Percent(value) => value.is_finite() && (0.0..=1.0).contains(&value),
            _ => true,
        }
    }
}

/// Dynamic sizing and stacking policy for a component.
///
/// The built-in GUI renderer consumes `z_index` for sibling draw order. A host
/// layout pass resolves sizing modes and distributes remaining space using
/// `grow`/`shrink`; the renderer does not reposition or resize model geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutPolicy {
    /// Width sizing strategy.
    pub width: DimensionMode,
    /// Height sizing strategy.
    pub height: DimensionMode,
    /// Minimum width and height in logical pixels.
    pub min_size: WindowDimensions,
    /// Optional maximum width and height in logical pixels.
    pub max_size: Option<WindowDimensions>,
    /// Relative growth weight when the parent distributes extra space.
    pub grow: f64,
    /// Relative shrink weight when the parent has insufficient space.
    pub shrink: f64,
    /// Draw stacking order; larger values are above smaller values.
    pub z_index: i32,
}

impl LayoutPolicy {
    /// Returns whether sizing modes, constraints, and flex weights are valid.
    pub fn is_valid(self) -> bool {
        self.width.is_valid()
            && self.height.is_valid()
            && self.min_size.is_valid()
            && self.max_size.is_none_or(|max_size| {
                max_size.is_valid()
                    && max_size.width >= self.min_size.width
                    && max_size.height >= self.min_size.height
            })
            && self.grow.is_finite()
            && self.grow >= 0.0
            && self.shrink.is_finite()
            && self.shrink >= 0.0
    }

    /// Resolves preferred dimensions against a host-provided available size.
    ///
    /// `Fixed` and `FitContent` use the corresponding preferred dimension;
    /// `Fill` uses the full available dimension; `Percent` uses that fraction of
    /// the available dimension. The result is clamped to this policy's min/max
    /// bounds. `grow` and `shrink` remain parent-layout weights and are not
    /// distributed by this per-component calculation.
    ///
    /// # Units
    /// All dimensions use logical pixels. The host supplies the preferred size
    /// (for example, intrinsic content size) and the available size assigned to
    /// this component by its parent.
    ///
    /// # Errors
    /// Returns `None` when the policy or either supplied size is invalid.
    pub fn resolve_size(
        self,
        preferred: WindowDimensions,
        available: WindowDimensions,
    ) -> Option<WindowDimensions> {
        if !self.is_valid() || !preferred.is_valid() || !available.is_valid() {
            return None;
        }

        let resolve_axis =
            |mode: DimensionMode, preferred: f64, available: f64, min: f64, max: Option<f64>| {
                let requested = match mode {
                    DimensionMode::Fixed | DimensionMode::FitContent => preferred,
                    DimensionMode::Fill => available,
                    DimensionMode::Percent(fraction) => available * fraction,
                };
                requested.max(min).min(max.unwrap_or(f64::INFINITY))
            };

        Some(WindowDimensions::new(
            resolve_axis(
                self.width,
                preferred.width,
                available.width,
                self.min_size.width,
                self.max_size.map(|size| size.width),
            ),
            resolve_axis(
                self.height,
                preferred.height,
                available.height,
                self.min_size.height,
                self.max_size.map(|size| size.height),
            ),
        ))
    }
}

impl Default for LayoutPolicy {
    fn default() -> Self {
        Self {
            width: DimensionMode::Fixed,
            height: DimensionMode::Fixed,
            min_size: WindowDimensions::default(),
            max_size: None,
            grow: 0.0,
            shrink: 1.0,
            z_index: 0,
        }
    }
}

/// Typed dynamic value transported by data bindings and command payloads.
#[derive(Clone, Debug, PartialEq)]
pub enum DynamicValue {
    /// Explicit absence of a value.
    Null,
    /// Boolean state.
    Boolean(bool),
    /// Finite numeric value.
    Number(f64),
    /// UTF-8 text.
    Text(String),
    /// Ordered values.
    Array(Vec<DynamicValue>),
    /// Named values.
    Object(BTreeMap<String, DynamicValue>),
}

impl DynamicValue {
    /// Returns whether this value and all nested numeric values are finite.
    pub fn is_valid(&self) -> bool {
        let mut pending = vec![self];
        while let Some(value) = pending.pop() {
            match value {
                Self::Number(number) if !number.is_finite() => return false,
                Self::Array(values) => pending.extend(values.iter()),
                Self::Object(values) => pending.extend(values.values()),
                Self::Null | Self::Boolean(_) | Self::Number(_) | Self::Text(_) => {}
            }
        }
        true
    }
}

/// Origin for a dynamically bound value or command argument.
#[derive(Clone, Debug, PartialEq)]
pub enum DataSource {
    /// Application or model path, such as `settings.theme.primary`.
    ModelPath(String),
    /// Property on another component, addressed by stable element ID.
    ElementProperty {
        /// Stable ID of the source element.
        element_id: String,
        /// Property name on the source element.
        property: String,
    },
    /// Argument supplied to an incoming application command.
    CommandArgument {
        /// Incoming command identifier.
        command_id: String,
        /// Argument name in that command's payload.
        argument: String,
    },
    /// A constant value supplied in the component description.
    Literal(DynamicValue),
}

impl DataSource {
    /// Returns whether this source has valid identifiers and value data.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::ModelPath(path) => !path.trim().is_empty(),
            Self::ElementProperty {
                element_id,
                property,
            } => !element_id.trim().is_empty() && !property.trim().is_empty(),
            Self::CommandArgument {
                command_id,
                argument,
            } => !command_id.trim().is_empty() && !argument.trim().is_empty(),
            Self::Literal(value) => value.is_valid(),
        }
    }
}

/// Direction and update policy for a property/data-source binding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BindingMode {
    /// Data flows from the source into the component.
    #[default]
    OneWay,
    /// Data flows both into and out of the component.
    TwoWay,
    /// Read the source once when the component is initialized.
    OneTime,
}

/// Maps an external data path to a component property.
#[derive(Clone, Debug, PartialEq)]
pub struct DataBinding {
    /// Application model path, another component property, or a literal.
    pub source: DataSource,
    /// Property name on the component to update.
    pub target: String,
    /// Source/component synchronization policy.
    pub mode: BindingMode,
    /// Value used when the host has no value at `source`.
    pub fallback: Option<DynamicValue>,
}

impl DataBinding {
    /// Creates a one-way binding from an external data path to a component property.
    pub fn new(source: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            source: DataSource::ModelPath(source.into()),
            target: target.into(),
            mode: BindingMode::OneWay,
            fallback: None,
        }
    }

    /// Creates a binding that reads another component's property.
    pub fn from_element(
        element_id: impl Into<String>,
        property: impl Into<String>,
        target: impl Into<String>,
    ) -> Self {
        Self {
            source: DataSource::ElementProperty {
                element_id: element_id.into(),
                property: property.into(),
            },
            target: target.into(),
            mode: BindingMode::OneWay,
            fallback: None,
        }
    }

    /// Returns whether source, target, fallback, and binding direction are valid.
    ///
    /// Two-way bindings require a writable model path or another element property;
    /// command arguments and literals are read-only sources.
    pub fn is_valid(&self) -> bool {
        self.source.is_valid()
            && !self.target.trim().is_empty()
            && self.fallback.as_ref().is_none_or(DynamicValue::is_valid)
            && (self.mode != BindingMode::TwoWay
                || matches!(
                    &self.source,
                    DataSource::ModelPath(_) | DataSource::ElementProperty { .. }
                ))
    }
}

/// Input that can be handled by a declarative component event binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteractionEvent {
    /// Primary pointer activation.
    Click,
    /// Secondary pointer activation.
    RightClick,
    /// Pointer enters or leaves the hit region.
    PointerEnter,
    /// Pointer leaves the hit region.
    PointerLeave,
    /// Pointer drag starts, updates, or ends.
    DragStart,
    /// Pointer position changes during a drag.
    Drag,
    /// Pointer drag ends or is released.
    DragEnd,
    /// Component receives or loses keyboard focus.
    Focus,
    /// Component loses keyboard focus.
    Blur,
    /// Keyboard key is pressed or released.
    KeyDown,
    /// Keyboard key is released.
    KeyUp,
    /// Text field value changes or is submitted.
    ValueChanged,
    /// Text field submits its current value.
    Submit,
    /// Table selection, sorting, or row interaction changes.
    SelectionChanged,
    /// Table sort state changes.
    SortChanged,
    /// A table row is activated.
    RowActivated,
    /// Component or popup is dismissed.
    Dismiss,
}

/// Pointer hit-testing policy for a component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HitTestMode {
    /// Use the component's ordinary hit area and interaction capabilities.
    #[default]
    Auto,
    /// Ignore pointer input for this component.
    None,
    /// Only descendants may receive pointer input.
    ChildrenOnly,
    /// The component receives input, but its descendants do not.
    BoxOnly,
}

/// One named argument sourced from a host data path when an event fires.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandArgument {
    /// Argument name understood by the command handler.
    pub name: String,
    /// Component, model, command, or literal data used to populate the argument.
    pub source: DataSource,
}

/// Maps an argument in an incoming command payload to a component property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandArgumentBinding {
    /// Argument name in the incoming command payload.
    pub argument: String,
    /// Component property that receives the argument.
    pub target_property: String,
}

/// Routes a component event to an application-defined command.
#[derive(Clone, Debug, PartialEq)]
pub struct EventBinding {
    /// Event that invokes this command.
    pub event: InteractionEvent,
    /// Host-defined command identifier; the GUI model never executes it.
    pub command_id: String,
    /// Data-source mappings included in the command payload.
    pub arguments: Vec<CommandArgument>,
}

impl EventBinding {
    /// Creates an event route without payload arguments.
    pub fn new(event: InteractionEvent, command_id: impl Into<String>) -> Self {
        Self {
            event,
            command_id: command_id.into(),
            arguments: Vec::new(),
        }
    }

    /// Returns whether command and payload mapping identifiers are non-empty.
    pub fn is_valid(&self) -> bool {
        !self.command_id.trim().is_empty()
            && self
                .arguments
                .iter()
                .all(|argument| !argument.name.trim().is_empty() && argument.source.is_valid())
    }
}

/// Maps an incoming host command to a component property.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandBinding {
    /// Host-defined incoming command identifier.
    pub command_id: String,
    /// Component property to receive the command payload; `None` means the host
    /// handles the command as an action without mutating a bound property.
    pub target_property: Option<String>,
    /// Incoming payload mappings for commands that update multiple properties.
    pub arguments: Vec<CommandArgumentBinding>,
}

impl CommandBinding {
    /// Creates an incoming command binding for a component property.
    pub fn new(command_id: impl Into<String>, target_property: impl Into<String>) -> Self {
        Self {
            command_id: command_id.into(),
            target_property: Some(target_property.into()),
            arguments: Vec::new(),
        }
    }

    /// Creates an incoming command binding that is routed to application logic only.
    pub fn action(command_id: impl Into<String>) -> Self {
        Self {
            command_id: command_id.into(),
            target_property: None,
            arguments: Vec::new(),
        }
    }

    /// Adds an incoming payload argument to component-property mapping.
    pub fn with_argument(
        mut self,
        argument: impl Into<String>,
        target_property: impl Into<String>,
    ) -> Self {
        self.arguments.push(CommandArgumentBinding {
            argument: argument.into(),
            target_property: target_property.into(),
        });
        self
    }

    /// Returns whether command and optional property identifiers are non-empty.
    pub fn is_valid(&self) -> bool {
        !self.command_id.trim().is_empty()
            && self
                .target_property
                .as_ref()
                .is_none_or(|property| !property.trim().is_empty())
            && self.arguments.iter().all(|argument| {
                !argument.argument.trim().is_empty() && !argument.target_property.trim().is_empty()
            })
    }
}

/// Accessible metadata consumed by assistive technology or host UI tooling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccessibilityMetadata {
    /// Human-readable name for the component.
    pub label: Option<String>,
    /// Longer description of the component or its current purpose.
    pub description: Option<String>,
    /// Host-defined semantic role, such as `button` or `dialog`.
    pub role: Option<String>,
}

impl AccessibilityMetadata {
    /// Returns whether supplied labels and roles contain non-whitespace text.
    pub fn is_valid(&self) -> bool {
        [&self.label, &self.description, &self.role]
            .into_iter()
            .all(|value| value.as_ref().is_none_or(|value| !value.trim().is_empty()))
    }
}

/// Shared declarative behavior and extensibility metadata for GUI components.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementBehavior {
    /// Optional visibility override; `Some(false)` hides and `Some(true)` cannot
    /// override an invisible parent.
    pub visible: Option<bool>,
    /// Optional interaction override; `Some(false)` disables and `Some(true)` cannot
    /// override a disabled parent.
    pub enabled: Option<bool>,
    /// Opacity multiplier in `[0, 1]`, multiplied through descendants.
    pub opacity: f64,
    /// Pointer hit-testing policy.
    pub hit_test: HitTestMode,
    /// Dynamic sizing, flex, and stacking policy.
    pub layout: LayoutPolicy,
    /// State-specific custom textures.
    pub textures: TextureStates,
    /// Component-property animations.
    pub animations: Vec<AnimationSpec>,
    /// Data-source/property bindings.
    pub data_bindings: Vec<DataBinding>,
    /// Component-event to application-command routes.
    pub event_bindings: Vec<EventBinding>,
    /// Incoming application-command subscriptions.
    pub command_bindings: Vec<CommandBinding>,
    /// Keyboard focus behavior and ordering within a focus scope.
    pub focusable: bool,
    /// Optional keyboard order: positive values run first, then implicit/zero
    /// entries in document order; negative values are omitted from Tab traversal.
    pub tab_index: Option<i32>,
    /// Optional pointer tooltip.
    pub tooltip: Option<String>,
    /// Screen-reader and automation metadata.
    pub accessibility: AccessibilityMetadata,
    /// Application-defined key/value extensions for consumer-specific needs.
    pub custom_properties: BTreeMap<String, DynamicValue>,
}

impl Default for ElementBehavior {
    fn default() -> Self {
        Self {
            visible: None,
            enabled: None,
            opacity: 1.0,
            hit_test: HitTestMode::Auto,
            layout: LayoutPolicy::default(),
            textures: TextureStates::default(),
            animations: Vec::new(),
            data_bindings: Vec::new(),
            event_bindings: Vec::new(),
            command_bindings: Vec::new(),
            focusable: false,
            tab_index: None,
            tooltip: None,
            accessibility: AccessibilityMetadata::default(),
            custom_properties: BTreeMap::new(),
        }
    }
}

impl ElementBehavior {
    /// Resolves visibility against a component's own value or inherited parent state.
    pub fn is_visible(&self, inherited: bool) -> bool {
        inherited && self.visible.unwrap_or(true)
    }

    /// Resolves enablement against a component's own value or inherited parent state.
    pub fn is_enabled(&self, inherited: bool) -> bool {
        inherited && self.enabled.unwrap_or(true)
    }
    /// Returns whether all nested animation, binding, layout, and metadata values are valid.
    pub fn is_valid(&self) -> bool {
        self.opacity.is_finite()
            && (0.0..=1.0).contains(&self.opacity)
            && self.layout.is_valid()
            && self.textures.is_valid()
            && self.animations.iter().all(AnimationSpec::is_valid)
            && self.data_bindings.iter().all(DataBinding::is_valid)
            && self.event_bindings.iter().all(EventBinding::is_valid)
            && self.command_bindings.iter().all(CommandBinding::is_valid)
            && self
                .tooltip
                .as_ref()
                .is_none_or(|tooltip| !tooltip.trim().is_empty())
            && self.accessibility.is_valid()
            && self
                .custom_properties
                .iter()
                .all(|(key, value)| !key.trim().is_empty() && value.is_valid())
    }
}

/// Inclusive range of allowed logical-pixel positions along one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisDomain {
    /// Smallest allowed coordinate.
    pub min: f64,
    /// Largest allowed coordinate.
    pub max: f64,
}

impl AxisDomain {
    /// Creates an inclusive coordinate range.
    pub fn new(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    /// Returns whether `value` lies within this inclusive range.
    pub fn contains(self, value: f64) -> bool {
        value >= self.min && value <= self.max
    }

    /// Returns whether the bounds are ordered and contain no `NaN` values.
    pub fn is_valid(self) -> bool {
        !self.min.is_nan() && !self.max.is_nan() && self.min <= self.max
    }
}

impl Default for AxisDomain {
    fn default() -> Self {
        Self {
            min: f64::NEG_INFINITY,
            max: f64::INFINITY,
        }
    }
}

/// Allowed top-left positions for a draggable [`Button`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ButtonDomain {
    /// Allowed horizontal position, in logical pixels relative to the parent.
    pub x: AxisDomain,
    /// Allowed vertical position, in logical pixels relative to the parent.
    pub y: AxisDomain,
}

impl ButtonDomain {
    /// Creates horizontal and vertical position ranges.
    pub fn new(x: AxisDomain, y: AxisDomain) -> Self {
        Self { x, y }
    }

    /// Returns whether a candidate position is within both inclusive ranges.
    pub fn contains(self, position: Point) -> bool {
        self.x.contains(position.x) && self.y.contains(position.y)
    }

    /// Returns whether both axis ranges have ordered, non-`NaN` bounds.
    pub fn is_valid(self) -> bool {
        self.x.is_valid() && self.y.is_valid()
    }
}

/// Click interaction preset for a [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonClickBehavior {
    /// Alternates between two states on successive clicks.
    Toggle,
    /// Plays a brief bounce response when clicked.
    Bounce,
    /// Advances to the next state or item when clicked.
    Iterative,
    /// Runs an animation configured by the consuming UI.
    Animation,
}

/// Visual treatment used when a [`Button`] is highlighted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonHighlight {
    /// Use the consuming UI's default highlight treatment.
    #[default]
    Default,
    /// Animate the highlight using the consuming UI's animation policy.
    Animation,
}

/// Renderer-independent button element for a window section or footer.
///
/// This type records geometry and interaction capabilities only; it does not
/// render the button, move it, or execute a click behavior.
#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    /// Stable identifier for this button.
    pub id: String,
    /// User-visible text; kept separate from the stable interaction identifier.
    pub label: String,
    /// Optional text color override; otherwise the renderer theme is used.
    pub label_color: Option<Color>,
    /// Rounded-corner radius in logical pixels; zero keeps square corners.
    pub corner_radius: f64,
    /// Top-left position in logical pixels relative to the parent component.
    pub position: Point,
    /// Button hit-area size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Optional semantic role when this button is a window-header control.
    pub header_role: Option<WindowHeaderButton>,
    /// Optional texture reference resolved and owned by the consuming renderer.
    pub texture: Option<CustomTexture>,
    /// Whether the consuming UI may allow the button to be dragged.
    pub draggable: bool,
    /// Click behavior, or `None` when the button is not clickable.
    pub clickable: Option<ButtonClickBehavior>,
    /// Highlight treatment used by the consuming UI.
    pub highlight: ButtonHighlight,
    /// Allowed top-left position ranges for drag movement.
    pub domain: ButtonDomain,
    /// Shared animation, binding, event, dynamic-layout, and accessibility metadata.
    pub behavior: ElementBehavior,
}

impl Button {
    /// Creates a button with dragging and clicking disabled and no position limits.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use logical pixels relative to the parent
    /// section or footer. The domain uses the same coordinate space.
    ///
    /// # Invariants
    /// This model does not create renderer resources or perform interactions.
    pub fn new(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        let id = id.into();
        Self {
            label: id.clone(),
            label_color: None,
            corner_radius: 0.0,
            id,
            position,
            dimensions,
            header_role: None,
            texture: None,
            draggable: false,
            clickable: None,
            highlight: ButtonHighlight::default(),
            domain: ButtonDomain::default(),
            behavior: ElementBehavior::default(),
        }
    }

    /// Sets the user-visible text without changing this button's stable ID.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets an explicit RGBA color for the button label.
    pub fn with_label_color(mut self, color: Color) -> Self {
        self.label_color = Some(color);
        self
    }

    /// Sets the button corner radius in logical pixels.
    pub fn with_corner_radius(mut self, radius: f64) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Marks this button as a rich window-header control with the supplied role.
    pub fn with_header_role(mut self, role: WindowHeaderButton) -> Self {
        self.header_role = Some(role);
        self
    }

    /// Returns whether geometry, drag bounds, texture, and shared behavior are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.corner_radius.is_finite()
            && self.corner_radius >= 0.0
            && self.label_color.is_none_or(|color| {
                [color.r, color.g, color.b, color.a]
                    .into_iter()
                    .all(|component| component.is_finite() && (0.0..=1.0).contains(&component))
            })
            && self.domain.is_valid()
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }
}

/// Border rendering style for a window component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowBorderStyle {
    /// Render a dashed outline.
    #[default]
    Dashed,
    /// Render a continuous outline.
    Full,
    /// Do not render an outline.
    None,
}

/// Inclusive allowed top-left position ranges for a table inside its parent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TableDomain {
    /// Allowed horizontal position, in logical pixels relative to the parent.
    pub x: AxisDomain,
    /// Allowed vertical position, in logical pixels relative to the parent.
    pub y: AxisDomain,
}

impl TableDomain {
    /// Creates horizontal and vertical position ranges in parent-relative logical pixels.
    pub fn new(x: AxisDomain, y: AxisDomain) -> Self {
        Self { x, y }
    }

    /// Returns whether a candidate position lies within both inclusive ranges.
    pub fn contains(self, position: Point) -> bool {
        self.x.contains(position.x) && self.y.contains(position.y)
    }

    /// Returns whether both axis ranges have ordered, non-`NaN` bounds.
    pub fn is_valid(self) -> bool {
        self.x.is_valid() && self.y.is_valid()
    }
}

/// When the table should display its scrollbars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableScrollbarMode {
    /// Do not display scrollbars; the consumer decides how overflow is handled.
    Never,
    /// Display scrollbars only when content exceeds the table viewport.
    #[default]
    WhenNeeded,
    /// Keep scrollbars visible even when all content fits.
    Always,
}

/// Fixed or content-driven table dimensions and their upper bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableLength {
    /// Current/requested viewport size in logical pixels.
    pub size: WindowDimensions,
    /// Maximum allowed viewport size; `None` leaves both dimensions without an explicit maximum.
    pub max_size: Option<WindowDimensions>,
    /// Whether the consumer may grow the viewport to fit content up to `max_size`.
    pub dynamic: bool,
    /// Scrollbar visibility policy for content that does not fit the viewport.
    pub scrollbar: TableScrollbarMode,
}

impl TableLength {
    /// Creates a table sizing policy with automatic scrollbars.
    ///
    /// # Units
    /// `size` and `max_size` use logical pixels. When `dynamic` is true, the
    /// consuming UI may grow `size` to fit content, without exceeding `max_size`.
    pub fn new(size: WindowDimensions, max_size: Option<WindowDimensions>, dynamic: bool) -> Self {
        Self {
            size,
            max_size,
            dynamic,
            scrollbar: TableScrollbarMode::default(),
        }
    }

    /// Returns whether dimensions are finite, non-negative, and within the optional maximum.
    pub fn is_valid(self) -> bool {
        self.size.is_valid()
            && self.max_size.is_none_or(|max_size| {
                max_size.is_valid()
                    && self.size.width <= max_size.width
                    && self.size.height <= max_size.height
            })
    }
}

impl Default for TableLength {
    fn default() -> Self {
        Self::new(WindowDimensions::default(), None, false)
    }
}

/// Sorting capability exposed by a table column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableSortMode {
    /// Sorting is disabled for this column.
    #[default]
    Disabled,
    /// Sorting is enabled without prescribing a visual transition.
    Enabled,
    /// Sorting is enabled and the consumer may animate its state change.
    Animated,
}

/// Current sort direction for a column that participates in table sorting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableSortDirection {
    /// Values are ordered from lowest to highest.
    Ascending,
    /// Values are ordered from highest to lowest.
    Descending,
}

/// Horizontal alignment for a table column's header and cell content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableCellAlignment {
    /// Align content to the leading edge.
    #[default]
    Start,
    /// Center content within the column.
    Center,
    /// Align content to the trailing edge.
    End,
}

/// Sides of table, row, or column borders that are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableBorderSides {
    /// Draw all four sides.
    #[default]
    All,
    /// Draw only the top and bottom sides.
    Horizontal,
    /// Draw only the left and right sides.
    Vertical,
    /// Draw only the top side.
    Top,
    /// Draw only the bottom side.
    Bottom,
}

/// Border style, thickness, and sides for a table, row, or column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableBorders {
    /// Dashed, continuous, or absent border treatment.
    pub style: WindowBorderStyle,
    /// Border thickness in logical pixels.
    pub thickness: f64,
    /// Which sides are drawn when the border style is not [`WindowBorderStyle::None`].
    pub sides: TableBorderSides,
}

impl TableBorders {
    /// Creates a border style and thickness in logical pixels.
    pub fn new(style: WindowBorderStyle, thickness: f64) -> Self {
        Self {
            style,
            thickness,
            sides: TableBorderSides::default(),
        }
    }

    /// Sets which sides are drawn, preserving the configured style and thickness.
    pub fn with_sides(mut self, sides: TableBorderSides) -> Self {
        self.sides = sides;
        self
    }

    /// Returns whether the border thickness is finite and non-negative.
    pub fn is_valid(self) -> bool {
        self.thickness.is_finite() && self.thickness >= 0.0
    }
}

impl Default for TableBorders {
    fn default() -> Self {
        Self::new(WindowBorderStyle::Full, 1.0)
    }
}

/// Interaction and visibility flags for a [`TableRow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRowProperties {
    /// Whether the row is included in layout and rendering.
    pub visible: bool,
    /// Whether the row accepts user interactions.
    pub enabled: bool,
    /// Whether the row may participate in table selection.
    pub selectable: bool,
    /// Whether the row is currently selected.
    pub selected: bool,
    /// Whether the row is currently highlighted, such as under pointer hover.
    pub highlighted: bool,
    /// Highlight treatment used by the consuming UI.
    pub highlight: ButtonHighlight,
    /// Whether the row may be reordered by dragging.
    pub draggable: bool,
    /// Whether the row accepts right-click/context-menu interaction.
    pub right_clickable: bool,
    /// Whether the row may be resized by the consuming UI.
    pub resizable: bool,
    /// Whether cell values in the row may be edited.
    pub editable: bool,
}

impl Default for TableRowProperties {
    fn default() -> Self {
        Self {
            visible: true,
            enabled: true,
            selectable: true,
            selected: false,
            highlighted: false,
            highlight: ButtonHighlight::default(),
            draggable: false,
            right_clickable: false,
            resizable: false,
            editable: false,
        }
    }
}

/// A row of values ordered to match a table's columns.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRow<Cell = String> {
    /// Stable identifier for this row.
    pub id: String,
    /// Row width in logical pixels; zero allows the table to use its content width.
    pub width: f64,
    /// Row height in logical pixels.
    pub height: f64,
    /// Optional cell text size in logical pixels; `None` derives it from row height.
    pub font_size: Option<f64>,
    /// Visibility, selection, editing, and drag capabilities for the row.
    pub properties: TableRowProperties,
    /// Cell values in the same order as the table's column list.
    pub cells: Vec<Cell>,
    /// Optional per-cell behavior in the same order as `cells`; empty means defaults.
    pub cell_behaviors: Vec<ElementBehavior>,
    /// Optional per-cell textures in the same order as `cells`; empty means no cell textures.
    pub cell_textures: Vec<Option<CustomTexture>>,
    /// Optional texture for the row background or row-level content.
    pub texture: Option<CustomTexture>,
    /// Optional border for the row perimeter; column borders remain cell-scoped.
    pub borders: Option<TableBorders>,
    /// Shared behavior for the row itself.
    pub behavior: ElementBehavior,
}

impl<Cell> TableRow<Cell> {
    /// Creates an empty row with default interaction properties.
    ///
    /// # Units
    /// `width` and `height` are logical pixels.
    pub fn new(id: impl Into<String>, width: f64, height: f64) -> Self {
        Self {
            id: id.into(),
            width,
            height,
            font_size: None,
            properties: TableRowProperties::default(),
            cells: Vec::new(),
            cell_behaviors: Vec::new(),
            cell_textures: Vec::new(),
            texture: None,
            borders: None,
            behavior: ElementBehavior::default(),
        }
    }

    /// Returns whether row dimensions and any border override are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 0.0
            && self.height >= 0.0
            && self
                .font_size
                .is_none_or(|font_size| font_size.is_finite() && font_size > 0.0)
            && (self.cell_behaviors.is_empty() || self.cell_behaviors.len() == self.cells.len())
            && self.cell_behaviors.iter().all(ElementBehavior::is_valid)
            && (self.cell_textures.is_empty() || self.cell_textures.len() == self.cells.len())
            && self
                .cell_textures
                .iter()
                .flatten()
                .all(CustomTexture::is_valid)
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.borders.is_none_or(TableBorders::is_valid)
            && self.behavior.is_valid()
    }
}

/// Column metadata, including header sizing, sorting, and presentation controls.
#[derive(Clone, Debug, PartialEq)]
pub struct TableColumn {
    /// Stable identifier for this column.
    pub id: String,
    /// Header text displayed for the column.
    pub title: String,
    /// Optional texture for the column header or its cell content.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for header and column-level interactions.
    pub behavior: ElementBehavior,
    /// Button elements associated with this column, such as header controls or cell actions.
    ///
    /// Button position and dimensions use logical pixels relative to the parent
    /// component. The consuming UI decides where and how often to present them.
    pub buttons: Vec<Button>,
    /// Column width in logical pixels.
    pub width: f64,
    /// Header height in logical pixels.
    pub height: f64,
    /// Minimum width in logical pixels.
    pub min_width: f64,
    /// Maximum width in logical pixels, or `None` for no explicit maximum.
    pub max_width: Option<f64>,
    /// Whether sorting is disabled, enabled, or may be animated.
    pub sort: TableSortMode,
    /// Current sort direction; `None` means this column is not currently sorted.
    pub sort_direction: Option<TableSortDirection>,
    /// Zero-based ordering priority for multi-column sorting.
    pub sort_priority: Option<usize>,
    /// Header and cell content alignment.
    pub alignment: TableCellAlignment,
    /// Whether the column is included in layout and rendering.
    pub visible: bool,
    /// Whether the consuming UI may change this column's width.
    pub resizable: bool,
    /// Whether the consuming UI may change this column's order.
    pub reorderable: bool,
    /// Whether values in this column may be edited by the consuming UI.
    pub editable: bool,
    /// Border style and thickness for this column.
    pub borders: TableBorders,
}

impl TableColumn {
    /// Creates a visible column with sorting, resizing, and editing disabled.
    ///
    /// # Units
    /// `width` and `height` are logical pixels; `height` is the header height.
    pub fn new(id: impl Into<String>, title: impl Into<String>, width: f64, height: f64) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            texture: None,
            behavior: ElementBehavior::default(),
            buttons: Vec::new(),
            width,
            height,
            min_width: 0.0,
            max_width: None,
            sort: TableSortMode::default(),
            sort_direction: None,
            sort_priority: None,
            alignment: TableCellAlignment::default(),
            visible: true,
            resizable: false,
            reorderable: false,
            editable: false,
            borders: TableBorders::default(),
        }
    }

    /// Returns whether sizing, nested buttons, and borders are valid.
    ///
    /// Button identifiers must be unique within this column.
    pub fn is_valid(&self) -> bool {
        let mut button_ids = HashSet::with_capacity(self.buttons.len());
        !self.id.trim().is_empty()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.min_width.is_finite()
            && self.width >= self.min_width
            && self.height >= 0.0
            && self.min_width >= 0.0
            && self
                .max_width
                .is_none_or(|max_width| max_width.is_finite() && max_width >= self.width)
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
            && self.buttons.iter().all(|button| {
                button.is_valid()
                    && (button.id.trim().is_empty() || button_ids.insert(button.id.as_str()))
            })
            && self.borders.is_valid()
    }
}

/// Row-selection policy for a table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableSelectionMode {
    /// Rows cannot be selected through the table.
    #[default]
    None,
    /// At most one row may be selected at a time.
    Single,
    /// Multiple rows may be selected at a time.
    Multiple,
}

/// How a drag rectangle combines with selection state captured at drag start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionOperation {
    /// Select rows inside the rectangle and clear other selectable rows.
    #[default]
    Replace,
    /// Preserve the starting selection and add rows inside the rectangle.
    Add,
    /// Toggle rows inside the rectangle relative to the starting selection.
    Toggle,
}

/// Pointer-driven selection rectangle in logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct DragSelection {
    /// Fixed pointer position where the drag began.
    pub anchor: Point,
    /// Current pointer position.
    pub current: Point,
    /// Selection operation applied relative to the starting selection.
    pub operation: SelectionOperation,
    /// Whether pointer updates are still accepted.
    pub active: bool,
    /// Optional texture used by a consuming renderer for the selection overlay.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for the selection overlay.
    pub behavior: ElementBehavior,
    initial_selection: HashSet<String>,
}

impl DragSelection {
    /// Begins a drag-selection gesture at a finite parent-relative logical position.
    pub fn begin(anchor: Point, operation: SelectionOperation) -> Option<Self> {
        (anchor.x.is_finite() && anchor.y.is_finite()).then(|| Self {
            anchor,
            current: anchor,
            operation,
            active: true,
            texture: None,
            behavior: ElementBehavior::default(),
            initial_selection: HashSet::new(),
        })
    }

    /// Updates the moving edge of the selection rectangle.
    ///
    /// # Coordinate Space
    /// `current` uses the same parent-relative logical-pixel coordinate space as `anchor`.
    pub fn update(&mut self, current: Point) -> bool {
        if !self.active || !current.x.is_finite() || !current.y.is_finite() {
            return false;
        }

        let width = (self.anchor.x - current.x).abs();
        let height = (self.anchor.y - current.y).abs();
        if !width.is_finite() || !height.is_finite() {
            return false;
        }

        self.current = current;
        true
    }

    /// Returns normalized rectangle bounds, regardless of drag direction.
    ///
    /// # Coordinate Space
    /// The returned `Rect` uses parent-relative logical pixels.
    pub fn bounds(&self) -> Rect {
        Rect::new(
            self.anchor.x.min(self.current.x),
            self.anchor.y.min(self.current.y),
            (self.anchor.x - self.current.x).abs(),
            (self.anchor.y - self.current.y).abs(),
        )
    }

    /// Returns whether the pointer points and optional texture reference are valid.
    pub fn is_valid(&self) -> bool {
        self.anchor.x.is_finite()
            && self.anchor.y.is_finite()
            && self.current.x.is_finite()
            && self.current.y.is_finite()
            && self.bounds().width.is_finite()
            && self.bounds().height.is_finite()
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }

    /// Ends the gesture and returns its final logical-pixel rectangle.
    pub fn finish(&mut self) -> Option<Rect> {
        if !self.active || !self.is_valid() {
            return None;
        }

        self.active = false;
        Some(self.bounds())
    }

    /// Stops the gesture without returning a selection rectangle.
    pub fn cancel(&mut self) {
        self.active = false;
    }

    fn intersects(&self, position: Point, dimensions: WindowDimensions) -> bool {
        if !self.is_valid() || !logical_rect_has_finite_edges(position, dimensions) {
            return false;
        }
        let selection = self.bounds();
        position.x <= selection.x + selection.width
            && position.x + dimensions.width >= selection.x
            && position.y <= selection.y + selection.height
            && position.y + dimensions.height >= selection.y
    }
}

/// Renderer-independent table element that can be stored in a typed window section.
///
/// The model contains only data and capabilities. It does not render cells or
/// perform sorting, but it does provide logical-pixel row selection updates.
/// It does not allocate renderer or Wayland resources.
#[derive(Clone, Debug, PartialEq)]
pub struct Table<Cell = String> {
    /// Stable identifier for this table.
    pub id: String,
    /// Top-left position in logical pixels relative to the parent section.
    pub position: Point,
    /// Allowed table top-left positions in the parent's logical-pixel space.
    pub domain: TableDomain,
    /// Viewport size, optional maximum, dynamic sizing, and scrollbar policy.
    pub length: TableLength,
    /// Optional texture for the table viewport background.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for the table viewport and its dynamic layout.
    pub behavior: ElementBehavior,
    /// Columns in display order.
    pub columns: Vec<TableColumn>,
    /// Rows in display order; each row's cells follow the column order.
    pub rows: Vec<TableRow<Cell>>,
    /// Row-selection policy.
    pub selection_mode: TableSelectionMode,
    /// Whether the column-header row is shown.
    pub header_visible: bool,
    /// Whether the table is included in layout and rendering.
    pub visible: bool,
    /// Whether the table accepts user interactions.
    pub enabled: bool,
    /// Space between rows in logical pixels.
    pub row_gap: f64,
    /// Space between columns in logical pixels.
    pub column_gap: f64,
    /// Border style and thickness around the table viewport.
    pub borders: TableBorders,
    /// Current pointer-driven rectangle selection, if a drag is in progress.
    pub drag_selection: Option<DragSelection>,
}

impl<Cell> Table<Cell> {
    /// Creates an empty table with its header visible and interactions enabled.
    ///
    /// # Coordinate Space
    /// `position` and `length` use logical pixels relative to the parent section;
    /// `domain` uses the same coordinate space.
    ///
    /// # Invariants
    /// The table does not render content or execute sorting; its selection methods
    /// update row state without creating renderer or Wayland resources.
    pub fn new(id: impl Into<String>, position: Point, length: TableLength) -> Self {
        Self {
            id: id.into(),
            position,
            domain: TableDomain::default(),
            length,
            texture: None,
            behavior: ElementBehavior::default(),
            columns: Vec::new(),
            rows: Vec::new(),
            selection_mode: TableSelectionMode::default(),
            header_visible: true,
            visible: true,
            enabled: true,
            row_gap: 0.0,
            column_gap: 0.0,
            borders: TableBorders::default(),
            drag_selection: None,
        }
    }

    /// Returns path-qualified errors for invalid table geometry or structure.
    ///
    /// Generic cell payloads are not interpreted; this checks their count against
    /// the columns and validates the table's own row, column, selection, and layout
    /// metadata. Validation is intended for model construction and updates, not a
    /// per-frame render loop.
    pub fn validation_errors(&self) -> Vec<GuiValidationError> {
        let mut errors = Vec::new();
        if self.id.trim().is_empty() {
            errors.push(GuiValidationError::new("id", "must not be empty"));
        }
        if !self.position.x.is_finite() || !self.position.y.is_finite() {
            errors.push(GuiValidationError::new(
                "position",
                "coordinates must be finite logical pixels",
            ));
        }
        if !self.domain.is_valid() {
            errors.push(GuiValidationError::new(
                "domain",
                "axis bounds must be ordered and must not contain NaN",
            ));
        } else if !self.domain.contains(self.position) {
            errors.push(GuiValidationError::new(
                "position",
                "must lie inside the configured domain",
            ));
        }
        if !self.length.is_valid() {
            errors.push(GuiValidationError::new(
                "length",
                "viewport dimensions must be finite, non-negative, and within max_size",
            ));
        }
        if self.position.x.is_finite()
            && self.length.size.width.is_finite()
            && !(self.position.x + self.length.size.width).is_finite()
        {
            errors.push(GuiValidationError::new(
                "length.size.width",
                "viewport right edge overflows logical-pixel coordinates",
            ));
        }
        if self.position.y.is_finite()
            && self.length.size.height.is_finite()
            && !(self.position.y + self.length.size.height).is_finite()
        {
            errors.push(GuiValidationError::new(
                "length.size.height",
                "viewport bottom edge overflows logical-pixel coordinates",
            ));
        }
        if !self.behavior.is_valid() {
            errors.push(GuiValidationError::new(
                "behavior",
                "contains invalid layout, texture, animation, binding, or metadata values",
            ));
        }
        if !self.row_gap.is_finite() || self.row_gap < 0.0 {
            errors.push(GuiValidationError::new(
                "row_gap",
                "must be a finite, non-negative logical-pixel distance",
            ));
        }
        if !self.column_gap.is_finite() || self.column_gap < 0.0 {
            errors.push(GuiValidationError::new(
                "column_gap",
                "must be a finite, non-negative logical-pixel distance",
            ));
        }
        if self
            .texture
            .as_ref()
            .is_some_and(|texture| !texture.is_valid())
        {
            errors.push(GuiValidationError::new(
                "texture",
                "resource key or normalized UV region is invalid",
            ));
        }
        if self
            .drag_selection
            .as_ref()
            .is_some_and(|selection| !selection.is_valid())
        {
            errors.push(GuiValidationError::new(
                "drag_selection",
                "selection points, bounds, texture, or behavior are invalid",
            ));
        }
        if !self.borders.is_valid() {
            errors.push(GuiValidationError::new(
                "borders.thickness",
                "must be finite and non-negative",
            ));
        }

        let mut column_ids = HashSet::with_capacity(self.columns.len());
        for (index, column) in self.columns.iter().enumerate() {
            if !column.is_valid() {
                errors.push(GuiValidationError::new(
                    format!("columns[{index}]"),
                    "column metadata or constraints are invalid",
                ));
            }
            if !column.id.trim().is_empty() && !column_ids.insert(column.id.as_str()) {
                errors.push(GuiValidationError::new(
                    format!("columns[{index}].id"),
                    "must be unique within the table",
                ));
            }
        }

        let mut row_ids = HashSet::with_capacity(self.rows.len());
        let mut selected_rows = 0usize;
        for (index, row) in self.rows.iter().enumerate() {
            if !row.is_valid() {
                errors.push(GuiValidationError::new(
                    format!("rows[{index}]"),
                    "row dimensions, cell metadata, texture, border, or behavior are invalid",
                ));
            }
            if row.cells.len() != self.columns.len() {
                errors.push(GuiValidationError::new(
                    format!("rows[{index}].cells"),
                    format!(
                        "contains {} cells but the table has {} columns",
                        row.cells.len(),
                        self.columns.len()
                    ),
                ));
            }
            if !row.id.trim().is_empty() && !row_ids.insert(row.id.as_str()) {
                errors.push(GuiValidationError::new(
                    format!("rows[{index}].id"),
                    "must be unique within the table",
                ));
            }
            selected_rows += if row.properties.selected { 1 } else { 0 };
        }
        if self.selection_mode == TableSelectionMode::Single && selected_rows > 1 {
            errors.push(GuiValidationError::new(
                "rows",
                "single-selection tables may have at most one selected row",
            ));
        }

        errors
    }

    /// Returns whether geometry, sizing, identities, cells, and nested metadata are valid.
    pub fn is_valid(&self) -> bool {
        self.validation_errors().is_empty()
    }

    fn selection_geometry_is_safe(&self) -> bool {
        logical_rect_has_finite_edges(self.position, self.length.size)
            && self.row_gap.is_finite()
            && self.row_gap >= 0.0
            && self.rows.iter().all(|row| {
                row.width.is_finite()
                    && row.width >= 0.0
                    && row.height.is_finite()
                    && row.height >= 0.0
            })
            && self
                .columns
                .iter()
                .all(|column| column.height.is_finite() && column.height >= 0.0)
    }

    /// Returns the visible table-header height used by drawing and pointer input.
    pub fn header_height(&self) -> f64 {
        if self.header_visible {
            self.columns
                .iter()
                .filter(|column| column.visible && column.behavior.is_visible(true))
                .map(|column| column.height)
                .fold(0.0, f64::max)
                .min(self.length.size.height)
        } else {
            0.0
        }
    }

    /// Returns a visible row's parent-relative top edge after vertical scrolling.
    ///
    /// # Coordinate Space
    /// The returned coordinate is relative to the table's parent, matching the
    /// coordinate space used by row positions and drag-selection methods.
    pub fn row_top(&self, row_index: usize, scroll_offset: f64) -> Option<f64> {
        let mut row_top =
            self.position.y + self.header_height() - finite_scroll_offset(scroll_offset);
        for (index, row) in self.rows.iter().enumerate() {
            if !row.properties.visible || !row.behavior.is_visible(true) {
                continue;
            }
            if index == row_index {
                return Some(row_top);
            }
            row_top += row.height + self.row_gap;
        }
        None
    }

    /// Starts rectangle selection and captures the existing selected row IDs.
    ///
    /// # Coordinate Space
    /// `anchor` uses parent-relative logical pixels, matching the table and row geometry.
    ///
    /// # Invariants
    /// Selection starts only when the table is visible, enabled, and has a selection mode.
    pub fn begin_drag_selection(&mut self, anchor: Point, operation: SelectionOperation) -> bool {
        if !self.visible
            || !self.enabled
            || !self.behavior.is_visible(true)
            || !self.behavior.is_enabled(true)
            || self.selection_mode == TableSelectionMode::None
            || !self.selection_geometry_is_safe()
        {
            return false;
        }

        let Some(mut selection) = DragSelection::begin(anchor, operation) else {
            return false;
        };
        selection.initial_selection.extend(
            self.rows
                .iter()
                .filter(|row| row.properties.selected)
                .map(|row| row.id.clone()),
        );
        self.drag_selection = Some(selection);
        true
    }

    /// Updates the rectangle and applies its selection to eligible rows.
    ///
    /// # Coordinate Space
    /// `current` uses parent-relative logical pixels.
    pub fn update_drag_selection(&mut self, current: Point) -> bool {
        self.update_drag_selection_with_scroll(current, 0.0)
    }

    /// Updates rectangle selection using the same vertical offset as rendered rows.
    ///
    /// # Coordinate Space
    /// `current` uses parent-relative logical pixels; `scroll_offset` is in logical pixels.
    pub fn update_drag_selection_with_scroll(
        &mut self,
        current: Point,
        scroll_offset: f64,
    ) -> bool {
        let Some(mut selection) = self.drag_selection.take() else {
            return false;
        };
        if !selection.update(current) {
            self.drag_selection = Some(selection);
            return false;
        }

        self.apply_drag_selection(&selection, scroll_offset);
        self.drag_selection = Some(selection);
        true
    }

    /// Applies the final pointer position, ends the gesture, and returns its rectangle.
    ///
    /// # Coordinate Space
    /// `current` and the returned rectangle use parent-relative logical pixels.
    pub fn finish_drag_selection(&mut self, current: Point) -> Option<Rect> {
        self.finish_drag_selection_with_scroll(current, 0.0)
    }

    /// Applies the final pointer position using the rendered row scroll offset.
    ///
    /// # Coordinate Space
    /// `current` and the returned rectangle use parent-relative logical pixels;
    /// `scroll_offset` is a logical-pixel distance.
    pub fn finish_drag_selection_with_scroll(
        &mut self,
        current: Point,
        scroll_offset: f64,
    ) -> Option<Rect> {
        let mut selection = self.drag_selection.take()?;
        if !selection.update(current) {
            self.restore_drag_selection(&selection);
            return None;
        }
        self.apply_drag_selection(&selection, scroll_offset);
        selection.finish()
    }

    /// Cancels an active drag and restores row selection to its state at drag start.
    pub fn cancel_drag_selection(&mut self) -> bool {
        let Some(mut selection) = self.drag_selection.take() else {
            return false;
        };
        self.restore_drag_selection(&selection);
        selection.cancel();
        true
    }

    fn restore_drag_selection(&mut self, selection: &DragSelection) {
        for row in &mut self.rows {
            if row.properties.selectable && row.properties.enabled && row.behavior.is_enabled(true)
            {
                row.properties.selected = selection.initial_selection.contains(&row.id);
            }
        }
    }

    fn apply_drag_selection(&mut self, selection: &DragSelection, scroll_offset: f64) {
        if !self.visible
            || !self.enabled
            || !self.behavior.is_visible(true)
            || !self.behavior.is_enabled(true)
            || self.selection_mode == TableSelectionMode::None
            || !selection.active
            || !self.selection_geometry_is_safe()
        {
            return;
        }

        let first_hit = self.rows.iter().enumerate().find_map(|(index, row)| {
            (row.properties.visible
                && row.behavior.is_visible(true)
                && row.properties.enabled
                && row.behavior.is_enabled(true)
                && row.properties.selectable
                && self.row_intersects_selection(index, selection, scroll_offset))
            .then_some(index)
        });
        let single_target = if self.selection_mode == TableSelectionMode::Single {
            match first_hit {
                Some(index)
                    if selection.operation == SelectionOperation::Toggle
                        && selection.initial_selection.contains(&self.rows[index].id) =>
                {
                    None
                }
                Some(index) => Some(self.rows[index].id.clone()),
                None if selection.operation != SelectionOperation::Replace => self
                    .rows
                    .iter()
                    .find(|row| selection.initial_selection.contains(&row.id))
                    .map(|row| row.id.clone()),
                None => None,
            }
        } else {
            None
        };

        let content_top = self.position.y + self.header_height();
        let viewport_bottom = self.position.y + self.length.size.height;
        let mut row_top = content_top - finite_scroll_offset(scroll_offset);
        for row in &mut self.rows {
            if !row.properties.visible || !row.behavior.is_visible(true) {
                continue;
            }
            let row_width = if row.width > 0.0 {
                row.width.min(self.length.size.width)
            } else {
                self.length.size.width
            };
            let visible_row_top = row_top.max(content_top);
            let visible_row_bottom = (row_top + row.height).min(viewport_bottom);
            let hit = selection.intersects(
                Point::new(self.position.x, visible_row_top),
                WindowDimensions::new(row_width, (visible_row_bottom - visible_row_top).max(0.0)),
            );
            if !row.properties.selectable
                || !row.properties.enabled
                || !row.behavior.is_enabled(true)
            {
                row_top = (row_top + row.height + self.row_gap).min(viewport_bottom);
                continue;
            }
            row.properties.selected = match self.selection_mode {
                TableSelectionMode::None => row.properties.selected,
                TableSelectionMode::Single => single_target.as_deref() == Some(row.id.as_str()),
                TableSelectionMode::Multiple => match selection.operation {
                    SelectionOperation::Replace => hit,
                    SelectionOperation::Add => selection.initial_selection.contains(&row.id) || hit,
                    SelectionOperation::Toggle => {
                        selection.initial_selection.contains(&row.id) ^ hit
                    }
                },
            };
            row_top = (row_top + row.height + self.row_gap).min(viewport_bottom);
        }
    }

    fn row_intersects_selection(
        &self,
        row_index: usize,
        selection: &DragSelection,
        scroll_offset: f64,
    ) -> bool {
        if !self.selection_geometry_is_safe() {
            return false;
        }
        let content_top = self.position.y + self.header_height();
        let mut row_top = content_top - finite_scroll_offset(scroll_offset);
        let viewport_bottom = self.position.y + self.length.size.height;
        for (index, row) in self.rows.iter().enumerate() {
            if !row.properties.visible || !row.behavior.is_visible(true) {
                continue;
            }
            if index == row_index {
                let row_width = if row.width > 0.0 {
                    row.width.min(self.length.size.width)
                } else {
                    self.length.size.width
                };
                let visible_row_top = row_top.max(content_top);
                let visible_row_bottom = (row_top + row.height).min(viewport_bottom);
                return selection.intersects(
                    Point::new(self.position.x, visible_row_top),
                    WindowDimensions::new(
                        row_width,
                        (visible_row_bottom - visible_row_top).max(0.0),
                    ),
                );
            }
            row_top = (row_top + row.height + self.row_gap).min(viewport_bottom);
        }
        false
    }
}

/// Cursor or range selection within text, measured in Unicode scalar values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextSelection {
    /// Fixed selection endpoint, measured in Unicode scalar values.
    pub anchor: usize,
    /// Moving selection endpoint, measured in Unicode scalar values.
    pub focus: usize,
}

/// Editable text input model with cursor, selection, and input constraints.
#[derive(Clone, Debug, PartialEq)]
pub struct TextField {
    /// Stable identifier for this field.
    pub id: String,
    /// Top-left position in logical pixels relative to the parent component.
    pub position: Point,
    /// Text field size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Current user-editable value.
    pub value: String,
    /// Text displayed by a consuming UI when `value` is empty.
    pub placeholder: String,
    /// Cursor position measured in Unicode scalar values.
    pub cursor_position: usize,
    /// Optional selected range, with endpoints measured in Unicode scalar values.
    pub selection: Option<TextSelection>,
    /// Maximum number of Unicode scalar values, or `None` for no explicit limit.
    pub max_length: Option<usize>,
    /// Whether line breaks are accepted by `replace_selection`.
    pub multiline: bool,
    /// Whether the field accepts edits.
    pub enabled: bool,
    /// Whether the field is read-only while remaining selectable.
    pub read_only: bool,
    /// Whether this field currently owns keyboard focus in the consuming UI.
    pub focused: bool,
    /// Optional texture for the field background or frame.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for animation, bindings, commands, layout, and accessibility.
    pub behavior: ElementBehavior,
}

impl TextField {
    /// Creates an empty, enabled, single-line text field.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use parent-relative logical pixels.
    pub fn new(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        Self {
            id: id.into(),
            position,
            dimensions,
            value: String::new(),
            placeholder: String::new(),
            cursor_position: 0,
            selection: None,
            max_length: None,
            multiline: false,
            enabled: true,
            read_only: false,
            focused: false,
            texture: None,
            behavior: ElementBehavior::default(),
        }
    }

    /// Moves the cursor to a character boundary and clears any selected range.
    pub fn set_cursor_position(&mut self, position: usize) {
        self.cursor_position = position.min(self.value.chars().count());
        self.selection = None;
    }

    /// Selects the range between two Unicode-scalar indices.
    pub fn select_range(&mut self, anchor: usize, focus: usize) {
        let length = self.value.chars().count();
        let anchor = anchor.min(length);
        let focus = focus.min(length);
        self.cursor_position = focus;
        self.selection = (anchor != focus).then_some(TextSelection { anchor, focus });
    }

    /// Replaces the selected text, or inserts at the cursor when no range is selected.
    ///
    /// Respects `enabled`, `read_only`, `multiline`, and `max_length`. Cursor indices
    /// count Unicode scalar values, while the replacement safely converts to UTF-8 byte
    /// offsets internally.
    pub fn replace_selection(&mut self, inserted: &str) -> bool {
        if !self.enabled
            || !self.behavior.is_enabled(true)
            || !self.behavior.is_visible(true)
            || self.read_only
        {
            return false;
        }

        let text_length = self.value.chars().count();
        let (start, end) = self.selection.map_or(
            (
                self.cursor_position.min(text_length),
                self.cursor_position.min(text_length),
            ),
            |selection| {
                (
                    selection.anchor.min(selection.focus).min(text_length),
                    selection.anchor.max(selection.focus).min(text_length),
                )
            },
        );
        let retained_length = text_length.saturating_sub(end - start);
        let allowed_length = self
            .max_length
            .map_or(usize::MAX, |limit| limit.saturating_sub(retained_length));
        let replacement: String = inserted
            .chars()
            .filter(|character| self.multiline || !matches!(character, '\n' | '\r'))
            .take(allowed_length)
            .collect();
        let start_byte = char_index_to_byte(&self.value, start);
        let end_byte = char_index_to_byte(&self.value, end);
        let changed = self.value[start_byte..end_byte] != replacement;
        self.value.replace_range(start_byte..end_byte, &replacement);
        self.cursor_position = start + replacement.chars().count();
        self.selection = None;
        changed
    }

    /// Returns whether geometry, cursor, selection, length, and texture are valid.
    ///
    /// Cursor and range endpoints count Unicode scalar values, not grapheme clusters.
    pub fn is_valid(&self) -> bool {
        let text_length = self.value.chars().count();
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.cursor_position <= text_length
            && self.max_length.is_none_or(|limit| text_length <= limit)
            && self.selection.is_none_or(|selection| {
                selection.anchor <= text_length && selection.focus <= text_length
            })
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }
}

fn char_index_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte_index, _)| byte_index)
}

/// The role of a popup menu entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupMenuItemKind {
    /// Invokes an application-defined action identifier.
    Action,
    /// Draws a non-interactive separator.
    Separator,
    /// Opens a nested set of menu entries.
    Submenu,
}

/// A custom-texturable popup-menu action, separator, or submenu.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupMenuItem {
    /// Stable identifier used for focus and interaction routing.
    pub id: String,
    /// Human-readable label; separators may use an empty label.
    pub label: String,
    /// Semantic role for this menu entry.
    pub kind: PopupMenuItemKind,
    /// Application-defined command key for an action entry.
    pub action_id: Option<String>,
    /// Optional keyboard shortcut displayed by the consuming UI.
    pub shortcut: Option<String>,
    /// Optional check state for checkable action entries.
    pub checked: Option<bool>,
    /// Whether this item accepts pointer or keyboard interaction.
    pub enabled: bool,
    /// Nested entries for a submenu.
    pub children: Vec<PopupMenuItem>,
    /// Optional texture for this item or its icon.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for item animation, bindings, commands, and accessibility.
    pub behavior: ElementBehavior,
}

impl PopupMenuItem {
    /// Creates an enabled action entry with a stable action key.
    pub fn action(
        id: impl Into<String>,
        label: impl Into<String>,
        action_id: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: PopupMenuItemKind::Action,
            action_id: Some(action_id.into()),
            shortcut: None,
            checked: None,
            enabled: true,
            children: Vec::new(),
            texture: None,
            behavior: ElementBehavior::default(),
        }
    }

    /// Creates a disabled visual separator.
    pub fn separator(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: String::new(),
            kind: PopupMenuItemKind::Separator,
            action_id: None,
            shortcut: None,
            checked: None,
            enabled: false,
            children: Vec::new(),
            texture: None,
            behavior: ElementBehavior::default(),
        }
    }

    /// Creates an enabled submenu containing the supplied entries.
    pub fn submenu(
        id: impl Into<String>,
        label: impl Into<String>,
        children: Vec<PopupMenuItem>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: PopupMenuItemKind::Submenu,
            action_id: None,
            shortcut: None,
            checked: None,
            enabled: true,
            children,
            texture: None,
            behavior: ElementBehavior::default(),
        }
    }

    /// Returns whether the entry's role-specific fields and textures are valid.
    pub fn is_valid(&self) -> bool {
        let mut pending = vec![self];
        while let Some(item) = pending.pop() {
            if !item.has_valid_fields() {
                return false;
            }
            pending.extend(item.children.iter());
        }
        true
    }

    fn has_valid_fields(&self) -> bool {
        if self.id.trim().is_empty()
            || self
                .texture
                .as_ref()
                .is_some_and(|texture| !texture.is_valid())
            || !self.behavior.is_valid()
        {
            return false;
        }

        match self.kind {
            PopupMenuItemKind::Action => {
                self.action_id
                    .as_ref()
                    .is_some_and(|action| !action.trim().is_empty())
                    && self.children.is_empty()
            }
            PopupMenuItemKind::Separator => {
                self.action_id.is_none()
                    && self.shortcut.is_none()
                    && self.checked.is_none()
                    && self.children.is_empty()
                    && !self.enabled
            }
            PopupMenuItemKind::Submenu => self.action_id.is_none() && !self.children.is_empty(),
        }
    }
}

/// Popup menu state and its ordered entries.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupMenu {
    /// Stable identifier for this popup.
    pub id: String,
    /// Top-left position in logical pixels relative to the containing surface.
    pub position: Point,
    /// Popup size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Optional custom texture for the popup surface.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for popup animation, bindings, commands, and accessibility.
    pub behavior: ElementBehavior,
    /// Popup border style and thickness.
    pub borders: TableBorders,
    /// Entries in display order.
    pub items: Vec<PopupMenuItem>,
    /// Stable ID of the currently focused/highlighted item, including submenus.
    pub active_item: Option<String>,
    /// Whether the popup is currently visible.
    pub visible: bool,
    /// Whether the popup accepts pointer and keyboard interaction.
    pub enabled: bool,
    /// Whether outside pointer presses should request dismissal.
    pub dismiss_on_outside_click: bool,
}

impl PopupMenu {
    /// Creates an enabled popup with no entries and outside-click dismissal enabled.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use containing-surface logical pixels.
    pub fn new(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        Self {
            id: id.into(),
            position,
            dimensions,
            texture: None,
            behavior: ElementBehavior::default(),
            borders: TableBorders::default(),
            items: Vec::new(),
            active_item: None,
            visible: true,
            enabled: true,
            dismiss_on_outside_click: true,
        }
    }

    /// Sets the focused item if it is enabled and is not a separator.
    pub fn set_active_item(&mut self, item_id: Option<&str>) -> bool {
        let Some(item_id) = item_id else {
            self.active_item = None;
            return true;
        };
        if !self.enabled
            || !self.visible
            || !self.behavior.is_enabled(true)
            || !self.behavior.is_visible(true)
            || !menu_item_is_interactive(&self.items, item_id, true)
        {
            return false;
        }
        self.active_item = Some(item_id.to_owned());
        true
    }

    /// Returns the enabled action key for a menu item, without executing it.
    pub fn action_for_item(&self, item_id: &str) -> Option<&str> {
        if !self.enabled
            || !self.visible
            || !self.behavior.is_enabled(true)
            || !self.behavior.is_visible(true)
        {
            return None;
        }
        find_menu_action(&self.items, item_id, true)
    }

    /// Returns the focused item's action key, if it is an enabled action.
    pub fn active_action(&self) -> Option<&str> {
        self.action_for_item(self.active_item.as_deref()?)
    }

    /// Returns path-qualified errors for invalid popup geometry, items, or focus.
    pub fn validation_errors(&self) -> Vec<GuiValidationError> {
        let mut errors = Vec::new();
        if self.id.trim().is_empty() {
            errors.push(GuiValidationError::new("id", "must not be empty"));
        }
        if !self.position.x.is_finite() || !self.position.y.is_finite() {
            errors.push(GuiValidationError::new(
                "position",
                "coordinates must be finite logical pixels",
            ));
        }
        if !self.dimensions.is_valid() {
            errors.push(GuiValidationError::new(
                "dimensions",
                "must be finite, non-negative logical-pixel dimensions",
            ));
        } else if self.position.x.is_finite()
            && self.position.y.is_finite()
            && !logical_rect_has_finite_edges(self.position, self.dimensions)
        {
            errors.push(GuiValidationError::new(
                "dimensions",
                "popup right or bottom edge overflows logical-pixel coordinates",
            ));
        }
        if !self.borders.is_valid() {
            errors.push(GuiValidationError::new(
                "borders.thickness",
                "must be finite and non-negative",
            ));
        }
        if self
            .texture
            .as_ref()
            .is_some_and(|texture| !texture.is_valid())
        {
            errors.push(GuiValidationError::new(
                "texture",
                "resource key or normalized UV region is invalid",
            ));
        }
        if !self.behavior.is_valid() {
            errors.push(GuiValidationError::new(
                "behavior",
                "contains invalid layout, texture, animation, binding, or metadata values",
            ));
        }

        let mut item_ids = HashSet::new();
        let mut pending: Vec<(String, &PopupMenuItem, usize)> = self
            .items
            .iter()
            .enumerate()
            .rev()
            .map(|(index, item)| (format!("items[{index}]"), item, 1))
            .collect();
        while let Some((path, item, depth)) = pending.pop() {
            if depth > MAX_POPUP_MENU_DEPTH {
                errors.push(GuiValidationError::new(
                    path,
                    format!("exceeds maximum submenu depth of {MAX_POPUP_MENU_DEPTH}"),
                ));
                continue;
            }
            if !item.has_valid_fields() {
                errors.push(GuiValidationError::new(
                    path.clone(),
                    "item fields do not match its action, separator, or submenu role",
                ));
            }
            if !item.id.trim().is_empty() && !item_ids.insert(item.id.as_str()) {
                errors.push(GuiValidationError::new(
                    format!("{path}.id"),
                    "must be unique within the popup, including nested submenus",
                ));
            }
            pending.extend(
                item.children
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, child)| (format!("{path}.children[{index}]"), child, depth + 1)),
            );
        }

        if self.active_item.as_deref().is_some_and(|item_id| {
            !menu_item_is_interactive(&self.items, item_id, self.enabled && self.visible)
        }) {
            errors.push(GuiValidationError::new(
                "active_item",
                "must refer to an enabled, visible, non-separator item",
            ));
        }
        errors
    }

    /// Returns whether popup geometry, entries, focus, border, and texture are valid.
    pub fn is_valid(&self) -> bool {
        self.validation_errors().is_empty()
    }
}

fn menu_item_is_interactive(items: &[PopupMenuItem], id: &str, parent_enabled: bool) -> bool {
    let mut pending: Vec<_> = items
        .iter()
        .rev()
        .map(|item| (item, parent_enabled))
        .collect();
    while let Some((item, inherited_enabled)) = pending.pop() {
        let enabled = inherited_enabled
            && item.enabled
            && item.behavior.is_enabled(true)
            && item.behavior.is_visible(true);
        if item.id == id && enabled && item.kind != PopupMenuItemKind::Separator {
            return true;
        }
        pending.extend(item.children.iter().rev().map(|child| (child, enabled)));
    }
    false
}

fn find_menu_action<'a>(
    items: &'a [PopupMenuItem],
    id: &str,
    parent_enabled: bool,
) -> Option<&'a str> {
    let mut pending: Vec<_> = items
        .iter()
        .rev()
        .map(|item| (item, parent_enabled))
        .collect();
    while let Some((item, inherited_enabled)) = pending.pop() {
        let enabled = inherited_enabled
            && item.enabled
            && item.behavior.is_enabled(true)
            && item.behavior.is_visible(true);
        if item.id == id {
            return (enabled && item.kind == PopupMenuItemKind::Action)
                .then(|| item.action_id.as_deref())
                .flatten();
        }
        pending.extend(item.children.iter().rev().map(|child| (child, enabled)));
    }
    None
}

/// Read-only text content for a window section or footer.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    /// Stable identifier for this label.
    pub id: String,
    /// User-visible text.
    pub text: String,
    /// Top-left position in logical pixels relative to the parent component.
    pub position: Point,
    /// Text bounds in logical pixels; content is clipped to these bounds rather than wrapped.
    pub dimensions: WindowDimensions,
    /// Requested font size in logical pixels.
    pub font_size: f64,
    /// Shared visibility, layout, animation, and accessibility metadata.
    pub behavior: ElementBehavior,
}

impl Label {
    /// Creates a read-only label with a 12-pixel font size.
    pub fn new(
        id: impl Into<String>,
        text: impl Into<String>,
        position: Point,
        dimensions: WindowDimensions,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            position,
            dimensions,
            font_size: 12.0,
            behavior: ElementBehavior::default(),
        }
    }

    /// Returns whether identity, bounds, font size, and shared behavior are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.font_size.is_finite()
            && self.font_size > 0.0
            && self.font_size <= f32::MAX as f64
            && self.behavior.is_valid()
    }
}

/// Read-only image content backed by a caller-resolved texture key.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    /// Stable identifier for this image.
    pub id: String,
    /// Human-readable description used by accessibility consumers.
    pub alt_text: String,
    /// Top-left position in logical pixels relative to the parent component.
    pub position: Point,
    /// Image destination bounds in logical pixels.
    pub dimensions: WindowDimensions,
    /// Optional texture reference resolved and owned by the consuming renderer.
    pub texture: Option<CustomTexture>,
    /// Shared visibility, layout, animation, and accessibility metadata.
    pub behavior: ElementBehavior,
}

impl Image {
    /// Creates a read-only image with the supplied texture resource key.
    pub fn new(
        id: impl Into<String>,
        alt_text: impl Into<String>,
        position: Point,
        dimensions: WindowDimensions,
        texture: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            alt_text: alt_text.into(),
            position,
            dimensions,
            texture: Some(CustomTexture::new(texture)),
            behavior: ElementBehavior::default(),
        }
    }

    /// Returns whether identity, bounds, texture reference, and behavior are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }
}

/// Direction used by a determinate [`ProgressBar`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgressBarOrientation {
    /// Fill from left to right.
    #[default]
    Horizontal,
    /// Fill from bottom to top.
    Vertical,
}

/// Read-only determinate progress or usage meter.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressBar {
    /// Stable identifier for this meter.
    pub id: String,
    /// Filled fraction in the inclusive `[0, 1]` range.
    pub value: f64,
    /// Top-left position in logical pixels relative to the parent component.
    pub position: Point,
    /// Meter bounds in logical pixels.
    pub dimensions: WindowDimensions,
    /// Fill direction.
    pub orientation: ProgressBarOrientation,
    /// Shared visibility, layout, animation, and accessibility metadata.
    pub behavior: ElementBehavior,
}

impl ProgressBar {
    /// Creates a horizontal determinate meter.
    pub fn new(
        id: impl Into<String>,
        value: f64,
        position: Point,
        dimensions: WindowDimensions,
    ) -> Self {
        Self {
            id: id.into(),
            value,
            position,
            dimensions,
            orientation: ProgressBarOrientation::default(),
            behavior: ElementBehavior::default(),
        }
    }

    /// Returns whether identity, normalized value, geometry, and behavior are valid.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && self.value.is_finite()
            && (0.0..=1.0).contains(&self.value)
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.dimensions.width > 0.0
            && self.dimensions.height > 0.0
            && self.behavior.is_valid()
    }
}

/// Built-in heterogeneous element types accepted by sections and footers.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowElement<Cell = String> {
    /// Read-only text label.
    Label(Label),
    /// Read-only image backed by a texture reference.
    Image(Image),
    /// Read-only determinate progress or usage meter.
    ProgressBar(ProgressBar),
    /// Interactive button element.
    Button(Button),
    /// Editable text input.
    TextField(TextField),
    /// Data table with caller-defined cell values.
    Table(Table<Cell>),
    /// Popup menu model.
    PopupMenu(PopupMenu),
}

impl<Cell> WindowElement<Cell> {
    /// Returns the stable ID of the contained component.
    pub fn id(&self) -> &str {
        match self {
            Self::Label(element) => &element.id,
            Self::Image(element) => &element.id,
            Self::ProgressBar(element) => &element.id,
            Self::Button(element) => &element.id,
            Self::TextField(element) => &element.id,
            Self::Table(element) => &element.id,
            Self::PopupMenu(element) => &element.id,
        }
    }

    /// Returns the shared behavior metadata for the contained component.
    pub fn behavior(&self) -> &ElementBehavior {
        match self {
            Self::Label(element) => &element.behavior,
            Self::Image(element) => &element.behavior,
            Self::ProgressBar(element) => &element.behavior,
            Self::Button(element) => &element.behavior,
            Self::TextField(element) => &element.behavior,
            Self::Table(element) => &element.behavior,
            Self::PopupMenu(element) => &element.behavior,
        }
    }

    /// Returns mutable shared behavior metadata for the contained component.
    pub fn behavior_mut(&mut self) -> &mut ElementBehavior {
        match self {
            Self::Label(element) => &mut element.behavior,
            Self::Image(element) => &mut element.behavior,
            Self::ProgressBar(element) => &mut element.behavior,
            Self::Button(element) => &mut element.behavior,
            Self::TextField(element) => &mut element.behavior,
            Self::Table(element) => &mut element.behavior,
            Self::PopupMenu(element) => &mut element.behavior,
        }
    }

    /// Returns whether the contained built-in component passes its own validation.
    ///
    /// This checks the selected element only; sibling IDs and cross-element bindings
    /// must be checked by the consuming composition.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Label(element) => element.is_valid(),
            Self::Image(element) => element.is_valid(),
            Self::ProgressBar(element) => element.is_valid(),
            Self::Button(element) => element.is_valid(),
            Self::TextField(element) => element.is_valid(),
            Self::Table(element) => element.is_valid(),
            Self::PopupMenu(element) => element.is_valid(),
        }
    }
}

/// A content section inside a [`GenericWindow`].
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSection<Element = String> {
    /// Stable identifier for this section.
    pub id: String,
    /// Top-left position in the window's logical-pixel coordinate space.
    pub position: Point,
    /// Section size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Border style used when this section is rendered.
    pub border_style: WindowBorderStyle,
    /// Border thickness in logical pixels.
    pub border_thickness: f64,
    /// Optional texture for the section surface.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for section animation, data, commands, and layout.
    pub behavior: ElementBehavior,
    /// Section elements in display order.
    pub elements: Vec<Element>,
}

impl<Element> WindowSection<Element> {
    /// Creates an empty section with a dashed one-pixel border.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use logical pixels relative to the parent window.
    pub fn new(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        Self {
            id: id.into(),
            position,
            dimensions,
            border_style: WindowBorderStyle::default(),
            border_thickness: 1.0,
            texture: None,
            behavior: ElementBehavior::default(),
            elements: Vec::new(),
        }
    }

    /// Returns whether section geometry, border, texture, and shared behavior are valid.
    ///
    /// Generic `Element` payloads are not inspected; validate built-in elements with
    /// [`WindowElement::is_valid`] or validate application-specific elements yourself.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.border_thickness.is_finite()
            && self.border_thickness >= 0.0
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }
}

/// A control that can be shown in a [`WindowHeader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowHeaderButton {
    /// Request that the window be minimized.
    Minimize,
    /// Request that the window be maximized or restored.
    Maximize,
    /// Request that the window be closed.
    Close,
    /// Open the window's settings.
    Settings,
}

/// A title bar and its optional controls.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowHeader {
    /// Stable identifier for this header.
    pub id: String,
    /// Top-left position in the window's logical-pixel coordinate space.
    pub position: Point,
    /// Header size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Border style used when this header is rendered.
    pub border_style: WindowBorderStyle,
    /// Border thickness in logical pixels.
    pub border_thickness: f64,
    /// Optional texture for the title-bar surface.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for header animation, bindings, commands, and layout.
    pub behavior: ElementBehavior,
    /// Text displayed in the title bar.
    pub title: String,
    /// Header controls in display order.
    ///
    /// These are role shorthands for conventional minimize/maximize/close/settings
    /// controls. Use `controls` for custom geometry, texture state, and event routing.
    pub buttons: Vec<WindowHeaderButton>,
    /// Optional custom icon textures keyed by header control type.
    pub button_textures: HashMap<WindowHeaderButton, CustomTexture>,
    /// Fully configurable header controls, positioned relative to the header.
    /// Each control can define custom textures, animations, data bindings, and commands.
    pub controls: Vec<Button>,
}

impl WindowHeader {
    /// Creates a title bar with no controls and a dashed one-pixel border.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use logical pixels relative to the parent window.
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        position: Point,
        dimensions: WindowDimensions,
    ) -> Self {
        Self {
            id: id.into(),
            position,
            dimensions,
            border_style: WindowBorderStyle::default(),
            border_thickness: 1.0,
            texture: None,
            behavior: ElementBehavior::default(),
            title: title.into(),
            buttons: Vec::new(),
            button_textures: HashMap::new(),
            controls: Vec::new(),
        }
    }

    /// Returns whether header geometry, textures, borders, and unique controls are valid.
    pub fn is_valid(&self) -> bool {
        let mut control_ids = HashSet::with_capacity(self.controls.len());
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.border_thickness.is_finite()
            && self.border_thickness >= 0.0
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
            && self.button_textures.values().all(CustomTexture::is_valid)
            && self.controls.iter().all(|control| {
                control.is_valid()
                    && (control.id.trim().is_empty() || control_ids.insert(control.id.as_str()))
            })
    }
}

/// A footer region at the bottom of a [`GenericWindow`].
#[derive(Clone, Debug, PartialEq)]
pub struct WindowFooter<Element = String> {
    /// Stable identifier for this footer.
    pub id: String,
    /// Top-left position in the window's logical-pixel coordinate space.
    pub position: Point,
    /// Footer size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Border style used when this footer is rendered.
    pub border_style: WindowBorderStyle,
    /// Border thickness in logical pixels.
    pub border_thickness: f64,
    /// Optional texture for the footer surface.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for footer animation, data, commands, and layout.
    pub behavior: ElementBehavior,
    /// Footer elements in display order.
    pub elements: Vec<Element>,
}

impl<Element> WindowFooter<Element> {
    /// Creates an empty footer with a dashed one-pixel border.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use logical pixels relative to the parent window.
    pub fn new(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        Self {
            id: id.into(),
            position,
            dimensions,
            border_style: WindowBorderStyle::default(),
            border_thickness: 1.0,
            texture: None,
            behavior: ElementBehavior::default(),
            elements: Vec::new(),
        }
    }

    /// Returns whether footer geometry, border, texture, and shared behavior are valid.
    ///
    /// Generic `Element` payloads are not inspected; validate built-in elements with
    /// [`WindowElement::is_valid`] or validate application-specific elements yourself.
    pub fn is_valid(&self) -> bool {
        !self.id.trim().is_empty()
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.border_thickness.is_finite()
            && self.border_thickness >= 0.0
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
    }
}

/// Renderer-independent description of a GUI window and its content.
///
/// `Section` and `Footer` allow callers to customize the component element types
/// without coupling this model to a UI toolkit, Wayland, or a particular renderer.
/// Capability fields describe which interactions the eventual window should
/// support; they do not perform those interactions themselves.
#[derive(Clone, Debug, PartialEq)]
pub struct GenericWindow<Section = WindowSection<String>, Footer = WindowFooter<String>> {
    /// Optional stable identifier used for bindings and command routing.
    pub id: Option<String>,
    /// Top-left position in logical pixels.
    pub position: Point,
    /// Window size in logical pixels.
    pub dimensions: WindowDimensions,
    /// Radius of the window's rounded background and outline in logical pixels.
    ///
    /// The renderer clamps this to half the smaller window dimension.
    pub corner_radius: f64,
    /// Optional texture for the window background.
    pub texture: Option<CustomTexture>,
    /// Shared behavior for dynamic layout, animation, bindings, and commands.
    pub behavior: ElementBehavior,
    /// Whether the window can be dragged.
    pub draggable: bool,
    /// Whether the window can be resized by stretching its bounds.
    pub stretchable: bool,
    /// Whether the window supports minimization.
    pub minimizable: bool,
    /// Whether the window supports closing.
    pub closable: bool,
    /// Optional title bar and its controls.
    pub header: Option<WindowHeader>,
    /// Window content sections, in display order.
    pub sections: Vec<Section>,
    /// Optional footer content.
    pub footer: Option<Footer>,
}

impl<Section, Footer> GenericWindow<Section, Footer> {
    /// Creates a window model at the given position and dimensions.
    ///
    /// # Coordinate Space
    /// `position` and `dimensions` use logical pixels.
    ///
    /// # Invariants
    /// Interaction capabilities default to disabled. The model does not create
    /// a Wayland surface or renderer resource.
    pub fn new(position: Point, dimensions: WindowDimensions) -> Self {
        Self {
            id: None,
            position,
            dimensions,
            corner_radius: 12.0,
            texture: None,
            behavior: ElementBehavior::default(),
            draggable: false,
            stretchable: false,
            minimizable: false,
            closable: false,
            header: None,
            sections: Vec::new(),
            footer: None,
        }
    }

    /// Creates a window with an explicit stable ID for host bindings and commands.
    pub fn with_id(id: impl Into<String>, position: Point, dimensions: WindowDimensions) -> Self {
        let mut window = Self::new(position, dimensions);
        window.id = Some(id.into());
        window
    }

    /// Sets the rounded-corner radius in logical pixels.
    ///
    /// The renderer clamps the radius so it cannot exceed half the smaller
    /// window dimension.
    pub fn with_corner_radius(mut self, radius: f64) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Returns whether root geometry, ID, shared behavior, and optional header are valid.
    ///
    /// Sections and footer are deliberately not traversed: their generic types may
    /// be application-specific. Call each contained component's validator explicitly.
    pub fn is_valid(&self) -> bool {
        self.id.as_ref().is_none_or(|id| !id.trim().is_empty())
            && logical_rect_has_finite_edges(self.position, self.dimensions)
            && self.corner_radius.is_finite()
            && self.corner_radius >= 0.0
            && self.texture.as_ref().is_none_or(CustomTexture::is_valid)
            && self.behavior.is_valid()
            && self.header.as_ref().is_none_or(WindowHeader::is_valid)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AccessibilityMetadata, AnimationEasing, AnimationKeyframe, AnimationSpec, AnimationTrigger,
        AxisDomain, BindingMode, Button, ButtonClickBehavior, ButtonDomain, ButtonHighlight,
        CommandArgument, CommandBinding, CustomTexture, DataBinding, DataSource, DimensionMode,
        DynamicValue, ElementBehavior, EventBinding, GenericWindow, Image, InteractionEvent, Label,
        LayoutPolicy, PopupMenu, PopupMenuItem, ProgressBar, ProgressBarOrientation,
        SelectionOperation, Table, TableBorderSides, TableBorders, TableCellAlignment, TableColumn,
        TableDomain, TableLength, TableRow, TableRowProperties, TableScrollbarMode,
        TableSelectionMode, TableSortDirection, TableSortMode, TextField, TextureRegion,
        WindowBorderStyle, WindowDimensions, WindowElement, WindowFooter, WindowHeader,
        WindowHeaderButton, WindowSection,
    };
    use crate::geometry::Point;

    #[test]
    fn button_defaults_to_noninteractive_and_unbounded_domain() {
        let button = Button::new(
            "apply",
            Point::new(12.0, 24.0),
            WindowDimensions::new(80.0, 28.0),
        );

        assert_eq!(button.id, "apply");
        assert_eq!(button.label, "apply");
        assert_eq!(button.position, Point::new(12.0, 24.0));
        assert_eq!(button.dimensions, WindowDimensions::new(80.0, 28.0));
        assert!(!button.draggable);
        assert_eq!(button.clickable, None);
        assert_eq!(button.highlight, ButtonHighlight::Default);
        assert!(button.domain.contains(Point::new(-100.0, 500.0)));
    }

    #[test]
    fn button_label_is_independent_from_its_stable_identifier() {
        let button = Button::new(
            "save-action",
            Point::new(0.0, 0.0),
            WindowDimensions::new(80.0, 24.0),
        )
        .with_label("Save changes");

        assert_eq!(button.id, "save-action");
        assert_eq!(button.label, "Save changes");
        assert!(button.is_valid());
    }

    #[test]
    fn button_label_color_and_corner_radius_overrides_are_validated() {
        let button = Button::new(
            "kill",
            Point::new(0.0, 0.0),
            WindowDimensions::new(29.0, 20.0),
        )
        .with_label("Kill")
        .with_label_color(wgpu_api::Color::BLACK)
        .with_corner_radius(4.0);

        assert_eq!(button.label_color, Some(wgpu_api::Color::BLACK));
        assert_eq!(button.corner_radius, 4.0);
        assert!(button.is_valid());

        let mut invalid_radius = button.clone();
        invalid_radius.corner_radius = -1.0;
        assert!(!invalid_radius.is_valid());

        let mut invalid_color = button;
        invalid_color.label_color = Some(wgpu_api::Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 2.0,
        });
        assert!(!invalid_color.is_valid());
    }

    #[test]
    fn table_borders_can_select_only_vertical_sides() {
        let borders =
            TableBorders::new(WindowBorderStyle::Full, 1.0).with_sides(TableBorderSides::Vertical);

        assert_eq!(borders.sides, TableBorderSides::Vertical);
        assert!(borders.is_valid());
    }

    #[test]
    fn table_row_font_size_is_optional_and_validated() {
        let mut row = TableRow::<String>::new("row", 80.0, 20.0);
        assert_eq!(row.font_size, None);
        assert!(row.is_valid());

        row.font_size = Some(10.0);
        assert!(row.is_valid());

        row.font_size = Some(f64::NAN);
        assert!(!row.is_valid());
        row.font_size = Some(0.0);
        assert!(!row.is_valid());
    }

    #[test]
    fn read_only_visual_elements_validate_their_inputs() {
        let label = Label::new(
            "volume-name",
            "External drive",
            Point::new(0.0, 0.0),
            WindowDimensions::new(180.0, 14.0),
        );
        let image = Image::new(
            "volume-icon",
            "External drive",
            Point::new(0.0, 0.0),
            WindowDimensions::new(24.0, 24.0),
            "drive-removable-media",
        );
        let meter = ProgressBar::new(
            "used-space",
            0.75,
            Point::new(0.0, 0.0),
            WindowDimensions::new(180.0, 6.0),
        );

        assert!(label.is_valid());
        let mut invalid_label = label.clone();
        invalid_label.font_size = f64::MAX;
        assert!(!invalid_label.is_valid());
        assert!(image.is_valid());
        assert!(meter.is_valid());
        assert_eq!(meter.orientation, ProgressBarOrientation::Horizontal);

        let mut invalid_meter = meter;
        invalid_meter.value = 1.01;
        assert!(!invalid_meter.is_valid());
    }

    #[test]
    fn layout_policy_resolves_available_and_preferred_sizes_with_constraints() {
        let policy = LayoutPolicy {
            width: DimensionMode::Percent(0.5),
            height: DimensionMode::Fill,
            min_size: WindowDimensions::new(80.0, 20.0),
            max_size: Some(WindowDimensions::new(200.0, 90.0)),
            ..LayoutPolicy::default()
        };

        assert_eq!(
            policy.resolve_size(
                WindowDimensions::new(40.0, 30.0),
                WindowDimensions::new(300.0, 120.0),
            ),
            Some(WindowDimensions::new(150.0, 90.0))
        );
        assert_eq!(
            policy.resolve_size(
                WindowDimensions::new(f64::NAN, 30.0),
                WindowDimensions::new(300.0, 120.0),
            ),
            None
        );
    }

    #[test]
    fn button_supports_click_behaviors_and_axis_domains() {
        let mut button = Button::new(
            "mode",
            Point::new(10.0, 20.0),
            WindowDimensions::new(40.0, 24.0),
        );
        button.draggable = true;
        button.clickable = Some(ButtonClickBehavior::Toggle);
        button.highlight = ButtonHighlight::Animation;
        button.domain = ButtonDomain::new(AxisDomain::new(0.0, 100.0), AxisDomain::new(10.0, 50.0));

        assert!(button.draggable);
        assert_eq!(button.clickable, Some(ButtonClickBehavior::Toggle));
        assert_eq!(button.highlight, ButtonHighlight::Animation);
        assert!(button.domain.is_valid());
        assert!(button.domain.contains(Point::new(100.0, 10.0)));
        assert!(!button.domain.contains(Point::new(101.0, 10.0)));
        assert!(!button.domain.contains(Point::new(50.0, 51.0)));
        assert!(!AxisDomain::new(5.0, 4.0).is_valid());
        assert!(!AxisDomain::new(f64::NAN, 4.0).is_valid());

        let mut section = WindowSection::new(
            "controls",
            Point::new(0.0, 0.0),
            WindowDimensions::new(200.0, 40.0),
        );
        section.elements.push(button.clone());
        assert_eq!(section.elements[0].id, "mode");

        for behavior in [
            ButtonClickBehavior::Toggle,
            ButtonClickBehavior::Bounce,
            ButtonClickBehavior::Iterative,
            ButtonClickBehavior::Animation,
        ] {
            button.clickable = Some(behavior);
            assert_eq!(button.clickable, Some(behavior));
        }
    }

    #[test]
    fn table_sizing_validates_size_and_optional_maximum() {
        let mut length = TableLength::new(
            WindowDimensions::new(320.0, 180.0),
            Some(WindowDimensions::new(640.0, 360.0)),
            true,
        );

        assert!(length.is_valid());
        assert_eq!(length.scrollbar, TableScrollbarMode::WhenNeeded);
        length.scrollbar = TableScrollbarMode::Always;
        assert_eq!(length.scrollbar, TableScrollbarMode::Always);

        length.size = WindowDimensions::new(641.0, 180.0);
        assert!(!length.is_valid());
        assert!(!WindowDimensions::new(f64::NAN, 1.0).is_valid());
        assert!(
            !TableLength::new(
                WindowDimensions::new(1.0, 1.0),
                Some(WindowDimensions::new(1.0, f64::INFINITY)),
                false,
            )
            .is_valid()
        );
    }

    #[test]
    fn table_defaults_and_position_domain_are_validated() {
        let mut table = Table::<String>::new(
            "processes",
            Point::new(10.0, 20.0),
            TableLength::new(WindowDimensions::new(400.0, 240.0), None, false),
        );

        assert!(table.visible);
        assert!(table.enabled);
        assert!(table.header_visible);
        assert_eq!(table.selection_mode, TableSelectionMode::None);
        assert!(table.rows.is_empty());
        assert!(table.columns.is_empty());
        assert!(table.is_valid());

        table.domain = TableDomain::new(AxisDomain::new(0.0, 100.0), AxisDomain::new(0.0, 100.0));
        assert!(table.domain.contains(Point::new(10.0, 20.0)));
        assert!(table.is_valid());
        table.position = Point::new(101.0, 20.0);
        assert!(!table.is_valid());
    }

    #[test]
    fn table_rows_and_columns_compose_as_a_typed_section_element() {
        let mut table = Table::<String>::new(
            "processes",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(300.0, 160.0), None, true),
        );
        let mut name_column = TableColumn::new("name", "Name", 180.0, 28.0);
        name_column.sort = TableSortMode::Animated;
        let mut column_button = Button::new(
            "name-action",
            Point::new(150.0, 0.0),
            WindowDimensions::new(24.0, 24.0),
        );
        column_button.clickable = Some(ButtonClickBehavior::Toggle);
        name_column.buttons.push(column_button);
        name_column.sort_direction = Some(TableSortDirection::Ascending);
        name_column.sort_priority = Some(0);
        name_column.alignment = TableCellAlignment::Center;
        name_column.resizable = true;
        name_column.reorderable = true;
        name_column.editable = true;
        name_column.borders = TableBorders::new(WindowBorderStyle::Full, 2.0);
        assert!(name_column.is_valid());
        table.columns.push(name_column);

        let mut row = TableRow::new("row-1", 300.0, 32.0);
        row.cells.push("Firefox".to_owned());
        row.properties.selected = true;
        row.properties.highlighted = true;
        row.properties.highlight = ButtonHighlight::Animation;
        row.properties.draggable = true;
        row.properties.right_clickable = true;
        row.properties.editable = true;
        assert!(row.is_valid());
        table.rows.push(row);
        table.selection_mode = TableSelectionMode::Multiple;
        assert!(table.is_valid());

        let mut section = WindowSection::<Table<String>>::new(
            "table-section",
            Point::new(0.0, 0.0),
            WindowDimensions::new(320.0, 200.0),
        );
        section.elements.push(table);

        assert_eq!(section.elements[0].columns[0].id, "name");
        assert_eq!(section.elements[0].columns[0].buttons.len(), 1);
        assert_eq!(
            section.elements[0].columns[0].buttons[0].clickable,
            Some(ButtonClickBehavior::Toggle)
        );
        assert_eq!(section.elements[0].rows[0].cells, ["Firefox"]);
        assert_eq!(
            section.elements[0].rows[0].properties,
            TableRowProperties {
                visible: true,
                enabled: true,
                selectable: true,
                selected: true,
                highlighted: true,
                highlight: ButtonHighlight::Animation,
                draggable: true,
                right_clickable: true,
                resizable: false,
                editable: true,
            }
        );
    }

    #[test]
    fn table_rejects_invalid_row_column_and_border_dimensions() {
        let mut row = TableRow::<String>::new("row", 10.0, 12.0);
        row.borders = Some(TableBorders::new(WindowBorderStyle::Full, -1.0));
        assert!(!row.is_valid());

        let mut column = TableColumn::new("name", "Name", 80.0, 24.0);
        column.max_width = Some(64.0);
        assert!(!column.is_valid());
        column.max_width = None;
        column.borders.thickness = f64::INFINITY;
        assert!(!column.is_valid());
    }

    #[test]
    fn table_rejects_inconsistent_cell_counts_and_ambiguous_ids() {
        let mut table = Table::<String>::new(
            "table",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 100.0), None, false),
        );
        table
            .columns
            .push(TableColumn::new("name", "Name", 100.0, 20.0));
        let mut row = TableRow::new("row", 100.0, 20.0);
        row.cells.push("Firefox".to_owned());
        table.rows.push(row);
        assert!(table.is_valid());

        table.rows[0].cells.clear();
        assert!(!table.is_valid());
        assert!(
            table
                .validation_errors()
                .iter()
                .any(|error| error.path == "rows[0].cells")
        );
        table.rows[0].cells.push("Firefox".to_owned());

        table.rows.push(TableRow::new("row", 100.0, 20.0));
        table.rows[1].cells.push("Steam".to_owned());
        assert!(!table.is_valid());
        assert!(
            table
                .validation_errors()
                .iter()
                .any(|error| error.path == "rows[1].id")
        );

        table.rows[1].id = "other-row".to_owned();
        assert!(table.is_valid());
        table
            .columns
            .push(TableColumn::new("name", "Duplicate", 50.0, 20.0));
        assert!(!table.is_valid());
        assert!(
            table
                .validation_errors()
                .iter()
                .any(|error| error.path == "columns[1].id")
        );
    }

    #[test]
    fn single_selection_and_popup_item_ids_must_be_unambiguous() {
        let mut table = Table::<String>::new(
            "table",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 100.0), None, false),
        );
        table.selection_mode = TableSelectionMode::Single;
        for id in ["first", "second"] {
            let mut row = TableRow::new(id, 100.0, 20.0);
            row.properties.selected = true;
            table.rows.push(row);
        }
        assert!(!table.is_valid());
        assert!(
            table
                .validation_errors()
                .iter()
                .any(|error| error.path == "rows")
        );

        let mut menu = PopupMenu::new(
            "menu",
            Point::new(0.0, 0.0),
            WindowDimensions::new(100.0, 100.0),
        );
        menu.items
            .push(PopupMenuItem::action("open", "Open", "file.open"));
        menu.items.push(PopupMenuItem::submenu(
            "more",
            "More",
            vec![PopupMenuItem::action(
                "open",
                "Open again",
                "file.open-again",
            )],
        ));
        assert!(!menu.is_valid());
        assert!(
            menu.validation_errors()
                .iter()
                .any(|error| error.path == "items[1].children[0].id")
        );
    }

    #[test]
    fn duplicate_control_ids_and_non_writable_two_way_bindings_are_invalid() {
        let mut header = WindowHeader::new(
            "header",
            "Header",
            Point::new(0.0, 0.0),
            WindowDimensions::new(100.0, 24.0),
        );
        for _ in 0..2 {
            header.controls.push(Button::new(
                "duplicate-control",
                Point::new(0.0, 0.0),
                WindowDimensions::new(12.0, 12.0),
            ));
        }
        assert!(!header.is_valid());

        let mut column = TableColumn::new("actions", "Actions", 40.0, 20.0);
        for _ in 0..2 {
            column.buttons.push(Button::new(
                "duplicate-button",
                Point::new(0.0, 0.0),
                WindowDimensions::new(12.0, 12.0),
            ));
        }
        assert!(!column.is_valid());

        let mut binding = super::DataBinding {
            source: DataSource::Literal(DynamicValue::Text("constant".to_owned())),
            target: "value".to_owned(),
            mode: BindingMode::TwoWay,
            fallback: None,
        };
        assert!(!binding.is_valid());
        binding.mode = BindingMode::OneWay;
        assert!(binding.is_valid());
    }

    #[test]
    fn drag_selection_rejects_finite_coordinates_whose_bounds_overflow() {
        let mut selection =
            super::DragSelection::begin(Point::new(-f64::MAX, 0.0), SelectionOperation::Replace)
                .unwrap();

        assert!(!selection.update(Point::new(f64::MAX, 0.0)));
        assert_eq!(selection.current, selection.anchor);
        assert!(selection.is_valid());
    }

    #[test]
    fn gui_geometry_validation_rejects_overflow_and_nested_values_are_iterative() {
        let overflow_position = Point::new(f64::MAX, 0.0);
        let dimensions = WindowDimensions::new(f64::MAX, 1.0);
        let button = Button::new("overflow", overflow_position, dimensions);
        assert!(!button.is_valid());

        let mut table = Table::<String>::new(
            "table",
            overflow_position,
            TableLength::new(dimensions, None, false),
        );
        table.selection_mode = TableSelectionMode::Multiple;
        let errors = table.validation_errors();
        assert!(errors.iter().any(|error| error.path == "length.size.width"));
        assert!(!table.begin_drag_selection(overflow_position, SelectionOperation::Replace));

        let popup = PopupMenu::new("menu", overflow_position, dimensions);
        assert!(
            popup
                .validation_errors()
                .iter()
                .any(|error| error.path == "dimensions")
        );

        let mut nested = DynamicValue::Number(f64::NAN);
        for _ in 0..2048 {
            nested = DynamicValue::Array(vec![nested]);
        }
        assert!(!nested.is_valid());
    }

    #[test]
    fn custom_textures_validate_normalized_uv_regions_and_cell_alignment() {
        let texture = CustomTexture {
            key: "icons/firefox".to_owned(),
            region: TextureRegion::new(0.25, 0.0, 0.75, 1.0),
        };
        assert!(texture.is_valid());
        assert!(!TextureRegion::new(0.5, 0.0, 0.5, 1.0).is_valid());

        let mut button = Button::new(
            "icon-button",
            Point::new(0.0, 0.0),
            WindowDimensions::new(24.0, 24.0),
        );
        button.texture = Some(texture.clone());
        assert_eq!(button.texture, Some(texture.clone()));

        let mut row = TableRow::new("row", 80.0, 24.0);
        row.cells.push("Firefox".to_owned());
        row.cell_textures.push(Some(texture.clone()));
        row.cell_behaviors.push(ElementBehavior::default());
        assert!(row.is_valid());
        row.cell_behaviors.push(ElementBehavior::default());
        assert!(!row.is_valid());
        row.cell_behaviors.pop();
        row.cell_textures.clear();
        row.cell_textures.push(Some(CustomTexture {
            key: "invalid".to_owned(),
            region: TextureRegion::new(0.8, 0.0, 0.2, 1.0),
        }));
        assert!(!row.is_valid());
        row.cell_textures = vec![Some(texture)];
        row.cells.clear();
        assert!(!row.is_valid());
    }

    #[test]
    fn text_field_replaces_unicode_selection_without_splitting_utf8() {
        let mut field = TextField::new(
            "search",
            Point::new(4.0, 8.0),
            WindowDimensions::new(180.0, 28.0),
        );
        field.value = "кот 🐈".to_owned();
        field.max_length = Some(4);
        field.select_range(1, 3);

        assert!(field.replace_selection("🐈"));
        assert_eq!(field.value, "к🐈 🐈");
        assert_eq!(field.cursor_position, 2);
        assert!(field.is_valid());

        let mut section = WindowSection::<WindowElement>::new(
            "form",
            Point::new(0.0, 0.0),
            WindowDimensions::new(200.0, 40.0),
        );
        section
            .elements
            .push(WindowElement::TextField(field.clone()));
        assert_eq!(section.elements[0].id(), "search");

        field.read_only = true;
        assert!(!field.replace_selection("!"));
        assert_eq!(field.value, "к🐈 🐈");
    }

    #[test]
    fn popup_menu_routes_nested_actions_and_rejects_separators() {
        let mut menu = PopupMenu::new(
            "file-menu",
            Point::new(12.0, 16.0),
            WindowDimensions::new(180.0, 96.0),
        );
        menu.items
            .push(PopupMenuItem::action("open", "Open", "file.open"));
        menu.items.push(PopupMenuItem::separator("separator"));
        menu.items.push(PopupMenuItem::submenu(
            "more",
            "More",
            vec![PopupMenuItem::action("rename", "Rename", "file.rename")],
        ));

        assert!(menu.is_valid());
        assert!(menu.set_active_item(Some("rename")));
        assert_eq!(menu.active_action(), Some("file.rename"));

        let mut section = WindowSection::<WindowElement>::new(
            "menu-host",
            Point::new(0.0, 0.0),
            WindowDimensions::new(200.0, 120.0),
        );
        section
            .elements
            .push(WindowElement::PopupMenu(menu.clone()));
        assert_eq!(section.elements[0].id(), "file-menu");

        assert!(!menu.set_active_item(Some("separator")));
        assert_eq!(menu.active_action(), Some("file.rename"));

        menu.items[2].enabled = false;
        assert_eq!(menu.action_for_item("rename"), None);
        assert!(!menu.is_valid());
    }

    #[test]
    fn drag_selection_normalizes_direction_and_rejects_invalid_pointer_updates() {
        let mut selection =
            super::DragSelection::begin(Point::new(40.0, 30.0), SelectionOperation::Replace)
                .unwrap();
        assert!(selection.update(Point::new(10.0, 5.0)));
        assert_eq!(
            selection.bounds(),
            crate::geometry::Rect::new(10.0, 5.0, 30.0, 25.0)
        );
        assert!(!selection.update(Point::new(f64::NAN, 1.0)));
        assert_eq!(selection.finish(), Some(selection.bounds()));
        assert!(!selection.update(Point::new(0.0, 0.0)));
        assert!(
            super::DragSelection::begin(
                Point::new(f64::INFINITY, 0.0),
                SelectionOperation::Replace
            )
            .is_none()
        );
    }

    #[test]
    fn table_drag_selection_updates_rows_stably_and_cancel_restores_start() {
        let mut table = Table::<String>::new(
            "files",
            Point::new(10.0, 20.0),
            TableLength::new(WindowDimensions::new(100.0, 100.0), None, false),
        );
        table.header_visible = false;
        table.selection_mode = TableSelectionMode::Multiple;
        for id in ["one", "two", "three"] {
            table.rows.push(TableRow::new(id, 100.0, 10.0));
        }
        table.rows[2].properties.selected = true;

        assert!(table.begin_drag_selection(Point::new(11.0, 21.0), SelectionOperation::Replace));
        assert!(table.update_drag_selection(Point::new(30.0, 35.0)));
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.properties.selected)
                .collect::<Vec<_>>(),
            [true, true, false]
        );
        assert!(table.cancel_drag_selection());
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.properties.selected)
                .collect::<Vec<_>>(),
            [false, false, true]
        );

        assert!(table.begin_drag_selection(Point::new(11.0, 21.0), SelectionOperation::Replace));
        assert!(table.update_drag_selection(Point::new(20.0, 25.0)));
        assert_eq!(
            table.finish_drag_selection(Point::new(f64::NAN, 25.0)),
            None
        );
        assert_eq!(
            table
                .rows
                .iter()
                .map(|row| row.properties.selected)
                .collect::<Vec<_>>(),
            [false, false, true]
        );
    }

    #[test]
    fn table_toggle_drag_is_idempotent_and_finish_returns_final_bounds() {
        let mut table = Table::<String>::new(
            "files",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 60.0), None, false),
        );
        table.header_visible = false;
        table.selection_mode = TableSelectionMode::Multiple;
        table.rows.push(TableRow::new("one", 100.0, 20.0));
        table.rows.push(TableRow::new("two", 100.0, 20.0));
        table.rows[0].properties.selected = true;

        assert!(table.begin_drag_selection(Point::new(5.0, 21.0), SelectionOperation::Toggle));
        assert!(table.update_drag_selection(Point::new(10.0, 25.0)));
        assert!(table.update_drag_selection(Point::new(10.0, 25.0)));
        assert!(table.rows[0].properties.selected);
        assert!(table.rows[1].properties.selected);
        assert_eq!(
            table.finish_drag_selection(Point::new(10.0, 25.0)),
            Some(crate::geometry::Rect::new(5.0, 21.0, 5.0, 4.0))
        );
        assert!(table.drag_selection.is_none());
    }

    #[test]
    fn new_window_has_requested_geometry_and_disabled_capabilities() {
        let window: GenericWindow =
            GenericWindow::new(Point::new(12.0, 24.0), WindowDimensions::new(640.0, 480.0));

        assert_eq!(window.position, Point::new(12.0, 24.0));
        assert_eq!(window.dimensions, WindowDimensions::new(640.0, 480.0));
        assert!(!window.draggable);
        assert!(!window.stretchable);
        assert!(!window.minimizable);
        assert!(!window.closable);
        assert!(window.header.is_none());
        assert!(window.sections.is_empty());
        assert!(window.footer.is_none());
    }

    #[test]
    fn generic_window_corner_radius_defaults_and_rejects_invalid_values() {
        let mut window =
            GenericWindow::<(), ()>::new(Point::new(0.0, 0.0), WindowDimensions::new(120.0, 80.0));
        assert_eq!(window.corner_radius, 12.0);
        assert!(window.is_valid());

        window.corner_radius = f64::NAN;
        assert!(!window.is_valid());
        window.corner_radius = -1.0;
        assert!(!window.is_valid());
    }

    #[test]
    fn window_accepts_typed_sections_and_footer_content() {
        let mut window = GenericWindow::<WindowSection<u8>, WindowFooter<&'static str>>::new(
            Point::new(0.0, 0.0),
            WindowDimensions::new(320.0, 200.0),
        );
        let mut section = WindowSection::new(
            "content",
            Point::new(8.0, 32.0),
            WindowDimensions::new(304.0, 140.0),
        );
        section.elements = vec![1, 2];
        let mut header = WindowHeader::new(
            "title-bar",
            "Settings",
            Point::new(0.0, 0.0),
            WindowDimensions::new(320.0, 28.0),
        );
        header.buttons = vec![WindowHeaderButton::Minimize, WindowHeaderButton::Close];
        let mut footer = WindowFooter::new(
            "actions",
            Point::new(0.0, 172.0),
            WindowDimensions::new(320.0, 28.0),
        );
        footer.elements = vec!["Done"];

        window.draggable = true;
        window.closable = true;
        window.header = Some(header);
        window.sections = vec![section];
        window.footer = Some(footer);

        assert!(window.draggable);
        assert!(window.closable);
        let header = window.header.as_ref().unwrap();
        assert_eq!(header.title, "Settings");
        assert_eq!(
            header.buttons,
            vec![WindowHeaderButton::Minimize, WindowHeaderButton::Close]
        );
        assert_eq!(window.sections[0].id, "content");
        assert_eq!(window.sections[0].elements, vec![1, 2]);
        let footer = window.footer.as_ref().unwrap();
        assert_eq!(footer.id, "actions");
        assert_eq!(footer.elements, vec!["Done"]);
    }

    #[test]
    fn components_default_to_dashed_border_and_support_other_styles() {
        let position = Point::new(4.0, 8.0);
        let dimensions = WindowDimensions::new(100.0, 40.0);
        let mut section = WindowSection::<()>::new("body", position, dimensions);
        let header = WindowHeader::new("header", "Title", position, dimensions);
        let footer = WindowFooter::<()>::new("footer", position, dimensions);

        assert_eq!(section.border_style, WindowBorderStyle::Dashed);
        assert_eq!(header.border_style, WindowBorderStyle::Dashed);
        assert_eq!(footer.border_style, WindowBorderStyle::Dashed);
        assert_eq!(section.border_thickness, 1.0);

        section.border_style = WindowBorderStyle::Full;
        assert_eq!(section.border_style, WindowBorderStyle::Full);
        section.border_style = WindowBorderStyle::None;
        assert_eq!(section.border_style, WindowBorderStyle::None);

        assert_eq!(TableBorders::default().style, WindowBorderStyle::Full);
    }

    #[test]
    fn shared_behavior_covers_textures_animation_layout_data_and_commands() {
        let mut behavior = ElementBehavior::default();
        behavior.opacity = 0.75;
        behavior.visible = Some(true);
        behavior.enabled = Some(true);
        behavior.focusable = true;
        behavior.tab_index = Some(2);
        behavior.tooltip = Some("Search files".to_owned());
        behavior.accessibility = AccessibilityMetadata {
            label: Some("File search".to_owned()),
            description: Some("Filter the visible files".to_owned()),
            role: Some("searchbox".to_owned()),
        };
        behavior.layout = LayoutPolicy {
            width: DimensionMode::Percent(0.75),
            height: DimensionMode::FitContent,
            min_size: WindowDimensions::new(40.0, 20.0),
            max_size: Some(WindowDimensions::new(600.0, 240.0)),
            grow: 1.0,
            shrink: 0.5,
            z_index: 3,
        };
        behavior.textures.hovered = Some(CustomTexture::new("search-hover"));
        behavior.animations.push(AnimationSpec::new(
            "fade-in",
            "opacity",
            AnimationTrigger::Hover,
            0.2,
            vec![
                AnimationKeyframe {
                    offset: 0.0,
                    value: 0.5,
                    easing: Some(AnimationEasing::Linear),
                },
                AnimationKeyframe {
                    offset: 1.0,
                    value: 1.0,
                    easing: None,
                },
            ],
        ));

        let mut binding = DataBinding::from_element("query-model", "value", "value");
        binding.mode = BindingMode::TwoWay;
        binding.fallback = Some(DynamicValue::Text(String::new()));
        behavior.data_bindings.push(binding);
        let mut event = EventBinding::new(InteractionEvent::Submit, "search.submit");
        event.arguments.push(CommandArgument {
            name: "query".to_owned(),
            source: DataSource::ElementProperty {
                element_id: "search-field".to_owned(),
                property: "value".to_owned(),
            },
        });
        behavior.event_bindings.push(event);
        behavior
            .command_bindings
            .push(CommandBinding::action("search.set-query").with_argument("query", "value"));
        behavior.custom_properties.insert(
            "analytics".to_owned(),
            DynamicValue::Object(
                [("tracked".to_owned(), DynamicValue::Boolean(true))]
                    .into_iter()
                    .collect(),
            ),
        );

        assert!(behavior.is_valid());
        assert!(behavior.is_visible(true));
        assert!(behavior.is_enabled(true));
        assert!(!behavior.is_visible(false));
        assert!(!behavior.is_enabled(false));

        let mut element: WindowElement = WindowElement::TextField(TextField::new(
            "search-field",
            Point::new(0.0, 0.0),
            WindowDimensions::new(180.0, 28.0),
        ));
        *element.behavior_mut() = behavior;
        assert!(element.is_valid());
        assert_eq!(
            element.behavior().event_bindings[0].command_id,
            "search.submit"
        );

        element.behavior_mut().enabled = Some(false);
        assert!(!element.behavior().is_enabled(true));
        assert!(element.is_valid());

        let mut invalid = element.behavior().clone();
        invalid.opacity = 1.01;
        assert!(!invalid.is_valid());
        invalid.opacity = 1.0;
        invalid.layout.width = DimensionMode::Percent(f64::NAN);
        assert!(!invalid.is_valid());
        assert!(!DynamicValue::Number(f64::INFINITY).is_valid());
        assert!(!DataBinding::from_element("", "value", "target").is_valid());
    }

    #[test]
    fn rich_header_controls_share_the_component_behavior_contract() {
        let mut window: GenericWindow = GenericWindow::with_id(
            "settings-window",
            Point::new(20.0, 30.0),
            WindowDimensions::new(400.0, 280.0),
        );
        let mut header = WindowHeader::new(
            "settings-header",
            "Settings",
            Point::new(0.0, 0.0),
            WindowDimensions::new(400.0, 32.0),
        );
        let mut close = Button::new(
            "close-control",
            Point::new(368.0, 0.0),
            WindowDimensions::new(32.0, 32.0),
        )
        .with_header_role(WindowHeaderButton::Close);
        close.clickable = Some(ButtonClickBehavior::Animation);
        close.texture = Some(CustomTexture::new("close-icon"));
        close
            .behavior
            .event_bindings
            .push(EventBinding::new(InteractionEvent::Click, "window.close"));
        header.controls.push(close);
        window.header = Some(header);

        assert!(window.is_valid());
        assert_eq!(
            window.header.as_ref().unwrap().controls[0].header_role,
            Some(WindowHeaderButton::Close)
        );
        window.header.as_mut().unwrap().controls[0].behavior.enabled = Some(false);
        assert!(window.is_valid());
        window.header.as_mut().unwrap().controls[0].texture = Some(CustomTexture::new("  "));
        assert!(!window.is_valid());
    }
}
