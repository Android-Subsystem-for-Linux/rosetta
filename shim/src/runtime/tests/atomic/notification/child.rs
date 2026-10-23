use super::*;
use std::fs::File;

pub(super) fn run(variant: u8) -> ! {
    assert!(variant < 2);
    let parent: i32 = std::env::var("SHIM_CAS_NOTICE_PARENT")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    assert_eq!(unsafe { libc::getppid() }, parent);
    let mask = mask::install();
    let receiver = unsafe { OwnedFd::from_raw_fd(CONTROL) };
    rustix::io::fcntl_setfd(&receiver, rustix::io::FdFlags::CLOEXEC).unwrap();
    let mut output = unsafe { File::from_raw_fd(METADATA) };
    let mut fixture = Fixture::new();
    fixture.thread.bind_interrupt(receiver).unwrap();
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    super::mask::verify(mask);
    let case = if variant == 0 {
        Case {
            size: 3,
            acquire: true,
            release: true,
            expected: 0,
            desired: 1,
            base: 2,
        }
    } else {
        Case {
            size: 3,
            acquire: true,
            release: true,
            expected: 16,
            desired: 17,
            base: 28,
        }
    };
    let code = fixture.publish(Fixture::artifact(&[case.word()]));
    let probe = fixture.publish(
        Compiler::compile(
            Source::new(Isa::A64, 0x2000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
            Fixture::target(),
        )
        .unwrap(),
    );
    fixture.reset(INITIAL);
    let mut state = case.input();
    let before = state.clone();
    let message = AtomicU32::new(PREP);
    let start = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
    let access = code
        .artifact()
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    let target = start + u64::from(access.end);
    writeln!(
        output,
        "{} {} {} {}",
        std::process::id(),
        unsafe { libc::syscall(libc::SYS_gettid) },
        target,
        &message as *const AtomicU32 as usize
    )
    .unwrap();
    output.flush().unwrap();
    // All allocation, Arc operations and pipe binding finish before single-step.
    ptrace::request(api::PTRACE_TRACEME, 0, 0, 0).unwrap();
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
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &code,
                &mut state,
                fixture.window.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Interrupted
    );
    let mut expected = fixture.completed(case.after(&before, INITIAL), PC + 4);
    assert_eq!(
        state, expected,
        "committed CAS must not be rolled back or executed twice"
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    let memory = unsafe { ((fixture.window.base() + OFFSET) as *const u64).read() };
    assert_eq!(memory, DESIRED);
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &probe,
                &mut state,
                fixture.window.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Interrupted
    );
    expected.pc = 0x2000;
    assert_eq!(
        state, expected,
        "pending control notice must stop the next entry"
    );
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &probe,
                &mut state,
                fixture.window.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.pc = 0x2004;
    assert_eq!(state, expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    assert_eq!(
        unsafe { ((fixture.window.base() + OFFSET) as *const u64).read() },
        DESIRED
    );
    drop(fixture);
    eprintln!(
        "CAS_NOTICE_OK variant={variant} target={target:#x}: full Frame/memory/Msg/pending/ack"
    );
    unsafe { libc::_exit(73) }
}
