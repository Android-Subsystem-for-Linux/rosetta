//! `zwp_linux_dmabuf_v1` v4 (with `GpuRegistry` lookup and `ColorBuffer` refcounting)
//! and `wp_single_pixel_buffer_manager_v1` v1.

use std::os::fd::AsFd;

use log::warn;
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1::{self, Flags as DmabufFlags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, TrancheFlags, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1::{
    self, WpSinglePixelBufferManagerV1,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    protocol::wl_buffer::WlBuffer,
};

use crate::pixel::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufFormatSet, dmabuf_max_planes,
    dmabuf_plane0_min_stride,
};

use super::buffer::{
    BufferData, BufferId, BufferKind, DmabufParamsData, DmabufParamsId, DmabufPlane,
    create_sealed_memfd,
};
use super::state::CompositorState;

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
// zwp_linux_dmabuf_v1 (v4)
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwpLinuxDmabufV1, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpLinuxDmabufV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let dmabuf = data_init.init(resource, ());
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

impl Dispatch<ZwpLinuxDmabufV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpLinuxDmabufV1,
        request: zwp_linux_dmabuf_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_linux_dmabuf_v1::Request::CreateParams { params_id } => {
                let pid = DmabufParamsId(state.alloc_id());
                data_init.init(params_id, pid);
                state
                    .buffers
                    .dmabuf_params
                    .insert(pid, DmabufParamsData::default());
            }
            zwp_linux_dmabuf_v1::Request::GetDefaultFeedback { id }
            | zwp_linux_dmabuf_v1::Request::GetSurfaceFeedback { id, .. } => {
                let fb = data_init.init(id, ());
                send_dmabuf_feedback(&fb, &state.dmabuf_formats);
            }
            zwp_linux_dmabuf_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpLinuxDmabufFeedbackV1,
        _request: zwp_linux_dmabuf_feedback_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, DmabufParamsId> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpLinuxBufferParamsV1,
        request: zwp_linux_buffer_params_v1::Request,
        params_id: &DmabufParamsId,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_linux_buffer_params_v1::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                let Some(params) = state.buffers.dmabuf_params.get_mut(params_id) else {
                    return;
                };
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
                let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
                params.planes[idx] = Some(DmabufPlane {
                    fd: Some(fd),
                    offset,
                    stride,
                    modifier,
                });
            }
            zwp_linux_buffer_params_v1::Request::Create {
                width,
                height,
                format,
                flags,
            } => {
                let Some(kind) = validate_and_import_dmabuf(
                    state, resource, *params_id, width, height, format, flags,
                ) else {
                    resource.failed();
                    return;
                };
                let bid = BufferId(state.alloc_id());
                match client.create_resource::<WlBuffer, BufferId, CompositorState>(dh, 1, bid) {
                    Ok(buf) => {
                        resource.created(&buf);
                        state.buffers.buffers.insert(
                            bid,
                            BufferData {
                                resource: buf,
                                kind,
                            },
                        );
                    }
                    Err(err) => {
                        warn!("create_resource(wl_buffer) for dmabuf failed: {err}");
                        if let BufferKind::Dmabuf { cb_handle, .. } = kind {
                            state.defer_close_cb(cb_handle);
                        }
                        resource.failed();
                    }
                }
            }
            zwp_linux_buffer_params_v1::Request::CreateImmed {
                buffer_id: new_buf,
                width,
                height,
                format,
                flags,
            } => {
                let Some(kind) = validate_and_import_dmabuf(
                    state, resource, *params_id, width, height, format, flags,
                ) else {
                    resource.post_error(
                        zwp_linux_buffer_params_v1::Error::InvalidWlBuffer,
                        "dmabuf import failed in create_immed",
                    );
                    data_init.init(new_buf, BufferId(0));
                    return;
                };
                let bid = BufferId(state.alloc_id());
                let buf = data_init.init(new_buf, bid);
                state.buffers.buffers.insert(
                    bid,
                    BufferData {
                        resource: buf,
                        kind,
                    },
                );
            }
            zwp_linux_buffer_params_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpLinuxBufferParamsV1,
        params_id: &DmabufParamsId,
    ) {
        state.buffers.dmabuf_params.remove(params_id);
    }
}

fn validate_and_import_dmabuf(
    state: &mut CompositorState,
    resource: &ZwpLinuxBufferParamsV1,
    params_id: DmabufParamsId,
    width: i32,
    height: i32,
    format: u32,
    flags: wayland_server::WEnum<DmabufFlags>,
) -> Option<BufferKind> {
    let params = state.buffers.dmabuf_params.get_mut(&params_id)?;
    if params.used {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::AlreadyUsed,
            "dmabuf params already used",
        );
        return None;
    }
    params.used = true;
    if width <= 0 || height <= 0 {
        resource.post_error(
            zwp_linux_buffer_params_v1::Error::InvalidDimensions,
            format!("invalid dmabuf dimensions {width}x{height}"),
        );
        return None;
    }
    if !state.dmabuf_formats.is_supported(format) {
        return None;
    }
    let max_planes = dmabuf_max_planes(format);
    if params.planes[max_planes..].iter().any(Option::is_some) {
        return None;
    }
    let plane0 = params.planes[0].take()?;
    let min_stride = dmabuf_plane0_min_stride(format, width as u32)?;
    if plane0.offset != 0
        || plane0.stride < min_stride
        || (plane0.modifier != DRM_FORMAT_MOD_LINEAR && plane0.modifier != DRM_FORMAT_MOD_INVALID)
    {
        return None;
    }
    let modifier = plane0.modifier;
    let fd0 = plane0.fd?;
    let cb_handle = state.gpu_registry.lookup_fd(fd0.as_fd())?;
    for extra in &mut params.planes[1..max_planes] {
        if let Some(p) = extra.take() {
            if p.modifier != modifier {
                return None;
            }
            if let Some(extra_fd) = p.fd
                && let Some(extra_cb) = state.gpu_registry.lookup_fd(extra_fd.as_fd())
                && extra_cb != cb_handle
            {
                return None;
            }
        }
    }
    if !state.backend.open_color_buffer(cb_handle) {
        warn!("open_color_buffer({cb_handle}) failed during dmabuf import");
        return None;
    }
    let y_invert = flags
        .into_result()
        .is_ok_and(|f| f.contains(DmabufFlags::YInvert));
    Some(BufferKind::Dmabuf {
        cb_handle,
        width,
        height,
        drm_fourcc: format,
        y_invert,
    })
}

// ---------------------------------------------------------------------------
// wp_single_pixel_buffer_manager_v1
// ---------------------------------------------------------------------------

impl GlobalDispatch<WpSinglePixelBufferManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpSinglePixelBufferManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpSinglePixelBufferManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpSinglePixelBufferManagerV1,
        request: wp_single_pixel_buffer_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_single_pixel_buffer_manager_v1::Request::CreateU32RgbaBuffer { id, r, g, b, a } =
            request
        {
            let bid = BufferId(state.alloc_id());
            let buf = data_init.init(id, bid);
            let to_u8 = |v: u32| {
                ((u64::from(v) * 255 + (u64::from(u32::MAX) / 2)) / u64::from(u32::MAX)) as u8
            };
            state.buffers.buffers.insert(
                bid,
                BufferData {
                    resource: buf,
                    kind: BufferKind::SinglePixel {
                        r: to_u8(r),
                        g: to_u8(g),
                        b: to_u8(b),
                        a: to_u8(a),
                    },
                },
            );
        }
    }
}
