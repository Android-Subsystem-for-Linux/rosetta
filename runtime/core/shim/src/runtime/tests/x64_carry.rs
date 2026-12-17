//! ADC/SBB 的进位算术、旧标志、条件和精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::{legacy, legacy_imm, modrm},
    finish,
    guard::{FaultCase, FaultPage, write_positions},
    write_slot, write_width,
};
use super::*;
use crate::ir::CarryBinaryKind;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0x8000,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

fn immediate_encoding(
    kind: CarryBinaryKind,
    width: usize,
    memory: bool,
    immediate: u32,
) -> Vec<u8> {
    let ext = match kind {
        CarryBinaryKind::Add => 2,
        CarryBinaryKind::Subtract => 3,
    };
    let opcode = if width == 1 { 0x80 } else { 0x81 };
    let length = if width == 1 {
        1
    } else if width == 2 {
        2
    } else {
        4
    };
    legacy_imm(
        false,
        width,
        &[opcode],
        modrm(ext, 3, memory),
        &immediate.to_le_bytes()[..length],
    )
}

fn source_encoding(kind: CarryBinaryKind, width: usize, memory: bool) -> Vec<u8> {
    let opcode = match (kind, memory, width == 1) {
        (CarryBinaryKind::Add, false, true) => 0x10,
        (CarryBinaryKind::Add, false, false) => 0x11,
        (CarryBinaryKind::Add, true, true) => 0x12,
        (CarryBinaryKind::Add, true, false) => 0x13,
        (CarryBinaryKind::Subtract, false, true) => 0x18,
        (CarryBinaryKind::Subtract, false, false) => 0x19,
        (CarryBinaryKind::Subtract, true, true) => 0x1a,
        (CarryBinaryKind::Subtract, true, false) => 0x1b,
    };
    legacy(false, width, &[opcode], modrm(0, 3, memory))
}

fn carry(kind: CarryBinaryKind, width: usize, left: u64, right: u64, flags: u64) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b, old_carry) = (left & mask, right & mask, flags & 1);
    let (result, carry_out, overflow) = match kind {
        CarryBinaryKind::Add => {
            let full = u128::from(a) + u128::from(b) + u128::from(old_carry);
            let result = full as u64 & mask;
            (
                result,
                full > u128::from(mask),
                (!(a ^ b) & (a ^ result) & sign) != 0,
            )
        }
        CarryBinaryKind::Subtract => {
            let result = a.wrapping_sub(b).wrapping_sub(old_carry) & mask;
            (
                result,
                u128::from(a) < u128::from(b) + u128::from(old_carry),
                ((a ^ b) & (a ^ result) & sign) != 0,
            )
        }
    };
    let flags = (flags & !0x8d5)
        | u64::from(carry_out)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11);
    let result = if width < 4 {
        (left & !mask) | result
    } else if width == 4 {
        result as u32 as u64
    } else {
        result
    };
    (result, flags)
}

#[test]
fn immediate_register_forms_cover_width_values_and_both_carry_inputs() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for right in [0, 1, 0x7f, 0x80, 0xffff_ffff] {
                let bytes = immediate_encoding(kind, width, false, right);
                let code = fixture.code(PC, &bytes);
                for &left in VALUES {
                    for old_carry in [0, 1] {
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[3] = left;
                        before.flags = 0xed6 | old_carry;
                        let operand = if width == 8 {
                            (right as i32 as i64) as u64
                        } else {
                            u64::from(right)
                        };
                        let (result, flags) = carry(kind, width, left, operand, before.flags);
                        let mut after = before.clone();
                        after.gpr[3] = result;
                        after.flags = flags;
                        after.deferred = [0; 4];
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} left={left:#x} right={right:#x} cf={old_carry}"
                        );
                        assert_eq!(
                            state,
                            finish(after, PC, bytes.len()),
                            "{kind:?} width={width} left={left:#x} right={right:#x} cf={old_carry}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn register_and_memory_sources_capture_old_operands() {
    let mut fixture = Fixture::new(CAPACITY);
    const SOURCE_SLOT: u64 = 0x5000;
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for memory in [false, true] {
                let bytes = source_encoding(kind, width, memory);
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let (left, right) = (0x8000_0000_0000_007f, 1u64);
                    fixture.write_bytes(SOURCE_SLOT as usize, &right.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = if memory { left } else { right };
                    before.gpr[3] = if memory { SOURCE_SLOT } else { left };
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, left, right, before.flags);
                    let mut after = before.clone();
                    after.gpr[if memory { 0 } else { 3 }] = result;
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "{kind:?} width={width} memory={memory} cf={old_carry}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_condition_observes_the_carry_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for condition_code in 0u8..16 {
                let mut bytes = immediate_encoding(kind, width, false, 1);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = 0x8000_0000_0000_007f;
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, before.gpr[3], 1, before.flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    write_width(
                        &mut after,
                        2,
                        u64::from(condition(flags, condition_code)),
                        1,
                    );
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        (state.gpr[3], state.gpr[2], state.flags),
                        (after.gpr[3], after.gpr[2], after.flags),
                        "{kind:?} width={width} cf={old_carry} condition={condition_code}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn carry_capture_works_from_older_deferred_families() {
    let mut fixture = Fixture::new(CAPACITY);
    let records = [
        DEFERRED_SUB,
        [
            0x80,
            1,
            0,
            crate::ir::ShiftKind::Left.flag_tag(crate::ir::Width::Byte),
        ],
        [
            1,
            0,
            0,
            crate::ir::MultiplyKind::Unsigned.flag_tag(crate::ir::Width::Byte),
        ],
        [
            0,
            0,
            0,
            crate::ir::BitCountKind::Popcount.flag_tag(crate::ir::Width::Word),
        ],
    ];
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for record in records {
            let bytes = immediate_encoding(kind, 4, false, 1);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = 0x8000_0001;
            before.flags = 0x202;
            before.deferred = record;
            let mut old = before.clone();
            old.materialize_flags().unwrap();
            let (result, flags) = carry(kind, 4, before.gpr[3], 1, old.flags);
            let mut after = before.clone();
            after.gpr[3] = result;
            after.flags = flags;
            after.deferred = [0; 4];
            let after = finish(after, PC, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(
                (state.gpr[3], state.flags),
                (after.gpr[3], after.flags),
                "{kind:?} record={record:#x?}"
            );
            assert_eq!(state, after);
        }
    }
}

#[test]
fn consecutive_carry_operations_use_the_previous_record_carry() {
    let mut fixture = Fixture::new(CAPACITY);
    for first in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for second in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
            for width in [1, 2, 4, 8] {
                let mut bytes = immediate_encoding(first, width, false, 1);
                bytes.extend(immediate_encoding(second, width, false, 1));
                let code = fixture.code(PC, &bytes);
                for old_carry in [0, 1] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = 0x8000_0000_0000_007f;
                    before.flags = 0xed6 | old_carry;
                    let (middle, middle_flags) =
                        carry(first, width, before.gpr[3], 1, before.flags);
                    let (result, flags) = carry(second, width, middle, 1, middle_flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        (state.gpr[3], state.flags),
                        (after.gpr[3], after.flags),
                        "first={first:?} second={second:?} width={width} cf={old_carry}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn memory_destinations_read_and_write_the_actual_width() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            let bytes = immediate_encoding(kind, width, true, 1);
            let code = fixture.code(PC, &bytes);
            for &left in VALUES {
                for old_carry in [0, 1] {
                    fixture.write_bytes(SLOT, &left.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, left, 1, before.flags);
                    let mut after = before.clone();
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let mut expected_memory = fixture.bytes();
                    write_slot(&mut expected_memory, SLOT, result, width);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "{kind:?} width={width} left={left:#x} cf={old_carry}"
                    );
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

#[test]
fn every_reachable_carry_word_restores_old_or_new_deferred_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for memory in [false, true] {
            let bytes = immediate_encoding(kind, 4, memory, 1);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            let label = format!("{kind:?} memory={memory}");
            captured += fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::architectural(&label),
                |fixture| {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = if memory { SLOT as u64 } else { DATA };
                    before.flags = 0xed7;
                    before.deferred = DEFERRED_SUB;
                    let mut old = before.clone();
                    old.materialize_flags().unwrap();
                    let (result, flags) = carry(kind, 4, DATA, 1, old.flags);
                    let mut after = before.clone();
                    if memory {
                        fixture.write_bytes(SLOT, &DATA.to_le_bytes()[..4]);
                    } else {
                        after.gpr[3] = result;
                    }
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let before_memory = fixture.bytes();
                    let mut after_memory = before_memory.clone();
                    if memory {
                        write_slot(&mut after_memory, SLOT, result, 4);
                    }
                    BoundarySnapshot::memory(
                        before,
                        finish(after, PC, bytes.len()),
                        before_memory,
                        after_memory,
                    )
                },
            );
        }
    }
    eprintln!("x64 ADC/SBB BRK captured={captured}");
}

mod faults {
    use super::*;

    fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
        before.flags = flags;
        before.deferred = [0; 4];
        finish(before, PC, length)
    }

    #[test]
    fn source_and_destination_load_faults_preserve_old_state_and_allow_retry() {
        let mut fixture = Fixture::new(CAPACITY);
        for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
            for width in [1, 2, 4, 8] {
                for destination_memory in [false, true] {
                    let bytes = if destination_memory {
                        immediate_encoding(kind, width, true, 1)
                    } else {
                        source_encoding(kind, width, true)
                    };
                    let code = fixture.code(PC, &bytes);
                    for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::load(SLOT, width, page, "carry-load"),
                            |fixture| {
                                let mut before = fixture.state(PC, STACK);
                                before.gpr[3] = SLOT as u64;
                                if !destination_memory {
                                    before.gpr[0] = DATA;
                                }
                                before.flags = 0xed7;
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, SLOT, DATA, width);
                                fixture.write_bytes(0, &memory);
                                (before, memory)
                            },
                            |fixture, before| {
                                let retry = DATA ^ 0xffff;
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, SLOT, retry, width);
                                fixture.write_bytes(0, &memory);
                                let (left, right) = if destination_memory {
                                    (retry, 1)
                                } else {
                                    (DATA, retry)
                                };
                                let (result, flags) = carry(kind, width, left, right, before.flags);
                                let mut after = expected(before.clone(), flags, bytes.len());
                                if destination_memory {
                                    write_slot(&mut memory, SLOT, result, width);
                                } else {
                                    after.gpr[0] = result;
                                }
                                (after, memory)
                            },
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn exclusive_memory_write_faults_preserve_old_memory_and_allow_retry() {
        write_matrix(false);
    }

    #[test]
    #[ignore = "Android LSE: ./gradlew device --args='shim -- x64_carry::faults::lse --ignored'"]
    fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
        assert!(Arena::host_features().lse(), "LSE device required");
        write_matrix(true);
    }

    fn write_matrix(lse: bool) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut count = 0;
        for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
            for width in [1, 2, 4, 8] {
                let bytes = immediate_encoding(kind, width, true, 1);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for (slot, protected) in write_positions(width) {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::write(slot, protected, width, "carry-store"),
                        |fixture| {
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[3] = slot as u64;
                            before.flags = 0xed7;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, DATA, width);
                            fixture.write_bytes(0, &memory);
                            (before, memory)
                        },
                        |fixture, before| {
                            let retry = DATA ^ 0xffff;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, retry, width);
                            fixture.write_bytes(0, &memory);
                            let (result, flags) = carry(kind, width, retry, 1, before.flags);
                            write_slot(&mut memory, slot, result, width);
                            (expected(before.clone(), flags, bytes.len()), memory)
                        },
                    );
                    count += 1;
                }
            }
        }
        eprintln!("x64 ADC/SBB memory destination lse={lse}: {count} exact faults and retries");
    }
}
