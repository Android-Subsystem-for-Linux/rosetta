mod binding;
mod cbinding;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod systrap;

pub use binding::{RosettaSyscallFrame, RosettaSyscallHandler};

/// Opaque C ABI handle for one native thread's Stalker instance.
#[repr(C)]
pub struct RosettaStalker {
    _private: u8,
}

#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_new(
    handler: RosettaSyscallHandler,
    user: *mut core::ffi::c_void,
) -> *mut RosettaStalker {
    let Some(inner) = binding::Stalker::new(handler, user) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(inner)).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_follow_current(stalker: *mut RosettaStalker) -> i32 {
    // SAFETY: A null handle is rejected; callers own all other pointers.
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    stalker.follow_current();
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_register_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.register_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_exit_target(
    stalker: *mut RosettaStalker,
    target: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_exit_target(target) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_unfollow_current(stalker: *mut RosettaStalker) {
    // SAFETY: A null handle is a no-op; callers own all other pointers.
    if let Some(stalker) = unsafe { stalker.cast::<binding::Stalker>().as_ref() } {
        stalker.unfollow_current();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_free(stalker: *mut RosettaStalker) {
    if !stalker.is_null() {
        // SAFETY: The caller transfers its unique handle back to Rust exactly once.
        drop(unsafe { Box::from_raw(stalker.cast::<binding::Stalker>()) });
    }
}
