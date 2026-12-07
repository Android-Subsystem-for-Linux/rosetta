//! Smithay shell protocol handler implementations (`xdg_wm_base`, `zwlr_layer_shell_v1`,
//! `xdg_wm_dialog_v1`, `xdg_activation_v1`, `ext_foreign_toplevel_list_v1`).

use std::collections::VecDeque;

use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::compositor::with_states;
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::shell::wlr_layer::{
    Layer, LayerSurface, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
    dialog::{ToplevelDialogHint, XdgDialogHandler},
};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use wayland_server::Resource;
use wayland_server::protocol::{wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface};

use super::grab;
use super::layout::xdg_geometry_origin;
use super::shell::{
    LayerRecord, LayerSurfaceId, PopupId, PopupRecord, ShellSurfaceTag, ToplevelId, ToplevelRecord,
    focus_surface_root_toplevel, focus_toplevel, remove_layer, remove_popup, remove_toplevel,
    set_shell_tag, shell_tag,
};
use super::state::CompositorState;
use super::wm::{self, DecorationState, WindowMode};

pub(super) fn compute_popup_rect(
    state: &CompositorState,
    popup: &PopupSurface,
    positioner: PositionerState,
) -> Rectangle<i32, Logical> {
    let out_w = state.output.config.logical_width();
    let out_h = state.output.config.logical_height();
    let parent_origin = popup
        .get_parent_surface()
        .map(|ps| xdg_geometry_origin(state, &ps))
        .unwrap_or((0, 0));

    let mut rect = if positioner.constraint_adjustment.is_empty() {
        positioner.get_geometry()
    } else {
        let target = Rectangle::new(
            (-parent_origin.0, -parent_origin.1).into(),
            (out_w, out_h).into(),
        );
        positioner.get_unconstrained_geometry(target)
    };
    rect.size.w = rect.size.w.max(1);
    rect.size.h = rect.size.h.max(1);

    let abs_x = (parent_origin.0 + rect.loc.x).clamp(0, (out_w - rect.size.w).max(0));
    let abs_y = (parent_origin.1 + rect.loc.y).clamp(0, (out_h - rect.size.h).max(0));
    rect.loc.x = abs_x - parent_origin.0;
    rect.loc.y = abs_y - parent_origin.1;
    rect
}

pub(super) fn configure_popup(
    state: &mut CompositorState,
    pid: PopupId,
    reposition_token: Option<u32>,
) {
    let Some((popup, positioner)) = state
        .shell
        .popups
        .get(&pid)
        .map(|p| (p.surface.clone(), p.positioner))
    else {
        return;
    };
    let rect = compute_popup_rect(state, &popup, positioner);
    if let Some(p) = state.shell.popups.get_mut(&pid) {
        p.rel_x = rect.loc.x;
        p.rel_y = rect.loc.y;
        p.width = rect.size.w;
        p.height = rect.size.h;
    }
    if popup.alive() {
        popup.with_pending_state(|s| {
            s.geometry = rect;
            s.positioner = positioner;
        });
        if let Some(token) = reposition_token {
            popup.send_repositioned(token);
        } else {
            let _ = popup.send_configure();
        }
    }
}

impl XdgShellHandler for CompositorState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let tid = ToplevelId(self.alloc_id());
        set_shell_tag(surface.wl_surface(), Some(ShellSurfaceTag::Toplevel(tid)));
        self.shell.toplevels.insert(
            tid,
            ToplevelRecord {
                id: tid,
                surface,
                mode: WindowMode::Floating,
                minimized: false,
                activated: false,
                mapped: false,
                title: String::new(),
                app_id: String::new(),
                parent: None,
                is_modal: false,
                decoration: DecorationState::Unbound,
                pos: (0, 0),
                placed: false,
                saved_floating_rect: None,
                pending_configures: VecDeque::new(),
                acked_anchor: None,
                foreign_handle: None,
            },
        );
        self.shell.toplevel_order.push(tid);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let pid = PopupId(self.alloc_id());
        set_shell_tag(surface.wl_surface(), Some(ShellSurfaceTag::Popup(pid)));
        let rect = compute_popup_rect(self, &surface, positioner);
        surface.with_pending_state(|s| {
            s.geometry = rect;
            s.positioner = positioner;
        });
        self.shell.popups.insert(
            pid,
            PopupRecord {
                id: pid,
                surface,
                positioner,
                rel_x: rect.loc.x,
                rel_y: rect.loc.y,
                width: rect.size.w,
                height: rect.size.h,
            },
        );
        self.shell.popup_order.push(pid);
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, serial: Serial) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            grab::try_client_move(self, tid, serial);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            grab::try_client_resize(self, tid, serial, edges as u32);
        }
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            wm::set_window_mode(self, tid, WindowMode::Maximized);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) else {
            return;
        };
        if self
            .shell
            .toplevels
            .get(&tid)
            .is_some_and(|t| t.mode == WindowMode::Maximized)
        {
            wm::set_window_mode(self, tid, WindowMode::Floating);
        } else if surface.is_initial_configure_sent() {
            let activated = self.shell.toplevels.get(&tid).is_some_and(|t| t.activated);
            wm::send_toplevel_configure(self, tid, activated, None, false, None);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            wm::set_window_mode(self, tid, WindowMode::Fullscreen);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) else {
            return;
        };
        if self
            .shell
            .toplevels
            .get(&tid)
            .is_some_and(|t| t.mode == WindowMode::Fullscreen)
        {
            wm::set_window_mode(self, tid, WindowMode::Floating);
        } else if surface.is_initial_configure_sent() {
            let activated = self.shell.toplevels.get(&tid).is_some_and(|t| t.activated);
            wm::send_toplevel_configure(self, tid, activated, None, false, None);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            wm::set_minimized(self, tid, true);
        }
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Configure::Toplevel(cfg) = configure
            && let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(&surface)
        {
            wm::on_ack_configure(self, tid, cfg.serial);
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        if let Some(ShellSurfaceTag::Popup(pid)) = shell_tag(surface.wl_surface()) {
            if let Some(p) = self.shell.popups.get_mut(&pid) {
                p.positioner = positioner;
            }
            configure_popup(self, pid, Some(token));
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) {
            set_shell_tag(surface.wl_surface(), None);
            remove_toplevel(self, tid);
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        if let Some(ShellSurfaceTag::Popup(pid)) = shell_tag(surface.wl_surface()) {
            set_shell_tag(surface.wl_surface(), None);
            remove_popup(self, pid);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) else {
            return;
        };
        let title = with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().unwrap().title.clone())
                .unwrap_or_default()
        });
        if let Some(tl) = self.shell.toplevels.get_mut(&tid) {
            tl.title = title.clone();
            if let Some(h) = &tl.foreign_handle {
                h.send_title(&title);
                h.send_done();
            }
        }
        super::foreign_toplevel::on_toplevel_title_changed(self, tid);
        self.mark_scene_dirty();
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) else {
            return;
        };
        let app_id = with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().unwrap().app_id.clone())
                .unwrap_or_default()
        });
        if let Some(tl) = self.shell.toplevels.get_mut(&tid) {
            tl.app_id = app_id.clone();
            if let Some(h) = &tl.foreign_handle {
                h.send_app_id(&app_id);
                h.send_done();
            }
        }
        super::foreign_toplevel::on_toplevel_app_id_changed(self, tid);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(surface.wl_surface()) else {
            return;
        };
        let parent_id = surface.parent().and_then(|ps| match shell_tag(&ps) {
            Some(ShellSurfaceTag::Toplevel(pt)) if pt != tid => Some(pt),
            _ => None,
        });
        if let Some(tl) = self.shell.toplevels.get_mut(&tid)
            && tl.parent != parent_id
        {
            tl.parent = parent_id;
            super::foreign_toplevel::on_toplevel_parent_changed(self, tid);
        }
    }
}

impl WlrLayerShellHandler for CompositorState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.shell.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: LayerSurface,
        _output: Option<WlOutput>,
        _layer: Layer,
        _namespace: String,
    ) {
        let lid = LayerSurfaceId(self.alloc_id());
        set_shell_tag(surface.wl_surface(), Some(ShellSurfaceTag::Layer(lid)));
        let cfg = self.output.config;
        self.shell.layer_surfaces.insert(
            lid,
            LayerRecord {
                id: lid,
                surface,
                configured_w: cfg.logical_width(),
                configured_h: cfg.logical_height(),
            },
        );
        self.shell.layer_order.push(lid);
    }

    fn new_popup(&mut self, _parent: LayerSurface, popup: PopupSurface) {
        if let Some(ShellSurfaceTag::Popup(pid)) = shell_tag(popup.wl_surface()) {
            let pos = self
                .shell
                .popups
                .get(&pid)
                .map(|p| p.positioner)
                .unwrap_or_default();
            let rect = compute_popup_rect(self, &popup, pos);
            if let Some(p) = self.shell.popups.get_mut(&pid) {
                p.rel_x = rect.loc.x;
                p.rel_y = rect.loc.y;
                p.width = rect.size.w;
                p.height = rect.size.h;
            }
            popup.with_pending_state(|s| s.geometry = rect);
        }
    }

    fn layer_destroyed(&mut self, surface: LayerSurface) {
        if let Some(ShellSurfaceTag::Layer(lid)) = shell_tag(surface.wl_surface()) {
            set_shell_tag(surface.wl_surface(), None);
            remove_layer(self, lid);
        }
    }
}

impl XdgDialogHandler for CompositorState {
    fn dialog_hint_changed(&mut self, toplevel: ToplevelSurface, hint: ToplevelDialogHint) {
        let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(toplevel.wl_surface()) else {
            return;
        };
        let is_modal = hint == ToplevelDialogHint::Modal;
        let parent = self.shell.toplevels.get_mut(&tid).and_then(|tl| {
            tl.is_modal = is_modal;
            (is_modal && tl.mapped && !tl.minimized)
                .then_some(tl.parent)
                .flatten()
        });
        if let Some(parent_tid) = parent
            && self.shell.focused_toplevel() == Some(parent_tid)
        {
            focus_toplevel(self, tid);
        }
    }
}

impl XdgActivationHandler for CompositorState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.shell.xdg_activation
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.shell.xdg_activation.remove_token(&token);
        if surface.is_alive() {
            focus_surface_root_toplevel(self, &surface);
        }
    }
}

impl ForeignToplevelListHandler for CompositorState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.shell.foreign_toplevel_list
    }
}
