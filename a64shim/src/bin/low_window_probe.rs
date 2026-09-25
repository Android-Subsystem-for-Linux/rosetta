//! 诊断 Android 进程能否以空 memfd 安全预留低 4 GiB 客体地址段。

fn main() {
    let name = b"rosetta-low-window-probe\0";
    let fd =
        unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32 };
    assert!(fd >= 0);
    let lo = 0x10000usize;
    let hi = 0x100000000usize;
    let mapped = unsafe {
        libc::mmap(
            lo as *mut libc::c_void,
            hi - lo,
            libc::PROT_NONE,
            libc::MAP_SHARED | 0x100000, // Linux MAP_FIXED_NOREPLACE
            fd,
            0,
        )
    };
    if mapped == libc::MAP_FAILED {
        println!(
            "low window reservation failed: {}",
            std::io::Error::last_os_error()
        );
        std::process::exit(1);
    }
    println!("low window reservation passed: {lo:#x}-{hi:#x}");
    unsafe {
        libc::munmap(mapped, hi - lo);
        libc::close(fd);
    }
}
