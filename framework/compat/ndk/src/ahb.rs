//! Private AOSP `libnativewindow.so` `AHardwareBuffer_getNativeHandle` wrapper and
//! `<cutils/native_handle.h>` header validation.

use std::ffi::c_int;

pub const NATIVE_HANDLE_MAX_FDS: c_int = 1024;
pub const NATIVE_HANDLE_MAX_INTS: c_int = 1024;

/// Header prefix of AOSP `<cutils/native_handle.h>` `native_handle_t`,
/// followed immediately in memory by `num_fds` file descriptors and `num_ints` ints.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeHandle {
    pub version: c_int,
    pub num_fds: c_int,
    pub num_ints: c_int,
}

/// Validates a `<cutils/native_handle.h>` pointer and returns its borrowed FD slice.
///
/// # Safety
/// If non-null, `nh` must point to a live `native_handle_t` whose trailing `data[0..num_fds]`
/// array remains valid and immutable for the entire lifetime `'a`.
pub unsafe fn native_handle_fds<'a>(nh: *const NativeHandle) -> Result<&'a [c_int], String> {
    if nh.is_null() {
        return Err("AHardwareBuffer_getNativeHandle returned null".to_owned());
    }
    if !(nh as usize).is_multiple_of(std::mem::align_of::<NativeHandle>()) {
        return Err(format!("AHB native_handle pointer misaligned: {nh:p}"));
    }

    // SAFETY: `nh` is non-null, properly aligned, and points to a live `NativeHandle`.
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
    // SAFETY: Per `<cutils/native_handle.h>`, `data[0..num_fds]` immediately follows `NativeHandle`
    // and remains valid for `'a`.
    Ok(unsafe { std::slice::from_raw_parts(nh.add(1).cast::<c_int>(), num_fds) })
}

#[cfg(target_os = "android")]
mod android_ahb {
    use std::ffi::{c_int, c_void};
    use std::sync::OnceLock;

    use crate::dl::load_sym_from;

    use super::{NativeHandle, native_handle_fds};

    type AhbGetNativeHandleFn = unsafe extern "C" fn(buffer: *const c_void) -> *const NativeHandle;

    fn ahb_get_native_handle_fn() -> Result<AhbGetNativeHandleFn, String> {
        static GET_NATIVE_HANDLE: OnceLock<Option<AhbGetNativeHandleFn>> = OnceLock::new();
        let cached = *GET_NATIVE_HANDLE.get_or_init(|| {
            // SAFETY: Matches AOSP `const native_handle_t* AHardwareBuffer_getNativeHandle(const AHardwareBuffer*)`.
            unsafe {
                load_sym_from::<AhbGetNativeHandleFn>(
                    c"libnativewindow.so",
                    c"AHardwareBuffer_getNativeHandle",
                )
            }
        });
        cached.ok_or_else(|| {
            "AHardwareBuffer_getNativeHandle symbol unavailable in libnativewindow.so".to_owned()
        })
    }

    /// Queries the borrowed native file descriptors backing an `AHardwareBuffer*` via AOSP's
    /// private `AHardwareBuffer_getNativeHandle` symbol in `libnativewindow.so`.
    ///
    /// # Safety
    /// `buffer` must point to a live `AHardwareBuffer` whose reference count stays non-zero for
    /// the entire lifetime `'a` of the returned slice.
    pub unsafe fn hardware_buffer_fds<'a>(buffer: *const c_void) -> Result<&'a [c_int], String> {
        if buffer.is_null() {
            return Err("AHardwareBuffer pointer is null".to_owned());
        }
        let get_native_handle = ahb_get_native_handle_fn()?;
        // SAFETY: Caller guarantees `buffer` is a live `AHardwareBuffer` for `'a`.
        let nh = unsafe { get_native_handle(buffer) };
        // SAFETY: `nh` is owned by `buffer` and remains valid for `'a`.
        unsafe { native_handle_fds(nh) }
    }
}

#[cfg(target_os = "android")]
pub use android_ahb::hardware_buffer_fds;

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct TestHandle<const N: usize> {
        hdr: NativeHandle,
        data: [c_int; N],
    }

    #[test]
    fn extracts_valid_fd_slice() {
        let handle = TestHandle {
            hdr: NativeHandle {
                version: std::mem::size_of::<NativeHandle>() as c_int,
                num_fds: 2,
                num_ints: 1,
            },
            data: [11, 22, 99],
        };
        // SAFETY: `handle` lives for the duration of the borrow and matches `native_handle_t` layout.
        let fds = unsafe { native_handle_fds(std::ptr::addr_of!(handle.hdr)) }.unwrap();
        assert_eq!(fds, &[11, 22]);
    }

    #[test]
    fn rejects_null_misaligned_and_invalid_headers() {
        // SAFETY: Passing null is explicitly handled by `native_handle_fds`.
        assert!(unsafe { native_handle_fds(std::ptr::null()) }.is_err());

        let unaligned_bytes = [0u8; std::mem::size_of::<NativeHandle>() + 4];
        let unaligned_ptr = unaligned_bytes
            .as_ptr()
            .wrapping_add(1)
            .cast::<NativeHandle>();
        // SAFETY: Misalignment check fires before any read.
        assert!(unsafe { native_handle_fds(unaligned_ptr) }.is_err());

        let bad_version = NativeHandle {
            version: 0,
            num_fds: 1,
            num_ints: 0,
        };
        // SAFETY: `bad_version` is live and properly aligned.
        assert!(unsafe { native_handle_fds(&raw const bad_version) }.is_err());

        let zero_fds = NativeHandle {
            version: std::mem::size_of::<NativeHandle>() as c_int,
            num_fds: 0,
            num_ints: 0,
        };
        // SAFETY: `zero_fds` is live and properly aligned.
        assert!(unsafe { native_handle_fds(&raw const zero_fds) }.is_err());

        let too_many_fds = NativeHandle {
            version: std::mem::size_of::<NativeHandle>() as c_int,
            num_fds: NATIVE_HANDLE_MAX_FDS + 1,
            num_ints: 0,
        };
        // SAFETY: `too_many_fds` is live and properly aligned.
        assert!(unsafe { native_handle_fds(&raw const too_many_fds) }.is_err());

        let bad_ints = NativeHandle {
            version: std::mem::size_of::<NativeHandle>() as c_int,
            num_fds: 1,
            num_ints: -1,
        };
        // SAFETY: `bad_ints` is live and properly aligned.
        assert!(unsafe { native_handle_fds(&raw const bad_ints) }.is_err());
    }
}
