//! Per-connection Kumquat wire protocol handlers operating on `GpuState`.
//!
//! Speaks standard `magma-gpu` Kumquat opcodes (`0x101..0x207`) plus Rosetta's DRM syncobj
//! control opcodes (`0x400..0x403`) directly over `magma_gpu::util::Tube`.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use magma_gpu::protocols::kumquat_gpu_protocol::*;
use magma_gpu::util::{
    AsBorrowedDescriptor, Error as MagmaError, Event, Handle as MagmaHandle, IntoRawDescriptor,
    MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF, MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
    MAGMA_GPU_HANDLE_TYPE_SIGNAL_EVENT_FD, MAGMA_MAP_ACCESS_RW, MAGMA_MAP_CACHE_CACHED,
    MemoryMapping, OwnedDescriptor, Reader, SharedMemory, Tube, Writer,
};

use crate::kumquat::{GpuState, TrackedResource};
use crate::stream_renderer::{
    FLAG_FENCE, FLAG_FENCE_SHAREABLE, ResourceCreateArgs, STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD,
    StreamBox, StreamCreateBlob, StreamFence, StreamHandle, TransferRequest,
};

const MAX_COMMAND_SIZE: usize = 4096;

// Rosetta extension wire opcodes (disjoint from upstream magma-gpu 0x100..0x2ff / 0x3000..0x30ff).
const KUMQUAT_CMD_SYNC_CREATE: u32 = 0x400;
const KUMQUAT_CMD_SYNC_DESTROY: u32 = 0x401;
const KUMQUAT_CMD_SYNC_SIGNAL_POINT: u32 = 0x402;
const KUMQUAT_CMD_SYNC_EXPORT_POINT: u32 = 0x403;
const KUMQUAT_CMD_QUERY_HOST_CAPS: u32 = 0x404;

const KUMQUAT_RESP_SYNC_CREATE: u32 = 0x3400;
const KUMQUAT_RESP_SYNC_EXPORT_POINT: u32 = 0x3403;
const KUMQUAT_RESP_HOST_CAPS: u32 = 0x3404;

pub(crate) const HOST_CAP_GLES: u32 = 1 << 0;
pub(crate) const HOST_CAP_VULKAN: u32 = 1 << 1;
pub(crate) const HOST_CAP_ZINK: u32 = 1 << 2;
pub(crate) const HOST_CAP_VIDEO_DECODE: u32 = 1 << 3;

const SYNC_CREATE_FLAG_SIGNALED: u32 = 1 << 0;
const SYNC_SIGNAL_FLAG_RESET: u32 = 1 << 0;

const SYNC_EXPORT_STATUS_SIGNALED: u32 = 0;
const SYNC_EXPORT_STATUS_HAS_FD: u32 = 1;
const SYNC_EXPORT_STATUS_UNAVAILABLE: u32 = 2;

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
        $conn.send_bytes(&$conn.write_buf[..len], &[])
    }};
}

pub(crate) struct ClientConnection {
    tube: Tube,
    read_buf: [u8; MAX_COMMAND_SIZE],
    write_buf: [u8; MAX_COMMAND_SIZE],
    pub(crate) contexts: BTreeSet<u32>,
}

impl ClientConnection {
    pub(crate) fn new(tube: Tube) -> Self {
        Self {
            tube,
            read_buf: [0; MAX_COMMAND_SIZE],
            write_buf: [0; MAX_COMMAND_SIZE],
            contexts: BTreeSet::new(),
        }
    }

    pub(crate) fn as_borrowed_descriptor(&self) -> &OwnedDescriptor {
        self.tube.as_borrowed_descriptor()
    }

    fn send_bytes(&self, data: &[u8], descriptors: &[OwnedDescriptor]) -> Result<(), String> {
        self.tube
            .send(data, descriptors)
            .map(|_| ())
            .map_err(|e| format!("kumquat send: {e}"))
    }

    pub(crate) fn process_messages(&mut self, gpu: &mut GpuState) -> Result<bool, String> {
        let (bytes_read, descriptor_vec) = self
            .tube
            .receive(&mut self.read_buf)
            .map_err(|e| format!("kumquat read: {e}"))?;
        if bytes_read == 0 {
            return Ok(true);
        }
        let mut descriptors: VecDeque<OwnedDescriptor> = descriptor_vec.into();
        let mut raw_buf = [0u8; MAX_COMMAND_SIZE];
        raw_buf[..bytes_read].copy_from_slice(&self.read_buf[..bytes_read]);
        let mut reader = Reader::new(&raw_buf[..bytes_read]);

        while reader.available_bytes() != 0 {
            let hdr: kumquat_gpu_protocol_ctrl_hdr = reader
                .peek_obj()
                .map_err(|e| format!("kumquat peek hdr: {e}"))?;
            match hdr.type_ {
                KUMQUAT_GPU_PROTOCOL_GET_NUM_CAPSETS => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    self.handle_get_num_capsets(gpu)?;
                }
                KUMQUAT_GPU_PROTOCOL_GET_CAPSET_INFO => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    self.handle_get_capset_info(gpu, hdr.payload)?;
                }
                KUMQUAT_GPU_PROTOCOL_GET_CAPSET => {
                    let cmd: kumquat_gpu_protocol_get_capset = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat get_capset: {e}"))?;
                    self.handle_get_capset(gpu, cmd)?;
                }
                KUMQUAT_GPU_PROTOCOL_CTX_CREATE => {
                    let cmd: kumquat_gpu_protocol_ctx_create = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat ctx_create: {e}"))?;
                    self.handle_ctx_create(gpu, cmd)?;
                }
                KUMQUAT_GPU_PROTOCOL_CTX_DESTROY => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    self.handle_ctx_destroy(gpu, hdr.payload);
                }
                KUMQUAT_GPU_PROTOCOL_CTX_ATTACH_RESOURCE => {
                    let cmd: kumquat_gpu_protocol_ctx_resource = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat ctx_attach: {e}"))?;
                    self.handle_ctx_attach(gpu, cmd.ctx_id, cmd.resource_id);
                }
                KUMQUAT_GPU_PROTOCOL_CTX_DETACH_RESOURCE => {
                    let cmd: kumquat_gpu_protocol_ctx_resource = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat ctx_detach: {e}"))?;
                    gpu.detach_and_maybe_unref(cmd.ctx_id, cmd.resource_id)?;
                }
                KUMQUAT_GPU_PROTOCOL_RESOURCE_CREATE_3D => {
                    let cmd: kumquat_gpu_protocol_resource_create_3d = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat resource_create_3d: {e}"))?;
                    self.handle_resource_create_3d(gpu, cmd)?;
                }
                KUMQUAT_GPU_PROTOCOL_RESOURCE_CREATE_BLOB => {
                    let cmd: kumquat_gpu_protocol_resource_create_blob = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat resource_create_blob: {e}"))?;
                    self.handle_resource_create_blob(gpu, cmd)?;
                }
                KUMQUAT_GPU_PROTOCOL_TRANSFER_TO_HOST_3D => {
                    let cmd: kumquat_gpu_protocol_transfer_host_3d = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat transfer_to_host: {e}"))?;
                    let os_handle = descriptors
                        .pop_front()
                        .ok_or_else(|| "transfer_to_host missing fence fd".to_string())?;
                    gpu.renderer.transfer_write(to_transfer_request(&cmd))?;
                    signal_fence_handle(MagmaHandle {
                        os_handle,
                        handle_type: MAGMA_GPU_HANDLE_TYPE_SIGNAL_EVENT_FD,
                    })?;
                }
                KUMQUAT_GPU_PROTOCOL_TRANSFER_FROM_HOST_3D => {
                    let cmd: kumquat_gpu_protocol_transfer_host_3d = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat transfer_from_host: {e}"))?;
                    let os_handle = descriptors
                        .pop_front()
                        .ok_or_else(|| "transfer_from_host missing fence fd".to_string())?;
                    gpu.renderer.transfer_read(to_transfer_request(&cmd))?;
                    signal_fence_handle(MagmaHandle {
                        os_handle,
                        handle_type: MAGMA_GPU_HANDLE_TYPE_SIGNAL_EVENT_FD,
                    })?;
                }
                KUMQUAT_GPU_PROTOCOL_SUBMIT_3D => {
                    let cmd: kumquat_gpu_protocol_cmd_submit = reader
                        .read_obj()
                        .map_err(|e| format!("kumquat submit_3d: {e}"))?;
                    let num_in_fences = cmd.num_in_fences as usize;
                    let cmd_size = cmd.size as usize;
                    let mut in_fence_fds: Vec<OwnedDescriptor> = Vec::with_capacity(num_in_fences);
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
                    let mut cmd_buf = vec![0u8; cmd_size];
                    if cmd_size > 0 {
                        reader
                            .read_exact(&mut cmd_buf)
                            .map_err(|e| format!("kumquat submit_3d payload: {e}"))?;
                    }
                    self.handle_cmd_submit(gpu, cmd, &mut cmd_buf, &in_fence_fds)?;
                }
                KUMQUAT_CMD_SYNC_CREATE => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    self.handle_sync_create(gpu, hdr.payload)?;
                }
                KUMQUAT_CMD_SYNC_DESTROY => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    gpu.syncobjs.remove(hdr.payload);
                }
                KUMQUAT_CMD_SYNC_SIGNAL_POINT => {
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
                        Some(descriptor_to_owned_fd(desc))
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
                }
                KUMQUAT_CMD_SYNC_EXPORT_POINT => {
                    let mut req = [0u8; 24];
                    reader
                        .read_exact(&mut req)
                        .map_err(|e| format!("kumquat sync_export_point: {e}"))?;
                    let syncobj_id = u32::from_le_bytes(req[8..12].try_into().unwrap());
                    let point = u64::from_le_bytes(req[16..24].try_into().unwrap());
                    self.handle_sync_export_point(gpu, syncobj_id, point)?;
                }
                KUMQUAT_CMD_QUERY_HOST_CAPS => {
                    reader.consume(size_of::<kumquat_gpu_protocol_ctrl_hdr>());
                    let resp = kumquat_gpu_protocol_ctrl_hdr {
                        type_: KUMQUAT_RESP_HOST_CAPS,
                        payload: gpu.host_caps,
                    };
                    send_obj!(self, resp, &[])?;
                }
                other => {
                    return Err(format!("unsupported kumquat opcode: 0x{other:x}"));
                }
            }
        }
        Ok(false)
    }

    fn handle_sync_create(&mut self, gpu: &GpuState, flags: u32) -> Result<(), String> {
        let signaled = flags & SYNC_CREATE_FLAG_SIGNALED != 0;
        let (syncobj_id, carrier_fd, notify_fd) = gpu.syncobjs.create(signaled)?;
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_RESP_SYNC_CREATE,
            payload: syncobj_id,
        };
        let descriptors = [
            OwnedDescriptor::from(carrier_fd),
            OwnedDescriptor::from(notify_fd),
        ];
        send_obj!(self, resp, &descriptors)
    }

    fn handle_sync_export_point(
        &mut self,
        gpu: &GpuState,
        syncobj_id: u32,
        point: u64,
    ) -> Result<(), String> {
        let Some(syncobj) = gpu.syncobjs.lookup_id(syncobj_id) else {
            let resp = kumquat_gpu_protocol_ctrl_hdr {
                type_: KUMQUAT_RESP_SYNC_EXPORT_POINT,
                payload: SYNC_EXPORT_STATUS_UNAVAILABLE,
            };
            return send_obj!(self, resp, &[]);
        };
        match syncobj.export_point_fd(point) {
            Ok(None) => {
                let resp = kumquat_gpu_protocol_ctrl_hdr {
                    type_: KUMQUAT_RESP_SYNC_EXPORT_POINT,
                    payload: SYNC_EXPORT_STATUS_SIGNALED,
                };
                send_obj!(self, resp, &[])
            }
            Ok(Some(fd)) => {
                let resp = kumquat_gpu_protocol_ctrl_hdr {
                    type_: KUMQUAT_RESP_SYNC_EXPORT_POINT,
                    payload: SYNC_EXPORT_STATUS_HAS_FD,
                };
                send_obj!(self, resp, &[OwnedDescriptor::from(fd)])
            }
            Err(_) => {
                let resp = kumquat_gpu_protocol_ctrl_hdr {
                    type_: KUMQUAT_RESP_SYNC_EXPORT_POINT,
                    payload: SYNC_EXPORT_STATUS_UNAVAILABLE,
                };
                send_obj!(self, resp, &[])
            }
        }
    }

    fn handle_get_num_capsets(&mut self, gpu: &GpuState) -> Result<(), String> {
        let resp = kumquat_gpu_protocol_ctrl_hdr {
            type_: KUMQUAT_GPU_PROTOCOL_RESP_NUM_CAPSETS,
            payload: gpu.renderer.num_capsets(),
        };
        send_obj!(self, resp, &[])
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
        send_obj!(self, resp, &[])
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
        send_obj_with_data!(self, resp, &capset)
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
        send_obj!(self, resp, &[])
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
        send_obj!(self, resp, &[descriptor])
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
        send_obj!(self, resp, &[magma_handle.os_handle])
    }

    fn handle_cmd_submit(
        &mut self,
        gpu: &mut GpuState,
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
        gpu.renderer
            .submit_command(cmd.ctx_id, cmd_buf, &mut in_handles)?;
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
        send_obj!(self, resp, &[fence_handle.os_handle])
    }
}

fn descriptor_to_owned_fd(desc: OwnedDescriptor) -> OwnedFd {
    // SAFETY: `into_raw_descriptor` transfers ownership of the valid raw fd out of `OwnedDescriptor`.
    unsafe { OwnedFd::from_raw_fd(desc.into_raw_descriptor()) }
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
