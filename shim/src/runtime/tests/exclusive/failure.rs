use super::*;

#[test]
fn clrex_and_unmatched_store_follow_native_valid_address_failure() {
    if Fixture::child("failure::clrex_and_unmatched_store_follow_native_valid_address_failure") {
        return;
    }
    let mut fixture = Fixture::new();
    for size in 0..4 {
        for load in [false, true] {
            let case = Case {
                size,
                acquire: false,
                release: false,
                base: 27,
                data: 16,
                status: 28,
                mask: 3,
            };
            fixture.reset();
            let mut state = fixture.input(case);
            let (loaded, status) =
                Native::failed_store(size, fixture.reference_address(), state.gpr[16], load);
            assert_eq!(status, 1);
            let mut words = Vec::new();
            if load {
                words.extend([case.load(), 0xd503_3f5f]); // CLREX after a real load.
            }
            words.push(case.store());
            let code = Fixture::code(&words);
            let mut expected = fixture.completed(&state, &words);
            expected.gpr[16] = loaded;
            expected.gpr[28] = status;
            fixture.execute(&code, &mut state);
            assert_eq!(state, expected, "size={size} load_before_clear={load}");
            fixture.assert_memory();
        }
    }
    // Bad-address STXR faulting with an invalid monitor is implementation-defined;
    // this test deliberately makes no assertion that it must fault.
    Fixture::complete();
}
