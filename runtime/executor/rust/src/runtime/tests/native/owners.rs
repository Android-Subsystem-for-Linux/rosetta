//! 跳转表衔接不记录当前产物：信号处理按宿主 PC 找回真正执行的产物。
use super::*;

const SUBS_X3: u32 = 0xf100_0463; // SUBS x3,x3,#1.
const BEQ_BRK: u32 = 0x5400_0040; // B.EQ to the BRK two words ahead.
const BRK: u32 = 0xd420_0000;

#[test]
fn repeated_table_hits_recover_with_the_owner_found_by_pc() {
    if Fixture::child("owners::repeated_table_hits_recover_with_the_owner_found_by_pc") {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, true)]);
    fixture.publish(CALLER + 4, &[Fixture::branch(CALLER + 4, CALLER, false)]);
    fixture.publish(CALLEE, &[SUBS_X3, BEQ_BRK, RET, BRK]);
    let mut input = fixture.input(CALLER);
    input.gpr[3] = 5;
    // Five calls, four returns and four loop jumps stay in one native entry.
    // 查表衔接不写出口类型；Frame.exit 保持输入值。
    let mut expected = fixture.expected(&input, CALLEE + 12, ExitKind::Call, 4);
    expected.exit = input.exit;
    expected.gpr[3] = 0;
    expected.gpr[30] = CALLER + 4;
    expected.flags = (input.flags & !Frame::NZCV_MASK) | 0x6000_0000;
    let mut actual = input;
    let Stop::Fault(fault) = fixture.execute(&caller, &mut actual) else {
        panic!("guest BRK must fault in the callee")
    };
    assert_eq!(fault.signal(), libc::SIGTRAP);
    assert_eq!(
        actual, expected,
        "recovery must use the artifact containing the faulting PC"
    );
    drop(fixture);
    Fixture::complete();
}
