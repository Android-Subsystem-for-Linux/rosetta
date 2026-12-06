use super::*;

pub(super) fn run(variant: u8) -> ! {
    assert!(variant < 2);
    let mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new();
    fixture.thread.bind_interrupt(receiver).unwrap();
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    super::mask::verify(mask);
    let (expected, desired, base) = if variant == 0 {
        (0, 1, 2)
    } else {
        (16, 17, 28)
    };
    let case = Case {
        size: 3,
        acquire: true,
        release: true,
        expected,
        desired,
        base,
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
    let expected = fixture.completed(case.after(&state, INITIAL), PC + 4);
    let message = AtomicU32::new(PREP);
    let start = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
    let recovery = code.decode_recovery().unwrap();
    let access = recovery
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    let target = start + u64::from(access.end);
    notice::stop(&mut output, target, &message);
    // SAFETY: The fixture owns the aligned window, live message, code and interrupt pipe.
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
    assert_eq!(state, expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    verify_pending(&mut fixture, &probe, &mut state, &message, expected);
    drop(fixture);
    notice::finish(&format!(
        "CAS variant={variant} target={target:#x}: full Frame/memory/Msg/pending/ack"
    ));
}

fn verify_pending(
    fixture: &mut Fixture,
    probe: &Executable,
    state: &mut Frame,
    message: &AtomicU32,
    mut expected: Frame,
) {
    // SAFETY: OFFSET is a readable u64 within the fixture's stopped guest window.
    assert_eq!(
        unsafe { ((fixture.window.base() + OFFSET) as *const u64).read() },
        DESIRED
    );
    // SAFETY: The same live window and message remain owned while the notice is pending.
    assert_eq!(
        unsafe {
            fixture
                .thread
                .execute(probe, state, fixture.window.base(), Some(message), None)
        }
        .unwrap(),
        Stop::Interrupted
    );
    expected.pc = 0x2000;
    assert_eq!(state, &expected);
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    // SAFETY: The acknowledged pipe leaves this finite NOP probe free to terminate.
    assert_eq!(
        unsafe {
            fixture
                .thread
                .execute(probe, state, fixture.window.base(), Some(message), None)
        }
        .unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.pc = 0x2004;
    assert_eq!(state, &expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    // SAFETY: Execution is stopped and OFFSET still identifies the owned readable u64.
    assert_eq!(
        unsafe { ((fixture.window.base() + OFFSET) as *const u64).read() },
        DESIRED
    );
}
