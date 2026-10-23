use super::*;

#[test]
fn ldar_stlr_match_native_widths_and_reserved_registers() {
    if Fixture::child("ordered::ldar_stlr_match_native_widths_and_reserved_registers") {
        return;
    }
    let mut fixture = Fixture::new();
    for size in 0..4 {
        for index in 0..BANK.len() {
            let case = Case {
                size,
                acquire: true,
                release: true,
                base: BANK[index],
                data: BANK[(index + 1) % BANK.len()],
                status: BANK[(index + 2) % BANK.len()],
                mask: 3,
            };
            fixture.reset();
            let mut state = fixture.input(case);
            let loaded = Native::ordered(
                size,
                fixture.reference_address(),
                state.gpr[case.data as usize],
            );
            let words = [
                0x089f_fc00 | (size << 30) | (case.base << 5) | case.data,
                0x08df_fc00 | (size << 30) | (case.base << 5) | case.status,
            ];
            let code = Fixture::code(&words);
            let mut expected = fixture.completed(&state, &words);
            expected.gpr[case.status as usize] = loaded;
            fixture.execute(&code, &mut state);
            assert_eq!(state, expected, "{case:?}");
            fixture.assert_memory();
        }
    }
    Fixture::complete();
}
