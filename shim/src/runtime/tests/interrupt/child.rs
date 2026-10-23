use super::*;
use std::fs::File;

mod dit;

pub(super) fn run(case: Case) -> ! {
    case.require_dit();
    let parent: i32 = std::env::var("SHIM_NATIVE_INTERRUPT_PARENT")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    assert_eq!(unsafe { libc::getppid() }, parent);
    let receiver = unsafe { OwnedFd::from_raw_fd(CONTROL) };
    rustix::io::fcntl_setfd(&receiver, rustix::io::FdFlags::CLOEXEC).unwrap();
    let mut metadata = unsafe { File::from_raw_fd(METADATA) };
    let requested_mask = mask::install();
    let mut execution = ExecutionThread::new().unwrap();
    execution.bind_interrupt(receiver).unwrap();
    assert!(!execution.acknowledge_interrupt().unwrap());
    let (effective_mask, libc_rtmin) = mask::verify(requested_mask);
    let code = case.compile();
    let nop = case.nop();
    let message = Box::new(AtomicU32::new(PREP)); // actual Msg.Prep -> native None -> Prep gate
    let mut current = case.initial();
    let input = current.clone();
    let code_start = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
    let ranges = Case::ranges();
    writeln!(
        metadata,
        "META 2 {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
        std::process::id(),
        unsafe { libc::syscall(libc::SYS_gettid) },
        code_start,
        code_start + code.artifact().code().len() as u64,
        ranges[0].1,
        ranges[0].2,
        ranges[1].1,
        ranges[1].2,
        ranges[2].1,
        ranges[2].2,
        ranges[3].1,
        ranges[3].2,
        &*message as *const AtomicU32 as usize,
        requested_mask,
        effective_mask,
        libc_rtmin
    )
    .unwrap();
    metadata.flush().unwrap();
    crate::runtime::tests::ptrace::request(linux_raw_sys::ptrace::PTRACE_TRACEME, 0, 0, 0).unwrap();
    assert_eq!(
        unsafe {
            libc::syscall(
                libc::SYS_tgkill,
                libc::getpid(),
                libc::syscall(libc::SYS_gettid),
                libc::SIGSTOP,
            )
        },
        0
    );
    let stopped = dit::execute(case, &mut execution, &code, &mut current, &message, "first");
    case.capture(
        "first.capture",
        format_args!(
            "case={case:?}\nstop={stopped:?}\ninput={input:#?}\nactual={current:#?}\nmsg={}\n",
            message.load(Ordering::Acquire)
        ),
    );

    assert_eq!(
        message.load(Ordering::Acquire),
        PREP,
        "first return must leave Msg.Prep"
    );
    let first = current.clone();
    match case.segment {
        Segment::Entry | Segment::DitPrefix | Segment::Artifact => {
            assert_eq!(stopped, Stop::Interrupted);
            case.check(&current, &input, "interrupted original supported state");
        }
        Segment::Leave | Segment::DitLeave => {
            assert_eq!(stopped, Stop::Boundary(ExitKind::Syscall));
            case.check(
                &current,
                &case.completed(&input),
                "committed syscall survives late notice",
            );
        }
    }
    let mut pending_expected = current.clone();
    pending_expected.pc = nop.artifact().source().start();
    assert_eq!(
        dit::execute(
            case,
            &mut execution,
            &nop,
            &mut current,
            &message,
            "pending"
        ),
        Stop::Interrupted,
        "unacknowledged notice must remain pending"
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    case.check(
        &current,
        &pending_expected,
        "pending entry does not execute NOP",
    );
    let pending = current.clone();
    assert!(execution.acknowledge_interrupt().unwrap());
    assert_eq!(
        dit::execute(case, &mut execution, &nop, &mut current, &message, "ack"),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = pending_expected;
    expected.pc = nop.artifact().source().end();
    case.check(&current, &expected, "acknowledged NOP completes");
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(!execution.acknowledge_interrupt().unwrap());
    case.capture("capture", format_args!("case={case:?}\nfirst_stop={stopped:?}\ninput={input:#?}\nfirst={first:#?}\npending={pending:#?}\nafter_ack={current:#?}\nmsg={}\n", message.load(Ordering::Acquire)));
    drop(execution);
    eprintln!(
        "INTERRUPT_CHILD_OK {} supported Frame and Msg gate verified",
        case.key()
    );
    unsafe { libc::_exit(73) }
}
