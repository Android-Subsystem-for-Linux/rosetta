use super::*;

#[test]
fn tag_collisions_keep_the_real_call_or_return_event_and_preserve_the_live_bank() {
    if Fixture::child(
        "misses::tag_collisions_keep_the_real_call_or_return_event_and_preserve_the_live_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    let continuation = fixture.publish(CALLER + 4, &[SVC]);
    let callee = fixture.publish(CALLEE, &[0x9100_2400, RET]);
    fixture.publish(CALLEE + PAGE, &[SVC]); // Same slot, a different full PC tag.
    let input = fixture.input(CALLER);
    let mut expected = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    expected.gpr[30] = CALLER + 4;
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(actual, expected);

    unsafe { fixture.cache.admit(&callee) };
    fixture.publish(CALLER + PAGE + 4, &[SVC]); // Collide with the actual return.
    let mut expected = fixture.expected(&input, CALLER + 4, ExitKind::Return, 4);
    expected.gpr[0] += 9;
    expected.gpr[30] = CALLER + 4;
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(actual, expected);
    // Both displaced targets remain strong-owned until the cache is cleared.
    drop((continuation, callee));
    drop(fixture);
    Fixture::complete();
}

#[test]
fn changed_bytes_and_real_source_eof_miss_without_executing_the_old_target() {
    if Fixture::child(
        "misses::changed_bytes_and_real_source_eof_miss_without_executing_the_old_target",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    fixture.publish(CALLEE, &[0x9100_2400, 0xd503_201f, 0xd503_201f, RET]);
    let input = fixture.input(CALLER);
    let mut expected = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    expected.gpr[30] = CALLER + 4;
    fixture.words(CALLEE, &[0x9100_3400]);
    for eof in [false, true] {
        if eof {
            // Caller/source remains in the file; only the target page is EOF.
            rustix::fs::ftruncate(&fixture.file, CALLEE / PAGE * PAGE).unwrap();
        }
        let mut actual = input.clone();
        assert_eq!(
            fixture.execute(&caller, &mut actual),
            Stop::Boundary(ExitKind::Call),
            "source guard EOF={eof} must use the actual cold Call target"
        );
        assert_eq!(actual, expected, "source guard EOF={eof}");
    }
    drop(fixture);
    Fixture::complete();
}
