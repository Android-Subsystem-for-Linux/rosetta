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
    use std::fmt;
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::RawFd;
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use crate::dl::{libnativewindow, load_bindgen_fn, load_sym_from};

    use super::{NativeHandle, native_handle_fds};

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        reason = "bindgen API 31+ typedef output from NDK <android/hardware_buffer.h>"
    )]
    mod ext {
        include!(concat!(env!("OUT_DIR"), "/ahb_ext_sys.rs"));
    }

    type AhbGetNativeHandleFn = unsafe extern "C" fn(buffer: *const c_void) -> *const NativeHandle;

    fn status_to_io_error(rc: c_int, op: &str) -> io::Error {
        if let Some(errno) = rc.checked_neg().filter(|&e| e > 0) {
            io::Error::from_raw_os_error(errno)
        } else {
            io::Error::other(format!("{op} failed (rc={rc})"))
        }
    }

    fn api31_ahb_get_id() -> ext::AslAhbGetIdFn {
        static GET_ID: OnceLock<ext::AslAhbGetIdFn> = OnceLock::new();
        *GET_ID.get_or_init(|| {
            // SAFETY: Typedef matches NDK `AHardwareBuffer_getId` (API 31+).
            unsafe { load_bindgen_fn(libnativewindow(), c"AHardwareBuffer_getId") }
        })
    }

    /// Thread-safe RAII wrapper owning one strong reference (`+1`) to an Android `AHardwareBuffer`.
    pub struct OwnedAhb {
        ptr: NonNull<ndk_sys::AHardwareBuffer>,
    }

    // SAFETY: Android `AHardwareBuffer` refcounting and immutable descriptor metadata are thread-safe.
    unsafe impl Send for OwnedAhb {}
    // SAFETY: Shared references only query metadata or pass the raw pointer to thread-safe NDK APIs.
    unsafe impl Sync for OwnedAhb {}

    impl fmt::Debug for OwnedAhb {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("OwnedAhb").field("ptr", &self.ptr).finish()
        }
    }

    impl OwnedAhb {
        /// Takes ownership of an already-acquired non-null `AHardwareBuffer*` (`+1` refcount).
        ///
        /// # Safety
        /// Caller transfers ownership of one strong `AHardwareBuffer` reference to `OwnedAhb`.
        pub unsafe fn from_raw(ptr: NonNull<ndk_sys::AHardwareBuffer>) -> Self {
            Self { ptr }
        }

        /// Acquires a new strong reference (`AHardwareBuffer_acquire`) from a borrowed live pointer.
        ///
        /// # Safety
        /// `ptr` must point to a live `AHardwareBuffer` with a non-zero reference count during this call.
        pub unsafe fn acquire_from_borrowed(ptr: NonNull<ndk_sys::AHardwareBuffer>) -> Self {
            // SAFETY: Caller guarantees `ptr` is a live `AHardwareBuffer`.
            unsafe { ndk_sys::AHardwareBuffer_acquire(ptr.as_ptr()) };
            Self { ptr }
        }

        /// Allocates a single-layer `AHardwareBuffer` matching `(width, height, format, usage)`.
        pub fn allocate(width: u32, height: u32, format: u32, usage: u64) -> io::Result<Self> {
            let desc = ndk_sys::AHardwareBuffer_Desc {
                width,
                height,
                layers: 1,
                format,
                usage,
                stride: 0,
                rfu0: 0,
                rfu1: 0,
            };
            let mut out: *mut ndk_sys::AHardwareBuffer = std::ptr::null_mut();
            // SAFETY: `desc` is initialized and `out` is valid stack output storage.
            let rc = unsafe { ndk_sys::AHardwareBuffer_allocate(&desc, &mut out) };
            if rc != 0 {
                return Err(status_to_io_error(rc, "AHardwareBuffer_allocate"));
            }
            let ptr = NonNull::new(out).ok_or_else(|| {
                io::Error::other("AHardwareBuffer_allocate returned null on success")
            })?;
            Ok(Self { ptr })
        }

        pub fn as_ptr(&self) -> *mut ndk_sys::AHardwareBuffer {
            self.ptr.as_ptr()
        }

        pub fn as_non_null(&self) -> NonNull<ndk_sys::AHardwareBuffer> {
            self.ptr
        }

        /// Consumes this wrapper and transfers ownership of its `+1` reference to the caller.
        pub fn into_raw(self) -> *mut ndk_sys::AHardwareBuffer {
            let ptr = self.ptr.as_ptr();
            std::mem::forget(self);
            ptr
        }

        /// Unlocks a previously CPU-locked `AHardwareBuffer`.
        pub fn unlock(&self) -> io::Result<()> {
            // SAFETY: `self.ptr` is a live owned `AHardwareBuffer*` and a null fence pointer is
            // permitted by NDK `AHardwareBuffer_unlock`.
            let rc =
                unsafe { ndk_sys::AHardwareBuffer_unlock(self.ptr.as_ptr(), std::ptr::null_mut()) };
            if rc != 0 {
                return Err(status_to_io_error(rc, "AHardwareBuffer_unlock"));
            }
            Ok(())
        }

        /// Returns the immutable `AHardwareBuffer_Desc` metadata for this buffer.
        pub fn describe(&self) -> ndk_sys::AHardwareBuffer_Desc {
            let mut desc = MaybeUninit::<ndk_sys::AHardwareBuffer_Desc>::uninit();
            // SAFETY: `self.ptr` is a live owned `AHardwareBuffer*` and `desc` is valid out storage.
            unsafe {
                ndk_sys::AHardwareBuffer_describe(self.ptr.as_ptr(), desc.as_mut_ptr());
                desc.assume_init()
            }
        }

        /// Returns the system-wide unique AHB ID on Android API 31+ (`AHardwareBuffer_getId`),
        /// or `None` on API 29-30 or if the NDK query fails.
        pub fn id(&self) -> Option<u64> {
            let get_id = api31_ahb_get_id()?;
            let mut out_id: u64 = 0;
            // SAFETY: `self.ptr` is a live owned `AHardwareBuffer*` and `out_id` is valid stack storage.
            let rc = unsafe { get_id(self.ptr.as_ptr(), &mut out_id) };
            (rc == 0).then_some(out_id)
        }
    }

    impl Clone for OwnedAhb {
        fn clone(&self) -> Self {
            // SAFETY: `self.ptr` is live and `AHardwareBuffer_acquire` increments its refcount.
            unsafe { ndk_sys::AHardwareBuffer_acquire(self.ptr.as_ptr()) };
            Self { ptr: self.ptr }
        }
    }

    impl Drop for OwnedAhb {
        fn drop(&mut self) {
            // SAFETY: Dropping our owned `+1` strong reference.
            unsafe { ndk_sys::AHardwareBuffer_release(self.ptr.as_ptr()) };
        }
    }

    /// Sends an `AHardwareBuffer` handle over a connected `AF_UNIX` `SOCK_STREAM` socket.
    pub fn send_handle_to_unix_socket(ahb: &OwnedAhb, raw_fd: RawFd) -> io::Result<()> {
        if raw_fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid unix socket fd {raw_fd}"),
            ));
        }
        // SAFETY: `ahb.as_ptr()` is a live owned `AHardwareBuffer*` and `raw_fd` is non-negative.
        let rc = unsafe { ndk_sys::AHardwareBuffer_sendHandleToUnixSocket(ahb.as_ptr(), raw_fd) };
        if rc != 0 {
            return Err(status_to_io_error(
                rc,
                "AHardwareBuffer_sendHandleToUnixSocket",
            ));
        }
        Ok(())
    }

    /// Receives an `AHardwareBuffer` handle from a connected `AF_UNIX` `SOCK_STREAM` socket,
    /// returning an RAII [`OwnedAhb`] that releases the received `+1` reference on `Drop`.
    pub fn recv_handle_from_unix_socket(raw_fd: RawFd) -> io::Result<OwnedAhb> {
        if raw_fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid unix socket fd {raw_fd}"),
            ));
        }
        let mut out: *mut ndk_sys::AHardwareBuffer = std::ptr::null_mut();
        // SAFETY: `raw_fd` is non-negative and `out` is valid stack output storage.
        let rc = unsafe { ndk_sys::AHardwareBuffer_recvHandleFromUnixSocket(raw_fd, &mut out) };
        if rc != 0 {
            return Err(status_to_io_error(
                rc,
                "AHardwareBuffer_recvHandleFromUnixSocket",
            ));
        }
        let ptr = NonNull::new(out).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "AHardwareBuffer_recvHandleFromUnixSocket returned null",
            )
        })?;
        // SAFETY: `AHardwareBuffer_recvHandleFromUnixSocket` returns a freshly owned `+1` reference.
        Ok(unsafe { OwnedAhb::from_raw(ptr) })
    }

    fn ahb_get_native_handle_fn() -> Result<AhbGetNativeHandleFn, String> {
        static GET_NATIVE_HANDLE: OnceLock<Option<AhbGetNativeHandleFn>> = OnceLock::new();
        let cached = *GET_NATIVE_HANDLE.get_or_init(|| {
            // SAFETY: Matches AOSP `const native_handle_t* AHardwareBuffer_getNativeHandle(const AHardwareBuffer*)`.
            unsafe {
                load_sym_from::<AhbGetNativeHandleFn>(
                    "libnativewindow.so",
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
pub use android_ahb::{
    OwnedAhb, hardware_buffer_fds, recv_handle_from_unix_socket, send_handle_to_unix_socket,
};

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
