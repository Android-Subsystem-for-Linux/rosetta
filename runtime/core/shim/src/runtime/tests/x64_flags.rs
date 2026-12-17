//! Jcc 的期望直接取自 Intel SDM 条件定义与手算算术向量，覆盖真实入口及合流。
pub(in crate::runtime::tests) mod cases;
mod records;
mod rotate;

use super::*;
use cases::{CONDITIONS, Condition, DEFERRED};

const OPAQUE: u64 = 0xa000_0202;

fn assert_architecture(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr[..16], expected.gpr[..16]);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.deferred, [0; 4]);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!(actual.q, expected.q);
    assert_eq!(actual.fpcr, expected.fpcr);
    assert_eq!(actual.fpsr, expected.fpsr);
}

impl Condition {
    fn bytes(self, prefix: &[u8]) -> Vec<u8> {
        let mut bytes = prefix.to_vec();
        bytes.extend([self.opcode, 0x10]);
        bytes
    }

    fn expected(self, before: &Frame, prefix: usize, flags: u64) -> (Frame, ExitKind) {
        let taken = (self.predicate)(flags);
        let mut expected = before.clone();
        expected.flags = flags;
        expected.deferred = [0; 4];
        expected.pc = 0x1000 + prefix as u64 + if taken { 0x12 } else { 2 };
        let exit = if taken {
            ExitKind::Jump
        } else {
            ExitKind::Fallthrough
        };
        (expected, exit)
    }

    fn execute(self, code: &Executable, before: &Frame, prefix: usize, flags: u64) {
        let (expected, exit) = self.expected(before, prefix, flags);
        let mut actual = before.clone();
        // SAFETY: these finite Jcc programs do not access guest memory.
        let stop = unsafe { run(code, &mut actual, 0) }.unwrap();
        assert_eq!(stop, exit, "{} flags={flags:#x}", self.name);
        assert_architecture(&actual, &expected);
    }
}

#[test]
fn all_conditions_accept_all_materialized_flag_combinations_at_entry() {
    for condition in CONDITIONS {
        let code = executable(Isa::X64, &condition.bytes(&[]));
        for combination in 0u64..32 {
            let mut state = frame(Isa::X64);
            state.flags = OPAQUE | cases::status(combination);
            condition.execute(&code, &state, 0, state.flags);
        }
    }
}

#[test]
fn all_conditions_observe_incoming_deferred_operands_without_host_nzcv() {
    for condition in CONDITIONS {
        let code = executable(Isa::X64, &condition.bytes(&[]));
        for case in DEFERRED {
            for noisy in [false, true] {
                let mut state = frame(Isa::X64);
                state.flags = OPAQUE | 0x8d5;
                state.deferred = case.record;
                let bits = 8 << (case.record[3] >> 3);
                if noisy && bits < 64 {
                    for value in &mut state.deferred[..3] {
                        *value |= u64::MAX << bits;
                    }
                }
                condition.execute(&code, &state, 0, OPAQUE | case.flags);
            }
        }
    }
}

#[test]
fn flags_from_real_arithmetic_survive_a_merge_and_a_cold_boundary() {
    for case in DEFERRED {
        for condition in CONDITIONS {
            let mut state = frame(Isa::X64);
            state.flags = OPAQUE | 0x8d5;
            state.gpr[0] = case.record[0];
            state.gpr[3] = case.record[1];
            for merge in [false, true] {
                let prefix = case.prefix(merge);
                let code = executable(Isa::X64, &condition.bytes(&prefix));
                let mut expected = state.clone();
                let bits = 8 << (case.record[3] >> 3);
                expected.gpr[0] = if bits < 32 {
                    (state.gpr[0] & (u64::MAX << bits)) | case.record[2]
                } else {
                    case.record[2]
                };
                let (expected, exit) =
                    condition.expected(&expected, prefix.len(), OPAQUE | case.flags);
                let mut actual = state.clone();
                // SAFETY: arithmetic, direct branch and Jcc do not access guest memory.
                assert_eq!(
                    unsafe { run(&code, &mut actual, 0) }.unwrap(),
                    exit,
                    "{} {} merge={merge}",
                    case.name,
                    condition.name
                );
                assert_architecture(&actual, &expected);
            }
            let arithmetic = executable(Isa::X64, &case.prefix(false));
            // SAFETY: this finite arithmetic fragment does not access guest memory.
            assert_eq!(
                unsafe { run(&arithmetic, &mut state, 0) }.unwrap(),
                ExitKind::Fallthrough
            );
            assert_eq!(state.flags, OPAQUE | case.flags, "{}", case.name);
            let branch = executable(Isa::X64, &condition.bytes(&[]));
            condition.execute(&branch, &state, 0, state.flags);
        }
    }
}

#[test]
fn merged_conditions_accept_different_arithmetic_predecessors() {
    for condition in CONDITIONS {
        // JZ selects SUB; the other predecessor performs ADD and jumps to the same Jcc.
        let bytes = condition.bytes(&[0x74, 4, 0x01, 0xd8, 0xeb, 2, 0x29, 0xd8]);
        let code = executable(Isa::X64, &bytes);
        for subtract in [false, true] {
            let mut state = frame(Isa::X64);
            state.flags = OPAQUE | if subtract { 0x40 } else { 0 };
            state.gpr[0] = 0;
            state.gpr[3] = 1;
            let mut expected = state.clone();
            expected.gpr[0] = if subtract { u64::from(u32::MAX) } else { 1 };
            let flags = OPAQUE | if subtract { 0x95 } else { 0 };
            let (expected, exit) = condition.expected(&expected, 8, flags);
            // SAFETY: The finite diamond executes only register arithmetic and direct branches.
            assert_eq!(unsafe { run(&code, &mut state, 0) }.unwrap(), exit);
            assert_architecture(&state, &expected);
        }
    }
}

#[test]
fn every_reachable_condition_word_preserves_architecture_and_deferred_flags() {
    let mut arena = Arena::new(4 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut captured = 0;
    let mut unreached = 0;
    for condition in CONDITIONS {
        let artifact = Compiler::compile(
            Source::new(Isa::X64, 0x1000, condition.bytes(&[])).unwrap(),
            target(),
        )
        .unwrap();
        for offset in (0..artifact.code().len()).step_by(4) {
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = arena.publish(&trapped).unwrap();
            for record in [None].into_iter().chain(DEFERRED.into_iter().map(Some)) {
                for status in [0, 0x8d5] {
                    let mut before = frame(Isa::X64);
                    before.pc = 0x1000;
                    before.flags = OPAQUE | status;
                    let flags = if let Some(case) = record {
                        before.deferred = case.record;
                        OPAQUE | case.flags
                    } else {
                        before.flags
                    };
                    let (mut expected, exit) = condition.expected(&before, 0, flags);
                    let mut actual = before.clone();
                    // SAFETY: only this finite fragment's code contains BRK; no guest memory access.
                    match unsafe { thread.run(&code, &mut actual, 0) }.unwrap() {
                        Stop::Fault(fault) => {
                            assert_eq!(fault.signal(), libc::SIGTRAP);
                            assert!(
                                actual.pc == before.pc || actual.pc == expected.pc,
                                "{} offset={offset:#x} pc={:#x}",
                                condition.name,
                                actual.pc
                            );
                            expected.pc = actual.pc;
                            assert_architecture(&actual, &expected);
                            captured += 1;
                        }
                        Stop::Boundary(kind) => {
                            assert_eq!(kind, exit);
                            assert_architecture(&actual, &expected);
                            unreached += 1;
                        }
                        other => panic!("{} offset={offset:#x}: {other:?}", condition.name),
                    }
                }
            }
        }
    }
    assert!(captured > 1000);
    eprintln!("x64 Jcc BRK captured={captured}; unreachable_not_passed={unreached}");
}
