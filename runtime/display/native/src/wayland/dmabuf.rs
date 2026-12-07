//! Android zero-copy `zwp_linux_dmabuf_v1` v4 with `AHardwareBuffer_isSupported` dual-tranche
//! format feedback and `(st_dev, st_ino) -> GpuRegistry` `ColorBuffer` refcounting.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use log::warn;
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1::{self, Flags as DmabufFlags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, TrancheFlags, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_server::{
    Client, DataInit, DisplayHandle, New, Resource, WEnum,
    backend::ClientId,
    protocol::wl_buffer::{self, WlBuffer},
};

use crate::pixel::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFormatSet, dmabuf_max_planes,
    dmabuf_plane0_min_stride,
};

use super::shm::create_sealed_memfd;
use super::state::CompositorState;

pub struct DmabufGlobalData;

pub struct DmabufFeedbackUserData;

#[derive(Default)]
struct DmabufPlane {
    fd: Option<OwnedFd>,
    offset: u32,
    stride: u32,
    modifier: u64,
}

#[derive(Default)]
struct DmabufParamsInner {
    planes: [Option<DmabufPlane>; 4],
    used: bool,
}

pub struct DmabufParamsUserData(Mutex<DmabufParamsInner>);

#[derive(Clone, Copy, Debug)]
pub struct DmabufBufferData {
    pub cb_handle: u32,
    pub width: i32,
    pub height: i32,
    pub drm_fourcc: u32,
    pub y_invert: bool,
}

impl DmabufBufferData {
    fn invalid() -> Self {
        Self {
            cb_handle: 0,
            width: 0,
            height: 0,
            drm_fourcc: 0,
            y_invert: false,
        }
    }
}

fn linux_render_node_dev() -> Vec<u8> {
    // `/dev/dri/renderD128` has Linux major 226, minor 128.
    let maj: u64 = 226;
    let min: u64 = 128;
    let dev: u64 =
        ((maj & 0xfff) << 8) | (min & 0xff) | ((min & !0xff) << 12) | ((maj & !0xfff) << 32);
    dev.to_ne_bytes().to_vec()
}

fn send_dmabuf_feedback(feedback: &ZwpLinuxDmabufFeedbackV1, formats: &DmabufFormatSet) {
    let total = formats.scanout_formats.len() + formats.linear_formats.len();
    let mut table = Vec::with_capacity(total * 16);
    let mut scanout_indices = Vec::with_capacity(formats.scanout_formats.len() * 2);
    let mut linear_indices = Vec::with_capacity(formats.linear_formats.len() * 2);
    let mut idx = 0u16;

    // Tranche 0: hardware scanout-capable tiled/compressed buffers (implicit AHB modifier).
    for &fourcc in &formats.scanout_formats {
        table.extend_from_slice(&fourcc.to_le_bytes());
        table.extend_from_slice(&0u32.to_le_bytes());
        table.extend_from_slice(&DRM_FORMAT_MOD_INVALID.to_le_bytes());
        scanout_indices.extend_from_slice(&idx.to_ne_bytes());
        idx = idx.saturating_add(1);
    }
    // Tranche 1: linear fallback for CPU-mapped / explicit-linear clients.
    for &fourcc in &formats.linear_formats {
        table.extend_from_slice(&fourcc.to_le_bytes());
        table.extend_from_slice(&0u32.to_le_bytes());
        table.extend_from_slice(&DRM_FORMAT_MOD_LINEAR.to_le_bytes());
        linear_indices.extend_from_slice(&idx.to_ne_bytes());
        idx = idx.saturating_add(1);
    }

    let Ok(table_fd) = create_sealed_memfd("dmabuf-formats", &table) else {
        warn!("failed to create dmabuf format_table memfd");
        return;
    };
    let dev = linux_render_node_dev();
    feedback.main_device(dev.clone());
    feedback.format_table(table_fd.as_fd(), table.len() as u32);
    if !scanout_indices.is_empty() {
        feedback.tranche_target_device(dev.clone());
        feedback.tranche_flags(TrancheFlags::Scanout);
        feedback.tranche_formats(scanout_indices);
        feedback.tranche_done();
    }
    if !linear_indices.is_empty() {
        feedback.tranche_target_device(dev);
        feedback.tranche_flags(TrancheFlags::empty());
        feedback.tranche_formats(linear_indices);
        feedback.tranche_done();
    }
    feedback.done();
}

// ---------------------------------------------------------------------------
// Dispatch2: zwp_linux_dmabuf_v1 (v4) / feedback / buffer_params / wl_buffer
// ---------------------------------------------------------------------------

impl GlobalDispatch2<ZwpLinuxDmabufV1, CompositorState> for DmabufGlobalData {
    fn bind(
        &self,
        state: &mut CompositorState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpLinuxDmabufV1>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let dmabuf = data_init.init(resource, DmabufGlobalData);
        if dmabuf.version() < 4 {
            let inv_hi = (DRM_FORMAT_MOD_INVALID >> 32) as u32;
            let inv_lo = DRM_FORMAT_MOD_INVALID as u32;
            for fourcc in state.dmabuf_formats.all_unique_formats() {
                dmabuf.format(fourcc);
                if dmabuf.version() >= 3 {
                    if state.dmabuf_formats.scanout_formats.contains(&fourcc) {
                        dmabuf.modifier(fourcc, inv_hi, inv_lo);
                    }
                    if state.dmabuf_formats.linear_formats.contains(&fourcc) {
                        dmabuf.modifier(fourcc, 0, 0);
                    }
                }
            }
        }
    }
}

impl Dispatch2<ZwpLinuxDmabufV1, CompositorState> for DmabufGlobalData {
    fn request(
        &self,
        state: &mut CompositorState,
        _client: &Client,
        _resource: &ZwpLinuxDmabufV1,
        request: zwp_linux_dmabuf_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            zwp_linux_dmabuf_v1::Request::CreateParams { params_id } => {
                data_init.init(params_id, DmabufParamsUserData(Mutex::default()));
            }
            zwp_linux_dmabuf_v1::Request::GetDefaultFeedback { id }
            | zwp_linux_dmabuf_v1::Request::GetSurfaceFeedback { id, .. } => {
                let fb = data_init.init(id, DmabufFeedbackUserData);
                send_dmabuf_feedback(&fb, &state.dmabuf_formats);
            }
            zwp_linux_dmabuf_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch2<ZwpLinuxDmabufFeedbackV1, CompositorState> for DmabufFeedbackUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &ZwpLinuxDmabufFeedbackV1,
        _request: zwp_linux_dmabuf_feedback_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
    }
}

impl Dispatch2<ZwpLinuxBufferParamsV1, CompositorState> for DmabufParamsUserData {
    fn request(
        &self,
        state: &mut CompositorState,
        client: &Client,
        resource: &ZwpLinuxBufferParamsV1,
        request: zwp_linux_buffer_params_v1::Request,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        match request {
            zwp_linux_buffer_params_v1::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => handle_add_plane(
                &self.0,
                resource,
                fd,
                plane_idx,
                offset,
                stride,
                (u64::from(modifier_hi) << 32) | u64::from(modifier_lo),
            ),
            zwp_linux_buffer_params_v1::Request::Create {
                width,
                height,
                format,
                flags,
            } => handle_create_dmabuf(
                state, client, resource, &self.0, dh, width, height, format, flags,
            ),
            zwp_linux_buffer_params_v1::Request::CreateImmed {
                buffer_id: new_buf,
                width,
                height,
                format,
                flags,
            } => handle_create_immed_dmabuf(
                state, resource, &self.0, new_buf, width, height, format, flags, data_init,
            ),
            zwp_linux_buffer_params_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_create_dmabuf(
    state: &mut CompositorState,
    client: &Client,
    resource: &ZwpLinuxBufferParamsV1,
    params_lock: &Mutex<DmabufParamsInner>,
    dh: &DisplayHandle,
    width: i32,
    height: i32,
    format: u32,
    flags: WEnum<DmabufFlags>,
) {
    let buf_data = match validate_and_import_dmabuf(
        state,
        resource,
        params_lock,
        width,
        height,
        format,
        flags,
    ) {
        Ok(data) => data,
        Err(DmabufImportError::Failed) => {
            resource.failed();
            return;
        }
        Err(DmabufImportError::ProtocolErrorPosted) => return,
    };
    match client.create_resource::<WlBuffer, DmabufBufferData, CompositorState>(dh, 1, buf_data) {
        Ok(buf) => {
            state.track_dmabuf_cb_added(buf_data.cb_handle);
            resource.created(&buf);
        }
        Err(err) => {
            warn!("create_resource(wl_buffer) for dmabuf failed: {err}");
            state.defer_close_cb(buf_data.cb_handle);
            resource.failed();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_create_immed_dmabuf(
    state: &mut CompositorState,
    resource: &ZwpLinuxBufferParamsV1,
    params_lock: &Mutex<DmabufParamsInner>,
    new_buf: New<WlBuffer>,
    width: i32,
    height: i32,
    format: u32,
    flags: WEnum<DmabufFlags>,
    data_init: &mut DataInit<'_, CompositorState>,
) {
    let buf_data = match validate_and_import_dmabuf(
        state,
        resource,
        params_lock,
        width,
        height,
        format,
        flags,
    ) {
        Ok(data) => data,
        Err(DmabufImportError::Failed) => {
            resource.post_error(
                zwp_linux_buffer_params_v1::Error::InvalidWlBuffer,
                "dmabuf import failed in create_immed",
            );
            data_init.init(new_buf, DmabufBufferData::invalid());
            return;
        }
        Err(DmabufImportError::ProtocolErrorPosted) => {
            data_init.init(new_buf, DmabufBufferData::invalid());
            return;
        }
    };
    state.track_dmabuf_cb_added(buf_data.cb_handle);
    data_init.init(new_buf, buf_data);
}

impl Dispatch2<WlBuffer, CompositorState> for DmabufBufferData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WlBuffer,
        _request: wl_buffer::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
    }

    fn destroyed(&self, state: &mut CompositorState, _client: ClientId, _resource: &WlBuffer) {
        if self.cb_handle != 0 {
            if state.track_dmabuf_cb_removed(self.cb_handle) > 0 {
                // Another live `wl_buffer` still holds an `open_color_buffer` refcount for this
                // handle, so releasing this destroyed buffer's refcount immediately is safe.
                state.backend.close_color_buffer(self.cb_handle);
            } else {
                state.defer_close_cb(self.cb_handle);
            }
        }
    }
}

fn handle_add_plane(
    params_lock: &Mutex<DmabufParamsInner>,
    resource: &ZwpLinuxBufferParamsV1,
    fd: OwnedFd,
    plane_idx: u32,
    offset: u32,
    stride: u32,
    modifier: u64,
) {
    let mut params = params_lock.lock().unwrap();
    let idx = plane_idx as usize;
    if idx >= params.planes.len() {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::PlaneIdx,
            format!("plane_idx {plane_idx} out of range"),
        );
        return;
    }
    if params.planes[idx].is_some() {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::PlaneSet,
            format!("plane {plane_idx} already set"),
        );
        return;
    }
    params.planes[idx] = Some(DmabufPlane {
        fd: Some(fd),
        offset,
        stride,
        modifier,
    });
}

enum DmabufImportError {
    Failed,
    ProtocolErrorPosted,
}

fn validate_and_import_dmabuf(
    state: &mut CompositorState,
    resource: &ZwpLinuxBufferParamsV1,
    params_lock: &Mutex<DmabufParamsInner>,
    width: i32,
    height: i32,
    format: u32,
    flags: WEnum<DmabufFlags>,
) -> Result<DmabufBufferData, DmabufImportError> {
    let mut params = params_lock.lock().unwrap();
    if params.used {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::AlreadyUsed,
            "dmabuf params already used",
        );
        return Err(DmabufImportError::ProtocolErrorPosted);
    }
    params.used = true;
    if width <= 0 || height <= 0 {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::InvalidDimensions,
            format!("invalid dmabuf dimensions {width}x{height}"),
        );
        return Err(DmabufImportError::ProtocolErrorPosted);
    }
    if !state.dmabuf_formats.is_supported(format) {
        return Err(DmabufImportError::Failed);
    }
    let max_planes = dmabuf_max_planes(format);
    if params.planes[max_planes..].iter().any(Option::is_some) {
        return Err(DmabufImportError::Failed);
    }
    let plane0 = params.planes[0].take().ok_or(DmabufImportError::Failed)?;
    let min_stride =
        dmabuf_plane0_min_stride(format, width as u32).ok_or(DmabufImportError::Failed)?;
    if plane0.offset != 0
        || plane0.stride < min_stride
        || (plane0.modifier != DRM_FORMAT_MOD_LINEAR && plane0.modifier != DRM_FORMAT_MOD_INVALID)
    {
        return Err(DmabufImportError::Failed);
    }
    let modifier = plane0.modifier;
    let fd0 = plane0.fd.ok_or(DmabufImportError::Failed)?;
    let cb_handle = state
        .gpu_registry
        .lookup_fd(fd0.as_fd())
        .ok_or(DmabufImportError::Failed)?;
    for extra in &mut params.planes[1..max_planes] {
        if let Some(p) = extra.take() {
            if p.modifier != modifier {
                return Err(DmabufImportError::Failed);
            }
            let extra_fd = p.fd.ok_or(DmabufImportError::Failed)?;
            let extra_cb = state
                .gpu_registry
                .lookup_fd(extra_fd.as_fd())
                .ok_or(DmabufImportError::Failed)?;
            if extra_cb != cb_handle {
                return Err(DmabufImportError::Failed);
            }
        }
    }
    if !state.backend.open_color_buffer(cb_handle) {
        warn!("open_color_buffer({cb_handle}) failed during dmabuf import");
        return Err(DmabufImportError::Failed);
    }
    let y_invert = flags
        .into_result()
        .is_ok_and(|f| f.contains(DmabufFlags::YInvert));
    Ok(DmabufBufferData {
        cb_handle,
        width,
        height,
        drm_fourcc: format,
        y_invert,
    })
}
