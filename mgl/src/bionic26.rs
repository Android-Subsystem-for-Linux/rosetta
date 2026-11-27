//! Bionic exports C11 aligned_alloc starting at API 28. The host's API 26/27
//! link keeps this definition local and uses the same system heap as free(3).
use std::{ffi::c_void, ptr};

#[unsafe(no_mangle)]
extern "C" fn aligned_alloc(alignment: usize, size: usize) -> *mut c_void {
    let mut allocation = ptr::null_mut();
    let error = if !alignment.is_power_of_two() || !size.is_multiple_of(alignment) {
        libc::EINVAL
    } else {
        let alignment = alignment.max(size_of::<*mut c_void>());
        // SAFETY: allocation is writable and alignment meets the POSIX pointer-size requirement.
        unsafe { libc::posix_memalign(&mut allocation, alignment, size) }
    };
    if error != 0 {
        // SAFETY: Bionic returns the current thread's errno slot.
        unsafe { *libc::__errno() = error };
        return ptr::null_mut();
    }
    allocation
}
