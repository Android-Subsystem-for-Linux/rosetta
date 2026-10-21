use super::*;
use linux_raw_sys::ptrace as api;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug)]
pub(super) enum Outcome {
    Captured,
    Unreached,
}

mod native;
pub(super) use native::request;
use native::{message, registers};

pub(super) fn run(case: Case) -> Outcome {
    let mut process = Process::spawn(case).unwrap();
    let outcome = observe(&mut process, case);
    match outcome {
        Ok(Outcome::Captured) => {
            if let Err(error) = process.finish() {
                process.capture("failed_completion");
                panic!("{} completion failed: {error}; {}", case.key(), process.log);
            }
            process.capture("captured");
            eprintln!("native original-text interrupt captured {}", case.key());
            Outcome::Captured
        }
        Ok(Outcome::Unreached) => {
            process.terminate().unwrap();
            process.capture("unreached_not_passed");
            eprintln!("native original-text interrupt unreached {}", case.key());
            Outcome::Unreached
        }
        Err(error) => {
            process.capture("failed_trace");
            panic!("{} ptrace failed: {error}; {}", case.key(), process.log);
        }
    }
}

fn observe(process: &mut Process, case: Case) -> io::Result<Outcome> {
    let metadata = process.metadata()?;
    let tid = metadata.tid;
    if process.wait_stop()? != libc::SIGSTOP {
        return Err(io::Error::other(
            "helper did not enter its own TRACEME stop",
        ));
    }
    request(
        api::PTRACE_SETOPTIONS,
        tid,
        0,
        api::PTRACE_O_EXITKILL as usize,
    )?;
    let target = metadata.target(case);
    let mut visited_leave = false;
    let mut selected = None;
    for step in 0..100_000 {
        process.check_deadline()?;
        let current = registers(tid)?;
        writeln!(process.log, "step={step} pc={:#x}", current.pc).unwrap();
        if current.pc == target {
            selected = Some(current);
            break;
        }
        match case.segment {
            segment if segment.is_entry() && metadata.code.contains(&current.pc) => {
                return Ok(Outcome::Unreached);
            }
            segment if segment.is_leave() => {
                if metadata.transitions[segment.range_index().unwrap()].contains(&current.pc) {
                    visited_leave = true;
                } else if visited_leave {
                    return Ok(Outcome::Unreached);
                }
            }
            _ => (),
        }
        request(api::PTRACE_SINGLESTEP, tid, 0, 0)?;
        let signal = process.wait_stop()?;
        if signal != libc::SIGTRAP {
            return Err(io::Error::other(format!(
                "single-step unexpectedly stopped signal {signal}"
            )));
        }
    }
    let selected = selected
        .ok_or_else(|| io::Error::other("native target was not reached within step budget"))?;
    writeln!(
        process.log,
        "selected actual original text target={target:#x} regs={selected:?}"
    )
    .unwrap();
    let gate = message(tid, metadata.message)?;
    writeln!(process.log, "selected Msg.state={gate}").unwrap();
    if !matches!(gate, NONE | PREP)
        || (case.segment == Segment::Artifact && gate != NONE)
        || (case.segment.is_entry() && case.offset == 0 && gate != PREP)
        || (case.segment.is_leave()
            && target + 4 == metadata.transitions[case.segment.range_index().unwrap()].end
            && gate != PREP)
    {
        return Err(io::Error::other("actual native Msg gate differs"));
    }
    // The tracee is stopped before the selected original instruction. Its real
    // receiver is still alive; only write the genuine pipe, never forge siginfo.
    let byte = [1u8];
    let written = unsafe {
        libc::write(
            process.control.as_raw_fd(),
            byte.as_ptr().cast(),
            byte.len(),
        )
    };
    if written != 1 {
        return Err(io::Error::last_os_error());
    }
    request(api::PTRACE_CONT, tid, 0, 0)?;
    let signal = process.wait_stop()?;
    if signal != libc::SIGCHLD {
        return Err(io::Error::other(format!(
            "real FASYNC delivery signal differs: {signal}"
        )));
    }
    let delivered = registers(tid)?;
    if message(tid, metadata.message)? != gate {
        return Err(io::Error::other("Msg changed before selected delivery PC"));
    }
    let mut raw = Bytes([0u8; 128]);
    assert_eq!(std::mem::size_of::<libc::siginfo_t>(), raw.len());
    request(api::PTRACE_GETSIGINFO, tid, 0, raw.as_mut_ptr() as usize)?;
    // Kernel writes into initialized aligned bytes, not a Rust struct copy
    // whose padding could become uninitialized before it is archived.
    let info = unsafe { &*raw.as_ptr().cast::<libc::siginfo_t>() };
    writeln!(
        process.log,
        "delivery target={target:#x} regs={delivered:?} signo={} code={} errno={} siginfo={:02x?}",
        info.si_signo, info.si_code, info.si_errno, raw.0
    )
    .unwrap();
    if delivered.pc != target || info.si_signo != libc::SIGCHLD || info.si_code != libc::SI_SIGIO {
        return Err(io::Error::other(
            "real pipe delivery did not preserve the selected PC/SI_SIGIO siginfo",
        ));
    }
    // Resume the actual queued signal; no SETSIGINFO, SETREGSET or text write.
    request(api::PTRACE_CONT, tid, 0, libc::SIGCHLD as usize)?;
    Ok(Outcome::Captured)
}
