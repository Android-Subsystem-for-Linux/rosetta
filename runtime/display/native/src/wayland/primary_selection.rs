//! `zwp_primary_selection_device_manager_v1` v1 (middle-click selection for Linux terminals
//! and Wayland/X11 interoperability).

use std::collections::HashMap;
use std::os::fd::AsFd;

use wayland_protocols::wp::primary_selection::zv1::server::{
    zwp_primary_selection_device_manager_v1::{self, ZwpPrimarySelectionDeviceManagerV1},
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::state::CompositorState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrimarySourceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrimaryOfferId(pub u64);

pub struct PrimarySourceData {
    pub client_id: ClientId,
    pub resource: ZwpPrimarySelectionSourceV1,
    pub mime_types: Vec<String>,
}

struct PrimaryOwner {
    source_id: PrimarySourceId,
    client_id: ClientId,
    resource: ZwpPrimarySelectionSourceV1,
    mime_types: Vec<String>,
}

#[derive(Default)]
pub struct PrimarySelectionState {
    devices: Vec<ZwpPrimarySelectionDeviceV1>,
    sources: HashMap<PrimarySourceId, PrimarySourceData>,
    owner: Option<PrimaryOwner>,
}

pub fn send_selection_to_client(state: &mut CompositorState, client_id: &ClientId) {
    let mimes: Option<Vec<String>> = state
        .primary_selection
        .owner
        .as_ref()
        .map(|o| o.mime_types.clone());
    let devices: Vec<ZwpPrimarySelectionDeviceV1> = state
        .primary_selection
        .devices
        .iter()
        .filter(|d| d.is_alive() && d.client().is_some_and(|c| &c.id() == client_id))
        .cloned()
        .collect();
    for dev in devices {
        send_offer_to_device(state, &dev, mimes.as_deref());
    }
}

fn broadcast_to_focused(state: &mut CompositorState) {
    if let Some(focused_sid) = state.seat.keyboard_focus
        && let Some(cid) = state
            .surfaces
            .get(&focused_sid)
            .map(|s| s.client_id.clone())
    {
        send_selection_to_client(state, &cid);
    }
}

fn send_offer_to_device(
    state: &mut CompositorState,
    dev: &ZwpPrimarySelectionDeviceV1,
    mimes: Option<&[String]>,
) {
    let Some(mimes) = mimes.filter(|m| !m.is_empty()) else {
        dev.selection(None);
        return;
    };
    let Some(client) = dev.client() else {
        return;
    };
    let oid = PrimaryOfferId(state.alloc_id());
    let Ok(offer) = client
        .create_resource::<ZwpPrimarySelectionOfferV1, PrimaryOfferId, CompositorState>(
            &state.dh,
            dev.version(),
            oid,
        )
    else {
        return;
    };
    dev.data_offer(&offer);
    for mime in mimes {
        offer.offer(mime.clone());
    }
    dev.selection(Some(&offer));
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    state
        .primary_selection
        .devices
        .retain(|d| d.client().is_some_and(|c| &c.id() != client_id));
    state
        .primary_selection
        .sources
        .retain(|_, s| &s.client_id != client_id);
    if state
        .primary_selection
        .owner
        .as_ref()
        .is_some_and(|o| &o.client_id == client_id)
    {
        state.primary_selection.owner = None;
        broadcast_to_focused(state);
    }
}

impl GlobalDispatch<ZwpPrimarySelectionDeviceManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpPrimarySelectionDeviceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpPrimarySelectionDeviceManagerV1,
        request: zwp_primary_selection_device_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_primary_selection_device_manager_v1::Request::CreateSource { id } => {
                let sid = PrimarySourceId(state.alloc_id());
                let res = data_init.init(id, sid);
                state.primary_selection.sources.insert(
                    sid,
                    PrimarySourceData {
                        client_id: client.id(),
                        resource: res,
                        mime_types: Vec::new(),
                    },
                );
            }
            zwp_primary_selection_device_manager_v1::Request::GetDevice { id, .. } => {
                let dev = data_init.init(id, ());
                state.primary_selection.devices.push(dev.clone());
                let focused_matches = state
                    .seat
                    .keyboard_focus
                    .and_then(|sid| state.surfaces.get(&sid))
                    .is_some_and(|s| s.client_id == client.id());
                if focused_matches {
                    let mimes = state
                        .primary_selection
                        .owner
                        .as_ref()
                        .map(|o| o.mime_types.clone());
                    send_offer_to_device(state, &dev, mimes.as_deref());
                }
            }
            zwp_primary_selection_device_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpPrimarySelectionDeviceV1,
        request: zwp_primary_selection_device_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_device_v1::Request::SetSelection { source, .. } = request {
            if let Some(prev) = state.primary_selection.owner.take()
                && prev.resource.is_alive()
            {
                prev.resource.cancelled();
            }
            if let Some(src_res) = source
                && let Some(sid) = src_res.data::<PrimarySourceId>().copied()
                && let Some(src) = state.primary_selection.sources.get(&sid)
            {
                state.primary_selection.owner = Some(PrimaryOwner {
                    source_id: sid,
                    client_id: src.client_id.clone(),
                    resource: src.resource.clone(),
                    mime_types: src.mime_types.clone(),
                });
            }
            broadcast_to_focused(state);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpPrimarySelectionDeviceV1,
        _data: &(),
    ) {
        state.primary_selection.devices.retain(|d| d != resource);
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, PrimarySourceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpPrimarySelectionSourceV1,
        request: zwp_primary_selection_source_v1::Request,
        sid: &PrimarySourceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_source_v1::Request::Offer { mime_type } = request
            && let Some(src) = state.primary_selection.sources.get_mut(sid)
            && !src.mime_types.contains(&mime_type)
        {
            src.mime_types.push(mime_type);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpPrimarySelectionSourceV1,
        sid: &PrimarySourceId,
    ) {
        state.primary_selection.sources.remove(sid);
        if state
            .primary_selection
            .owner
            .as_ref()
            .is_some_and(|o| o.source_id == *sid)
        {
            state.primary_selection.owner = None;
            broadcast_to_focused(state);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionOfferV1, PrimaryOfferId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpPrimarySelectionOfferV1,
        request: zwp_primary_selection_offer_v1::Request,
        _oid: &PrimaryOfferId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Request::Receive { mime_type, fd } = request
            && let Some(owner) = &state.primary_selection.owner
            && owner.resource.is_alive()
        {
            owner.resource.send(mime_type, fd.as_fd());
        }
    }
}
