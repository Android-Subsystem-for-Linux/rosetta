//! Seat extension protocol handlers and host bridges: `zwp_pointer_constraints_v1` (pointer lock),
//! `zwp_idle_inhibit_manager_v1` (`KEEP_SCREEN_ON`), and `zwp_text_input_manager_v3` (Android IME).

use smithay::backend::input::InputTime;
use smithay::input::pointer::{MotionEvent, PointerHandle};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::pointer_constraints::{
    ConstraintRemove, PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use smithay::wayland::text_input::{TextInputActivation, TextInputSeat};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};
use wayland_server::{Resource, protocol::wl_surface::WlSurface};

use super::layout::surface_origin;
use super::state::CompositorState;
use super::surface_state::{IRect, surface_is_mapped};

pub fn handle_ime_commit(
    state: &mut CompositorState,
    preedit_text: String,
    commit_text: String,
    clear_preedit: bool,
    delete_before: i32,
    delete_after: i32,
) {
    let text_input = state.seat.seat.text_input().clone();
    let mut sent = false;
    text_input.with_active_text_input(|ti, _surface| {
        if delete_before > 0 || delete_after > 0 {
            ti.delete_surrounding_text(delete_before.max(0) as u32, delete_after.max(0) as u32);
        }
        if clear_preedit || preedit_text.is_empty() {
            ti.preedit_string(None, 0, 0);
        } else {
            let len = preedit_text.len().min(i32::MAX as usize) as i32;
            ti.preedit_string(Some(preedit_text.clone()), len, len);
        }
        if !commit_text.is_empty() {
            ti.commit_string(Some(commit_text.clone()));
        }
        sent = true;
    });
    if sent {
        text_input.done(false);
    }
}

pub fn refresh_idle_inhibit(state: &mut CompositorState) {
    state.seat.idle_inhibited_surfaces.retain(|s| s.is_alive());
    let inhibited = state
        .seat
        .idle_inhibited_surfaces
        .iter()
        .any(surface_is_mapped);
    if inhibited != state.seat.last_idle_inhibited {
        state.seat.last_idle_inhibited = inhibited;
        state.events.on_idle_inhibit(inhibited);
    }
}

pub(super) fn maybe_activate_pointer_lock(
    state: &mut CompositorState,
    surface: &WlSurface,
    pointer: &PointerHandle<CompositorState>,
) {
    let mut activated = false;
    with_pointer_constraint(surface, pointer, |constraint| {
        if let Some(c) = constraint
            && matches!(&*c, PointerConstraint::Locked(_))
        {
            c.activate();
            activated = true;
        }
    });
    if activated {
        let was_locked = state.seat.active_lock_surface.is_some();
        state.seat.active_lock_surface = Some(surface.clone());
        if !was_locked {
            state.events.on_pointer_lock(true);
        }
        state.mark_scene_dirty();
    }
}

pub(super) fn sync_ime_report(state: &mut CompositorState) {
    let report = if state.seat.ime_active
        && let Some(surf) = state.seat.keyboard.current_focus()
    {
        let (ox, oy) = surface_origin(state, &surf);
        let scale = state.output.config.scale;
        let r = state.seat.ime_cursor_rect;
        (
            true,
            ((ox + r.x) as f32 * scale).round() as i32,
            ((oy + r.y) as f32 * scale).round() as i32,
            (r.width.max(1) as f32 * scale).round() as i32,
            (r.height.max(1) as f32 * scale).round() as i32,
        )
    } else {
        (false, 0, 0, 0, 0)
    };
    if report != state.seat.last_reported_ime {
        state.seat.last_reported_ime = report;
        state
            .events
            .on_ime_state(report.0, report.1, report.2, report.3, report.4);
    }
}

impl PointerConstraintsHandler for CompositorState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.is_grabbed() {
            return;
        }
        let is_locked = with_pointer_constraint(surface, pointer, |c| {
            matches!(c.as_deref(), Some(PointerConstraint::Locked(_)))
        });
        if !is_locked {
            return;
        }
        let ptr_focused = pointer.current_focus().as_ref() == Some(surface);
        let kbd_focused = self.seat.keyboard.current_focus().as_ref() == Some(surface);
        if !ptr_focused && !kbd_focused {
            return;
        }
        if !ptr_focused {
            let (ox, oy) = surface_origin(self, surface);
            pointer.motion(
                self,
                Some((surface.clone(), Point::from((f64::from(ox), f64::from(oy))))),
                &MotionEvent {
                    location: Point::from((self.seat.pointer_x, self.seat.pointer_y)),
                    serial: SERIAL_COUNTER.next_serial(),
                    time: InputTime::now(),
                },
            );
            pointer.frame(self);
        }
        maybe_activate_pointer_lock(self, surface, pointer);
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        _reason: ConstraintRemove,
    ) {
        if self
            .seat
            .active_lock_surface
            .as_ref()
            .is_some_and(|s| s.id() == surface.id())
        {
            self.seat.active_lock_surface = None;
            self.events.on_pointer_lock(false);
            self.mark_scene_dirty();
        }
    }
}

impl IdleInhibitHandler for CompositorState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.seat.idle_inhibited_surfaces.push(surface);
        refresh_idle_inhibit(self);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(pos) = self
            .seat
            .idle_inhibited_surfaces
            .iter()
            .position(|s| s.id() == surface.id())
        {
            self.seat.idle_inhibited_surfaces.swap_remove(pos);
        }
        refresh_idle_inhibit(self);
    }
}

impl TextInputActivation for CompositorState {
    fn activated(&mut self, _content_type: Option<(ContentHint, ContentPurpose)>) {
        self.seat.ime_active = true;
        sync_ime_report(self);
    }

    fn deactivated(&mut self) {
        self.seat.ime_active = false;
        self.seat.ime_cursor_rect = IRect::default();
        sync_ime_report(self);
    }

    fn cursor_rectangle_changed(&mut self, rect: Rectangle<i32, Logical>) {
        self.seat.ime_cursor_rect = IRect {
            x: rect.loc.x,
            y: rect.loc.y,
            width: rect.size.w,
            height: rect.size.h,
        };
        sync_ime_report(self);
    }
}
