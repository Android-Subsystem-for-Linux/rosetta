use core::{ffi::c_void, ptr::NonNull};

use crate::cbinding::{self, NativeStalker};

#[repr(C)]
pub struct RosettaSyscallFrame {
    pub pc: u64,
    pub sp: u64,
    pub nzcv: u64,
    pub x: [u64; 31],
}

pub type RosettaSyscallHandler = Option<unsafe extern "C" fn(*mut RosettaSyscallFrame, *mut c_void)>;

pub struct Stalker(NonNull<NativeStalker>);

impl Stalker {
    pub fn new(handler: RosettaSyscallHandler, user: *mut c_void) -> Option<Self> {
        // SAFETY: The C shim validates the callback and returns an owned handle.
        NonNull::new(unsafe { cbinding::rs_stalker_new(handler, user) }).map(Self)
    }

    pub fn follow_current(&self) -> i32 {
        // SAFETY: The handle remains valid for self's lifetime.
        unsafe { cbinding::rs_stalker_follow_current(self.0.as_ptr()) }
    }

    pub fn unfollow_current(&self) {
        // SAFETY: The handle remains valid for self's lifetime.
        unsafe { cbinding::rs_stalker_unfollow_current(self.0.as_ptr()) }
    }
}

impl Drop for Stalker {
    fn drop(&mut self) {
        // SAFETY: This is the unique owner of the native handle.
        unsafe { cbinding::rs_stalker_free(self.0.as_ptr()) }
    }
}
