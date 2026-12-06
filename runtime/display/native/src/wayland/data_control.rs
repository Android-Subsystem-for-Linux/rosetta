//! `zwlr_data_control_manager_v1` v2 and `ext_data_control_manager_v1` v1 clipboard bridges.

use wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::server::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::{self, ZwlrDataControlManagerV1},
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    protocol::wl_data_device_manager::DndAction,
};

use super::clipboard::{
    DataOfferId, DataSourceData, DataSourceId, SourceHandle, handle_offer_receive, send_ext_offer,
    send_wlr_offer, set_client_selection,
};
use super::state::CompositorState;

// ---------------------------------------------------------------------------
// zwlr_data_control_manager_v1 (v2)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwlrDataControlManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrDataControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwlrDataControlManagerV1,
        request: zwlr_data_control_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_data_control_manager_v1::Request::CreateDataSource { id } => {
                let sid = DataSourceId(state.alloc_id());
                let res = data_init.init(id, sid);
                state.clipboard.sources.insert(
                    sid,
                    DataSourceData {
                        client_id: client.id(),
                        handle: SourceHandle::Wlr(res),
                        mime_types: Vec::new(),
                        dnd_actions: DndAction::None,
                    },
                );
            }
            zwlr_data_control_manager_v1::Request::GetDataDevice { id, .. } => {
                let dev = data_init.init(id, ());
                state.clipboard.wlr_devices.push(dev.clone());
                let mimes = state.clipboard.current_mimes();
                send_wlr_offer(state, &dev, &mimes);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrDataControlDeviceV1,
        request: zwlr_data_control_device_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_data_control_device_v1::Request::SetSelection { source } = request {
            let sid = source.and_then(|s| s.data::<DataSourceId>().copied());
            set_client_selection(state, sid);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrDataControlDeviceV1,
        _data: &(),
    ) {
        state.clipboard.wlr_devices.retain(|d| d != resource);
    }
}

impl Dispatch<ZwlrDataControlSourceV1, DataSourceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrDataControlSourceV1,
        request: zwlr_data_control_source_v1::Request,
        sid: &DataSourceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_data_control_source_v1::Request::Offer { mime_type } = request
            && let Some(src) = state.clipboard.sources.get_mut(sid)
        {
            src.mime_types.push(mime_type);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrDataControlSourceV1,
        sid: &DataSourceId,
    ) {
        state.clipboard.sources.remove(sid);
    }
}

impl Dispatch<ZwlrDataControlOfferV1, DataOfferId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrDataControlOfferV1,
        request: zwlr_data_control_offer_v1::Request,
        _oid: &DataOfferId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_data_control_offer_v1::Request::Receive { mime_type, fd } = request {
            handle_offer_receive(state, mime_type, fd);
        }
    }
}

// ---------------------------------------------------------------------------
// ext_data_control_manager_v1 (v1)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ExtDataControlManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtDataControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ExtDataControlManagerV1,
        request: ext_data_control_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_data_control_manager_v1::Request::CreateDataSource { id } => {
                let sid = DataSourceId(state.alloc_id());
                let res = data_init.init(id, sid);
                state.clipboard.sources.insert(
                    sid,
                    DataSourceData {
                        client_id: client.id(),
                        handle: SourceHandle::Ext(res),
                        mime_types: Vec::new(),
                        dnd_actions: DndAction::None,
                    },
                );
            }
            ext_data_control_manager_v1::Request::GetDataDevice { id, .. } => {
                let dev = data_init.init(id, ());
                state.clipboard.ext_devices.push(dev.clone());
                let mimes = state.clipboard.current_mimes();
                send_ext_offer(state, &dev, &mimes);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtDataControlDeviceV1,
        request: ext_data_control_device_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_data_control_device_v1::Request::SetSelection { source } = request {
            let sid = source.and_then(|s| s.data::<DataSourceId>().copied());
            set_client_selection(state, sid);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtDataControlDeviceV1,
        _data: &(),
    ) {
        state.clipboard.ext_devices.retain(|d| d != resource);
    }
}

impl Dispatch<ExtDataControlSourceV1, DataSourceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtDataControlSourceV1,
        request: ext_data_control_source_v1::Request,
        sid: &DataSourceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_data_control_source_v1::Request::Offer { mime_type } = request
            && let Some(src) = state.clipboard.sources.get_mut(sid)
        {
            src.mime_types.push(mime_type);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtDataControlSourceV1,
        sid: &DataSourceId,
    ) {
        state.clipboard.sources.remove(sid);
    }
}

impl Dispatch<ExtDataControlOfferV1, DataOfferId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtDataControlOfferV1,
        request: ext_data_control_offer_v1::Request,
        _oid: &DataOfferId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_data_control_offer_v1::Request::Receive { mime_type, fd } = request {
            handle_offer_receive(state, mime_type, fd);
        }
    }
}
