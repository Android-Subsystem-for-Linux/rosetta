//! 原始线程状态查询与硬件执行断点；不改通用寄存器、siginfo 或代码。
use linux_raw_sys::ptrace as api;
use std::io;

pub(super) fn request(operation: u32, tid: i32, address: usize, data: usize) -> io::Result<()> {
    // SAFETY: This helper forwards the ptrace operation's pointer-sized arguments;
    // callers own the stopped child and supply the operation's live buffers.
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
    // SAFETY: The UAPI register payload contains only integer fields.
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
    // SAFETY: Bionic returns this thread's live errno pointer.
    let errno = unsafe { libc::__errno() };
    #[cfg(target_os = "linux")]
    // SAFETY: libc returns this thread's live errno pointer.
    let errno = unsafe { libc::__errno_location() };
    // SAFETY: errno points to this thread's writable errno slot.
    unsafe { *errno = 0 };
    // SAFETY: PEEKDATA reads the stopped child at an aligned word address.
    let value = unsafe {
        libc::ptrace(
            api::PTRACE_PEEKDATA as _,
            tid,
            aligned as usize as *mut libc::c_void,
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    // SAFETY: The same thread-local errno pointer remains live.
    let error = unsafe { *errno };
    if value == -1 && error != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(((value as u64) >> ((address - aligned) * 8)) as u32)
}

pub(super) fn breakpoint_state(tid: i32) -> io::Result<api::user_hwdebug_state> {
    // SAFETY: The kernel UAPI debug state consists only of integer fields.
    let mut state: api::user_hwdebug_state = unsafe { std::mem::zeroed() };
    let mut io = libc::iovec {
        iov_base: (&mut state as *mut api::user_hwdebug_state).cast(),
        iov_len: std::mem::size_of_val(&state),
    };
    request(
        api::PTRACE_GETREGSET,
        tid,
        linux_raw_sys::elf_uapi::NT_ARM_HW_BREAK as usize,
        (&mut io as *mut libc::iovec) as usize,
    )?;
    if io.iov_len != std::mem::size_of_val(&state) || state.dbg_info & 0xff == 0 {
        return Err(io::Error::other(format!(
            "hardware breakpoint state length={} info={:#x}",
            io.iov_len, state.dbg_info
        )));
    }
    Ok(state)
}

pub(super) fn set_breakpoint_slot(tid: i32, state: &api::user_hwdebug_state) -> io::Result<()> {
    let mut io = libc::iovec {
        iov_base: (state as *const api::user_hwdebug_state).cast_mut().cast(),
        // The kernel ignores the header; limiting the input to slot zero leaves
        // every other debug slot untouched and avoids creating unused perf events.
        iov_len: std::mem::offset_of!(api::user_hwdebug_state, dbg_regs)
            + std::mem::size_of_val(&state.dbg_regs[0]),
    };
    request(
        api::PTRACE_SETREGSET,
        tid,
        linux_raw_sys::elf_uapi::NT_ARM_HW_BREAK as usize,
        (&mut io as *mut libc::iovec) as usize,
    )
}

pub(super) fn signal_info(tid: i32) -> io::Result<libc::siginfo_t> {
    // SAFETY: Zero is a valid initialized representation for the libc UAPI payload.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    request(
        api::PTRACE_GETSIGINFO,
        tid,
        0,
        (&mut info as *mut libc::siginfo_t) as usize,
    )?;
    Ok(info)
}
