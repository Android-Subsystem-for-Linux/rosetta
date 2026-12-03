//! Direct C FFI wrapper over unmodified libgfxstream_backend.so's `stream_renderer_*` API
//! (`3rdparty/gfxstream/host/include/gfxstream/virtio-gpu-gfxstream-renderer.h`).

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::os::fd::FromRawFd;

use magma_gpu::util::{Handle as MagmaHandle, OwnedDescriptor};

// Exact capset ID from 3rdparty/gfxstream/host/virtgpu_gfxstream_protocol.h.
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
}

pub struct GfxstreamRenderer {
    // Kept alive until teardown completes so fence callback user_data stays valid.
    _fence_cookie: *mut c_void,
    drop_cookie: fn(*mut c_void),
}

impl GfxstreamRenderer {
    pub fn init(
        fence_cookie: *mut c_void,
        fence_cb: FenceCallback,
        drop_cookie: fn(*mut c_void),
    ) -> Result<Self, String> {
        let flags = RENDERER_FLAG_USE_EGL | RENDERER_FLAG_USE_SURFACELESS | RENDERER_FLAG_USE_GLES;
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
            _fence_cookie: fence_cookie,
            drop_cookie,
        })
    }

    pub fn num_capsets(&self) -> u32 {
        1
    }

    pub fn capset_info(&self, idx: u32) -> Result<(u32, u32, u32), String> {
        if idx != 0 {
            return Err(format!("capset index {idx} out of range"));
        }
        let mut max_ver = 0u32;
        let mut max_size = 0u32;
        // SAFETY: Output pointers are valid stack locals.
        unsafe { stream_renderer_get_cap_set(CAPSET_GFXSTREAM_GLES, &mut max_ver, &mut max_size) };
        Ok((CAPSET_GFXSTREAM_GLES, max_ver, max_size))
    }

    pub fn capset(&self, capset_id: u32, version: u32) -> Result<Vec<u8>, String> {
        if capset_id != CAPSET_GFXSTREAM_GLES {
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

    pub fn submit_command(&self, ctx_id: u32, cmd_buf: &mut [u8]) -> Result<(), String> {
        let mut cmd = StreamCommand {
            ctx_id,
            cmd_size: cmd_buf.len() as u32,
            cmd: cmd_buf.as_mut_ptr(),
            num_in_fences: 0,
            fences: std::ptr::null_mut(),
        };
        // SAFETY: `cmd.cmd` points to `cmd.cmd_size` valid bytes for the duration of the call.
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
