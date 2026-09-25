//! 在 arm64 设备上验证 Rust/Gum 对原始 SVC 的拦截和寄存器写回。

use std::sync::atomic::{AtomicU64, Ordering};

use a64shim::{
    RosettaSyscallFrame, rosetta_stalker_follow_current, rosetta_stalker_free,
    rosetta_stalker_new, rosetta_stalker_register_code, rosetta_stalker_unfollow_current,
};

static SEEN_PC: AtomicU64 = AtomicU64::new(0);
static SEEN_COUNT: AtomicU64 = AtomicU64::new(0);

#[unsafe(naked)]
unsafe extern "C" fn guest_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "ret");
}

unsafe extern "C" fn on_syscall(frame: *mut RosettaSyscallFrame, _user: *mut core::ffi::c_void) {
    let frame = unsafe { &mut *frame };
    if frame.x[8] == 172 {
        SEEN_PC.store(frame.pc, Ordering::Relaxed);
        SEEN_COUNT.fetch_add(1, Ordering::Relaxed);
        frame.x[0] = 123;
    }
}

fn main() {
    let stalker = rosetta_stalker_new(Some(on_syscall), core::ptr::null_mut());
    assert!(!stalker.is_null());
    let start = guest_svc as *const () as usize as u64;
    assert_eq!(unsafe { rosetta_stalker_register_code(stalker, start, 12) }, 0);
    assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
    let result = unsafe { guest_svc() };
    unsafe { rosetta_stalker_unfollow_current(stalker) };
    let pc = SEEN_PC.load(Ordering::Relaxed);
    let count = SEEN_COUNT.load(Ordering::Relaxed);
    unsafe { rosetta_stalker_free(stalker) };
    println!("result={result} count={count} pc={pc:x} expected={:x}", start + 4);
    assert_eq!((result, count, pc), (123, 1, start + 4));
}
