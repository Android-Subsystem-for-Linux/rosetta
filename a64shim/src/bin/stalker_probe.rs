//! 在 arm64 设备上验证 Rust/Gum 对原始 SVC 的拦截和寄存器写回。

use std::sync::atomic::{AtomicU64, Ordering};

use a64shim::{
    RosettaSyscallFrame, rosetta_stalker_follow_current, rosetta_stalker_free, rosetta_stalker_new,
    rosetta_stalker_register_code, rosetta_stalker_set_exit_target,
    rosetta_stalker_unfollow_current,
};

static SEEN_PC: AtomicU64 = AtomicU64::new(0);
static SEEN_COUNT: AtomicU64 = AtomicU64::new(0);
static TARGET_PC: AtomicU64 = AtomicU64::new(0);

#[unsafe(naked)]
unsafe extern "C" fn guest_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_branch_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "mov x0, #1", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target() -> u64 {
    core::arch::naked_asm!("mov x0, #456", "ret");
}

unsafe extern "C" fn on_syscall(frame: *mut RosettaSyscallFrame, _user: *mut core::ffi::c_void) {
    let frame = unsafe { &mut *frame };
    if frame.x[8] == 172 {
        SEEN_PC.store(frame.pc, Ordering::Relaxed);
        SEEN_COUNT.fetch_add(1, Ordering::Relaxed);
        frame.x[0] = 123;
        let target = TARGET_PC.load(Ordering::Relaxed);
        if target != 0 {
            frame.pc = target;
        }
    }
}

fn main() {
    let first = rosetta_stalker_new(Some(on_syscall), core::ptr::null_mut());
    assert!(!first.is_null());
    let start = guest_svc as *const () as usize as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(first, start, 12) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(first) }, 0);
    let result = unsafe { guest_svc() };
    unsafe { rosetta_stalker_unfollow_current(first) };
    unsafe { rosetta_stalker_free(first) };

    let second = rosetta_stalker_new(Some(on_syscall), core::ptr::null_mut());
    assert!(!second.is_null());
    let branch_start = guest_branch_svc as *const () as usize as u64;
    let target_start = guest_target as *const () as usize as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(second, branch_start, 16) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(second, target_start, 8) },
        0
    );
    TARGET_PC.store(target_start, Ordering::Relaxed);
    assert_eq!(
        unsafe { rosetta_stalker_set_exit_target(second, target_start) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(second) }, 0);
    let branch_result = unsafe { guest_branch_svc() };
    unsafe { rosetta_stalker_unfollow_current(second) };
    let pc = SEEN_PC.load(Ordering::Relaxed);
    let count = SEEN_COUNT.load(Ordering::Relaxed);
    unsafe { rosetta_stalker_free(second) };
    println!("result={result} branch={branch_result} count={count} pc={pc:x}");
    assert_eq!((result, count), (123, 2));
    assert_eq!(branch_result, 456);
}
