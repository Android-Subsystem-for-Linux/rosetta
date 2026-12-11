//! Seat extension protocol handlers and host bridges: `zwp_pointer_constraints_v1` (pointer lock),
//! `zwp_idle_inhibit_manager_v1` (`KEEP_SCREEN_ON`), and `zwp_text_input_manager_v3` (Android IME).

use smithay::backend::input::InputTime;
use smithay::input::pointer::{CursorImageStatus, MotionEvent, PointerHandle};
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
use super::seat::set_keyboard_focus;
use super::shell::{ToplevelId, surface_root_toplevel};
use super::state::CompositorState;
use super::surface_state::{IRect, surface_is_mapped, surface_logical_size};

pub fn handle_ime_commit(
    state: &mut CompositorState,
    preedit_text: &str,
    commit_text: &str,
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
            ti.preedit_string(Some(preedit_text.to_string()), len, len);
        }
        if !commit_text.is_empty() {
            ti.commit_string(Some(commit_text.to_string()));
        }
        sent = true;
    });
    if sent {
        text_input.done(false);
    }
}

pub fn refresh_idle_inhibit(state: &mut CompositorState) {
    state
        .seat
        .idle_inhibited_surfaces
        .retain(Resource::is_alive);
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

fn surface_matches_keyboard_focus(state: &CompositorState, surface: &WlSurface) -> bool {
    let Some(kbd) = state.seat.keyboard.current_focus() else {
        return false;
    };
    if kbd.id() == surface.id() {
        return true;
    }
    surface_root_toplevel(state, &kbd)
        .is_some_and(|tid| surface_root_toplevel(state, surface) == Some(tid))
}

pub(super) fn deactivate_pointer_lock(state: &mut CompositorState) {
    let Some(lock_surf) = state.seat.active_lock_surface.take() else {
        return;
    };
    let pointer = state.seat.pointer.clone();
    with_pointer_constraint(&lock_surf, &pointer, |c| {
        if let Some(c) = c
            && c.is_active()
        {
            c.deactivate();
        }
    });
    state.events.on_pointer_lock(false);
    state.mark_scene_dirty();
}

pub(super) fn deactivate_pointer_constraint_on(state: &mut CompositorState, surface: &WlSurface) {
    if state
        .seat
        .active_lock_surface
        .as_ref()
        .is_some_and(|s| s.id() == surface.id())
    {
        deactivate_pointer_lock(state);
        return;
    }
    let pointer = state.seat.pointer.clone();
    with_pointer_constraint(surface, &pointer, |c| {
        if let Some(c) = c
            && c.is_active()
        {
            c.deactivate();
        }
    });
}

pub(super) fn on_focus_changed_constraints(
    state: &mut CompositorState,
    focused: Option<&WlSurface>,
) {
    if let Some(lock_surf) = state.seat.active_lock_surface.clone() {
        let still_focused = focused.is_some_and(|f| {
            f.id() == lock_surf.id()
                || surface_root_toplevel(state, f)
                    .is_some_and(|tid| surface_root_toplevel(state, &lock_surf) == Some(tid))
        });
        if !still_focused {
            deactivate_pointer_lock(state);
        }
    }
    if let Some(ptr_surf) = state.seat.pointer.current_focus() {
        let same_focus = focused.is_some_and(|f| {
            f.id() == ptr_surf.id()
                || surface_root_toplevel(state, f)
                    .is_some_and(|tid| surface_root_toplevel(state, &ptr_surf) == Some(tid))
        });
        if !same_focus {
            deactivate_pointer_constraint_on(state, &ptr_surf);
        }
    }
}

pub(super) fn maybe_activate_pointer_constraint(
    state: &mut CompositorState,
    surface: &WlSurface,
    pointer: &PointerHandle<CompositorState>,
    local_x: f64,
    local_y: f64,
) {
    if !surface_matches_keyboard_focus(state, surface) {
        return;
    }
    let pt = (local_x.floor() as i32, local_y.floor() as i32);
    let mut activated_lock = false;
    with_pointer_constraint(surface, pointer, |constraint| {
        let Some(c) = constraint else {
            return;
        };
        if c.is_active() {
            return;
        }
        if let Some(region) = c.region()
            && !region.contains(pt)
        {
            return;
        }
        c.activate();
        activated_lock = matches!(&*c, PointerConstraint::Locked(_));
    });
    if activated_lock {
        let was_locked = state.seat.active_lock_surface.is_some();
        state.seat.active_lock_surface = Some(surface.clone());
        if !was_locked {
            state.events.on_pointer_lock(true);
        }
        state.mark_scene_dirty();
    }
}

/// Clamps `(target_x, target_y)` inside the active `zwp_confined_pointer_v1` surface/region if any.
pub(super) fn clamp_pointer_to_active_confine(
    state: &CompositorState,
    target_x: f64,
    target_y: f64,
) -> (f64, f64) {
    let Some(surf) = state.seat.pointer.current_focus() else {
        return (target_x, target_y);
    };
    let active_region = with_pointer_constraint(&surf, &state.seat.pointer, |c| match c {
        Some(c) if c.is_active() && matches!(&*c, PointerConstraint::Confined(_)) => {
            Some(c.region().cloned())
        }
        _ => None,
    });
    let Some(region_opt) = active_region else {
        return (target_x, target_y);
    };
    let Some((sw, sh)) = surface_logical_size(&surf) else {
        return (target_x, target_y);
    };
    let (ox, oy) = surface_origin(state, &surf);
    let min_x = f64::from(ox);
    let min_y = f64::from(oy);
    let max_x = (f64::from(ox + sw) - 1e-3).max(min_x);
    let max_y = (f64::from(oy + sh) - 1e-3).max(min_y);
    let cx = target_x.clamp(min_x, max_x);
    let cy = target_y.clamp(min_y, max_y);
    let Some(region) = region_opt else {
        return (cx, cy);
    };
    let in_region =
        |x: f64, y: f64| region.contains(((x - min_x).floor() as i32, (y - min_y).floor() as i32));
    if in_region(cx, cy) {
        return (cx, cy);
    }
    let cur_x = state.seat.pointer_x.clamp(min_x, max_x);
    let cur_y = state.seat.pointer_y.clamp(min_y, max_y);
    if in_region(cx, cur_y) {
        (cx, cur_y)
    } else if in_region(cur_x, cy) {
        (cur_x, cy)
    } else {
        (cur_x, cur_y)
    }
}

fn clear_pointer_focus(state: &mut CompositorState) {
    let pointer = state.seat.pointer.clone();
    pointer.motion(
        state,
        None,
        &MotionEvent {
            location: Point::from((state.seat.pointer_x, state.seat.pointer_y)),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    pointer.frame(state);
}

pub fn on_surface_unmapped(state: &mut CompositorState, surface: &WlSurface) {
    deactivate_pointer_constraint_on(state, surface);
    if state
        .seat
        .pointer
        .current_focus()
        .as_ref()
        .is_some_and(|s| s.id() == surface.id())
    {
        clear_pointer_focus(state);
    }
    if matches!(&state.seat.cursor_status, CursorImageStatus::Surface(s) if s.id() == surface.id())
    {
        state.seat.cursor_status = CursorImageStatus::default_named();
    }
}

pub fn on_toplevel_minimized(state: &mut CompositorState, tid: ToplevelId) {
    if let Some(lock_surf) = state.seat.active_lock_surface.clone()
        && surface_root_toplevel(state, &lock_surf) == Some(tid)
    {
        deactivate_pointer_constraint_on(state, &lock_surf);
    }
    if let Some(ptr_surf) = state.seat.pointer.current_focus()
        && surface_root_toplevel(state, &ptr_surf) == Some(tid)
    {
        deactivate_pointer_constraint_on(state, &ptr_surf);
        clear_pointer_focus(state);
    }
}

pub fn on_surface_destroyed(state: &mut CompositorState, surface: &WlSurface) {
    on_surface_unmapped(state, surface);
    if state
        .seat
        .keyboard
        .current_focus()
        .as_ref()
        .is_some_and(|s| s.id() == surface.id())
    {
        set_keyboard_focus(state, None);
    }
    state
        .seat
        .idle_inhibited_surfaces
        .retain(|s| s.id() != surface.id());
    refresh_idle_inhibit(state);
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
        if pointer.is_grabbed() || !surface_matches_keyboard_focus(self, surface) {
            return;
        }
        let has_region = with_pointer_constraint(surface, pointer, |c| {
            c.as_ref().map(|c| c.region().is_some())
        });
        let Some(has_region) = has_region else {
            return;
        };
        let ptr_focused = pointer.current_focus().as_ref() == Some(surface);
        let (ox, oy) = surface_origin(self, surface);
        if !ptr_focused {
            if has_region {
                return;
            }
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
        maybe_activate_pointer_constraint(
            self,
            surface,
            pointer,
            self.seat.pointer_x - f64::from(ox),
            self.seat.pointer_y - f64::from(oy),
        );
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
