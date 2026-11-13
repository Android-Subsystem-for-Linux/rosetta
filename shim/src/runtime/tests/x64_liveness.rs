//! 标志已死的写入省略延迟记录：后续读取者仍拿到正确标志，故障边界仍然精确。
mod memory;
mod producers;
mod rules;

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

/// `ADD RAX,RBX`（进位）后接 `bytes`，再接 `JC +0x400`：零计数的移位与旋转不改
/// 标志，JC 必须看到 ADD 的 CF。返回跳转是否发生与执行后的现场。
fn carry_survives(middle: &[u8], rcx: u64) -> (bool, Frame) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut bytes = vec![0x48, 0x01, 0xd8];
    bytes.extend_from_slice(middle);
    let jump = PC + bytes.len() as u64 + 6;
    bytes.extend_from_slice(&[0x0f, 0x82, 0x00, 0x04, 0x00, 0x00]);
    let code = fixture.code(PC, &bytes);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = u64::MAX;
    state.gpr[3] = 1;
    state.gpr[1] = rcx;
    state.gpr[2] = 0xdead_beef_1234_5678;
    state.flags = 0x200;
    let stop = fixture.execute(&code, &mut state);
    let taken = stop == Stop::Boundary(ExitKind::Jump);
    if taken {
        assert_eq!(state.pc, jump + 0x400);
    }
    (taken, state)
}

#[test]
fn a_zero_count_shift_or_rotate_keeps_the_earlier_carry() {
    for (name, middle, rcx) in [
        ("shl rdx,cl", &[0x48, 0xd3, 0xe2][..], 0x40),
        ("sar rdx,cl", &[0x48, 0xd3, 0xfa][..], 0),
        ("rol rdx,cl", &[0x48, 0xd3, 0xc2][..], 0x40),
        ("shld rdx,rax,cl", &[0x48, 0x0f, 0xa5, 0xc2][..], 0),
    ] {
        let (taken, state) = carry_survives(middle, rcx);
        assert!(taken, "{name}: JC must see ADD's carry");
        assert_eq!(state.gpr[2], 0xdead_beef_1234_5678, "{name}");
    }
}

#[test]
fn a_zero_count_on_a_32_bit_register_still_clears_the_upper_half() {
    for (name, middle) in [
        ("shl edx,0", &[0xc1, 0xe2, 0x00][..]),
        ("shl edx,cl", &[0xd3, 0xe2][..]),
        ("rol edx,cl", &[0xd3, 0xc2][..]),
        ("shrd edx,eax,cl", &[0x0f, 0xad, 0xc2][..]),
    ] {
        let (taken, state) = carry_survives(middle, 0);
        assert!(taken, "{name}: flags are unchanged");
        assert_eq!(state.gpr[2], 0x1234_5678, "{name}");
    }
}

/// `bytes` 之后接 `ADD RBX,RCX` 与块出口：前面的移位/旋转标志被完整覆盖，走省略路径。
fn dead_result(bytes: &[u8], rax: u64, rcx: u64) -> u64 {
    let mut fixture = Fixture::new(CAPACITY);
    let mut code = bytes.to_vec();
    code.extend_from_slice(&[0x48, 0x01, 0xcb]);
    let code = fixture.code(PC, &code);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = rax;
    state.gpr[1] = rcx;
    state.gpr[3] = 1;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.gpr[3], 1 + rcx);
    state.gpr[0]
}

#[test]
fn an_elided_narrow_shift_masks_the_count_to_five_bits() {
    let rax = 0xffff_ffff_ffff_ff81;
    // SHL AL,9：计数截成 5 位后是 9，8 位结果为零。
    assert_eq!(
        dead_result(&[0xc0, 0xe0, 0x09], rax, 0),
        0xffff_ffff_ffff_ff00
    );
    // SAR AX,CL（CL=17）：16 位结果全为符号位。
    assert_eq!(
        dead_result(&[0x66, 0xd3, 0xf8], 0x1111_2222_3333_8001, 17),
        0x1111_2222_3333_ffff
    );
}

#[test]
fn an_elided_rotate_only_changes_the_destination() {
    let rax = 0x8123_4567_89ab_cdef_u64;
    for (name, bytes, rcx, expected) in [
        (
            "rol rax,13",
            &[0x48, 0xc1, 0xc0, 0x0d][..],
            0,
            rax.rotate_left(13),
        ),
        (
            "ror rax,cl",
            &[0x48, 0xd3, 0xc8][..],
            70,
            rax.rotate_right(6),
        ),
        (
            "rol eax,cl",
            &[0xd3, 0xc0][..],
            33,
            u64::from((rax as u32).rotate_left(1)),
        ),
        ("rol eax,cl=0", &[0xd3, 0xc0][..], 0, rax & 0xffff_ffff),
        (
            "rol al,3",
            &[0xc0, 0xc0, 0x03][..],
            0,
            rax & !0xff | u64::from((rax as u8).rotate_left(3)),
        ),
        (
            "ror ax,cl",
            &[0x66, 0xd3, 0xc8][..],
            21,
            rax & !0xffff | u64::from((rax as u16).rotate_right(5)),
        ),
        ("rol ax,16", &[0x66, 0xc1, 0xc0, 0x10][..], 0, rax),
    ] {
        assert_eq!(dead_result(bytes, rax, rcx), expected, "{name}");
    }
}

/// 标志已死的 IMUL 只写低半积：32 位清高位，16 位保留其余位，与有无符号无关。
#[test]
fn an_elided_multiply_writes_only_the_low_product() {
    let (rax, rcx) = (0x8123_4567_89ab_cdef_u64, 0xfedc_ba98_7654_3201_u64);
    for (name, bytes, expected) in [
        (
            "imul rax,rcx",
            &[0x48, 0x0f, 0xaf, 0xc1][..],
            rax.wrapping_mul(rcx),
        ),
        (
            "imul eax,ecx",
            &[0x0f, 0xaf, 0xc1][..],
            u64::from((rax as u32).wrapping_mul(rcx as u32)),
        ),
        (
            "imul ax,cx",
            &[0x66, 0x0f, 0xaf, 0xc1][..],
            rax & !0xffff | u64::from((rax as u16).wrapping_mul(rcx as u16)),
        ),
        (
            "imul rax,rcx,-10",
            &[0x48, 0x6b, 0xc1, 0xf6][..],
            rcx.wrapping_mul(-10_i64 as u64),
        ),
        (
            "imul eax,ecx,0x12345678",
            &[0x69, 0xc1, 0x78, 0x56, 0x34, 0x12][..],
            u64::from((rcx as u32).wrapping_mul(0x1234_5678)),
        ),
        (
            "imul ax,cx,0x8001",
            &[0x66, 0x69, 0xc1, 0x01, 0x80][..],
            rax & !0xffff | u64::from((rcx as u16).wrapping_mul(0x8001)),
        ),
    ] {
        assert_eq!(dead_result(bytes, rax, rcx), expected, "{name}");
    }
    // 只有一条 MUL X0,X0,X1，没有求高半积或标志记录的乘法。
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &[0x48, 0x0f, 0xaf, 0xc1, 0x48, 0x01, 0xcb]);
    let words: Vec<u32> = code
        .artifact()
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    assert!(words.contains(&0x9b01_7c00));
    assert!(!words.iter().any(|word| word & 0xff60_0000 == 0x9b40_0000));
}

#[test]
fn a_branch_after_a_flag_clobbering_conversion_reads_the_compare() {
    // CMP EAX,EBX；CVTTSD2SI ECX,XMM0；JL +0x400。转换内部的 FCMP/CCMP 改写 NZCV，
    // JL 仍须读到 CMP 的结果（1 < 2 成立）。精确路径与原生路径都要覆盖。
    let bytes = [
        0x39, 0xd8, // cmp eax,ebx
        0xf2, 0x0f, 0x2c, 0xc8, // cvttsd2si ecx,xmm0
        0x0f, 0x8c, 0x00, 0x04, 0x00, 0x00, // jl
    ];
    for precise in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let code = if precise {
            fixture.precise_round_code(PC, &bytes)
        } else {
            fixture.code(PC, &bytes)
        };
        let mut state = fixture.state(PC, STACK);
        state.gpr[0] = 1;
        state.gpr[3] = 2;
        state.q[0][..8].copy_from_slice(&1.5f64.to_bits().to_le_bytes());
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Jump),
            "precise={precise}"
        );
        assert_eq!(state.pc, PC + bytes.len() as u64 + 0x400);
        assert_eq!(state.gpr[1], 1);
    }
}
