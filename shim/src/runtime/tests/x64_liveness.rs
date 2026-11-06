//! 标志已死的写入省略延迟记录：后续读取者仍拿到正确标志，故障边界仍然精确。
use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 64 * 1024;

/// 条件跳转之后的下一条指令地址：三条两字节/三字节指令与六字节近跳转。
const JUMP_AT: u64 = PC + 12;
const TARGET: u64 = JUMP_AT + 0x400;

#[test]
fn a_fault_after_a_candidate_writer_restores_that_writers_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    // ADD RAX,RBX；MOV EAX,[RAX]。访存可能故障，因此前一条的完整标志必须可恢复。
    let code = fixture.code(PC, &[0x48, 0x01, 0xd8, 0x8b, 0x00]);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = 0x1_0000_0003;
    state.gpr[3] = 2;
    // 入口 ZF 置位；ADD 的结果非零，恢复后必须清掉。
    state.flags = 0x200 | 0x40;
    let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
        panic!("the load outside the window must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(state.pc, PC + 3);
    assert_eq!(state.gpr[0], 0x1_0000_0005);
    // 3+2=5：低字节两个 1 位（PF 置位），非零，无进位与符号变化。
    assert_eq!(state.flags, 0x200 | 0x4);
}

#[test]
fn an_elided_shift_leaves_the_next_shift_flags_intact() {
    for (input, taken) in [(1u64, false), (0x2000_0000, true)] {
        let mut fixture = Fixture::new(CAPACITY);
        // SHL EAX,3；SHL EAX,2；JZ far。前一条的标志被后一条完整覆盖。
        let code = fixture.code(
            PC,
            &[
                0xc1, 0xe0, 0x03, // shl eax,3
                0xc1, 0xe0, 0x02, // shl eax,2
                0x0f, 0x84, 0x00, 0x04, 0x00, 0x00, // jz PC+0x40c
            ],
        );
        let mut state = fixture.state(PC, STACK);
        state.gpr[0] = input;
        let stop = fixture.execute(&code, &mut state);
        assert_eq!(state.gpr[0], (input as u32).wrapping_shl(5) as u64);
        if taken {
            assert_eq!(stop, Stop::Boundary(ExitKind::Jump));
            assert_eq!(state.pc, TARGET);
        } else {
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        }
        assert_eq!(state.flags & 0x40, if taken { 0x40 } else { 0 });
    }
}

#[test]
fn inc_after_a_writer_keeps_the_old_carry_for_the_branch() {
    let mut fixture = Fixture::new(CAPACITY);
    // ADD RAX,RBX；INC RCX；JC far。INC 保留 CF，JC 必须看到 ADD 的进位。
    let code = fixture.code(
        PC,
        &[
            0x48, 0x01, 0xd8, // add rax,rbx
            0x48, 0xff, 0xc1, // inc rcx
            0x0f, 0x82, 0x00, 0x04, 0x00, 0x00, // jc PC+0x40f
        ],
    );
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = u64::MAX;
    state.gpr[3] = 1;
    state.flags = 0x200;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(state.pc, TARGET);
    assert_eq!(state.gpr[0], 0);
}

#[test]
fn a_dead_writer_before_a_fallthrough_exit_is_not_elided() {
    // SHL EAX,3；ADD RBX,RCX；块出口读取全部标志：最后一条必须交付其标志。
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(
        PC,
        &[
            0xc1, 0xe0, 0x03, // shl eax,3
            0x48, 0x01, 0xcb, // add rbx,rcx
        ],
    );
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = 1;
    state.gpr[3] = 5;
    state.gpr[1] = 1;
    state.flags = 0x200;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[0], 8);
    assert_eq!(state.gpr[3], 6);
    // 5+1=6：低字节只有一个 1 位，PF 置位；无低半字节进位，AF 清。
    assert_eq!(state.flags, 0x200 | 0x4);
}
