//! XADD/CMPXCHG 的寄存器与原子内存操作。
mod aliases;
mod bit_test;
mod bit_test_faults;
mod bit_test_read;
mod cmpxchg16b;
mod cmpxchg8b;
mod concurrency;
mod locked_binary;
mod locked_carry;
mod locked_unary;
mod model;
mod values;
mod xchg;

use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot, TrapConfig},
    condition,
    encode::{legacy, legacy_imm, modrm, unary_group},
    guard::{FaultCase, FaultPage, Guard, write_positions},
    write_slot, write_width,
};
use super::*;
use model::{cmpxchg, xadd};

const PC: u64 = 0x8000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: u64 = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;
const ATOMIC_OLD: u64 = 0x8000_0000_dead_beef;
const ATOMIC_SOURCE: u64 = 0x1234_5678_9abc_def0;

fn finish(state: Frame, length: usize) -> Frame {
    super::x64_fixture::finish(state, PC, length)
}

fn encoding(xadd_op: bool, width: usize, memory: bool, locked: bool) -> Vec<u8> {
    let opcode = match (xadd_op, width == 1) {
        (true, true) => 0xc0,
        (true, false) => 0xc1,
        (false, true) => 0xb0,
        (false, false) => 0xb1,
    };
    legacy(locked, width, &[0x0f, opcode], modrm(2, 3, memory))
}

fn atomic_input(fixture: &Fixture, xadd_op: bool, slot: usize, delta: u64) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if xadd_op {
        DATA
    } else {
        ATOMIC_OLD.wrapping_add(delta)
    };
    before.gpr[2] = ATOMIC_SOURCE;
    before.gpr[3] = slot as u64;
    before.flags = 0xed7;
    before
}

fn atomic_expected(
    before: &Frame,
    xadd_op: bool,
    width: usize,
    old: u64,
    length: usize,
) -> (Frame, u64, bool) {
    let source = before.gpr[2];
    let expected = before.gpr[0];
    let matches = if width == 8 {
        expected == old
    } else {
        expected & ((1u64 << (width * 8)) - 1) == old & ((1u64 << (width * 8)) - 1)
    };
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let (result, flags) = if xadd_op {
        let (result, flags, _) = xadd(old, source, width, materialized.flags);
        (result, flags)
    } else {
        cmpxchg(expected, old, source, width, materialized.flags)
    };
    let mut after = before.clone();
    if xadd_op {
        write_width(&mut after, 2, old, width);
    } else if !matches {
        write_width(&mut after, 0, old, width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result, matches)
}

fn retry_atomic_fault(
    fixture: &mut Fixture,
    before: &Frame,
    xadd_op: bool,
    slot: usize,
    width: usize,
    length: usize,
) -> (Frame, Vec<u8>) {
    let retry = ATOMIC_OLD ^ 0xffff;
    let mut memory = fixture.bytes();
    write_slot(&mut memory, slot, retry, width);
    fixture.write_bytes(0, &memory);
    let (after, result, matches) = atomic_expected(before, xadd_op, width, retry, length);
    if xadd_op || matches {
        write_slot(&mut memory, slot, result, width);
    }
    (after, memory)
}

#[test]
fn every_reachable_atomic_word_restores_exactly_one_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for memory in [false, true] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, 4, memory, memory);
                    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let label = format!("lse={lse} xadd={xadd_op} memory={memory} delta={delta}");
                    captured += fixture.every_word_matches_boundary(
                        &artifact,
                        BoundaryOptions::architectural(&label),
                        |fixture| {
                            fixture.write(SLOT, ATOMIC_OLD);
                            let mut before = atomic_input(fixture, xadd_op, SLOT as usize, delta);
                            if !memory {
                                before.gpr[3] = ATOMIC_OLD;
                            }
                            before.deferred = DEFERRED_SUB;
                            let (mut after, result, matches) =
                                atomic_expected(&before, xadd_op, 4, ATOMIC_OLD, bytes.len());
                            if !memory && (xadd_op || matches) {
                                write_width(&mut after, 3, result, 4);
                            }
                            let original_memory = fixture.bytes();
                            let mut committed_memory = original_memory.clone();
                            if memory && (xadd_op || matches) {
                                write_slot(&mut committed_memory, SLOT as usize, result, 4);
                            }
                            BoundarySnapshot::memory(
                                before,
                                after,
                                original_memory,
                                committed_memory,
                            )
                        },
                    );
                }
            }
        }
    }
    eprintln!("x64 XADD/CMPXCHG BRK captured={captured}");
}

#[test]
fn memory_load_faults_preserve_all_inputs_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [1, 2, 4, 8] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, width, true, true);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::load(slot, width, page, "atomic-load"),
                            |fixture| {
                                let before = atomic_input(fixture, xadd_op, slot, delta);
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, slot, ATOMIC_OLD, width);
                                fixture.write_bytes(0, &memory);
                                (before, memory)
                            },
                            |fixture, before| {
                                retry_atomic_fault(
                                    fixture,
                                    before,
                                    xadd_op,
                                    slot,
                                    width,
                                    bytes.len(),
                                )
                            },
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn readonly_and_cross_page_writes_fault_even_when_cmpxchg_fails() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [1, 2, 4, 8] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, width, true, true);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for (slot, protected) in write_positions(width) {
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::write(slot, protected, width, "atomic-store"),
                            |fixture| {
                                let before = atomic_input(fixture, xadd_op, slot, delta);
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, slot, ATOMIC_OLD, width);
                                fixture.write_bytes(0, &memory);
                                (before, memory)
                            },
                            |fixture, before| {
                                retry_atomic_fault(
                                    fixture,
                                    before,
                                    xadd_op,
                                    slot,
                                    width,
                                    bytes.len(),
                                )
                            },
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 XADD/CMPXCHG exact write faults and retries: {count}");
}
