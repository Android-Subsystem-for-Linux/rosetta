//! 一个进程级 Gum Stalker 同时跟踪多个线程，客体 TPIDR 各自隔离。

use std::sync::{Arc, Barrier};

use a64shim::{
    RosettaSyscallFrame, rosetta_stalker_follow_current, rosetta_stalker_get_guest_tls,
    rosetta_stalker_init, rosetta_stalker_invalidate_code, rosetta_stalker_register_code,
    rosetta_stalker_set_guest_tls, rosetta_stalker_unfollow_current,
};

#[unsafe(naked)]
unsafe extern "C" fn guest_read_tls() -> u64 {
    core::arch::naked_asm!("mrs x0, tpidr_el0", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_write_tls(_value: u64) -> u64 {
    core::arch::naked_asm!("msr tpidr_el0, x0", "mrs x0, tpidr_el0", "ret");
}

unsafe extern "C" fn unused_syscall(
    _frame: *mut RosettaSyscallFrame,
    _user: *mut core::ffi::c_void,
) {
}

fn host_tls() -> u64 {
    let value: u64;
    unsafe { core::arch::asm!("mrs {}, tpidr_el0", out(reg) value) };
    value
}

unsafe fn call_guest_code(pc: u64) -> u64 {
    let result: u64;
    unsafe {
        core::arch::asm!(
            "blr x16",
            in("x16") pc,
            lateout("x0") result,
            clobber_abi("C"),
        )
    };
    result
}

fn main() {
    let stalker = rosetta_stalker_init(Some(unused_syscall), core::ptr::null_mut());
    assert!(!stalker.is_null());
    assert_eq!(
        stalker,
        rosetta_stalker_init(Some(unused_syscall), core::ptr::null_mut())
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, guest_read_tls as *const () as u64, 8) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, guest_write_tls as *const () as u64, 12) },
        0
    );

    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for seed in [0x111u64, 0x222] {
        let barrier = Arc::clone(&barrier);
        let handle = stalker as usize;
        workers.push(std::thread::spawn(move || {
            let stalker = handle as *mut a64shim::RosettaStalker;
            let host_before = host_tls();
            assert_eq!(unsafe { rosetta_stalker_set_guest_tls(stalker, seed) }, 0);
            assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
            let before = unsafe { guest_read_tls() };
            barrier.wait();
            let written = unsafe { guest_write_tls(seed + 0x1000) };
            barrier.wait();
            let after = unsafe { guest_read_tls() };
            unsafe { rosetta_stalker_unfollow_current(stalker) };
            let mut saved = 0;
            assert_eq!(
                unsafe { rosetta_stalker_get_guest_tls(stalker, &mut saved) },
                0
            );
            assert_eq!(host_tls(), host_before);
            (seed, before, written, after, saved)
        }));
    }
    for worker in workers {
        let (seed, before, written, after, saved) = worker.join().unwrap();
        println!(
            "thread seed={seed:#x} before={before:#x} written={written:#x} after={after:#x} saved={saved:#x}"
        );
        assert_eq!(
            (before, written, after, saved),
            (seed, seed + 0x1000, seed + 0x1000, seed + 0x1000)
        );
    }

    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let code = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            page_size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(code, libc::MAP_FAILED);
    let code = code.cast::<u32>();
    unsafe {
        code.write_volatile(0xd280_0020); // mov x0, #1
        code.add(1).write_volatile(0xd65f_03c0); // ret
    }
    assert_eq!(
        unsafe { libc::mprotect(code.cast(), page_size, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(stalker, code as u64, 8) },
        0
    );
    let ready = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    let guest = {
        let ready = Arc::clone(&ready);
        let resume = Arc::clone(&resume);
        let handle = stalker as usize;
        let address = code as usize;
        std::thread::spawn(move || {
            let stalker = handle as *mut a64shim::RosettaStalker;
            assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
            let old = unsafe { call_guest_code(address as u64) };
            ready.wait();
            resume.wait();
            let new = unsafe { call_guest_code(address as u64) };
            unsafe { rosetta_stalker_unfollow_current(stalker) };
            (old, new)
        })
    };
    ready.wait();
    assert_eq!(
        unsafe { libc::mprotect(code.cast(), page_size, libc::PROT_READ | libc::PROT_WRITE) },
        0
    );
    unsafe { code.write_volatile(0xd280_0040) }; // mov x0, #2
    assert_eq!(
        unsafe { libc::mprotect(code.cast(), page_size, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_invalidate_code(stalker, code as u64, 8) },
        0
    );
    resume.wait();
    let (old, new) = guest.join().unwrap();
    assert_eq!(unsafe { libc::munmap(code.cast(), page_size) }, 0);
    println!("cache before={old} after={new}");
    assert_eq!((old, new), (1, 2));
}
