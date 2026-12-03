//! Layer-list swapchain buffer and `wlr_allocator` for zero-guest-GLES composition.

use crate::{
    proto::ComposeLayer,
    sys::{
        WLR_BUFFER_CAP_DATA_PTR, container_of, wlr_allocator, wlr_allocator_init,
        wlr_allocator_interface, wlr_buffer, wlr_buffer_impl, wlr_buffer_init, wlr_buffer_unlock,
        wlr_drm_format,
    },
};
use std::{
    ffi::{c_int, c_void},
    mem, ptr,
};

#[repr(C)]
pub(crate) struct RosettaSwapchainBuffer {
    pub(crate) base: wlr_buffer,
    pub(crate) layers: Vec<ComposeLayer>,
    pub(crate) retained: Vec<*mut wlr_buffer>,
}

impl RosettaSwapchainBuffer {
    pub(crate) fn clear(&mut self) {
        for buf in self.retained.drain(..) {
            // SAFETY: each entry in `retained` was locked with `wlr_buffer_lock`.
            unsafe {
                wlr_buffer_unlock(buf);
            }
        }
        self.layers.clear();
    }
}

#[repr(C)]
struct RosettaAllocator {
    base: wlr_allocator,
}

static SWAPCHAIN_BUFFER_IMPL: wlr_buffer_impl = wlr_buffer_impl {
    destroy: Some(swapchain_buffer_destroy),
    get_dmabuf: None,
    get_shm: None,
    begin_data_ptr_access: Some(swapchain_buffer_begin_data_ptr_access),
    end_data_ptr_access: Some(swapchain_buffer_end_data_ptr_access),
};

static ROSETTA_ALLOCATOR_IMPL: wlr_allocator_interface = wlr_allocator_interface {
    create_buffer: Some(rosetta_alloc_create_buffer),
    destroy: Some(rosetta_alloc_destroy),
};

/// Returns the underlying `RosettaSwapchainBuffer` if `buffer` came from `RosettaAllocator`.
///
/// # Safety
/// `buffer` must be null or a valid `wlr_buffer` pointer.
pub(crate) unsafe fn swapchain_buffer_from_wlr(
    buffer: *mut wlr_buffer,
) -> *mut RosettaSwapchainBuffer {
    if buffer.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `buffer` is valid; comparing `impl_` identifies our subtype.
    unsafe {
        if (*buffer).impl_ != &raw const SWAPCHAIN_BUFFER_IMPL {
            return ptr::null_mut();
        }
        container_of!(buffer, RosettaSwapchainBuffer, base)
    }
}

pub(crate) fn create_allocator() -> *mut wlr_allocator {
    // SAFETY: zeroed `wlr_allocator` is initialized immediately by `wlr_allocator_init`.
    let alloc = Box::new(RosettaAllocator {
        base: unsafe { mem::zeroed() },
    });
    let raw = Box::into_raw(alloc);
    // SAFETY: `raw` stays pinned until `rosetta_alloc_destroy` frees it.
    unsafe {
        wlr_allocator_init(
            &raw mut (*raw).base,
            &raw const ROSETTA_ALLOCATOR_IMPL,
            WLR_BUFFER_CAP_DATA_PTR,
        );
        &raw mut (*raw).base
    }
}

unsafe extern "C" fn swapchain_buffer_destroy(wlr_buf: *mut wlr_buffer) {
    // SAFETY: `wlr_buf` is embedded inside a `Box<RosettaSwapchainBuffer>`.
    unsafe {
        let raw = container_of!(wlr_buf, RosettaSwapchainBuffer, base);
        let mut buf = Box::from_raw(raw);
        buf.clear();
    }
}

unsafe extern "C" fn swapchain_buffer_begin_data_ptr_access(
    _buffer: *mut wlr_buffer,
    _flags: u32,
    _data: *mut *mut c_void,
    _format: *mut u32,
    _stride: *mut usize,
) -> bool {
    // Rosetta output swapchain buffers carry GPU composition layer lists, not CPU pixels.
    false
}

unsafe extern "C" fn swapchain_buffer_end_data_ptr_access(_buffer: *mut wlr_buffer) {}

unsafe extern "C" fn rosetta_alloc_create_buffer(
    _wlr_alloc: *mut wlr_allocator,
    width: c_int,
    height: c_int,
    _format: *const wlr_drm_format,
) -> *mut wlr_buffer {
    // SAFETY: zeroed `wlr_buffer` is initialized immediately by `wlr_buffer_init`.
    let buf = Box::new(RosettaSwapchainBuffer {
        base: unsafe { mem::zeroed() },
        layers: Vec::new(),
        retained: Vec::new(),
    });
    let raw = Box::into_raw(buf);
    // SAFETY: `raw` remains pinned until `swapchain_buffer_destroy` frees it.
    unsafe {
        wlr_buffer_init(
            &raw mut (*raw).base,
            &raw const SWAPCHAIN_BUFFER_IMPL,
            width,
            height,
        );
        &raw mut (*raw).base
    }
}

unsafe extern "C" fn rosetta_alloc_destroy(wlr_alloc: *mut wlr_allocator) {
    // SAFETY: `wlr_alloc` is embedded in a `Box<RosettaAllocator>`.
    unsafe {
        let raw = container_of!(wlr_alloc, RosettaAllocator, base);
        drop(Box::from_raw(raw));
    }
}
