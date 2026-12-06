//! Full `wl_data_device` v3 Drag-and-Drop (`start_drag`, `enter`, `motion`, `drop`, `leave`,
//! drag icon surface, and `wl_data_offer` action negotiation + `finish`).

use std::os::fd::OwnedFd;

use wayland_server::{
    Resource,
    backend::ClientId,
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_offer::WlDataOffer, wl_data_source::WlDataSource,
    },
};

use super::clipboard::{DataOfferId, DataSourceId, SourceHandle};
use super::pointer::send_pointer_leave_for_drag;
use super::shell;
use super::state::CompositorState;
use super::surface::{SurfaceId, SurfaceRole};

pub struct DragTarget {
    pub surface_id: SurfaceId,
    pub client_id: ClientId,
    pub device: WlDataDevice,
    pub offer: WlDataOffer,
    pub offer_id: DataOfferId,
    pub accepted_mime: Option<String>,
    pub dnd_actions: DndAction,
    pub preferred_action: DndAction,
    pub chosen_action: DndAction,
}

pub struct DragSession {
    pub source_id: Option<DataSourceId>,
    pub source: Option<WlDataSource>,
    pub source_client: ClientId,
    pub origin_surface: SurfaceId,
    pub icon_surface: Option<SurfaceId>,
    pub target: Option<DragTarget>,
    pub dropped: bool,
}

pub fn is_dragging(state: &CompositorState) -> bool {
    state.clipboard.drag.as_ref().is_some_and(|d| !d.dropped)
}

pub fn drag_icon_surface(state: &CompositorState) -> Option<SurfaceId> {
    state
        .clipboard
        .drag
        .as_ref()
        .filter(|d| !d.dropped)
        .and_then(|d| d.icon_surface)
}

pub fn start_drag(
    state: &mut CompositorState,
    client_id: ClientId,
    source_id: Option<DataSourceId>,
    origin_surface: SurfaceId,
    icon_surface: Option<SurfaceId>,
) {
    cancel_drag(state);
    let source = source_id.and_then(|sid| {
        state
            .clipboard
            .sources
            .get(&sid)
            .and_then(|s| match &s.handle {
                SourceHandle::Core(res) => Some(res.clone()),
                _ => None,
            })
    });
    if let Some(icon_sid) = icon_surface
        && let Some(surf) = state.surfaces.get_mut(&icon_sid)
    {
        surf.role = SurfaceRole::DragIcon;
    }
    if let Some(old_focus) = state.seat.pointer_focus.take() {
        send_pointer_leave_for_drag(state, old_focus);
    }
    state.clipboard.drag = Some(DragSession {
        source_id,
        source,
        source_client: client_id,
        origin_surface,
        icon_surface,
        target: None,
        dropped: false,
    });
    handle_drag_motion(state, 0);
    state.mark_scene_dirty();
}

pub fn handle_drag_motion(state: &mut CompositorState, time_ms: u32) {
    if !is_dragging(state) {
        return;
    }
    let hit = shell::hit_test(state, state.seat.pointer_x, state.seat.pointer_y);
    let next_sid = hit.map(|(sid, _, _)| sid);
    let prev_sid = state
        .clipboard
        .drag
        .as_ref()
        .and_then(|d| d.target.as_ref().map(|t| t.surface_id));

    if prev_sid != next_sid {
        send_drag_leave(state);
        if let Some((sid, lx, ly)) = hit {
            send_drag_enter(state, sid, lx, ly);
        }
    } else if let Some((_, lx, ly)) = hit
        && let Some(target) = state
            .clipboard
            .drag
            .as_ref()
            .and_then(|d| d.target.as_ref())
        && target.device.is_alive()
    {
        target.device.motion(time_ms, lx, ly);
    }
    state.mark_scene_dirty();
}

pub fn handle_drag_drop(state: &mut CompositorState) {
    let can_drop = state.clipboard.drag.as_ref().is_some_and(|d| {
        if d.dropped {
            return false;
        }
        let Some(target) = &d.target else {
            return false;
        };
        if d.source_id.is_none() {
            return target.client_id == d.source_client;
        }
        let has_mime = target.accepted_mime.is_some();
        let needs_action =
            d.source.as_ref().is_some_and(|s| s.version() >= 3) && target.offer.version() >= 3;
        has_mime && (!needs_action || target.chosen_action != DndAction::None)
    });

    if !can_drop {
        cancel_drag(state);
        return;
    }
    if let Some(drag) = state.clipboard.drag.as_mut() {
        drag.dropped = true;
        if let Some(target) = &drag.target
            && target.device.is_alive()
        {
            target.device.drop();
        }
        if let Some(src) = &drag.source
            && src.is_alive()
            && src.version() >= 3
        {
            src.dnd_drop_performed();
        }
        if drag.source.as_ref().is_none_or(|s| s.version() < 3) {
            // v1/v2 data sources have no `finish` lifecycle; complete immediately after drop.
            let icon = drag.icon_surface.take();
            clear_drag_icon_role(state, icon);
        }
    }
    state.mark_scene_dirty();
}

pub fn handle_offer_accept(state: &mut CompositorState, oid: DataOfferId, mime: Option<String>) {
    let Some(drag) = state.clipboard.drag.as_mut() else {
        return;
    };
    let Some(target) = drag.target.as_mut() else {
        return;
    };
    if target.offer_id != oid {
        return;
    }
    target.accepted_mime = mime.clone();
    if let Some(src) = &drag.source
        && src.is_alive()
    {
        src.target(mime);
    }
}

pub fn handle_offer_set_actions(
    state: &mut CompositorState,
    oid: DataOfferId,
    dnd_actions: DndAction,
    preferred_action: DndAction,
) {
    let src_actions = state
        .clipboard
        .drag
        .as_ref()
        .and_then(|d| d.source_id)
        .and_then(|sid| state.clipboard.sources.get(&sid))
        .map(|s| s.dnd_actions)
        .unwrap_or(DndAction::Copy);

    let Some(drag) = state.clipboard.drag.as_mut() else {
        return;
    };
    let Some(target) = drag.target.as_mut() else {
        return;
    };
    if target.offer_id != oid {
        return;
    }
    target.dnd_actions = dnd_actions;
    target.preferred_action = preferred_action;
    let chosen = negotiate_action(src_actions, dnd_actions, preferred_action);
    if target.chosen_action != chosen {
        target.chosen_action = chosen;
        if target.offer.is_alive() && target.offer.version() >= 3 {
            target.offer.action(chosen);
        }
        if let Some(src) = &drag.source
            && src.is_alive()
            && src.version() >= 3
        {
            src.action(chosen);
        }
    }
}

pub fn handle_offer_receive(
    state: &mut CompositorState,
    oid: DataOfferId,
    mime_type: String,
    fd: OwnedFd,
) -> Result<(), OwnedFd> {
    let Some(drag) = state.clipboard.drag.as_ref() else {
        return Err(fd);
    };
    let Some(target) = drag.target.as_ref() else {
        return Err(fd);
    };
    if target.offer_id != oid {
        return Err(fd);
    }
    if let Some(src) = &drag.source
        && src.is_alive()
    {
        src.send(mime_type, fd.as_fd());
    }
    Ok(())
}

pub fn handle_offer_finish(state: &mut CompositorState, oid: DataOfferId) {
    let matches = state
        .clipboard
        .drag
        .as_ref()
        .and_then(|d| d.target.as_ref())
        .is_some_and(|t| t.offer_id == oid);
    if !matches {
        return;
    }
    if let Some(drag) = state.clipboard.drag.take() {
        if let Some(src) = drag.source
            && src.is_alive()
            && src.version() >= 3
        {
            src.dnd_finished();
        }
        clear_drag_icon_role(state, drag.icon_surface);
        state.mark_scene_dirty();
    }
}

pub fn cancel_drag(state: &mut CompositorState) {
    let Some(drag) = state.clipboard.drag.take() else {
        return;
    };
    if let Some(target) = drag.target
        && target.device.is_alive()
    {
        target.device.leave();
    }
    if let Some(src) = drag.source
        && src.is_alive()
    {
        src.cancelled();
    }
    clear_drag_icon_role(state, drag.icon_surface);
    state.mark_scene_dirty();
}

pub fn on_surface_destroyed(state: &mut CompositorState, sid: SurfaceId) {
    let should_cancel = state
        .clipboard
        .drag
        .as_ref()
        .is_some_and(|d| d.origin_surface == sid);
    if should_cancel {
        cancel_drag(state);
        return;
    }
    let (cleared_icon, leave_target) = if let Some(drag) = state.clipboard.drag.as_mut() {
        let cleared_icon = if drag.icon_surface == Some(sid) {
            drag.icon_surface = None;
            true
        } else {
            false
        };
        let leave_target = drag.target.as_ref().is_some_and(|t| t.surface_id == sid);
        (cleared_icon, leave_target)
    } else {
        (false, false)
    };
    if cleared_icon {
        state.mark_scene_dirty();
    }
    if leave_target {
        send_drag_leave(state);
    }
}

pub fn on_client_disconnected(state: &mut CompositorState, client_id: &ClientId) {
    if state
        .clipboard
        .drag
        .as_ref()
        .is_some_and(|d| &d.source_client == client_id)
    {
        cancel_drag(state);
    } else if state
        .clipboard
        .drag
        .as_ref()
        .and_then(|d| d.target.as_ref())
        .is_some_and(|t| &t.client_id == client_id)
    {
        send_drag_leave(state);
    }
}

fn send_drag_leave(state: &mut CompositorState) {
    if let Some(drag) = state.clipboard.drag.as_mut() {
        if let Some(target) = drag.target.take()
            && target.device.is_alive()
        {
            target.device.leave();
        }
        if let Some(src) = &drag.source
            && src.is_alive()
        {
            src.target(None);
        }
    }
}

fn send_drag_enter(state: &mut CompositorState, sid: SurfaceId, lx: f64, ly: f64) {
    let Some((cid, surf_res)) = state
        .surfaces
        .get(&sid)
        .map(|s| (s.client_id.clone(), s.resource.clone()))
    else {
        return;
    };
    let Some(dev) = state
        .clipboard
        .core_devices
        .iter()
        .find(|d| d.is_alive() && d.client().is_some_and(|c| c.id() == cid))
        .cloned()
    else {
        return;
    };
    let Some(client) = dev.client() else {
        return;
    };
    let (mimes, src_actions) = state
        .clipboard
        .drag
        .as_ref()
        .and_then(|d| d.source_id)
        .and_then(|src_id| state.clipboard.sources.get(&src_id))
        .map(|s| (s.mime_types.clone(), s.dnd_actions))
        .unwrap_or_else(|| (Vec::new(), DndAction::Copy));

    let oid = DataOfferId(state.alloc_id());
    let Ok(offer) = client.create_resource::<WlDataOffer, DataOfferId, CompositorState>(
        &state.dh,
        dev.version(),
        oid,
    ) else {
        return;
    };
    dev.data_offer(&offer);
    for mime in &mimes {
        offer.offer(mime.clone());
    }
    if offer.version() >= 3 {
        offer.source_actions(src_actions);
    }
    let serial = state.next_serial();
    dev.enter(serial, &surf_res, lx, ly, Some(&offer));
    if let Some(drag) = state.clipboard.drag.as_mut() {
        drag.target = Some(DragTarget {
            surface_id: sid,
            client_id: cid,
            device: dev,
            offer,
            offer_id: oid,
            accepted_mime: None,
            dnd_actions: DndAction::None,
            preferred_action: DndAction::None,
            chosen_action: DndAction::None,
        });
    }
}

fn negotiate_action(
    source_actions: DndAction,
    dest_actions: DndAction,
    preferred: DndAction,
) -> DndAction {
    let common = source_actions & dest_actions;
    if common.contains(preferred) && preferred != DndAction::None {
        return preferred;
    }
    for candidate in [DndAction::Copy, DndAction::Move, DndAction::Ask] {
        if common.contains(candidate) {
            return candidate;
        }
    }
    DndAction::None
}

fn clear_drag_icon_role(state: &mut CompositorState, icon_sid: Option<SurfaceId>) {
    if let Some(sid) = icon_sid
        && let Some(s) = state.surfaces.get_mut(&sid)
        && s.role == SurfaceRole::DragIcon
    {
        s.role = SurfaceRole::None;
    }
}

use std::os::fd::AsFd;
