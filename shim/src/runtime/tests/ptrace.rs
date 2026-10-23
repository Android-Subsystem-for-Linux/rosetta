//! 原始线程状态的只读查询与 ptrace 控制；不改寄存器、siginfo 或代码。
use linux_raw_sys::ptrace as api;
use std::io;

pub(super) fn request(operation: u32, tid: i32, address: usize, data: usize) -> io::Result<()> {
    let value = unsafe {
        libc::ptrace(
            operation as _,
            tid,
            address as *mut libc::c_void,
            data as *mut libc::c_void,
        )
    };
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn registers(tid: i32) -> io::Result<api::user_pt_regs> {
    let mut registers: api::user_pt_regs = unsafe { std::mem::zeroed() };
    let mut io = libc::iovec {
        iov_base: (&mut registers as *mut api::user_pt_regs).cast(),
        iov_len: std::mem::size_of::<api::user_pt_regs>(),
    };
    // NT_PRSTATUS from Linux elf.h is absent from libc's Android constants.
    // The payload is the existing linux-raw-sys A64 UAPI type.
    request(
        api::PTRACE_GETREGSET,
        tid,
        1,
        (&mut io as *mut libc::iovec) as usize,
    )?;
    if io.iov_len != std::mem::size_of::<api::user_pt_regs>() {
        return Err(io::Error::other("short A64 GETREGSET"));
    }
    Ok(registers)
}

pub(super) fn message(tid: i32, address: u64) -> io::Result<u32> {
    let aligned = address & !7;
    #[cfg(target_os = "android")]
    let errno = unsafe { libc::__errno() };
    #[cfg(target_os = "linux")]
    let errno = unsafe { libc::__errno_location() };
    unsafe { *errno = 0 };
    let value = unsafe {
        libc::ptrace(
            api::PTRACE_PEEKDATA as _,
            tid,
            aligned as usize as *mut libc::c_void,
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    if value == -1 && unsafe { *errno } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(((value as u64) >> ((address - aligned) * 8)) as u32)
}
