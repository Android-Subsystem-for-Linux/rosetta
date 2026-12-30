//! Android `AHardwareBuffer` RAII wrapper, NDK API 31+ `AHardwareBuffer_getId` extension,
//! AOSP `libnativewindow.so` `AHardwareBuffer_getNativeHandle` / `AHardwareBuffer_createFromHandle`
//! wrappers, and `<cutils/native_handle.h>` header validation.

use std::ffi::c_int;

pub const NATIVE_HANDLE_MAX_FDS: c_int = 1024;
pub const NATIVE_HANDLE_MAX_INTS: c_int = 1024;

/// Handle wrap method for AOSP `libnativewindow.so` `AHardwareBuffer_createFromHandle`.
/// Values match AOSP `<vndk/hardware_buffer.h>` `CreateFromHandleMethod` /
/// `GraphicBuffer::HandleWrapMethod`.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateFromHandleMethod {
    /// Registers an unregistered Gralloc `native_handle_t`; on success the new `AHardwareBuffer`
    /// takes ownership of the handle.
    Register = 2,
    /// Clones `handle` and registers the clone; caller retains ownership of the original handle.
    Clone = 3,
}

/// Header prefix of AOSP `<cutils/native_handle.h>` `native_handle_t`,
/// followed immediately in memory by `num_fds` file descriptors and `num_ints` ints.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeHandle {
    pub version: c_int,
    pub num_fds: c_int,
    pub num_ints: c_int,
}

/// Validated borrowed view of a `<cutils/native_handle.h>` `native_handle_t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeHandleParts<'a> {
    pub fds: &'a [c_int],
    pub ints: &'a [c_int],
}

/// Validates basic descriptor invariants before calling `AHardwareBuffer_createFromHandle`.
pub fn validate_create_from_handle_desc(
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
) -> Result<(), String> {
    if width == 0 || height == 0 || layers == 0 {
        return Err(format!(
            "AHardwareBuffer_createFromHandle invalid geometry {width}x{height}x{layers}"
        ));
    }
    if format == 0 {
        return Err("AHardwareBuffer_createFromHandle invalid format=0".to_owned());
    }
    Ok(())
}

/// Validates a `<cutils/native_handle.h>` pointer and returns its borrowed FD and int slices.
///
/// # Safety
/// If non-null, `nh` must point to a live `native_handle_t` whose trailing
/// `data[0..num_fds + num_ints]` array remains valid and immutable for the entire lifetime `'a`.
pub unsafe fn native_handle_parts<'a>(
    nh: *const NativeHandle,
) -> Result<NativeHandleParts<'a>, String> {
    if nh.is_null() {
        return Err("AHardwareBuffer native_handle pointer is null".to_owned());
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
    let num_ints = hdr.num_ints as usize;
    // SAFETY: Per `<cutils/native_handle.h>`, `data[0..num_fds + num_ints]` immediately follows
    // `NativeHandle` and remains valid for `'a`.
    let data = unsafe { nh.add(1).cast::<c_int>() };
    // SAFETY: `data[0..num_fds]` holds the file descriptors for `'a`.
    let fds = unsafe { std::slice::from_raw_parts(data, num_fds) };
    // SAFETY: `data[num_fds..num_fds + num_ints]` holds the vendor integer payload for `'a`.
    let ints = unsafe { std::slice::from_raw_parts(data.add(num_fds), num_ints) };
    Ok(NativeHandleParts { fds, ints })
}

/// Validates a `<cutils/native_handle.h>` pointer and returns its borrowed FD slice.
///
/// # Safety
/// If non-null, `nh` must point to a live `native_handle_t` whose trailing
/// `data[0..num_fds + num_ints]` array remains valid and immutable for the entire lifetime `'a`.
pub unsafe fn native_handle_fds<'a>(nh: *const NativeHandle) -> Result<&'a [c_int], String> {
    // SAFETY: Caller satisfies `native_handle_parts`'s safety contract for `'a`.
    Ok(unsafe { native_handle_parts(nh) }?.fds)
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

    use crate::dl::{libnativewindow, load_bindgen_fn, load_sym};

    use super::{
        CreateFromHandleMethod, NativeHandle, native_handle_parts, validate_create_from_handle_desc,
    };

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
    type AhbCreateFromHandleFn = unsafe extern "C" fn(
        desc: *const ndk_sys::AHardwareBuffer_Desc,
        handle: *const NativeHandle,
        method: i32,
        out_buffer: *mut *mut ndk_sys::AHardwareBuffer,
    ) -> c_int;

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

        /// Wraps an authentic Gralloc `native_handle_t` into a new `OwnedAhb` via AOSP
        /// `libnativewindow.so` `AHardwareBuffer_createFromHandle`.
        ///
        /// Vendor Gralloc `IMapper::importBuffer` requires `handle` to be a complete
        /// Gralloc-allocated `native_handle_t` matching `desc` (not an arbitrary bare DMA-BUF FD).
        ///
        /// # Safety
        /// `handle` must point to a valid, live Gralloc `native_handle_t` whose FDs and vendor
        /// ints match `desc`. When `method` is [`CreateFromHandleMethod::Register`], `handle` must
        /// be unregistered and ownership transfers to the returned `OwnedAhb` on success.
        pub unsafe fn create_from_handle(
            desc: &ndk_sys::AHardwareBuffer_Desc,
            handle: *const NativeHandle,
            method: CreateFromHandleMethod,
        ) -> io::Result<Self> {
            validate_create_from_handle_desc(desc.width, desc.height, desc.layers, desc.format)
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
            // SAFETY: Caller guarantees `handle` points to a live `native_handle_t`.
            unsafe { native_handle_parts(handle) }
                .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;
            let create_fn = ahb_create_from_handle_fn()?;
            let mut out: *mut ndk_sys::AHardwareBuffer = std::ptr::null_mut();
            // SAFETY: `desc` and `handle` are validated, `method` is a valid AOSP
            // `CreateFromHandleMethod`, and `out` is valid stack output storage.
            let rc = unsafe { create_fn(desc, handle, method as i32, &mut out) };
            if rc != 0 {
                return Err(status_to_io_error(rc, "AHardwareBuffer_createFromHandle"));
            }
            let ptr = NonNull::new(out).ok_or_else(|| {
                io::Error::other("AHardwareBuffer_createFromHandle returned null on success")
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
                load_sym::<AhbGetNativeHandleFn>(
                    libnativewindow(),
                    c"AHardwareBuffer_getNativeHandle",
                )
            }
        });
        cached.ok_or_else(|| {
            "AHardwareBuffer_getNativeHandle symbol unavailable in libnativewindow.so".to_owned()
        })
    }

    fn ahb_create_from_handle_fn() -> io::Result<AhbCreateFromHandleFn> {
        static CREATE_FROM_HANDLE: OnceLock<Option<AhbCreateFromHandleFn>> = OnceLock::new();
        let cached = *CREATE_FROM_HANDLE.get_or_init(|| {
            // SAFETY: Matches AOSP `<vndk/hardware_buffer.h>` `AHardwareBuffer_createFromHandle`.
            unsafe {
                load_sym::<AhbCreateFromHandleFn>(
                    libnativewindow(),
                    c"AHardwareBuffer_createFromHandle",
                )
            }
        });
        cached.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "AHardwareBuffer_createFromHandle symbol unavailable in libnativewindow.so",
            )
        })
    }

    /// Queries and validates the borrowed `native_handle_t*` backing an `AHardwareBuffer*` via
    /// AOSP's `AHardwareBuffer_getNativeHandle` symbol in `libnativewindow.so`.
    ///
    /// # Safety
    /// `buffer` must point to a live `AHardwareBuffer` whose reference count stays non-zero for
    /// as long as the caller dereferences the returned pointer.
    pub unsafe fn hardware_buffer_native_handle(
        buffer: *const c_void,
    ) -> Result<NonNull<NativeHandle>, String> {
        if buffer.is_null() {
            return Err("AHardwareBuffer pointer is null".to_owned());
        }
        let get_native_handle = ahb_get_native_handle_fn()?;
        // SAFETY: Caller guarantees `buffer` is a live `AHardwareBuffer`.
        let nh = unsafe { get_native_handle(buffer) };
        // SAFETY: `nh` is owned by `buffer`; validate header & bounds before returning.
        let _ = unsafe { native_handle_parts(nh) }?;
        NonNull::new(nh.cast_mut())
            .ok_or_else(|| "AHardwareBuffer_getNativeHandle returned null".to_owned())
    }

    /// Queries the borrowed native file descriptors backing an `AHardwareBuffer*` via AOSP's
    /// private `AHardwareBuffer_getNativeHandle` symbol in `libnativewindow.so`.
    ///
    /// # Safety
    /// `buffer` must point to a live `AHardwareBuffer` whose reference count stays non-zero for
    /// the entire lifetime `'a` of the returned slice.
    pub unsafe fn hardware_buffer_fds<'a>(buffer: *const c_void) -> Result<&'a [c_int], String> {
        // SAFETY: Caller guarantees `buffer` is a live `AHardwareBuffer` for `'a`.
        let nh = unsafe { hardware_buffer_native_handle(buffer) }?;
        // SAFETY: `nh` was validated above and stays live for `'a`.
        Ok(unsafe { native_handle_parts(nh.as_ptr()) }?.fds)
    }
}

#[cfg(target_os = "android")]
pub use android_ahb::{
    OwnedAhb, hardware_buffer_fds, hardware_buffer_native_handle, recv_handle_from_unix_socket,
    send_handle_to_unix_socket,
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
    fn extracts_valid_fd_and_int_slices() {
        let handle = TestHandle {
            hdr: NativeHandle {
                version: std::mem::size_of::<NativeHandle>() as c_int,
                num_fds: 2,
                num_ints: 2,
            },
            data: [11, 22, 99, -7],
        };
        // SAFETY: `handle` lives for the duration of the borrow and matches `native_handle_t` layout.
        let parts = unsafe { native_handle_parts(std::ptr::addr_of!(handle.hdr)) }.unwrap();
        assert_eq!(parts.fds, &[11, 22]);
        assert_eq!(parts.ints, &[99, -7]);
        // SAFETY: Same live handle layout.
        let fds = unsafe { native_handle_fds(std::ptr::addr_of!(handle.hdr)) }.unwrap();
        assert_eq!(fds, &[11, 22]);
    }

    #[test]
    fn validates_create_from_handle_desc_and_methods() {
        assert_eq!(CreateFromHandleMethod::Register as i32, 2);
        assert_eq!(CreateFromHandleMethod::Clone as i32, 3);
        assert!(validate_create_from_handle_desc(64, 64, 1, 1).is_ok());
        assert!(validate_create_from_handle_desc(0, 64, 1, 1).is_err());
        assert!(validate_create_from_handle_desc(64, 0, 1, 1).is_err());
        assert!(validate_create_from_handle_desc(64, 64, 0, 1).is_err());
        assert!(validate_create_from_handle_desc(64, 64, 1, 0).is_err());
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_create_from_handle_clone_roundtrip() {
        let usage = ndk_sys::AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN.0
            | ndk_sys::AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN.0;
        let format = ndk_sys::AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0;
        let src = OwnedAhb::allocate(64, 64, format, usage).expect("allocate source AHB");
        let desc = src.describe();

        let sentinel: u32 = 0xDEAD_BEEF;
        let mut src_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `src` is live and allocated with CPU write usage.
        let lock_rc = unsafe {
            ndk_sys::AHardwareBuffer_lock(
                src.as_ptr(),
                ndk_sys::AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_CPU_WRITE_OFTEN.0,
                -1,
                std::ptr::null(),
                &mut src_ptr,
            )
        };
        assert_eq!(lock_rc, 0, "lock source AHB failed: {lock_rc}");
        assert!(!src_ptr.is_null());
        // SAFETY: `src_ptr` points to at least 64x64 RGBA8 pixels while locked.
        unsafe { std::ptr::write(src_ptr.cast::<u32>(), sentinel) };
        src.unlock().expect("unlock source AHB");

        // SAFETY: `src` stays alive across `hardware_buffer_native_handle` and `create_from_handle`.
        let nh = unsafe { hardware_buffer_native_handle(src.as_ptr().cast()) }
            .expect("get source native_handle");
        // SAFETY: `nh` is an authentic Gralloc `native_handle_t` matching `desc`, cloned into `cloned`.
        let cloned = unsafe {
            OwnedAhb::create_from_handle(&desc, nh.as_ptr(), CreateFromHandleMethod::Clone)
        }
        .expect("create_from_handle(Clone) should succeed for Gralloc handle");

        let cloned_desc = cloned.describe();
        assert_eq!(cloned_desc.width, desc.width);
        assert_eq!(cloned_desc.height, desc.height);
        assert_eq!(cloned_desc.layers, desc.layers);
        assert_eq!(cloned_desc.format, desc.format);
        assert_eq!(cloned_desc.usage, desc.usage);
        assert_eq!(cloned_desc.stride, desc.stride);

        // Drop source first to verify `cloned` owns its independent cloned Gralloc handle.
        drop(src);

        let mut dst_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `cloned` is live and allocated with CPU read usage.
        let lock_rc = unsafe {
            ndk_sys::AHardwareBuffer_lock(
                cloned.as_ptr(),
                ndk_sys::AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN.0,
                -1,
                std::ptr::null(),
                &mut dst_ptr,
            )
        };
        assert_eq!(lock_rc, 0, "lock cloned AHB failed: {lock_rc}");
        assert!(!dst_ptr.is_null());
        // SAFETY: `dst_ptr` points to the same Gralloc pixel backing while locked.
        let read_back = unsafe { std::ptr::read(dst_ptr.cast::<u32>()) };
        cloned.unlock().expect("unlock cloned AHB");
        assert_eq!(read_back, sentinel);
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
