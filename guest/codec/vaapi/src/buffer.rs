//! VA-API buffer lifecycle and `VAEncCodedBufferType` -> `VACodedBufferSegment` mapping.

use crate::{
    driver::{Buffer, CodedBuffer, get_driver},
    encode,
    picture::DEFAULT_SYNC_TIMEOUT,
    sys,
};
use std::{
    ffi::{c_uint, c_void},
    time::Duration,
};

const MAX_VA_BUFFER_BYTES: usize = 256 * 1024 * 1024;

pub(crate) unsafe extern "C" fn va_create_buffer(
    ctx: sys::VADriverContextP,
    _context: sys::VAContextID,
    buf_type: sys::VABufferType,
    size: c_uint,
    num_elements: c_uint,
    data: *mut c_void,
    buf_id: *mut sys::VABufferID,
) -> sys::VAStatus {
    if buf_id.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    let Some(raw_bytes) = (size as usize).checked_mul(num_elements as usize) else {
        return sys::VA_STATUS_ERROR_ALLOCATION_FAILED as sys::VAStatus;
    };
    if raw_bytes > MAX_VA_BUFFER_BYTES {
        return sys::VA_STATUS_ERROR_ALLOCATION_FAILED as sys::VAStatus;
    }
    let is_coded = buf_type == sys::VAEncCodedBufferType;
    let alloc_len = if is_coded { 1 } else { raw_bytes.max(1) };
    let mut vec = Vec::new();
    if vec.try_reserve_exact(alloc_len).is_err() {
        return sys::VA_STATUS_ERROR_ALLOCATION_FAILED as sys::VAStatus;
    }
    vec.resize(alloc_len, 0u8);
    let mut mem = vec.into_boxed_slice();
    if !is_coded && !data.is_null() && raw_bytes > 0 {
        // SAFETY: `data` points to `size * num_elements` (`raw_bytes`) readable bytes per libva contract.
        unsafe {
            std::ptr::copy_nonoverlapping(data.cast::<u8>(), mem.as_mut_ptr(), raw_bytes);
        }
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    let id = st.alloc_id();
    st.buffers.insert(
        id,
        Buffer {
            buf_type,
            elem_size: size,
            num_elements,
            data: mem,
            coded: is_coded.then(CodedBuffer::new),
        },
    );
    // SAFETY: `buf_id` was checked non-null.
    unsafe { *buf_id = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_buffer_set_num_elements(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    num: c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    let Some(b) = st.buffers.get_mut(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    if b.buf_type != sys::VAEncCodedBufferType
        && (b.elem_size as usize)
            .checked_mul(num as usize)
            .is_none_or(|len| len > b.data.len())
    {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    b.num_elements = num;
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_map_buffer(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    pbuf: *mut *mut c_void,
) -> sys::VAStatus {
    if pbuf.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let is_coded = {
        let st = d.lock_state();
        let Some(b) = st.buffers.get(&buf_id) else {
            return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
        };
        b.buf_type == sys::VAEncCodedBufferType
    };
    if is_coded {
        let sync_st = encode::sync_coded_buffer(d, buf_id, Some(DEFAULT_SYNC_TIMEOUT));
        if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
            return sync_st;
        }
    }
    let mut st = d.lock_state();
    let Some(b) = st.buffers.get_mut(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    let ptr = if b.buf_type == sys::VAEncCodedBufferType {
        b.coded.get_or_insert_with(CodedBuffer::new).segment_ptr()
    } else {
        b.data.as_mut_ptr().cast::<c_void>()
    };
    // SAFETY: `pbuf` is non-null; both boxed `VACodedBufferSegment` and boxed `data` keep stable
    // heap addresses until the next encode into `buf_id` or `vaDestroyBuffer`.
    unsafe { *pbuf = ptr };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_unmap_buffer(
    _ctx: sys::VADriverContextP,
    _buf_id: sys::VABufferID,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_sync_buffer(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    timeout_ns: u64,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let is_coded = {
        let st = d.lock_state();
        let Some(b) = st.buffers.get(&buf_id) else {
            return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
        };
        b.buf_type == sys::VAEncCodedBufferType
    };
    if is_coded {
        let budget = (timeout_ns != u64::MAX).then(|| Duration::from_nanos(timeout_ns));
        return encode::sync_coded_buffer(d, buf_id, budget);
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_destroy_buffer(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if d.lock_state().buffers.remove(&buf_id).is_some() {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus
    }
}

pub(crate) unsafe extern "C" fn va_buffer_info(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    buf_type: *mut sys::VABufferType,
    size: *mut c_uint,
    num: *mut c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let st = d.lock_state();
    let Some(b) = st.buffers.get(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    // SAFETY: Each optional out-pointer is checked for null before writing.
    unsafe {
        if !buf_type.is_null() {
            *buf_type = b.buf_type;
        }
        if !size.is_null() {
            *size = b.elem_size;
        }
        if !num.is_null() {
            *num = b.num_elements;
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
