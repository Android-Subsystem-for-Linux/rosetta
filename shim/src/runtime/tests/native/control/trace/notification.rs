//! 只写已绑定的控制 pipe，并原样递送内核产生的 SI_SIGIO。
use super::*;

pub(super) fn deliver(
    process: &mut Process,
    metadata: &wire::Metadata,
    target: u64,
    stepping: bool,
) -> io::Result<()> {
    let tid = metadata.tid;
    let selected = ptrace::registers(tid)?;
    assert_eq!(selected.pc, target);
    let gate = ptrace::message(tid, metadata.message)?;
    writeln!(
        process.log,
        "selected={selected:?} Msg.state={gate} priming={stepping}"
    )
    .unwrap();
    if gate != NONE {
        return Err(io::Error::other(
            "native chain must still own actual Msg.None",
        ));
    }
    let byte = [1u8];
    if unsafe {
        libc::write(
            process.control.as_raw_fd(),
            byte.as_ptr().cast(),
            byte.len(),
        )
    } != 1
    {
        return Err(io::Error::last_os_error());
    }
    ptrace::request(api::PTRACE_CONT, tid, 0, 0)?;
    if process.wait_stop()? != libc::SIGCHLD {
        return Err(io::Error::other(
            "real pipe did not cause a SIGCHLD delivery stop",
        ));
    }
    let delivered = ptrace::registers(tid)?;
    let mut raw = Bytes([0u8; 128]);
    assert_eq!(size_of::<libc::siginfo_t>(), raw.len());
    ptrace::request(api::PTRACE_GETSIGINFO, tid, 0, raw.as_mut_ptr() as usize)?;
    let info = unsafe { &*raw.as_ptr().cast::<libc::siginfo_t>() };
    writeln!(
        process.log,
        "delivered={delivered:?} signo={} code={} errno={} siginfo={:02x?}",
        info.si_signo, info.si_code, info.si_errno, raw.0
    )
    .unwrap();
    if delivered.pc != target
        || info.si_signo != libc::SIGCHLD
        || info.si_code != libc::SI_SIGIO
        || ptrace::message(tid, metadata.message)? != NONE
    {
        return Err(io::Error::other(
            "genuine delivery did not preserve selected PC/Msg/SI_SIGIO",
        ));
    }
    // No SETREGSET, SETSIGINFO, POKETEXT or replacement trampoline. For pending
    // prefix cases, step the genuine first handler and then the original helper.
    ptrace::request(
        if stepping {
            api::PTRACE_SINGLESTEP
        } else {
            api::PTRACE_CONT
        },
        tid,
        0,
        libc::SIGCHLD as usize,
    )?;
    if stepping && process.wait_stop()? != libc::SIGTRAP {
        return Err(io::Error::other(
            "primed real signal did not resume single-stepping",
        ));
    }
    Ok(())
}
