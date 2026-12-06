//! Direct C FFI wrapper over unmodified libgfxstream_backend.so's `stream_renderer_*` API
//! (`3rdparty/gfxstream/host/include/gfxstream/virtio-gpu-gfxstream-renderer.h`).

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use magma_gpu::util::{
    Handle as MagmaHandle, MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF, MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
    OwnedDescriptor,
};

// Exact capset IDs from 3rdparty/gfxstream/host/virtgpu_gfxstream_protocol.h.
pub const CAPSET_GFXSTREAM_VULKAN: u32 = 3;
pub const CAPSET_GFXSTREAM_GLES: u32 = 8;

pub const FLAG_FENCE: u32 = 1 << 0;
pub const FLAG_FENCE_SHAREABLE: u32 = 1 << 2;

const PARAM_USER_DATA: u64 = 1;
const PARAM_RENDERER_FLAGS: u64 = 2;
const PARAM_FENCE_CALLBACK: u64 = 3;
const PARAM_WIN0_WIDTH: u64 = 4;
const PARAM_WIN0_HEIGHT: u64 = 5;

const RENDERER_FLAG_USE_EGL: u64 = 1 << 0;
const RENDERER_FLAG_USE_SURFACELESS: u64 = 1 << 3;
const RENDERER_FLAG_USE_GLES: u64 = 1 << 4;
const RENDERER_FLAG_USE_VK: u64 = 1 << 5;
const RENDERER_FLAG_USE_EXTERNAL_BLOB: u64 = 1 << 6;

const STREAM_HANDLE_TYPE_MEM_OPAQUE_FD: u32 = 0x1;
const STREAM_HANDLE_TYPE_MEM_DMABUF: u32 = 0x2;
const STREAM_HANDLE_TYPE_MEM_SHM: u32 = 0x4;
pub const STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD: u32 = 0x20;
const STREAM_HANDLE_TYPE_PLATFORM_AHB: u32 = 0x0300_0000;

const DMA_BUF_IOCTL_SYNC: u32 = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0 << 2;
const DMA_BUF_SYNC_END: u64 = 1 << 2;

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StreamBox {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub w: u32,
    pub h: u32,
    pub d: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ResourceCreateArgs {
    pub handle: u32,
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StreamCreateBlob {
    pub blob_mem: u32,
    pub blob_flags: u32,
    pub blob_id: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StreamFence {
    pub flags: u32,
    pub fence_id: u64,
    pub ctx_id: u32,
    pub ring_idx: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StreamHandle {
    pub os_handle: i64,
    pub handle_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StreamParam {
    key: u64,
    value: u64,
}

#[repr(C)]
struct StreamCommand {
    ctx_id: u32,
    cmd_size: u32,
    cmd: *mut u8,
    num_in_fences: u32,
    fences: *mut StreamHandle,
}

#[derive(Clone, Copy)]
pub struct TransferRequest {
    pub ctx_id: u32,
    pub res_id: u32,
    pub level: u32,
    pub stride: u32,
    pub layer_stride: u32,
    pub region: StreamBox,
    pub offset: u64,
}

type FenceCallback = unsafe extern "C" fn(user_data: *mut c_void, fence_data: *mut StreamFence);

unsafe extern "C" {
    fn stream_renderer_init(params: *mut StreamParam, num_params: u64) -> c_int;
    fn stream_renderer_teardown();
    fn stream_renderer_get_cap_set(set: u32, max_ver: *mut u32, max_size: *mut u32);
    fn stream_renderer_fill_caps(set: u32, version: u32, caps: *mut c_void);
    fn stream_renderer_context_create(
        ctx_id: u32,
        nlen: u32,
        name: *const c_char,
        context_init: u32,
    ) -> c_int;
    fn stream_renderer_context_destroy(handle: u32);
    fn stream_renderer_ctx_attach_resource(ctx_id: c_int, res_handle: c_int);
    fn stream_renderer_ctx_detach_resource(ctx_id: c_int, res_handle: c_int);
    fn stream_renderer_resource_create(
        args: *mut ResourceCreateArgs,
        iov: *mut libc::iovec,
        num_iovs: u32,
    ) -> c_int;
    fn stream_renderer_resource_attach_iov(
        res_handle: c_int,
        iov: *mut libc::iovec,
        num_iovs: c_int,
    ) -> c_int;
    fn stream_renderer_resource_detach_iov(
        res_handle: c_int,
        iov: *mut *mut libc::iovec,
        num_iovs: *mut c_int,
    );
    fn stream_renderer_resource_unref(res_handle: u32);
    fn stream_renderer_transfer_write_iov(
        handle: u32,
        ctx_id: u32,
        level: c_int,
        stride: u32,
        layer_stride: u32,
        box_: *mut StreamBox,
        offset: u64,
        iov: *mut libc::iovec,
        iovec_cnt: c_uint,
    ) -> c_int;
    fn stream_renderer_transfer_read_iov(
        handle: u32,
        ctx_id: u32,
        level: u32,
        stride: u32,
        layer_stride: u32,
        box_: *mut StreamBox,
        offset: u64,
        iov: *mut libc::iovec,
        iovec_cnt: c_int,
    ) -> c_int;
    fn stream_renderer_submit_cmd(cmd: *mut StreamCommand) -> c_int;
    fn stream_renderer_create_fence(fence: *const StreamFence) -> c_int;
    fn stream_renderer_export_fence(fence_id: u64, handle: *mut StreamHandle) -> c_int;
    fn stream_renderer_create_blob(
        ctx_id: u32,
        res_handle: u32,
        create_blob: *const StreamCreateBlob,
        iovecs: *const libc::iovec,
        num_iovs: u32,
        handle: *const StreamHandle,
    ) -> c_int;
    fn stream_renderer_export_blob(res_handle: u32, handle: *mut StreamHandle) -> c_int;
    fn AHardwareBuffer_sendHandleToUnixSocket(buffer: *const c_void, socket_fd: c_int) -> c_int;
    fn AHardwareBuffer_release(buffer: *mut c_void);
}

pub struct GfxstreamRenderer {
    vulkan_enabled: bool,
    // Kept alive until teardown completes so fence callback user_data stays valid.
    _fence_cookie: *mut c_void,
    drop_cookie: fn(*mut c_void),
}

// SAFETY: Every `GfxstreamRenderer` FFI call is serialized under `RendererState`'s mutex,
// and `stream_renderer_teardown` runs only after all client threads have exited.
unsafe impl Send for GfxstreamRenderer {}

impl GfxstreamRenderer {
    pub fn init(
        fence_cookie: *mut c_void,
        fence_cb: FenceCallback,
        drop_cookie: fn(*mut c_void),
        enable_vulkan: bool,
    ) -> Result<Self, String> {
        let mut flags =
            RENDERER_FLAG_USE_EGL | RENDERER_FLAG_USE_SURFACELESS | RENDERER_FLAG_USE_GLES;
        if enable_vulkan {
            flags |= RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB;
        }
        let mut params = [
            StreamParam {
                key: PARAM_USER_DATA,
                value: fence_cookie as usize as u64,
            },
            StreamParam {
                key: PARAM_RENDERER_FLAGS,
                value: flags,
            },
            StreamParam {
                key: PARAM_FENCE_CALLBACK,
                value: fence_cb as usize as u64,
            },
            StreamParam {
                key: PARAM_WIN0_WIDTH,
                value: 1280,
            },
            StreamParam {
                key: PARAM_WIN0_HEIGHT,
                value: 720,
            },
        ];

        // SAFETY: `params` stays live across `stream_renderer_init`.
        let rc = unsafe { stream_renderer_init(params.as_mut_ptr(), params.len() as u64) };
        if rc != 0 {
            drop_cookie(fence_cookie);
            return Err(format!("stream_renderer_init failed (rc={rc})"));
        }

        Ok(Self {
            vulkan_enabled: enable_vulkan,
            _fence_cookie: fence_cookie,
            drop_cookie,
        })
    }

    pub fn num_capsets(&self) -> u32 {
        if self.vulkan_enabled { 2 } else { 1 }
    }

    pub fn capset_info(&self, idx: u32) -> Result<(u32, u32, u32), String> {
        let capset_id = match (idx, self.vulkan_enabled) {
            (0, _) => CAPSET_GFXSTREAM_GLES,
            (1, true) => CAPSET_GFXSTREAM_VULKAN,
            _ => return Err(format!("capset index {idx} out of range")),
        };
        let mut max_ver = 0u32;
        let mut max_size = 0u32;
        // SAFETY: Output pointers are valid stack locals.
        unsafe { stream_renderer_get_cap_set(capset_id, &mut max_ver, &mut max_size) };
        Ok((capset_id, max_ver, max_size))
    }

    pub fn capset(&self, capset_id: u32, version: u32) -> Result<Vec<u8>, String> {
        let supported = capset_id == CAPSET_GFXSTREAM_GLES
            || (self.vulkan_enabled && capset_id == CAPSET_GFXSTREAM_VULKAN);
        if !supported {
            return Err(format!("unsupported capset_id {capset_id}"));
        }
        let mut max_ver = 0u32;
        let mut max_size = 0u32;
        // SAFETY: Output pointers are valid stack locals.
        unsafe { stream_renderer_get_cap_set(capset_id, &mut max_ver, &mut max_size) };
        let mut buf = vec![0u8; max_size as usize];
        if !buf.is_empty() {
            // SAFETY: `buf` has capacity `max_size` returned by `stream_renderer_get_cap_set`.
            unsafe { stream_renderer_fill_caps(capset_id, version, buf.as_mut_ptr().cast()) };
        }
        Ok(buf)
    }

    pub fn create_context(
        &self,
        ctx_id: u32,
        context_init: u32,
        name: &[u8],
    ) -> Result<(), String> {
        let name_len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let ptr = if name_len == 0 {
            std::ptr::null()
        } else {
            name.as_ptr().cast::<c_char>()
        };
        // SAFETY: `ptr` points to `name_len` readable bytes (or null when len == 0).
        let rc =
            unsafe { stream_renderer_context_create(ctx_id, name_len as u32, ptr, context_init) };
        check_rc("stream_renderer_context_create", rc)
    }

    pub fn destroy_context(&self, ctx_id: u32) {
        // SAFETY: `ctx_id` was created by `create_context`.
        unsafe { stream_renderer_context_destroy(ctx_id) };
    }

    pub fn ctx_attach_resource(&self, ctx_id: u32, res_id: u32) {
        // SAFETY: Valid renderer context and resource handles.
        unsafe { stream_renderer_ctx_attach_resource(ctx_id as c_int, res_id as c_int) };
    }

    pub fn ctx_detach_resource(&self, ctx_id: u32, res_id: u32) {
        // SAFETY: Valid renderer context and resource handles.
        unsafe { stream_renderer_ctx_detach_resource(ctx_id as c_int, res_id as c_int) };
    }

    pub fn resource_create_3d(&self, mut args: ResourceCreateArgs) -> Result<(), String> {
        // SAFETY: `args` is a valid stack struct; passing null iovecs with count 0.
        let rc = unsafe { stream_renderer_resource_create(&mut args, std::ptr::null_mut(), 0) };
        check_rc("stream_renderer_resource_create", rc)
    }

    pub fn attach_backing(&self, res_id: u32, base: *mut c_void, len: usize) -> Result<(), String> {
        let mut iov = libc::iovec {
            iov_base: base,
            iov_len: len,
        };
        // SAFETY: Caller keeps the backing memory mapped until `detach_backing` is called.
        let rc = unsafe { stream_renderer_resource_attach_iov(res_id as c_int, &mut iov, 1) };
        check_rc("stream_renderer_resource_attach_iov", rc)
    }

    pub fn detach_backing(&self, res_id: u32) {
        // SAFETY: Detaching previously attached iovecs before unmapping backing memory.
        unsafe {
            stream_renderer_resource_detach_iov(
                res_id as c_int,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
    }

    pub fn unref_resource(&self, res_id: u32) {
        // SAFETY: Releasing a renderer resource created via `resource_create_3d`.
        unsafe { stream_renderer_resource_unref(res_id) };
    }

    pub fn transfer_write(&self, mut req: TransferRequest) -> Result<(), String> {
        // SAFETY: `req.region` is a valid stack struct; null iovecs instruct gfxstream to use attached backing.
        let rc = unsafe {
            stream_renderer_transfer_write_iov(
                req.res_id,
                req.ctx_id,
                req.level as c_int,
                req.stride,
                req.layer_stride,
                &mut req.region,
                req.offset,
                std::ptr::null_mut(),
                0,
            )
        };
        check_rc("stream_renderer_transfer_write_iov", rc)
    }

    pub fn transfer_read(&self, mut req: TransferRequest) -> Result<(), String> {
        // SAFETY: `req.region` is a valid stack struct; null iovecs instruct gfxstream to use attached backing.
        let rc = unsafe {
            stream_renderer_transfer_read_iov(
                req.res_id,
                req.ctx_id,
                req.level,
                req.stride,
                req.layer_stride,
                &mut req.region,
                req.offset,
                std::ptr::null_mut(),
                0,
            )
        };
        check_rc("stream_renderer_transfer_read_iov", rc)
    }

    pub fn submit_command(
        &self,
        ctx_id: u32,
        cmd_buf: &mut [u8],
        in_fences: &mut [StreamHandle],
    ) -> Result<(), String> {
        let mut cmd = StreamCommand {
            ctx_id,
            cmd_size: cmd_buf.len() as u32,
            cmd: cmd_buf.as_mut_ptr(),
            num_in_fences: in_fences.len() as u32,
            fences: if in_fences.is_empty() {
                std::ptr::null_mut()
            } else {
                in_fences.as_mut_ptr()
            },
        };
        // SAFETY: `cmd.cmd` points to `cmd.cmd_size` valid bytes and `cmd.fences` points to
        // `cmd.num_in_fences` valid `StreamHandle`s for the duration of the call.
        let rc = unsafe { stream_renderer_submit_cmd(&mut cmd) };
        check_rc("stream_renderer_submit_cmd", rc)
    }

    pub fn create_fence(&self, fence: &StreamFence) -> Result<(), String> {
        // SAFETY: `fence` is a valid reference.
        let rc = unsafe { stream_renderer_create_fence(fence) };
        check_rc("stream_renderer_create_fence", rc)
    }

    pub fn export_fence(&self, fence_id: u64) -> Result<MagmaHandle, String> {
        let mut handle = StreamHandle::default();
        // SAFETY: `handle` is a valid output struct.
        let rc = unsafe { stream_renderer_export_fence(fence_id, &mut handle) };
        check_rc("stream_renderer_export_fence", rc)?;
        stream_handle_to_magma(handle)
    }

    pub fn create_blob(
        &self,
        ctx_id: u32,
        res_id: u32,
        blob: &StreamCreateBlob,
    ) -> Result<(), String> {
        // SAFETY: `blob` is a valid reference; null iovecs/handle for HOST3D and ring blobs.
        let rc = unsafe {
            stream_renderer_create_blob(ctx_id, res_id, blob, std::ptr::null(), 0, std::ptr::null())
        };
        check_rc("stream_renderer_create_blob", rc)
    }

    pub fn export_blob(&self, res_id: u32) -> Result<MagmaHandle, String> {
        let mut handle = StreamHandle::default();
        // SAFETY: `handle` is a valid output struct.
        let rc = unsafe { stream_renderer_export_blob(res_id, &mut handle) };
        check_rc("stream_renderer_export_blob", rc)?;
        match handle.handle_type {
            STREAM_HANDLE_TYPE_PLATFORM_AHB => {
                let ahb = handle.os_handle as usize as *mut c_void;
                let dmabuf_fd = ahb_to_dmabuf_fd(ahb)?;
                Ok(MagmaHandle {
                    os_handle: OwnedDescriptor::from(dmabuf_fd),
                    handle_type: MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF,
                })
            }
            STREAM_HANDLE_TYPE_MEM_SHM => {
                let mut magma = stream_handle_to_magma(handle)?;
                magma.handle_type = MAGMA_GPU_HANDLE_TYPE_MEM_SHM;
                Ok(magma)
            }
            STREAM_HANDLE_TYPE_MEM_DMABUF | STREAM_HANDLE_TYPE_MEM_OPAQUE_FD => {
                let mut magma = stream_handle_to_magma(handle)?;
                magma.handle_type = MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF;
                Ok(magma)
            }
            other => Err(format!(
                "unsupported exported blob handle_type=0x{other:x} for resource {res_id}"
            )),
        }
    }
}

struct OwnedAhb(*mut c_void);
impl Drop for OwnedAhb {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Every `STREAM_HANDLE_TYPE_PLATFORM_AHB` returned by `stream_renderer_export_blob`
            // transfers one owned `AHardwareBuffer` reference to the VMM.
            unsafe { AHardwareBuffer_release(self.0) };
        }
    }
}

fn ahb_to_dmabuf_fd(ahb: *mut c_void) -> Result<OwnedFd, String> {
    if ahb.is_null() {
        return Err("exported AHardwareBuffer pointer is null".into());
    }
    let _ahb_guard = OwnedAhb(ahb);

    let mut sv = [-1 as c_int; 2];
    // SAFETY: `sv` is a valid 2-element array for `socketpair`.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            0,
            sv.as_mut_ptr(),
        )
    } != 0
    {
        return Err(format!(
            "socketpair for AHB export failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: Both descriptors are newly created by `socketpair`.
    let send_fd = unsafe { OwnedFd::from_raw_fd(sv[0]) };
    // SAFETY: Both descriptors are newly created by `socketpair`.
    let recv_fd = unsafe { OwnedFd::from_raw_fd(sv[1]) };

    // SAFETY: `ahb` is a valid `AHardwareBuffer*` and `send_fd` is an `AF_UNIX` socket.
    let rc = unsafe { AHardwareBuffer_sendHandleToUnixSocket(ahb, send_fd.as_raw_fd()) };
    if rc != 0 {
        return Err(format!(
            "AHardwareBuffer_sendHandleToUnixSocket failed (rc={rc})"
        ));
    }

    let mut payload = [0u8; 512];
    let mut iov = libc::iovec {
        iov_base: payload.as_mut_ptr().cast(),
        iov_len: payload.len(),
    };
    // SAFETY: `CMSG_SPACE` is a pure size calculation.
    let cmsg_len = unsafe { libc::CMSG_SPACE((16 * std::mem::size_of::<c_int>()) as u32) } as usize;
    let mut cmsg_buf = vec![0u64; cmsg_len.div_ceil(std::mem::size_of::<u64>())];
    // SAFETY: Zero-initialized `msghdr` populated with valid `iov` and `cmsg_buf`.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_len;

    // SAFETY: `recv_fd` is valid and `msg` buffers stay live across `recvmsg`.
    let n = unsafe { libc::recvmsg(recv_fd.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(format!(
            "recvmsg for AHB native handle failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let mut received: Vec<OwnedFd> = Vec::new();
    // SAFETY: Standard POSIX `CMSG_FIRSTHDR` / `CMSG_NXTHDR` iteration over `msg`.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    while !cmsg.is_null() {
        // SAFETY: `cmsg` is valid inside `msg_control`.
        let hdr = unsafe { &*cmsg };
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            // SAFETY: `CMSG_DATA` points to the packed `c_int` FD payload.
            let data = unsafe { libc::CMSG_DATA(cmsg) };
            // SAFETY: Computing header overhead via `CMSG_LEN(0)`.
            let base_len = unsafe { libc::CMSG_LEN(0) } as usize;
            let payload_bytes = hdr.cmsg_len.saturating_sub(base_len);
            let fd_count = payload_bytes / std::mem::size_of::<c_int>();
            for i in 0..fd_count {
                let mut raw_fd: c_int = -1;
                // SAFETY: Reading aligned `c_int` via `copy_nonoverlapping` from `SCM_RIGHTS`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data.add(i * std::mem::size_of::<c_int>()),
                        (&mut raw_fd as *mut c_int).cast::<u8>(),
                        std::mem::size_of::<c_int>(),
                    );
                }
                if raw_fd >= 0 {
                    // SAFETY: `raw_fd` was newly installed in this process by `recvmsg(SCM_RIGHTS)`.
                    received.push(unsafe { OwnedFd::from_raw_fd(raw_fd) });
                }
            }
        }
        // SAFETY: Advancing to next control message header.
        cmsg = unsafe { libc::CMSG_NXTHDR(&msg, cmsg) };
    }

    let mut best: Option<(OwnedFd, u64)> = None;
    let total_fds = received.len();
    for fd in received {
        if let Some(size) = probe_dmabuf_size(fd.as_raw_fd()) {
            let replace = match &best {
                None => true,
                // Strict `>` preserves the primary buffer FD (`fd[0]`) over equal-sized vendor metadata FDs.
                Some((_, best_size)) => size > *best_size,
            };
            if replace {
                best = Some((fd, size));
            }
        }
    }

    if let Some((fd, _)) = best {
        return Ok(fd);
    }

    Err(format!(
        "AHB native handle contained no DMA-BUF fd (checked {total_fds} fds)"
    ))
}

fn probe_dmabuf_size(fd: c_int) -> Option<u64> {
    let mut start = DmaBufSync {
        flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ,
    };
    loop {
        // SAFETY: `fd` is a valid open descriptor and `start` is a `DmaBufSync` for `DMA_BUF_IOCTL_SYNC`.
        let rc = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as libc::Ioctl, &mut start) };
        if rc == 0 {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return None;
    }
    let mut end = DmaBufSync {
        flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ,
    };
    loop {
        // SAFETY: Balances the `DMA_BUF_SYNC_START` above on the same valid DMA-BUF descriptor.
        let rc = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as libc::Ioctl, &mut end) };
        if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
    // SAFETY: `fd` is a valid DMA-BUF descriptor; `SEEK_END` queries its byte length.
    let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    if size >= 0 {
        // SAFETY: Restores the file offset to 0 on the same valid descriptor.
        let _ = unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
        Some(size as u64)
    } else {
        Some(0)
    }
}

impl Drop for GfxstreamRenderer {
    fn drop(&mut self) {
        // SAFETY: `stream_renderer_init` succeeded; teardown stops gfxstream threads before freeing cookie.
        unsafe { stream_renderer_teardown() };
        (self.drop_cookie)(self._fence_cookie);
    }
}

fn check_rc(op: &str, rc: c_int) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{op} failed (rc={rc})"))
    }
}

fn stream_handle_to_magma(handle: StreamHandle) -> Result<MagmaHandle, String> {
    let raw_fd = i32::try_from(handle.os_handle)
        .map_err(|_| format!("invalid exported fd {}", handle.os_handle))?;
    if raw_fd < 0 {
        return Err(format!("negative exported fd {raw_fd}"));
    }
    // SAFETY: `raw_fd` is a newly owned file descriptor returned by gfxstream.
    let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(raw_fd) };
    Ok(MagmaHandle {
        os_handle: OwnedDescriptor::from(owned),
        handle_type: handle.handle_type,
    })
}
