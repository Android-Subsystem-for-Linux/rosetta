//! Floating, maximized, fullscreen, and split-tiled window management for `xdg_toplevel`
//! surfaces: mode transitions, `ack_configure`-anchored resize stabilization, WM hotkeys,
//! configure dispatch via Smithay `ToplevelSurface`, and modal focus redirection.

use smithay::input::keyboard::ModifiersState;
use smithay::utils::{Logical, Serial, Size};
use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use wayland_protocols::xdg::shell::server::xdg_toplevel::State as ToplevelState;

use super::input_decode::{
    KEY_DOWN, KEY_F4, KEY_F10, KEY_F11, KEY_LEFT, KEY_RIGHT, KEY_TAB, KEY_UP,
};
use super::layout::{
    clamp_floating_pos, toplevel_geometry_rect, usable_rect, xdg_surface_geometry,
};
use super::shell::{self, ToplevelId, ToplevelRecord};
use super::state::CompositorState;
use super::surface_state::IRect;

/// Logical height (dp) of host-drawn SSD titlebars when active.
pub const SSD_TITLEBAR_HEIGHT: i32 = 32;
/// Invisible outer resize grab margin (dp) around SSD floating windows.
pub const SSD_RESIZE_BORDER: i32 = 8;

pub const DEFAULT_MIN_WINDOW_W: i32 = 120;
pub const DEFAULT_MIN_WINDOW_H: i32 = 80;
const MAX_PENDING_CONFIGURES: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Floating,
    Maximized,
    Fullscreen,
    TiledLeft,
    TiledRight,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DecorationState {
    #[default]
    Unbound,
    ClientSide,
    ServerSide,
}

/// Anchors the opposite edge(s) when resizing from top or left edges so the window origin
/// shifts atomically on the matching client commit without jitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResizeAnchor {
    pub anchor_right: Option<i32>,
    pub anchor_bottom: Option<i32>,
}

#[derive(Clone, Copy, Debug)]
pub struct PendingConfigure {
    pub serial: Serial,
    pub anchor: Option<ResizeAnchor>,
}

pub fn toplevel_has_ssd(tl: &ToplevelRecord) -> bool {
    tl.decoration == DecorationState::ServerSide && tl.mode != WindowMode::Fullscreen
}

pub fn toplevel_titlebar_height(tl: &ToplevelRecord) -> i32 {
    if toplevel_has_ssd(tl) {
        SSD_TITLEBAR_HEIGHT
    } else {
        0
    }
}

/// Applies any pending resize anchor origin update on `wl_surface.commit`.
pub fn apply_acked_configure_on_commit(state: &mut CompositorState, tid: ToplevelId) {
    let Some((wl_surface, anchor, mode, th)) = state.shell.toplevels.get_mut(&tid).map(|tl| {
        (
            tl.surface.wl_surface().clone(),
            tl.acked_anchor.take(),
            tl.mode,
            toplevel_titlebar_height(tl),
        )
    }) else {
        return;
    };
    let Some(anchor) = anchor else {
        return;
    };
    if mode != WindowMode::Floating {
        return;
    }
    let geom = xdg_surface_geometry(&wl_surface);
    let cur_pos = state.shell.toplevels.get(&tid).map_or((0, 0), |t| t.pos);
    let next_x = anchor.anchor_right.map_or(cur_pos.0, |r| r - geom.width);
    let next_y = anchor.anchor_bottom.map_or(cur_pos.1, |b| b - geom.height);
    let clamped = clamp_floating_pos(state, (next_x, next_y), (geom.width, geom.height), th);
    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.pos = clamped;
    }
}

pub fn on_ack_configure(state: &mut CompositorState, tid: ToplevelId, serial: Serial) {
    let Some(tl) = state.shell.toplevels.get_mut(&tid) else {
        return;
    };
    let mut matched = None;
    while let Some(front) = tl.pending_configures.front().copied() {
        let diff = u32::from(serial).wrapping_sub(u32::from(front.serial)) as i32;
        if diff < 0 {
            break;
        }
        matched = tl.pending_configures.pop_front();
        if front.serial == serial {
            break;
        }
    }
    if let Some(cfg) = matched
        && let Some(anchor) = cfg.anchor
    {
        tl.acked_anchor = Some(anchor);
    }
}

pub fn set_window_mode(state: &mut CompositorState, tid: ToplevelId, next: WindowMode) {
    let Some((cur_mode, wl_surface, activated, initial_sent)) =
        state.shell.toplevels.get(&tid).map(|tl| {
            (
                tl.mode,
                tl.surface.wl_surface().clone(),
                tl.activated,
                tl.surface.is_initial_configure_sent(),
            )
        })
    else {
        return;
    };
    if cur_mode == next {
        if initial_sent {
            send_toplevel_configure(state, tid, activated, None, false, None);
        }
        return;
    }

    if cur_mode == WindowMode::Floating && next != WindowMode::Floating {
        let cur_rect = toplevel_geometry_rect(state, tid);
        if cur_rect.width > 1
            && cur_rect.height > 1
            && let Some(tl) = state.shell.toplevels.get_mut(&tid)
        {
            tl.saved_floating_rect = Some(cur_rect);
        }
    }

    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.mode = next;
    }

    let restore_size = if next == WindowMode::Floating {
        restore_floating_origin_and_size(state, tid, &wl_surface)
    } else {
        None
    };

    if initial_sent {
        send_toplevel_configure(state, tid, activated, restore_size, false, None);
    }
    super::foreign_toplevel::on_toplevel_state_changed(state, tid);
    state.mark_scene_dirty();
}

fn restore_floating_origin_and_size(
    state: &mut CompositorState,
    tid: ToplevelId,
    wl_surface: &wayland_server::protocol::wl_surface::WlSurface,
) -> Option<(i32, i32)> {
    let (saved, th) = state
        .shell
        .toplevels
        .get(&tid)
        .map(|tl| (tl.saved_floating_rect, toplevel_titlebar_height(tl)))
        .unwrap_or((None, 0));
    let (raw_pos, size, restore_size) = if let Some(sr) = saved {
        (
            (sr.x, sr.y),
            (sr.width, sr.height),
            Some((sr.width, sr.height)),
        )
    } else {
        let g = xdg_surface_geometry(wl_surface);
        let area = usable_rect(state);
        let raw = (
            area.x + ((area.width - g.width) / 2).max(0),
            area.y + th + ((area.height - th - g.height) / 2).max(0),
        );
        (raw, (g.width, g.height), None)
    };
    let clamped = clamp_floating_pos(state, raw_pos, size, th);
    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.pos = clamped;
    }
    restore_size
}

pub fn toggle_maximized(state: &mut CompositorState, tid: ToplevelId) {
    let next = match state.shell.toplevels.get(&tid).map(|t| t.mode) {
        Some(WindowMode::Maximized) => WindowMode::Floating,
        Some(_) => WindowMode::Maximized,
        None => return,
    };
    set_window_mode(state, tid, next);
}

pub fn toggle_fullscreen(state: &mut CompositorState, tid: ToplevelId) {
    let next = match state.shell.toplevels.get(&tid).map(|t| t.mode) {
        Some(WindowMode::Fullscreen) => WindowMode::Floating,
        Some(_) => WindowMode::Fullscreen,
        None => return,
    };
    set_window_mode(state, tid, next);
}

pub fn toggle_tiled(state: &mut CompositorState, tid: ToplevelId, target: WindowMode) {
    let next = match state.shell.toplevels.get(&tid).map(|t| t.mode) {
        Some(cur) if cur == target => WindowMode::Floating,
        Some(_) => target,
        None => return,
    };
    set_window_mode(state, tid, next);
}

pub fn handle_super_down(state: &mut CompositorState, tid: ToplevelId) {
    match state.shell.toplevels.get(&tid).map(|t| t.mode) {
        Some(
            WindowMode::Maximized
            | WindowMode::Fullscreen
            | WindowMode::TiledLeft
            | WindowMode::TiledRight,
        ) => {
            set_window_mode(state, tid, WindowMode::Floating);
        }
        Some(WindowMode::Floating) => set_minimized(state, tid, true),
        None => {}
    }
}

pub fn set_minimized(state: &mut CompositorState, tid: ToplevelId, minimized: bool) {
    let Some(tl) = state.shell.toplevels.get_mut(&tid) else {
        return;
    };
    if tl.minimized == minimized {
        return;
    }
    tl.minimized = minimized;
    if minimized {
        super::grab::cancel_grab_for_toplevel(state, tid);
        super::seat::on_toplevel_minimized(state, tid);
        let was_activated = state.shell.toplevels.get(&tid).is_some_and(|t| t.activated);
        if was_activated {
            send_toplevel_configure(state, tid, false, None, false, None);
        }
        if let Some(next) = state.shell.focused_toplevel() {
            shell::focus_toplevel(state, next);
        } else {
            super::seat::set_keyboard_focus(state, None);
        }
    } else {
        shell::focus_toplevel(state, tid);
    }
    super::foreign_toplevel::on_toplevel_state_changed(state, tid);
    state.mark_scene_dirty();
}

/// Dispatches compositor-owned window-management hotkeys. Returns `true` if consumed.
pub fn handle_wm_shortcut(
    state: &mut CompositorState,
    evdev_code: u32,
    mods: &ModifiersState,
) -> bool {
    let alt = mods.alt;
    let super_mod = mods.logo;
    let other_mods = mods.ctrl || mods.shift;

    if alt && evdev_code == KEY_F4 {
        shell::close_focused(state);
        return true;
    }
    if alt && evdev_code == KEY_TAB && state.shell.mapped_toplevel_count() >= 1 {
        let has_minimized = state
            .shell
            .toplevels
            .values()
            .any(|t| t.mapped && t.minimized);
        if state.shell.mapped_toplevel_count() >= 2 || has_minimized {
            shell::cycle_focus(state);
            return true;
        }
    }
    if ((super_mod && evdev_code == KEY_UP) || (alt && evdev_code == KEY_F10))
        && let Some(tid) = state.shell.focused_toplevel()
    {
        toggle_maximized(state, tid);
        return true;
    }
    if super_mod
        && evdev_code == KEY_DOWN
        && let Some(tid) = state.shell.focused_toplevel()
    {
        handle_super_down(state, tid);
        return true;
    }
    if evdev_code == KEY_F11
        && !other_mods
        && (!super_mod || alt)
        && let Some(tid) = state.shell.focused_toplevel()
    {
        toggle_fullscreen(state, tid);
        return true;
    }
    if super_mod
        && evdev_code == KEY_LEFT
        && let Some(tid) = state.shell.focused_toplevel()
    {
        toggle_tiled(state, tid, WindowMode::TiledLeft);
        return true;
    }
    if super_mod
        && evdev_code == KEY_RIGHT
        && let Some(tid) = state.shell.focused_toplevel()
    {
        toggle_tiled(state, tid, WindowMode::TiledRight);
        return true;
    }
    false
}

/// If `target` has a mapped, non-minimized modal child (`xdg_dialog_v1`), returns the topmost
/// modal descendant so focus always follows modal dialogs.
pub fn resolve_modal_focus_target(state: &CompositorState, mut target: ToplevelId) -> ToplevelId {
    for _ in 0..8 {
        let child = state
            .shell
            .toplevel_order
            .iter()
            .rev()
            .copied()
            .find(|&id| {
                id != target
                    && state.shell.toplevels.get(&id).is_some_and(|tl| {
                        tl.mapped && !tl.minimized && tl.is_modal && tl.parent == Some(target)
                    })
            });
        match child {
            Some(c) => target = c,
            None => break,
        }
    }
    target
}

pub fn send_toplevel_configure(
    state: &mut CompositorState,
    tid: ToplevelId,
    activated: bool,
    explicit_size: Option<(i32, i32)>,
    resizing: bool,
    anchor: Option<ResizeAnchor>,
) {
    let area = usable_rect(state);
    let out_w = state.output.config.logical_width();
    let out_h = state.output.config.logical_height();

    let (toplevel, mode, decoration, th) = match state.shell.toplevels.get_mut(&tid) {
        Some(tl) => {
            tl.activated = activated;
            let th = toplevel_titlebar_height(tl);
            (tl.surface.clone(), tl.mode, tl.decoration, th)
        }
        None => return,
    };
    if !toplevel.alive() {
        return;
    }

    let bounds = if mode == WindowMode::Fullscreen {
        Size::from((out_w, out_h))
    } else {
        Size::from((area.width, (area.height - th).max(1)))
    };
    let size = configured_size(mode, explicit_size, area, (out_w, out_h), th);
    let deco_mode = match decoration {
        DecorationState::ServerSide => Some(DecorationMode::ServerSide),
        DecorationState::ClientSide => Some(DecorationMode::ClientSide),
        DecorationState::Unbound => None,
    };

    toplevel.with_pending_state(|s| {
        s.size = size;
        s.bounds = Some(bounds);
        s.decoration_mode = deco_mode;
        apply_toplevel_states(&mut s.states, mode, activated, resizing);
    });
    let serial = toplevel.send_configure();

    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.pending_configures
            .push_back(PendingConfigure { serial, anchor });
        while tl.pending_configures.len() > MAX_PENDING_CONFIGURES {
            tl.pending_configures.pop_front();
        }
    }
}

fn configured_size(
    mode: WindowMode,
    explicit_size: Option<(i32, i32)>,
    area: IRect,
    output_size: (i32, i32),
    th: i32,
) -> Option<Size<i32, Logical>> {
    match mode {
        WindowMode::Fullscreen => Some(Size::from(output_size)),
        WindowMode::Maximized => Some(Size::from((area.width, (area.height - th).max(1)))),
        WindowMode::TiledLeft => Some(Size::from((
            (area.width / 2).max(1),
            (area.height - th).max(1),
        ))),
        WindowMode::TiledRight => {
            let half = (area.width / 2).max(1);
            Some(Size::from((
                (area.width - half).max(1),
                (area.height - th).max(1),
            )))
        }
        WindowMode::Floating => explicit_size.map(Size::from),
    }
}

fn apply_toplevel_states(
    states: &mut smithay::wayland::shell::xdg::ToplevelStateSet,
    mode: WindowMode,
    activated: bool,
    resizing: bool,
) {
    for st in [
        ToplevelState::Maximized,
        ToplevelState::Fullscreen,
        ToplevelState::TiledLeft,
        ToplevelState::TiledRight,
        ToplevelState::TiledTop,
        ToplevelState::TiledBottom,
        ToplevelState::Resizing,
        ToplevelState::Activated,
    ] {
        states.unset(st);
    }
    match mode {
        WindowMode::Fullscreen => {
            states.set(ToplevelState::Fullscreen);
        }
        WindowMode::Maximized => {
            states.set(ToplevelState::Maximized);
        }
        WindowMode::TiledLeft => {
            states.set(ToplevelState::TiledLeft);
            states.set(ToplevelState::TiledTop);
            states.set(ToplevelState::TiledBottom);
        }
        WindowMode::TiledRight => {
            states.set(ToplevelState::TiledRight);
            states.set(ToplevelState::TiledTop);
            states.set(ToplevelState::TiledBottom);
        }
        WindowMode::Floating => {}
    }
    if resizing {
        states.set(ToplevelState::Resizing);
    }
    if activated {
        states.set(ToplevelState::Activated);
    }
}
