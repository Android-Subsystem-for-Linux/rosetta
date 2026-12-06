//! Bidirectional clipboard implementing `wl_data_device_manager` v3,
//! `zwlr_data_control_manager_v1` v2, and `ext_data_control_manager_v1` v1 with
//! non-blocking `calloop` pipe I/O and cached fallback when source clients exit.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction};
use log::warn;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{read, write};
use rustix::pipe::pipe;
use wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::server::{
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{self, DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
    },
};

use super::dnd::{self, DragSession};
use super::state::CompositorState;
use super::surface::surface_id;

const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;
const TEXT_MIME_UTF8: &str = "text/plain;charset=utf-8";
const TEXT_MIME_PLAIN: &str = "text/plain";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DataSourceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DataOfferId(pub u64);

#[derive(Clone)]
pub enum SourceHandle {
    Core(WlDataSource),
    Wlr(ZwlrDataControlSourceV1),
    Ext(ExtDataControlSourceV1),
}

impl SourceHandle {
    fn is_alive(&self) -> bool {
        match self {
            Self::Core(s) => s.is_alive(),
            Self::Wlr(s) => s.is_alive(),
            Self::Ext(s) => s.is_alive(),
        }
    }

    fn send(&self, mime: String, fd: OwnedFd) {
        match self {
            Self::Core(s) => s.send(mime, fd.as_fd()),
            Self::Wlr(s) => s.send(mime, fd.as_fd()),
            Self::Ext(s) => s.send(mime, fd.as_fd()),
        }
    }

    fn cancelled(&self) {
        if !self.is_alive() {
            return;
        }
        match self {
            Self::Core(s) => s.cancelled(),
            Self::Wlr(s) => s.cancelled(),
            Self::Ext(s) => s.cancelled(),
        }
    }
}

pub struct DataSourceData {
    pub client_id: ClientId,
    pub handle: SourceHandle,
    pub mime_types: Vec<String>,
    pub dnd_actions: DndAction,
}

#[derive(Clone, Default)]
pub enum SelectionOwner {
    #[default]
    None,
    Host {
        mime_type: String,
        data: Vec<u8>,
    },
    Client {
        source_id: DataSourceId,
        client_id: ClientId,
        handle: SourceHandle,
        mime_types: Vec<String>,
    },
}

#[derive(Default)]
pub struct ClipboardState {
    pub core_devices: Vec<WlDataDevice>,
    pub wlr_devices: Vec<ZwlrDataControlDeviceV1>,
    pub ext_devices: Vec<ExtDataControlDeviceV1>,
    pub sources: HashMap<DataSourceId, DataSourceData>,
    pub owner: SelectionOwner,
    /// Cached copy of the latest client clipboard content so pastes still succeed after exit.
    pub cached_fallback: Option<(String, Vec<u8>)>,
    pub drag: Option<DragSession>,
    selection_gen: u64,
}

impl ClipboardState {
    pub fn current_mimes(&self) -> Vec<String> {
        match &self.owner {
            SelectionOwner::None => Vec::new(),
            SelectionOwner::Host { mime_type, .. } => {
                let mut mimes = vec![mime_type.clone()];
                if mime_type == TEXT_MIME_UTF8 {
                    mimes.push(TEXT_MIME_PLAIN.to_string());
                    mimes.push("UTF8_STRING".to_string());
                }
                mimes
            }
            SelectionOwner::Client { mime_types, .. } => mime_types.clone(),
        }
    }
}

pub fn set_host_clipboard(state: &mut CompositorState, mime_type: String, data: Vec<u8>) {
    cancel_previous_client_owner(state);
    state.clipboard.selection_gen = state.clipboard.selection_gen.wrapping_add(1);
    state.clipboard.cached_fallback = Some((mime_type.clone(), data.clone()));
    state.clipboard.owner = SelectionOwner::Host { mime_type, data };
    broadcast_selection(state);
}

pub fn send_selection_to_client(state: &mut CompositorState, client_id: &ClientId) {
    let mimes = state.clipboard.current_mimes();
    let devices: Vec<WlDataDevice> = state
        .clipboard
        .core_devices
        .iter()
        .filter(|d| d.is_alive() && d.client().is_some_and(|c| &c.id() == client_id))
        .cloned()
        .collect();
    for dev in devices {
        send_core_offer(state, &dev, &mimes);
    }
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    dnd::on_client_disconnected(state, client_id);
    state
        .clipboard
        .core_devices
        .retain(|d| d.client().is_some_and(|c| &c.id() != client_id));
    state
        .clipboard
        .wlr_devices
        .retain(|d| d.client().is_some_and(|c| &c.id() != client_id));
    state
        .clipboard
        .ext_devices
        .retain(|d| d.client().is_some_and(|c| &c.id() != client_id));
    state
        .clipboard
        .sources
        .retain(|_, s| &s.client_id != client_id);

    let owner_left = matches!(
        &state.clipboard.owner,
        SelectionOwner::Client { client_id: cid, .. } if cid == client_id
    );
    if owner_left {
        // Retain cached copy as host fallback so subsequent pastes still work after client exits.
        if let Some((mime_type, data)) = state.clipboard.cached_fallback.clone() {
            state.clipboard.owner = SelectionOwner::Host { mime_type, data };
        } else {
            state.clipboard.owner = SelectionOwner::None;
        }
        broadcast_selection(state);
    }
}

pub(super) fn set_client_selection(state: &mut CompositorState, maybe_sid: Option<DataSourceId>) {
    cancel_previous_client_owner(state);
    state.clipboard.selection_gen = state.clipboard.selection_gen.wrapping_add(1);
    let sel_gen = state.clipboard.selection_gen;

    let Some(sid) = maybe_sid else {
        state.clipboard.owner = SelectionOwner::None;
        state.clipboard.cached_fallback = None;
        broadcast_selection(state);
        return;
    };
    let Some(src) = state.clipboard.sources.get(&sid) else {
        return;
    };
    let owner_handle = src.handle.clone();
    let mimes = src.mime_types.clone();
    let cid = src.client_id.clone();

    state.clipboard.owner = SelectionOwner::Client {
        source_id: sid,
        client_id: cid,
        handle: owner_handle.clone(),
        mime_types: mimes.clone(),
    };
    broadcast_selection(state);

    // Sync client text selection asynchronously to Android clipboard + fallback cache.
    let chosen = mimes
        .iter()
        .find(|m| m.as_str() == TEXT_MIME_UTF8)
        .or_else(|| mimes.iter().find(|m| m.as_str() == TEXT_MIME_PLAIN))
        .or_else(|| mimes.iter().find(|m| m.starts_with("text/")))
        .cloned();
    if let Some(mime) = chosen {
        spawn_nonblocking_client_read(state, &owner_handle, mime, sel_gen);
    }
}

fn cancel_previous_client_owner(state: &mut CompositorState) {
    if let SelectionOwner::Client { handle, .. } = &state.clipboard.owner {
        handle.cancelled();
    }
}

fn broadcast_selection(state: &mut CompositorState) {
    let mimes = state.clipboard.current_mimes();
    if let Some(focused_sid) = state.seat.keyboard_focus
        && let Some(cid) = state
            .surfaces
            .get(&focused_sid)
            .map(|s| s.client_id.clone())
    {
        send_selection_to_client(state, &cid);
    }
    let wlr_devs: Vec<ZwlrDataControlDeviceV1> = state
        .clipboard
        .wlr_devices
        .iter()
        .filter(|d| d.is_alive())
        .cloned()
        .collect();
    for dev in wlr_devs {
        send_wlr_offer(state, &dev, &mimes);
    }
    let ext_devs: Vec<ExtDataControlDeviceV1> = state
        .clipboard
        .ext_devices
        .iter()
        .filter(|d| d.is_alive())
        .cloned()
        .collect();
    for dev in ext_devs {
        send_ext_offer(state, &dev, &mimes);
    }
}

fn send_core_offer(state: &mut CompositorState, dev: &WlDataDevice, mimes: &[String]) {
    if mimes.is_empty() {
        dev.selection(None);
        return;
    }
    let Some(client) = dev.client() else {
        return;
    };
    let oid = DataOfferId(state.alloc_id());
    if let Ok(offer) = client.create_resource::<WlDataOffer, DataOfferId, CompositorState>(
        &state.dh,
        dev.version(),
        oid,
    ) {
        dev.data_offer(&offer);
        for mime in mimes {
            offer.offer(mime.clone());
        }
        dev.selection(Some(&offer));
    }
}

pub(super) fn send_wlr_offer(
    state: &mut CompositorState,
    dev: &ZwlrDataControlDeviceV1,
    mimes: &[String],
) {
    if mimes.is_empty() {
        dev.selection(None);
        return;
    }
    let Some(client) = dev.client() else {
        return;
    };
    let oid = DataOfferId(state.alloc_id());
    if let Ok(offer) = client
        .create_resource::<ZwlrDataControlOfferV1, DataOfferId, CompositorState>(&state.dh, 1, oid)
    {
        dev.data_offer(&offer);
        for mime in mimes {
            offer.offer(mime.clone());
        }
        dev.selection(Some(&offer));
    }
}

pub(super) fn send_ext_offer(
    state: &mut CompositorState,
    dev: &ExtDataControlDeviceV1,
    mimes: &[String],
) {
    if mimes.is_empty() {
        dev.selection(None);
        return;
    }
    let Some(client) = dev.client() else {
        return;
    };
    let oid = DataOfferId(state.alloc_id());
    if let Ok(offer) = client
        .create_resource::<ExtDataControlOfferV1, DataOfferId, CompositorState>(&state.dh, 1, oid)
    {
        dev.data_offer(&offer);
        for mime in mimes {
            offer.offer(mime.clone());
        }
        dev.selection(Some(&offer));
    }
}

pub(super) fn handle_offer_receive(state: &mut CompositorState, mime_type: String, fd: OwnedFd) {
    match state.clipboard.owner.clone() {
        SelectionOwner::None => {}
        SelectionOwner::Host { data, .. } => spawn_nonblocking_pipe_write(state, fd, data),
        SelectionOwner::Client { handle, .. } => {
            if handle.is_alive() {
                handle.send(mime_type, fd);
            } else if let Some((_, data)) = state.clipboard.cached_fallback.clone() {
                spawn_nonblocking_pipe_write(state, fd, data);
            }
        }
    }
}

fn set_nonblocking(fd: &OwnedFd) {
    if let Ok(flags) = fcntl_getfl(fd) {
        let _ = fcntl_setfl(fd, flags | OFlags::NONBLOCK);
    }
}

fn spawn_nonblocking_pipe_write(state: &CompositorState, fd: OwnedFd, data: Vec<u8>) {
    set_nonblocking(&fd);
    let mut offset = 0usize;
    while offset < data.len() {
        match write(&fd, &data[offset..]) {
            Ok(0) => return,
            Ok(n) => offset += n,
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => break,
            Err(_) => return,
        }
    }
    if offset >= data.len() {
        return;
    }
    let source = Generic::new(fd, Interest::WRITE, Mode::Level);
    let _ = state
        .loop_handle
        .insert_source(source, move |_ready, fd, _state| {
            while offset < data.len() {
                match write(fd.as_fd(), &data[offset..]) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(n) => offset += n,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                        return Ok(PostAction::Continue);
                    }
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
            Ok(PostAction::Remove)
        });
}

fn spawn_nonblocking_client_read(
    state: &CompositorState,
    handle: &SourceHandle,
    mime: String,
    sel_gen: u64,
) {
    let Ok((read_fd, write_fd)) = pipe() else {
        warn!("pipe() failed for clipboard read");
        return;
    };
    set_nonblocking(&read_fd);
    set_nonblocking(&write_fd);
    handle.send(mime.clone(), write_fd);

    let mut buf = Vec::new();
    let source = Generic::new(read_fd, Interest::READ, Mode::Level);
    let _ = state
        .loop_handle
        .insert_source(source, move |_ready, fd, comp_state| {
            let mut chunk = [0u8; 8192];
            loop {
                match read(fd.as_fd(), &mut chunk) {
                    Ok(0) => {
                        if comp_state.clipboard.selection_gen == sel_gen {
                            comp_state.clipboard.cached_fallback =
                                Some((mime.clone(), buf.clone()));
                            comp_state
                                .events
                                .on_clipboard(mime.clone(), std::mem::take(&mut buf));
                        }
                        return Ok(PostAction::Remove);
                    }
                    Ok(n) => {
                        let remaining = MAX_CLIPBOARD_BYTES.saturating_sub(buf.len());
                        if remaining == 0 {
                            return Ok(PostAction::Remove);
                        }
                        buf.extend_from_slice(&chunk[..n.min(remaining)]);
                    }
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                        return Ok(PostAction::Continue);
                    }
                    Err(_) => return Ok(PostAction::Remove),
                }
            }
        });
}

// ---------------------------------------------------------------------------
// wl_data_device_manager (v3)
// ---------------------------------------------------------------------------

impl GlobalDispatch<WlDataDeviceManager, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlDataDeviceManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlDataDeviceManager, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device_manager::Request::CreateDataSource { id } => {
                let sid = DataSourceId(state.alloc_id());
                let res = data_init.init(id, sid);
                state.clipboard.sources.insert(
                    sid,
                    DataSourceData {
                        client_id: client.id(),
                        handle: SourceHandle::Core(res),
                        mime_types: Vec::new(),
                        dnd_actions: DndAction::Copy,
                    },
                );
            }
            wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                let dev = data_init.init(id, ());
                state.clipboard.core_devices.push(dev.clone());
                if let Some(focused_sid) = state.seat.keyboard_focus
                    && state
                        .surfaces
                        .get(&focused_sid)
                        .is_some_and(|s| s.client_id == client.id())
                {
                    let mimes = state.clipboard.current_mimes();
                    send_core_offer(state, &dev, &mimes);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WlDataDevice,
        request: wl_data_device::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device::Request::SetSelection { source, .. } => {
                let sid = source.and_then(|s| s.data::<DataSourceId>().copied());
                set_client_selection(state, sid);
            }
            wl_data_device::Request::StartDrag {
                source,
                origin,
                icon,
                ..
            } => {
                let Some(origin_sid) = surface_id(&origin) else {
                    if let Some(src) = source
                        && src.is_alive()
                    {
                        src.cancelled();
                    }
                    return;
                };
                let src_id = source.and_then(|s| s.data::<DataSourceId>().copied());
                let icon_sid = icon.and_then(|s| surface_id(&s));
                dnd::start_drag(state, client.id(), src_id, origin_sid, icon_sid);
            }
            wl_data_device::Request::Release => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &WlDataDevice, _data: &()) {
        state.clipboard.core_devices.retain(|d| d != resource);
    }
}

impl Dispatch<WlDataSource, DataSourceId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlDataSource,
        request: wl_data_source::Request,
        sid: &DataSourceId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_source::Request::Offer { mime_type } => {
                if let Some(src) = state.clipboard.sources.get_mut(sid) {
                    src.mime_types.push(mime_type);
                }
            }
            wl_data_source::Request::SetActions { dnd_actions } => {
                if let Ok(actions) = dnd_actions.into_result()
                    && let Some(src) = state.clipboard.sources.get_mut(sid)
                {
                    src.dnd_actions = actions;
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &WlDataSource,
        sid: &DataSourceId,
    ) {
        state.clipboard.sources.remove(sid);
    }
}

impl Dispatch<WlDataOffer, DataOfferId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlDataOffer,
        request: wl_data_offer::Request,
        oid: &DataOfferId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_offer::Request::Accept { mime_type, .. } => {
                dnd::handle_offer_accept(state, *oid, mime_type);
            }
            wl_data_offer::Request::Receive { mime_type, fd } => {
                if let Err(fd) = dnd::handle_offer_receive(state, *oid, mime_type.clone(), fd) {
                    handle_offer_receive(state, mime_type, fd);
                }
            }
            wl_data_offer::Request::SetActions {
                dnd_actions,
                preferred_action,
            } => {
                if let (Ok(actions), Ok(preferred)) =
                    (dnd_actions.into_result(), preferred_action.into_result())
                {
                    dnd::handle_offer_set_actions(state, *oid, actions, preferred);
                }
            }
            wl_data_offer::Request::Finish => dnd::handle_offer_finish(state, *oid),
            wl_data_offer::Request::Destroy => {}
            _ => {}
        }
    }
}
