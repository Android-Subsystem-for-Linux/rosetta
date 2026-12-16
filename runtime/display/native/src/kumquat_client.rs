//! Per-connection Kumquat wire protocol handlers operating on shared `GpuState`.
//!
//! Speaks standard `magma-gpu` Kumquat opcodes (`0x101..0x207`) plus Rosetta's DRM syncobj
//! and host capability opcodes (`0x400..0x404`) directly over `magma_gpu::util::Tube`.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;

use log::{debug, warn};
use magma_gpu::protocols::kumquat_gpu_protocol::*;
use magma_gpu::util::{
    AsBorrowedDescriptor, Error as MagmaError, EventSignaler, Handle as MagmaHandle,
    MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF, MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
    MAGMA_GPU_HANDLE_TYPE_SIGNAL_EVENT_FD, MAGMA_MAP_ACCESS_RW, MAGMA_MAP_CACHE_CACHED,
    MemoryMapping, OwnedDescriptor, Reader, SharedMemory, Tube, Writer, create_event_pair,
};

use crate::kumquat::{GpuState, TrackedResource};
use crate::kumquat_sync::dispatch_extension_opcode;
use crate::stream_renderer::{
    FLAG_FENCE, FLAG_FENCE_SHAREABLE, GfxstreamRenderer, ResourceCreateArgs,
    STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD, StreamBox, StreamCreateBlob, StreamFence, StreamHandle,
    TransferRequest,
};
use crate::syncobj_registry::SyncobjRegistry;

pub(crate) const MAX_COMMAND_SIZE: usize = 4096;
const MAX_SUBMIT_IN_FENCES: usize = 64;
// Matches `GFXSTREAM_CONTEXT_PING` in `3rdparty/gfxstream/host/virtgpu_gfxstream_protocol.h`.
const GFXSTREAM_CONTEXT_PING: u32 = 0x1002;

fn is_unlocked_context_ping(need_fence: bool, in_handles: &[StreamHandle], cmd_buf: &[u8]) -> bool {
    !need_fence
        && in_handles.is_empty()
        && cmd_buf.len() >= 4
        && u32::from_le_bytes([cmd_buf[0], cmd_buf[1], cmd_buf[2], cmd_buf[3]])
            == GFXSTREAM_CONTEXT_PING
}

macro_rules! send_obj {
    ($conn:expr, $cmd:expr, $fds:expr) => {{
        let mut writer = Writer::new(&mut $conn.write_buf);
        writer
            .write_obj($cmd)
            .map_err(|e| format!("kumquat encode cmd: {e}"))?;
        let len = writer.bytes_written();
        $conn.send_bytes(&$conn.write_buf[..len], $fds)
    }};
}

macro_rules! send_obj_with_data {
    ($conn:expr, $cmd:expr, $data:expr) => {{
        let mut writer = Writer::new(&mut $conn.write_buf);
        writer
            .write_obj($cmd)
            .map_err(|e| format!("kumquat encode cmd: {e}"))?;
        writer
            .write_all($data)
            .map_err(|e| format!("kumquat encode data: {e}"))?;
        let len = writer.bytes_written();
        $conn.send_bytes(&$conn.write_buf[..len], Vec::new())
    }};
}

pub(crate) struct ClientConnection {
    tube: Tube,
    write_buf: [u8; MAX_COMMAND_SIZE],
    pub(crate) contexts: BTreeSet<u32>,
    pub(crate) owned_syncobjs: BTreeSet<u32>,
    syncobjs: Arc<SyncobjRegistry>,
}

impl Drop for ClientConnection {
    fn drop(&mut self) {
        for &syncobj_id in &self.owned_syncobjs {
            self.syncobjs.remove(syncobj_id);
        }
    }
}

impl ClientConnection {
    pub(crate) fn new(tube: Tube, syncobjs: Arc<SyncobjRegistry>) -> Self {
        Self {
            tube,
            write_buf: [0; MAX_COMMAND_SIZE],
            contexts: BTreeSet::new(),
            owned_syncobjs: BTreeSet::new(),
            syncobjs,
        }
    }

    fn ensure_owned_context(&self, ctx_id: u32, op: &str) -> Result<(), String> {
        if self.contexts.contains(&ctx_id) {
            Ok(())
        } else {
            Err(format!("kumquat {op}: unowned ctx_id {ctx_id}"))
        }
    }

    pub(crate) fn as_borrowed_descriptor(&self) -> &OwnedDescriptor {
        self.tube.as_borrowed_descriptor()
    }

    fn send_bytes(&self, data: &[u8], descriptors: Vec<OwnedDescriptor>) -> Result<(), String> {
        self.tube
            .send(data, descriptors)
            .map(|_| ())
            .map_err(|e| format!("kumquat send: {e}"))
    }

    pub(crate) fn send_ctrl(
        &mut self,
        type_: u32,
        payload: u32,
        fds: Vec<OwnedDescriptor>,
    ) -> Result<(), String> {
        send_obj!(self, kumquat_gpu_protocol_ctrl_hdr { type_, payload }, fds)
    }

    pub(crate) fn process_messages(
        &mut self,
        gpu: &GpuState,
        read_buf: &mut [u8; MAX_COMMAND_SIZE],
        cmd_buf: &mut [u8; MAX_COMMAND_SIZE],
    ) -> Result<bool, String> {
        let (bytes_read, descriptor_vec) = self
            .tube
            .receive(read_buf)
            .map_err(|e| format!("kumquat read: {e}"))?;
        if bytes_read == 0 {
            return Ok(true);
        }
        let mut descriptors: VecDeque<OwnedDescriptor> = descriptor_vec.into();
        let mut reader = Reader::new(&read_buf[..bytes_read]);

        while reader.available_bytes() != 0 {
            let hdr: kumquat_gpu_protocol_ctrl_hdr = reader
                .peek_obj()
                .map_err(|e| format!("kumquat peek hdr: {e}"))?;
            self.dispatch_opcode(gpu, hdr, &mut reader, &mut descriptors, cmd_buf)?;
        }
        Ok(false)
    }

    fn dispatch_opcode(
        &mut self,
        gpu: &GpuState,
        hdr: kumquat_gpu_protocol_ctrl_hdr,
        reader: &mut Reader<'_>,
        descriptors: &mut VecDeque<OwnedDescriptor>,
        cmd_buf: &mut [u8; MAX_COMMAND_SIZE],
    ) -> Result<(), String> {
        match hdr.type_ {
            KUMQUAT_GPU_PROTOCOL_GET_NUM_CAPSETS => {
                reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                self.handle_get_num_capsets(gpu)
            }
            KUMQUAT_GPU_PROTOCOL_GET_CAPSET_INFO => {
                reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                self.handle_get_capset_info(gpu, hdr.payload)
            }
            KUMQUAT_GPU_PROTOCOL_GET_CAPSET => {
                let cmd: kumquat_gpu_protocol_get_capset = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat get_capset: {e}"))?;
                self.handle_get_capset(gpu, cmd)
            }
            KUMQUAT_GPU_PROTOCOL_CTX_CREATE => {
                let cmd: kumquat_gpu_protocol_ctx_create = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat ctx_create: {e}"))?;
                self.handle_ctx_create(gpu, cmd)
            }
            KUMQUAT_GPU_PROTOCOL_CTX_DESTROY => {
                reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                self.handle_ctx_destroy(gpu, hdr.payload)
            }
            KUMQUAT_GPU_PROTOCOL_CTX_ATTACH_RESOURCE => {
                let cmd: kumquat_gpu_protocol_ctx_resource = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat ctx_attach: {e}"))?;
                self.handle_ctx_attach(gpu, cmd.ctx_id, cmd.resource_id)
            }
            KUMQUAT_GPU_PROTOCOL_CTX_DETACH_RESOURCE => {
                let cmd: kumquat_gpu_protocol_ctx_resource = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat ctx_detach: {e}"))?;
                self.ensure_owned_context(cmd.ctx_id, "ctx_detach")?;
                gpu.detach_and_maybe_unref(cmd.ctx_id, cmd.resource_id);
                Ok(())
            }
            KUMQUAT_GPU_PROTOCOL_RESOURCE_CREATE_3D => {
                let cmd: kumquat_gpu_protocol_resource_create_3d = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat resource_create_3d: {e}"))?;
                self.handle_resource_create_3d(gpu, cmd)
            }
            KUMQUAT_GPU_PROTOCOL_RESOURCE_CREATE_BLOB => {
                let cmd: kumquat_gpu_protocol_resource_create_blob = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat resource_create_blob: {e}"))?;
                self.handle_resource_create_blob(gpu, cmd)
            }
            KUMQUAT_GPU_PROTOCOL_TRANSFER_TO_HOST_3D => {
                self.handle_transfer_3d(gpu, reader, descriptors, true)
            }
            KUMQUAT_GPU_PROTOCOL_TRANSFER_FROM_HOST_3D => {
                self.handle_transfer_3d(gpu, reader, descriptors, false)
            }
            KUMQUAT_GPU_PROTOCOL_SUBMIT_3D => {
                self.handle_submit_3d_packet(gpu, reader, descriptors, cmd_buf)
            }
            other => {
                if dispatch_extension_opcode(self, gpu, hdr, reader, descriptors)? {
                    Ok(())
                } else {
                    Err(format!("unsupported kumquat opcode: 0x{other:x}"))
                }
            }
        }
    }

    fn handle_transfer_3d(
        &self,
        gpu: &GpuState,
        reader: &mut Reader<'_>,
        descriptors: &mut VecDeque<OwnedDescriptor>,
        to_host: bool,
    ) -> Result<(), String> {
        let cmd: kumquat_gpu_protocol_transfer_host_3d = reader
            .read_obj()
            .map_err(|e| format!("kumquat transfer_3d: {e}"))?;
        self.ensure_owned_context(cmd.ctx_id, "transfer_3d")?;
        let os_handle = descriptors
            .pop_front()
            .ok_or_else(|| "transfer_3d missing fence fd".to_string())?;
        let req = to_transfer_request(&cmd);
        // Pin the shared memory mapping across the unlocked transfer so concurrent detach/unref
        // cannot munmap the backing range while VirtioGpuFrontend copies into or out of it.
        let _pinned_mapping = {
            let st = gpu.lock_renderer();
            let Some(res) = st.resources.get(&cmd.resource_id) else {
                return Err(format!(
                    "kumquat transfer_3d unknown resource_id {}",
                    cmd.resource_id
                ));
            };
            if !res.attached_contexts.contains(&cmd.ctx_id) {
                return Err(format!(
                    "kumquat transfer_3d resource {} not attached to ctx {}",
                    cmd.resource_id, cmd.ctx_id
                ));
            }
            res.mapping.as_ref().map(Arc::clone)
        };
        if to_host {
            GfxstreamRenderer::transfer_write(req)?;
        } else {
            GfxstreamRenderer::transfer_read(req)?;
        }
        signal_fence_handle(MagmaHandle {
            os_handle,
            handle_type: MAGMA_GPU_HANDLE_TYPE_SIGNAL_EVENT_FD,
        })
    }

    fn handle_submit_3d_packet(
        &mut self,
        gpu: &GpuState,
        reader: &mut Reader<'_>,
        descriptors: &mut VecDeque<OwnedDescriptor>,
        cmd_buf: &mut [u8; MAX_COMMAND_SIZE],
    ) -> Result<(), String> {
        let cmd: kumquat_gpu_protocol_cmd_submit = reader
            .read_obj()
            .map_err(|e| format!("kumquat submit_3d: {e}"))?;
        self.ensure_owned_context(cmd.ctx_id, "submit_3d")?;
        let num_in_fences = cmd.num_in_fences as usize;
        if num_in_fences > MAX_SUBMIT_IN_FENCES {
            return Err(format!(
                "kumquat submit_3d num_in_fences {num_in_fences} > {MAX_SUBMIT_IN_FENCES}"
            ));
        }
        let cmd_size = cmd.size as usize;
        if cmd_size > MAX_COMMAND_SIZE {
            return Err(format!(
                "kumquat submit_3d cmd_size {cmd_size} > {MAX_COMMAND_SIZE}"
            ));
        }
        let mut in_fence_fds: Vec<OwnedDescriptor> = Vec::new();
        in_fence_fds
            .try_reserve_exact(num_in_fences)
            .map_err(|e| format!("kumquat submit_3d reserve {num_in_fences} fences: {e}"))?;
        for _ in 0..num_in_fences {
            if let Some(fd) = descriptors.pop_front() {
                in_fence_fds.push(fd);
            } else {
                // Standard magma-gpu sends u64 fence_ids inline when no FDs attached.
                let _fence_id: u64 = reader
                    .read_obj()
                    .map_err(|e| format!("kumquat submit_3d fence_id: {e}"))?;
            }
        }
        let payload = &mut cmd_buf[..cmd_size];
        if cmd_size > 0 {
            reader
                .read_exact(payload)
                .map_err(|e| format!("kumquat submit_3d payload: {e}"))?;
        }
        self.handle_cmd_submit(gpu, cmd, payload, &in_fence_fds)
    }

    fn handle_get_num_capsets(&mut self, gpu: &GpuState) -> Result<(), String> {
        let payload = gpu.lock_renderer().renderer.num_capsets();
        self.send_ctrl(KUMQUAT_GPU_PROTOCOL_RESP_NUM_CAPSETS, payload, Vec::new())
    }

    fn handle_get_capset_info(&mut self, gpu: &GpuState, idx: u32) -> Result<(), String> {
        let (capset_id, version, size) = gpu.lock_renderer().renderer.capset_info(idx)?;
        let resp = kumquat_gpu_protocol_resp_capset_info {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_CAPSET_INFO,
                ..Default::default()
            },
            capset_id,
            version,
            size,
            ..Default::default()
        };
        send_obj!(self, resp, Vec::new())
    }

    fn handle_get_capset(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_get_capset,
    ) -> Result<(), String> {
        let capset = gpu
            .lock_renderer()
            .renderer
            .capset(cmd.capset_id, cmd.capset_version)?;
        let payload = u32::try_from(capset.len()).map_err(|e| format!("capset len: {e}"))?;
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_GPU_PROTOCOL_RESP_CAPSET,
            payload,
        };
        send_obj_with_data!(self, resp, &capset)
    }

    fn handle_ctx_create(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_ctx_create,
    ) -> Result<(), String> {
        let ctx_id = gpu.allocate_id();
        {
            let mut st = gpu.lock_renderer();
            GfxstreamRenderer::create_context(ctx_id, cmd.context_init, &cmd.debug_name)?;
            st.active_contexts.insert(ctx_id);
        }
        self.contexts.insert(ctx_id);
        self.send_ctrl(KUMQUAT_GPU_PROTOCOL_RESP_CONTEXT_CREATE, ctx_id, Vec::new())
    }

    fn handle_ctx_destroy(&mut self, gpu: &GpuState, ctx_id: u32) -> Result<(), String> {
        if !self.contexts.remove(&ctx_id) {
            return Err(format!("kumquat ctx_destroy: unowned ctx_id {ctx_id}"));
        }
        gpu.cleanup_contexts(&BTreeSet::from([ctx_id]));
        Ok(())
    }

    fn handle_ctx_attach(
        &self,
        gpu: &GpuState,
        ctx_id: u32,
        resource_id: u32,
    ) -> Result<(), String> {
        self.ensure_owned_context(ctx_id, "ctx_attach")?;
        let mut st = gpu.lock_renderer();
        if let Some(res) = st.resources.get_mut(&resource_id) {
            GfxstreamRenderer::ctx_attach_resource(ctx_id, resource_id);
            res.attached_contexts.insert(ctx_id);
        } else {
            debug!("ignoring attach of unknown kumquat resource {resource_id} to ctx {ctx_id}");
        }
        Ok(())
    }

    fn handle_resource_create_3d(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_resource_create_3d,
    ) -> Result<(), String> {
        self.ensure_owned_context(cmd.ctx_id, "resource_create_3d")?;
        let size = cmd.size as usize;
        let descriptor: OwnedDescriptor = SharedMemory::new("rosetta_kumquat", size as u64)
            .map_err(|e| format!("SharedMemory::new({size}): {e}"))?
            .into();
        let clone = descriptor
            .try_clone()
            .map_err(|e| format!("clone shm fd: {e}"))?;
        let mapping = MemoryMapping::from_safe_descriptor(
            clone,
            size,
            MAGMA_MAP_CACHE_CACHED | MAGMA_MAP_ACCESS_RW,
        )
        .map_err(|e| format!("MemoryMapping({size}): {e}"))?;
        let raw = mapping.as_raw_mapping();

        let resource_id = gpu.allocate_id();
        gpu.registry.register_fd(descriptor.as_fd(), resource_id)?;
        {
            let mut st = gpu.lock_renderer();
            if let Err(err) = GfxstreamRenderer::resource_create_3d(ResourceCreateArgs {
                handle: resource_id,
                target: cmd.target,
                format: cmd.format,
                bind: cmd.bind,
                width: cmd.width,
                height: cmd.height,
                depth: cmd.depth,
                array_size: cmd.array_size,
                last_level: cmd.last_level,
                nr_samples: cmd.nr_samples,
                flags: cmd.flags,
            }) {
                gpu.registry.remove_handle(resource_id);
                return Err(err);
            }
            if let Err(err) =
                GfxstreamRenderer::attach_backing(resource_id, raw.ptr as *mut c_void, size)
            {
                gpu.registry.remove_handle(resource_id);
                GfxstreamRenderer::unref_resource(resource_id);
                return Err(err);
            }
            GfxstreamRenderer::ctx_attach_resource(cmd.ctx_id, resource_id);
            st.resources.insert(
                resource_id,
                TrackedResource {
                    attached_contexts: BTreeSet::from([cmd.ctx_id]),
                    mapping: Some(Arc::new(mapping)),
                },
            );
        }

        let resp = kumquat_gpu_protocol_resp_resource_create {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_RESOURCE_CREATE,
                ..Default::default()
            },
            resource_id,
            handle_type: MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
            ..Default::default()
        };
        send_obj!(self, resp, vec![descriptor])
    }

    fn handle_resource_create_blob(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_resource_create_blob,
    ) -> Result<(), String> {
        self.ensure_owned_context(cmd.ctx_id, "resource_create_blob")?;
        let resource_id = gpu.allocate_id();
        let blob = StreamCreateBlob {
            blob_mem: cmd.blob_mem,
            blob_flags: cmd.blob_flags,
            blob_id: cmd.blob_id,
            size: cmd.size,
        };
        let raw_handle = {
            let _st = gpu.lock_renderer();
            GfxstreamRenderer::create_blob(cmd.ctx_id, resource_id, &blob)?;
            GfxstreamRenderer::ctx_attach_resource(cmd.ctx_id, resource_id);
            match GfxstreamRenderer::export_blob_raw(resource_id) {
                Ok(h) => h,
                Err(err) => {
                    GfxstreamRenderer::ctx_detach_resource(cmd.ctx_id, resource_id);
                    GfxstreamRenderer::unref_resource(resource_id);
                    return Err(err);
                }
            }
        };

        let magma_handle =
            match GfxstreamRenderer::finalize_exported_blob(resource_id, raw_handle, cmd.size) {
                Ok(h) => h,
                Err(err) => {
                    GfxstreamRenderer::ctx_detach_resource(cmd.ctx_id, resource_id);
                    GfxstreamRenderer::unref_resource(resource_id);
                    return Err(err);
                }
            };

        {
            let mut st = gpu.lock_renderer();
            st.resources.insert(
                resource_id,
                TrackedResource {
                    attached_contexts: BTreeSet::from([cmd.ctx_id]),
                    mapping: None,
                },
            );
        }

        if magma_handle.handle_type == MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF
            && let Err(err) = gpu
                .registry
                .register_fd(magma_handle.os_handle.as_fd(), resource_id)
        {
            warn!("kumquat register_fd failed for blob resource {resource_id}: {err}");
        }

        let resp = kumquat_gpu_protocol_resp_resource_create {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_RESOURCE_CREATE,
                ..Default::default()
            },
            resource_id,
            handle_type: magma_handle.handle_type,
            ..Default::default()
        };
        send_obj!(self, resp, vec![magma_handle.os_handle])
    }

    fn handle_cmd_submit(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_cmd_submit,
        cmd_buf: &mut [u8],
        in_fence_fds: &[OwnedDescriptor],
    ) -> Result<(), String> {
        let mut in_handles: Vec<StreamHandle> = in_fence_fds
            .iter()
            .map(|fd| StreamHandle {
                os_handle: i64::from(fd.as_fd().as_raw_fd()),
                handle_type: STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD,
            })
            .collect();
        let need_fence = cmd.flags & FLAG_FENCE != 0;
        let actual_fence = cmd.flags & FLAG_FENCE_SHAREABLE != 0;
        let fence_id = if need_fence {
            gpu.allocate_id() as u64
        } else {
            0
        };
        let emulated_waiter = if need_fence && !actual_fence {
            let (signaler, waiter) =
                create_event_pair().map_err(|e| format!("create_event_pair: {e}"))?;
            Some((signaler, waiter))
        } else {
            None
        };

        if is_unlocked_context_ping(need_fence, &in_handles, cmd_buf) {
            return GfxstreamRenderer::submit_command(cmd.ctx_id, cmd_buf, &mut in_handles);
        }

        let fence_handle: Option<MagmaHandle> = {
            let _st = gpu.lock_renderer();
            GfxstreamRenderer::submit_command(cmd.ctx_id, cmd_buf, &mut in_handles)?;
            if !need_fence {
                None
            } else {
                let fence = StreamFence {
                    flags: cmd.flags,
                    fence_id,
                    ctx_id: cmd.ctx_id,
                    ring_idx: cmd.ring_idx,
                };
                if let Some((signaler, waiter)) = emulated_waiter {
                    gpu.insert_pending_fence(fence_id, signaler);
                    if let Err(err) = GfxstreamRenderer::create_fence(&fence) {
                        gpu.remove_pending_fence(fence_id);
                        return Err(err);
                    }
                    Some(waiter.into())
                } else {
                    GfxstreamRenderer::create_fence(&fence)?;
                    Some(GfxstreamRenderer::export_fence(fence_id)?)
                }
            }
        };

        let Some(fence_handle) = fence_handle else {
            return Ok(());
        };
        let resp = kumquat_gpu_protocol_resp_cmd_submit_3d {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_CMD_SUBMIT_3D,
                ..Default::default()
            },
            fence_id,
            handle_type: fence_handle.handle_type,
            ..Default::default()
        };
        send_obj!(self, resp, vec![fence_handle.os_handle])
    }
}

fn to_transfer_request(cmd: &kumquat_gpu_protocol_transfer_host_3d) -> TransferRequest {
    TransferRequest {
        ctx_id: cmd.ctx_id,
        res_id: cmd.resource_id,
        level: cmd.level,
        stride: cmd.stride,
        layer_stride: cmd.layer_stride,
        region: StreamBox {
            x: cmd.box_.x,
            y: cmd.box_.y,
            z: cmd.box_.z,
            w: cmd.box_.w,
            h: cmd.box_.h,
            d: cmd.box_.d,
        },
        offset: cmd.offset,
    }
}

fn signal_fence_handle(handle: MagmaHandle) -> Result<(), String> {
    let signaler: EventSignaler = handle
        .try_into()
        .map_err(|e: MagmaError| format!("convert emulated fence: {e}"))?;
    signaler
        .signal()
        .map_err(|e| format!("signal emulated fence: {e}"))
}
