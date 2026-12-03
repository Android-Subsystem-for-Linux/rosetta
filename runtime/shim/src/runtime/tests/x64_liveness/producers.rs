//! 带目的的 ADD/SUB/AND/OR/XOR 与紧邻的唯一读取者只经 NZCV 衔接：结果直接写目的，
//! 不写延迟记录。消费者提交前被打断时由结果重建完整 RFLAGS；任意原生字被打断后
//! 续跑都与不打断执行一致。
use super::super::x64_fixture::Fixture;
use super::super::*;
use super::{CAPACITY, PC, STACK};

const ARITHMETIC: u64 = 0x8d5;

fn every_word_resumes(bytes: &[u8], prepare: impl Fn(&mut Frame)) {
    Fixture::every_word_resumes(CAPACITY, PC, STACK, bytes, |_, state| prepare(state));
}

/// 在每个原生字注入 BRK，收集停在 `consumer` 时恢复出的 x86 算术标志。
fn flags_before(bytes: &[u8], consumer: u64, prepare: impl Fn(&mut Frame)) -> Vec<u64> {
    let artifact = Fixture::artifact(PC, bytes, Fixture::x64_target(false));
    let mut flags = Vec::new();
    for offset in (0..artifact.code().len()).step_by(4) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut state = fixture.state(PC, STACK);
        prepare(&mut state);
        let code = fixture.publish(artifact.with_trap(offset));
        if let Stop::Fault(fault) = fixture.execute(&code, &mut state)
            && fault.signal() == libc::SIGTRAP
            && state.pc == consumer
        {
            state.materialize_flags().unwrap();
            flags.push(state.flags & ARITHMETIC);
        }
    }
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
