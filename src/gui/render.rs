//! Adapter from declarative GUI models to `wgpu-api` draw commands.
//!
//! The adapter owns only transient command data. The caller resolves texture keys,
//! owns the renderer, submits the returned commands, and presents the resulting
//! frame through its Wayland surface lifecycle.

use std::collections::HashSet;

use wgpu_api::{Color, DrawCommand, Rect, TextureId};

use super::generic_window::{
    Button, CustomTexture, ElementBehavior, GenericWindow, GuiValidationError, Image, Label,
    PopupMenu, PopupMenuItem, PopupMenuItemKind, ProgressBar, ProgressBarOrientation, Table,
    TableBorderSides, TableCellAlignment, TableScrollbarMode, WindowBorderStyle, WindowElement,
    WindowFooter, WindowHeader, WindowHeaderButton, WindowSection, MAX_POPUP_MENU_DEPTH,
};
use crate::geometry::Point;

/// Built-in window composition supported by the Dock GUI renderer and event host.
pub type GuiWindow =
    GenericWindow<WindowSection<WindowElement<String>>, WindowFooter<WindowElement<String>>>;

/// Immutable window view validated once for repeated draw-command generation.
///
/// The shared borrow prevents ordinary safe Rust mutation of the model while this
/// value exists, so render calls can skip a repeated recursive validation pass.
pub struct ValidatedGuiWindow<'a> {
    window: &'a GuiWindow,
}

impl<'a> ValidatedGuiWindow<'a> {
    /// Validates a built-in window before retaining an immutable borrow to it.
    ///
    /// # Errors
    /// Returns path-qualified structural, geometry, and identity errors.
    pub fn new(window: &'a GuiWindow) -> Result<Self, Vec<GuiValidationError>> {
        let errors = validate_window(window);
        if errors.is_empty() {
            Ok(Self { window })
        } else {
            Err(errors)
        }
    }

    /// Returns the validated model borrowed by this view.
    pub fn window(&self) -> &'a GuiWindow {
        self.window
    }

    /// Builds draw commands without repeating model validation.
    ///
    /// # Coordinate Space
    /// Model and returned command positions use logical pixels.
    ///
    /// # Ownership
    /// Texture keys are resolved by the caller; GPU resources remain renderer-owned.
    ///
    /// # Errors
    /// Returns an error if coordinate conversion exceeds the renderer's finite range.
    pub fn draw_commands(
        &self,
        visual: &GuiVisualState,
        theme: &GuiTheme,
        resolve_texture: impl FnMut(&str) -> Option<TextureId>,
    ) -> Result<Vec<DrawCommand>, Vec<GuiValidationError>> {
        build_validated_draw_commands(self.window, visual, theme, resolve_texture)
    }
}

/// Default colors used when GUI models do not provide explicit styling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuiTheme {
    /// Window background color.
    pub window: Color,
    /// Section, header, footer, and input background color.
    pub surface: Color,
    /// Ordinary button background color.
    pub button: Color,
    /// Pointer-hover or keyboard-focus background color.
    pub highlight: Color,
    /// Selected row or menu item background color.
    pub selected: Color,
    /// Primary text color.
    pub text: Color,
    /// Placeholder, disabled, or secondary text color.
    pub muted_text: Color,
    /// Border and separator color.
    pub border: Color,
    /// Accent color used for carets and active indicators.
    pub accent: Color,
}

impl Default for GuiTheme {
    fn default() -> Self {
        Self {
            window: Color::rgba(0.10, 0.11, 0.14, 0.98),
            surface: Color::rgba(0.15, 0.16, 0.20, 0.98),
            button: Color::rgba(0.22, 0.24, 0.29, 1.0),
            highlight: Color::rgba(0.29, 0.34, 0.43, 1.0),
            selected: Color::rgba(0.19, 0.31, 0.48, 1.0),
            text: Color::rgba(0.94, 0.95, 0.97, 1.0),
            muted_text: Color::rgba(0.60, 0.63, 0.69, 1.0),
            border: Color::rgba(0.43, 0.46, 0.53, 1.0),
            accent: Color::rgba(0.36, 0.66, 1.0, 1.0),
        }
    }
}

/// Hover, focus, press, and scroll state used to render interactive feedback.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GuiVisualState {
    /// Last surface-local logical-pixel pointer position.
    pub pointer_position: (f64, f64),
    /// Stable ID of the element currently under the pointer.
    pub hovered: Option<String>,
    /// Stable ID of the keyboard-focused element.
    pub focused: Option<String>,
    /// Stable ID of the element currently pressed.
    pub pressed: Option<String>,
    /// Vertical scroll offsets by table or popup-menu ID, in logical pixels.
    pub scroll_offsets: std::collections::HashMap<String, f64>,
}

/// Converts a validated GUI model into draw commands consumable by `wgpu-api`.
///
/// # Coordinate Space
/// Model positions and dimensions are logical pixels relative to their parent.
/// Returned command coordinates remain logical pixels; pass them to the renderer
/// with the same scale factor used for the Wayland surface.
///
/// # Ownership
/// The returned vector owns only command data. `resolve_texture` returns opaque
/// renderer-owned handles; this function never creates or destroys GPU resources.
///
/// # Errors
/// Returns path-qualified model validation errors. Unknown texture keys use the
/// default visual fallback rather than aborting an otherwise renderable window.
pub fn build_draw_commands(
    window: &GuiWindow,
    visual: &GuiVisualState,
    theme: &GuiTheme,
    resolve_texture: impl FnMut(&str) -> Option<TextureId>,
) -> Result<Vec<DrawCommand>, Vec<GuiValidationError>> {
    ValidatedGuiWindow::new(window)?.draw_commands(visual, theme, resolve_texture)
}

fn build_validated_draw_commands(
    window: &GuiWindow,
    visual: &GuiVisualState,
    theme: &GuiTheme,
    mut resolve_texture: impl FnMut(&str) -> Option<TextureId>,
) -> Result<Vec<DrawCommand>, Vec<GuiValidationError>> {
    let context = RenderContext::ROOT.child(&window.behavior);
    if !context.visible {
        return Ok(Vec::new());
    }

    let root = window.position;
    let window_rect = rect(
        root.x,
        root.y,
        window.dimensions.width,
        window.dimensions.height,
    );
    let mut renderer = CommandBuilder {
        commands: Vec::new(),
        theme,
        visual,
        resolve_texture: &mut resolve_texture,
        invalid_geometry: false,
        window_rect,
        window_corner_radius: window.corner_radius,
    };
    renderer.commands.push(DrawCommand::PushClip {
        clip_rect: window_rect,
    });
    renderer.rounded_fill(
        window_rect,
        window.corner_radius,
        theme.window,
        context.opacity,
    );
    let window_id = window.id.as_deref().unwrap_or("window");
    renderer.texture(
        window.texture.as_ref(),
        &window.behavior,
        context,
        window_id,
        window_rect,
        false,
    );

    renderer.window_children(window, root, context);
    renderer.rounded_border(
        window_rect,
        window.corner_radius,
        theme.border,
        context.opacity,
    );
    renderer.commands.push(DrawCommand::PopClip);

    if renderer.invalid_geometry {
        return Err(vec![GuiValidationError {
            path: "geometry".to_owned(),
            message: "a logical-pixel coordinate is outside the renderer's finite f32 range"
                .to_owned(),
        }]);
    }
    Ok(renderer.commands)
}

/// Validates the complete built-in window composition and interactive ID scope.
pub fn validate_window(window: &GuiWindow) -> Vec<GuiValidationError> {
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    if !window.is_valid() {
        errors.push(GuiValidationError {
            path: "window".to_owned(),
            message: "root geometry, texture, ID, or behavior is invalid".to_owned(),
        });
    }
    if !window.corner_radius.is_finite() || window.corner_radius < 0.0 {
        errors.push(GuiValidationError {
            path: "corner_radius".to_owned(),
            message: "window corner radius must be finite and non-negative".to_owned(),
        });
    }
    if let Some(header) = &window.header {
        if !header.is_valid() {
            errors.push(GuiValidationError {
                path: "header".to_owned(),
                message: "header geometry, texture, border, or controls are invalid".to_owned(),
            });
        }
        check_unique_id(&mut errors, &mut ids, "header.id", &header.id);
        for control in &header.controls {
            check_unique_id(
                &mut errors,
                &mut ids,
                &format!("header.controls.{}", control.id),
                &control.id,
            );
        }
        for role in &header.buttons {
            check_unique_id(
                &mut errors,
                &mut ids,
                "header.buttons",
                &header_control_id(&header.id, *role),
            );
        }
    }
    for (section_index, section) in window.sections.iter().enumerate() {
        let section_path = format!("sections[{section_index}]");
        if !section.is_valid() {
            errors.push(GuiValidationError {
                path: section_path.clone(),
                message: "section geometry, texture, border, or behavior is invalid".to_owned(),
            });
        }
        errors.extend(validate_elements(
            &section.elements,
            &section_path,
            &mut ids,
        ));
    }
    if let Some(footer) = &window.footer {
        if !footer.is_valid() {
            errors.push(GuiValidationError {
                path: "footer".to_owned(),
                message: "footer geometry, texture, border, or behavior is invalid".to_owned(),
            });
        }
        errors.extend(validate_elements(&footer.elements, "footer", &mut ids));
    }
    errors
}

fn validate_elements(
    elements: &[WindowElement<String>],
    parent_path: &str,
    ids: &mut HashSet<String>,
) -> Vec<GuiValidationError> {
    let mut errors = Vec::new();
    for (element_index, element) in elements.iter().enumerate() {
        let path = format!("{parent_path}.elements[{element_index}]");
        let invalid = match element {
            WindowElement::Table(_) | WindowElement::PopupMenu(_) => false,
            WindowElement::Label(_)
            | WindowElement::Image(_)
            | WindowElement::ProgressBar(_)
            | WindowElement::Button(_)
            | WindowElement::TextField(_) => !element.is_valid(),
        };
        if invalid {
            errors.push(GuiValidationError {
                path: path.clone(),
                message: "element geometry, texture, or behavior is invalid".to_owned(),
            });
        }
        check_unique_id(&mut errors, ids, &path, element.id());
        match element {
            WindowElement::Table(table) => {
                errors.extend(table.validation_errors().into_iter().map(|mut error| {
                    error.path = format!("{path}.{}", error.path);
                    error
                }));
                for column in &table.columns {
                    check_unique_id(
                        &mut errors,
                        ids,
                        &format!("{path}.columns.{}.id", column.id),
                        &column.id,
                    );
                    for button in &column.buttons {
                        check_unique_id(
                            &mut errors,
                            ids,
                            &format!("{path}.columns.{}.buttons", column.id),
                            &button.id,
                        );
                    }
                }
                for row in &table.rows {
                    check_unique_id(
                        &mut errors,
                        ids,
                        &format!("{path}.rows.{}.id", row.id),
                        &row.id,
                    );
                }
            }
            WindowElement::PopupMenu(menu) => {
                errors.extend(menu.validation_errors().into_iter().map(|mut error| {
                    error.path = format!("{path}.{}", error.path);
                    error
                }));
                let mut pending = menu
                    .items
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, item)| (format!("{path}.items[{index}]"), item))
                    .collect::<Vec<_>>();
                while let Some((item_path, item)) = pending.pop() {
                    check_unique_id(&mut errors, ids, &format!("{item_path}.id"), &item.id);
                    pending.extend(
                        item.children
                            .iter()
                            .enumerate()
                            .rev()
                            .map(|(index, child)| {
                                (format!("{item_path}.children[{index}]"), child)
                            }),
                    );
                }
            }
            WindowElement::Label(_)
            | WindowElement::Image(_)
            | WindowElement::ProgressBar(_)
            | WindowElement::Button(_)
            | WindowElement::TextField(_) => {}
        }
    }
    errors
}

fn check_unique_id(
    errors: &mut Vec<GuiValidationError>,
    ids: &mut HashSet<String>,
    path: &str,
    id: &str,
) {
    if id.trim().is_empty() || !ids.insert(id.to_owned()) {
        errors.push(GuiValidationError {
            path: path.to_owned(),
            message: "interactive IDs must be non-empty and unique in a window".to_owned(),
        });
    }
}

struct CommandBuilder<'a, F> {
    commands: Vec<DrawCommand>,
    theme: &'a GuiTheme,
    visual: &'a GuiVisualState,
    resolve_texture: &'a mut F,
    invalid_geometry: bool,
    window_rect: Rect,
    window_corner_radius: f64,
}

#[derive(Clone, Copy)]
enum WindowLayer<'a> {
    Header(&'a WindowHeader),
    Section(&'a WindowSection<WindowElement<String>>),
    Footer(&'a WindowFooter<WindowElement<String>>),
}

impl WindowLayer<'_> {
    fn z_index(self) -> i32 {
        match self {
            Self::Header(header) => header.behavior.layout.z_index,
            Self::Section(section) => section.behavior.layout.z_index,
            Self::Footer(footer) => footer.behavior.layout.z_index,
        }
    }
}

#[derive(Clone, Copy)]
struct RenderContext {
    visible: bool,
    enabled: bool,
    opacity: f64,
}

impl RenderContext {
    const ROOT: Self = Self {
        visible: true,
        enabled: true,
        opacity: 1.0,
    };

    fn child(self, behavior: &ElementBehavior) -> Self {
        Self {
            visible: behavior.is_visible(self.visible),
            enabled: behavior.is_enabled(self.enabled),
            opacity: self.opacity * behavior.opacity,
        }
    }

    fn with_flags(self, visible: bool, enabled: bool) -> Self {
        Self {
            visible: self.visible && visible,
            enabled: self.enabled && enabled,
            ..self
        }
    }
}

impl<F: FnMut(&str) -> Option<TextureId>> CommandBuilder<'_, F> {
    fn window_children(&mut self, window: &GuiWindow, root: Point, parent: RenderContext) {
        let has_custom_order = window
            .header
            .as_ref()
            .is_some_and(|header| header.behavior.layout.z_index != 0)
            || window
                .sections
                .iter()
                .any(|section| section.behavior.layout.z_index != 0)
            || window
                .footer
                .as_ref()
                .is_some_and(|footer| footer.behavior.layout.z_index != 0);

        if !has_custom_order {
            if let Some(header) = window.header.as_ref() {
                self.header(header, root, parent);
            }
            for section in &window.sections {
                self.section(section, root, parent);
            }
            if let Some(footer) = window.footer.as_ref() {
                self.footer(footer, root, parent);
            }
            return;
        }

        let mut layers = Vec::with_capacity(
            window.sections.len()
                + usize::from(window.header.is_some())
                + usize::from(window.footer.is_some()),
        );
        if let Some(header) = window.header.as_ref() {
            layers.push((0usize, WindowLayer::Header(header)));
        }
        layers.extend(
            window
                .sections
                .iter()
                .enumerate()
                .map(|(index, section)| (index + 1, WindowLayer::Section(section))),
        );
        if let Some(footer) = window.footer.as_ref() {
            layers.push((window.sections.len() + 1, WindowLayer::Footer(footer)));
        }
        layers.sort_by_key(|(order, layer)| (layer.z_index(), *order));
        for (_, layer) in layers {
            match layer {
                WindowLayer::Header(header) => self.header(header, root, parent),
                WindowLayer::Section(section) => self.section(section, root, parent),
                WindowLayer::Footer(footer) => self.footer(footer, root, parent),
            }
        }
    }

    fn valid_rect(&mut self, value: Rect) -> Rect {
        if ![
            value.x,
            value.y,
            value.width,
            value.height,
            value.x + value.width,
            value.y + value.height,
        ]
        .into_iter()
        .all(|coordinate| coordinate.is_finite())
        {
            self.invalid_geometry = true;
        }
        value
    }

    fn fill(&mut self, value: Rect, color: Color, opacity: f64) {
        let value = self.valid_rect(value);
        self.commands.push(DrawCommand::Rectangle {
            rect: value,
            color: with_opacity(color, opacity),
            radius: 0.0,
            stroke: None,
            stroke_width: 0.0,
        });
    }

    fn rounded_fill(&mut self, value: Rect, radius: f64, color: Color, opacity: f64) {
        let value = self.valid_rect(value);
        self.commands.push(DrawCommand::Rectangle {
            rect: value,
            color: with_opacity(color, opacity),
            radius: effective_corner_radius(value, radius),
            stroke: None,
            stroke_width: 0.0,
        });
    }

    fn section_background(&mut self, value: Rect, opacity: f64) {
        let matches_window = value.x == self.window_rect.x
            && value.y == self.window_rect.y
            && value.width == self.window_rect.width
            && value.height == self.window_rect.height;
        if matches_window && self.window_corner_radius > 0.0 {
            self.rounded_fill(
                value,
                self.window_corner_radius,
                self.theme.surface,
                opacity,
            );
        } else {
            self.fill(value, self.theme.surface, opacity);
        }
    }

    fn rounded_border(&mut self, value: Rect, radius: f64, color: Color, opacity: f64) {
        let value = self.valid_rect(value);
        self.commands.push(DrawCommand::Rectangle {
            rect: value,
            color: Color::rgba(0.0, 0.0, 0.0, 0.0),
            radius: effective_corner_radius(value, radius),
            stroke: Some(with_opacity(color, opacity)),
            stroke_width: 1.0,
        });
    }

    fn text(
        &mut self,
        content: &str,
        x: f64,
        baseline: f64,
        size: f64,
        color: Color,
        opacity: f64,
    ) {
        self.valid_rect(rect(x, baseline, 0.0, 0.0));
        self.commands.push(DrawCommand::Text {
            position: wgpu_api::Point::new(x as f32, baseline as f32),
            content: content.to_owned(),
            font_size: size as f32,
            color: with_opacity(color, opacity),
            align: 0.0,
        });
    }

    fn texture(
        &mut self,
        texture: Option<&CustomTexture>,
        behavior: &ElementBehavior,
        context: RenderContext,
        id: &str,
        dest: Rect,
        selected: bool,
    ) {
        let state_texture = if !context.enabled {
            behavior.textures.disabled.as_ref()
        } else if self.visual.pressed.as_deref() == Some(id) {
            behavior.textures.pressed.as_ref()
        } else if self.visual.hovered.as_deref() == Some(id) {
            behavior.textures.hovered.as_ref()
        } else if self.visual.focused.as_deref() == Some(id) {
            behavior.textures.focused.as_ref()
        } else if selected {
            behavior.textures.selected.as_ref()
        } else {
            behavior.textures.normal.as_ref()
        };
        let candidates = [state_texture, texture, behavior.textures.normal.as_ref()];
        let texture_id = candidates.into_iter().flatten().find_map(|candidate| {
            (self.resolve_texture)(&candidate.key).map(|texture_id| (texture_id, candidate.region))
        });
        if let Some((texture_id, region)) = texture_id {
            let dest_rect = self.valid_rect(dest);
            self.commands.push(DrawCommand::Image {
                dest_rect,
                texture: texture_id,
                source_uv: rect(
                    region.u_min,
                    region.v_min,
                    region.u_max - region.u_min,
                    region.v_max - region.v_min,
                ),
                tint: with_opacity(Color::WHITE, context.opacity),
            });
        }
    }

    fn border(
        &mut self,
        value: Rect,
        style: WindowBorderStyle,
        thickness: f64,
        color: Color,
        opacity: f64,
    ) {
        self.border_sides(
            value,
            style,
            thickness,
            color,
            opacity,
            TableBorderSides::All,
        );
    }

    fn border_sides(
        &mut self,
        value: Rect,
        style: WindowBorderStyle,
        thickness: f64,
        color: Color,
        opacity: f64,
        sides: TableBorderSides,
    ) {
        if style == WindowBorderStyle::None || thickness <= 0.0 {
            return;
        }
        let value = self.valid_rect(value);
        let thickness = (thickness as f32).max(0.0);
        let color = with_opacity(color, opacity);
        let edges = [
            (value.x, value.y, value.width, thickness),
            (
                value.x,
                value.y + value.height - thickness,
                value.width,
                thickness,
            ),
            (value.x, value.y, thickness, value.height),
            (
                value.x + value.width - thickness,
                value.y,
                thickness,
                value.height,
            ),
        ];
        let indices: &[usize] = match sides {
            TableBorderSides::All => &[0, 1, 2, 3],
            TableBorderSides::Horizontal => &[0, 1],
            TableBorderSides::Vertical => &[2, 3],
            TableBorderSides::Top => &[0],
            TableBorderSides::Bottom => &[1],
        };
        for &index in indices {
            let (x, y, width, height) = edges[index];
            if style == WindowBorderStyle::Full {
                self.fill(
                    rect(x as f64, y as f64, width as f64, height as f64),
                    color,
                    1.0,
                );
                continue;
            }
            let extent = width.max(height);
            let mut offset = 0.0;
            while offset < extent && offset < 4096.0 {
                let length = 6.0_f32.min(extent - offset);
                let (dash_x, dash_y, dash_w, dash_h) = if width >= height {
                    (x + offset, y, length, height)
                } else {
                    (x, y + offset, width, length)
                };
                self.fill(
                    rect(dash_x as f64, dash_y as f64, dash_w as f64, dash_h as f64),
                    color,
                    1.0,
                );
                offset += 10.0;
            }
        }
    }

    fn header(&mut self, header: &WindowHeader, root: Point, parent: RenderContext) {
        let context = parent.child(&header.behavior);
        if !context.visible {
            return;
        }
        let x = root.x + header.position.x;
        let y = root.y + header.position.y;
        let value = rect(x, y, header.dimensions.width, header.dimensions.height);
        self.fill(value, self.theme.surface, context.opacity);
        self.texture(
            header.texture.as_ref(),
            &header.behavior,
            context,
            &header.id,
            value,
            false,
        );
        self.border(
            value,
            header.border_style,
            header.border_thickness,
            self.theme.border,
            context.opacity,
        );
        let controls = header.buttons.len() + header.controls.len();
        let control_width = if controls > 0 {
            super::generic_window::header_control_width(header.dimensions.height)
        } else {
            0.0
        };
        self.text(
            &header.title,
            x + 6.0,
            y + header.dimensions.height * 0.68,
            (header.dimensions.height * 0.42).clamp(8.0, 24.0),
            self.theme.text,
            context.opacity,
        );
        for (index, role) in header.buttons.iter().enumerate() {
            let control = rect(
                x + header.dimensions.width - (index + 1) as f64 * control_width,
                y,
                control_width,
                header.dimensions.height,
            );
            self.fill(control, self.theme.button, context.opacity);
            self.text(
                header_role_label(*role),
                control.x as f64 + control_width / 3.0,
                y + header.dimensions.height * 0.67,
                header.dimensions.height * 0.48,
                self.theme.text,
                context.opacity,
            );
            if let Some(texture) = header.button_textures.get(role) {
                self.texture(
                    Some(texture),
                    &header.behavior,
                    context,
                    &header_control_id(&header.id, *role),
                    control,
                    false,
                );
            }
        }
        for control in &header.controls {
            let value = rect(
                x + control.position.x,
                y + control.position.y,
                control.dimensions.width,
                control.dimensions.height,
            );
            self.button(control, value, context.child(&control.behavior));
        }
    }

    fn section(
        &mut self,
        section: &WindowSection<WindowElement<String>>,
        root: Point,
        parent: RenderContext,
    ) {
        let context = parent.child(&section.behavior);
        if !context.visible {
            return;
        }
        let x = root.x + section.position.x;
        let y = root.y + section.position.y;
        let value = rect(x, y, section.dimensions.width, section.dimensions.height);
        self.section_background(value, context.opacity);
        self.texture(
            section.texture.as_ref(),
            &section.behavior,
            context,
            &section.id,
            value,
            false,
        );
        self.border(
            value,
            section.border_style,
            section.border_thickness,
            self.theme.border,
            context.opacity,
        );
        self.commands
            .push(DrawCommand::PushClip { clip_rect: value });
        self.elements(&section.elements, Point::new(x, y), context);
        self.commands.push(DrawCommand::PopClip);
    }

    fn footer(
        &mut self,
        footer: &WindowFooter<WindowElement<String>>,
        root: Point,
        parent: RenderContext,
    ) {
        let context = parent.child(&footer.behavior);
        if !context.visible {
            return;
        }
        let x = root.x + footer.position.x;
        let y = root.y + footer.position.y;
        let value = rect(x, y, footer.dimensions.width, footer.dimensions.height);
        self.fill(value, self.theme.surface, context.opacity);
        self.texture(
            footer.texture.as_ref(),
            &footer.behavior,
            context,
            &footer.id,
            value,
            false,
        );
        self.border(
            value,
            footer.border_style,
            footer.border_thickness,
            self.theme.border,
            context.opacity,
        );
        self.commands
            .push(DrawCommand::PushClip { clip_rect: value });
        self.elements(&footer.elements, Point::new(x, y), context);
        self.commands.push(DrawCommand::PopClip);
    }

    fn elements(
        &mut self,
        elements: &[WindowElement<String>],
        origin: Point,
        parent: RenderContext,
    ) {
        if elements
            .iter()
            .any(|element| element.behavior().layout.z_index != 0)
        {
            let mut order: Vec<_> = (0..elements.len()).collect();
            order.sort_by_key(|&index| (elements[index].behavior().layout.z_index, index));
            for index in order {
                self.element(&elements[index], origin, parent);
            }
        } else {
            for element in elements {
                self.element(element, origin, parent);
            }
        }
    }

    fn element(&mut self, element: &WindowElement<String>, origin: Point, parent: RenderContext) {
        let context = parent.child(element.behavior());
        if !context.visible {
            return;
        }
        match element {
            WindowElement::Label(label) => self.label(label, origin, context),
            WindowElement::Image(image) => self.image(image, origin, context),
            WindowElement::ProgressBar(progress) => self.progress_bar(progress, origin, context),
            WindowElement::Button(button) => {
                let value = rect(
                    origin.x + button.position.x,
                    origin.y + button.position.y,
                    button.dimensions.width,
                    button.dimensions.height,
                );
                self.button(button, value, context);
            }
            WindowElement::TextField(field) => {
                let value = rect(
                    origin.x + field.position.x,
                    origin.y + field.position.y,
                    field.dimensions.width,
                    field.dimensions.height,
                );
                let focused = self.visual.focused.as_deref() == Some(&field.id);
                let hovered = self.visual.hovered.as_deref() == Some(&field.id);
                let enabled = field.enabled && context.enabled;
                let fill = if !enabled {
                    self.theme.surface
                } else if focused || hovered {
                    self.theme.highlight
                } else {
                    self.theme.button
                };
                self.fill(value, fill, context.opacity);
                self.texture(
                    field.texture.as_ref(),
                    &field.behavior,
                    context.with_flags(true, enabled),
                    &field.id,
                    value,
                    false,
                );
                self.border(
                    value,
                    WindowBorderStyle::Full,
                    if focused { 2.0 } else { 1.0 },
                    if focused {
                        self.theme.accent
                    } else {
                        self.theme.border
                    },
                    context.opacity,
                );
                let display = if field.value.is_empty() {
                    &field.placeholder
                } else {
                    &field.value
                };
                self.commands
                    .push(DrawCommand::PushClip { clip_rect: value });
                if let Some(selection) = field.selection {
                    let start = selection.anchor.min(selection.focus);
                    let end = selection.anchor.max(selection.focus);
                    if end > start {
                        let glyph_width = value.height * 0.26;
                        self.fill(
                            rect(
                                value.x as f64 + 6.0 + start as f64 * glyph_width as f64,
                                value.y as f64 + 3.0,
                                (end - start) as f64 * glyph_width as f64,
                                (value.height - 6.0) as f64,
                            ),
                            self.theme.selected,
                            context.opacity,
                        );
                    }
                }
                self.text(
                    display,
                    value.x as f64 + 6.0,
                    (value.y + value.height * 0.68) as f64,
                    (value.height * 0.48).clamp(8.0, 20.0) as f64,
                    if !enabled || field.value.is_empty() {
                        self.theme.muted_text
                    } else {
                        self.theme.text
                    },
                    context.opacity,
                );
                if focused {
                    let cursor_x =
                        value.x + 6.0 + field.cursor_position as f32 * value.height * 0.26;
                    self.fill(
                        rect(
                            cursor_x as f64,
                            value.y as f64 + 4.0,
                            1.0,
                            (value.height - 8.0) as f64,
                        ),
                        self.theme.accent,
                        context.opacity,
                    );
                }
                self.commands.push(DrawCommand::PopClip);
            }
            WindowElement::Table(table) => self.table(table, origin, parent),
            WindowElement::PopupMenu(menu) => self.popup_menu(menu, origin, parent),
        }
    }

    fn label(&mut self, label: &Label, origin: Point, context: RenderContext) {
        let value = rect(
            origin.x + label.position.x,
            origin.y + label.position.y,
            label.dimensions.width,
            label.dimensions.height,
        );
        let value = self.valid_rect(value);
        self.commands
            .push(DrawCommand::PushClip { clip_rect: value });
        self.commands.push(DrawCommand::Text {
            position: wgpu_api::Point::new(value.x, value.y + label.font_size as f32),
            content: label.text.clone(),
            font_size: label.font_size as f32,
            color: with_opacity(
                if context.enabled {
                    self.theme.text
                } else {
                    self.theme.muted_text
                },
                context.opacity,
            ),
            align: 0.0,
        });
        self.commands.push(DrawCommand::PopClip);
    }

    fn image(&mut self, image: &Image, origin: Point, context: RenderContext) {
        let value = rect(
            origin.x + image.position.x,
            origin.y + image.position.y,
            image.dimensions.width,
            image.dimensions.height,
        );
        self.texture(
            image.texture.as_ref(),
            &image.behavior,
            context,
            &image.id,
            value,
            false,
        );
    }

    fn progress_bar(&mut self, progress: &ProgressBar, origin: Point, context: RenderContext) {
        let value = rect(
            origin.x + progress.position.x,
            origin.y + progress.position.y,
            progress.dimensions.width,
            progress.dimensions.height,
        );
        self.fill(value, self.theme.surface, context.opacity);
        let filled = match progress.orientation {
            ProgressBarOrientation::Horizontal => rect(
                value.x as f64,
                value.y as f64,
                value.width as f64 * progress.value,
                value.height as f64,
            ),
            ProgressBarOrientation::Vertical => rect(
                value.x as f64,
                value.y as f64 + value.height as f64 * (1.0 - progress.value),
                value.width as f64,
                value.height as f64 * progress.value,
            ),
        };
        if progress.value > 0.0 {
            self.fill(filled, self.theme.accent, context.opacity);
        }
        self.border(
            value,
            WindowBorderStyle::Full,
            1.0,
            self.theme.border,
            context.opacity,
        );
    }

    fn button(&mut self, button: &Button, value: Rect, context: RenderContext) {
        if !context.visible {
            return;
        }
        let enabled = context.enabled;
        let active = self.visual.pressed.as_deref() == Some(&button.id)
            || self.visual.hovered.as_deref() == Some(&button.id)
            || self.visual.focused.as_deref() == Some(&button.id);
        let fill = if !enabled {
            self.theme.surface
        } else if active {
            self.theme.highlight
        } else {
            self.theme.button
        };
        if button.corner_radius > 0.0 {
            self.rounded_fill(value, button.corner_radius, fill, context.opacity);
        } else {
            self.fill(value, fill, context.opacity);
        }
        self.texture(
            button.texture.as_ref(),
            &button.behavior,
            context,
            &button.id,
            value,
            false,
        );
        if button.corner_radius > 0.0 {
            self.rounded_border(
                value,
                button.corner_radius,
                self.theme.border,
                context.opacity,
            );
        } else {
            self.border(
                value,
                WindowBorderStyle::Full,
                1.0,
                self.theme.border,
                context.opacity,
            );
        }
        if !button.label.is_empty() {
            self.text(
                &button.label,
                value.x as f64 + 5.0,
                (value.y + value.height * 0.67) as f64,
                (value.height * 0.45).clamp(8.0, 18.0) as f64,
                button.label_color.unwrap_or({
                    if enabled {
                        self.theme.text
                    } else {
                        self.theme.muted_text
                    }
                }),
                context.opacity,
            );
        }
    }

    fn table(&mut self, table: &Table<String>, origin: Point, parent: RenderContext) {
        let context = parent
            .child(&table.behavior)
            .with_flags(table.visible, table.enabled);
        if !context.visible {
            return;
        }
        let x = origin.x + table.position.x;
        let y = origin.y + table.position.y;
        let width = table.length.size.width;
        let height = table.length.size.height;
        let value = rect(x, y, width, height);
        self.fill(value, self.theme.window, context.opacity);
        self.texture(
            table.texture.as_ref(),
            &table.behavior,
            context,
            &table.id,
            value,
            false,
        );
        self.commands
            .push(DrawCommand::PushClip { clip_rect: value });
        let offset = self
            .visual
            .scroll_offsets
            .get(&table.id)
            .copied()
            .filter(|offset| offset.is_finite())
            .unwrap_or(0.0)
            .max(0.0);
        let header_height = table.header_height();
        let header_bottom = y + header_height;
        let mut layout_row_y = header_bottom - offset;
        let mut header_bottom_is_dashed = false;
        for row in table
            .rows
            .iter()
            .filter(|row| row.properties.visible && row.behavior.is_visible(true))
        {
            let row_borders = row.borders.unwrap_or(table.borders);
            if (layout_row_y - header_bottom).abs() < f64::EPSILON
                && row_borders.style == WindowBorderStyle::Dashed
            {
                header_bottom_is_dashed = true;
                break;
            }
            layout_row_y += row.height + table.row_gap;
        }
        let mut column_x = x;
        if table.header_visible {
            for column in table
                .columns
                .iter()
                .filter(|column| column.visible && column.behavior.is_visible(true))
            {
                let column_context = context.child(&column.behavior);
                let column_width = column.width.min((x + width - column_x).max(0.0));
                let cell = rect(column_x, y, column_width, header_height);
                self.fill(cell, self.theme.surface, column_context.opacity);
                self.texture(
                    column.texture.as_ref(),
                    &column.behavior,
                    column_context,
                    &column.id,
                    cell,
                    false,
                );
                let title_width = column_width
                    - column
                        .buttons
                        .iter()
                        .map(|button| button.dimensions.width)
                        .sum::<f64>()
                    - if column.sort != super::generic_window::TableSortMode::Disabled {
                        header_height * 0.5
                    } else {
                        0.0
                    };
                self.text(
                    &column.title,
                    aligned_text_x(
                        &column.title,
                        column_x,
                        title_width.max(0.0),
                        (header_height * 0.42).clamp(8.0, 18.0),
                        column.alignment,
                    ),
                    y + header_height * 0.68,
                    (header_height * 0.42).clamp(8.0, 18.0),
                    if column_context.enabled {
                        self.theme.text
                    } else {
                        self.theme.muted_text
                    },
                    column_context.opacity,
                );
                if let Some(direction) = column.sort_direction {
                    self.text(
                        match direction {
                            super::generic_window::TableSortDirection::Ascending => "↑",
                            super::generic_window::TableSortDirection::Descending => "↓",
                        },
                        column_x + column_width - header_height * 0.55,
                        y + header_height * 0.68,
                        (header_height * 0.38).clamp(8.0, 16.0),
                        self.theme.accent,
                        column_context.opacity,
                    );
                }
                for button in &column.buttons {
                    self.button(
                        button,
                        rect(
                            column_x + button.position.x,
                            y + button.position.y,
                            button.dimensions.width,
                            button.dimensions.height,
                        ),
                        column_context.child(&button.behavior),
                    );
                }
                self.border_sides(
                    cell,
                    column.borders.style,
                    column.borders.thickness,
                    self.theme.border,
                    column_context.opacity,
                    if header_bottom_is_dashed
                        && column.borders.sides == TableBorderSides::Horizontal
                    {
                        TableBorderSides::Top
                    } else {
                        column.borders.sides
                    },
                );
                column_x += column_width + table.column_gap;
            }
        }
        let mut row_y = header_bottom - offset;
        let mut previous_row_is_dashed = false;
        let mut visible_rows = table
            .rows
            .iter()
            .filter(|row| row.properties.visible && row.behavior.is_visible(true))
            .peekable();
        while let Some(row) = visible_rows.next() {
            let row_borders = row.borders.unwrap_or(table.borders);
            let row_is_dashed = row_borders.style == WindowBorderStyle::Dashed;
            let next_row_is_dashed = visible_rows.peek().is_some_and(|next_row| {
                next_row.borders.unwrap_or(table.borders).style == WindowBorderStyle::Dashed
            });
            if row_y + row.height <= y + header_height {
                previous_row_is_dashed = row_is_dashed;
                row_y += row.height + table.row_gap;
                continue;
            }
            if row_y > y + height {
                break;
            }
            let row_width = if row.width > 0.0 {
                row.width.min(width)
            } else {
                width
            };
            let row_context = context
                .child(&row.behavior)
                .with_flags(row.properties.visible, row.properties.enabled);
            let row_rect = rect(x, row_y, row_width, row.height);
            let fill = if !row_context.enabled {
                self.theme.surface
            } else if row.properties.selected {
                self.theme.selected
            } else if row.properties.highlighted
                || self.visual.hovered.as_deref() == Some(row.id.as_str())
            {
                self.theme.highlight
            } else {
                self.theme.window
            };
            self.fill(row_rect, fill, row_context.opacity);
            self.texture(
                row.texture.as_ref(),
                &row.behavior,
                row_context,
                &row.id,
                row_rect,
                row.properties.selected,
            );
            let mut cell_x = x;
            for (index, column) in table.columns.iter().enumerate() {
                if !column.visible || !column.behavior.is_visible(true) {
                    continue;
                }
                let column_width = column.width.min((x + row_width - cell_x).max(0.0));
                let cell_rect = rect(cell_x, row_y, column_width, row.height);
                let cell_behavior = row.cell_behaviors.get(index);
                let cell_context = cell_behavior
                    .map(|behavior| row_context.child(behavior))
                    .unwrap_or(row_context);
                if !cell_context.visible {
                    cell_x += column_width + table.column_gap;
                    continue;
                }
                if let Some(Some(texture)) = row.cell_textures.get(index) {
                    self.texture(
                        Some(texture),
                        cell_behavior.unwrap_or(&row.behavior),
                        cell_context,
                        &format!("{}:{}", row.id, column.id),
                        cell_rect,
                        row.properties.selected,
                    );
                }
                if let Some(value) = row.cells.get(index) {
                    let font_size = row
                        .font_size
                        .unwrap_or_else(|| (row.height * 0.42).clamp(8.0, 18.0));
                    self.text(
                        value,
                        aligned_text_x(value, cell_x, column_width, font_size, column.alignment),
                        row_y + row.height * 0.68,
                        font_size,
                        if cell_context.enabled {
                            self.theme.text
                        } else {
                            self.theme.muted_text
                        },
                        cell_context.opacity,
                    );
                }
                if !row_is_dashed {
                    self.border_sides(
                        cell_rect,
                        column.borders.style,
                        column.borders.thickness,
                        self.theme.border,
                        cell_context.opacity,
                        border_sides_around_dashed_neighbors(
                            column.borders.sides,
                            previous_row_is_dashed,
                            next_row_is_dashed,
                        ),
                    );
                }
                cell_x += column_width + table.column_gap;
            }
            let borders = row.borders.unwrap_or(table.borders);
            self.border_sides(
                row_rect,
                borders.style,
                borders.thickness,
                self.theme.border,
                row_context.opacity,
                border_sides_around_dashed_neighbors(
                    borders.sides,
                    previous_row_is_dashed,
                    next_row_is_dashed,
                ),
            );
            previous_row_is_dashed = row_is_dashed;
            row_y += row.height + table.row_gap;
        }
        if let Some(selection) = &table.drag_selection {
            if selection.active {
                let bounds = selection.bounds();
                self.border(
                    rect(
                        bounds.x + origin.x,
                        bounds.y + origin.y,
                        bounds.width,
                        bounds.height,
                    ),
                    WindowBorderStyle::Dashed,
                    context.opacity,
                    self.theme.accent,
                    1.0,
                );
            }
        }
        let content_height = header_height
            + table
                .rows
                .iter()
                .filter(|row| row.properties.visible && row.behavior.is_visible(true))
                .map(|row| row.height + table.row_gap)
                .sum::<f64>();
        let overflow = (content_height - height).max(0.0);
        let show_scrollbar = table.length.scrollbar == TableScrollbarMode::Always
            || (table.length.scrollbar == TableScrollbarMode::WhenNeeded && overflow > 0.0);
        if show_scrollbar && height > 0.0 {
            let track_width = 5.0_f64.min(width.max(0.0));
            let thumb_height = if content_height > 0.0 {
                (height * height / content_height).clamp(8.0_f64.min(height), height)
            } else {
                height
            };
            let thumb_range = (height - thumb_height).max(0.0);
            let thumb_y = y + if overflow > 0.0 {
                (offset / overflow).clamp(0.0, 1.0) * thumb_range
            } else {
                0.0
            };
            self.fill(
                rect(x + width - track_width, y, track_width, height),
                self.theme.surface,
                context.opacity * 0.75,
            );
            self.fill(
                rect(x + width - track_width, thumb_y, track_width, thumb_height),
                self.theme.accent,
                context.opacity * 0.9,
            );
        }
        self.commands.push(DrawCommand::PopClip);
        self.border_sides(
            value,
            table.borders.style,
            table.borders.thickness,
            self.theme.border,
            context.opacity,
            table.borders.sides,
        );
    }

    fn popup_menu(&mut self, menu: &PopupMenu, origin: Point, parent: RenderContext) {
        let context = parent
            .child(&menu.behavior)
            .with_flags(menu.visible, menu.enabled);
        if !context.visible {
            return;
        }
        let x = origin.x + menu.position.x;
        let y = origin.y + menu.position.y;
        let value = rect(x, y, menu.dimensions.width, menu.dimensions.height);
        self.fill(value, self.theme.window, context.opacity);
        self.texture(
            menu.texture.as_ref(),
            &menu.behavior,
            context,
            &menu.id,
            value,
            false,
        );
        self.border(
            value,
            menu.borders.style,
            menu.borders.thickness,
            self.theme.border,
            context.opacity,
        );
        self.commands.push(DrawCommand::PushClip {
            clip_rect: rect(
                x,
                y,
                menu.dimensions.width * (menu_depth(&menu.items) + 1) as f64,
                menu.dimensions.height,
            ),
        });
        let row_height = if menu.items.is_empty() {
            0.0
        } else {
            menu.dimensions.height / menu.items.len() as f64
        };
        let scroll = self
            .visual
            .scroll_offsets
            .get(&menu.id)
            .copied()
            .filter(|offset| offset.is_finite())
            .unwrap_or(0.0)
            .max(0.0);
        let mut row_y = y - scroll;
        for item in &menu.items {
            self.menu_item(
                item,
                &menu.active_item,
                PopupMenuItemLayout {
                    x,
                    y: row_y,
                    width: menu.dimensions.width,
                    height: row_height,
                    depth: 0,
                    parent: context,
                },
            );
            row_y += row_height;
        }
        self.commands.push(DrawCommand::PopClip);
    }

    fn menu_item(
        &mut self,
        item: &PopupMenuItem,
        active: &Option<String>,
        layout: PopupMenuItemLayout,
    ) {
        let PopupMenuItemLayout {
            x,
            y,
            width,
            height,
            depth,
            parent,
        } = layout;
        if depth >= MAX_POPUP_MENU_DEPTH {
            return;
        }
        let context = parent.child(&item.behavior).with_flags(true, item.enabled);
        if !context.visible {
            return;
        }
        let value = rect(x + depth as f64 * width, y, width, height);
        if item.kind == PopupMenuItemKind::Separator {
            self.fill(
                rect(
                    value.x as f64 + 3.0,
                    value.y as f64 + value.height as f64 / 2.0,
                    (value.width - 6.0) as f64,
                    1.0,
                ),
                self.theme.border,
                context.opacity,
            );
            return;
        }
        let hovered = self.visual.hovered.as_deref() == Some(item.id.as_str());
        let selected = active.as_deref() == Some(&item.id) || hovered;
        self.fill(
            value,
            if selected {
                self.theme.selected
            } else {
                self.theme.window
            },
            context.opacity,
        );
        self.texture(
            item.texture.as_ref(),
            &item.behavior,
            context,
            &item.id,
            value,
            selected,
        );
        if item.checked.is_some() && item.checked == Some(true) {
            self.text(
                "✓",
                value.x as f64 + 4.0,
                y + height * 0.68,
                (height * 0.38).clamp(8.0, 16.0),
                self.theme.accent,
                context.opacity,
            );
        }
        self.text(
            &item.label,
            value.x as f64 + if item.checked.is_some() { 18.0 } else { 6.0 },
            y + height * 0.68,
            (height * 0.45).clamp(8.0, 18.0),
            if context.enabled {
                self.theme.text
            } else {
                self.theme.muted_text
            },
            context.opacity,
        );
        if let Some(shortcut) = item.shortcut.as_deref() {
            let shortcut_x = value.x as f64 + value.width as f64
                - shortcut.chars().count() as f64 * height * 0.24
                - 5.0;
            self.text(
                shortcut,
                shortcut_x,
                y + height * 0.68,
                (height * 0.38).clamp(8.0, 16.0),
                self.theme.muted_text,
                context.opacity,
            );
        }
        if item.kind == PopupMenuItemKind::Submenu {
            self.text(
                "›",
                value.x as f64 + value.width as f64 - height * 0.55,
                y + height * 0.68,
                (height * 0.45).clamp(8.0, 18.0),
                self.theme.muted_text,
                context.opacity,
            );
        }
        let active_descendant = active
            .as_deref()
            .is_some_and(|id| id != item.id && menu_item_contains(item, id));
        let hovered_descendant = self
            .visual
            .hovered
            .as_deref()
            .is_some_and(|id| id != item.id && menu_item_contains(item, id));
        if item.kind == PopupMenuItemKind::Submenu
            && (selected || active_descendant || hovered_descendant)
        {
            for (index, child) in item.children.iter().enumerate() {
                self.menu_item(
                    child,
                    active,
                    PopupMenuItemLayout {
                        x,
                        y: y + index as f64 * height,
                        width,
                        height,
                        depth: depth + 1,
                        parent: context,
                    },
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
struct PopupMenuItemLayout {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    depth: usize,
    parent: RenderContext,
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x: x as f32,
        y: y as f32,
        width: width as f32,
        height: height as f32,
    }
}

fn border_sides_around_dashed_neighbors(
    sides: TableBorderSides,
    previous_row_is_dashed: bool,
    next_row_is_dashed: bool,
) -> TableBorderSides {
    match (sides, previous_row_is_dashed, next_row_is_dashed) {
        (TableBorderSides::Horizontal, true, false) => TableBorderSides::Bottom,
        (TableBorderSides::Horizontal, false, true) => TableBorderSides::Top,
        _ => sides,
    }
}

fn aligned_text_x(
    text: &str,
    x: f64,
    width: f64,
    font_size: f64,
    alignment: TableCellAlignment,
) -> f64 {
    let estimated_width = text.chars().count() as f64 * font_size * 0.58;
    match alignment {
        TableCellAlignment::Start => x + 5.0,
        TableCellAlignment::Center => x + ((width - estimated_width) / 2.0).max(5.0),
        TableCellAlignment::End => (x + width - estimated_width - 5.0).max(x + 5.0),
    }
}

fn menu_depth(items: &[PopupMenuItem]) -> usize {
    let mut pending = items.iter().map(|item| (item, 1usize)).collect::<Vec<_>>();
    let mut max_depth = 0;
    while let Some((item, depth)) = pending.pop() {
        if item.kind == PopupMenuItemKind::Submenu {
            max_depth = max_depth.max(depth.min(MAX_POPUP_MENU_DEPTH));
            pending.extend(item.children.iter().map(|child| (child, depth + 1)));
        }
    }
    max_depth
}

fn menu_item_contains(item: &PopupMenuItem, id: &str) -> bool {
    let mut pending = item.children.iter().collect::<Vec<_>>();
    while let Some(child) = pending.pop() {
        if child.id == id {
            return true;
        }
        pending.extend(child.children.iter());
    }
    false
}

fn with_opacity(mut color: Color, opacity: f64) -> Color {
    color.a *= opacity.clamp(0.0, 1.0) as f32;
    color
}

fn effective_corner_radius(value: Rect, radius: f64) -> f32 {
    radius
        .max(0.0)
        .min(value.width.min(value.height).max(0.0) as f64 * 0.5) as f32
}

fn header_role_label(role: WindowHeaderButton) -> &'static str {
    match role {
        WindowHeaderButton::Minimize => "−",
        WindowHeaderButton::Maximize => "□",
        WindowHeaderButton::Close => "×",
        WindowHeaderButton::Settings => "⚙",
    }
}

/// Returns the stable host-facing ID for a shorthand window-header control.
pub fn header_control_id(header_id: &str, role: WindowHeaderButton) -> String {
    let suffix = match role {
        WindowHeaderButton::Minimize => "minimize",
        WindowHeaderButton::Maximize => "maximize",
        WindowHeaderButton::Close => "close",
        WindowHeaderButton::Settings => "settings",
    };
    format!("{header_id}::{suffix}")
}

#[cfg(test)]
mod tests {
    use super::{
        build_draw_commands, validate_window, GuiTheme, GuiVisualState, GuiWindow,
        ValidatedGuiWindow,
    };
    use crate::geometry::Point;
    use crate::gui::generic_window::{
        Button, CustomTexture, Image, Label, PopupMenu, PopupMenuItem, ProgressBar, Table,
        TableBorderSides, TableBorders, TableCellAlignment, TableColumn, TableLength, TableRow,
        WindowBorderStyle, WindowDimensions, WindowElement, WindowSection,
    };

    #[test]
    fn builds_gpu_draw_commands_for_composed_window() {
        let mut window = GuiWindow::new(Point::new(4.0, 8.0), WindowDimensions::new(240.0, 160.0));
        window.id = Some("settings".to_owned());
        let mut section = WindowSection::new(
            "content",
            Point::new(8.0, 32.0),
            WindowDimensions::new(224.0, 96.0),
        );
        let mut button = Button::new(
            "save",
            Point::new(8.0, 8.0),
            WindowDimensions::new(80.0, 24.0),
        );
        button.texture = Some(CustomTexture::new("save-button"));
        section.elements.push(WindowElement::Button(button));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |key| (key == "save-button").then_some(wgpu_api::TextureId::new(7)),
        )
        .expect("valid GUI window should render");
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Image { texture, .. } if *texture == wgpu_api::TextureId::new(7))));
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Text { content, .. } if content == "save")));
    }

    #[test]
    fn button_rendering_uses_accessible_label_not_stable_id() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 60.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(100.0, 60.0),
        );
        section.elements.push(WindowElement::Button(
            Button::new(
                "save-action",
                Point::new(0.0, 0.0),
                WindowDimensions::new(80.0, 24.0),
            )
            .with_label("Save changes")
            .with_label_color(wgpu_api::Color::BLACK)
            .with_corner_radius(4.0),
        ));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None,
        )
        .unwrap();

        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Text { content, .. } if content == "Save changes")));
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Text { content, color, .. } if content == "Save changes" && *color == wgpu_api::Color::BLACK)));
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Rectangle { rect, radius, .. } if rect.width == 80.0 && *radius == 4.0)));
        assert!(!commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Text { content, .. } if content == "save-action")));
    }

    #[test]
    fn horizontal_table_borders_draw_header_and_row_separators_without_vertical_edges() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(120.0, 100.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(20.0, 20.0),
            WindowDimensions::new(90.0, 70.0),
        );
        let mut table = Table::new(
            "metrics",
            Point::new(3.0, 3.0),
            TableLength::new(WindowDimensions::new(40.0, 30.0), None, false),
        );
        table.borders = TableBorders::new(WindowBorderStyle::None, 0.0);
        let mut column = TableColumn::new("name", "Name", 40.0, 10.0);
        column.borders = TableBorders::new(WindowBorderStyle::Full, 1.0)
            .with_sides(TableBorderSides::Horizontal);
        table.columns.push(column);
        let mut row = TableRow::new("row", 40.0, 12.0);
        row.cells.push("app".to_owned());
        table.rows.push(row);
        section.elements.push(WindowElement::Table(Box::new(table)));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None,
        )
        .unwrap();
        let border_rects = commands
            .iter()
            .filter_map(|command| match command {
                wgpu_api::DrawCommand::Rectangle {
                    rect,
                    color,
                    radius,
                    ..
                } if *color == GuiTheme::default().border
                    && *radius == 0.0
                    && rect.width == 40.0
                    && rect.height == 1.0 =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(border_rects.len(), 4);
    }

    #[test]
    fn read_only_visual_elements_generate_textures_labels_and_usage_fills() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(200.0, 80.0));
        let mut section = WindowSection::new(
            "volumes",
            Point::new(0.0, 0.0),
            WindowDimensions::new(200.0, 80.0),
        );
        section.elements.extend([
            WindowElement::Image(Image::new(
                "volume-icon",
                "System drive",
                Point::new(4.0, 4.0),
                WindowDimensions::new(20.0, 20.0),
                "drive-harddisk",
            )),
            WindowElement::Label(Label::new(
                "volume-name",
                "System drive",
                Point::new(30.0, 4.0),
                WindowDimensions::new(150.0, 16.0),
            )),
            WindowElement::ProgressBar(ProgressBar::new(
                "used-space",
                0.5,
                Point::new(30.0, 25.0),
                WindowDimensions::new(100.0, 6.0),
            )),
        ]);
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |key| (key == "drive-harddisk").then_some(wgpu_api::TextureId::new(9)),
        )
        .unwrap();

        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Image { texture, .. } if *texture == wgpu_api::TextureId::new(9))));
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Text { content, .. } if content == "System drive")));
        assert!(commands.iter().any(|command| matches!(command, wgpu_api::DrawCommand::Rectangle { rect, color, .. } if rect.width == 50.0 && *color == GuiTheme::default().accent)));
    }

    #[test]
    fn higher_z_siblings_are_painted_after_lower_z_siblings() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 60.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(100.0, 60.0),
        );
        let mut higher = Button::new(
            "front",
            Point::new(0.0, 0.0),
            WindowDimensions::new(40.0, 24.0),
        )
        .with_label("Front");
        higher.behavior.layout.z_index = 10;
        let lower = Button::new(
            "back",
            Point::new(0.0, 0.0),
            WindowDimensions::new(40.0, 24.0),
        )
        .with_label("Back");
        section
            .elements
            .extend([WindowElement::Button(higher), WindowElement::Button(lower)]);
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None,
        )
        .unwrap();
        let labels: Vec<_> = commands
            .iter()
            .filter_map(|command| match command {
                wgpu_api::DrawCommand::Text { content, .. }
                    if content == "Front" || content == "Back" =>
                {
                    Some(content.as_str())
                }
                _ => None,
            })
            .collect();

        assert_eq!(labels, ["Back", "Front"]);
    }

    #[test]
    fn reports_nested_invalid_elements_before_rendering() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        section.elements.push(WindowElement::Button(Button::new(
            "",
            Point::new(0.0, 0.0),
            WindowDimensions::new(10.0, 10.0),
        )));
        window.sections.push(section);
        let errors = validate_window(&window);
        assert!(errors
            .iter()
            .any(|error| error.path.contains("elements[0]")));
        assert!(build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None
        )
        .is_err());
    }

    #[test]
    fn unregistered_custom_texture_falls_back_to_vector_visuals() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        let mut button = Button::new(
            "save",
            Point::new(0.0, 0.0),
            WindowDimensions::new(20.0, 12.0),
        );
        button.texture = Some(CustomTexture::new("missing"));
        section.elements.push(WindowElement::Button(button));
        window.sections.push(section);
        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None,
        )
        .unwrap();
        assert!(!commands
            .iter()
            .any(|command| matches!(command, wgpu_api::DrawCommand::Image { .. })));
        assert!(commands
            .iter()
            .any(|command| matches!(command, wgpu_api::DrawCommand::Rectangle { .. })));
    }

    #[test]
    fn validated_window_reuses_its_safe_immutable_model_view() {
        let window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let validated = ValidatedGuiWindow::new(&window).unwrap();

        let commands = validated
            .draw_commands(&GuiVisualState::default(), &GuiTheme::default(), |_| None)
            .unwrap();

        assert_eq!(validated.window(), &window);
        assert!(!commands.is_empty());
    }

    #[test]
    fn hovered_texture_overrides_the_button_base_texture() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        let mut button = Button::new(
            "save",
            Point::new(0.0, 0.0),
            WindowDimensions::new(20.0, 12.0),
        );
        button.texture = Some(CustomTexture::new("normal"));
        button.behavior.textures.hovered = Some(CustomTexture::new("hovered"));
        section.elements.push(WindowElement::Button(button));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState {
                hovered: Some("save".to_owned()),
                ..GuiVisualState::default()
            },
            &GuiTheme::default(),
            |key| match key {
                "normal" => Some(wgpu_api::TextureId::new(1)),
                "hovered" => Some(wgpu_api::TextureId::new(2)),
                _ => None,
            },
        )
        .unwrap();

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Image { texture, .. }
                if *texture == wgpu_api::TextureId::new(2)
        )));
        assert!(!commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Image { texture, .. }
                if *texture == wgpu_api::TextureId::new(1)
        )));
    }

    #[test]
    fn disabled_texture_overrides_the_button_base_texture() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        let mut button = Button::new(
            "save",
            Point::new(0.0, 0.0),
            WindowDimensions::new(20.0, 12.0),
        );
        button.texture = Some(CustomTexture::new("normal"));
        button.behavior.enabled = Some(false);
        button.behavior.textures.disabled = Some(CustomTexture::new("disabled"));
        section.elements.push(WindowElement::Button(button));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |key| match key {
                "normal" => Some(wgpu_api::TextureId::new(1)),
                "disabled" => Some(wgpu_api::TextureId::new(3)),
                _ => None,
            },
        )
        .unwrap();

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Image { texture, .. }
                if *texture == wgpu_api::TextureId::new(3)
        )));
        assert!(!commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Image { texture, .. }
                if *texture == wgpu_api::TextureId::new(1)
        )));
    }

    #[test]
    fn parent_opacity_multiplies_into_child_visuals() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        window.behavior.opacity = 0.5;
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        section.behavior.opacity = 0.5;
        let mut button = Button::new(
            "save",
            Point::new(10.0, 10.0),
            WindowDimensions::new(20.0, 12.0),
        );
        button.behavior.opacity = 0.5;
        section.elements.push(WindowElement::Button(button));
        window.sections.push(section);

        let commands = build_draw_commands(
            &window,
            &GuiVisualState::default(),
            &GuiTheme::default(),
            |_| None,
        )
        .unwrap();

        let button_fill = commands.iter().find_map(|command| match command {
            wgpu_api::DrawCommand::Rectangle { rect, color, .. }
                if rect.x == 10.0 && rect.y == 10.0 && rect.width == 20.0 =>
            {
                Some(color.a)
            }
            _ => None,
        });
        assert_eq!(button_fill, Some(0.125));
    }

    #[test]
    fn nested_component_ids_are_unique_across_the_window() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(90.0, 60.0),
        );
        section.elements.push(WindowElement::Button(Button::new(
            "shared",
            Point::new(0.0, 0.0),
            WindowDimensions::new(20.0, 12.0),
        )));
        let mut menu = PopupMenu::new(
            "menu",
            Point::new(0.0, 20.0),
            WindowDimensions::new(40.0, 20.0),
        );
        menu.items
            .push(PopupMenuItem::action("shared", "Open", "open"));
        section.elements.push(WindowElement::PopupMenu(menu));
        window.sections.push(section);

        assert!(validate_window(&window)
            .iter()
            .any(|error| error.message.contains("unique in a window")));
    }

    #[test]
    fn popup_validation_rejects_excessive_submenu_depth() {
        let mut item = PopupMenuItem::action("leaf", "Leaf", "leaf");
        for depth in (0..64).rev() {
            item = PopupMenuItem::submenu(format!("submenu-{depth}"), "More", vec![item]);
        }
        let mut menu = PopupMenu::new(
            "menu",
            Point::new(0.0, 0.0),
            WindowDimensions::new(40.0, 20.0),
        );
        menu.items.push(item);

        assert!(menu
            .validation_errors()
            .iter()
            .any(|error| error.message.contains("maximum submenu depth")));
    }

    #[test]
    fn renders_nested_popup_items_in_the_submenu_panel() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(200.0, 100.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(200.0, 100.0),
        );
        let mut menu = PopupMenu::new(
            "menu",
            Point::new(10.0, 10.0),
            WindowDimensions::new(80.0, 40.0),
        );
        menu.items.push(PopupMenuItem::submenu(
            "more",
            "More",
            vec![PopupMenuItem::action("open", "Open", "open")],
        ));
        section.elements.push(WindowElement::PopupMenu(menu));
        window.sections.push(section);
        let visual = GuiVisualState {
            hovered: Some("more".to_owned()),
            ..GuiVisualState::default()
        };

        let commands = build_draw_commands(&window, &visual, &GuiTheme::default(), |_| None)
            .expect("valid nested menu should render");

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Text { content, position, .. }
                if content == "Open" && position.x >= 90.0
        )));
    }

    #[test]
    fn table_headers_respect_column_text_alignment() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(120.0, 80.0));
        let mut section = WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            WindowDimensions::new(120.0, 80.0),
        );
        let mut table = Table::<String>::new(
            "records",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 60.0), None, false),
        );
        let mut column = TableColumn::new("name", "Name", 100.0, 20.0);
        column.alignment = TableCellAlignment::End;
        table.columns.push(column);
        let mut row = TableRow::new("row", 100.0, 20.0);
        row.cells.push("value".to_owned());
        table.rows.push(row);
        section.elements.push(WindowElement::Table(Box::new(table)));
        window.sections.push(section);

        let theme = GuiTheme::default();
        let commands = build_draw_commands(&window, &GuiVisualState::default(), &theme, |_| None)
            .expect("valid table should render");

        let title = commands.iter().find_map(|command| match command {
            wgpu_api::DrawCommand::Text {
                content, position, ..
            } if content == "Name" => Some(position.x),
            _ => None,
        });
        assert!(title.is_some_and(|x| x > 40.0));
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { rect, color, .. }
                if rect.width == 100.0 && rect.height == 1.0 && *color == theme.border
        )));
    }

    #[test]
    fn generic_window_background_uses_rounded_corners_by_default() {
        let window = GuiWindow::new(Point::new(4.0, 8.0), WindowDimensions::new(80.0, 40.0));
        let theme = GuiTheme::default();
        let commands = build_draw_commands(&window, &GuiVisualState::default(), &theme, |_| None)
            .expect("valid GUI window should render");

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle {
                rect,
                color,
                radius,
                ..
            } if rect.x == 4.0
                && rect.y == 8.0
                && rect.width == 80.0
                && rect.height == 40.0
                && *color == theme.window
                && *radius == 12.0
        )));
    }

    #[test]
    fn full_window_section_background_preserves_window_corner_radius() {
        let dimensions = WindowDimensions::new(80.0, 40.0);
        let mut window = GuiWindow::new(Point::new(4.0, 8.0), dimensions).with_corner_radius(10.0);
        window.sections.push(WindowSection::new(
            "content",
            Point::new(0.0, 0.0),
            dimensions,
        ));
        let theme = GuiTheme::default();

        let commands = build_draw_commands(&window, &GuiVisualState::default(), &theme, |_| None)
            .expect("valid GUI window should render");

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle {
                rect,
                color,
                radius,
                ..
            } if rect.x == 4.0
                && rect.y == 8.0
                && rect.width == 80.0
                && rect.height == 40.0
                && *color == theme.surface
                && *radius == 10.0
        )));
    }

    #[test]
    fn generic_window_clamps_corner_radius_to_its_smallest_dimension() {
        let window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(18.0, 30.0))
            .with_corner_radius(50.0);
        let theme = GuiTheme::default();
        let commands = build_draw_commands(&window, &GuiVisualState::default(), &theme, |_| None)
            .expect("valid GUI window should render");

        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle {
                rect,
                color,
                radius,
                ..
            } if rect.width == 18.0 && *color == theme.window && *radius == 9.0
        )));
    }

    #[test]
    fn invalid_window_corner_radius_reports_property_path() {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(80.0, 40.0));
        window.corner_radius = -1.0;

        assert!(validate_window(&window)
            .iter()
            .any(|error| error.path == "corner_radius"));
    }
}
