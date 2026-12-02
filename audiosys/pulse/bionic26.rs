//! PulseAudio's optional Bionic APIs, resolved against the running platform.
#![cfg(target_os = "android")]

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fmt::Write,
    mem::{MaybeUninit, size_of_val},
    ptr,
    sync::OnceLock,
};

#[allow(
    dead_code,
    reason = "bindgen also emits infallible accessors for optional symbols"
)]
mod native {
    include!(concat!(env!("OUT_DIR"), "/native.rs"));
}

fn bionic() -> Option<&'static native::Bionic> {
    static LIBC: OnceLock<Option<native::Bionic>> = OnceLock::new();
    // SAFETY: the generated signatures are Bionic's NDK declarations and OnceLock
    // retains the library for as long as any resolved function can be called.
    LIBC.get_or_init(|| unsafe { native::Bionic::new("libc.so").ok() })
        .as_ref()
}

/// # Safety
/// `attr` is initialized and exclusively borrowed by the caller.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_pa_mutexattr_setprotocol(
    attr: *mut libc::pthread_mutexattr_t,
    protocol: c_int,
) -> c_int {
    if let Some(set) = bionic().and_then(|lib| lib.pthread_mutexattr_setprotocol.as_ref().ok()) {
        // SAFETY: forwarded unchanged to the native implementation.
        return unsafe { set(attr, protocol) };
    }
    if protocol == native::PTHREAD_PRIO_NONE as c_int {
        0
    } else if protocol == native::PTHREAD_PRIO_INHERIT as c_int {
        libc::ENOTSUP
    } else {
        libc::EINVAL
    }
}

/// # Safety
/// `frames` is writable for `count` addresses when `count` is positive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_pa_backtrace(frames: *mut *mut c_void, count: c_int) -> c_int {
    if count <= 0 {
        return 0;
    }
    if let Some(trace) = bionic().and_then(|lib| lib.backtrace.as_ref().ok()) {
        // SAFETY: the native implementation accepts the same array and count.
        return unsafe { trace(frames, count) };
    }
    // SAFETY: the caller owns this writable array throughout the synchronous walk.
    let slots = unsafe { std::slice::from_raw_parts_mut(frames, count as usize) };
    let mut used = 0;
    backtrace::trace(|frame| {
        slots[used] = frame.ip();
        used += 1;
        used < slots.len()
    });
    used as c_int
}

fn describe(address: *mut c_void, output: &mut String) {
    let mut info = MaybeUninit::<libc::Dl_info>::uninit();
    // SAFETY: dladdr initializes all fields on success; strings belong to the loaded module.
    let info =
        unsafe { (libc::dladdr(address, info.as_mut_ptr()) != 0).then(|| info.assume_init()) };
    if let Some(info) = info {
        if !info.dli_fname.is_null() {
            // SAFETY: dladdr returned a NUL-terminated filename.
            output.push_str(&unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy());
        }
        if !info.dli_sname.is_null() {
            // SAFETY: dladdr returned a NUL-terminated dynamic symbol.
            let name = unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy();
            let delta = (address as usize).wrapping_sub(info.dli_saddr as usize);
            let _ = write!(output, "({name}+{delta:#x})");
        } else {
            backtrace::resolve(address, |symbol| {
                if let Some(name) = symbol.name() {
                    let _ = write!(output, "({name})");
                }
            });
        }
    }
    let _ = write!(output, " [{address:p}]\0");
}

/// # Safety
/// `frames` contains `count` valid stack addresses. Release the result with libc free().
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_pa_backtrace_symbols(
    frames: *const *mut c_void,
    count: c_int,
) -> *mut *mut c_char {
    if count <= 0 {
        return ptr::null_mut();
    }
    if let Some(symbols) = bionic().and_then(|lib| lib.backtrace_symbols.as_ref().ok()) {
        // SAFETY: input and ownership exactly match backtrace_symbols(3).
        return unsafe { symbols(frames, count) };
    }
    // SAFETY: these addresses remain readable for the duration of symbolization.
    let frames = unsafe { std::slice::from_raw_parts(frames, count as usize) };
    let mut text = String::new();
    let offsets: Vec<_> = frames
        .iter()
        .map(|&frame| {
            let offset = text.len();
            describe(frame, &mut text);
            offset
        })
        .collect();
    let Some(bytes) = size_of_val(frames).checked_add(text.len()) else {
        return ptr::null_mut();
    };
    // SAFETY: malloc provides alignment for the pointer table. The remaining bytes
    // hold the NUL-terminated strings. PulseAudio frees this one allocation.
    unsafe {
        let table = libc::malloc(bytes).cast::<*mut c_char>();
        if !table.is_null() {
            let strings = table.add(frames.len()).cast::<u8>();
            ptr::copy_nonoverlapping(text.as_ptr(), strings, text.len());
            for (i, offset) in offsets.into_iter().enumerate() {
                table.add(i).write(strings.add(offset).cast());
            }
        }
        table
    }
}

#[cfg(test)]
#[path = "bionic26_tests.rs"]
mod tests;
