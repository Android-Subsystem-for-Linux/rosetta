use super::*;

#[test]
fn register_and_memory_targets_preserve_the_stack_flags_and_all_other_state() {
    let mut fixture = Fixture::new(128 * 1024);
    for case in Case::all() {
        let code = fixture.code(PC, &case.bytes());
        for deferred in [false, true] {
            let mut actual = case.prepare(&mut fixture);
            if deferred {
                actual.deferred = [
                    u64::from(u32::MAX),
                    1,
                    0,
                    crate::ir::Binary::Add.flag_tag(crate::ir::Width::Word),
                ];
            }
            let mut expected = case.jumped(&actual);
            expected.deferred = [0; 4];
            if deferred && !case.after_add {
                expected.flags = 0x257;
            }
            let memory = fixture.bytes();
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Jump)
            );
            assert_eq!(actual, expected, "{} deferred={deferred}", case.name);
            assert_eq!(fixture.bytes(), memory, "{}", case.name);
        }
    }
}

#[test]
fn register_jump_does_not_access_an_unmapped_stack() {
    let mut fixture = Fixture::new(128 * 1024);
    let code = fixture.code(PC, &[0xff, 0xe0]);
    let mut actual = fixture.state(PC, u64::MAX);
    actual.gpr[0] = DESTINATION;
    let mut expected = actual.clone();
    expected.pc = DESTINATION;
    expected.exit = ExitKind::Jump.encode(2);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(actual, expected);
}
