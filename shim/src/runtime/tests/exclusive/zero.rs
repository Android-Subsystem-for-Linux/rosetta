use super::*;

#[test]
fn xzr_data_and_wzr_status_preserve_complete_guest_state() {
    if Fixture::child("zero::xzr_data_and_wzr_status_preserve_complete_guest_state") {
        return;
    }
    let mut fixture = Fixture::new();
    for size in 0..4 {
        let case = Case {
            size,
            acquire: false,
            release: false,
            base: 16,
            data: 31,
            status: 17,
            mask: 3,
        };
        fixture.reset();
        assert_eq!(Native::zero(size, fixture.reference_address()), 0);
        let words = case.words();
        let code = Fixture::code(&words);
        let mut state = fixture.input(case);
        let mut expected = fixture.completed(&state, &words);
        expected.gpr[17] = 0;
        fixture.execute(&code, &mut state);
        assert_eq!(state, expected);
        fixture.assert_memory();

        let case = Case {
            data: 17,
            status: 31,
            ..case
        };
        fixture.reset();
        let (loaded, _) = Native::update(size, false, false, fixture.reference_address(), 0);
        let words = case.words();
        let code = Fixture::code(&words);
        let mut state = fixture.input(case);
        state.gpr[3] = 0;
        let mut expected = fixture.completed(&state, &words);
        expected.gpr[17] = loaded;
        fixture.execute(&code, &mut state);
        assert_eq!(state, expected);
        // WZR discards status; store data equals existing contents, so both legal
        // success/failure outcomes preserve this page. No success is inferred.
        fixture.assert_memory();
    }
    Fixture::complete();
}
