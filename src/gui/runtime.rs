//! Pointer and keyboard interaction for built-in generic GUI windows.
//!
//! The runtime mutates only the supplied model and transient visual/input state.
//! It emits host actions instead of executing application commands, creating
//! Wayland surfaces, or advancing the declarative animation specifications.

use smithay_client_toolkit::seat::{
    keyboard::{KeyEvent, Keysym},
    pointer::{PointerEvent, PointerEventKind, BTN_LEFT, BTN_RIGHT},
};

use super::generic_window::{
    Button, ButtonClickBehavior, CommandArgument, ElementBehavior, InteractionEvent, PopupMenu,
    PopupMenuItem, PopupMenuItemKind, SelectionOperation, Table, TableSelectionMode, TextField,
    TextSelection, WindowElement, WindowHeaderButton,
};
use super::render::{header_control_id, GuiVisualState, GuiWindow};
use crate::geometry::Point;

/// A built-in operation the host may perform in response to generic GUI input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiOperation {
    /// Activate a button, menu item, or row.
    Activate,
    /// Request closing the generic window.
    CloseWindow,
    /// Request minimizing the generic window.
    MinimizeWindow,
    /// Request maximizing or restoring the generic window.
    ToggleMaximize,
    /// Request opening the window's settings.
    OpenSettings,
    /// The generic window's position changed because it was dragged.
    WindowMoved,
    /// The generic window's dimensions changed because it was resized.
    WindowResized,
    /// A table column's sort direction should be applied by the host.
    SortTable,
    /// A table row was dragged to a new position.
    ReorderTableRow,
}

/// Host-facing action emitted by pointer or keyboard input.
#[derive(Clone, Debug, PartialEq)]
pub struct GuiAction {
    /// Generic window identifier, if the model has one.
    pub window_id: Option<String>,
    /// Stable element or header-control identifier associated with the action.
    pub element_id: String,
    /// Declarative component event that occurred.
    pub event: InteractionEvent,
    /// Optional built-in operation or host command to perform.
    pub operation: Option<GuiOperation>,
    /// Host-defined command from an `EventBinding`, when one matched the event.
    pub command_id: Option<String>,
    /// Command payload mappings; the host resolves their data sources.
    pub arguments: Vec<CommandArgument>,
    /// Click behavior preset for a button, when the action originated from one.
    pub click_behavior: Option<ButtonClickBehavior>,
}

/// A surface-local accessibility node resolved from a built-in GUI window.
///
/// Positions and dimensions use logical pixels. `parent_id` establishes the
/// semantic tree; `value`, `selected`, and `checked` describe common control
/// state without taking ownership of host data or renderer resources.
#[derive(Clone, Debug, PartialEq)]
pub struct GuiAccessibilityNode {
    /// Stable model ID (or a generated header-control ID).
    pub id: String,
    /// Stable ID of the containing semantic node, if any.
    pub parent_id: Option<String>,
    /// Accessible role, using model metadata or a built-in fallback.
    pub role: String,
    /// Human-readable accessible name.
    pub label: String,
    /// Optional longer description.
    pub description: Option<String>,
    /// Surface-local top-left position in logical pixels.
    pub position: Point,
    /// Logical-pixel size of the node's hit/render region.
    pub dimensions: super::generic_window::WindowDimensions,
    /// Whether the node and its ancestors are enabled.
    pub enabled: bool,
    /// Whether the node may receive keyboard focus or direct focus actions.
    pub focusable: bool,
    /// Whether this node currently has keyboard focus.
    pub focused: bool,
    /// Selection state, when applicable.
    pub selected: Option<bool>,
    /// Current textual value, when applicable.
    pub value: Option<String>,
    /// Checked state, when applicable.
    pub checked: Option<bool>,
}

/// Built-in accessibility request accepted by a GUI runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiAccessibilityAction {
    /// Move component focus to an enabled focusable node.
    Focus,
    /// Activate the node using its existing pointer-equivalent behavior.
    Activate,
}

#[derive(Clone, Debug)]
enum HitKind {
    Window,
    HeaderTitle,
    HeaderRole(WindowHeaderButton),
    Button,
    TextField,
    Table {
        table_id: String,
        row_id: Option<String>,
        column_id: Option<String>,
        parent_origin: Point,
    },
    MenuItem {
        menu_id: String,
        item_id: String,
        kind: PopupMenuItemKind,
    },
}

#[derive(Clone, Debug)]
struct HitTarget {
    id: String,
    kind: HitKind,
    rect: (f64, f64, f64, f64),
    focusable: bool,
}

fn consider_hit(
    current: &mut Option<(i32, usize, HitTarget)>,
    z_index: i32,
    sibling_order: usize,
    target: Option<HitTarget>,
) {
    let Some(target) = target else {
        return;
    };
    let candidate = (z_index, sibling_order);
    let is_topmost = current
        .as_ref()
        .is_none_or(|(z, order, _)| candidate >= (*z, *order));
    if is_topmost {
        *current = Some((z_index, sibling_order, target));
    }
}

#[derive(Clone, Debug)]
enum PointerCapture {
    Click(HitTarget),
    Move {
        pointer: Point,
        window: Point,
    },
    Resize {
        pointer: Point,
        dimensions: (f64, f64),
    },
    DragButton {
        id: String,
        pointer: Point,
        position: Point,
    },
    TextField {
        id: String,
        anchor: usize,
        origin_x: f64,
        glyph_width: f64,
    },
    SelectTable {
        id: String,
        parent_origin: Point,
    },
    DragTableRow {
        table_id: String,
        row_id: String,
    },
}

/// Stateful interaction runtime for one built-in generic window model.
pub struct GuiWindowRuntime {
    /// Window model owned by this runtime.
    ///
    /// Direct mutations can invalidate the model. Revalidate with
    /// [`super::render::validate_window`] before routing more input; drawing
    /// validates again and returns errors rather than emitting unsafe geometry.
    pub model: GuiWindow,
    /// Pointer, component-focus, pressed, and scroll state consumed by the renderer adapter.
    pub visual: GuiVisualState,
    actions: Vec<GuiAction>,
    capture: Option<PointerCapture>,
}

impl GuiWindowRuntime {
    /// Creates an input runtime for an already validated window model.
    ///
    /// # Errors
    /// Returns all path-qualified validation errors; invalid geometry is never
    /// used for pointer hit testing.
    pub fn new(model: GuiWindow) -> Result<Self, Vec<super::generic_window::GuiValidationError>> {
        let errors = super::render::validate_window(&model);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Self {
            model,
            visual: GuiVisualState::default(),
            actions: Vec::new(),
            capture: None,
        })
    }

    /// Returns queued host actions and clears the internal queue.
    pub fn take_actions(&mut self) -> Vec<GuiAction> {
        std::mem::take(&mut self.actions)
    }

    /// Builds a validated semantic snapshot for assistive technology or host UI.
    ///
    /// The snapshot is computed from the current model and visual state; callers
    /// should request a fresh snapshot after model, focus, selection, or visibility
    /// changes. Node positions are surface-local logical pixels, not screen pixels.
    ///
    /// # Errors
    /// Returns path-qualified validation errors if public model fields were changed
    /// into an invalid state after this runtime was created.
    pub fn accessibility_snapshot(
        &self,
    ) -> Result<Vec<GuiAccessibilityNode>, Vec<super::generic_window::GuiValidationError>> {
        let errors = super::render::validate_window(&self.model);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(build_accessibility_snapshot(&self.model, &self.visual))
    }

    /// Applies a host/assistive-technology focus or activation request.
    ///
    /// Activation uses the same topmost hit-test and event/action queue as pointer
    /// input. The host must drain [`Self::take_actions`] and perform any returned
    /// application operations; this method never executes host commands itself.
    ///
    /// Returns `Ok(false)` when the ID is unknown, disabled, not focusable for a
    /// focus request, or not the current hit target for activation.
    ///
    /// # Errors
    /// Returns path-qualified validation errors if the current model is invalid.
    pub fn perform_accessibility_action(
        &mut self,
        id: &str,
        action: GuiAccessibilityAction,
    ) -> Result<bool, Vec<super::generic_window::GuiValidationError>> {
        let errors = super::render::validate_window(&self.model);
        if !errors.is_empty() {
            return Err(errors);
        }
        let Some(node) = build_accessibility_snapshot(&self.model, &self.visual)
            .into_iter()
            .find(|node| node.id == id)
        else {
            return Ok(false);
        };
        if !node.enabled {
            return Ok(false);
        }
        match action {
            GuiAccessibilityAction::Focus if node.focusable => {
                self.set_focus(Some(node.id));
                Ok(true)
            }
            GuiAccessibilityAction::Focus => Ok(false),
            GuiAccessibilityAction::Activate => {
                let center = Point::new(
                    node.position.x + node.dimensions.width / 2.0,
                    node.position.y + node.dimensions.height / 2.0,
                );
                let Some(target) = self.hit_test(center).filter(|target| target.id == id) else {
                    return Ok(false);
                };
                let actionable = match &target.kind {
                    HitKind::Button => self
                        .button_for_id(id)
                        .is_some_and(|button| button.clickable.is_some()),
                    HitKind::HeaderRole(role) => match role {
                        WindowHeaderButton::Close => self.model.closable,
                        WindowHeaderButton::Minimize => self.model.minimizable,
                        WindowHeaderButton::Maximize | WindowHeaderButton::Settings => true,
                    },
                    HitKind::TextField | HitKind::MenuItem { .. } => true,
                    HitKind::Table {
                        table_id,
                        row_id,
                        column_id,
                        ..
                    } => {
                        row_id.is_some()
                            || column_id.as_ref().is_some_and(|column_id| {
                                self.find_table(table_id)
                                    .and_then(|table| {
                                        table.columns.iter().find(|column| column.id == *column_id)
                                    })
                                    .is_some_and(|column| {
                                        column.sort
                                            != super::generic_window::TableSortMode::Disabled
                                    })
                            })
                    }
                    HitKind::Window | HitKind::HeaderTitle => false,
                };
                if actionable {
                    self.activate(target);
                }
                Ok(actionable)
            }
        }
    }

    /// Processes surface-local Wayland pointer events and reports runtime changes.
    ///
    /// # Coordinate Space
    /// SCTK pointer positions and the model are both interpreted in surface-local
    /// logical pixels. The owning surface's output scale is applied by its renderer
    /// when the generated draw commands are presented.
    ///
    /// Returns whether this frame changed model or rendered visual state enough to
    /// require a redraw. Pointer-position bookkeeping alone does not request one.
    /// An event may enqueue a host action even when this returns `false`; inspect
    /// [`Self::take_actions`] separately.
    pub fn pointer_frame(&mut self, events: &[PointerEvent]) -> bool {
        let mut changed = false;
        for event in events {
            let position = Point::new(event.position.0, event.position.1);
            if !position.x.is_finite() || !position.y.is_finite() {
                continue;
            }
            self.visual.pointer_position = (position.x, position.y);
            match &event.kind {
                PointerEventKind::Enter { .. } => {
                    changed |= self.update_hover(position);
                }
                PointerEventKind::Leave { .. } => {
                    if self.visual.hovered.take().is_some() {
                        changed = true;
                    }
                    if matches!(self.capture, Some(PointerCapture::Click(_))) {
                        self.capture = None;
                        self.visual.pressed = None;
                    }
                }
                PointerEventKind::Motion { .. } => {
                    changed |= self.update_hover(position);
                    changed |= self.update_capture(position);
                }
                PointerEventKind::Press { button, .. } => {
                    changed |= self.pointer_press(*button, position);
                }
                PointerEventKind::Release { button, .. } => {
                    changed |= self.pointer_release(*button, position);
                }
                PointerEventKind::Axis { vertical, .. } => {
                    changed |= self.scroll_at(position, vertical.absolute, vertical.value120);
                }
            }
        }
        changed
    }

    /// Processes a compositor key press or repeat for this focused surface.
    ///
    /// Returns true when the runtime handles built-in navigation or editing.
    /// Ordinary key event bindings can queue an action while returning false.
    pub fn key_event(&mut self, event: &KeyEvent) -> bool {
        let mut changed = false;
        if event.keysym == Keysym::Tab {
            return self.focus_next();
        }
        if event.keysym == Keysym::Escape {
            if self.dismiss_active_menu() {
                return true;
            }
            return self.set_focus(None);
        }

        if let Some(focused_id) = self.visual.focused.clone() {
            self.emit(&focused_id, InteractionEvent::KeyDown, None, None);
            if self.find_text_field(&focused_id).is_some() {
                self.edit_text_field(&focused_id, event);
                return true;
            }
            if event.keysym == Keysym::Return || event.keysym == Keysym::KP_Enter {
                if let Some(target) = self.hit_target_by_id(&focused_id) {
                    self.activate(target);
                    return true;
                }
            }
        }

        if event.keysym == Keysym::Up || event.keysym == Keysym::Down {
            changed |= self.move_active_menu(event.keysym == Keysym::Down);
        }
        if event.keysym == Keysym::Return || event.keysym == Keysym::KP_Enter {
            changed |= self.activate_active_menu();
        }
        changed
    }

    /// Emits a key-up event to the currently focused component.
    ///
    /// Returns `true` when a focused component received the event and a host action
    /// may have been queued.
    pub fn key_release(&mut self, _event: &KeyEvent) -> bool {
        if let Some(id) = self.visual.focused.clone() {
            self.emit(&id, InteractionEvent::KeyUp, None, None);
            true
        } else {
            false
        }
    }

    /// Notifies the runtime that Wayland keyboard focus entered or left its surface.
    ///
    /// Gaining surface focus does not choose a component and returns `false`.
    /// Losing surface focus clears pointer capture, pressed and hovered state, and
    /// component focus. The return value reports only whether component focus
    /// changed, not whether the other transient state was cleared.
    pub fn keyboard_focus(&mut self, focused: bool) -> bool {
        if focused {
            return false;
        }
        self.capture = None;
        self.visual.pressed = None;
        self.visual.hovered = None;
        self.set_focus(None)
    }

    fn pointer_press(&mut self, button: u32, position: Point) -> bool {
        if button != BTN_LEFT && button != BTN_RIGHT {
            return false;
        }
        let Some(target) = self.hit_test(position) else {
            return false;
        };
        let mut changed = false;
        if target.focusable {
            changed |= self.set_focus(Some(target.id.clone()));
        }
        if matches!(&target.kind, HitKind::TextField) {
            if let Some(field) = self.text_field_mut(&target.id) {
                let glyph_width = (field.dimensions.height * 0.26).max(1.0);
                let character =
                    ((position.x - target.rect.0 - 6.0).max(0.0) / glyph_width).round() as usize;
                field.set_cursor_position(character);
                field.selection = None;
            }
        }
        self.visual.pressed = Some(target.id.clone());
        if button == BTN_RIGHT {
            if let HitKind::Table {
                table_id,
                row_id: Some(row_id),
                ..
            } = &target.kind
            {
                let accepts_context = self
                    .find_table(table_id)
                    .and_then(|table| table.rows.iter().find(|row| row.id == *row_id))
                    .is_some_and(|row| row.properties.right_clickable);
                if !accepts_context {
                    return true;
                }
            }
            self.emit_target(&target, InteractionEvent::RightClick, None);
            self.capture = Some(PointerCapture::Click(target));
            return true;
        }
        if button != BTN_LEFT {
            self.capture = None;
            return changed;
        }

        self.capture = match &target.kind {
            HitKind::HeaderTitle if self.model.draggable => Some(PointerCapture::Move {
                pointer: position,
                window: self.model.position,
            }),
            HitKind::TextField => {
                self.find_text_field(&target.id)
                    .map(|field| PointerCapture::TextField {
                        id: target.id.clone(),
                        anchor: field.cursor_position,
                        origin_x: target.rect.0,
                        glyph_width: (field.dimensions.height * 0.26).max(1.0),
                    })
            }
            HitKind::Window
                if self.model.stretchable
                    && position.x >= target.rect.0 + target.rect.2 - 12.0
                    && position.y >= target.rect.1 + target.rect.3 - 12.0 =>
            {
                Some(PointerCapture::Resize {
                    pointer: position,
                    dimensions: (self.model.dimensions.width, self.model.dimensions.height),
                })
            }
            HitKind::Button
                if self
                    .button_for_id(&target.id)
                    .is_some_and(|button| button.draggable) =>
            {
                self.button_for_id(&target.id)
                    .map(|button| PointerCapture::DragButton {
                        id: target.id.clone(),
                        pointer: position,
                        position: button.position,
                    })
            }
            HitKind::Table {
                table_id,
                row_id: Some(row_id),
                ..
            } if self.table_row_is_draggable(table_id, row_id) => {
                Some(PointerCapture::DragTableRow {
                    table_id: table_id.clone(),
                    row_id: row_id.clone(),
                })
            }
            HitKind::Table {
                table_id,
                row_id: None,
                column_id: None,
                parent_origin,
            } => self.table_mut(table_id).and_then(|table| {
                (table.selection_mode != TableSelectionMode::None
                    && table.begin_drag_selection(
                        Point::new(position.x - parent_origin.x, position.y - parent_origin.y),
                        SelectionOperation::Replace,
                    ))
                .then(|| PointerCapture::SelectTable {
                    id: table_id.clone(),
                    parent_origin: *parent_origin,
                })
            }),
            _ => None,
        };
        if self.capture.is_none() {
            self.capture = Some(PointerCapture::Click(target));
        }
        let drag_start = match &self.capture {
            Some(PointerCapture::Move { .. }) => {
                Some((self.window_id(), Some(GuiOperation::WindowMoved)))
            }
            Some(PointerCapture::Resize { .. }) => {
                Some((self.window_id(), Some(GuiOperation::WindowResized)))
            }
            Some(PointerCapture::DragButton { id, .. })
            | Some(PointerCapture::DragTableRow { row_id: id, .. })
            | Some(PointerCapture::SelectTable { id, .. }) => Some((id.clone(), None)),
            _ => None,
        };
        if let Some((id, operation)) = drag_start {
            self.emit(&id, InteractionEvent::DragStart, operation, None);
        }
        true
    }

    fn pointer_release(&mut self, button: u32, position: Point) -> bool {
        if button != BTN_LEFT && button != BTN_RIGHT {
            return false;
        }
        let capture = self.capture.take();
        let pressed_changed = self.visual.pressed.take().is_some();
        let Some(capture) = capture else {
            return pressed_changed;
        };
        match capture {
            PointerCapture::Click(target) => {
                if self
                    .hit_test(position)
                    .is_some_and(|hit| hit.id == target.id)
                {
                    if button == BTN_LEFT {
                        self.activate(target);
                    }
                    true
                } else {
                    true
                }
            }
            PointerCapture::Move { .. } => {
                self.emit(
                    &self.window_id(),
                    InteractionEvent::DragEnd,
                    Some(GuiOperation::WindowMoved),
                    None,
                );
                true
            }
            PointerCapture::Resize { .. } => {
                self.emit(
                    &self.window_id(),
                    InteractionEvent::DragEnd,
                    Some(GuiOperation::WindowResized),
                    None,
                );
                true
            }
            PointerCapture::DragButton { id, .. } => {
                self.emit(&id, InteractionEvent::DragEnd, None, None);
                true
            }
            PointerCapture::TextField { id, anchor, .. } => {
                if let Some(field) = self.text_field_mut(&id) {
                    if field.selection.is_some_and(|selection| {
                        selection.anchor == anchor && selection.focus == anchor
                    }) {
                        field.selection = None;
                    }
                }
                true
            }
            PointerCapture::SelectTable { id, parent_origin } => {
                let scroll_offset = self.visual.scroll_offsets.get(&id).copied().unwrap_or(0.0);
                if let Some(table) = self.table_mut(&id) {
                    table.finish_drag_selection_with_scroll(
                        Point::new(position.x - parent_origin.x, position.y - parent_origin.y),
                        scroll_offset,
                    );
                    self.emit(&id, InteractionEvent::SelectionChanged, None, None);
                    self.emit(&id, InteractionEvent::DragEnd, None, None);
                }
                true
            }
            PointerCapture::DragTableRow { table_id, row_id } => {
                let reordered = self.reorder_table_row(&table_id, &row_id, position);
                self.emit(
                    &row_id,
                    InteractionEvent::DragEnd,
                    reordered.then_some(GuiOperation::ReorderTableRow),
                    None,
                );
                true
            }
        }
    }

    fn update_capture(&mut self, position: Point) -> bool {
        let Some(capture) = self.capture.clone() else {
            return false;
        };
        match capture {
            PointerCapture::Move { pointer, window } => {
                let next = Point::new(
                    window.x + position.x - pointer.x,
                    window.y + position.y - pointer.y,
                );
                if !next.x.is_finite() || !next.y.is_finite() || next == self.model.position {
                    return false;
                }
                self.model.position = next;
                self.emit(
                    &self.window_id(),
                    InteractionEvent::Drag,
                    Some(GuiOperation::WindowMoved),
                    None,
                );
                true
            }
            PointerCapture::Resize {
                pointer,
                dimensions,
            } => {
                let next_width = (dimensions.0 + position.x - pointer.x).max(1.0);
                let next_height = (dimensions.1 + position.y - pointer.y).max(1.0);
                if !next_width.is_finite()
                    || !next_height.is_finite()
                    || (next_width == self.model.dimensions.width
                        && next_height == self.model.dimensions.height)
                {
                    return false;
                }
                self.model.dimensions.width = next_width;
                self.model.dimensions.height = next_height;
                self.emit(
                    &self.window_id(),
                    InteractionEvent::Drag,
                    Some(GuiOperation::WindowResized),
                    None,
                );
                true
            }
            PointerCapture::DragButton {
                id,
                pointer,
                position: start,
            } => {
                let next = Point::new(
                    start.x + position.x - pointer.x,
                    start.y + position.y - pointer.y,
                );
                let moved = self.button_for_id_mut(&id).is_some_and(|button| {
                    let next = Point::new(
                        next.x.clamp(button.domain.x.min, button.domain.x.max),
                        next.y.clamp(button.domain.y.min, button.domain.y.max),
                    );
                    if button.position == next {
                        return false;
                    }
                    button.position = next;
                    true
                });
                if moved {
                    self.emit(&id, InteractionEvent::Drag, None, None);
                }
                moved
            }
            PointerCapture::TextField {
                id,
                anchor,
                origin_x,
                glyph_width,
            } => {
                let focus = ((position.x - origin_x - 6.0).max(0.0) / glyph_width).round() as usize;
                let changed = self.text_field_mut(&id).is_some_and(|field| {
                    let selection = TextSelection { anchor, focus };
                    if field.selection == Some(selection) {
                        return false;
                    }
                    field.select_range(anchor, focus);
                    true
                });
                if changed {
                    self.emit(&id, InteractionEvent::SelectionChanged, None, None);
                }
                changed
            }
            PointerCapture::SelectTable { id, parent_origin } => {
                let scroll_offset = self.visual.scroll_offsets.get(&id).copied().unwrap_or(0.0);
                let changed = self.table_mut(&id).is_some_and(|table| {
                    table.update_drag_selection_with_scroll(
                        Point::new(position.x - parent_origin.x, position.y - parent_origin.y),
                        scroll_offset,
                    )
                });
                if changed {
                    self.emit(&id, InteractionEvent::Drag, None, None);
                }
                changed
            }
            PointerCapture::DragTableRow { .. } => false,
            PointerCapture::Click(_) => false,
        }
    }

    fn update_hover(&mut self, position: Point) -> bool {
        let next = self.hit_test(position).map(|target| target.id);
        if self.visual.hovered == next {
            return false;
        }
        if let Some(old) = self.visual.hovered.take() {
            self.emit(&old, InteractionEvent::PointerLeave, None, None);
        }
        if let Some(id) = next.as_ref() {
            self.emit(id, InteractionEvent::PointerEnter, None, None);
        }
        self.visual.hovered = next;
        true
    }

    fn hit_test(&self, position: Point) -> Option<HitTarget> {
        if !self.model.behavior.is_visible(true) || !self.model.behavior.is_enabled(true) {
            return None;
        }
        let mut topmost = None;
        if let Some(header) =
            self.model.header.as_ref().filter(|header| {
                header.behavior.is_visible(true) && header.behavior.is_enabled(true)
            })
        {
            consider_hit(
                &mut topmost,
                header.behavior.layout.z_index,
                0,
                self.hit_header(header, position),
            );
        }
        for (index, section) in self.model.sections.iter().enumerate() {
            if !section.behavior.is_visible(true) {
                continue;
            }
            let origin = Point::new(
                self.model.position.x + section.position.x,
                self.model.position.y + section.position.y,
            );
            consider_hit(
                &mut topmost,
                section.behavior.layout.z_index,
                index + 1,
                self.hit_elements(
                    &section.elements,
                    origin,
                    position,
                    section.behavior.is_enabled(true),
                ),
            );
        }
        if let Some(footer) =
            self.model.footer.as_ref().filter(|footer| {
                footer.behavior.is_visible(true) && footer.behavior.is_enabled(true)
            })
        {
            let origin = Point::new(
                self.model.position.x + footer.position.x,
                self.model.position.y + footer.position.y,
            );
            consider_hit(
                &mut topmost,
                footer.behavior.layout.z_index,
                self.model.sections.len() + 1,
                self.hit_elements(&footer.elements, origin, position, true),
            );
        }
        if let Some((_, _, target)) = topmost {
            return Some(target);
        }
        let area = (
            self.model.position.x,
            self.model.position.y,
            self.model.dimensions.width,
            self.model.dimensions.height,
        );
        contains(area, position).then(|| HitTarget {
            id: self.window_id(),
            kind: HitKind::Window,
            rect: area,
            focusable: false,
        })
    }

    fn hit_header(
        &self,
        header: &super::generic_window::WindowHeader,
        position: Point,
    ) -> Option<HitTarget> {
        let hx = self.model.position.x + header.position.x;
        let hy = self.model.position.y + header.position.y;
        let control_count = header.buttons.len() + header.controls.len();
        let control_width = if control_count > 0 {
            super::generic_window::header_control_width(header.dimensions.height)
        } else {
            0.0
        };
        for control in header.controls.iter().rev() {
            if !control.behavior.is_visible(true)
                || !control
                    .behavior
                    .is_enabled(header.behavior.is_enabled(true))
            {
                continue;
            }
            let target = button_target(control, hx, hy);
            if contains(target.rect, position) {
                return Some(target);
            }
        }
        for (index, role) in header.buttons.iter().enumerate().rev() {
            let id = header_control_id(&header.id, *role);
            let area = (
                hx + header.dimensions.width - (index + 1) as f64 * control_width,
                hy,
                control_width,
                header.dimensions.height,
            );
            if contains(area, position) {
                return Some(HitTarget {
                    id,
                    kind: HitKind::HeaderRole(*role),
                    rect: area,
                    focusable: true,
                });
            }
        }
        let area = (hx, hy, header.dimensions.width, header.dimensions.height);
        contains(area, position).then(|| HitTarget {
            id: header.id.clone(),
            kind: HitKind::HeaderTitle,
            rect: area,
            focusable: header.behavior.focusable,
        })
    }

    fn hit_elements(
        &self,
        elements: &[WindowElement<String>],
        origin: Point,
        position: Point,
        inherited_enabled: bool,
    ) -> Option<HitTarget> {
        let mut topmost = None;
        for (index, element) in elements.iter().enumerate() {
            let behavior = element.behavior();
            if !behavior.is_visible(true)
                || !behavior.is_enabled(inherited_enabled)
                || behavior.hit_test == super::generic_window::HitTestMode::None
            {
                continue;
            }
            let target = match element {
                WindowElement::Label(_)
                | WindowElement::Image(_)
                | WindowElement::ProgressBar(_) => None,
                WindowElement::Button(button) => {
                    let area = (
                        origin.x + button.position.x,
                        origin.y + button.position.y,
                        button.dimensions.width,
                        button.dimensions.height,
                    );
                    contains(area, position).then(|| HitTarget {
                        id: button.id.clone(),
                        kind: HitKind::Button,
                        rect: area,
                        focusable: button.behavior.focusable,
                    })
                }
                WindowElement::TextField(field) => {
                    let area = (
                        origin.x + field.position.x,
                        origin.y + field.position.y,
                        field.dimensions.width,
                        field.dimensions.height,
                    );
                    (field.enabled && field.behavior.is_enabled(true) && contains(area, position))
                        .then(|| HitTarget {
                            id: field.id.clone(),
                            kind: HitKind::TextField,
                            rect: area,
                            focusable: true,
                        })
                }
                WindowElement::Table(table) => {
                    self.hit_table(table, origin, position, inherited_enabled)
                }
                WindowElement::PopupMenu(menu) => {
                    self.hit_menu_with_enabled(menu, origin, position, inherited_enabled)
                }
            };
            consider_hit(&mut topmost, behavior.layout.z_index, index, target);
        }
        topmost.map(|(_, _, target)| target)
    }

    fn hit_table(
        &self,
        table: &Table<String>,
        origin: Point,
        position: Point,
        inherited_enabled: bool,
    ) -> Option<HitTarget> {
        if !table.visible
            || !table.enabled
            || !table.behavior.is_visible(true)
            || !table.behavior.is_enabled(inherited_enabled)
        {
            return None;
        }
        let x = origin.x + table.position.x;
        let y = origin.y + table.position.y;
        let area = (x, y, table.length.size.width, table.length.size.height);
        if !contains(area, position) {
            return None;
        }
        let header_height = table.header_height();
        if position.y < y + header_height {
            let mut column_x = x;
            for column in &table.columns {
                if column.visible && column.behavior.is_visible(true) {
                    let width = column
                        .width
                        .min((x + table.length.size.width - column_x).max(0.0));
                    if position.x >= column_x && position.x < column_x + width {
                        if !column.behavior.is_enabled(inherited_enabled) {
                            return None;
                        }
                        for button in column.buttons.iter().rev() {
                            let button_rect = (
                                column_x + button.position.x,
                                y + button.position.y,
                                button.dimensions.width,
                                button.dimensions.height,
                            );
                            if column.behavior.is_enabled(inherited_enabled)
                                && button.behavior.is_visible(true)
                                && button
                                    .behavior
                                    .is_enabled(column.behavior.is_enabled(inherited_enabled))
                                && contains(button_rect, position)
                            {
                                return Some(HitTarget {
                                    id: button.id.clone(),
                                    kind: HitKind::Button,
                                    rect: button_rect,
                                    focusable: button.behavior.focusable,
                                });
                            }
                        }
                        return Some(HitTarget {
                            id: column.id.clone(),
                            kind: HitKind::Table {
                                table_id: table.id.clone(),
                                row_id: None,
                                column_id: Some(column.id.clone()),
                                parent_origin: origin,
                            },
                            rect: (column_x, y, width, header_height),
                            focusable: column.behavior.focusable,
                        });
                    }
                    column_x += width + table.column_gap;
                }
            }
            return Some(HitTarget {
                id: table.id.clone(),
                kind: HitKind::Table {
                    table_id: table.id.clone(),
                    row_id: None,
                    column_id: None,
                    parent_origin: origin,
                },
                rect: area,
                focusable: table.behavior.focusable,
            });
        }
        let scroll = self
            .visual
            .scroll_offsets
            .get(&table.id)
            .copied()
            .unwrap_or(0.0);
        let mut row_y = y + header_height - finite_scroll_offset(scroll);
        for row in table
            .rows
            .iter()
            .filter(|row| row.properties.visible && row.behavior.is_visible(true))
        {
            let width = if row.width > 0.0 {
                row.width.min(table.length.size.width)
            } else {
                table.length.size.width
            };
            if row.properties.enabled
                && row
                    .behavior
                    .is_enabled(table.behavior.is_enabled(inherited_enabled))
                && position.x >= x
                && position.x < x + width
                && position.y >= row_y.max(y + header_height)
                && position.y < (row_y + row.height).min(y + table.length.size.height)
            {
                return Some(HitTarget {
                    id: row.id.clone(),
                    kind: HitKind::Table {
                        table_id: table.id.clone(),
                        row_id: Some(row.id.clone()),
                        column_id: None,
                        parent_origin: origin,
                    },
                    rect: (
                        x,
                        row_y.max(y + header_height),
                        width,
                        ((row_y + row.height).min(y + table.length.size.height)
                            - row_y.max(y + header_height))
                        .max(0.0),
                    ),
                    focusable: row.properties.selectable,
                });
            }
            row_y += row.height + table.row_gap;
        }
        Some(HitTarget {
            id: table.id.clone(),
            kind: HitKind::Table {
                table_id: table.id.clone(),
                row_id: None,
                column_id: None,
                parent_origin: origin,
            },
            rect: area,
            focusable: table.behavior.focusable,
        })
    }

    fn hit_menu_with_enabled(
        &self,
        menu: &PopupMenu,
        origin: Point,
        position: Point,
        inherited_enabled: bool,
    ) -> Option<HitTarget> {
        if !menu.visible
            || !menu.enabled
            || !menu.behavior.is_visible(true)
            || !menu.behavior.is_enabled(inherited_enabled)
        {
            return None;
        }
        let x = origin.x + menu.position.x;
        let y = origin.y + menu.position.y;
        if menu.items.is_empty() {
            return None;
        }
        let row_height = menu.dimensions.height / menu.items.len() as f64;
        if row_height <= 0.0 {
            return None;
        }
        let depth = menu_depth(&menu.items);
        if !contains(
            (
                x,
                y,
                menu.dimensions.width * (depth + 1) as f64,
                menu.dimensions.height,
            ),
            position,
        ) {
            return None;
        }
        let scroll = finite_scroll_offset(
            self.visual
                .scroll_offsets
                .get(&menu.id)
                .copied()
                .unwrap_or(0.0),
        );
        self.hit_menu_items(MenuHitContext {
            menu,
            items: &menu.items,
            panel_x: x,
            panel_y: y - scroll,
            width: menu.dimensions.width,
            row_height,
            position,
            inherited_enabled: menu.behavior.is_enabled(inherited_enabled) && menu.enabled,
            depth: 0,
        })
    }

    fn hit_menu_items(&self, context: MenuHitContext<'_>) -> Option<HitTarget> {
        let MenuHitContext {
            menu,
            items,
            panel_x,
            panel_y,
            width,
            row_height,
            position,
            inherited_enabled,
            depth,
        } = context;
        if depth >= super::generic_window::MAX_POPUP_MENU_DEPTH {
            return None;
        }
        for (index, item) in items.iter().enumerate() {
            let item_y = panel_y + index as f64 * row_height;
            let active_descendant = menu
                .active_item
                .as_deref()
                .is_some_and(|id| id != item.id && menu_item_contains(item, id));
            let hovered_descendant = self
                .visual
                .hovered
                .as_deref()
                .is_some_and(|id| id != item.id && menu_item_contains(item, id));
            let submenu_open = item.kind == PopupMenuItemKind::Submenu
                && (menu.active_item.as_deref() == Some(item.id.as_str())
                    || self.visual.hovered.as_deref() == Some(item.id.as_str())
                    || active_descendant
                    || hovered_descendant);
            if submenu_open {
                if let Some(target) = self.hit_menu_items(MenuHitContext {
                    menu,
                    items: &item.children,
                    panel_x: panel_x + width,
                    panel_y: item_y,
                    width,
                    row_height,
                    position,
                    inherited_enabled: inherited_enabled
                        && item.enabled
                        && item.behavior.is_enabled(true),
                    depth: depth + 1,
                }) {
                    return Some(target);
                }
            }
            let item_rect = (panel_x, item_y, width, row_height);
            if contains(item_rect, position)
                && item.enabled
                && item.kind != PopupMenuItemKind::Separator
                && item.behavior.is_visible(true)
                && item.behavior.is_enabled(inherited_enabled)
            {
                return Some(HitTarget {
                    id: item.id.clone(),
                    kind: HitKind::MenuItem {
                        menu_id: menu.id.clone(),
                        item_id: item.id.clone(),
                        kind: item.kind,
                    },
                    rect: item_rect,
                    focusable: true,
                });
            }
        }
        None
    }

    fn activate(&mut self, target: HitTarget) {
        match target.kind {
            HitKind::HeaderRole(role) => {
                let (enabled, operation) = match role {
                    WindowHeaderButton::Close => (self.model.closable, GuiOperation::CloseWindow),
                    WindowHeaderButton::Minimize => {
                        (self.model.minimizable, GuiOperation::MinimizeWindow)
                    }
                    WindowHeaderButton::Maximize => (true, GuiOperation::ToggleMaximize),
                    WindowHeaderButton::Settings => (true, GuiOperation::OpenSettings),
                };
                if enabled {
                    self.emit(&target.id, InteractionEvent::Click, Some(operation), None);
                }
            }
            HitKind::Button => {
                if let Some(button) = self.button_for_id(&target.id) {
                    if let Some(click_behavior) = button.clickable {
                        self.emit(
                            &target.id,
                            InteractionEvent::Click,
                            Some(GuiOperation::Activate),
                            Some(click_behavior),
                        );
                    }
                }
            }
            HitKind::TextField => {
                self.set_focus(Some(target.id.clone()));
                self.emit(&target.id, InteractionEvent::Click, None, None);
            }
            HitKind::Table {
                table_id,
                row_id: Some(row_id),
                ..
            } => {
                let selection_changed = if let Some(table) = self.table_mut(&table_id) {
                    select_table_row(table, &row_id)
                } else {
                    false
                };
                if selection_changed {
                    self.emit(&row_id, InteractionEvent::SelectionChanged, None, None);
                }
                self.emit(
                    &row_id,
                    InteractionEvent::RowActivated,
                    Some(GuiOperation::Activate),
                    None,
                );
            }
            HitKind::Table {
                table_id,
                column_id: Some(column_id),
                ..
            } => {
                let sort_requested = if let Some(table) = self.table_mut(&table_id) {
                    if let Some(column) = table
                        .columns
                        .iter_mut()
                        .find(|column| column.id == column_id)
                    {
                        if column.sort != super::generic_window::TableSortMode::Disabled {
                            column.sort_direction = Some(match column.sort_direction {
                                Some(super::generic_window::TableSortDirection::Ascending) => {
                                    super::generic_window::TableSortDirection::Descending
                                }
                                _ => super::generic_window::TableSortDirection::Ascending,
                            });
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if sort_requested {
                    self.emit(
                        &column_id,
                        InteractionEvent::SortChanged,
                        Some(GuiOperation::SortTable),
                        None,
                    );
                }
            }
            HitKind::MenuItem {
                menu_id,
                item_id,
                kind,
            } => {
                let action_id = if let Some(menu) = self.popup_menu_mut(&menu_id) {
                    menu.set_active_item(Some(&item_id));
                    if kind == PopupMenuItemKind::Action {
                        let action_id = menu.action_for_item(&item_id).map(str::to_owned);
                        if action_id.is_some() {
                            menu.visible = false;
                        }
                        action_id
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(action_id) = action_id {
                    self.dispatch_menu_action(&item_id, action_id);
                }
            }
            HitKind::Window | HitKind::HeaderTitle | HitKind::Table { .. } => {}
        }
    }

    fn set_focus(&mut self, next: Option<String>) -> bool {
        if self.visual.focused == next {
            return false;
        }
        let previous = self.visual.focused.take();
        if let Some(previous) = previous {
            if let Some(field) = self.text_field_mut(&previous) {
                field.focused = false;
            }
            self.emit(&previous, InteractionEvent::Blur, None, None);
        }
        if let Some(id) = next.as_ref() {
            if let Some(field) = self.text_field_mut(id) {
                field.focused = true;
            }
            self.emit(id, InteractionEvent::Focus, None, None);
        }
        self.visual.focused = next;
        true
    }

    fn focus_next(&mut self) -> bool {
        let focusable = self.focusable_ids();
        if focusable.is_empty() {
            return self.set_focus(None);
        }
        let current = self
            .visual
            .focused
            .as_ref()
            .and_then(|current| focusable.iter().position(|id| id == current));
        let next = current.map_or(0, |index| (index + 1) % focusable.len());
        self.set_focus(Some(focusable[next].clone()))
    }

    fn focusable_ids(&self) -> Vec<String> {
        let mut ids: Vec<(String, Option<i32>)> = Vec::new();
        if !self.model.behavior.is_visible(true) || !self.model.behavior.is_enabled(true) {
            return Vec::new();
        }
        if let Some(header) =
            self.model.header.as_ref().filter(|header| {
                header.behavior.is_visible(true) && header.behavior.is_enabled(true)
            })
        {
            ids.extend(
                header
                    .controls
                    .iter()
                    .filter(|button| {
                        button.behavior.focusable
                            && button.behavior.is_visible(true)
                            && button.behavior.is_enabled(header.behavior.is_enabled(true))
                    })
                    .map(|button| (button.id.clone(), button.behavior.tab_index)),
            );
            ids.extend(
                header
                    .buttons
                    .iter()
                    .filter(|role| match role {
                        WindowHeaderButton::Close => self.model.closable,
                        WindowHeaderButton::Minimize => self.model.minimizable,
                        WindowHeaderButton::Maximize | WindowHeaderButton::Settings => true,
                    })
                    .map(|role| {
                        (
                            header_control_id(&header.id, *role),
                            header.behavior.tab_index,
                        )
                    }),
            );
        }
        for section in &self.model.sections {
            if section.behavior.is_visible(true) {
                collect_focusable(
                    &section.elements,
                    &mut ids,
                    section.behavior.is_enabled(true),
                );
            }
        }
        if let Some(footer) =
            self.model.footer.as_ref().filter(|footer| {
                footer.behavior.is_visible(true) && footer.behavior.is_enabled(true)
            })
        {
            collect_focusable(&footer.elements, &mut ids, true);
        }
        if self.model.behavior.focusable {
            ids.push((self.window_id(), self.model.behavior.tab_index));
        }
        ids.retain(|(_, tab_index)| tab_index.is_none_or(|index| index >= 0));
        ids.sort_by_key(|(_, tab_index)| match tab_index {
            Some(index) if *index > 0 => (0, *index),
            _ => (1, 0),
        });
        ids.into_iter().map(|(id, _)| id).collect()
    }

    fn edit_text_field(&mut self, id: &str, event: &KeyEvent) -> bool {
        let Some(field) = self.text_field_mut(id) else {
            return false;
        };
        if !field.enabled || !field.behavior.is_enabled(true) || field.read_only {
            return false;
        }
        let changed = if event.keysym == Keysym::BackSpace {
            if field.selection.is_none() && field.cursor_position > 0 {
                field.select_range(field.cursor_position - 1, field.cursor_position);
            }
            field.replace_selection("")
        } else if event.keysym == Keysym::Delete {
            if field.selection.is_none() {
                let length = field.value.chars().count();
                field.select_range(
                    field.cursor_position,
                    (field.cursor_position + 1).min(length),
                );
            }
            field.replace_selection("")
        } else if event.keysym == Keysym::Left {
            field.set_cursor_position(field.cursor_position.saturating_sub(1));
            return true;
        } else if event.keysym == Keysym::Right {
            field.set_cursor_position((field.cursor_position + 1).min(field.value.chars().count()));
            return true;
        } else if event.keysym == Keysym::Home {
            field.set_cursor_position(0);
            return true;
        } else if event.keysym == Keysym::End {
            field.set_cursor_position(field.value.chars().count());
            return true;
        } else if event.keysym == Keysym::Return || event.keysym == Keysym::KP_Enter {
            if field.multiline {
                field.replace_selection("\n")
            } else {
                self.emit(id, InteractionEvent::Submit, None, None);
                return true;
            }
        } else if let Some(text) = event.utf8.as_deref() {
            field.replace_selection(text)
        } else {
            false
        };
        if changed {
            self.emit(id, InteractionEvent::ValueChanged, None, None);
        }
        changed
    }

    fn dismiss_active_menu(&mut self) -> bool {
        let mut dismissed = false;
        for menu in self.popup_menus_mut() {
            if menu.visible {
                menu.visible = false;
                dismissed = true;
            }
        }
        if dismissed {
            self.emit(&self.window_id(), InteractionEvent::Dismiss, None, None);
        }
        dismissed
    }

    fn move_active_menu(&mut self, down: bool) -> bool {
        let Some(menu) = self
            .popup_menus_mut()
            .into_iter()
            .find(|menu| menu.visible && menu.enabled)
        else {
            return false;
        };
        let mut candidates = Vec::new();
        collect_interactive_menu_ids(&menu.items, &mut candidates);
        if candidates.is_empty() {
            return false;
        }
        let current = menu
            .active_item
            .as_ref()
            .and_then(|id| candidates.iter().position(|candidate| candidate == id));
        let next = match (current, down) {
            (Some(index), true) => (index + 1) % candidates.len(),
            (Some(index), false) => (index + candidates.len() - 1) % candidates.len(),
            (None, true) => 0,
            (None, false) => candidates.len() - 1,
        };
        menu.set_active_item(Some(&candidates[next]));
        true
    }

    fn activate_active_menu(&mut self) -> bool {
        let Some((menu_id, item_id, action_id)) =
            self.popup_menus_mut().into_iter().find_map(|menu| {
                if !menu.visible {
                    return None;
                }
                let item_id = menu.active_item.clone()?;
                let action_id = menu.action_for_item(&item_id)?.to_owned();
                Some((menu.id.clone(), item_id, action_id))
            })
        else {
            return false;
        };
        if let Some(menu) = self.popup_menu_mut(&menu_id) {
            menu.visible = false;
        }
        self.dispatch_menu_action(&item_id, action_id);
        true
    }

    fn dispatch_menu_action(&mut self, item_id: &str, action_id: String) {
        let behavior = self.behavior_for_id(item_id).cloned().unwrap_or_default();
        let bindings: Vec<_> = behavior
            .event_bindings
            .iter()
            .filter(|binding| binding.event == InteractionEvent::Click)
            .cloned()
            .collect();
        if bindings.is_empty() {
            self.push_action(
                item_id,
                InteractionEvent::Click,
                Some(GuiOperation::Activate),
                Some(action_id),
                Vec::new(),
                None,
            );
        } else {
            for binding in bindings {
                self.push_action(
                    item_id,
                    InteractionEvent::Click,
                    Some(GuiOperation::Activate),
                    Some(binding.command_id),
                    binding.arguments,
                    None,
                );
            }
        }
    }

    fn scroll_at(&mut self, position: Point, absolute: f64, value120: i32) -> bool {
        let Some(target) = self.hit_test(position) else {
            return false;
        };
        let scroll = if absolute.abs() > f64::EPSILON {
            absolute
        } else {
            value120 as f64 / 120.0 * 24.0
        };
        if scroll.abs() < f64::EPSILON {
            return false;
        }
        let (id, max) = match target.kind {
            HitKind::Table { table_id, .. } => {
                let Some(table) = self.find_table(&table_id) else {
                    return false;
                };
                let content = table
                    .rows
                    .iter()
                    .map(|row| row.height + table.row_gap)
                    .sum::<f64>();
                (table_id, (content - table.length.size.height).max(0.0))
            }
            HitKind::MenuItem { menu_id, .. } => {
                let Some(menu) = self.find_popup_menu(&menu_id) else {
                    return false;
                };
                (
                    menu_id,
                    (menu.items.len() as f64 * 24.0 - menu.dimensions.height).max(0.0),
                )
            }
            _ => return false,
        };
        let offset = self.visual.scroll_offsets.entry(id).or_default();
        let next = (*offset - scroll).clamp(0.0, max);
        if *offset == next {
            return false;
        }
        *offset = next;
        true
    }

    fn reorder_table_row(&mut self, table_id: &str, row_id: &str, position: Point) -> bool {
        let Some(target) = self.hit_test(position) else {
            return false;
        };
        let HitKind::Table {
            table_id: target_table,
            row_id: Some(target_row),
            ..
        } = target.kind
        else {
            return false;
        };
        if target_table != table_id || target_row == row_id {
            return false;
        }
        let Some(table) = self.table_mut(table_id) else {
            return false;
        };
        let Some(source_index) = table
            .rows
            .iter()
            .position(|row| row.id == row_id && row.properties.draggable)
        else {
            return false;
        };
        let Some(target_index) = table.rows.iter().position(|row| row.id == target_row) else {
            return false;
        };
        let row = table.rows.remove(source_index);
        let insert_at = if source_index < target_index {
            target_index - 1
        } else {
            target_index
        }
        .min(table.rows.len());
        table.rows.insert(insert_at, row);
        true
    }

    fn emit_target(
        &mut self,
        target: &HitTarget,
        event: InteractionEvent,
        operation: Option<GuiOperation>,
    ) {
        let behavior = self
            .behavior_for_id(&target.id)
            .cloned()
            .unwrap_or_default();
        self.emit_with_behavior(&target.id, &behavior, event, operation, None);
    }

    fn emit(
        &mut self,
        id: &str,
        event: InteractionEvent,
        operation: Option<GuiOperation>,
        click_behavior: Option<ButtonClickBehavior>,
    ) {
        let behavior = self.behavior_for_id(id).cloned().unwrap_or_default();
        self.emit_with_behavior(id, &behavior, event, operation, click_behavior);
    }

    fn emit_with_behavior(
        &mut self,
        id: &str,
        behavior: &ElementBehavior,
        event: InteractionEvent,
        operation: Option<GuiOperation>,
        click_behavior: Option<ButtonClickBehavior>,
    ) {
        let bindings: Vec<_> = behavior
            .event_bindings
            .iter()
            .filter(|binding| binding.event == event)
            .cloned()
            .collect();
        if bindings.is_empty() {
            self.push_action(id, event, operation, None, Vec::new(), click_behavior);
        } else {
            for binding in bindings {
                self.push_action(
                    id,
                    event,
                    operation,
                    Some(binding.command_id),
                    binding.arguments,
                    click_behavior,
                );
            }
        }
    }

    fn push_action(
        &mut self,
        id: &str,
        event: InteractionEvent,
        operation: Option<GuiOperation>,
        command_id: Option<String>,
        arguments: Vec<CommandArgument>,
        click_behavior: Option<ButtonClickBehavior>,
    ) {
        self.actions.push(GuiAction {
            window_id: self.model.id.clone(),
            element_id: id.to_owned(),
            event,
            operation,
            command_id,
            arguments,
            click_behavior,
        });
    }

    fn window_id(&self) -> String {
        self.model.id.clone().unwrap_or_else(|| "window".to_owned())
    }

    fn behavior_for_id(&self, id: &str) -> Option<&ElementBehavior> {
        if self.model.id.as_deref() == Some(id) {
            return Some(&self.model.behavior);
        }
        if let Some(header) = &self.model.header {
            if header.id == id {
                return Some(&header.behavior);
            }
            if let Some(control) = header.controls.iter().find(|control| control.id == id) {
                return Some(&control.behavior);
            }
        }
        for section in &self.model.sections {
            if section.id == id {
                return Some(&section.behavior);
            }
            if let Some(behavior) = find_element_behavior(&section.elements, id) {
                return Some(behavior);
            }
        }
        self.model.footer.as_ref().and_then(|footer| {
            if footer.id == id {
                Some(&footer.behavior)
            } else {
                find_element_behavior(&footer.elements, id)
            }
        })
    }

    fn hit_target_by_id(&self, id: &str) -> Option<HitTarget> {
        if self.model.id.as_deref() == Some(id) {
            let area = (
                self.model.position.x,
                self.model.position.y,
                self.model.dimensions.width,
                self.model.dimensions.height,
            );
            return Some(HitTarget {
                id: id.to_owned(),
                kind: HitKind::Window,
                rect: area,
                focusable: true,
            });
        }
        if let Some(header) = &self.model.header {
            if let Some(role) = header
                .buttons
                .iter()
                .copied()
                .find(|role| header_control_id(&header.id, *role) == id)
            {
                let width = super::generic_window::header_control_width(header.dimensions.height);
                let index = header.buttons.iter().position(|entry| *entry == role)?;
                let x = self.model.position.x + header.position.x + header.dimensions.width
                    - (index + 1) as f64 * width;
                let y = self.model.position.y + header.position.y;
                return Some(HitTarget {
                    id: id.to_owned(),
                    kind: HitKind::HeaderRole(role),
                    rect: (x, y, width, header.dimensions.height),
                    focusable: true,
                });
            }
        }
        if let Some(button) = self.button_for_id(id) {
            return Some(HitTarget {
                id: id.to_owned(),
                kind: HitKind::Button,
                rect: (0.0, 0.0, button.dimensions.width, button.dimensions.height),
                focusable: true,
            });
        }
        if self.find_text_field(id).is_some() {
            return Some(HitTarget {
                id: id.to_owned(),
                kind: HitKind::TextField,
                rect: (0.0, 0.0, 0.0, 0.0),
                focusable: true,
            });
        }
        self.hit_test(Point::new(
            self.visual.pointer_position.0,
            self.visual.pointer_position.1,
        ))
        .filter(|target| target.id == id)
    }

    fn button_for_id(&self, id: &str) -> Option<&Button> {
        find_button(&self.model, id)
    }

    fn button_for_id_mut(&mut self, id: &str) -> Option<&mut Button> {
        find_button_mut(&mut self.model, id)
    }

    fn text_field_mut(&mut self, id: &str) -> Option<&mut TextField> {
        find_text_field_mut(&mut self.model, id)
    }

    fn find_text_field(&self, id: &str) -> Option<&TextField> {
        find_text_field(&self.model, id)
    }

    fn table_mut(&mut self, id: &str) -> Option<&mut Table<String>> {
        find_table_mut(&mut self.model, id)
    }

    fn find_table(&self, id: &str) -> Option<&Table<String>> {
        find_table(&self.model, id)
    }

    fn table_row_is_draggable(&self, table_id: &str, row_id: &str) -> bool {
        self.find_table(table_id)
            .and_then(|table| table.rows.iter().find(|row| row.id == row_id))
            .is_some_and(|row| row.properties.draggable)
    }

    fn popup_menu_mut(&mut self, id: &str) -> Option<&mut PopupMenu> {
        find_popup_menu_mut(&mut self.model, id)
    }

    fn find_popup_menu(&self, id: &str) -> Option<&PopupMenu> {
        find_popup_menu(&self.model, id)
    }

    fn popup_menus_mut(&mut self) -> Vec<&mut PopupMenu> {
        popup_menus_mut(&mut self.model)
    }
}

struct MenuHitContext<'a> {
    menu: &'a PopupMenu,
    items: &'a [PopupMenuItem],
    panel_x: f64,
    panel_y: f64,
    width: f64,
    row_height: f64,
    position: Point,
    inherited_enabled: bool,
    depth: usize,
}

fn contains(rect: (f64, f64, f64, f64), position: Point) -> bool {
    rect.2 > 0.0
        && rect.3 > 0.0
        && position.x >= rect.0
        && position.y >= rect.1
        && position.x < rect.0 + rect.2
        && position.y < rect.1 + rect.3
}

fn finite_scroll_offset(offset: f64) -> f64 {
    if offset.is_finite() {
        offset.max(0.0)
    } else {
        0.0
    }
}

fn button_target(button: &Button, origin_x: f64, origin_y: f64) -> HitTarget {
    let area = (
        origin_x + button.position.x,
        origin_y + button.position.y,
        button.dimensions.width,
        button.dimensions.height,
    );
    HitTarget {
        id: button.id.clone(),
        kind: HitKind::Button,
        rect: area,
        focusable: button.behavior.focusable,
    }
}

fn select_table_row(table: &mut Table<String>, row_id: &str) -> bool {
    if table.selection_mode == TableSelectionMode::None {
        return false;
    }
    let mut changed = false;
    for row in &mut table.rows {
        if !row.properties.selectable || !row.properties.enabled || !row.behavior.is_enabled(true) {
            continue;
        }
        if row.id == row_id {
            let selected = match table.selection_mode {
                TableSelectionMode::None => false,
                TableSelectionMode::Single => true,
                TableSelectionMode::Multiple => !row.properties.selected,
            };
            changed |= row.properties.selected != selected;
            row.properties.selected = selected;
        } else if table.selection_mode == TableSelectionMode::Single {
            changed |= row.properties.selected;
            row.properties.selected = false;
        }
    }
    changed
}

fn collect_focusable(
    elements: &[WindowElement<String>],
    output: &mut Vec<(String, Option<i32>)>,
    inherited_enabled: bool,
) {
    for element in elements {
        let behavior = element.behavior();
        if !behavior.is_visible(true) || !behavior.is_enabled(inherited_enabled) {
            continue;
        }
        match element {
            WindowElement::Button(button)
                if button.behavior.focusable && button.clickable.is_some() =>
            {
                output.push((button.id.clone(), button.behavior.tab_index))
            }
            WindowElement::TextField(field) if field.enabled && field.behavior.is_enabled(true) => {
                output.push((field.id.clone(), field.behavior.tab_index))
            }
            WindowElement::Table(table) => {
                if table.visible
                    && table.enabled
                    && table.behavior.is_visible(true)
                    && table.behavior.is_enabled(inherited_enabled)
                    && table.behavior.focusable
                {
                    output.push((table.id.clone(), table.behavior.tab_index));
                }
                for column in &table.columns {
                    if column.visible
                        && column.behavior.is_visible(true)
                        && column
                            .behavior
                            .is_enabled(table.behavior.is_enabled(inherited_enabled))
                    {
                        output.extend(
                            column
                                .buttons
                                .iter()
                                .filter(|button| {
                                    button.behavior.focusable
                                        && button.behavior.is_visible(true)
                                        && button.behavior.is_enabled(
                                            column.behavior.is_enabled(inherited_enabled),
                                        )
                                })
                                .map(|button| (button.id.clone(), button.behavior.tab_index)),
                        );
                    }
                }
            }
            WindowElement::PopupMenu(menu)
                if menu.visible
                    && menu.enabled
                    && menu.behavior.is_visible(true)
                    && menu.behavior.is_enabled(inherited_enabled) =>
            {
                output.push((menu.id.clone(), menu.behavior.tab_index))
            }
            _ => {}
        }
    }
}

fn build_accessibility_snapshot(
    window: &GuiWindow,
    visual: &GuiVisualState,
) -> Vec<GuiAccessibilityNode> {
    let mut nodes = Vec::new();
    let window_id = window.id.as_deref().unwrap_or("window");
    if !window.behavior.is_visible(true) {
        return nodes;
    }
    let title = window
        .header
        .as_ref()
        .map(|header| header.title.as_str())
        .filter(|title| !title.is_empty())
        .unwrap_or(window_id);
    nodes.push(accessibility_node(
        AccessibilityNodeIdentity {
            id: window_id,
            parent_id: None,
            metadata: &window.behavior.accessibility,
            default_role: "window",
            default_label: title,
        },
        AccessibilityNodeGeometry {
            position: window.position,
            dimensions: window.dimensions,
        },
        accessibility_state(
            window.behavior.is_enabled(true),
            window.behavior.focusable,
            visual,
        ),
    ));

    if let Some(header) = window
        .header
        .as_ref()
        .filter(|header| header.behavior.is_visible(true) && window.behavior.is_visible(true))
    {
        let header_position = Point::new(
            window.position.x + header.position.x,
            window.position.y + header.position.y,
        );
        let header_enabled = window.behavior.is_enabled(true) && header.behavior.is_enabled(true);
        nodes.push(accessibility_node(
            AccessibilityNodeIdentity {
                id: &header.id,
                parent_id: Some(window_id),
                metadata: &header.behavior.accessibility,
                default_role: "banner",
                default_label: if header.title.is_empty() {
                    &header.id
                } else {
                    &header.title
                },
            },
            AccessibilityNodeGeometry {
                position: header_position,
                dimensions: header.dimensions,
            },
            accessibility_state(header_enabled, header.behavior.focusable, visual),
        ));
        let control_metadata = super::generic_window::AccessibilityMetadata::default();
        for button in &header.controls {
            let position = Point::new(
                header_position.x + button.position.x,
                header_position.y + button.position.y,
            );
            nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &button.id,
                    parent_id: Some(&header.id),
                    metadata: &control_metadata,
                    default_role: "button",
                    default_label: &button.label,
                },
                AccessibilityNodeGeometry {
                    position,
                    dimensions: button.dimensions,
                },
                accessibility_state(
                    header_enabled && button.behavior.is_enabled(true),
                    button.behavior.focusable,
                    visual,
                ),
            ));
        }
        let control_count = header.buttons.len() + header.controls.len();
        let control_width = if control_count > 0 {
            super::generic_window::header_control_width(header.dimensions.height)
        } else {
            0.0
        };
        for (index, role) in header.buttons.iter().enumerate() {
            let id = header_control_id(&header.id, *role);
            let position = Point::new(
                header_position.x + header.dimensions.width - (index + 1) as f64 * control_width,
                header_position.y,
            );
            let enabled = header_enabled
                && match role {
                    WindowHeaderButton::Close => window.closable,
                    WindowHeaderButton::Minimize => window.minimizable,
                    WindowHeaderButton::Maximize | WindowHeaderButton::Settings => true,
                };
            nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &id,
                    parent_id: Some(&header.id),
                    metadata: &control_metadata,
                    default_role: "button",
                    default_label: header_role_accessibility_label(*role),
                },
                AccessibilityNodeGeometry {
                    position,
                    dimensions: super::generic_window::WindowDimensions::new(
                        control_width,
                        header.dimensions.height,
                    ),
                },
                accessibility_state(enabled, true, visual),
            ));
        }
    }

    for section in &window.sections {
        if !window.behavior.is_visible(true) || !section.behavior.is_visible(true) {
            continue;
        }
        let position = Point::new(
            window.position.x + section.position.x,
            window.position.y + section.position.y,
        );
        let enabled = window.behavior.is_enabled(true) && section.behavior.is_enabled(true);
        nodes.push(accessibility_node(
            AccessibilityNodeIdentity {
                id: &section.id,
                parent_id: Some(window_id),
                metadata: &section.behavior.accessibility,
                default_role: "group",
                default_label: &section.id,
            },
            AccessibilityNodeGeometry {
                position,
                dimensions: section.dimensions,
            },
            accessibility_state(enabled, section.behavior.focusable, visual),
        ));
        append_element_accessibility(
            &section.elements,
            position,
            &section.id,
            enabled,
            visual,
            &mut nodes,
        );
    }

    if let Some(footer) = window
        .footer
        .as_ref()
        .filter(|footer| footer.behavior.is_visible(true) && window.behavior.is_visible(true))
    {
        let position = Point::new(
            window.position.x + footer.position.x,
            window.position.y + footer.position.y,
        );
        let enabled = window.behavior.is_enabled(true) && footer.behavior.is_enabled(true);
        nodes.push(accessibility_node(
            AccessibilityNodeIdentity {
                id: &footer.id,
                parent_id: Some(window_id),
                metadata: &footer.behavior.accessibility,
                default_role: "contentinfo",
                default_label: &footer.id,
            },
            AccessibilityNodeGeometry {
                position,
                dimensions: footer.dimensions,
            },
            accessibility_state(enabled, footer.behavior.focusable, visual),
        ));
        append_element_accessibility(
            &footer.elements,
            position,
            &footer.id,
            enabled,
            visual,
            &mut nodes,
        );
    }
    nodes
}

fn append_element_accessibility(
    elements: &[WindowElement<String>],
    origin: Point,
    parent_id: &str,
    parent_enabled: bool,
    visual: &GuiVisualState,
    nodes: &mut Vec<GuiAccessibilityNode>,
) {
    for element in elements {
        let behavior = element.behavior();
        if !behavior.is_visible(true) {
            continue;
        }
        let enabled = parent_enabled && behavior.is_enabled(true);
        match element {
            WindowElement::Label(label) => nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &label.id,
                    parent_id: Some(parent_id),
                    metadata: &label.behavior.accessibility,
                    default_role: "text",
                    default_label: &label.text,
                },
                AccessibilityNodeGeometry {
                    position: Point::new(origin.x + label.position.x, origin.y + label.position.y),
                    dimensions: label.dimensions,
                },
                accessibility_state(enabled, false, visual).with_value(Some(label.text.clone())),
            )),
            WindowElement::Image(image) => nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &image.id,
                    parent_id: Some(parent_id),
                    metadata: &image.behavior.accessibility,
                    default_role: "img",
                    default_label: &image.alt_text,
                },
                AccessibilityNodeGeometry {
                    position: Point::new(origin.x + image.position.x, origin.y + image.position.y),
                    dimensions: image.dimensions,
                },
                accessibility_state(enabled, false, visual),
            )),
            WindowElement::ProgressBar(progress) => nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &progress.id,
                    parent_id: Some(parent_id),
                    metadata: &progress.behavior.accessibility,
                    default_role: "progressbar",
                    default_label: &progress.id,
                },
                AccessibilityNodeGeometry {
                    position: Point::new(
                        origin.x + progress.position.x,
                        origin.y + progress.position.y,
                    ),
                    dimensions: progress.dimensions,
                },
                accessibility_state(enabled, false, visual)
                    .with_value(Some(format!("{:.0}%", progress.value * 100.0))),
            )),
            WindowElement::Button(button) => nodes.push(accessibility_node(
                AccessibilityNodeIdentity {
                    id: &button.id,
                    parent_id: Some(parent_id),
                    metadata: &button.behavior.accessibility,
                    default_role: "button",
                    default_label: &button.label,
                },
                AccessibilityNodeGeometry {
                    position: Point::new(
                        origin.x + button.position.x,
                        origin.y + button.position.y,
                    ),
                    dimensions: button.dimensions,
                },
                accessibility_state(enabled, button.behavior.focusable, visual),
            )),
            WindowElement::TextField(field) => {
                let enabled = enabled && field.enabled;
                nodes.push(accessibility_node(
                    AccessibilityNodeIdentity {
                        id: &field.id,
                        parent_id: Some(parent_id),
                        metadata: &field.behavior.accessibility,
                        default_role: "textbox",
                        default_label: if field.placeholder.is_empty() {
                            &field.id
                        } else {
                            &field.placeholder
                        },
                    },
                    AccessibilityNodeGeometry {
                        position: Point::new(
                            origin.x + field.position.x,
                            origin.y + field.position.y,
                        ),
                        dimensions: field.dimensions,
                    },
                    accessibility_state(enabled, true, visual)
                        .with_value(Some(field.value.clone())),
                ));
            }
            WindowElement::Table(table) => {
                if !table.visible || !table.behavior.is_visible(true) {
                    continue;
                }
                let table_enabled = enabled && table.enabled && table.behavior.is_enabled(true);
                let table_position =
                    Point::new(origin.x + table.position.x, origin.y + table.position.y);
                nodes.push(accessibility_node(
                    AccessibilityNodeIdentity {
                        id: &table.id,
                        parent_id: Some(parent_id),
                        metadata: &table.behavior.accessibility,
                        default_role: "table",
                        default_label: &table.id,
                    },
                    AccessibilityNodeGeometry {
                        position: table_position,
                        dimensions: table.length.size,
                    },
                    accessibility_state(table_enabled, table.behavior.focusable, visual),
                ));
                let header_height = table.header_height();
                let mut column_x = table_position.x;
                for column in &table.columns {
                    if !column.visible || !column.behavior.is_visible(true) {
                        continue;
                    }
                    let width = column
                        .width
                        .min((table_position.x + table.length.size.width - column_x).max(0.0));
                    let column_enabled = table_enabled && column.behavior.is_enabled(true);
                    nodes.push(accessibility_node(
                        AccessibilityNodeIdentity {
                            id: &column.id,
                            parent_id: Some(&table.id),
                            metadata: &column.behavior.accessibility,
                            default_role: "columnheader",
                            default_label: &column.title,
                        },
                        AccessibilityNodeGeometry {
                            position: Point::new(column_x, table_position.y),
                            dimensions: super::generic_window::WindowDimensions::new(
                                width,
                                header_height,
                            ),
                        },
                        accessibility_state(column_enabled, column.behavior.focusable, visual),
                    ));
                    for button in &column.buttons {
                        nodes.push(accessibility_node(
                            AccessibilityNodeIdentity {
                                id: &button.id,
                                parent_id: Some(&column.id),
                                metadata: &button.behavior.accessibility,
                                default_role: "button",
                                default_label: &button.label,
                            },
                            AccessibilityNodeGeometry {
                                position: Point::new(
                                    column_x + button.position.x,
                                    table_position.y + button.position.y,
                                ),
                                dimensions: button.dimensions,
                            },
                            accessibility_state(
                                column_enabled && button.behavior.is_enabled(true),
                                button.behavior.focusable,
                                visual,
                            ),
                        ));
                    }
                    column_x += width + table.column_gap;
                }
                let scroll = visual.scroll_offsets.get(&table.id).copied().unwrap_or(0.0);
                let viewport_top = table_position.y + header_height;
                let viewport_bottom = table_position.y + table.length.size.height;
                for (index, row) in table.rows.iter().enumerate() {
                    if !row.properties.visible || !row.behavior.is_visible(true) {
                        continue;
                    }
                    let Some(row_y) = table.row_top(index, scroll) else {
                        continue;
                    };
                    let row_y = origin.y + row_y;
                    let top = row_y.max(viewport_top);
                    let bottom = (row_y + row.height).min(viewport_bottom);
                    if bottom <= top {
                        continue;
                    }
                    let width = if row.width > 0.0 {
                        row.width.min(table.length.size.width)
                    } else {
                        table.length.size.width
                    };
                    let value = table
                        .columns
                        .iter()
                        .zip(&row.cells)
                        .filter(|(column, _)| column.visible)
                        .map(|(column, cell)| format!("{}: {}", column.title, cell))
                        .collect::<Vec<_>>()
                        .join(", ");
                    nodes.push(accessibility_node(
                        AccessibilityNodeIdentity {
                            id: &row.id,
                            parent_id: Some(&table.id),
                            metadata: &row.behavior.accessibility,
                            default_role: "row",
                            default_label: &row.id,
                        },
                        AccessibilityNodeGeometry {
                            position: Point::new(table_position.x, top),
                            dimensions: super::generic_window::WindowDimensions::new(
                                width,
                                bottom - top,
                            ),
                        },
                        accessibility_state(
                            table_enabled
                                && row.properties.enabled
                                && row.behavior.is_enabled(true),
                            row.properties.selectable,
                            visual,
                        )
                        .with_selected(Some(row.properties.selected))
                        .with_value((!value.is_empty()).then_some(value)),
                    ));
                }
            }
            WindowElement::PopupMenu(menu) => {
                if !menu.visible || !menu.behavior.is_visible(true) {
                    continue;
                }
                let menu_enabled = enabled && menu.enabled && menu.behavior.is_enabled(true);
                let menu_position =
                    Point::new(origin.x + menu.position.x, origin.y + menu.position.y);
                let depth = menu_accessibility_depth(&menu.items);
                let menu_width = menu.dimensions.width * depth.max(1) as f64;
                nodes.push(accessibility_node(
                    AccessibilityNodeIdentity {
                        id: &menu.id,
                        parent_id: Some(parent_id),
                        metadata: &menu.behavior.accessibility,
                        default_role: "menu",
                        default_label: &menu.id,
                    },
                    AccessibilityNodeGeometry {
                        position: menu_position,
                        dimensions: super::generic_window::WindowDimensions::new(
                            menu_width,
                            menu.dimensions.height,
                        ),
                    },
                    accessibility_state(menu_enabled, menu.behavior.focusable, visual),
                ));
                let row_height = if menu.items.is_empty() {
                    0.0
                } else {
                    menu.dimensions.height / menu.items.len() as f64
                };
                let scroll = visual
                    .scroll_offsets
                    .get(&menu.id)
                    .copied()
                    .filter(|offset| offset.is_finite())
                    .unwrap_or(0.0)
                    .max(0.0);
                for (index, item) in menu.items.iter().enumerate() {
                    append_menu_accessibility(
                        item,
                        &menu.id,
                        menu.active_item.as_deref(),
                        visual,
                        menu_position.x,
                        menu_position.y + index as f64 * row_height - scroll,
                        menu.dimensions.width,
                        row_height,
                        0,
                        menu_enabled,
                        menu_position,
                        super::generic_window::WindowDimensions::new(
                            menu_width,
                            menu.dimensions.height,
                        ),
                        nodes,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_menu_accessibility(
    item: &super::generic_window::PopupMenuItem,
    parent_id: &str,
    active_item: Option<&str>,
    visual: &GuiVisualState,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    depth: usize,
    parent_enabled: bool,
    clip_position: Point,
    clip_dimensions: super::generic_window::WindowDimensions,
    nodes: &mut Vec<GuiAccessibilityNode>,
) {
    if depth >= super::generic_window::MAX_POPUP_MENU_DEPTH || !item.behavior.is_visible(true) {
        return;
    }
    let item_x = x + depth as f64 * width;
    let clipped_left = item_x.max(clip_position.x);
    let clipped_top = y.max(clip_position.y);
    let clipped_right = (item_x + width).min(clip_position.x + clip_dimensions.width);
    let clipped_bottom = (y + height).min(clip_position.y + clip_dimensions.height);
    if clipped_right <= clipped_left || clipped_bottom <= clipped_top {
        return;
    }
    let enabled = parent_enabled && item.enabled && item.behavior.is_enabled(true);
    let role = if item.kind == PopupMenuItemKind::Separator {
        "separator"
    } else if item.checked.is_some() {
        "menuitemcheckbox"
    } else {
        "menuitem"
    };
    nodes.push(accessibility_node(
        AccessibilityNodeIdentity {
            id: &item.id,
            parent_id: Some(parent_id),
            metadata: &item.behavior.accessibility,
            default_role: role,
            default_label: if item.kind == PopupMenuItemKind::Separator {
                ""
            } else {
                &item.label
            },
        },
        AccessibilityNodeGeometry {
            position: Point::new(clipped_left, clipped_top),
            dimensions: super::generic_window::WindowDimensions::new(
                clipped_right - clipped_left,
                clipped_bottom - clipped_top,
            ),
        },
        accessibility_state(
            enabled && item.kind != PopupMenuItemKind::Separator,
            item.kind != PopupMenuItemKind::Separator,
            visual,
        )
        .with_checked(item.checked),
    ));
    let submenu_open = item.kind == PopupMenuItemKind::Submenu
        && (active_item == Some(item.id.as_str())
            || visual.hovered.as_deref() == Some(item.id.as_str())
            || active_item.is_some_and(|id| menu_item_contains(item, id))
            || visual
                .hovered
                .as_deref()
                .is_some_and(|id| menu_item_contains(item, id)));
    if submenu_open {
        for (index, child) in item.children.iter().enumerate() {
            append_menu_accessibility(
                child,
                &item.id,
                active_item,
                visual,
                x,
                y + index as f64 * height,
                width,
                height,
                depth + 1,
                enabled,
                clip_position,
                clip_dimensions,
                nodes,
            );
        }
    }
}

struct AccessibilityNodeIdentity<'a> {
    id: &'a str,
    parent_id: Option<&'a str>,
    metadata: &'a super::generic_window::AccessibilityMetadata,
    default_role: &'a str,
    default_label: &'a str,
}

struct AccessibilityNodeGeometry {
    position: Point,
    dimensions: super::generic_window::WindowDimensions,
}

struct AccessibilityNodeState<'a> {
    enabled: bool,
    focusable: bool,
    visual: &'a GuiVisualState,
    selected: Option<bool>,
    value: Option<String>,
    checked: Option<bool>,
}

impl AccessibilityNodeState<'_> {
    fn with_selected(mut self, selected: Option<bool>) -> Self {
        self.selected = selected;
        self
    }

    fn with_value(mut self, value: Option<String>) -> Self {
        self.value = value;
        self
    }

    fn with_checked(mut self, checked: Option<bool>) -> Self {
        self.checked = checked;
        self
    }
}

fn accessibility_state(
    enabled: bool,
    focusable: bool,
    visual: &GuiVisualState,
) -> AccessibilityNodeState<'_> {
    AccessibilityNodeState {
        enabled,
        focusable,
        visual,
        selected: None,
        value: None,
        checked: None,
    }
}

fn accessibility_node(
    identity: AccessibilityNodeIdentity<'_>,
    geometry: AccessibilityNodeGeometry,
    state: AccessibilityNodeState<'_>,
) -> GuiAccessibilityNode {
    let AccessibilityNodeIdentity {
        id,
        parent_id,
        metadata,
        default_role,
        default_label,
    } = identity;
    let AccessibilityNodeGeometry {
        position,
        dimensions,
    } = geometry;
    let AccessibilityNodeState {
        enabled,
        focusable,
        visual,
        selected,
        value,
        checked,
    } = state;
    GuiAccessibilityNode {
        id: id.to_owned(),
        parent_id: parent_id.map(str::to_owned),
        role: metadata
            .role
            .as_deref()
            .filter(|role| !role.is_empty())
            .unwrap_or(default_role)
            .to_owned(),
        label: metadata
            .label
            .as_deref()
            .filter(|label| !label.is_empty())
            .unwrap_or(default_label)
            .to_owned(),
        description: metadata.description.clone(),
        position,
        dimensions,
        enabled,
        focusable,
        focused: visual.focused.as_deref() == Some(id),
        selected,
        value,
        checked,
    }
}

fn header_role_accessibility_label(role: WindowHeaderButton) -> &'static str {
    match role {
        WindowHeaderButton::Minimize => "Minimize",
        WindowHeaderButton::Maximize => "Maximize",
        WindowHeaderButton::Close => "Close",
        WindowHeaderButton::Settings => "Settings",
    }
}

fn menu_accessibility_depth(items: &[super::generic_window::PopupMenuItem]) -> usize {
    let mut pending = items.iter().map(|item| (item, 1usize)).collect::<Vec<_>>();
    let mut max_depth = 0;
    while let Some((item, depth)) = pending.pop() {
        if item.kind == PopupMenuItemKind::Submenu {
            max_depth = max_depth.max(depth.min(super::generic_window::MAX_POPUP_MENU_DEPTH));
            pending.extend(item.children.iter().map(|child| (child, depth + 1)));
        }
    }
    max_depth
}

fn find_element_behavior<'a>(
    elements: &'a [WindowElement<String>],
    id: &str,
) -> Option<&'a ElementBehavior> {
    for element in elements {
        if element.id() == id {
            return Some(element.behavior());
        }
        match element {
            WindowElement::Table(table) => {
                if let Some(row) = table.rows.iter().find(|row| row.id == id) {
                    return Some(&row.behavior);
                }
                if let Some(column) = table.columns.iter().find(|column| column.id == id) {
                    return Some(&column.behavior);
                }
            }
            WindowElement::PopupMenu(menu) => {
                if let Some(item) = find_menu_item(&menu.items, id) {
                    return Some(&item.behavior);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_menu_item<'a>(items: &'a [PopupMenuItem], id: &str) -> Option<&'a PopupMenuItem> {
    let mut pending = items.iter().rev().collect::<Vec<_>>();
    while let Some(item) = pending.pop() {
        if item.id == id {
            return Some(item);
        }
        pending.extend(item.children.iter().rev());
    }
    None
}

fn menu_depth(items: &[PopupMenuItem]) -> usize {
    let mut pending = items.iter().map(|item| (item, 1usize)).collect::<Vec<_>>();
    let mut max_depth = 0;
    while let Some((item, depth)) = pending.pop() {
        if item.kind == PopupMenuItemKind::Submenu {
            max_depth = max_depth.max(depth.min(super::generic_window::MAX_POPUP_MENU_DEPTH));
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

fn collect_interactive_menu_ids(items: &[PopupMenuItem], output: &mut Vec<String>) {
    let mut pending = items
        .iter()
        .rev()
        .map(|item| (item, true, 0usize))
        .collect::<Vec<_>>();
    while let Some((item, parent_enabled, depth)) = pending.pop() {
        if depth >= super::generic_window::MAX_POPUP_MENU_DEPTH {
            continue;
        }
        let enabled = parent_enabled
            && item.enabled
            && item.behavior.is_enabled(parent_enabled)
            && item.behavior.is_visible(true);
        if enabled && item.kind != PopupMenuItemKind::Separator {
            output.push(item.id.clone());
            if item.kind == PopupMenuItemKind::Submenu {
                pending.extend(
                    item.children
                        .iter()
                        .rev()
                        .map(|child| (child, enabled, depth + 1)),
                );
            }
        }
    }
}

fn find_button<'a>(window: &'a GuiWindow, id: &str) -> Option<&'a Button> {
    if let Some(header) = &window.header {
        if let Some(button) = header.controls.iter().find(|button| button.id == id) {
            return Some(button);
        }
    }
    window
        .sections
        .iter()
        .flat_map(|section| &section.elements)
        .chain(window.footer.iter().flat_map(|footer| &footer.elements))
        .find_map(|element| match element {
            WindowElement::Button(button) if button.id == id => Some(button),
            WindowElement::Table(table) => table
                .columns
                .iter()
                .flat_map(|column| &column.buttons)
                .find(|button| button.id == id),
            _ => None,
        })
}

fn find_button_mut<'a>(window: &'a mut GuiWindow, id: &str) -> Option<&'a mut Button> {
    if let Some(header) = &mut window.header {
        if let Some(button) = header.controls.iter_mut().find(|button| button.id == id) {
            return Some(button);
        }
    }
    for element in window
        .sections
        .iter_mut()
        .flat_map(|section| &mut section.elements)
        .chain(
            window
                .footer
                .iter_mut()
                .flat_map(|footer| &mut footer.elements),
        )
    {
        match element {
            WindowElement::Button(button) if button.id == id => return Some(button),
            WindowElement::Table(table) => {
                if let Some(button) = table
                    .columns
                    .iter_mut()
                    .flat_map(|column| &mut column.buttons)
                    .find(|button| button.id == id)
                {
                    return Some(button);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_text_field<'a>(window: &'a GuiWindow, id: &str) -> Option<&'a TextField> {
    window
        .sections
        .iter()
        .flat_map(|section| &section.elements)
        .chain(window.footer.iter().flat_map(|footer| &footer.elements))
        .find_map(|element| match element {
            WindowElement::TextField(field) if field.id == id => Some(field.as_ref()),
            _ => None,
        })
}

fn find_text_field_mut<'a>(window: &'a mut GuiWindow, id: &str) -> Option<&'a mut TextField> {
    window
        .sections
        .iter_mut()
        .flat_map(|section| &mut section.elements)
        .chain(
            window
                .footer
                .iter_mut()
                .flat_map(|footer| &mut footer.elements),
        )
        .find_map(|element| match element {
            WindowElement::TextField(field) if field.id == id => Some(field.as_mut()),
            _ => None,
        })
}

fn find_table<'a>(window: &'a GuiWindow, id: &str) -> Option<&'a Table<String>> {
    window
        .sections
        .iter()
        .flat_map(|section| &section.elements)
        .chain(window.footer.iter().flat_map(|footer| &footer.elements))
        .find_map(|element| match element {
            WindowElement::Table(table) if table.id == id => Some(table.as_ref()),
            _ => None,
        })
}

fn find_table_mut<'a>(window: &'a mut GuiWindow, id: &str) -> Option<&'a mut Table<String>> {
    window
        .sections
        .iter_mut()
        .flat_map(|section| &mut section.elements)
        .chain(
            window
                .footer
                .iter_mut()
                .flat_map(|footer| &mut footer.elements),
        )
        .find_map(|element| match element {
            WindowElement::Table(table) if table.id == id => Some(table.as_mut()),
            _ => None,
        })
}

fn find_popup_menu<'a>(window: &'a GuiWindow, id: &str) -> Option<&'a PopupMenu> {
    window
        .sections
        .iter()
        .flat_map(|section| &section.elements)
        .chain(window.footer.iter().flat_map(|footer| &footer.elements))
        .find_map(|element| match element {
            WindowElement::PopupMenu(menu) if menu.id == id => Some(menu),
            _ => None,
        })
}

fn find_popup_menu_mut<'a>(window: &'a mut GuiWindow, id: &str) -> Option<&'a mut PopupMenu> {
    window
        .sections
        .iter_mut()
        .flat_map(|section| &mut section.elements)
        .chain(
            window
                .footer
                .iter_mut()
                .flat_map(|footer| &mut footer.elements),
        )
        .find_map(|element| match element {
            WindowElement::PopupMenu(menu) if menu.id == id => Some(menu),
            _ => None,
        })
}

fn popup_menus_mut(window: &mut GuiWindow) -> Vec<&mut PopupMenu> {
    window
        .sections
        .iter_mut()
        .flat_map(|section| &mut section.elements)
        .chain(
            window
                .footer
                .iter_mut()
                .flat_map(|footer| &mut footer.elements),
        )
        .filter_map(|element| match element {
            WindowElement::PopupMenu(menu) => Some(menu),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{select_table_row, GuiAccessibilityAction, GuiOperation, GuiWindowRuntime};
    use crate::geometry::Point;
    use crate::gui::generic_window::{
        Button, ButtonClickBehavior, PopupMenu, PopupMenuItem, SelectionOperation, Table,
        TableColumn, TableLength, TableRow, TableSelectionMode, TextField, WindowDimensions,
        WindowElement, WindowSection,
    };
    use crate::gui::render::GuiWindow;
    use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym};
    use smithay_client_toolkit::seat::pointer::{BTN_LEFT, BTN_MIDDLE};

    fn runtime() -> GuiWindowRuntime {
        let mut window = GuiWindow::new(Point::new(0.0, 0.0), WindowDimensions::new(100.0, 80.0));
        window.id = Some("test-window".to_owned());
        let mut section = WindowSection::new(
            "section",
            Point::new(0.0, 0.0),
            WindowDimensions::new(100.0, 80.0),
        );
        let mut button = Button::new(
            "save",
            Point::new(10.0, 10.0),
            WindowDimensions::new(40.0, 20.0),
        );
        button.clickable = Some(ButtonClickBehavior::Toggle);
        button.behavior.focusable = true;
        section.elements.push(WindowElement::Button(button));
        section
            .elements
            .push(WindowElement::TextField(Box::new(TextField::new(
                "name",
                Point::new(10.0, 40.0),
                WindowDimensions::new(60.0, 20.0),
            ))));
        window.sections.push(section);
        GuiWindowRuntime::new(window).expect("test model valid")
    }

    #[test]
    fn left_click_emits_activation_action_for_clickable_button() {
        let mut runtime = runtime();
        runtime.pointer_press(BTN_LEFT, Point::new(15.0, 15.0));
        runtime.pointer_release(BTN_LEFT, Point::new(15.0, 15.0));
        assert!(runtime
            .take_actions()
            .iter()
            .any(|action| action.element_id == "save"
                && action.operation == Some(GuiOperation::Activate)));
    }

    #[test]
    fn higher_z_sibling_is_the_pointer_target() {
        let mut runtime = runtime();
        let mut front = Button::new(
            "front",
            Point::new(10.0, 10.0),
            WindowDimensions::new(40.0, 20.0),
        );
        front.behavior.layout.z_index = 10;
        let back = Button::new(
            "back",
            Point::new(10.0, 10.0),
            WindowDimensions::new(40.0, 20.0),
        );
        runtime.model.sections[0].elements =
            vec![WindowElement::Button(front), WindowElement::Button(back)];

        let target = runtime.hit_test(Point::new(15.0, 15.0)).unwrap();

        assert_eq!(target.id, "front");
    }

    #[test]
    fn accessibility_snapshot_and_actions_use_stable_ids_and_existing_events() {
        let mut runtime = runtime();
        let button = runtime.model.sections[0]
            .elements
            .iter_mut()
            .find_map(|element| match element {
                WindowElement::Button(button) => Some(button),
                _ => None,
            })
            .unwrap();
        button.label = "Save changes".to_owned();

        let nodes = runtime.accessibility_snapshot().unwrap();
        let button_node = nodes.iter().find(|node| node.id == "save").unwrap();
        assert_eq!(button_node.label, "Save changes");
        assert_eq!(button_node.role, "button");
        assert_eq!(button_node.parent_id.as_deref(), Some("section"));
        assert_eq!(button_node.position, Point::new(10.0, 10.0));
        assert!(button_node.enabled && button_node.focusable);

        assert!(runtime
            .perform_accessibility_action("save", GuiAccessibilityAction::Focus)
            .unwrap());
        assert_eq!(runtime.visual.focused.as_deref(), Some("save"));
        assert!(runtime
            .perform_accessibility_action("save", GuiAccessibilityAction::Activate)
            .unwrap());
        assert!(runtime.take_actions().iter().any(|action| {
            action.element_id == "save"
                && action.event == super::InteractionEvent::Click
                && action.operation == Some(GuiOperation::Activate)
        }));
        assert!(!runtime
            .perform_accessibility_action("unknown", GuiAccessibilityAction::Activate)
            .unwrap());
    }

    #[test]
    fn keyboard_focus_uses_explicit_positive_tab_order() {
        let mut runtime = runtime();
        let save = runtime.model.sections[0]
            .elements
            .iter_mut()
            .find_map(|element| match element {
                WindowElement::Button(button) => Some(button),
                _ => None,
            })
            .unwrap();
        save.behavior.tab_index = Some(3);
        let name = runtime.model.sections[0]
            .elements
            .iter_mut()
            .find_map(|element| match element {
                WindowElement::TextField(field) => Some(field),
                _ => None,
            })
            .unwrap();
        name.behavior.tab_index = Some(1);

        assert!(runtime.focus_next());
        assert_eq!(runtime.visual.focused.as_deref(), Some("name"));
        assert!(runtime.focus_next());
        assert_eq!(runtime.visual.focused.as_deref(), Some("save"));
    }

    #[test]
    fn unsupported_mouse_button_does_not_focus_or_press_a_component() {
        let mut runtime = runtime();

        assert!(!runtime.pointer_press(BTN_MIDDLE, Point::new(15.0, 15.0)));

        assert_eq!(runtime.visual.focused, None);
        assert_eq!(runtime.visual.pressed, None);
        assert!(runtime.take_actions().is_empty());
    }

    #[test]
    fn hidden_table_columns_do_not_shift_rendered_row_hit_testing() {
        let mut runtime = runtime();
        let mut table = Table::new(
            "processes",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 80.0), None, false),
        );
        table.header_visible = true;
        let mut hidden = TableColumn::new("hidden", "Hidden", 50.0, 40.0);
        hidden.visible = false;
        table.columns.push(hidden);
        table
            .columns
            .push(TableColumn::new("name", "Name", 50.0, 10.0));
        let mut row = TableRow::new("row", 100.0, 20.0);
        row.cells
            .extend(["unused".to_owned(), "visible".to_owned()]);
        table.rows.push(row);
        runtime.model.sections[0].elements = vec![WindowElement::Table(Box::new(table))];

        let target = runtime.hit_test(Point::new(5.0, 15.0)).unwrap();

        assert_eq!(target.id, "row");
    }

    #[test]
    fn narrow_table_row_does_not_receive_clicks_outside_its_rendered_width() {
        let mut runtime = runtime();
        let mut table = Table::new(
            "processes",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 80.0), None, false),
        );
        table
            .columns
            .push(TableColumn::new("name", "Name", 100.0, 0.0));
        let mut row = TableRow::new("narrow-row", 30.0, 20.0);
        row.cells.push("visible row".to_owned());
        table.rows.push(row);
        runtime.model.sections[0].elements = vec![WindowElement::Table(Box::new(table))];

        let target = runtime.hit_test(Point::new(50.0, 5.0)).unwrap();

        assert_eq!(target.id, "processes");
    }

    #[test]
    fn disabled_section_does_not_leave_its_button_interactive() {
        let mut runtime = runtime();
        runtime.model.sections[0].behavior.enabled = Some(false);

        let target = runtime.hit_test(Point::new(15.0, 15.0)).unwrap();

        assert_ne!(target.id, "save");
        assert!(!runtime.focusable_ids().iter().any(|id| id == "save"));
    }

    #[test]
    fn disabled_table_column_does_not_receive_header_input() {
        let mut runtime = runtime();
        let mut table = Table::new(
            "processes",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 80.0), None, false),
        );
        table.header_visible = true;
        let mut column = TableColumn::new("name", "Name", 100.0, 20.0);
        column.behavior.enabled = Some(false);
        table.columns.push(column);
        runtime.model.sections[0].elements = vec![WindowElement::Table(Box::new(table))];

        let target = runtime.hit_test(Point::new(5.0, 5.0)).unwrap();

        assert_ne!(target.id, "name");
    }

    #[test]
    fn drag_selection_uses_the_rendered_table_scroll_offset() {
        let mut table = Table::new(
            "processes",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 40.0), None, false),
        );
        table.selection_mode = TableSelectionMode::Multiple;
        table
            .columns
            .push(TableColumn::new("name", "Name", 100.0, 0.0));
        for id in ["first", "second", "third"] {
            let mut row = TableRow::new(id, 100.0, 10.0);
            row.cells.push(id.to_owned());
            table.rows.push(row);
        }
        assert!(table.begin_drag_selection(Point::new(1.0, 11.0), SelectionOperation::Replace));

        assert!(table.update_drag_selection_with_scroll(Point::new(99.0, 19.0), 10.0));

        assert_eq!(
            table
                .rows
                .iter()
                .filter(|row| row.properties.selected)
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["third"]
        );
    }

    #[test]
    fn release_requests_redraw_when_clearing_pressed_state_without_capture() {
        let mut runtime = runtime();
        runtime.visual.pressed = Some("save".to_owned());

        assert!(runtime.pointer_release(BTN_LEFT, Point::new(15.0, 15.0)));
        assert_eq!(runtime.visual.pressed, None);
    }

    #[test]
    fn keyboard_text_input_updates_focused_field_and_emits_value_change() {
        let mut runtime = runtime();
        runtime.set_focus(Some("name".to_owned()));
        let event = KeyEvent {
            time: 1,
            raw_code: 30,
            keysym: Keysym::A,
            utf8: Some("я".to_owned()),
        };
        assert!(runtime.key_event(&event));
        assert_eq!(
            runtime
                .find_text_field("name")
                .map(|field| field.value.as_str()),
            Some("я")
        );
        assert!(runtime
            .take_actions()
            .iter()
            .any(|action| action.event == super::InteractionEvent::ValueChanged));
    }

    #[test]
    fn read_only_text_field_ignores_keyboard_edits() {
        let mut runtime = runtime();
        runtime.model.sections[0]
            .elements
            .iter_mut()
            .find_map(|element| match element {
                WindowElement::TextField(field) => Some(field),
                _ => None,
            })
            .expect("test field")
            .read_only = true;
        runtime.set_focus(Some("name".to_owned()));
        let event = KeyEvent {
            time: 1,
            raw_code: 30,
            keysym: Keysym::A,
            utf8: Some("я".to_owned()),
        };
        assert!(runtime.key_event(&event));
        assert_eq!(
            runtime
                .find_text_field("name")
                .map(|field| field.value.as_str()),
            Some("")
        );
    }

    #[test]
    fn pointer_drag_selects_text_field_range() {
        let mut runtime = runtime();
        let field = runtime.model.sections[0]
            .elements
            .iter_mut()
            .find_map(|element| match element {
                WindowElement::TextField(field) => Some(field),
                _ => None,
            })
            .expect("test field");
        field.value = "select this text".to_owned();

        runtime.pointer_press(BTN_LEFT, Point::new(16.0, 45.0));
        assert!(runtime.update_capture(Point::new(42.0, 45.0)));
        let selection = runtime
            .find_text_field("name")
            .and_then(|field| field.selection)
            .expect("drag produces a text selection");
        assert!(selection.focus > selection.anchor);
    }

    #[test]
    fn single_selection_clears_previous_row() {
        let mut table = Table::new(
            "records",
            Point::new(0.0, 0.0),
            TableLength::new(WindowDimensions::new(100.0, 50.0), None, false),
        );
        table.selection_mode = TableSelectionMode::Single;
        let mut first = TableRow::<String>::new("first", 100.0, 20.0);
        first.properties.selected = true;
        table.rows.push(first);
        table.rows.push(TableRow::new("second", 100.0, 20.0));

        select_table_row(&mut table, "second");

        assert!(!table.rows[0].properties.selected);
        assert!(table.rows[1].properties.selected);
    }

    #[test]
    fn pointer_surface_coordinates_hit_test_parent_relative_model() {
        let runtime = runtime();
        let target = runtime
            .hit_test(Point::new(15.0, 15.0))
            .expect("button hit");
        assert_eq!(target.id, "save");
    }

    #[test]
    fn pointer_hit_testing_reaches_nested_popup_menu_items() {
        let mut runtime = runtime();
        let mut menu = PopupMenu::new(
            "menu",
            Point::new(10.0, 10.0),
            WindowDimensions::new(70.0, 40.0),
        );
        menu.items.push(PopupMenuItem::submenu(
            "more",
            "More",
            vec![PopupMenuItem::action("open", "Open", "open")],
        ));
        runtime.model.sections[0]
            .elements
            .push(WindowElement::PopupMenu(menu));
        runtime.visual.hovered = Some("more".to_owned());

        let target = runtime
            .hit_test(Point::new(85.0, 15.0))
            .expect("submenu panel hit");

        assert_eq!(target.id, "open");
    }
}
