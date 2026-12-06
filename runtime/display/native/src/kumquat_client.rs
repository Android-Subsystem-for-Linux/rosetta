//! Per-connection Kumquat wire protocol handlers operating on `GpuState`.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::os::fd::AsFd;

use magma_gpu::protocols::ipc::KumquatStream;
use magma_gpu::protocols::kumquat_gpu_protocol::*;
use magma_gpu::util::{
    Error as MagmaError, Event, Handle as MagmaHandle, MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF,
    MAGMA_GPU_HANDLE_TYPE_MEM_SHM, MAGMA_MAP_ACCESS_RW, MAGMA_MAP_CACHE_CACHED, MemoryMapping,
    OwnedDescriptor, SharedMemory, Tube,
};

use crate::kumquat::{GpuState, TrackedResource};
use crate::stream_renderer::{
    FLAG_FENCE, FLAG_FENCE_SHAREABLE, ResourceCreateArgs, StreamBox, StreamCreateBlob, StreamFence,
    TransferRequest,
};

pub(crate) struct ClientConnection {
    stream: KumquatStream,
    pub(crate) contexts: BTreeSet<u32>,
}

impl ClientConnection {
    pub(crate) fn new(tube: Tube) -> Self {
        Self {
            stream: KumquatStream::new(tube),
            contexts: BTreeSet::new(),
        }
    }

    pub(crate) fn as_borrowed_descriptor(&self) -> &OwnedDescriptor {
        self.stream.as_borrowed_descriptor()
    }

    pub(crate) fn process_messages(&mut self, gpu: &mut GpuState) -> Result<bool, String> {
        let protocols = self
            .stream
            .read()
            .map_err(|e| format!("kumquat read: {e}"))?;
        let mut eof = false;
        for protocol in protocols {
            match protocol {
                KumquatGpuProtocol::OkNoData => eof = true,
                KumquatGpuProtocol::GetNumCapsets => self.handle_get_num_capsets(gpu)?,
                KumquatGpuProtocol::GetCapsetInfo(idx) => self.handle_get_capset_info(gpu, idx)?,
                KumquatGpuProtocol::GetCapset(cmd) => self.handle_get_capset(gpu, cmd)?,
                KumquatGpuProtocol::CtxCreate(cmd) => self.handle_ctx_create(gpu, cmd)?,
                KumquatGpuProtocol::CtxDestroy(ctx_id) => self.handle_ctx_destroy(gpu, ctx_id),
                KumquatGpuProtocol::CtxAttachResource(cmd) => {
                    self.handle_ctx_attach(gpu, cmd.ctx_id, cmd.resource_id);
                }
                KumquatGpuProtocol::CtxDetachResource(cmd) => {
                    gpu.detach_and_maybe_unref(cmd.ctx_id, cmd.resource_id)?;
                }
                KumquatGpuProtocol::ResourceCreate3d(cmd) => {
                    self.handle_resource_create_3d(gpu, cmd)?;
                }
                KumquatGpuProtocol::ResourceCreateBlob(cmd) => {
                    self.handle_resource_create_blob(gpu, cmd)?;
                }
                KumquatGpuProtocol::TransferToHost3d(cmd, fence) => {
                    gpu.renderer.transfer_write(to_transfer_request(&cmd))?;
                    signal_fence_handle(fence)?;
                }
                KumquatGpuProtocol::TransferFromHost3d(cmd, fence) => {
                    gpu.renderer.transfer_read(to_transfer_request(&cmd))?;
                    signal_fence_handle(fence)?;
                }
                KumquatGpuProtocol::CmdSubmit3d(cmd, mut buf, _fence_ids) => {
                    self.handle_cmd_submit(gpu, cmd, &mut buf)?;
                }
                other => {
                    return Err(format!("unsupported kumquat protocol command: {other:?}"));
                }
            }
        }
        Ok(eof)
    }

    fn handle_get_num_capsets(&mut self, gpu: &GpuState) -> Result<(), String> {
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_GPU_PROTOCOL_RESP_NUM_CAPSETS,
            payload: gpu.renderer.num_capsets(),
        };
        self.stream
            .write(KumquatGpuProtocolWrite::Cmd(resp))
            .map_err(|e| format!("write num_capsets: {e}"))
    }

    fn handle_get_capset_info(&mut self, gpu: &GpuState, idx: u32) -> Result<(), String> {
        let (capset_id, version, size) = gpu.renderer.capset_info(idx)?;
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
        self.stream
            .write(KumquatGpuProtocolWrite::Cmd(resp))
            .map_err(|e| format!("write capset_info: {e}"))
    }

    fn handle_get_capset(
        &mut self,
        gpu: &GpuState,
        cmd: kumquat_gpu_protocol_get_capset,
    ) -> Result<(), String> {
        let capset = gpu.renderer.capset(cmd.capset_id, cmd.capset_version)?;
        let payload = u32::try_from(capset.len()).map_err(|e| format!("capset len: {e}"))?;
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_GPU_PROTOCOL_RESP_CAPSET,
            payload,
        };
        self.stream
            .write(KumquatGpuProtocolWrite::CmdWithData(resp, capset))
            .map_err(|e| format!("write capset: {e}"))
    }

    fn handle_ctx_create(
        &mut self,
        gpu: &mut GpuState,
        cmd: kumquat_gpu_protocol_ctx_create,
    ) -> Result<(), String> {
        let ctx_id = gpu.allocate_id();
        gpu.renderer
            .create_context(ctx_id, cmd.context_init, &cmd.debug_name)?;
        self.contexts.insert(ctx_id);
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_GPU_PROTOCOL_RESP_CONTEXT_CREATE,
            payload: ctx_id,
        };
        self.stream
            .write(KumquatGpuProtocolWrite::Cmd(resp))
            .map_err(|e| format!("write ctx_create: {e}"))
    }

    fn handle_ctx_destroy(&mut self, gpu: &mut GpuState, ctx_id: u32) {
        self.contexts.remove(&ctx_id);
        gpu.cleanup_contexts(&BTreeSet::from([ctx_id]));
    }

    fn handle_ctx_attach(&mut self, gpu: &mut GpuState, ctx_id: u32, resource_id: u32) {
        gpu.renderer.ctx_attach_resource(ctx_id, resource_id);
        if let Some(res) = gpu.resources.get_mut(&resource_id) {
            res.attached_contexts.insert(ctx_id);
        }
    }

    fn handle_resource_create_3d(
        &mut self,
        gpu: &mut GpuState,
        cmd: kumquat_gpu_protocol_resource_create_3d,
    ) -> Result<(), String> {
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
        gpu.renderer.resource_create_3d(ResourceCreateArgs {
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
        })?;
        gpu.renderer
            .attach_backing(resource_id, raw.ptr as *mut c_void, size)?;
        gpu.renderer.ctx_attach_resource(cmd.ctx_id, resource_id);
        gpu.registry.register_fd(descriptor.as_fd(), resource_id)?;
        gpu.resources.insert(
            resource_id,
            TrackedResource {
                attached_contexts: BTreeSet::from([cmd.ctx_id]),
                _mapping: Some(mapping),
            },
        );

        let resp = kumquat_gpu_protocol_resp_resource_create {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_RESOURCE_CREATE,
                ..Default::default()
            },
            resource_id,
            handle_type: MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
            ..Default::default()
        };
        self.stream
            .write(KumquatGpuProtocolWrite::CmdWithHandle(
                resp,
                MagmaHandle {
                    os_handle: descriptor,
                    handle_type: MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
                },
            ))
            .map_err(|e| format!("write resource_create_3d: {e}"))
    }

    fn handle_resource_create_blob(
        &mut self,
        gpu: &mut GpuState,
        cmd: kumquat_gpu_protocol_resource_create_blob,
    ) -> Result<(), String> {
        let resource_id = gpu.allocate_id();
        let blob = StreamCreateBlob {
            blob_mem: cmd.blob_mem,
            blob_flags: cmd.blob_flags,
            blob_id: cmd.blob_id,
            size: cmd.size,
        };
        gpu.renderer.create_blob(cmd.ctx_id, resource_id, &blob)?;
        gpu.renderer.ctx_attach_resource(cmd.ctx_id, resource_id);

        let magma_handle = match gpu.renderer.export_blob(resource_id) {
            Ok(h) => h,
            Err(err) => {
                gpu.renderer.ctx_detach_resource(cmd.ctx_id, resource_id);
                gpu.renderer.unref_resource(resource_id);
                return Err(err);
            }
        };

        if magma_handle.handle_type == MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF {
            let _ = gpu
                .registry
                .register_fd(magma_handle.os_handle.as_fd(), resource_id);
        }

        gpu.resources.insert(
            resource_id,
            TrackedResource {
                attached_contexts: BTreeSet::from([cmd.ctx_id]),
                _mapping: None,
            },
        );

        let resp = kumquat_gpu_protocol_resp_resource_create {
            hdr: kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_GPU_PROTOCOL_RESP_RESOURCE_CREATE,
                ..Default::default()
            },
            resource_id,
            handle_type: magma_handle.handle_type,
            ..Default::default()
        };
        self.stream
            .write(KumquatGpuProtocolWrite::CmdWithHandle(resp, magma_handle))
            .map_err(|e| format!("write resource_create_blob: {e}"))
    }

    fn handle_cmd_submit(
        &mut self,
        gpu: &mut GpuState,
        cmd: kumquat_gpu_protocol_cmd_submit,
        cmd_buf: &mut [u8],
    ) -> Result<(), String> {
        gpu.renderer.submit_command(cmd.ctx_id, cmd_buf)?;
        if cmd.flags & FLAG_FENCE == 0 {
            return Ok(());
        }
        let fence_id = gpu.allocate_id() as u64;
        let fence = StreamFence {
            flags: cmd.flags,
            fence_id,
            ctx_id: cmd.ctx_id,
            ring_idx: cmd.ring_idx,
        };
        let actual_fence = cmd.flags & FLAG_FENCE_SHAREABLE != 0;
        let fence_handle: MagmaHandle = if !actual_fence {
            let signaler = Event::new().map_err(|e| format!("Event::new: {e}"))?;
            let waiter = signaler
                .try_clone()
                .map_err(|e| format!("Event::try_clone: {e}"))?;
            gpu.insert_pending_fence(fence_id, signaler);
            if let Err(err) = gpu.renderer.create_fence(&fence) {
                gpu.remove_pending_fence(fence_id);
                return Err(err);
            }
            waiter.into()
        } else {
            gpu.renderer.create_fence(&fence)?;
            gpu.renderer.export_fence(fence_id)?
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
        self.stream
            .write(KumquatGpuProtocolWrite::CmdWithHandle(resp, fence_handle))
            .map_err(|e| format!("write cmd_submit_3d: {e}"))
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
    let signaler: Event = handle
        .try_into()
        .map_err(|e: MagmaError| format!("convert emulated fence: {e}"))?;
    signaler
        .signal()
        .map_err(|e| format!("signal emulated fence: {e}"))
}
