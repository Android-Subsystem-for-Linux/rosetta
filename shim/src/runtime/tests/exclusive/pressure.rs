use super::*;

#[test]
fn all_gprs_live_force_q_lanes_without_leaking_vectors_or_virtual_tls() {
    if Fixture::child(
        "pressure::all_gprs_live_force_q_lanes_without_leaking_vectors_or_virtual_tls",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    for size in 0..4 {
        let case = Case {
            size,
            acquire: true,
            release: true,
            base: 27,
            data: 16,
            status: 17,
            mask: 28,
        };
        fixture.reset();
        let (loaded, status) = Native::update(size, true, true, fixture.reference_address(), MASK);
        assert_eq!(status, 0);
        // The source uses every ordinary GPR. These reads have no architectural
        // effect, but prevent the allocator from silently taking a free GPR.
        let mut words = vec![0xd53b_d052, 0xd51b_d05c]; // MRS x18; MSR TPIDR,x28.
        words.extend(case.words());
        words.extend((0..31).map(|register| 0xaa1f_001f | (register << 5)));
        let code = Fixture::code(&words);
        Fixture::assert_lanes(&code);
        let recovery = code.decode_recovery().unwrap();
        assert!(
            recovery
                .layouts()
                .iter()
                .any(|layout| !layout.tls.is_empty())
        );
        let mut state = fixture.input(case);
        let mut expected = fixture.completed(&state, &words);
        expected.gpr[18] = state.tls[0];
        expected.tls[0] = MASK;
        expected.gpr[16] = loaded;
        expected.gpr[17] = status;
        fixture.execute(&code, &mut state);
        assert_eq!(state, expected, "Q pressure size={size}");
        fixture.assert_memory();
    }
    eprintln!("exclusive Q-lane pressure: all 31 GPRs touched, full guest Q/TLS/GP preserved");
    Fixture::complete();
}
