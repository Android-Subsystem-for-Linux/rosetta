use super::*;

#[test]
fn busybox_or_retry_matches_native_for_all_widths_orderings_and_reserved_roles() {
    if Fixture::child(
        "update::busybox_or_retry_matches_native_for_all_widths_orderings_and_reserved_roles",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let mut count = 0;
    for size in 0..4 {
        for acquire in [false, true] {
            for release in [false, true] {
                for index in 0..BANK.len() {
                    let case = Case {
                        size,
                        acquire,
                        release,
                        base: BANK[index],
                        data: BANK[(index + 1) % BANK.len()],
                        status: BANK[(index + 2) % BANK.len()],
                        mask: 3,
                    };
                    fixture.reset();
                    let (loaded, status) =
                        Native::update(size, acquire, release, fixture.reference_address(), MASK);
                    assert_eq!(status, 0);
                    let words = case.words();
                    let code = Fixture::code(&words);
                    let mut state = fixture.input(case);
                    let mut expected = fixture.completed(&state, &words);
                    expected.gpr[case.data as usize] = loaded;
                    expected.gpr[case.status as usize] = status;
                    fixture.execute(&code, &mut state);
                    assert_eq!(state, expected, "{case:?}");
                    fixture.assert_memory();
                    count += 1;
                }
            }
        }
    }
    eprintln!("exclusive OR/CBNZ: {count} native/DBT pairs, complete Frame and page contents");
    Fixture::complete();
}

#[test]
fn aligned_guest_sp_is_a_real_exclusive_base() {
    if Fixture::child("update::aligned_guest_sp_is_a_real_exclusive_base") {
        return;
    }
    let mut fixture = Fixture::new();
    for size in 0..4 {
        let case = Case {
            size,
            acquire: true,
            release: true,
            base: 31,
            data: 16,
            status: 28,
            mask: 3,
        };
        fixture.reset();
        let (loaded, status) = Native::update(size, true, true, fixture.reference_address(), MASK);
        assert_eq!(status, 0);
        let words = case.words();
        let code = Fixture::code(&words);
        let mut state = fixture.input(case);
        let mut expected = fixture.completed(&state, &words);
        expected.gpr[16] = loaded;
        expected.gpr[28] = status;
        fixture.execute(&code, &mut state);
        assert_eq!(state, expected);
        fixture.assert_memory();
    }
    Fixture::complete();
}
