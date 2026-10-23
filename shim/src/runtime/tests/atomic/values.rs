use super::*;

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn all_widths_orders_aliases_and_zero_registers_match_native_values_and_full_frame() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for size in 0..4 {
        for (acquire, release) in [(false, false), (true, false), (false, true), (true, true)] {
            for (expected, desired, base) in [
                (0, 1, 2),
                (16, 17, 28),
                (17, 16, 18),
                (18, 27, 16),
                (27, 28, 17),
                (28, 18, 27),
                (16, 17, 31),
                (0, 0, 2),
                (0, 1, 0),
                (0, 1, 1),
                (0, 0, 0),
                (16, 16, 28),
                (16, 17, 16),
                (16, 17, 17),
                (16, 16, 16),
                (31, 1, 2),
                (0, 31, 2),
                (31, 31, 31),
            ] {
                let case = Case {
                    size,
                    acquire,
                    release,
                    expected,
                    desired,
                    base,
                };
                let code = fixture.publish(Fixture::artifact(&[case.word()]));
                for matches in [false, true] {
                    let before = case.input();
                    let expected_input = Case::read(&before, expected);
                    let old = (expected_input ^ u64::from(!matches)) & case.mask();
                    fixture.reset(old | (INITIAL & !case.mask()));
                    let observed = Native::compare(
                        case,
                        expected_input,
                        Case::read(&before, desired),
                        fixture.reference.base() + OFFSET,
                    );
                    assert_eq!(observed, old);
                    let mut state = before.clone();
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        state,
                        fixture.completed(case.after(&before, observed), PC + 4),
                        "{case:?} match={matches}"
                    );
                    assert_eq!(
                        Fixture::bytes(&fixture.window),
                        Fixture::bytes(&fixture.reference),
                        "{case:?} match={matches}"
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn exclusive_source_q_lane_pressure_preserves_every_guest_vector_and_tls_slot() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for pressure in [false, true] {
        for size in 0..4 {
            for (expected, desired, base) in [(16, 17, 28), (27, 18, 31)] {
                let case = Case {
                    size,
                    acquire: true,
                    release: true,
                    expected,
                    desired,
                    base,
                };
                let words = if pressure {
                    Fixture::pressure(case)
                } else {
                    vec![0xc85f_7c7f, 0xd503_3f5f, case.word()]
                };
                let artifact = Fixture::artifact(&words);
                if pressure {
                    Fixture::assert_lanes(&artifact);
                } else {
                    assert!(artifact.layouts().iter().any(|layout| {
                        layout.bindings.iter().any(|binding| {
                            binding.register == crate::ir::Register::Gpr(expected)
                                && matches!(
                                    binding.location,
                                    crate::recovery::Location::Hardware(_)
                                )
                        })
                    }));
                }
                let code = fixture.publish(artifact);
                let mut before = case.input();
                before.gpr[3] = OFFSET;
                let old = Case::read(&before, expected);
                fixture.reset(old);
                let observed = Native::compare(
                    case,
                    old,
                    Case::read(&before, desired),
                    fixture.reference.base() + OFFSET,
                );
                let mut state = before.clone();
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    state,
                    fixture.completed(case.after(&before, observed), PC + words.len() as u64 * 4),
                    "{case:?} q_pressure={pressure}"
                );
                assert_eq!(
                    Fixture::bytes(&fixture.window),
                    Fixture::bytes(&fixture.reference),
                    "{case:?} q_pressure={pressure}"
                );
            }
        }
    }
}
