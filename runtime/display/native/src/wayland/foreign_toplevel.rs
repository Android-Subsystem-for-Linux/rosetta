//! `zwlr_foreign_toplevel_manager_v1` v3 (for `waybar`/`sfwbar`/`yambar` taskbars).
//!
//! `ext_foreign_toplevel_list_v1` is handled directly by Smithay's `ForeignToplevelListState`
//! inside `shell.rs`.

use std::collections::HashMap;

use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, State as WlrState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{Client, DataInit, DisplayHandle, New, Resource, backend::ClientId};

use super::shell::{self, ToplevelId};
use super::state::CompositorState;
use super::wm::{self, WindowMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WlrManagerId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WlrHandleId(pub u64);

pub struct WlrForeignToplevelGlobalData;

#[derive(Clone, Copy, Debug)]
pub struct WlrManagerUserData(pub WlrManagerId);

#[derive(Clone, Copy, Debug)]
pub struct WlrHandleUserData(pub WlrHandleId);

struct WlrHandleEntry {
    manager_id: WlrManagerId,
    client_id: ClientId,
    toplevel_id: ToplevelId,
    resource: ZwlrForeignToplevelHandleV1,
}

#[derive(Default)]
pub struct ForeignToplevelState {
    wlr_managers: HashMap<WlrManagerId, (ClientId, ZwlrForeignToplevelManagerV1)>,
    wlr_handles: HashMap<WlrHandleId, WlrHandleEntry>,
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
    emit_parent_and_done: bool,
) -> Option<WlrHandleId> {
    let (title, app_id, parent) = state
        .shell
        .toplevels
        .get(&tid)
        .map(|tl| (tl.title.clone(), tl.app_id.clone(), tl.parent))?;
    let (cid, mgr) = state.foreign_toplevel.wlr_managers.get(&mgr_id).cloned()?;
    if !mgr.is_alive() {
        return None;
    }
    let client = mgr.client()?;
    let hid = WlrHandleId(state.alloc_id());
    let handle = client
        .create_resource::<ZwlrForeignToplevelHandleV1, WlrHandleUserData, CompositorState>(
            &state.dh,
            mgr.version(),
            WlrHandleUserData(hid),
        )
        .ok()?;
    mgr.toplevel(&handle);

    handle.title(title);
    handle.app_id(app_id);
    for out in state.output.output.client_outputs(&client) {
        handle.output_enter(&out);
    }
    handle.state(encode_wlr_state(state, tid));
    if emit_parent_and_done {
        if handle.version() >= 3
            && let Some(parent_tid) = parent
        {
            let parent_handle = find_wlr_handle(state, mgr_id, parent_tid);
            handle.parent(parent_handle.as_ref());
        }
        handle.done();
    }

    state.foreign_toplevel.wlr_handles.insert(
        hid,
        WlrHandleEntry {
            manager_id: mgr_id,
            client_id: cid,
            toplevel_id: tid,
            resource: handle,
        },
    );
    Some(hid)
}

fn find_wlr_handle(
    state: &CompositorState,
    mgr_id: WlrManagerId,
    tid: ToplevelId,
) -> Option<ZwlrForeignToplevelHandleV1> {
    state
        .foreign_toplevel
        .wlr_handles
        .values()
        .find(|h| h.manager_id == mgr_id && h.toplevel_id == tid && h.resource.is_alive())
        .map(|h| h.resource.clone())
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
            create_wlr_handle_for_manager(state, mgr_id, tid, true);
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
}

// ---------------------------------------------------------------------------
// Dispatch2: `zwlr_foreign_toplevel_manager_v1` (v3)
// ---------------------------------------------------------------------------

impl GlobalDispatch2<ZwlrForeignToplevelManagerV1, CompositorState>
    for WlrForeignToplevelGlobalData
{
    fn bind(
        &self,
        state: &mut CompositorState,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let mid = WlrManagerId(state.alloc_id());
        let mgr = data_init.init(resource, WlrManagerUserData(mid));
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
        let mut created = Vec::with_capacity(mapped.len());
        for tid in mapped {
            if let Some(hid) = create_wlr_handle_for_manager(state, mid, tid, false) {
                created.push((hid, tid));
            }
        }
        for (hid, tid) in created {
            let parent_tid = state.shell.toplevels.get(&tid).and_then(|tl| tl.parent);
            let parent_res = parent_tid.and_then(|pt| find_wlr_handle(state, mid, pt));
            if let Some(entry) = state.foreign_toplevel.wlr_handles.get(&hid)
                && entry.resource.is_alive()
            {
                if entry.resource.version() >= 3 && parent_res.is_some() {
                    entry.resource.parent(parent_res.as_ref());
                }
                entry.resource.done();
            }
        }
    }
}

impl Dispatch2<ZwlrForeignToplevelManagerV1, CompositorState> for WlrManagerUserData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.foreign_toplevel.wlr_managers.remove(&self.0);
            if resource.is_alive() {
                resource.finished();
            }
        }
    }

    fn destroyed(
        &self,
        state: &mut CompositorState,
        _client: ClientId,
        _resource: &ZwlrForeignToplevelManagerV1,
    ) {
        state.foreign_toplevel.wlr_managers.remove(&self.0);
    }
}

impl Dispatch2<ZwlrForeignToplevelHandleV1, CompositorState> for WlrHandleUserData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        _resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let Some(tid) = state
            .foreign_toplevel
            .wlr_handles
            .get(&self.0)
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
        &self,
        state: &mut CompositorState,
        _client: ClientId,
        _resource: &ZwlrForeignToplevelHandleV1,
    ) {
        state.foreign_toplevel.wlr_handles.remove(&self.0);
    }
}
