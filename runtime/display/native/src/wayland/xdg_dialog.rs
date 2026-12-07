//! `xdg_wm_dialog_v1` v1 modal dialog hints directing parent window clicks to modal children.

use std::collections::HashMap;

use wayland_protocols::xdg::dialog::v1::server::{
    xdg_dialog_v1::{self, XdgDialogV1},
    xdg_wm_dialog_v1::{self, XdgWmDialogV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::shell::{self, ToplevelId};
use super::state::CompositorState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct XdgDialogId(pub u64);

#[derive(Default)]
pub struct XdgDialogState {
    dialogs: HashMap<XdgDialogId, ToplevelId>,
}

pub fn remove_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    state.xdg_dialogs.dialogs.retain(|_, t| *t != tid);
}

impl GlobalDispatch<XdgWmDialogV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgWmDialogV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgWmDialogV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgWmDialogV1,
        request: xdg_wm_dialog_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let xdg_wm_dialog_v1::Request::GetXdgDialog { id, toplevel } = request {
            let did = XdgDialogId(state.alloc_id());
            data_init.init(id, did);
            if let Some(tid) = toplevel.data::<ToplevelId>().copied() {
                state.xdg_dialogs.dialogs.insert(did, tid);
            }
        }
    }
}

impl Dispatch<XdgDialogV1, XdgDialogId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgDialogV1,
        request: xdg_dialog_v1::Request,
        did: &XdgDialogId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(&tid) = state.xdg_dialogs.dialogs.get(did) else {
            return;
        };
        match request {
            xdg_dialog_v1::Request::SetModal => {
                let parent_focused = state.shell.toplevels.get_mut(&tid).and_then(|tl| {
                    tl.is_modal = true;
                    (tl.mapped && !tl.minimized).then_some(tl.parent).flatten()
                });
                if let Some(parent) = parent_focused
                    && state.shell.focused_toplevel() == Some(parent)
                {
                    shell::focus_toplevel(state, tid);
                }
            }
            xdg_dialog_v1::Request::UnsetModal => {
                if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
                    tl.is_modal = false;
                }
            }
            xdg_dialog_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &XdgDialogV1, did: &XdgDialogId) {
        if let Some(tid) = state.xdg_dialogs.dialogs.remove(did)
            && let Some(tl) = state.shell.toplevels.get_mut(&tid)
        {
            tl.is_modal = false;
        }
    }
}
