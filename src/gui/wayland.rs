//! Wayland-surface bindings for generic GUI windows.
//!
//! The registry retains a proxy to each registered surface and an input runtime;
//! the registering application remains responsible for creating, mapping,
//! resizing, rendering, committing, and destroying each `WlSurface`.

use std::collections::HashMap;

use smithay_client_toolkit::seat::{keyboard::KeyEvent, pointer::PointerEvent};
use wayland_client::{Proxy, backend::ObjectId, protocol::wl_surface::WlSurface};
use wgpu_api::DrawCommand;

use super::{
    generic_window::GuiValidationError,
    render::{GuiTheme, GuiWindow, build_draw_commands},
    runtime::{GuiAccessibilityAction, GuiAccessibilityNode, GuiAction, GuiWindowRuntime},
};

/// Associates application-owned Wayland surfaces with generic GUI models.
///
/// The registry retains each registered surface proxy and its runtime until
/// [`Self::unregister`] is called or the registry is dropped. Hosts should
/// unregister a surface as part of its destruction lifecycle so stale models do
/// not continue claiming input events for that Wayland object.
#[derive(Default)]
pub struct GuiSurfaceRegistry {
    surfaces: HashMap<ObjectId, (WlSurface, GuiWindowRuntime)>,
    keyboard_focus: Option<ObjectId>,
}

impl GuiSurfaceRegistry {
    /// Associates `model` with an existing application-owned Wayland surface.
    ///
    /// Re-registering the same surface replaces its old runtime and returns its
    /// queued actions. The registry does not create, map, or destroy the surface.
    /// The caller retains responsibility for unregistering the surface when its
    /// Wayland lifecycle ends.
    ///
    /// # Errors
    /// Returns path-qualified model validation errors; no registration is changed
    /// when the supplied model is invalid.
    pub fn register(
        &mut self,
        surface: WlSurface,
        model: GuiWindow,
    ) -> Result<Option<Vec<GuiAction>>, Vec<GuiValidationError>> {
        let runtime = GuiWindowRuntime::new(model)?;
        let id = surface.id();
        let replaced = self
            .surfaces
            .insert(id, (surface, runtime))
            .map(|(_, mut runtime)| runtime.take_actions());
        Ok(replaced)
    }

    /// Removes a registered model without destroying its Wayland surface.
    pub fn unregister(&mut self, surface: &WlSurface) -> Option<Vec<GuiAction>> {
        let id = surface.id();
        if self.keyboard_focus.as_ref() == Some(&id) {
            self.keyboard_focus = None;
        }
        self.surfaces
            .remove(&id)
            .map(|(_, mut runtime)| runtime.take_actions())
    }

    /// Returns whether an app-owned surface has a registered GUI model.
    pub fn contains_surface(&self, surface: &WlSurface) -> bool {
        self.surfaces.contains_key(&surface.id())
    }

    /// Routes each event for a registered surface and returns `(handled, redraw)`.
    ///
    /// `handled` is true if any event belongs to a registered surface, even when
    /// that event did not change runtime state. `redraw` is true only when at least
    /// one runtime reports changed model or visual state. Registered-surface
    /// events should not also be sent to unrelated surface handlers.
    pub fn pointer_events(&mut self, events: &[PointerEvent]) -> (bool, bool) {
        let mut handled = false;
        let mut redraw = false;
        for event in events {
            if let Some((_, runtime)) = self.surfaces.get_mut(&event.surface.id()) {
                handled = true;
                redraw |= runtime.pointer_frame(std::slice::from_ref(event));
            }
        }
        (handled, redraw)
    }

    /// Routes keyboard focus notifications and tracks the surface receiving keys.
    ///
    /// Returns true when the notification belongs to a registered surface and was
    /// consumed, including focus entry where no component state changes.
    pub fn keyboard_focus(&mut self, surface: &WlSurface, focused: bool) -> bool {
        let id = surface.id();
        if focused {
            if !self.surfaces.contains_key(&id) {
                return false;
            }
            if let Some(previous_id) = self.keyboard_focus.replace(id.clone()) {
                if previous_id != id {
                    if let Some((_, previous_runtime)) = self.surfaces.get_mut(&previous_id) {
                        previous_runtime.keyboard_focus(false);
                    }
                }
            }
            if let Some((_, runtime)) = self.surfaces.get_mut(&id) {
                runtime.keyboard_focus(true);
            }
            true
        } else if self.keyboard_focus.as_ref() == Some(&id) {
            self.keyboard_focus = None;
            if let Some((_, runtime)) = self.surfaces.get_mut(&id) {
                runtime.keyboard_focus(false);
            }
            true
        } else {
            false
        }
    }

    /// Routes a key press or compositor repeat to the currently focused GUI surface.
    ///
    /// Returns true when a focused registered surface receives the event. The
    /// runtime may enqueue an action without requesting a redraw.
    pub fn key_event(&mut self, event: &KeyEvent) -> bool {
        let Some((_, runtime)) = self
            .keyboard_focus
            .as_ref()
            .and_then(|id| self.surfaces.get_mut(id))
        else {
            return false;
        };
        runtime.key_event(event);
        true
    }

    /// Routes a key release to a focused GUI surface.
    ///
    /// Returns true when a focused registered surface receives the event.
    pub fn key_release(&mut self, event: &KeyEvent) -> bool {
        let Some((_, runtime)) = self
            .keyboard_focus
            .as_ref()
            .and_then(|id| self.surfaces.get_mut(id))
        else {
            return false;
        };
        runtime.key_release(event);
        true
    }

    /// Drains the host actions queued for a surface.
    pub fn take_actions(&mut self, surface: &WlSurface) -> Option<Vec<GuiAction>> {
        self.surfaces
            .get_mut(&surface.id())
            .map(|(_, runtime)| runtime.take_actions())
    }

    /// Returns an accessibility snapshot for a registered surface.
    ///
    /// `None` means the surface is not registered; the inner result contains
    /// path-qualified errors if its public model was made invalid after registration.
    pub fn accessibility_snapshot(
        &self,
        surface: &WlSurface,
    ) -> Option<Result<Vec<GuiAccessibilityNode>, Vec<GuiValidationError>>> {
        self.surfaces
            .get(&surface.id())
            .map(|(_, runtime)| runtime.accessibility_snapshot())
    }

    /// Routes an accessibility request to a registered surface's GUI runtime.
    ///
    /// Accepted activation requests enqueue ordinary [`GuiAction`] values; the
    /// host remains responsible for draining and executing those actions.
    /// `None` means the surface is unregistered, while the inner `false` means
    /// the request was not applicable to the target node.
    pub fn perform_accessibility_action(
        &mut self,
        surface: &WlSurface,
        id: &str,
        action: GuiAccessibilityAction,
    ) -> Option<Result<bool, Vec<GuiValidationError>>> {
        self.surfaces
            .get_mut(&surface.id())
            .map(|(_, runtime)| runtime.perform_accessibility_action(id, action))
    }

    /// Returns renderer commands for a registered surface, if one exists.
    ///
    /// # Coordinate Space
    /// Returned draw-command geometry remains in logical pixels; pass the Wayland
    /// output scale to `Renderer::render_to_dmabuf_scaled` when presenting it.
    pub fn draw_commands(
        &self,
        surface: &WlSurface,
        theme: &GuiTheme,
        resolve_texture: impl FnMut(&str) -> Option<wgpu_api::TextureId>,
    ) -> Result<Option<Vec<DrawCommand>>, Vec<GuiValidationError>> {
        self.surfaces
            .get(&surface.id())
            .map(|(_, runtime)| {
                build_draw_commands(&runtime.model, &runtime.visual, theme, resolve_texture)
            })
            .transpose()
    }

    /// Returns an immutable runtime for host-side inspection or model updates.
    pub fn runtime(&self, surface: &WlSurface) -> Option<&GuiWindowRuntime> {
        self.surfaces.get(&surface.id()).map(|(_, runtime)| runtime)
    }

    /// Returns a mutable runtime for host-side model updates.
    pub fn runtime_mut(&mut self, surface: &WlSurface) -> Option<&mut GuiWindowRuntime> {
        self.surfaces
            .get_mut(&surface.id())
            .map(|(_, runtime)| runtime)
    }
}

#[cfg(test)]
mod tests {
    use super::GuiSurfaceRegistry;

    #[test]
    fn empty_registry_does_not_claim_keyboard_events() {
        let registry = GuiSurfaceRegistry::default();
        assert!(registry.surfaces.is_empty());
        assert!(registry.keyboard_focus.is_none());
    }
}
