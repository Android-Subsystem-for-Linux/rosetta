use super::*;

#[test]
#[ignore = "requires real FEAT_LSE; execute explicitly on supported device"]
fn all_nine_rmw_families_widths_orders_and_aliases_match_native_and_complete_frame() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for kind in OPERATIONS {
        for size in 0..4 {
            for order in 0..4 {
                for (source, destination, base) in [
                    (0, 1, 2),
                    (0, 0, 1),
                    (16, 17, 28),
                    (0, 2, 2),
                    (18, 18, 18),
                    (27, 28, 31),
                    (31, 0, 2),
                    (0, 31, 2),
                    (31, 31, 31),
                ] {
                    let case = Case {
                        kind,
                        size,
                        acquire: order & 2 != 0,
                        release: order & 1 != 0,
                        source,
                        destination,
                        base,
                    };
                    let code = fixture.publish(Fixture::artifact(&[case.word()]));
                    let reference = fixture.reference_code(case);
                    let sign = 1u64 << ((8 << size) - 1);
                    for (old, input) in [
                        (0, 0),
                        (u64::MAX, 1),
                        (1, u64::MAX),
                        (sign, sign - 1),
                        (sign - 1, sign),
                        (INITIAL, INPUT),
                    ] {
                        let mut state = case.input(input);
                        let before = state.clone();
                        fixture.reset(old);
                        let native = fixture.reference(case, &before, reference);
                        if destination != 31 {
                            assert_eq!(native.result, old & case.mask(), "{case:?}");
                        }
                        assert_eq!(native.flags, before.flags & Frame::NZCV_MASK);
                        let expected_memory = case.update(old, Case::read(&before, source));
                        assert_eq!(
                            &fixture.bytes(true)[OFFSET as usize..OFFSET as usize + 8],
                            &expected_memory.to_le_bytes()
                        );
                        assert_eq!(
                            fixture.run(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_eq!(
                            state,
                            fixture.completed(case.after(&before, old), PC + 4),
                            "{case:?} old={old:#x} input={input:#x}"
                        );
                        assert_eq!(fixture.bytes(false), fixture.bytes(true), "{case:?}");
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires real FEAT_LSE; execute explicitly on supported device"]
fn q_lane_source_and_destination_preserve_all_vectors_and_canonical_state() {
    Fixture::require_lse();
    let mut fixture = Fixture::new();
    for kind in OPERATIONS {
        let case = Case {
            kind,
            size: 3,
            acquire: true,
            release: true,
            source: 16,
            destination: 17,
            base: 28,
        };
        let words = Fixture::pressure(case);
        let artifact = Fixture::artifact(&words);
        Fixture::lanes(&artifact);
        let code = fixture.publish(artifact);
        let reference = fixture.reference_code(case);
        let mut state = case.input(INPUT);
        state.gpr[3] = OFFSET;
        let before = state.clone();
        fixture.reset(INITIAL);
        let native = fixture.reference(case, &before, reference);
        assert_eq!(native.result, INITIAL);
        assert_eq!(
            fixture.run(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(
            state,
            fixture.completed(case.after(&before, INITIAL), PC + words.len() as u64 * 4)
        );
        assert_eq!(fixture.bytes(false), fixture.bytes(true));
    }
}
