//! `xdg_activation_v1` / `xdg_activation_token_v1` cross-surface focus activation.

use std::collections::{HashMap, HashSet};

use wayland_protocols::xdg::activation::v1::server::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::{self, XdgActivationV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::shell::focus_surface_root_toplevel;
use super::state::CompositorState;
use super::surface::{SurfaceId, surface_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ActivationTokenId(pub u64);

#[derive(Default)]
pub struct ActivationTokenData {
    pub app_id: Option<String>,
    pub surface: Option<SurfaceId>,
    pub serial: Option<u32>,
    pub committed: bool,
}

#[derive(Default)]
pub struct ActivationState {
    pub pending_tokens: HashMap<ActivationTokenId, ActivationTokenData>,
    pub issued_tokens: HashSet<String>,
}

impl GlobalDispatch<XdgActivationV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgActivationV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgActivationV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgActivationV1,
        request: xdg_activation_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_activation_v1::Request::GetActivationToken { id } => {
                let tid = ActivationTokenId(state.alloc_id());
                data_init.init(id, tid);
                state
                    .activation
                    .pending_tokens
                    .insert(tid, ActivationTokenData::default());
            }
            xdg_activation_v1::Request::Activate { token, surface } => {
                if !state.activation.issued_tokens.remove(&token) {
                    return;
                }
                if let Some(sid) = surface_id(&surface) {
                    focus_surface_root_toplevel(state, sid);
                }
            }
            xdg_activation_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgActivationTokenV1, ActivationTokenId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgActivationTokenV1,
        request: xdg_activation_token_v1::Request,
        tid: &ActivationTokenId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(tok) = state.activation.pending_tokens.get_mut(tid) else {
            return;
        };
        match request {
            xdg_activation_token_v1::Request::SetSerial { serial, .. } => {
                if tok.committed {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                tok.serial = Some(serial);
            }
            xdg_activation_token_v1::Request::SetAppId { app_id } => {
                if tok.committed {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                tok.app_id = Some(app_id);
            }
            xdg_activation_token_v1::Request::SetSurface { surface } => {
                if tok.committed {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                tok.surface = surface_id(&surface);
            }
            xdg_activation_token_v1::Request::Commit => {
                if tok.committed {
                    resource.post_error(
                        xdg_activation_token_v1::Error::AlreadyUsed,
                        "activation token already committed",
                    );
                    return;
                }
                tok.committed = true;
                let token_str = format!("asl-act-{}", tid.0);
                state.activation.issued_tokens.insert(token_str.clone());
                resource.done(token_str);
            }
            xdg_activation_token_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgActivationTokenV1,
        tid: &ActivationTokenId,
    ) {
        state.activation.pending_tokens.remove(tid);
    }
}
