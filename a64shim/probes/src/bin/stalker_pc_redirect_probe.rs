//! 验证 Gum callout 写入 CpuContext.pc 是否能改变当前基本块续跑点。

use std::sync::atomic::{AtomicU64, Ordering};

use a64shim::{
    RosettaSyscallFrame, rosetta_stalker_follow_current, rosetta_stalker_init,
    rosetta_stalker_register_code, rosetta_stalker_unfollow_current,
};

static TARGET: AtomicU64 = AtomicU64::new(0);

#[unsafe(naked)]
unsafe extern "C" fn guest_start() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "mov x0, #1", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target() -> u64 {
    core::arch::naked_asm!("mov x0, #2", "ret");
}

unsafe extern "C" fn redirect(frame: *mut RosettaSyscallFrame, _user: *mut core::ffi::c_void) {
    unsafe { (*frame).pc = TARGET.load(Ordering::Relaxed) };
}

fn main() {
    let stalker = rosetta_stalker_init(Some(redirect), core::ptr::null_mut());
    assert!(!stalker.is_null());
    let start = guest_start as *const () as u64;
    let target = guest_target as *const () as u64;
    TARGET.store(target, Ordering::Relaxed);
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, start, 16) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, target, 8) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
    let result = unsafe { guest_start() };
    unsafe { rosetta_stalker_unfollow_current(stalker) };
    println!("pc_redirect result={result}");
}
