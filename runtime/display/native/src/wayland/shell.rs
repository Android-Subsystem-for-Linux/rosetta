//! Window-stack state, lifecycle transitions, focus cycling, and active-window reporting.
//! Smithay shell handler trait implementations live in `shell_handlers.rs`.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListState};
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface, LayerSurfaceData, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellState, decoration::XdgDecorationState,
    dialog::XdgDialogState,
};
use smithay::wayland::xdg_activation::XdgActivationState;
use wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource};

use super::grab;
use super::layout::{self, layer_surface_needs_reconfigure, send_layer_configure, usable_rect};
use super::shell_handlers::configure_popup;
use super::ssd;
use super::state::CompositorState;
use super::surface_state::{IRect, surface_is_mapped};
use super::wm::{self, DecorationState, PendingConfigure, ResizeAnchor, WindowMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToplevelId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PopupId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerSurfaceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellSurfaceTag {
    Toplevel(ToplevelId),
    Popup(PopupId),
    Layer(LayerSurfaceId),
}

pub fn set_shell_tag(surface: &WlSurface, tag: Option<ShellSurfaceTag>) {
    with_states(surface, |states| {
        let cell = states
            .data_map
            .get_or_insert_threadsafe(|| Mutex::new(None::<ShellSurfaceTag>));
        *cell.lock().unwrap() = tag;
    });
}

pub fn shell_tag(surface: &WlSurface) -> Option<ShellSurfaceTag> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<Option<ShellSurfaceTag>>>()
            .and_then(|cell| *cell.lock().unwrap())
    })
}

pub struct ToplevelRecord {
    pub id: ToplevelId,
    pub surface: ToplevelSurface,
    pub mode: WindowMode,
    pub minimized: bool,
    pub activated: bool,
    pub mapped: bool,
    pub title: String,
    pub app_id: String,
    pub parent: Option<ToplevelId>,
    pub is_modal: bool,
    pub decoration: DecorationState,
    pub pos: (i32, i32),
    pub placed: bool,
    pub saved_floating_rect: Option<IRect>,
    pub pending_configures: VecDeque<PendingConfigure>,
    pub acked_anchor: Option<ResizeAnchor>,
    pub foreign_handle: Option<ForeignToplevelHandle>,
}

impl ToplevelRecord {
    pub fn is_fullscreen(&self) -> bool {
        self.mode == WindowMode::Fullscreen
    }
}

pub struct PopupRecord {
    pub id: PopupId,
    pub surface: PopupSurface,
    pub positioner: PositionerState,
    pub rel_x: i32,
    pub rel_y: i32,
    pub width: i32,
    pub height: i32,
}

pub struct LayerRecord {
    pub id: LayerSurfaceId,
    pub surface: LayerSurface,
    pub configured_w: i32,
    pub configured_h: i32,
}

pub struct ShellState {
    pub xdg_shell: XdgShellState,
    pub layer_shell: WlrLayerShellState,
    pub xdg_decoration: XdgDecorationState,
    pub xdg_dialog: XdgDialogState,
    pub xdg_activation: XdgActivationState,
    pub foreign_toplevel_list: ForeignToplevelListState,
    pub toplevels: HashMap<ToplevelId, ToplevelRecord>,
    /// Stacking order: back of Vec is topmost / most recently focused.
    pub toplevel_order: Vec<ToplevelId>,
    pub popups: HashMap<PopupId, PopupRecord>,
    pub popup_order: Vec<PopupId>,
    pub layer_surfaces: HashMap<LayerSurfaceId, LayerRecord>,
    pub layer_order: Vec<LayerSurfaceId>,
    pub last_cascade: Option<(i32, i32)>,
    pub last_usable_rect: Option<IRect>,
    pub last_reported_active_windows: i32,
}

impl ShellState {
    pub fn new(dh: &DisplayHandle) -> Self {
        let xdg_shell = XdgShellState::new_with_capabilities::<CompositorState>(
            dh,
            [
                WmCapabilities::Maximize,
                WmCapabilities::Fullscreen,
                WmCapabilities::Minimize,
            ],
        );
        let layer_shell = WlrLayerShellState::new::<CompositorState>(dh);
        let xdg_decoration = XdgDecorationState::new::<CompositorState>(dh);
        let xdg_dialog = XdgDialogState::new::<CompositorState>(dh);
        let xdg_activation = XdgActivationState::new::<CompositorState>(dh);
        let foreign_toplevel_list = ForeignToplevelListState::new::<CompositorState>(dh);
        Self {
            xdg_shell,
            layer_shell,
            xdg_decoration,
            xdg_dialog,
            xdg_activation,
            foreign_toplevel_list,
            toplevels: HashMap::new(),
            toplevel_order: Vec::new(),
            popups: HashMap::new(),
            popup_order: Vec::new(),
            layer_surfaces: HashMap::new(),
            layer_order: Vec::new(),
            last_cascade: None,
            last_usable_rect: None,
            last_reported_active_windows: 0,
        }
    }

    pub fn focused_toplevel(&self) -> Option<ToplevelId> {
        self.toplevel_order.iter().rev().copied().find(|id| {
            self.toplevels
                .get(id)
                .is_some_and(|t| t.mapped && !t.minimized)
        })
    }

    pub fn mapped_toplevel_count(&self) -> usize {
        self.toplevels.values().filter(|t| t.mapped).count()
    }
}

pub fn on_surface_committed(state: &mut CompositorState, surface: &WlSurface) {
    let Some(tag) = shell_tag(surface) else {
        return;
    };
    let is_mapped = surface_is_mapped(surface);
    match tag {
        ShellSurfaceTag::Toplevel(tid) => {
            wm::apply_acked_configure_on_commit(state, tid);
            let needs_initial = state
                .shell
                .toplevels
                .get(&tid)
                .is_some_and(|t| !t.surface.is_initial_configure_sent());
            if needs_initial {
                wm::send_toplevel_configure(state, tid, true, None, false, None);
            }
            let newly_mapped = state.shell.toplevels.get_mut(&tid).is_some_and(|tl| {
                let was = tl.mapped;
                tl.mapped = is_mapped;
                !was && is_mapped
            });
            if newly_mapped {
                layout::place_initial_toplevel(state, tid);
                focus_toplevel(state, tid);
                register_foreign_toplevel(state, tid);
                super::foreign_toplevel::on_toplevel_mapped(state, tid);
            }
            notify_active_windows(state);
        }
        ShellSurfaceTag::Popup(pid) => {
            let needs_initial = state
                .shell
                .popups
                .get(&pid)
                .is_some_and(|p| !p.surface.is_initial_configure_sent());
            if needs_initial {
                configure_popup(state, pid, None);
            }
        }
        ShellSurfaceTag::Layer(lid) => {
            let needs_initial = with_states(surface, |states| {
                states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .is_some_and(|d| !d.lock().unwrap().initial_configure_sent)
            });
            if needs_initial || layer_surface_needs_reconfigure(state, lid) {
                send_layer_configure(state, lid);
            }
            if is_mapped {
                let exclusive_kbd = state.shell.layer_surfaces.get(&lid).is_some_and(|l| {
                    l.surface.with_cached_state(|c| c.keyboard_interactivity)
                        == KeyboardInteractivity::Exclusive
                });
                if exclusive_kbd {
                    super::seat::set_keyboard_focus(state, Some(surface.clone()));
                } else if state
                    .seat
                    .keyboard
                    .current_focus()
                    .as_ref()
                    .is_some_and(|s| s.id() == surface.id())
                {
                    restore_keyboard_focus_after_layer_change(state, surface);
                }
                maybe_reconfigure_for_usable_rect(state);
            }
            notify_active_windows(state);
        }
    }
}

pub fn on_surface_unmapped(state: &mut CompositorState, surface: &WlSurface) {
    match shell_tag(surface) {
        Some(ShellSurfaceTag::Toplevel(tid)) => {
            grab::cancel_grab_for_toplevel(state, tid);
            ssd::cleanup_toplevel(state, tid);
            unregister_foreign_toplevel(state, tid);
            super::foreign_toplevel::on_toplevel_closed(state, tid);
            let was_focused = state.shell.focused_toplevel() == Some(tid);
            if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
                tl.mapped = false;
                tl.activated = false;
                tl.placed = false;
            }
            if was_focused {
                if let Some(next) = state.shell.focused_toplevel() {
                    focus_toplevel(state, next);
                } else {
                    super::seat::set_keyboard_focus(state, None);
                }
            }
            notify_active_windows(state);
        }
        Some(ShellSurfaceTag::Layer(_)) => {
            restore_keyboard_focus_after_layer_change(state, surface);
            maybe_reconfigure_for_usable_rect(state);
            notify_active_windows(state);
        }
        _ => {}
    }
}

pub fn on_surface_destroyed(state: &mut CompositorState, surface: &WlSurface) {
    let tag = shell_tag(surface);
    set_shell_tag(surface, None);
    match tag {
        Some(ShellSurfaceTag::Toplevel(tid)) => remove_toplevel(state, tid),
        Some(ShellSurfaceTag::Popup(pid)) => remove_popup(state, pid),
        Some(ShellSurfaceTag::Layer(lid)) => remove_layer(state, lid),
        None => {}
    }
}

pub fn reconfigure_all_surfaces(state: &mut CompositorState) {
    let lids: Vec<LayerSurfaceId> = state.shell.layer_order.clone();
    for lid in lids {
        send_layer_configure(state, lid);
    }
    state.shell.last_usable_rect = Some(usable_rect(state));
    reconfigure_all_toplevels(state);
}

pub fn reconfigure_all_toplevels(state: &mut CompositorState) {
    layout::clamp_all_floating_windows(state);
    let tids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    let focused = state.shell.focused_toplevel();
    for tid in tids {
        let initial_sent = state
            .shell
            .toplevels
            .get(&tid)
            .is_some_and(|t| t.surface.is_initial_configure_sent());
        if initial_sent {
            wm::send_toplevel_configure(state, tid, focused == Some(tid), None, false, None);
        }
    }
}

fn maybe_reconfigure_for_usable_rect(state: &mut CompositorState) {
    let rect = usable_rect(state);
    if state.shell.last_usable_rect != Some(rect) {
        state.shell.last_usable_rect = Some(rect);
        reconfigure_all_toplevels(state);
    }
}

pub fn focus_toplevel(state: &mut CompositorState, target: ToplevelId) {
    if !state.shell.toplevels.contains_key(&target) {
        return;
    }
    let target = wm::resolve_modal_focus_target(state, target);
    if let Some(tl) = state.shell.toplevels.get_mut(&target) {
        tl.minimized = false;
    }
    state.shell.toplevel_order.retain(|id| *id != target);
    state.shell.toplevel_order.push(target);
    let ids: Vec<ToplevelId> = state.shell.toplevel_order.clone();
    for tid in ids {
        let should_activate = tid == target;
        let changed = state
            .shell
            .toplevels
            .get(&tid)
            .is_some_and(|t| t.activated != should_activate);
        if changed {
            wm::send_toplevel_configure(state, tid, should_activate, None, false, None);
            super::foreign_toplevel::on_toplevel_state_changed(state, tid);
        }
    }
    if let Some(surf) = state
        .shell
        .toplevels
        .get(&target)
        .map(|t| t.surface.wl_surface().clone())
    {
        super::seat::set_keyboard_focus(state, Some(surf));
    }
    state.mark_scene_dirty();
}

pub fn cycle_focus(state: &mut CompositorState) {
    let mapped: Vec<ToplevelId> = state
        .shell
        .toplevel_order
        .iter()
        .copied()
        .filter(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped))
        .collect();
    if mapped.is_empty() {
        return;
    }
    if mapped.len() == 1 {
        let only = mapped[0];
        if state
            .shell
            .toplevels
            .get(&only)
            .is_some_and(|t| t.minimized)
        {
            focus_toplevel(state, only);
        }
        return;
    }
    if let Some(current) = state.shell.focused_toplevel() {
        state.shell.toplevel_order.retain(|id| *id != current);
        state.shell.toplevel_order.insert(0, current);
    }
    let next = state
        .shell
        .toplevel_order
        .iter()
        .rev()
        .copied()
        .find(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped));
    if let Some(target) = next {
        focus_toplevel(state, target);
    }
}

pub fn close_toplevel(state: &CompositorState, tid: ToplevelId) {
    if let Some(tl) = state.shell.toplevels.get(&tid)
        && tl.surface.alive()
    {
        tl.surface.send_close();
    }
}

pub fn close_focused(state: &mut CompositorState) {
    if let Some(tid) = state.shell.focused_toplevel() {
        close_toplevel(state, tid);
    }
}

pub fn surface_root_toplevel(state: &CompositorState, surface: &WlSurface) -> Option<ToplevelId> {
    let mut cur = surface.clone();
    for _ in 0..16 {
        if let Some(parent) = get_parent(&cur) {
            cur = parent;
            continue;
        }
        match shell_tag(&cur) {
            Some(ShellSurfaceTag::Toplevel(tid)) => return Some(tid),
            Some(ShellSurfaceTag::Popup(pid)) => {
                cur = state.shell.popups.get(&pid)?.surface.get_parent_surface()?;
            }
            _ => return None,
        }
    }
    None
}

pub fn focus_surface_root_toplevel(state: &mut CompositorState, surface: &WlSurface) {
    let mut cur = surface.clone();
    for _ in 0..16 {
        if let Some(parent) = get_parent(&cur) {
            cur = parent;
            continue;
        }
        match shell_tag(&cur) {
            Some(ShellSurfaceTag::Toplevel(tid)) => {
                focus_toplevel(state, tid);
                return;
            }
            Some(ShellSurfaceTag::Popup(pid)) => {
                if let Some(ps) = state
                    .shell
                    .popups
                    .get(&pid)
                    .and_then(|p| p.surface.get_parent_surface())
                {
                    cur = ps;
                } else {
                    return;
                }
            }
            Some(ShellSurfaceTag::Layer(_)) => {
                super::seat::set_keyboard_focus(state, Some(cur));
                return;
            }
            None => return,
        }
    }
}

pub fn notify_active_windows(state: &mut CompositorState) {
    let mapped_toplevels = state.shell.toplevels.values().filter(|t| t.mapped).count();
    let mapped_layers = state
        .shell
        .layer_surfaces
        .values()
        .filter(|l| surface_is_mapped(l.surface.wl_surface()))
        .count();
    let count = (mapped_toplevels + mapped_layers) as i32;
    if count != state.shell.last_reported_active_windows {
        state.shell.last_reported_active_windows = count;
        state.events.on_active_windows(count);
    }
}

fn register_foreign_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    let Some((title, app_id, already)) = state.shell.toplevels.get(&tid).map(|tl| {
        (
            tl.title.clone(),
            tl.app_id.clone(),
            tl.foreign_handle.is_some(),
        )
    }) else {
        return;
    };
    if already {
        return;
    }
    let handle = state
        .shell
        .foreign_toplevel_list
        .new_toplevel_with_identifier::<CompositorState>(
            title,
            app_id,
            format!("asl-tl-{}", tid.0),
        );
    if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
        tl.foreign_handle = Some(handle);
    }
}

fn unregister_foreign_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    let handle = state
        .shell
        .toplevels
        .get_mut(&tid)
        .and_then(|tl| tl.foreign_handle.take());
    if let Some(h) = handle {
        state.shell.foreign_toplevel_list.remove_toplevel(&h);
    }
}

pub(super) fn remove_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    if !state.shell.toplevels.contains_key(&tid) {
        return;
    }
    grab::cancel_grab_for_toplevel(state, tid);
    ssd::cleanup_toplevel(state, tid);
    unregister_foreign_toplevel(state, tid);
    super::foreign_toplevel::on_toplevel_closed(state, tid);
    let was_focused = state.shell.focused_toplevel() == Some(tid);
    state.shell.toplevels.remove(&tid);
    state.shell.toplevel_order.retain(|id| *id != tid);
    for other in state.shell.toplevels.values_mut() {
        if other.parent == Some(tid) {
            other.parent = None;
        }
    }
    if was_focused {
        if let Some(next) = state.shell.focused_toplevel() {
            focus_toplevel(state, next);
        } else {
            super::seat::set_keyboard_focus(state, None);
        }
    }
    notify_active_windows(state);
    state.mark_scene_dirty();
}

pub(super) fn remove_popup(state: &mut CompositorState, pid: PopupId) {
    if state.shell.popups.remove(&pid).is_some() {
        state.shell.popup_order.retain(|id| *id != pid);
        state.mark_scene_dirty();
    }
}

fn restore_keyboard_focus_after_layer_change(
    state: &mut CompositorState,
    departed_surface: &WlSurface,
) {
    let cur = state.seat.keyboard.current_focus();
    let should_restore = cur.as_ref().is_none_or(|s| s.id() == departed_surface.id());
    if !should_restore {
        return;
    }
    let next_exclusive = [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background]
        .into_iter()
        .find_map(|target_layer| {
            state.shell.layer_order.iter().rev().find_map(|lid| {
                let ls = state.shell.layer_surfaces.get(lid)?;
                let surf = ls.surface.wl_surface();
                if surf.id() == departed_surface.id() || !surface_is_mapped(surf) {
                    return None;
                }
                let matches = ls.surface.with_cached_state(|c| {
                    c.layer == target_layer
                        && c.keyboard_interactivity == KeyboardInteractivity::Exclusive
                });
                matches.then(|| surf.clone())
            })
        });
    if let Some(surf) = next_exclusive {
        super::seat::set_keyboard_focus(state, Some(surf));
        return;
    }
    let next_tl = state
        .shell
        .focused_toplevel()
        .and_then(|tid| state.shell.toplevels.get(&tid))
        .map(|tl| tl.surface.wl_surface().clone());
    super::seat::set_keyboard_focus(state, next_tl);
}

pub(super) fn remove_layer(state: &mut CompositorState, lid: LayerSurfaceId) {
    if let Some(removed) = state.shell.layer_surfaces.remove(&lid) {
        state.shell.layer_order.retain(|id| *id != lid);
        restore_keyboard_focus_after_layer_change(state, removed.surface.wl_surface());
        maybe_reconfigure_for_usable_rect(state);
        notify_active_windows(state);
        state.mark_scene_dirty();
    }
}
