use super::*;

#[test]
fn unadmitted_targets_keep_the_real_call_or_return_event_and_the_live_bank() {
    if Fixture::child(
        "misses::unadmitted_targets_keep_the_real_call_or_return_event_and_the_live_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    let continuation = fixture.publish(CALLER + 4, &[SVC]);
    let callee = fixture.publish(CALLEE, &[0x9100_2400, RET]);
    fixture
        .tables
        .remove(Isa::A64, CALLEE, callee.native_entry());
    let input = fixture.input(CALLER);
    let mut expected = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    expected.gpr[30] = CALLER + 4;
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(actual, expected);

    fixture
        .tables
        .insert(Isa::A64, CALLEE, callee.native_entry())
        .unwrap();
    fixture
        .tables
        .remove(Isa::A64, CALLER + 4, continuation.native_entry());
    let mut expected = fixture.expected(&input, CALLER + 4, ExitKind::Return, 4);
    expected.gpr[0] += 9;
    expected.gpr[30] = CALLER + 4;
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(actual, expected);
    drop(fixture);
    Fixture::complete();
}
