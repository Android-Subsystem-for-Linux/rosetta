use super::*;
use std::fs::File;

mod execution;
mod state;

pub(super) fn run(case: Case) -> ! {
    let parent: i32 = std::env::var(PARENT).unwrap().parse().unwrap();
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    assert_eq!(unsafe { libc::getppid() }, parent);
    let receiver = unsafe { OwnedFd::from_raw_fd(CONTROL) };
    rustix::io::fcntl_setfd(&receiver, rustix::io::FdFlags::CLOEXEC).unwrap();
    let mut metadata = unsafe { File::from_raw_fd(METADATA) };
    let requested = mask::install();
    let mut fixture = Fixture::new();
    fixture.thread.bind_interrupt(receiver).unwrap();
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    mask::verify(requested);
    let mut program = Program::new(&mut fixture, case.mode);
    let message = Box::new(AtomicU32::new(PREP));
    wire::Metadata::write(&program, case.mode, &message, &mut metadata);
    let caller = Arc::clone(&program.caller);
    let mut current = program.input.clone();
    let stopped = program.execute(&mut fixture, &caller, &mut current, &message, true);
    case.capture(
        "first.capture",
        format!(
            "case={case:?}\nfirst_stop={stopped:?}\ninput={:#?}\nactual={current:#?}\nmsg={}\n",
            program.input,
            message.load(Ordering::Acquire)
        ),
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    program.check_first(case, fixture.base(), stopped, &current);

    let first = current.clone();
    let probe = Arc::clone(&program.probe);
    let mut pending_expected = current.clone();
    pending_expected.pc = REMOTE;
    assert_eq!(
        program.execute(&mut fixture, &probe, &mut current, &message, false),
        Stop::Interrupted,
        "unacknowledged real notice must block native entry"
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert_eq!(
        current, pending_expected,
        "pending entry must not execute ADD x4"
    );
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    assert_eq!(
        program.execute(&mut fixture, &probe, &mut current, &message, false),
        Stop::Boundary(ExitKind::Syscall)
    );
    pending_expected.gpr[4] += 7;
    pending_expected.pc = REMOTE + 8;
    pending_expected.exit = ExitKind::Syscall.encode(4);
    assert_eq!(
        current, pending_expected,
        "acknowledged entry executes its actual ADD/SVC"
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    case.capture("capture", format!(
        "case={case:?}\nfirst_stop={stopped:?}\nfirst={first:#?}\nafter_ack={current:#?}\nmsg={}\n",
        message.load(Ordering::Acquire)));
    drop((program, caller, probe, fixture));
    eprintln!(
        "NATIVE_CONTROL_CHILD_OK {} full Frame/Msg/pending/ack verified",
        case.key()
    );
    unsafe { libc::_exit(73) }
}
