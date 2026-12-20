//! 一元整数操作的值、旧 CF、内存故障与精确恢复。
mod values;

use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::unary_group,
    finish,
    guard::{FaultCase, FaultPage, write_positions},
    write_slot, write_width,
};
use super::*;
use crate::ir::UnaryKind;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;
const KINDS: [UnaryKind; 4] = [
    UnaryKind::Not,
    UnaryKind::Neg,
    UnaryKind::Inc,
    UnaryKind::Dec,
];
const VALUES: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0x7fff,
    0x8000,
    0x7fff_ffff,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

fn encoding(kind: UnaryKind, width: usize, memory: bool) -> Vec<u8> {
    let (inc_dec, ext) = match kind {
        UnaryKind::Inc => (true, 0),
        UnaryKind::Dec => (true, 1),
        UnaryKind::Not => (false, 2),
        UnaryKind::Neg => (false, 3),
    };
    unary_group(
        inc_dec,
        false,
        width,
        ext,
        if memory { 1 } else { 3 },
        memory,
    )
}

fn unary(kind: UnaryKind, width: usize, value: u64, flags: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let value = value & mask;
    if kind == UnaryKind::Not {
        return (!value & mask, flags);
    }
    let sign = 1u64 << (bits - 1);
    let (result, carry, overflow, auxiliary) = match kind {
        UnaryKind::Neg => {
            let result = 0u64.wrapping_sub(value) & mask;
            (
                result,
                value != 0,
                value == sign,
                (value ^ result) & 16 != 0,
            )
        }
        UnaryKind::Inc => {
            let result = value.wrapping_add(1) & mask;
            (
                result,
                flags & 1 != 0,
                (!(value ^ 1) & (value ^ result) & sign) != 0,
                (value ^ 1 ^ result) & 16 != 0,
            )
        }
        UnaryKind::Dec => {
            let result = value.wrapping_sub(1) & mask;
            (
                result,
                flags & 1 != 0,
                ((value ^ 1) & (value ^ result) & sign) != 0,
                (value ^ 1 ^ result) & 16 != 0,
            )
        }
        UnaryKind::Not => unreachable!(),
    };
    let updated = (flags & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from(auxiliary) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11);
    (result, updated)
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    kind: UnaryKind,
    width: usize,
    memory: bool,
}

const CASES: [Case; 8] = [
    Case {
        name: "register-not",
        kind: UnaryKind::Not,
        width: 1,
        memory: false,
    },
    Case {
        name: "register-neg",
        kind: UnaryKind::Neg,
        width: 4,
        memory: false,
    },
    Case {
        name: "register-inc",
        kind: UnaryKind::Inc,
        width: 8,
        memory: false,
    },
    Case {
        name: "register-dec",
        kind: UnaryKind::Dec,
        width: 2,
        memory: false,
    },
    Case {
        name: "memory-not",
        kind: UnaryKind::Not,
        width: 1,
        memory: true,
    },
    Case {
        name: "memory-neg",
        kind: UnaryKind::Neg,
        width: 4,
        memory: true,
    },
    Case {
        name: "memory-inc",
        kind: UnaryKind::Inc,
        width: 8,
        memory: true,
    },
    Case {
        name: "memory-dec",
        kind: UnaryKind::Dec,
        width: 2,
        memory: true,
    },
];

fn prepare_recovery(fixture: &mut Fixture, case: Case) -> BoundarySnapshot {
    let bytes = encoding(case.kind, case.width, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = DATA;
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, DATA, case.width);
    }
    fixture.write_bytes(0, &memory);
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags) = unary(case.kind, case.width, DATA, old.flags);
    let mut after = before.clone();
    if !case.memory {
        write_width(&mut after, 3, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    let mut after_memory = memory.clone();
    if case.memory {
        write_slot(&mut after_memory, SLOT, result, case.width);
    }
    BoundarySnapshot::memory(before, finish(after, PC, bytes.len()), memory, after_memory)
}

#[test]
fn every_reachable_unary_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.kind, case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural(case.name),
            |fixture| prepare_recovery(fixture, case),
        );
    }
    eprintln!("x64 unary BRK captured={captured}");
}

mod faults {
    use super::*;

    fn retry_memory(
        fixture: &mut Fixture,
        before: &Frame,
        kind: UnaryKind,
        slot: usize,
        width: usize,
        length: usize,
    ) -> (Frame, Vec<u8>) {
        let value = DATA ^ 0xffff;
        let mut memory = fixture.bytes();
        write_slot(&mut memory, slot, value, width);
        fixture.write_bytes(0, &memory);
        let (result, flags) = unary(kind, width, value, before.flags);
        let mut after = before.clone();
        after.flags = flags;
        after.deferred = [0; 4];
        write_slot(&mut memory, slot, result, width);
        (finish(after, PC, length), memory)
    }

    #[test]
    fn memory_source_faults_preserve_old_state_and_allow_a_fresh_retry() {
        let mut fixture = Fixture::new(CAPACITY);
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width, true);
                let code = fixture.code(PC, &bytes);
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::load(SLOT, width, page, "unary-load"),
                        |fixture| {
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[1] = SLOT as u64;
                            before.flags = 0xed7;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, SLOT, DATA, width);
                            fixture.write_bytes(0, &memory);
                            (before, memory)
                        },
                        |fixture, before| {
                            retry_memory(fixture, before, kind, SLOT, width, bytes.len())
                        },
                    );
                }
            }
        }
    }

    #[test]
    fn exclusive_memory_write_faults_preserve_old_memory_and_allow_retry() {
        write_matrix(false);
    }

    #[test]
    #[ignore = "Android LSE: ./gradlew device --args='shim -- x64_unary::faults::lse --ignored'"]
    fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
        assert!(Arena::host_features().lse(), "LSE device required");
        write_matrix(true);
    }

    fn write_matrix(lse: bool) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut count = 0;
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for (slot, protected) in write_positions(width) {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::write(slot, protected, width, "unary-store"),
                        |fixture| {
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[1] = slot as u64;
                            before.flags = 0xed7;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, DATA, width);
                            fixture.write_bytes(0, &memory);
                            (before, memory)
                        },
                        |fixture, before| {
                            retry_memory(fixture, before, kind, slot, width, bytes.len())
                        },
                    );
                    count += 1;
                }
            }
        }
        eprintln!("x64 unary destination lse={lse}: {count} exact faults and retries");
    }
}
