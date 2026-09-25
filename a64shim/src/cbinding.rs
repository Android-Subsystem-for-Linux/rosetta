use core::ffi::c_void;

use crate::binding::{RosettaSyscallFrame, RosettaSyscallHandler};

#[repr(C)]
pub struct NativeStalker {
    _private: [u8; 0],
}

unsafe extern "C" {
    pub fn rs_stalker_new(handler: RosettaSyscallHandler, user: *mut c_void) -> *mut NativeStalker;
    pub fn rs_stalker_follow_current(stalker: *mut NativeStalker) -> i32;
    pub fn rs_stalker_unfollow_current(stalker: *mut NativeStalker);
    pub fn rs_stalker_free(stalker: *mut NativeStalker);
}

const _: () = {
    assert!(core::mem::size_of::<RosettaSyscallFrame>() == 272);
};
