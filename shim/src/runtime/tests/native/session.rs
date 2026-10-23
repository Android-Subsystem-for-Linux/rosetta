//! 会话戳：同一次原生入场内重复命中跳过来源比较，下一次入场重新核对。
use super::*;

const SUBS_X3: u32 = 0xf100_0463; // SUBS x3,x3,#1.
const BEQ_BRK: u32 = 0x5400_0040; // B.EQ to the BRK two words ahead.
const BRK: u32 = 0xd420_0000;

#[test]
fn repeated_hits_in_one_session_keep_the_real_owner_for_recovery() {
    if Fixture::child("session::repeated_hits_in_one_session_keep_the_real_owner_for_recovery") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    fixture.publish(CALLER + 4, &[Fixture::branch(CALLER + 4, CALLER, false)]);
    fixture.publish(CALLEE, &[SUBS_X3, BEQ_BRK, RET, BRK]);
    let mut input = fixture.input(CALLER);
    input.gpr[3] = 5;
    // Five calls, four returns and four loop jumps stay in one native entry;
    // all but the first dispatch to each target take the stamped hit path.
    let mut expected = fixture.expected(&input, CALLEE + 12, ExitKind::Call, 4);
    expected.gpr[3] = 0;
    expected.gpr[30] = CALLER + 4;
    expected.flags = (input.flags & !Frame::NZCV_MASK) | 0x6000_0000;
    let mut actual = input;
    let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
        panic!("guest BRK must fault in the stamped callee")
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!(
        actual, expected,
        "recovery must use the hit's published owner"
    );
    drop(fixture);
    Fixture::complete();
}

#[test]
fn a_target_verified_in_one_session_is_rechecked_by_the_next() {
    if Fixture::child("session::a_target_verified_in_one_session_is_rechecked_by_the_next") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    fixture.publish(CALLER + 4, &[SVC]);
    fixture.publish(CALLEE, &[0x9100_2400, RET]); // ADD x0,#9.
    let input = fixture.input(CALLER);
    let mut expected = fixture.expected(&input, CALLER + 8, ExitKind::Syscall, 4);
    expected.gpr[0] += 9;
    expected.gpr[30] = CALLER + 4;
    let mut actual = input.clone();
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Syscall)
    );
    assert_eq!(actual, expected);

    // An external write between activations: the stale stamp must not admit
    // the old callee, so the source check fails and the real Call leaves.
    fixture.words(CALLEE, &[0x9100_3400]);
    let mut expected = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    expected.gpr[30] = CALLER + 4;
    let mut actual = input;
    assert_eq!(
        fixture.execute(&caller, &mut actual),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(actual, expected);
    drop(fixture);
    Fixture::complete();
}
