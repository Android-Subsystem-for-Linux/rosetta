use super::*;
use std::fmt::Write as _;

mod notification;

pub(super) fn run(case: Case) -> bool {
    let mut process = Process::spawn(case).unwrap();
    match observe(&mut process, case) {
        Ok(true) => {
            if let Err(error) = process.finish() {
                process.capture("failed_completion");
                panic!("{} completion: {error}; {}", case.key(), process.log);
            }
            process.capture("captured");
            eprintln!("original-text native control captured {}", case.key());
            true
        }
        Ok(false) => {
            process.terminate().unwrap();
            process.capture("unreached_not_passed");
            eprintln!("original-text native control unreached {}", case.key());
            false
        }
        Err(error) => {
            process.capture("failed_trace");
            panic!("{} trace: {error}; {}", case.key(), process.log);
        }
    }
}

fn observe(process: &mut Process, case: Case) -> io::Result<bool> {
    let metadata = process.metadata()?;
    if process.wait_stop()? != libc::SIGSTOP {
        return Err(io::Error::other("expected the owned TRACEME stop"));
    }
    ptrace::request(
        api::PTRACE_SETOPTIONS,
        metadata.tid,
        0,
        api::PTRACE_O_EXITKILL as usize,
    )?;
    if case.segment == Segment::PendingPrefix {
        // Prime pending through the real pipe while PC is outside all Artifacts;
        // the first handler must return normally to the original helper text.
        if !seek(process, &metadata, metadata.helper.start)? {
            return Err(io::Error::other("normal hit did not reach its helper"));
        }
        notification::deliver(process, &metadata, metadata.helper.start, true)?;
    }
    let target = metadata.target(case);
    if !seek(process, &metadata, target)? {
        return Ok(false);
    }
    notification::deliver(process, &metadata, target, false)?;
    Ok(true)
}

fn seek(process: &mut Process, metadata: &wire::Metadata, target: u64) -> io::Result<bool> {
    for step in 0..100_000 {
        process.check_deadline()?;
        let current = ptrace::registers(metadata.tid)?;
        writeln!(
            process.log,
            "step={step} pc={:#x} target={target:#x}",
            current.pc
        )
        .unwrap();
        if current.pc == target {
            return Ok(true);
        }
        if current.pc == metadata.leave {
            return Ok(false);
        }
        ptrace::request(api::PTRACE_SINGLESTEP, metadata.tid, 0, 0)?;
        let signal = process.wait_stop()?;
        if signal != libc::SIGTRAP {
            return Err(io::Error::other(format!("unexpected step signal {signal}")));
        }
    }
    Err(io::Error::other(
        "native-control target exceeded the instruction-step budget",
    ))
}
