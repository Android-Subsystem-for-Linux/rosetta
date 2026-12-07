//! `zwlr_foreign_toplevel_manager_v1` v3 (for `waybar`/`sfwbar`/`yambar` taskbars) and
//! `ext_foreign_toplevel_list_v1` v1 (for `xwayland-satellite` and modern Wayland panels).

use std::collections::HashMap;

use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, State as WlrState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::shell::{self, ToplevelId};
use super::state::CompositorState;
use super::wm::{self, WindowMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WlrManagerId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WlrHandleId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExtListId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExtHandleId(pub u64);

struct WlrHandleEntry {
    manager_id: WlrManagerId,
    client_id: ClientId,
    toplevel_id: ToplevelId,
    resource: ZwlrForeignToplevelHandleV1,
}

struct ExtHandleEntry {
    list_id: ExtListId,
    client_id: ClientId,
    toplevel_id: ToplevelId,
    resource: ExtForeignToplevelHandleV1,
}

#[derive(Default)]
pub struct ForeignToplevelState {
    wlr_managers: HashMap<WlrManagerId, (ClientId, ZwlrForeignToplevelManagerV1)>,
    wlr_handles: HashMap<WlrHandleId, WlrHandleEntry>,
    ext_lists: HashMap<ExtListId, (ClientId, ExtForeignToplevelListV1)>,
    ext_handles: HashMap<ExtHandleId, ExtHandleEntry>,
}

fn encode_wlr_state(state: &CompositorState, tid: ToplevelId) -> Vec<u8> {
    let Some(tl) = state.shell.toplevels.get(&tid) else {
        return Vec::new();
    };
    let mut vals: Vec<u32> = Vec::with_capacity(4);
    if tl.mode == WindowMode::Maximized {
        vals.push(WlrState::Maximized as u32);
    }
    if tl.minimized {
        vals.push(WlrState::Minimized as u32);
    }
    if tl.activated {
        vals.push(WlrState::Activated as u32);
    }
    if tl.mode == WindowMode::Fullscreen {
        vals.push(WlrState::Fullscreen as u32);
    }
    vals.into_iter().flat_map(u32::to_ne_bytes).collect()
}

fn create_wlr_handle_for_manager(
    state: &mut CompositorState,
    mgr_id: WlrManagerId,
    tid: ToplevelId,
) {
    let Some((cid, mgr)) = state.foreign_toplevel.wlr_managers.get(&mgr_id).cloned() else {
        return;
    };
    if !mgr.is_alive() {
        return;
    }
    let Some(client) = mgr.client() else {
        return;
    };
    let hid = WlrHandleId(state.alloc_id());
    let Ok(handle) = client
        .create_resource::<ZwlrForeignToplevelHandleV1, WlrHandleId, CompositorState>(
            &state.dh,
            mgr.version(),
            hid,
        )
    else {
        return;
    };
    mgr.toplevel(&handle);

    let (title, app_id, parent) = match state.shell.toplevels.get(&tid) {
        Some(tl) => (tl.title.clone(), tl.app_id.clone(), tl.parent),
        None => return,
    };
    handle.title(title);
    handle.app_id(app_id);
    for out in &state.output.outputs {
        if out.is_alive() && out.client().is_some_and(|c| c.id() == cid) {
            handle.output_enter(out);
        }
    }
    handle.state(encode_wlr_state(state, tid));
    if handle.version() >= 3
        && let Some(parent_tid) = parent
    {
        let parent_handle = state
            .foreign_toplevel
            .wlr_handles
            .values()
            .find(|h| {
                h.manager_id == mgr_id && h.toplevel_id == parent_tid && h.resource.is_alive()
            })
            .map(|h| h.resource.clone());
        handle.parent(parent_handle.as_ref());
    }
    handle.done();

    state.foreign_toplevel.wlr_handles.insert(
        hid,
        WlrHandleEntry {
            manager_id: mgr_id,
            client_id: cid,
            toplevel_id: tid,
            resource: handle,
        },
    );
}

fn create_ext_handle_for_list(state: &mut CompositorState, list_id: ExtListId, tid: ToplevelId) {
    let Some((cid, list)) = state.foreign_toplevel.ext_lists.get(&list_id).cloned() else {
        return;
    };
    if !list.is_alive() {
        return;
    }
    let Some(client) = list.client() else {
        return;
    };
    let hid = ExtHandleId(state.alloc_id());
    let Ok(handle) = client
        .create_resource::<ExtForeignToplevelHandleV1, ExtHandleId, CompositorState>(
            &state.dh,
            list.version(),
            hid,
        )
    else {
        return;
    };
    list.toplevel(&handle);
    let (title, app_id) = match state.shell.toplevels.get(&tid) {
        Some(tl) => (tl.title.clone(), tl.app_id.clone()),
        None => return,
    };
    handle.identifier(format!("asl-tl-{}", tid.0));
    handle.title(title);
    handle.app_id(app_id);
    handle.done();

    state.foreign_toplevel.ext_handles.insert(
        hid,
        ExtHandleEntry {
            list_id,
            client_id: cid,
            toplevel_id: tid,
            resource: handle,
        },
    );
}

pub fn on_toplevel_mapped(state: &mut CompositorState, tid: ToplevelId) {
    let mgr_ids: Vec<WlrManagerId> = state
        .foreign_toplevel
        .wlr_managers
        .keys()
        .copied()
        .collect();
    for mgr_id in mgr_ids {
        let exists = state
            .foreign_toplevel
            .wlr_handles
            .values()
            .any(|h| h.manager_id == mgr_id && h.toplevel_id == tid);
        if !exists {
            create_wlr_handle_for_manager(state, mgr_id, tid);
        }
    }
    let list_ids: Vec<ExtListId> = state.foreign_toplevel.ext_lists.keys().copied().collect();
    for list_id in list_ids {
        let exists = state
            .foreign_toplevel
            .ext_handles
            .values()
            .any(|h| h.list_id == list_id && h.toplevel_id == tid);
        if !exists {
            create_ext_handle_for_list(state, list_id, tid);
        }
    }
}

pub fn on_toplevel_title_changed(state: &CompositorState, tid: ToplevelId) {
    let Some(title) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|t| t.mapped)
        .map(|t| t.title.clone())
    else {
        return;
    };
    for h in state.foreign_toplevel.wlr_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() {
            h.resource.title(title.clone());
            h.resource.done();
        }
    }
    for h in state.foreign_toplevel.ext_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() {
            h.resource.title(title.clone());
            h.resource.done();
        }
    }
}

pub fn on_toplevel_app_id_changed(state: &CompositorState, tid: ToplevelId) {
    let Some(app_id) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|t| t.mapped)
        .map(|t| t.app_id.clone())
    else {
        return;
    };
    for h in state.foreign_toplevel.wlr_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() {
            h.resource.app_id(app_id.clone());
            h.resource.done();
        }
    }
    for h in state.foreign_toplevel.ext_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() {
            h.resource.app_id(app_id.clone());
            h.resource.done();
        }
    }
}

pub fn on_toplevel_state_changed(state: &CompositorState, tid: ToplevelId) {
    if !state.shell.toplevels.get(&tid).is_some_and(|t| t.mapped) {
        return;
    }
    let encoded = encode_wlr_state(state, tid);
    for h in state.foreign_toplevel.wlr_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() {
            h.resource.state(encoded.clone());
            h.resource.done();
        }
    }
}

pub fn on_toplevel_parent_changed(state: &CompositorState, tid: ToplevelId) {
    let Some(parent) = state
        .shell
        .toplevels
        .get(&tid)
        .filter(|t| t.mapped)
        .map(|t| t.parent)
    else {
        return;
    };
    for h in state.foreign_toplevel.wlr_handles.values() {
        if h.toplevel_id == tid && h.resource.is_alive() && h.resource.version() >= 3 {
            let parent_res = parent.and_then(|pt| {
                state
                    .foreign_toplevel
                    .wlr_handles
                    .values()
                    .find(|ph| {
                        ph.manager_id == h.manager_id
                            && ph.toplevel_id == pt
                            && ph.resource.is_alive()
                    })
                    .map(|ph| &ph.resource)
            });
            h.resource.parent(parent_res);
            h.resource.done();
        }
    }
}

pub fn on_toplevel_closed(state: &mut CompositorState, tid: ToplevelId) {
    state.foreign_toplevel.wlr_handles.retain(|_, h| {
        if h.toplevel_id == tid {
            if h.resource.is_alive() {
                h.resource.closed();
            }
            false
        } else {
            true
        }
    });
    state.foreign_toplevel.ext_handles.retain(|_, h| {
        if h.toplevel_id == tid {
            if h.resource.is_alive() {
                h.resource.closed();
            }
            false
        } else {
            true
        }
    });
}

pub fn on_client_bound_output(state: &CompositorState, cid: &ClientId, output: &WlOutput) {
    for h in state.foreign_toplevel.wlr_handles.values() {
        if &h.client_id == cid && h.resource.is_alive() {
            h.resource.output_enter(output);
            h.resource.done();
        }
    }
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    state
        .foreign_toplevel
        .wlr_managers
        .retain(|_, (c, _)| c != client_id);
    state
        .foreign_toplevel
        .wlr_handles
        .retain(|_, h| &h.client_id != client_id);
    state
        .foreign_toplevel
        .ext_lists
        .retain(|_, (c, _)| c != client_id);
    state
        .foreign_toplevel
        .ext_handles
        .retain(|_, h| &h.client_id != client_id);
}

// ---------------------------------------------------------------------------
// Dispatch: `zwlr_foreign_toplevel_manager_v1` (v3)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mid = WlrManagerId(state.alloc_id());
        let mgr = data_init.init(resource, mid);
        state
            .foreign_toplevel
            .wlr_managers
            .insert(mid, (client.id(), mgr));
        let mapped: Vec<ToplevelId> = state
            .shell
            .toplevel_order
            .iter()
            .copied()
            .filter(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped))
            .collect();
        for tid in mapped {
            create_wlr_handle_for_manager(state, mid, tid);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, WlrManagerId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        mid: &WlrManagerId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.foreign_toplevel.wlr_managers.remove(mid);
            if resource.is_alive() {
                resource.finished();
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrForeignToplevelManagerV1,
        mid: &WlrManagerId,
    ) {
        state.foreign_toplevel.wlr_managers.remove(mid);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, WlrHandleId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        hid: &WlrHandleId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(tid) = state
            .foreign_toplevel
            .wlr_handles
            .get(hid)
            .map(|h| h.toplevel_id)
        else {
            return;
        };
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized => {
                wm::set_window_mode(state, tid, WindowMode::Maximized);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized => {
                if state
                    .shell
                    .toplevels
                    .get(&tid)
                    .is_some_and(|t| t.mode == WindowMode::Maximized)
                {
                    wm::set_window_mode(state, tid, WindowMode::Floating);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                wm::set_minimized(state, tid, true);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                wm::set_minimized(state, tid, false);
            }
            zwlr_foreign_toplevel_handle_v1::Request::Activate { .. } => {
                shell::focus_toplevel(state, tid);
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                shell::close_toplevel(state, tid);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { .. } => {
                wm::set_window_mode(state, tid, WindowMode::Fullscreen);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                if state
                    .shell
                    .toplevels
                    .get(&tid)
                    .is_some_and(|t| t.mode == WindowMode::Fullscreen)
                {
                    wm::set_window_mode(state, tid, WindowMode::Floating);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetRectangle { .. }
            | zwlr_foreign_toplevel_handle_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrForeignToplevelHandleV1,
        hid: &WlrHandleId,
    ) {
        state.foreign_toplevel.wlr_handles.remove(hid);
    }
}

// ---------------------------------------------------------------------------
// Dispatch: `ext_foreign_toplevel_list_v1` (v1)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<ExtForeignToplevelListV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let lid = ExtListId(state.alloc_id());
        let list = data_init.init(resource, lid);
        state
            .foreign_toplevel
            .ext_lists
            .insert(lid, (client.id(), list));
        let mapped: Vec<ToplevelId> = state
            .shell
            .toplevel_order
            .iter()
            .copied()
            .filter(|id| state.shell.toplevels.get(id).is_some_and(|t| t.mapped))
            .collect();
        for tid in mapped {
            create_ext_handle_for_list(state, lid, tid);
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ExtListId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        lid: &ExtListId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Request::Stop = request {
            state.foreign_toplevel.ext_lists.remove(lid);
            if resource.is_alive() {
                resource.finished();
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtForeignToplevelListV1,
        lid: &ExtListId,
    ) {
        state.foreign_toplevel.ext_lists.remove(lid);
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, ExtHandleId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelHandleV1,
        _request: ext_foreign_toplevel_handle_v1::Request,
        _hid: &ExtHandleId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtForeignToplevelHandleV1,
        hid: &ExtHandleId,
    ) {
        state.foreign_toplevel.ext_handles.remove(hid);
    }
}
