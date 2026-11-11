//! Box64 默认 SAFEFLAGS=1 的标志规则：访存不读标志，CALL 只接收前一条写入的标志，
//! 出口前的 RSP 立即数加减不提交标志，CMP/TEST 与紧邻的唯一读取者只经 NZCV 衔接。
//! 省略的只有无人读取的记录；任意原生字被打断后续跑都与不打断执行一致。
use super::super::x64_fixture::Fixture;
use super::super::*;
use super::{CAPACITY, PC, STACK};

const ZF: u64 = 0x40;
const SF: u64 = 0x80;
const ENTRY: u64 = 0x200 | SF | ZF;

fn flags(mut state: Frame) -> u64 {
    state.materialize_flags().unwrap();
    state.flags
}

fn run(fixture: &mut Fixture, pc: u64, bytes: &[u8], state: &mut Frame) -> Stop {
    let code = fixture.code(pc, bytes);
    fixture.execute(&code, state)
}

fn every_word_resumes(bytes: &[u8], prepare: impl Fn(&mut Frame)) -> usize {
    Fixture::every_word_resumes(CAPACITY, PC, STACK, bytes, |_, state| prepare(state))
}

#[test]
fn a_compare_feeding_only_the_next_branch_survives_every_interruption() {
    let bytes = [
        0x48, 0x39, 0xd8, // cmp rax,rbx
        0x7c, 0x05, // jl PC+10
        0xb9, 0x01, 0x00, 0x00, 0x00, // mov ecx,1
        0x48, 0x01, 0xf2, // add rdx,rsi
    ];
    // 入口 RFLAGS 的 SF!=OF 与比较结果相反：从旧记录续跑分支会走错方向。
    for (rax, rbx, entry, rcx) in [(5, 3, ENTRY, 1), (3, 5, 0x200, 0)] {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = rax;
            state.gpr[3] = rbx;
            state.gpr[1] = 0;
            state.gpr[2] = 1;
            state.gpr[6] = u64::MAX;
            state.flags = entry;
        };
        every_word_resumes(&bytes, prepare);
        let mut fixture = Fixture::new(CAPACITY);
        let mut state = fixture.state(PC, STACK);
        prepare(&mut state);
        assert_eq!(
            run(&mut fixture, PC, &bytes, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[1], rcx);
        // 1+MAX：结果为零且有进位，PF 置位。
        assert_eq!(flags(state), 0x200 | ZF | 0x10 | 0x4 | 0x1);
    }
}

#[test]
fn a_test_feeding_only_the_next_cmov_survives_every_interruption() {
    let bytes = [
        0x84, 0xc0, // test al,al
        0x0f, 0x44, 0xca, // cmove ecx,edx
        0x48, 0x01, 0xfe, // add rsi,rdi
    ];
    // AL 为零才相等：RAX=0x100 只看低字节。32 位 CMOV 条件不成立时也清零高半部。
    for (rax, entry, rcx) in [(0, 0x200, 7), (0x100, 0x200, 7), (1, ENTRY, 9)] {
        let prepare = |state: &mut Frame| {
            state.gpr[0] = rax;
            state.gpr[1] = 0xffff_ffff_0000_0009;
            state.gpr[2] = 7;
            state.flags = entry;
        };
        every_word_resumes(&bytes, prepare);
        let mut fixture = Fixture::new(CAPACITY);
        let mut state = fixture.state(PC, STACK);
        prepare(&mut state);
        run(&mut fixture, PC, &bytes, &mut state);
        assert_eq!(state.gpr[1], rcx, "rax={rax:#x}");
    }
}

#[test]
fn a_dead_writer_before_a_faulting_load_reports_older_flags_and_resumes_exactly() {
    let bytes = [
        0x48, 0x01, 0xd8, // add rax,rbx
        0x8b, 0x0a, // mov ecx,[rdx]
        0x48, 0x01, 0xfe, // add rsi,rdi
    ];
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = 1;
    state.gpr[3] = 2;
    state.gpr[2] = 0x1_0000_0000;
    state.gpr[6] = 3;
    state.gpr[7] = 4;
    state.flags = ENTRY;
    let Stop::Fault(fault) = run(&mut fixture, PC, &bytes, &mut state) else {
        panic!("the load outside the window must fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!((state.pc, state.gpr[0]), (PC + 3, 3));
    // 第一条 ADD 的标志被第二条覆盖，不进入记录：故障现场仍是入口值。
    assert_eq!(flags(state.clone()), ENTRY);
    fixture.write(0x100, 0x1234_5678);
    state.gpr[2] = 0x100;
    assert_eq!(
        run(&mut fixture, state.pc, &bytes[3..], &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!((state.gpr[1], state.gpr[6]), (0x1234_5678, 7));
    assert_eq!(flags(state), 0x200);
}

/// `prefix` 之后接 CALL PC+0x100；返回 CALL 出口处物化的 RFLAGS。
fn flags_at_call(prefix: &[u8]) -> u64 {
    let mut bytes = prefix.to_vec();
    let next = PC + bytes.len() as u64 + 5;
    let displacement = (PC + 0x100).wrapping_sub(next) as u32;
    bytes.push(0xe8);
    bytes.extend_from_slice(&displacement.to_le_bytes());
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = 1;
    state.gpr[3] = 2;
    state.flags = ENTRY;
    assert_eq!(
        run(&mut fixture, PC, &bytes, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!((state.pc, state.gpr[4]), (PC + 0x100, STACK - 8));
    assert_eq!(fixture.read(STACK - 8), next);
    assert_eq!(state.gpr[0], 3);
    flags(state)
}

#[test]
fn call_receives_flags_only_from_the_instruction_right_before_it() {
    // ADD RAX,RBX；CALL：同 Box64，紧邻的写入视为传给被调用者。
    assert_eq!(flags_at_call(&[0x48, 0x01, 0xd8]), 0x200 | 0x4);
    // ADD RAX,RBX；MOV ECX,EDX；CALL：调用约定下标志已死，记录保持入口值。
    assert_eq!(flags_at_call(&[0x48, 0x01, 0xd8, 0x89, 0xd1]), ENTRY);
}

#[test]
fn stack_adjustment_before_ret_commits_no_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    fixture.write(STACK + 8, 0x7000);
    state.flags = ENTRY;
    // ADD RSP,8；RET：只有出口需要标志，RSP 的加法不提交。
    assert_eq!(
        run(
            &mut fixture,
            PC,
            &[0x48, 0x83, 0xc4, 0x08, 0xc3],
            &mut state
        ),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!((state.pc, state.gpr[4]), (0x7000, STACK + 16));
    assert_eq!(flags(state), ENTRY);
}

#[test]
fn stack_adjustment_before_a_real_reader_keeps_its_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut state = fixture.state(PC, STACK);
    state.gpr[4] = u64::MAX - 7;
    state.flags = 0x200;
    // ADD RSP,8 产生 ZF；SETZ CL 读取它。
    let bytes = [0x48, 0x83, 0xc4, 0x08, 0x0f, 0x94, 0xc1];
    assert_eq!(
        run(&mut fixture, PC, &bytes, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!((state.gpr[4], state.gpr[1] & 0xff), (0, 1));
}
