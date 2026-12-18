//! ASL Kumquat extension opcodes (`0x400..0x404`): DRM timeline syncobj management
//! and host graphics/video capability probing, executed completely outside `VirtioGpuFrontend`.

use std::collections::VecDeque;
use std::mem::size_of;
use std::os::fd::{FromRawFd, OwnedFd};

use magma_gpu::protocols::kumquat_gpu_protocol::kumquat_gpu_protocol_ctrl_hdr;
use magma_gpu::util::{IntoRawDescriptor, OwnedDescriptor, Reader};
use rustix::event::{EventfdFlags, eventfd};
use rustix::io::fcntl_dupfd_cloexec;

use crate::kumquat::GpuState;
use crate::kumquat_client::ClientConnection;
use crate::stream_renderer::GfxstreamRenderer;

// ASL extension wire opcodes (disjoint from upstream magma-gpu 0x100..0x2ff / 0x3000..0x30ff).
pub(crate) const KUMQUAT_CMD_SYNC_CREATE: u32 = 0x400;
pub(crate) const KUMQUAT_CMD_SYNC_DESTROY: u32 = 0x401;
pub(crate) const KUMQUAT_CMD_SYNC_SIGNAL_POINT: u32 = 0x402;
pub(crate) const KUMQUAT_CMD_SYNC_EXPORT_POINT: u32 = 0x403;
pub(crate) const KUMQUAT_CMD_QUERY_HOST_CAPS: u32 = 0x404;
pub(crate) const KUMQUAT_CMD_ASG_ATTACH_WAKE: u32 = 0x405;

const KUMQUAT_RESP_SYNC_CREATE: u32 = 0x3400;
const KUMQUAT_RESP_SYNC_EXPORT_POINT: u32 = 0x3403;
const KUMQUAT_RESP_HOST_CAPS: u32 = 0x3404;
const KUMQUAT_RESP_ASG_ATTACH_WAKE: u32 = 0x3405;

pub(crate) const HOST_CAP_GLES: u32 = 1 << 0;
pub(crate) const HOST_CAP_VULKAN: u32 = 1 << 1;
pub(crate) const HOST_CAP_ZINK: u32 = 1 << 2;
pub(crate) const HOST_CAP_VIDEO_DECODE: u32 = 1 << 3;

const SYNC_CREATE_FLAG_SIGNALED: u32 = 1 << 0;
const SYNC_SIGNAL_FLAG_RESET: u32 = 1 << 0;

const SYNC_EXPORT_STATUS_SIGNALED: u32 = 0;
const SYNC_EXPORT_STATUS_HAS_FD: u32 = 1;
const SYNC_EXPORT_STATUS_UNAVAILABLE: u32 = 2;

pub(crate) fn dispatch_extension_opcode(
    conn: &mut ClientConnection,
    gpu: &GpuState,
    hdr: kumquat_gpu_protocol_ctrl_hdr,
    reader: &mut Reader<'_>,
    descriptors: &mut VecDeque<OwnedDescriptor>,
) -> Result<bool, String> {
    match hdr.type_ {
        KUMQUAT_CMD_SYNC_CREATE => {
            reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
            let signaled = hdr.payload & SYNC_CREATE_FLAG_SIGNALED != 0;
            let (syncobj_id, carrier_fd, notify_fd) = gpu.syncobjs.create(signaled)?;
            conn.send_ctrl(
                KUMQUAT_RESP_SYNC_CREATE,
                syncobj_id,
                vec![
                    OwnedDescriptor::from(carrier_fd),
                    OwnedDescriptor::from(notify_fd),
                ],
            )?;
            Ok(true)
        }
        KUMQUAT_CMD_SYNC_DESTROY => {
            reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
            gpu.syncobjs.remove(hdr.payload);
            Ok(true)
        }
        KUMQUAT_CMD_SYNC_SIGNAL_POINT => {
            handle_sync_signal_point(gpu, reader, descriptors)?;
            Ok(true)
        }
        KUMQUAT_CMD_SYNC_EXPORT_POINT => {
            let mut req = [0u8; 24];
            reader
                .read_exact(&mut req)
                .map_err(|e| format!("kumquat sync_export_point: {e}"))?;
            let syncobj_id = u32::from_le_bytes(req[8..12].try_into().unwrap());
            let point = u64::from_le_bytes(req[16..24].try_into().unwrap());
            handle_sync_export_point(conn, gpu, syncobj_id, point)?;
            Ok(true)
        }
        KUMQUAT_CMD_QUERY_HOST_CAPS => {
            reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
            conn.send_ctrl(KUMQUAT_RESP_HOST_CAPS, gpu.host_caps, Vec::new())?;
            Ok(true)
        }
        KUMQUAT_CMD_ASG_ATTACH_WAKE => {
            let mut req = [0u8; 16];
            reader
                .read_exact(&mut req)
                .map_err(|e| format!("kumquat asg_attach_wake: {e}"))?;
            let ctx_id = u32::from_le_bytes(req[4..8].try_into().unwrap());
            let res_id = u32::from_le_bytes(req[8..12].try_into().unwrap());
            handle_asg_attach_wake(conn, gpu, ctx_id, res_id)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn handle_sync_signal_point(
    gpu: &GpuState,
    reader: &mut Reader<'_>,
    descriptors: &mut VecDeque<OwnedDescriptor>,
) -> Result<(), String> {
    let mut req = [0u8; 24];
    reader
        .read_exact(&mut req)
        .map_err(|e| format!("kumquat sync_signal_point: {e}"))?;
    let flags = u32::from_le_bytes(req[4..8].try_into().unwrap());
    let syncobj_id = u32::from_le_bytes(req[8..12].try_into().unwrap());
    let has_fence = u32::from_le_bytes(req[12..16].try_into().unwrap());
    let point = u64::from_le_bytes(req[16..24].try_into().unwrap());
    let fence_fd = if has_fence != 0 {
        let desc = descriptors
            .pop_front()
            .ok_or_else(|| "sync_signal_point missing fence fd".to_string())?;
        // SAFETY: `into_raw_descriptor` transfers ownership of the valid raw fd out of `OwnedDescriptor`.
        Some(unsafe { OwnedFd::from_raw_fd(desc.into_raw_descriptor()) })
    } else {
        None
    };
    if let Some(syncobj) = gpu.syncobjs.lookup_id(syncobj_id) {
        if flags & SYNC_SIGNAL_FLAG_RESET != 0 {
            syncobj.reset();
        } else {
            syncobj.signal_point(point, fence_fd);
        }
    }
    Ok(())
}

fn handle_sync_export_point(
    conn: &mut ClientConnection,
    gpu: &GpuState,
    syncobj_id: u32,
    point: u64,
) -> Result<(), String> {
    let Some(syncobj) = gpu.syncobjs.lookup_id(syncobj_id) else {
        return conn.send_ctrl(
            KUMQUAT_RESP_SYNC_EXPORT_POINT,
            SYNC_EXPORT_STATUS_UNAVAILABLE,
            Vec::new(),
        );
    };
    match syncobj.export_point_fd(point) {
        Ok(None) => conn.send_ctrl(
            KUMQUAT_RESP_SYNC_EXPORT_POINT,
            SYNC_EXPORT_STATUS_SIGNALED,
            Vec::new(),
        ),
        Ok(Some(fd)) => conn.send_ctrl(
            KUMQUAT_RESP_SYNC_EXPORT_POINT,
            SYNC_EXPORT_STATUS_HAS_FD,
            vec![OwnedDescriptor::from(fd)],
        ),
        Err(_) => conn.send_ctrl(
            KUMQUAT_RESP_SYNC_EXPORT_POINT,
            SYNC_EXPORT_STATUS_UNAVAILABLE,
            Vec::new(),
        ),
    }
}

fn handle_asg_attach_wake(
    conn: &mut ClientConnection,
    gpu: &GpuState,
    ctx_id: u32,
    res_id: u32,
) -> Result<(), String> {
    conn.ensure_owned_context(ctx_id, "asg_attach_wake")?;
    let wake_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
        .map_err(|e| format!("asg_attach_wake eventfd: {e}"))?;
    let host_fd =
        fcntl_dupfd_cloexec(&wake_fd, 0).map_err(|e| format!("asg_attach_wake dup: {e}"))?;
    match GfxstreamRenderer::asg_set_guest_notify_fd(ctx_id, res_id, host_fd) {
        Ok(()) => {
            // Runs right after `GFXSTREAM_CONTEXT_CREATE` once the new ASG `RenderThread`
            // is live and has set its thread name.
            gpu.notify_render_threads_changed();
            conn.send_ctrl(
                KUMQUAT_RESP_ASG_ATTACH_WAKE,
                0,
                vec![OwnedDescriptor::from(wake_fd)],
            )
        }
        Err(_) => conn.send_ctrl(KUMQUAT_RESP_ASG_ATTACH_WAKE, 1, Vec::new()),
    }
}
