//! Interactive window move and resize grab orchestration (`xdg_toplevel.move`,
//! `xdg_toplevel.resize`, `Alt+drag`, SSD titlebar/border drags, and single-finger touch drags).
//! Smithay `PointerGrab` / `TouchGrab` trait implementations live in `grab_handlers.rs`.

use smithay::backend::input::{InputTime, TouchSlot};
use smithay::input::pointer::{Focus, GrabStartData as PointerGrabStartData};
use smithay::input::touch::GrabStartData as TouchGrabStartData;
use smithay::utils::{Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use super::grab_handlers::{
    MovePointerGrab, MoveTouchGrab, ResizePointerGrab, ResizeTouchGrab, pointer_grab_toplevel,
    touch_grab_toplevel,
};
use super::layout::{clamp_floating_pos, toplevel_geometry_rect, usable_rect};
use super::shell::{self, ToplevelId};
use super::state::CompositorState;
use super::surface_state::IRect;
use super::wm::{
    DEFAULT_MIN_WINDOW_H, DEFAULT_MIN_WINDOW_W, ResizeAnchor, WindowMode, send_toplevel_configure,
    toplevel_titlebar_height,
};

pub const EDGE_TOP: u32 = 1;
pub const EDGE_BOTTOM: u32 = 2;
pub const EDGE_LEFT: u32 = 4;
pub const EDGE_RIGHT: u32 = 8;

const UNMAXIMIZE_DRAG_THRESHOLD: f64 = 4.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct MoveGrabData {
    pub(super) toplevel_id: ToplevelId,
    start_pointer: (f64, f64),
    start_pos: (i32, i32),
    pending_unmaximize: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ResizeGrabData {
    pub(super) toplevel_id: ToplevelId,
    edges: u32,
    start_pointer: (f64, f64),
    start_rect: IRect,
    last_sent_size: (i32, i32),
}

pub fn is_wm_grab_active(state: &CompositorState) -> bool {
    let ptr_wm = state
        .seat
        .pointer
        .with_grab(|_, g| pointer_grab_toplevel(g).is_some())
        .unwrap_or(false);
    let touch_wm = state
        .seat
        .touch
        .with_grab(|_, g| touch_grab_toplevel(g).is_some())
        .unwrap_or(false);
    ptr_wm || touch_wm
}

pub fn start_pointer_move(
    state: &mut CompositorState,
    tid: ToplevelId,
    button: u32,
    start_x: f64,
    start_y: f64,
    serial: Serial,
) {
    let Some(move_data) = prepare_move(state, tid, start_x, start_y) else {
        return;
    };
    let pointer = state.seat.pointer.clone();
    let grab = MovePointerGrab {
        start_data: PointerGrabStartData {
            focus: None,
            button,
            location: Point::from((start_x, start_y)),
        },
        state: move_data,
    };
    pointer.set_grab(state, grab, serial, Focus::Clear);
}

pub fn start_pointer_resize(
    state: &mut CompositorState,
    tid: ToplevelId,
    button: u32,
    edges: u32,
    start_x: f64,
    start_y: f64,
    serial: Serial,
) {
    let Some(resize_data) = prepare_resize(state, tid, edges, start_x, start_y) else {
        return;
    };
    let pointer = state.seat.pointer.clone();
    let grab = ResizePointerGrab {
        start_data: PointerGrabStartData {
            focus: None,
            button,
            location: Point::from((start_x, start_y)),
        },
        state: resize_data,
    };
    pointer.set_grab(state, grab, serial, Focus::Clear);
}

pub fn start_touch_move(
    state: &mut CompositorState,
    tid: ToplevelId,
    slot: TouchSlot,
    start_x: f64,
    start_y: f64,
    serial: Serial,
) {
    let Some(move_data) = prepare_move(state, tid, start_x, start_y) else {
        return;
    };
    let touch = state.seat.touch.clone();
    let grab = MoveTouchGrab {
        start_data: TouchGrabStartData {
            focus: None,
            slot,
            location: Point::from((start_x, start_y)),
        },
        state: move_data,
    };
    touch.set_grab(state, grab, serial);
}

pub fn start_touch_resize(
    state: &mut CompositorState,
    tid: ToplevelId,
    slot: TouchSlot,
    edges: u32,
    start_x: f64,
    start_y: f64,
    serial: Serial,
) {
    let Some(resize_data) = prepare_resize(state, tid, edges, start_x, start_y) else {
        return;
    };
    let touch = state.seat.touch.clone();
    let grab = ResizeTouchGrab {
        start_data: TouchGrabStartData {
            focus: None,
            slot,
            location: Point::from((start_x, start_y)),
        },
        state: resize_data,
    };
    touch.set_grab(state, grab, serial);
}

/// Starts a client-requested `xdg_toplevel.move` if `serial` matches the active pointer/touch grab.
pub fn try_client_move(state: &mut CompositorState, tid: ToplevelId, serial: Serial) {
    let pointer = state.seat.pointer.clone();
    if pointer.has_grab(serial)
        && let Some(start) = pointer.grab_start_data()
    {
        start_pointer_move(
            state,
            tid,
            start.button,
            start.location.x,
            start.location.y,
            serial,
        );
        return;
    }
    let touch = state.seat.touch.clone();
    if touch.has_grab(serial)
        && let Some(start) = touch.grab_start_data()
    {
        start_touch_move(
            state,
            tid,
            start.slot,
            start.location.x,
            start.location.y,
            serial,
        );
    }
}

/// Starts a client-requested `xdg_toplevel.resize` if `serial` matches the active pointer/touch grab.
pub fn try_client_resize(state: &mut CompositorState, tid: ToplevelId, serial: Serial, edges: u32) {
    let pointer = state.seat.pointer.clone();
    if pointer.has_grab(serial)
        && let Some(start) = pointer.grab_start_data()
    {
        start_pointer_resize(
            state,
            tid,
            start.button,
            edges,
            start.location.x,
            start.location.y,
            serial,
        );
        return;
    }
    let touch = state.seat.touch.clone();
    if touch.has_grab(serial)
        && let Some(start) = touch.grab_start_data()
    {
        start_touch_resize(
            state,
            tid,
            start.slot,
            edges,
            start.location.x,
            start.location.y,
            serial,
        );
    }
}

/// Picks the closest corner resize edges for `Alt + Right-drag` relative to window center.
pub fn quadrant_resize_edges(state: &CompositorState, tid: ToplevelId, lx: f64, ly: f64) -> u32 {
    let r = toplevel_geometry_rect(state, tid);
    let cx = f64::from(r.x) + f64::from(r.width) * 0.5;
    let cy = f64::from(r.y) + f64::from(r.height) * 0.5;
    let h = if lx < cx { EDGE_LEFT } else { EDGE_RIGHT };
    let v = if ly < cy { EDGE_TOP } else { EDGE_BOTTOM };
    h | v
}

pub fn cancel_grab_for_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    let pointer = state.seat.pointer.clone();
    if pointer.with_grab(|_, g| pointer_grab_toplevel(g) == Some(tid)) == Some(true) {
        pointer.unset_grab(state, SERIAL_COUNTER.next_serial(), InputTime::now());
    }
    let touch = state.seat.touch.clone();
    if touch.with_grab(|_, g| touch_grab_toplevel(g) == Some(tid)) == Some(true) {
        touch.unset_grab(state);
    }
}

pub fn cancel_wm_grab(state: &mut CompositorState) {
    let pointer = state.seat.pointer.clone();
    if pointer.with_grab(|_, g| pointer_grab_toplevel(g).is_some()) == Some(true) {
        pointer.unset_grab(state, SERIAL_COUNTER.next_serial(), InputTime::now());
    }
    let touch = state.seat.touch.clone();
    if touch.with_grab(|_, g| touch_grab_toplevel(g).is_some()) == Some(true) {
        touch.unset_grab(state);
    }
}

fn prepare_move(
    state: &mut CompositorState,
    tid: ToplevelId,
    start_x: f64,
    start_y: f64,
) -> Option<MoveGrabData> {
    let mode = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|tl| tl.mapped && !tl.minimized)
        .map(|tl| tl.mode)?;
    if mode == WindowMode::Fullscreen {
        return None;
    }
    shell::focus_toplevel(state, tid);
    let rect = toplevel_geometry_rect(state, tid);
    Some(MoveGrabData {
        toplevel_id: tid,
        start_pointer: (start_x, start_y),
        start_pos: (rect.x, rect.y),
        pending_unmaximize: mode != WindowMode::Floating,
    })
}

fn prepare_resize(
    state: &mut CompositorState,
    tid: ToplevelId,
    edges: u32,
    start_x: f64,
    start_y: f64,
) -> Option<ResizeGrabData> {
    let edges = edges & (EDGE_TOP | EDGE_BOTTOM | EDGE_LEFT | EDGE_RIGHT);
    if edges == 0 {
        return None;
    }
    let mode = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|tl| tl.mapped && !tl.minimized)
        .map(|tl| tl.mode)?;
    if mode == WindowMode::Fullscreen {
        return None;
    }
    shell::focus_toplevel(state, tid);
    let start_rect = toplevel_geometry_rect(state, tid);
    if mode != WindowMode::Floating
        && let Some(tl) = state.shell.toplevels.get_mut(&tid)
    {
        tl.pos = (start_rect.x, start_rect.y);
        tl.mode = WindowMode::Floating;
    }
    let anchor = resize_anchor_for_edges(edges, start_rect);
    send_toplevel_configure(
        state,
        tid,
        true,
        Some((start_rect.width, start_rect.height)),
        true,
        anchor,
    );
    Some(ResizeGrabData {
        toplevel_id: tid,
        edges,
        start_pointer: (start_x, start_y),
        start_rect,
        last_sent_size: (start_rect.width, start_rect.height),
    })
}

pub(super) fn finish_resize_grab(state: &mut CompositorState, tid: ToplevelId) {
    if let Some(activated) = state.shell.toplevels.get(&tid).map(|t| t.activated) {
        send_toplevel_configure(state, tid, activated, None, false, None);
    }
    state.mark_scene_dirty();
}

pub(super) fn apply_move_motion(
    state: &mut CompositorState,
    mg: &mut MoveGrabData,
    lx: f64,
    ly: f64,
) {
    let dx = lx - mg.start_pointer.0;
    let dy = ly - mg.start_pointer.1;
    if mg.pending_unmaximize {
        if dx.hypot(dy) < UNMAXIMIZE_DRAG_THRESHOLD {
            return;
        }
        let cur_rect = toplevel_geometry_rect(state, mg.toplevel_id);
        let ratio = if cur_rect.width > 0 {
            ((mg.start_pointer.0 - f64::from(cur_rect.x)) / f64::from(cur_rect.width))
                .clamp(0.1, 0.9)
        } else {
            0.5
        };
        let saved = state
            .shell
            .toplevels
            .get(&mg.toplevel_id)
            .and_then(|t| t.saved_floating_rect);
        let target_w = saved.map_or((cur_rect.width * 3 / 4).max(DEFAULT_MIN_WINDOW_W), |r| {
            r.width
        });
        let target_h = saved.map_or((cur_rect.height * 3 / 4).max(DEFAULT_MIN_WINDOW_H), |r| {
            r.height
        });
        let new_x = (lx - ratio * f64::from(target_w)).round() as i32;
        let th = state
            .shell
            .toplevels
            .get(&mg.toplevel_id)
            .map_or(0, toplevel_titlebar_height);
        let new_y = (ly as i32).max(usable_rect(state).y + th);
        let clamped = clamp_floating_pos(state, (new_x, new_y), (target_w, target_h), th);
        if let Some(tl) = state.shell.toplevels.get_mut(&mg.toplevel_id) {
            tl.mode = WindowMode::Floating;
            tl.pos = clamped;
        }
        send_toplevel_configure(
            state,
            mg.toplevel_id,
            true,
            Some((target_w, target_h)),
            false,
            None,
        );
        mg.pending_unmaximize = false;
        mg.start_pointer = (lx, ly);
        mg.start_pos = clamped;
        state.mark_scene_dirty();
        return;
    }

    let Some(th) = state
        .shell
        .toplevels
        .get(&mg.toplevel_id)
        .map(toplevel_titlebar_height)
    else {
        return;
    };
    let rect = toplevel_geometry_rect(state, mg.toplevel_id);
    let raw = (
        mg.start_pos.0 + dx.round() as i32,
        mg.start_pos.1 + dy.round() as i32,
    );
    let clamped = clamp_floating_pos(state, raw, (rect.width, rect.height), th);
    if let Some(tl) = state.shell.toplevels.get_mut(&mg.toplevel_id)
        && tl.pos != clamped
    {
        tl.pos = clamped;
        state.mark_scene_dirty();
    }
}

pub(super) fn apply_resize_motion(
    state: &mut CompositorState,
    rg: &mut ResizeGrabData,
    lx: f64,
    ly: f64,
) {
    let Some((wl_surface, th)) = state.shell.toplevels.get(&rg.toplevel_id).map(|tl| {
        (
            tl.surface.wl_surface().clone(),
            toplevel_titlebar_height(tl),
        )
    }) else {
        return;
    };
    let (min_sz, max_sz) = with_states(&wl_surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceCachedState>();
        let cur = guard.current();
        (
            (cur.min_size.w, cur.min_size.h),
            (cur.max_size.w, cur.max_size.h),
        )
    });
    let dx = (lx - rg.start_pointer.0).round() as i32;
    let dy = (ly - rg.start_pointer.1).round() as i32;
    let mut new_w = rg.start_rect.width;
    let mut new_h = rg.start_rect.height;
    if (rg.edges & EDGE_RIGHT) != 0 {
        new_w += dx;
    } else if (rg.edges & EDGE_LEFT) != 0 {
        new_w -= dx;
    }
    if (rg.edges & EDGE_BOTTOM) != 0 {
        new_h += dy;
    } else if (rg.edges & EDGE_TOP) != 0 {
        new_h -= dy;
    }

    let area = usable_rect(state);
    let min_w = if min_sz.0 > 0 {
        min_sz.0
    } else {
        DEFAULT_MIN_WINDOW_W
    };
    let min_h = if min_sz.1 > 0 {
        min_sz.1
    } else {
        DEFAULT_MIN_WINDOW_H
    };
    let max_w = if max_sz.0 > 0 {
        max_sz.0.max(min_w)
    } else {
        area.width.max(min_w)
    };
    let max_h = if max_sz.1 > 0 {
        max_sz.1.max(min_h)
    } else {
        (area.height - th).max(min_h)
    };
    new_w = new_w.clamp(min_w, max_w);
    new_h = new_h.clamp(min_h, max_h);

    if (new_w, new_h) == rg.last_sent_size {
        return;
    }
    rg.last_sent_size = (new_w, new_h);
    let anchor = resize_anchor_for_edges(rg.edges, rg.start_rect);
    send_toplevel_configure(
        state,
        rg.toplevel_id,
        true,
        Some((new_w, new_h)),
        true,
        anchor,
    );
}

fn resize_anchor_for_edges(edges: u32, start: IRect) -> Option<ResizeAnchor> {
    let anchor_right = ((edges & EDGE_LEFT) != 0).then_some(start.x + start.width);
    let anchor_bottom = ((edges & EDGE_TOP) != 0).then_some(start.y + start.height);
    if anchor_right.is_some() || anchor_bottom.is_some() {
        Some(ResizeAnchor {
            anchor_right,
            anchor_bottom,
        })
    } else {
        None
    }
}
