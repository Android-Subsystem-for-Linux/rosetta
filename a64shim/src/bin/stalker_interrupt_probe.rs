//! 负面探针：运行中的单指令自环会让 invalidate_for_thread 持续重试。

use core::ffi::c_void;
use std::{sync::mpsc, time::Duration};

use a64shim::{
    RosettaSyscallFrame, rosetta_stalker_arm_interrupt_probe, rosetta_stalker_follow_current,
    rosetta_stalker_init, rosetta_stalker_register_code,
};

#[unsafe(naked)]
unsafe extern "C" fn guest_loop() -> ! {
    core::arch::naked_asm!("1: b 1b");
}

unsafe extern "C" fn no_syscall(_frame: *mut RosettaSyscallFrame, _user: *mut c_void) {
    unsafe { libc::_exit(127) };
}

fn main() {
    let stalker = rosetta_stalker_init(Some(no_syscall), core::ptr::null_mut());
    assert!(!stalker.is_null());
    let pc = guest_loop as *const () as u64;
    assert_eq!(unsafe { rosetta_stalker_register_code(stalker, pc, 4) }, 0);
    let (ready, started) = mpsc::channel();
    let raw_stalker = stalker as usize;
    std::thread::spawn(move || {
        assert_eq!(
            unsafe { rosetta_stalker_follow_current(raw_stalker as *mut _) },
            0
        );
        ready.send(()).unwrap();
        unsafe { guest_loop() }
    });
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let (done, completed) = mpsc::channel();
    let raw_stalker = stalker as usize;
    std::thread::spawn(move || {
        let result = unsafe { rosetta_stalker_arm_interrupt_probe(raw_stalker as *mut _, pc, 4) };
        done.send(result).ok();
    });
    match completed.recv_timeout(Duration::from_secs(1)) {
        Err(mpsc::RecvTimeoutError::Timeout) => {
            println!("运行中单指令自环：invalidate_for_thread 持续重试，不能用作中断");
            unsafe { libc::_exit(0) };
        }
        result => panic!("运行中单指令自环的失效结果与预期不符: {result:?}"),
    }
}
