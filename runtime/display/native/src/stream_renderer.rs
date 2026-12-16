//! Direct C FFI wrapper over unmodified libgfxstream_backend.so's `stream_renderer_*` API
//! (`3rdparty/gfxstream/host/include/gfxstream/virtio-gpu-gfxstream-renderer.h`).

use std::ffi::{c_char, c_int, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::OnceLock;

use log::warn;
use magma_gpu::util::{
    Handle as MagmaHandle, MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF, MAGMA_GPU_HANDLE_TYPE_MEM_SHM,
    OwnedDescriptor,
};
use ndk::hardware_buffer::HardwareBufferDesc;
use ndk::hardware_buffer_format::HardwareBufferFormat;

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/stream_renderer_sys.rs"));
}

use sys::{
    stream_renderer_context_create, stream_renderer_context_destroy, stream_renderer_create_blob,
    stream_renderer_create_fence, stream_renderer_ctx_attach_resource,
    stream_renderer_ctx_detach_resource, stream_renderer_export_blob, stream_renderer_export_fence,
    stream_renderer_fill_caps, stream_renderer_get_cap_set, stream_renderer_init,
    stream_renderer_resource_attach_iov, stream_renderer_resource_create,
    stream_renderer_resource_detach_iov, stream_renderer_resource_unref,
    stream_renderer_submit_cmd, stream_renderer_teardown, stream_renderer_transfer_read_iov,
    stream_renderer_transfer_write_iov,
};

// Exact capset IDs from 3rdparty/gfxstream/host/virtgpu_gfxstream_protocol.h.
pub const CAPSET_GFXSTREAM_VULKAN: u32 = 3;
pub const CAPSET_GFXSTREAM_GLES: u32 = 8;

pub const FLAG_FENCE: u32 = sys::STREAM_RENDERER_FLAG_FENCE;
pub const FLAG_FENCE_SHAREABLE: u32 = sys::STREAM_RENDERER_FLAG_FENCE_SHAREABLE;

const PARAM_USER_DATA: u64 = sys::STREAM_RENDERER_PARAM_USER_DATA as u64;
const PARAM_RENDERER_FLAGS: u64 = sys::STREAM_RENDERER_PARAM_RENDERER_FLAGS as u64;
const PARAM_FENCE_CALLBACK: u64 = sys::STREAM_RENDERER_PARAM_FENCE_CALLBACK as u64;
const PARAM_WIN0_WIDTH: u64 = sys::STREAM_RENDERER_PARAM_WIN0_WIDTH as u64;
const PARAM_WIN0_HEIGHT: u64 = sys::STREAM_RENDERER_PARAM_WIN0_HEIGHT as u64;

const RENDERER_FLAG_USE_EGL: u64 = sys::STREAM_RENDERER_FLAGS_USE_EGL_BIT as u64;
const RENDERER_FLAG_USE_SURFACELESS: u64 = sys::STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT as u64;
const RENDERER_FLAG_USE_GLES: u64 = sys::STREAM_RENDERER_FLAGS_USE_GLES_BIT as u64;
const RENDERER_FLAG_USE_VK: u64 = sys::STREAM_RENDERER_FLAGS_USE_VK_BIT as u64;
const RENDERER_FLAG_USE_EXTERNAL_BLOB: u64 = sys::STREAM_RENDERER_FLAGS_USE_EXTERNAL_BLOB as u64;

const STREAM_HANDLE_TYPE_MEM_OPAQUE_FD: u32 = sys::STREAM_HANDLE_TYPE_MEM_OPAQUE_FD;
const STREAM_HANDLE_TYPE_MEM_DMABUF: u32 = sys::STREAM_HANDLE_TYPE_MEM_DMABUF;
const STREAM_HANDLE_TYPE_MEM_SHM: u32 = sys::STREAM_HANDLE_TYPE_MEM_SHM;
pub const STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD: u32 = sys::STREAM_HANDLE_TYPE_SIGNAL_SYNC_FD;
const STREAM_HANDLE_TYPE_PLATFORM_AHB: u32 = sys::STREAM_HANDLE_TYPE_PLATFORM_AHB;

const HAL_PIXEL_FORMAT_BGRA_8888: i32 = 5;
const HAL_PIXEL_FORMAT_YCBCR_420_888: i32 = 0x23;
const HAL_PIXEL_FORMAT_YCBCR_P010: i32 = 0x36;

const NATIVE_HANDLE_MAX_FDS: c_int = 1024;
const NATIVE_HANDLE_MAX_INTS: c_int = 1024;

pub type StreamBox = sys::stream_renderer_box;
pub type ResourceCreateArgs = sys::stream_renderer_resource_create_args;
pub type StreamCreateBlob = sys::stream_renderer_create_blob;
pub type StreamFence = sys::stream_renderer_fence;
pub type StreamHandle = sys::stream_renderer_handle;
type StreamParam = sys::stream_renderer_param;
type StreamCommand = sys::stream_renderer_command;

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

pub struct GfxstreamRenderer {
    vulkan_enabled: bool,
    // Kept alive until teardown completes so fence callback user_data stays valid.
    _fence_cookie: *mut c_void,
    drop_cookie: fn(*mut c_void),
}

// SAFETY: `GfxstreamRenderer` lifecycle (`init` / `Drop::drop` -> `stream_renderer_teardown`)
// is owned by `RendererState` and torn down only after all Kumquat client threads have exited.
// Concurrent pipe transfers, resource unrefs, and context teardown rely on `VirtioGpuFrontend`'s
// internal locking (`mStateMutex` and per-resource `IovState::mutex`).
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

    pub fn create_context(ctx_id: u32, context_init: u32, name: &[u8]) -> Result<(), String> {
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

    pub fn destroy_context(ctx_id: u32) {
        // SAFETY: `ctx_id` was created by `create_context`.
        unsafe { stream_renderer_context_destroy(ctx_id) };
    }

    pub fn ctx_attach_resource(ctx_id: u32, res_id: u32) {
        // SAFETY: Valid renderer context and resource handles.
        unsafe { stream_renderer_ctx_attach_resource(ctx_id as c_int, res_id as c_int) };
    }

    pub fn ctx_detach_resource(ctx_id: u32, res_id: u32) {
        // SAFETY: Valid renderer context and resource handles.
        unsafe { stream_renderer_ctx_detach_resource(ctx_id as c_int, res_id as c_int) };
    }

    pub fn resource_create_3d(mut args: ResourceCreateArgs) -> Result<(), String> {
        // SAFETY: `args` is a valid stack struct; passing null iovecs with count 0.
        let rc = unsafe { stream_renderer_resource_create(&mut args, std::ptr::null_mut(), 0) };
        check_rc("stream_renderer_resource_create", rc)
    }

    pub fn attach_backing(res_id: u32, base: *mut c_void, len: usize) -> Result<(), String> {
        let mut iov = libc::iovec {
            iov_base: base,
            iov_len: len,
        };
        // SAFETY: Caller keeps the backing memory mapped until `detach_backing` is called.
        let rc = unsafe { stream_renderer_resource_attach_iov(res_id as c_int, &mut iov, 1) };
        check_rc("stream_renderer_resource_attach_iov", rc)
    }

    pub fn detach_backing(res_id: u32) {
        // SAFETY: Detaching previously attached iovecs before unmapping backing memory.
        unsafe {
            stream_renderer_resource_detach_iov(
                res_id as c_int,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
    }

    pub fn unref_resource(res_id: u32) {
        // SAFETY: Releasing a renderer resource created via `resource_create_3d`.
        unsafe { stream_renderer_resource_unref(res_id) };
    }

    pub fn transfer_write(mut req: TransferRequest) -> Result<(), String> {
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

    pub fn transfer_read(mut req: TransferRequest) -> Result<(), String> {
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

    pub fn create_fence(fence: &StreamFence) -> Result<(), String> {
        // SAFETY: `fence` is a valid reference.
        let rc = unsafe { stream_renderer_create_fence(fence) };
        check_rc("stream_renderer_create_fence", rc)
    }

    pub fn export_fence(fence_id: u64) -> Result<MagmaHandle, String> {
        let mut handle = StreamHandle::default();
        // SAFETY: `handle` is a valid output struct.
        let rc = unsafe { stream_renderer_export_fence(fence_id, &mut handle) };
        check_rc("stream_renderer_export_fence", rc)?;
        stream_handle_to_magma(handle)
    }

    pub fn create_blob(ctx_id: u32, res_id: u32, blob: &StreamCreateBlob) -> Result<(), String> {
        // SAFETY: `blob` is a valid reference; null iovecs/handle for HOST3D and ring blobs.
        let rc = unsafe {
            stream_renderer_create_blob(ctx_id, res_id, blob, std::ptr::null(), 0, std::ptr::null())
        };
        check_rc("stream_renderer_create_blob", rc)
    }

    pub fn export_blob_raw(res_id: u32) -> Result<StreamHandle, String> {
        let mut handle = StreamHandle::default();
        // SAFETY: `handle` is a valid output struct.
        let rc = unsafe { stream_renderer_export_blob(res_id, &mut handle) };
        check_rc("stream_renderer_export_blob", rc)?;
        Ok(handle)
    }

    pub fn finalize_exported_blob(
        res_id: u32,
        handle: StreamHandle,
        expected_size: u64,
    ) -> Result<MagmaHandle, String> {
        match handle.handle_type {
            STREAM_HANDLE_TYPE_PLATFORM_AHB => {
                let ahb = handle.os_handle as usize as *mut c_void;
                let dmabuf_fd = ahb_to_dmabuf_fd(ahb, expected_size)?;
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

/// Header prefix of AOSP `<cutils/native_handle.h>` `native_handle_t`,
/// followed immediately in memory by `num_fds` file descriptors and `num_ints` ints.
#[repr(C)]
struct NativeHandle {
    version: c_int,
    num_fds: c_int,
    num_ints: c_int,
}

type AhbGetNativeHandleFn =
    unsafe extern "C" fn(buffer: *const ndk_sys::AHardwareBuffer) -> *const NativeHandle;

fn ahb_get_native_handle_fn() -> Result<AhbGetNativeHandleFn, String> {
    static GET_NATIVE_HANDLE: OnceLock<Option<AhbGetNativeHandleFn>> = OnceLock::new();
    let cached = *GET_NATIVE_HANDLE.get_or_init(|| {
        // SAFETY: `libnativewindow.so` is an Android system library kept loaded when it provides
        // the symbol, and closed immediately if lookup fails.
        let lib = unsafe {
            libc::dlopen(
                c"libnativewindow.so".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        let mut sym = if !lib.is_null() {
            // SAFETY: `lib` is a valid `dlopen` handle and the symbol name is NUL-terminated.
            unsafe { libc::dlsym(lib, c"AHardwareBuffer_getNativeHandle".as_ptr()) }
        } else {
            std::ptr::null_mut()
        };
        if sym.is_null() {
            if !lib.is_null() {
                // SAFETY: `lib` did not provide the symbol; release the unused handle.
                unsafe { libc::dlclose(lib) };
            }
            // SAFETY: Fallback lookup in global symbol scope with NUL-terminated name.
            sym = unsafe {
                libc::dlsym(
                    libc::RTLD_DEFAULT,
                    c"AHardwareBuffer_getNativeHandle".as_ptr(),
                )
            };
        }
        if sym.is_null() {
            None
        } else {
            // SAFETY: Matches AOSP `const native_handle_t* AHardwareBuffer_getNativeHandle(const AHardwareBuffer*)`.
            Some(unsafe { std::mem::transmute_copy(&sym) })
        }
    });
    cached.ok_or_else(|| {
        "AHardwareBuffer_getNativeHandle symbol unavailable in libnativewindow.so".to_owned()
    })
}

fn min_expected_ahb_bytes(desc: &HardwareBufferDesc, expected_size: u64) -> u64 {
    let layers = u64::from(desc.layers.max(1));
    let pixels = u64::from(desc.stride.max(desc.width))
        .saturating_mul(u64::from(desc.height))
        .saturating_mul(layers);
    let ahb_min = if desc.format == HardwareBufferFormat::BLOB {
        u64::from(desc.width).saturating_mul(layers)
    } else if desc.format == HardwareBufferFormat::from(HAL_PIXEL_FORMAT_YCBCR_420_888) {
        pixels.saturating_mul(3) / 2
    } else if desc.format == HardwareBufferFormat::from(HAL_PIXEL_FORMAT_YCBCR_P010) {
        pixels.saturating_mul(3)
    } else {
        let bpp: u64 = if desc.format == HardwareBufferFormat::from(HAL_PIXEL_FORMAT_BGRA_8888) {
            4
        } else {
            match desc.format {
                HardwareBufferFormat::R16G16B16A16_FLOAT => 8,
                HardwareBufferFormat::R8G8B8A8_UNORM
                | HardwareBufferFormat::R8G8B8X8_UNORM
                | HardwareBufferFormat::R10G10B10A2_UNORM => 4,
                HardwareBufferFormat::R8G8B8_UNORM => 3,
                HardwareBufferFormat::R5G6B5_UNORM => 2,
                _ => 1,
            }
        };
        pixels.saturating_mul(bpp)
    };
    expected_size.max(ahb_min)
}

fn ahb_to_dmabuf_fd(ahb: *mut c_void, expected_size: u64) -> Result<OwnedFd, String> {
    let Some(ahb_ptr) = std::ptr::NonNull::new(ahb.cast::<ndk_sys::AHardwareBuffer>()) else {
        return Err("exported AHardwareBuffer pointer is null".into());
    };
    // SAFETY: Every `STREAM_HANDLE_TYPE_PLATFORM_AHB` returned by `stream_renderer_export_blob`
    // transfers one owned `AHardwareBuffer` reference to the VMM; dropping `ahb_guard` releases it.
    let ahb_guard = unsafe { ndk::hardware_buffer::HardwareBufferRef::from_ptr(ahb_ptr) };

    let get_native_handle = ahb_get_native_handle_fn()?;
    // SAFETY: `ahb_guard` holds a live `AHardwareBuffer` reference across the call and handle scan.
    let nh = unsafe { get_native_handle(ahb_guard.as_ptr()) };
    if nh.is_null() {
        return Err("AHardwareBuffer_getNativeHandle returned null".into());
    }
    if !(nh as usize).is_multiple_of(std::mem::align_of::<NativeHandle>()) {
        return Err(format!("AHB native_handle pointer misaligned: {:p}", nh));
    }

    // SAFETY: `nh` is a non-null, properly aligned `native_handle_t*` owned by `ahb_guard`.
    let hdr = unsafe { std::ptr::read(nh) };
    let expected_version = std::mem::size_of::<NativeHandle>() as c_int;
    if hdr.version != expected_version {
        return Err(format!(
            "AHB native_handle version mismatch: got {}, expected {expected_version}",
            hdr.version
        ));
    }
    if hdr.num_fds <= 0 || hdr.num_fds > NATIVE_HANDLE_MAX_FDS {
        return Err(format!(
            "AHB native_handle invalid numFds={} (expected 1..={NATIVE_HANDLE_MAX_FDS})",
            hdr.num_fds
        ));
    }
    if hdr.num_ints < 0 || hdr.num_ints > NATIVE_HANDLE_MAX_INTS {
        return Err(format!(
            "AHB native_handle invalid numInts={} (expected 0..={NATIVE_HANDLE_MAX_INTS})",
            hdr.num_ints
        ));
    }

    let num_fds = hdr.num_fds as usize;
    // SAFETY: Per `<cutils/native_handle.h>`, `data[0..numFds]` immediately follows `NativeHandle`
    // and remains valid while `ahb_guard` is alive.
    let fds = unsafe { std::slice::from_raw_parts(nh.add(1).cast::<c_int>(), num_fds) };

    let desc = ahb_guard.describe();
    let min_expected_bytes = min_expected_ahb_bytes(&desc, expected_size);

    // Scan in original handle order so the primary buffer FD (`fd[0]`) wins over
    // trailing vendor metadata DMA-BUF FDs (which can be larger than small Vulkan blobs).
    let mut selected_fd: Option<c_int> = None;
    let mut largest_dmabuf: Option<(c_int, u64)> = None;
    for &fd in fds {
        if fd < 0 {
            continue;
        }
        if let Some(size) = probe_dmabuf_size(fd) {
            if largest_dmabuf.is_none_or(|(_, best)| size > best) {
                largest_dmabuf = Some((fd, size));
            }
            if size >= min_expected_bytes {
                selected_fd = Some(fd);
                break;
            }
        }
    }

    let primary_fd = if let Some(fd) = selected_fd {
        fd
    } else if let Some((fd, size)) = largest_dmabuf {
        warn!(
            "AHB native_handle had no DMA-BUF >= {min_expected_bytes} bytes; \
             falling back to largest DMA-BUF fd {fd} ({size} bytes)"
        );
        fd
    } else {
        return Err(format!(
            "AHB native_handle contained no DMA-BUF fd (checked {num_fds} fds)"
        ));
    };

    // SAFETY: `primary_fd` is a valid borrowed FD from `nh->data[0..numFds]`; duplicate it without
    // closing the borrowed descriptor so `ahb_guard` can release cleanly on return.
    let dup_fd = unsafe { libc::fcntl(primary_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(format!(
            "fcntl(F_DUPFD_CLOEXEC) failed for AHB DMA-BUF fd {primary_fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `dup_fd` is a newly duplicated file descriptor owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(dup_fd) })
}

fn probe_dmabuf_size(fd: c_int) -> Option<u64> {
    let target = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    if !target.to_string_lossy().contains("dmabuf") {
        return None;
    }
    // SAFETY: `fd` is a valid DMA-BUF descriptor; `SEEK_END` queries its byte length without
    // triggering `DMA_BUF_IOCTL_SYNC` CPU cache maintenance.
    let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    if size <= 0 {
        if size == 0 {
            // SAFETY: Restores the file offset to 0 on the same valid descriptor.
            let _ = unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
        }
        return None;
    }
    // SAFETY: Restores the file offset to 0 on the same valid descriptor.
    let _ = unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
    Some(size as u64)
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
