use super::*;

#[test]
fn direct_call_and_blr_x30_return_to_real_continuations_in_one_native_entry() {
    if Fixture::child(
        "calls::direct_call_and_blr_x30_return_to_real_continuations_in_one_native_entry",
    ) {
        return;
    }
    for indirect in [false, true] {
        let mut fixture = Fixture::new();
        let caller = fixture.publish(
            CALLER,
            &[if indirect {
                0xd63f_03c0 // BLR x30 must read the old target before replacing LR.
            } else {
                Fixture::branch(CALLER, CALLEE, true)
            }],
        );
        fixture.publish(CALLER + 4, &[SVC]);
        // Four words force the real SIMD source comparison that borrows q0/q1.
        fixture.publish(CALLEE, &[0x9100_2400, 0xd503_201f, 0xd503_201f, RET]);
        let mut input = fixture.input(CALLER);
        if indirect {
            input.gpr[30] = CALLEE;
        }
        let mut expected = fixture.expected(&input, CALLER + 8, ExitKind::Syscall, 4);
        expected.gpr[0] += 9;
        expected.gpr[30] = CALLER + 4;
        let mut actual = input;
        assert_eq!(
            fixture.execute(&caller, &mut actual),
            Stop::Boundary(ExitKind::Syscall),
            "a cold Call/Return would expose an intervening Rust dispatch"
        );
        assert_eq!(actual, expected, "BLR x30={indirect}");
    }
    Fixture::complete();
}

#[test]
fn arbitrary_returns_and_cross_page_jump_keep_the_original_guest_lr_and_full_bank() {
    if Fixture::child(
        "calls::arbitrary_returns_and_cross_page_jump_keep_the_original_guest_lr_and_full_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[0xd65f_0260]); // RET x19.
    fixture.publish(CALLEE, &[0xd65f_0200]); // RET x16, a virtual reserved GPR.
    fixture.publish(REMOTE, &[Fixture::branch(REMOTE, LAST, false)]);
    fixture.publish(LAST, &[SVC]);
    let mut input = fixture.input(CALLER);
    input.gpr[19] = CALLEE;
    input.gpr[16] = REMOTE;
    let expected = fixture.expected(&input, LAST + 4, ExitKind::Syscall, 4);
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(actual, expected);
    drop(fixture);
    Fixture::complete();
}
