mod binding;
mod cbinding;
use std::sync::{Mutex, OnceLock};
#[cfg(all(
    target_arch = "aarch64",
    target_os = "android",
    feature = "device-probes"
))]
pub mod context_restore;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
pub mod guest_memory;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod sys;
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod syscall_thread;

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_guest_window(lo: *mut u64, hi: *mut u64) -> i32 {
    if lo.is_null() || hi.is_null() {
        return -1;
    }
    let Some((start, end)) = guest_memory::bounds() else {
        return -1;
    };
    unsafe {
        *lo = start;
        *hi = end
    };
    0
}
#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod systrap;

pub use binding::{RosettaSyscallFrame, RosettaSyscallHandler};

/// Opaque C ABI handle for the worker process's single Stalker.
#[repr(C)]
pub struct RosettaStalker {
    _private: u8,
}

struct GlobalStalker {
    stalker: binding::Stalker,
    handler: usize,
    user: usize,
}

static GLOBAL_STALKER: OnceLock<GlobalStalker> = OnceLock::new();
static GLOBAL_STALKER_INIT: Mutex<()> = Mutex::new(());

#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_init(
    handler: RosettaSyscallHandler,
    user: *mut core::ffi::c_void,
) -> *mut RosettaStalker {
    let Some(callback) = handler else {
        return core::ptr::null_mut();
    };
    let Ok(_guard) = GLOBAL_STALKER_INIT.lock() else {
        return core::ptr::null_mut();
    };
    if let Some(global) = GLOBAL_STALKER.get() {
        if global.handler != callback as usize || global.user != user as usize {
            return core::ptr::null_mut();
        }
        return (&global.stalker as *const binding::Stalker)
            .cast_mut()
            .cast();
    }
    let Some(stalker) = binding::Stalker::new(Some(callback), user) else {
        return core::ptr::null_mut();
    };
    if GLOBAL_STALKER
        .set(GlobalStalker {
            stalker,
            handler: callback as usize,
            user: user as usize,
        })
        .is_err()
    {
        return core::ptr::null_mut();
    }
    (&GLOBAL_STALKER.get().expect("singleton published").stalker as *const binding::Stalker)
        .cast_mut()
        .cast()
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_new_probe(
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
    if stalker.follow_current() { 0 } else { -1 }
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
pub unsafe extern "C" fn rosetta_stalker_unregister_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.unregister_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_invalidate_code(
    stalker: *mut RosettaStalker,
    start: u64,
    len: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.invalidate_code(start, len) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_guest_domain(
    stalker: *mut RosettaStalker,
    lo: u64,
    hi: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_guest_domain(lo, hi) {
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
pub unsafe extern "C" fn rosetta_stalker_set_exit_stack(
    stalker: *mut RosettaStalker,
    stack_top: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.set_exit_stack(stack_top) {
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
pub unsafe extern "C" fn rosetta_stalker_deactivate_current(stalker: *mut RosettaStalker) {
    if let Some(stalker) = unsafe { stalker.cast::<binding::Stalker>().as_ref() } {
        stalker.deactivate_current();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_activate_current(
    stalker: *mut RosettaStalker,
    target: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if target & 3 != 0 {
        return -1;
    }
    stalker.activate_current(target);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_prepare_resume(
    stalker: *mut RosettaStalker,
    target: u64,
    x17: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    if stalker.prepare_resume(target, x17) {
        0
    } else {
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_set_guest_tls(
    stalker: *mut RosettaStalker,
    value: u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    stalker.set_guest_tls(value);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_get_guest_tls(
    stalker: *mut RosettaStalker,
    out: *mut u64,
) -> i32 {
    let Some(stalker) = (unsafe { stalker.cast::<binding::Stalker>().as_ref() }) else {
        return -1;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return -1;
    };
    *out = stalker.guest_tls();
    0
}

#[cfg(feature = "device-probes")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_free_probe(stalker: *mut RosettaStalker) {
    if !stalker.is_null() {
        drop(unsafe { Box::from_raw(stalker.cast::<binding::Stalker>()) });
    }
}
