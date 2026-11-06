//! 多指令 x64 片段的逐字恢复：前面的指令已改写寄存器与延迟标志时，
//! 每个原生字都必须恢复到某条 guest 指令边界，边界状态取自前缀片段的实际执行。
mod cases;

use super::x64_fixture::Fixture;
use super::*;
use cases::{CASES, Case};

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x6000;
const DESTINATION: u64 = 0x6100;

/// 前缀把每个被测寄存器加上增量寄存器，最后一条 ADD R11,R12 留下 CF/PF/AF/ZF 均置位的记录。
fn prefix(case: &Case) -> Vec<Vec<u8>> {
    let mut instructions: Vec<_> = case
        .touch
        .iter()
        .map(|&(register, delta)| {
            vec![
                0x48 | (delta >> 3) << 2 | register >> 3,
                0x01,
                0xc0 | (delta & 7) << 3 | (register & 7),
            ]
        })
        .collect();
    instructions.push(vec![0x4d, 0x01, 0xe3]);
    instructions
}

fn initial(fixture: &mut Fixture, case: &Case) -> (Frame, Vec<u8>) {
    let mut state = fixture.state(PC, STACK);
    state.gpr[..16].copy_from_slice(&[
        0x8000_0000_dead_beef,
        7,
        0,
        DATA,
        STACK,
        0x7f00,
        DATA - 8,
        DESTINATION - 8,
        0x1111_2222_3333_4444,
        8,
        0x0102_0304_0506_0708,
        u64::MAX,
        1,
        0x5555,
        0x6666,
        0x7777,
    ]);
    state.deferred = [0; 4];
    for &(register, value) in case.setup {
        state.gpr[usize::from(register)] = value;
    }
    let mut memory = vec![0; CAPACITY];
    for (index, byte) in memory[DATA as usize..DATA as usize + 32]
        .iter_mut()
        .enumerate()
    {
        *byte = 0x80 ^ (index as u8).wrapping_mul(0x1d);
    }
    memory[DATA as usize..DATA as usize + 8].copy_from_slice(&case.data.to_le_bytes());
    fixture.write_bytes(0, &memory);
    (state, memory)
}

/// 只保留架构状态：物化 RFLAGS，忽略出口描述和每个夹具不同的窗口基址。
fn architectural(mut state: Frame) -> Frame {
    state.materialize_flags().unwrap();
    state.exit = 0;
    state.window_base = 0;
    state
}

/// REP 已完成若干次迭代、在下一次之前被打断：从本指令前的边界只执行这些次数，
/// 再还原剩余计数与 PC。每个线程只能登记一个执行者，因此复用调用方的夹具。
fn iteration(
    fixture: &mut Fixture,
    case: &Case,
    before: &(Frame, Vec<u8>),
    remaining: u64,
) -> (Frame, Vec<u8>) {
    fixture.write_bytes(0, &before.1);
    let mut state = before.0.clone();
    state.window_base = fixture.memory.base();
    state.gpr[1] -= remaining;
    let code = fixture.code(state.pc, case.bytes);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{} remaining={remaining}",
        case.name
    );
    state.gpr[1] = remaining;
    state.pc = before.0.pc;
    (architectural(state), fixture.bytes())
}

/// 依次执行前 k 条指令组成的片段，得到每个指令边界的寄存器与内存。
fn boundaries(case: &Case, instructions: &[Vec<u8>]) -> Vec<(Frame, Vec<u8>)> {
    let mut fixture = Fixture::new(CAPACITY);
    let mut result = Vec::new();
    for count in 0..=instructions.len() {
        let (mut state, _) = initial(&mut fixture, case);
        if count > 0 {
            let bytes = instructions[..count].concat();
            let code = fixture.code(PC, &bytes);
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{} prefix={count}",
                case.name
            );
        }
        result.push((architectural(state), fixture.bytes()));
    }
    result
}

fn resume(
    fixture: &mut Fixture,
    bytes: &[u8],
    mut state: Frame,
    memory: &[u8],
    expected: &(Frame, Vec<u8>),
) -> Result<(), String> {
    fixture.write_bytes(0, memory);
    state.window_base = fixture.memory.base();
    let offset = (state.pc - PC) as usize;
    if offset < bytes.len() {
        let code = fixture.code(state.pc, &bytes[offset..]);
        let stop = fixture.execute(&code, &mut state);
        if stop != Stop::Boundary(ExitKind::Fallthrough) {
            return Err(format!("resume pc={:#x}: {stop:?}", state.pc));
        }
    }
    if architectural(state) != expected.0 || fixture.bytes() != expected.1 {
        return Err("resumed state or memory differs from uninterrupted execution".into());
    }
    Ok(())
}

fn check_boundary(
    fixture: &mut Fixture,
    case: &Case,
    boundaries: &[(Frame, Vec<u8>)],
    state: Frame,
    memory: &[u8],
) -> Result<Frame, String> {
    let Some(index) = boundaries
        .iter()
        .position(|(boundary, _)| boundary.pc == state.pc)
    else {
        return Err(format!("pc={:#x} is not a boundary", state.pc));
    };
    let partial;
    let (expected, expected_memory) = if case.repeat
        && index + 2 == boundaries.len()
        && state.gpr[1] != boundaries[index].0.gpr[1]
    {
        partial = iteration(fixture, case, &boundaries[index], state.gpr[1]);
        (&partial.0, &partial.1)
    } else {
        (&boundaries[index].0, &boundaries[index].1)
    };
    let recovered = architectural(state);
    // 被后续完整写入覆盖的标志不进入延迟记录，边界恢复的 RFLAGS 因此可能是本边界
    // 或更早边界上出现过的值；它不会在恢复点之后被读取。其余现场仍然精确。
    if recovered != *expected {
        let mut without_flags = recovered.clone();
        without_flags.flags = 0;
        let mut expected_without_flags = expected.clone();
        expected_without_flags.flags = 0;
        if without_flags != expected_without_flags {
            return Err(format!("recovered {recovered:x?}, boundary {expected:x?}"));
        }
        if !boundaries[..=index]
            .iter()
            .any(|(boundary, _)| boundary.flags == recovered.flags)
        {
            return Err(format!(
                "recovered RFLAGS {:#x} at pc={:#x} matches no boundary value",
                recovered.flags, expected.pc
            ));
        }
    }
    if memory != expected_memory {
        return Err(format!("memory differs at pc={:#x}", expected.pc));
    }
    Ok(recovered)
}

/// 返回第一个不在边界上的原生字；同一用例的后续字不再重复报告。
fn first_mismatch(
    case: &Case,
    lse: bool,
    bytes: &[u8],
    boundaries: &[(Frame, Vec<u8>)],
) -> Result<Vec<usize>, String> {
    let artifact = Fixture::artifact(PC, bytes, Fixture::x64_target(lse));
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = Vec::new();
    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
        if index != 0 && index % 16 == 0 {
            drop(fixture);
            fixture = Fixture::new(CAPACITY);
        }
        let (mut state, _) = initial(&mut fixture, case);
        let code = fixture.publish(artifact.with_trap(offset));
        let context = format!("{} lse={lse} offset={offset}", case.name);
        match fixture.execute(&code, &mut state) {
            Stop::Fault(fault) if fault.signal() == libc::SIGTRAP => {
                let recovered_memory = fixture.bytes();
                let recovered =
                    check_boundary(&mut fixture, case, boundaries, state, &recovered_memory)
                        .map_err(|error| format!("{context}: {error}"))?;
                if case.repeat {
                    resume(
                        &mut fixture,
                        bytes,
                        recovered,
                        &recovered_memory,
                        boundaries.last().unwrap(),
                    )
                    .map_err(|error| format!("{context}: {error}"))?;
                }
                captured.push(offset);
            }
            Stop::Boundary(ExitKind::Fallthrough) => {}
            other => return Err(format!("{context}: {other:?}")),
        }
    }
    Ok(captured)
}

fn every_word_recovers_an_instruction_boundary(lse: bool) {
    let mut captured = 0;
    let mut failures = Vec::new();
    for case in CASES {
        let mut instructions = prefix(case);
        instructions.push(case.bytes.to_vec());
        let boundaries = boundaries(case, &instructions);
        match first_mismatch(case, lse, &instructions.concat(), &boundaries) {
            Ok(offsets) => captured += offsets.len(),
            Err(failure) => failures.push(failure),
        }
    }
    eprintln!(
        "x64 sequence lse={lse} BRK captured={captured} failures={}",
        failures.len()
    );
    for failure in &failures {
        eprintln!("{failure}");
    }
    assert!(failures.is_empty() && captured > 0);
}

#[test]
fn exclusive_words_after_a_flag_and_register_writing_prefix_recover_a_boundary() {
    every_word_recovers_an_instruction_boundary(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_sequence::lse --ignored"]
fn lse_words_after_a_flag_and_register_writing_prefix_recover_a_boundary() {
    every_word_recovers_an_instruction_boundary(true);
}
