mod cbinding;
mod binding;

pub use binding::{RosettaSyscallFrame, RosettaSyscallHandler};

/// Opaque C ABI handle for one native thread's Stalker instance.
#[repr(C)]
pub struct RosettaStalker {
    inner: binding::Stalker,
}

#[unsafe(no_mangle)]
pub extern "C" fn rosetta_stalker_new(
    handler: RosettaSyscallHandler,
    user: *mut core::ffi::c_void,
) -> *mut RosettaStalker {
    let Some(inner) = binding::Stalker::new(handler, user) else {
        return core::ptr::null_mut();
    };
    Box::into_raw(Box::new(RosettaStalker { inner }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_follow_current(stalker: *mut RosettaStalker) -> i32 {
    // SAFETY: A null handle is rejected; callers own all other pointers.
    let Some(stalker) = (unsafe { stalker.as_ref() }) else {
        return -1;
    };
    stalker.inner.follow_current()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_unfollow_current(stalker: *mut RosettaStalker) {
    // SAFETY: A null handle is a no-op; callers own all other pointers.
    if let Some(stalker) = unsafe { stalker.as_ref() } {
        stalker.inner.unfollow_current();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_stalker_free(stalker: *mut RosettaStalker) {
    if !stalker.is_null() {
        // SAFETY: The caller transfers its unique handle back to Rust exactly once.
        drop(unsafe { Box::from_raw(stalker) });
    }
}
