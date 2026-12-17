//! 带目的的 ADD/SUB/AND/OR/XOR 与紧邻的唯一读取者只经 NZCV 衔接：结果直接写目的，
//! 不写延迟记录。消费者提交前被打断时由结果重建完整 RFLAGS；任意原生字被打断后
//! 续跑都与不打断执行一致。
use super::super::x64_fixture::{Fixture, boundary::TrapConfig};
use super::super::*;
use super::{CAPACITY, PC, STACK};

const ARITHMETIC: u64 = 0x8d5;

fn every_word_resumes(bytes: &[u8], prepare: impl Fn(&mut Frame)) {
    Fixture::every_word_resumes(CAPACITY, PC, STACK, bytes, |_, state| prepare(state));
}

/// 在每个原生字注入 BRK，收集停在 `consumer` 时恢复出的 x86 算术标志。
fn flags_before(bytes: &[u8], consumer: u64, prepare: impl Fn(&mut Frame)) -> Vec<u64> {
    let artifact = Fixture::artifact(PC, bytes, Fixture::x64_target(false));
    let mut fixture = Fixture::new(CAPACITY);
    let mut flags = Vec::new();
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("liveness-flags"),
        |fixture| {
            let mut state = fixture.state(PC, STACK);
            prepare(&mut state);
            (state, ())
        },
        |_, _, mut state, ()| {
            if state.pc == consumer {
                state.materialize_flags().unwrap();
                flags.push(state.flags & ARITHMETIC);
            }
        },
        |_, _, _, ()| {},
    );
    flags
}

fn run(bytes: &[u8], prepare: impl Fn(&mut Frame)) -> (Stop, Frame) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    prepare(&mut state);
    let code = fixture.code(PC, bytes);
    (fixture.execute(&code, &mut state), state)
}

#[test]
fn a_subtraction_feeding_only_the_next_branch_rebuilds_its_flags_when_interrupted() {
    let bytes = [
        0x48, 0x29, 0xd8, // sub rax,rbx
        0x7c, 0x05, // jl PC+10
        0xb9, 0x01, 0x00, 0x00, 0x00, // mov ecx,1
        0x48, 0x01, 0xf2, // add rdx,rsi
    ];
    // 5-3：全零；3-5：CF、AF、SF。入口 RFLAGS 与之相反，从旧记录续跑会走错方向。
    for (rax, rbx, entry, rcx, expected) in
        [(5u64, 3u64, 0x200 | 0x80, 1, 0), (3, 5, 0x200, 0, 0x91)]
    {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = rax;
            state.gpr[3] = rbx;
            state.gpr[1] = 0;
            state.gpr[2] = 1;
            state.gpr[6] = 2;
            state.flags = entry;
        };
        let interrupted = flags_before(&bytes, PC + 3, prepare);
        assert!(!interrupted.is_empty());
        assert!(
            interrupted.iter().all(|&flags| flags == expected),
            "{interrupted:x?}"
        );
        every_word_resumes(&bytes, prepare);
        let (stop, state) = run(&bytes, prepare);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!((state.gpr[0], state.gpr[1]), (rax.wrapping_sub(rbx), rcx));
    }
}

#[test]
fn a_counter_decremented_by_a_negative_immediate_loops_exactly() {
    let bytes = [
        0x83, 0xc1, 0xff, // add ecx,-1
        0x75, 0xfb, // jne PC
        0x48, 0x01, 0xf2, // add rdx,rsi
    ];
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
    // ADD ECX,-1 发射为 SUBS W1,W1,#1。
    let subs = 0x7100_0421_u32.to_le_bytes();
    assert!(artifact.code().as_chunks::<4>().0.contains(&subs));
    let prepare = |state: &mut Frame| {
        state.gpr[1] = 0xffff_ffff_0000_0003;
        state.gpr[2] = 7;
        state.gpr[6] = 5;
    };
    // 断点只在第一次迭代命中：3+0xffffffff=2，CF 与 AF。
    let interrupted = flags_before(&bytes, PC + 3, prepare);
    assert!(!interrupted.is_empty());
    assert!(
        interrupted.iter().all(|&flags| flags == 0x11),
        "{interrupted:x?}"
    );
    every_word_resumes(&bytes, prepare);
    let (stop, state) = run(&bytes, prepare);
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!((state.gpr[1], state.gpr[2]), (0, 12));
}

#[test]
fn logical_producers_feed_branches_and_conditional_moves() {
    let and = [
        0x25, 0x00, 0xff, 0x00, 0x00, // and eax,0xff00
        0x74, 0x05, // jz PC+12
        0xb9, 0x01, 0x00, 0x00, 0x00, // mov ecx,1
        0x48, 0x01, 0xf2, // add rdx,rsi
    ];
    let xor = [
        0x31, 0xd8, // xor eax,ebx
        0x0f, 0x45, 0xca, // cmovne ecx,edx
        0x48, 0x01, 0xfe, // add rsi,rdi
    ];
    for (bytes, rax, rcx) in [
        (&and[..], 0x12_3456, 1),
        (&and[..], 0x12_00ff, 0),
        (&xor[..], 0x77, 9),
        (&xor[..], 0x55, 0),
    ] {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = rax;
            state.gpr[1] = 0;
            state.gpr[2] = 9;
            state.gpr[3] = 0x55;
            state.flags = 0x200 | 0x40 | 0x1;
        };
        let consumer = PC + if bytes.len() == and.len() { 5 } else { 2 };
        let result = if bytes.len() == and.len() {
            rax & 0xff00
        } else {
            rax ^ 0x55
        };
        // CF/OF/AF 清零，ZF/SF/PF 只看结果。
        let expected = (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
            | (u64::from(result == 0) << 6)
            | (u64::from(result & 0x8000_0000 != 0) << 7);
        let interrupted = flags_before(bytes, consumer, prepare);
        assert!(!interrupted.is_empty());
        assert!(
            interrupted.iter().all(|&flags| flags == expected),
            "{interrupted:x?}"
        );
        every_word_resumes(bytes, prepare);
        let (stop, state) = run(bytes, prepare);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!((state.gpr[0], state.gpr[1]), (result, rcx), "rax={rax:#x}");
    }
}

#[test]
fn dec_inc_test_zero_and_multi_consumer_fusion_execute_and_resume_exactly() {
    // dec eax; jne loop; add rdx, rsi
    let dec_loop = [0xff, 0xc8, 0x75, 0xfc, 0x48, 0x01, 0xf2];
    let prepare = |state: &mut Frame| {
        state.gpr[0] = 4;
        state.gpr[2] = 10;
        state.gpr[6] = 5;
        state.flags = 0x200 | 0x1;
    };
    every_word_resumes(&dec_loop, prepare);
    let (stop, state) = run(&dec_loop, prepare);
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!((state.gpr[0], state.gpr[2]), (0, 15));

    // test eax, eax; mov ebx, ecx; je +2; xor edx, edx; add rsi, rdi
    let test_cbz = [
        0x85, 0xc0, 0x89, 0xcb, 0x74, 0x02, 0x31, 0xd2, 0x48, 0x01, 0xfe,
    ];
    for (rax, expected_rdx) in [(0u64, 7u64), (3, 0)] {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = rax;
            state.gpr[1] = 0x55;
            state.gpr[2] = 7;
        };
        every_word_resumes(&test_cbz, prepare);
        let (stop, state) = run(&test_cbz, prepare);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!((state.gpr[3], state.gpr[2]), (0x55, expected_rdx));
    }

    // 多消费者 cmp eax, ebx; jl L_less; je L_eq; mov ecx, 3; jmp end; L_less: mov ecx, 1; jmp end;
    // L_eq: mov ecx, 2; end: xor esi, esi
    let three_way = [
        0x39, 0xd8, // 0: cmp eax, ebx
        0x7c, 0x09, // 2: jl +9 -> 13
        0x74, 0x0e, // 4: je +14 -> 20
        0xb9, 0x03, 0x00, 0x00, 0x00, // 6: mov ecx, 3
        0xeb, 0x0c, // 11: jmp +12 -> 25
        0xb9, 0x01, 0x00, 0x00, 0x00, // 13: mov ecx, 1
        0xeb, 0x05, // 18: jmp +5 -> 25
        0xb9, 0x02, 0x00, 0x00, 0x00, // 20: mov ecx, 2
        0x31, 0xf6, // 25: xor esi, esi
    ];
    for (eax, ebx, expected) in [(1u64, 5u64, 1u64), (5, 5, 2), (9, 5, 3)] {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = eax;
            state.gpr[3] = ebx;
        };
        every_word_resumes(&three_way, prepare);
        let (stop, state) = run(&three_way, prepare);
        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!(state.gpr[1], expected);
    }
}

#[test]
fn ucomis_fusion_matches_all_eight_branches_across_ordered_and_nan_inputs() {
    let cases = [
        (1.0_f64, 2.0_f64, "lt"),
        (2.0, 2.0, "eq"),
        (-0.0, 0.0, "eq"),
        (3.0, 2.0, "gt"),
        (f64::NAN, 1.0, "un"),
        (1.0, f64::from_bits(0x7ff0_0000_0000_0001), "un"),
    ];
    type BranchPredicate = fn(&str) -> bool;
    let branches: [(u8, BranchPredicate); 8] = [
        (0x72, |r| matches!(r, "lt" | "un")),        // jb
        (0x73, |r| matches!(r, "eq" | "gt")),        // jae
        (0x76, |r| matches!(r, "lt" | "eq" | "un")), // jbe
        (0x77, |r| r == "gt"),                       // ja
        (0x7a, |r| r == "un"),                       // jp
        (0x7b, |r| r != "un"),                       // jnp
        (0x74, |r| matches!(r, "eq" | "un")),        // je
        (0x75, |r| matches!(r, "lt" | "gt")),        // jne
    ];
    for (opcode, expected_taken) in branches {
        let bytes = [
            0x66, 0x0f, 0x2e, 0xc1, // ucomisd xmm0, xmm1
            opcode, 0x05, // jcc +5 -> xor eax, eax
            0xb9, 0x01, 0x00, 0x00, 0x00, // mov ecx, 1
            0x31, 0xc0, // xor eax, eax
        ];
        for (left, right, relation) in cases {
            let prepare = |state: &mut Frame| {
                state.q[0][..8].copy_from_slice(&left.to_bits().to_le_bytes());
                state.q[1][..8].copy_from_slice(&right.to_bits().to_le_bytes());
                state.gpr[1] = 0;
            };
            every_word_resumes(&bytes, prepare);
            let (stop, state) = run(&bytes, prepare);
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
            let expected_ecx = u64::from(!expected_taken(relation));
            assert_eq!(
                state.gpr[1], expected_ecx,
                "opcode={opcode:#x} relation={relation}"
            );
        }
    }
}
