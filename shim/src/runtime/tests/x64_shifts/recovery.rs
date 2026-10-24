use super::*;

#[test]
fn every_reachable_shift_word_restores_old_or_new_deferred_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
        let opcode = match kind {
            ShiftKind::Left => 0xe0,
            ShiftKind::Right => 0xe8,
            ShiftKind::Arithmetic => 0xf8,
        };
        let bytes = [0xc1, opcode, 1];
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let mut before = fixture.state(PC, STACK);
            before.gpr[0] = DATA;
            before.flags = 0xed7;
            let (result, flags) = shift(kind, DATA, 1, 4, before.flags);
            let mut expected = before.clone();
            expected.gpr[0] = result;
            expected.flags = flags;
            expected.deferred = [0; 4];
            expected = finish(expected, bytes.len());
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{kind:?} offset={offset}");
                    let committed = state.pc == expected.pc;
                    let expected_state = if committed { &expected } else { &before };
                    assert_eq!(
                        &state, expected_state,
                        "{kind:?} offset={offset} committed={committed}"
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{kind:?} offset={offset}: {other:?}"),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 shift BRK captured={captured}");
}
