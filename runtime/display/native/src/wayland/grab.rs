//! Interactive window move and resize grabs (`xdg_toplevel.move`, `xdg_toplevel.resize`,
//! `Alt+drag`, SSD titlebar/border drags, and single-finger touch drags).

use super::layer_shell::usable_rect;
use super::layout::{clamp_floating_pos, toplevel_geometry_rect};
use super::pointer::{send_pointer_leave_for_drag, update_pointer_focus_and_motion};
use super::shell::{self, ToplevelId};
use super::state::CompositorState;
use super::surface::IRect;
use super::wm::{
    DEFAULT_MIN_WINDOW_H, DEFAULT_MIN_WINDOW_W, ResizeAnchor, WindowMode, send_toplevel_configure,
    toplevel_titlebar_height,
};

pub const EDGE_TOP: u32 = 1;
pub const EDGE_BOTTOM: u32 = 2;
pub const EDGE_LEFT: u32 = 4;
pub const EDGE_RIGHT: u32 = 8;

const UNMAXIMIZE_DRAG_THRESHOLD: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabSource {
    Pointer { button: u32 },
    Touch { slot: usize },
}

#[derive(Clone, Copy, Debug)]
pub struct MoveGrab {
    pub toplevel_id: ToplevelId,
    pub source: GrabSource,
    pub start_pointer: (f64, f64),
    pub start_pos: (i32, i32),
    pub pending_unmaximize: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ResizeGrab {
    pub toplevel_id: ToplevelId,
    pub source: GrabSource,
    pub edges: u32,
    pub start_pointer: (f64, f64),
    pub start_rect: IRect,
    pub last_sent_size: (i32, i32),
}

#[derive(Clone, Copy, Debug)]
pub enum SeatGrab {
    Move(MoveGrab),
    Resize(ResizeGrab),
}

impl SeatGrab {
    pub fn toplevel_id(self) -> ToplevelId {
        match self {
            Self::Move(g) => g.toplevel_id,
            Self::Resize(g) => g.toplevel_id,
        }
    }

    pub fn source(self) -> GrabSource {
        match self {
            Self::Move(g) => g.source,
            Self::Resize(g) => g.source,
        }
    }
}

pub fn is_active(state: &CompositorState) -> bool {
    state.seat.active_grab.is_some()
}

pub fn start_move(
    state: &mut CompositorState,
    tid: ToplevelId,
    source: GrabSource,
    start_x: f64,
    start_y: f64,
) {
    let Some(mode) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|tl| tl.mapped && !tl.minimized)
        .map(|tl| tl.mode)
    else {
        return;
    };
    if mode == WindowMode::Fullscreen {
        return;
    }
    shell::focus_toplevel(state, tid);
    detach_pointer_for_grab(state, source);
    let rect = toplevel_geometry_rect(state, tid);
    state.seat.active_grab = Some(SeatGrab::Move(MoveGrab {
        toplevel_id: tid,
        source,
        start_pointer: (start_x, start_y),
        start_pos: (rect.x, rect.y),
        pending_unmaximize: mode != WindowMode::Floating,
    }));
}

pub fn start_resize(
    state: &mut CompositorState,
    tid: ToplevelId,
    source: GrabSource,
    edges: u32,
    start_x: f64,
    start_y: f64,
) {
    let edges = edges & (EDGE_TOP | EDGE_BOTTOM | EDGE_LEFT | EDGE_RIGHT);
    if edges == 0 {
        return;
    }
    let Some(mode) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|tl| tl.mapped && !tl.minimized)
        .map(|tl| tl.mode)
    else {
        return;
    };
    if mode == WindowMode::Fullscreen {
        return;
    }
    shell::focus_toplevel(state, tid);
    let start_rect = toplevel_geometry_rect(state, tid);
    if mode != WindowMode::Floating
        && let Some(tl) = state.shell.toplevels.get_mut(&tid)
    {
        tl.pos = (start_rect.x, start_rect.y);
        tl.mode = WindowMode::Floating;
    }
    detach_pointer_for_grab(state, source);
    let anchor = resize_anchor_for_edges(edges, start_rect);
    send_toplevel_configure(
        state,
        tid,
        true,
        Some((start_rect.width, start_rect.height)),
        true,
        anchor,
    );
    state.seat.active_grab = Some(SeatGrab::Resize(ResizeGrab {
        toplevel_id: tid,
        source,
        edges,
        start_pointer: (start_x, start_y),
        start_rect,
        last_sent_size: (start_rect.width, start_rect.height),
    }));
}

/// Starts a client-requested `xdg_toplevel.move` if `serial` matches the latest pointer/touch press.
pub fn try_client_move(state: &mut CompositorState, tid: ToplevelId, serial: u32) {
    let Some((press_serial, source, sx, sy)) = state.seat.last_press else {
        return;
    };
    if press_serial != serial {
        return;
    }
    start_move(state, tid, source, sx, sy);
}

/// Starts a client-requested `xdg_toplevel.resize` if `serial` matches the latest pointer/touch press.
pub fn try_client_resize(state: &mut CompositorState, tid: ToplevelId, serial: u32, edges: u32) {
    let Some((press_serial, source, sx, sy)) = state.seat.last_press else {
        return;
    };
    if press_serial != serial {
        return;
    }
    start_resize(state, tid, source, edges, sx, sy);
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

pub fn handle_pointer_motion(state: &mut CompositorState) -> bool {
    let Some(grab) = state.seat.active_grab else {
        return false;
    };
    if !matches!(grab.source(), GrabSource::Pointer { .. }) {
        return false;
    }
    let lx = state.seat.pointer_x;
    let ly = state.seat.pointer_y;
    apply_grab_motion(state, lx, ly);
    true
}

pub fn handle_pointer_button(
    state: &mut CompositorState,
    button: u32,
    pressed: bool,
    time_ms: u32,
) -> bool {
    let Some(grab) = state.seat.active_grab else {
        return false;
    };
    if let GrabSource::Pointer { button: b } = grab.source() {
        if !pressed && b == button {
            finish_grab(state, Some(time_ms));
        }
        return true;
    }
    false
}

pub fn handle_touch_motion(state: &mut CompositorState, slot: usize, lx: f64, ly: f64) -> bool {
    let Some(grab) = state.seat.active_grab else {
        return false;
    };
    if grab.source() == (GrabSource::Touch { slot }) {
        apply_grab_motion(state, lx, ly);
        return true;
    }
    false
}

pub fn handle_touch_up(state: &mut CompositorState, slot: usize) -> bool {
    let Some(grab) = state.seat.active_grab else {
        return false;
    };
    if grab.source() == (GrabSource::Touch { slot }) {
        finish_grab(state, None);
        return true;
    }
    false
}

pub fn cancel_grab_for_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    if state
        .seat
        .active_grab
        .is_some_and(|g| g.toplevel_id() == tid)
    {
        cancel_grab(state);
    }
}

pub fn cancel_grab(state: &mut CompositorState) {
    if state.seat.active_grab.is_some() {
        finish_grab(state, None);
    }
}

fn detach_pointer_for_grab(state: &mut CompositorState, source: GrabSource) {
    if matches!(source, GrabSource::Pointer { .. })
        && let Some(old_sid) = state.seat.pointer_focus.take()
    {
        send_pointer_leave_for_drag(state, old_sid);
    }
}

fn finish_grab(state: &mut CompositorState, time_ms: Option<u32>) {
    let Some(grab) = state.seat.active_grab.take() else {
        return;
    };
    if let SeatGrab::Resize(rg) = grab
        && state.shell.toplevels.contains_key(&rg.toplevel_id)
    {
        let activated = state
            .shell
            .toplevels
            .get(&rg.toplevel_id)
            .is_some_and(|t| t.activated);
        send_toplevel_configure(state, rg.toplevel_id, activated, None, false, None);
    }
    if let Some(ms) = time_ms {
        update_pointer_focus_and_motion(state, ms);
    }
    state.mark_scene_dirty();
}

fn apply_grab_motion(state: &mut CompositorState, lx: f64, ly: f64) {
    let Some(grab) = state.seat.active_grab else {
        return;
    };
    match grab {
        SeatGrab::Move(mg) => apply_move_motion(state, mg, lx, ly),
        SeatGrab::Resize(rg) => apply_resize_motion(state, rg, lx, ly),
    }
}

fn apply_move_motion(state: &mut CompositorState, mut mg: MoveGrab, lx: f64, ly: f64) {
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
        state.seat.active_grab = Some(SeatGrab::Move(mg));
        state.mark_scene_dirty();
        return;
    }

    let Some(th) = state
        .shell
        .toplevels
        .get(&mg.toplevel_id)
        .map(toplevel_titlebar_height)
    else {
        state.seat.active_grab = None;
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

fn apply_resize_motion(state: &mut CompositorState, mut rg: ResizeGrab, lx: f64, ly: f64) {
    let Some((min_sz, max_sz, th)) = state
        .shell
        .toplevels
        .get(&rg.toplevel_id)
        .map(|tl| (tl.min_size, tl.max_size, toplevel_titlebar_height(tl)))
    else {
        state.seat.active_grab = None;
        return;
    };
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
    state.seat.active_grab = Some(SeatGrab::Resize(rg));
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
