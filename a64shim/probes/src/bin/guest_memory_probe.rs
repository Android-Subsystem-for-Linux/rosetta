//! 验证空 memfd 底板在获得 READ 权限后仍产生内核 SIGBUS。

use a64shim::{
    RosettaSyscallFrame, guest_memory, rosetta_guest_window, rosetta_stalker_follow_current,
    rosetta_stalker_init, rosetta_stalker_register_code,
};

#[unsafe(naked)]
unsafe extern "C" fn branch_to(address: u64) -> ! {
    core::arch::naked_asm!("br x0");
}

unsafe extern "C" fn ignored_syscall(
    _frame: *mut RosettaSyscallFrame,
    _user: *mut core::ffi::c_void,
) {
}

fn main() {
    let mut lo = 0;
    let mut hi = 0;
    assert_eq!(unsafe { rosetta_guest_window(&mut lo, &mut hi) }, 0);
    let (base, _) = guest_memory::host_bounds().unwrap();
    println!("guest_window={lo:#x}..{hi:#x} host_base={base:#x}");
    let host = guest_memory::host_address(lo, 4096).unwrap();
    if std::env::args().any(|arg| arg == "--gum") {
        let stalker = rosetta_stalker_init(Some(ignored_syscall), core::ptr::null_mut());
        assert!(!stalker.is_null());
        assert_eq!(
            unsafe { rosetta_stalker_register_code(stalker, host, 4096) },
            0
        );
        assert_eq!(unsafe { rosetta_stalker_follow_current(stalker) }, 0);
        println!("gum_attempt=1; next block fetch must SIGBUS");
        unsafe { branch_to(host) };
    }
    if std::env::args().any(|arg| arg == "--remap") {
        let mapped = unsafe {
            libc::mmap(
                host as *mut core::ffi::c_void,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                -1,
                0,
            )
        };
        assert_eq!(mapped as u64, host);
        unsafe { core::ptr::write_volatile(host as *mut u8, 0xa5) };
        assert_eq!(guest_memory::unmap_guest(lo, 4096), 0);
        println!("restored_empty_memfd=1");
    }
    let rc = unsafe { libc::mprotect(host as *mut core::ffi::c_void, 4096, libc::PROT_READ) };
    assert_eq!(rc, 0);
    println!("readable_empty_memfd=1; next read must SIGBUS");
    let _ = unsafe { core::ptr::read_volatile(host as *const u8) };
    panic!("空 memfd 底板竟然读出了数据");
}
