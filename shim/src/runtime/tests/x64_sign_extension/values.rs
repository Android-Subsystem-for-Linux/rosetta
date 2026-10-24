use super::*;

#[test]
fn all_widths_preserve_flags_and_write_only_the_architectural_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in cases() {
        let code = fixture.code(PC, case.bytes);
        for value in VALUES {
            let (before, after) = prepare(&fixture, &case, *value);
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{} value={value:#x}",
                case.name
            );
            assert_eq!(state, after, "{} value={value:#x}", case.name);
        }
    }
}

#[test]
fn every_reachable_sign_extension_word_restores_the_complete_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in cases() {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        for offset in (0..artifact.code().len()).step_by(4) {
            let (mut before, after) = prepare(&fixture, &case, 0xdead_beef);
            before.materialize_flags().unwrap();
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        case.name
                    );
                    let committed = state.pc == after.pc;
                    assert_eq!(
                        &state,
                        if committed { &after } else { &before },
                        "{} offset={offset} committed={committed}",
                        case.name
                    );
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", case.name),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 sign extension BRK captured={captured}");
}

#[test]
fn cqo_feeds_signed_division_with_the_correct_high_dividend() {
    let mut fixture = Fixture::new(CAPACITY);
    let bytes = [0x48, 0x99, 0x48, 0xf7, 0xfb];
    let code = fixture.code(PC, &bytes);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = (-10i64) as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = 3;
    before.flags = 0xed7;
    let mut after = before.clone();
    after.gpr[0] = (-3i64) as u64;
    after.gpr[2] = (-1i64) as u64;
    after.pc = PC + bytes.len() as u64;
    after.exit = ExitKind::Fallthrough.encode(0);
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, after);
}
