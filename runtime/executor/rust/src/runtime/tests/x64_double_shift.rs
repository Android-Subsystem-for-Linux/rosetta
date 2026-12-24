//! SHLD/SHRD 的双源移位、标志、条件和精确恢复。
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
use crate::ir::DoubleShiftKind;

const PC: u64 = 0x6000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x8000,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

fn encoding(kind: DoubleShiftKind, width: usize, memory: bool, count: Option<u8>) -> Vec<u8> {
    let opcode = match (kind, count.is_some()) {
        (DoubleShiftKind::Left, true) => 0xa4,
        (DoubleShiftKind::Left, false) => 0xa5,
        (DoubleShiftKind::Right, true) => 0xac,
        (DoubleShiftKind::Right, false) => 0xad,
    };
    let rm = modrm(0, 3, memory);
    if let Some(count) = count {
        legacy_imm(false, width, &[0x0f, opcode], rm, &[count])
    } else {
        legacy(false, width, &[0x0f, opcode], rm)
    }
}

fn double_shift(
    kind: DoubleShiftKind,
    width: usize,
    left: u64,
    source: u64,
    count: u64,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let raw = (count & if bits == 64 { 63 } else { 31 }) as u32;
    if raw == 0 {
        return (if bits == 32 { left & 0xffff_ffff } else { left }, flags);
    }
    let count = raw.min(bits);
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let original = left;
    let (left, source) = (left & mask, source & mask);
    let result = if count == bits {
        source
    } else {
        match kind {
            DoubleShiftKind::Left => ((left << count) | (source >> (bits - count))) & mask,
            DoubleShiftKind::Right => ((left >> count) | (source << (bits - count))) & mask,
        }
    };
    let carry = match kind {
        DoubleShiftKind::Left => (left >> (bits - count)) & 1,
        DoubleShiftKind::Right => (left >> (count - 1)) & 1,
    };
    let sign = 1u64 << (bits - 1);
    let overflow = u64::from(count == 1 && (left ^ result) & sign != 0);
    let flags = (flags & !0x8d5)
        | carry
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (overflow << 11);
    let result = if width < 4 {
        (original & !mask) | result
    } else if width == 4 {
        result as u32 as u64
    } else {
        result
    };
    (result, flags)
}

#[test]
fn register_double_shifts_cover_width_counts_and_source_bits() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false, None);
            let code = fixture.code(PC, &bytes);
            for &left in VALUES {
                for count in [0, 1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 255] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = left;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) =
                        double_shift(kind, width, left, before.gpr[0], count, before.flags);
                    let mut after = before.clone();
                    after.gpr[3] = result;
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                    assert_eq!(
                        state,
                        finish(after, PC, bytes.len()),
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                }
            }
        }
    }
}

#[test]
fn immediate_forms_and_count_size_use_the_real_source() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            for count in [1, width as u8 * 8, width as u8 * 8 + 1] {
                let bytes = encoding(kind, width, false, Some(count));
                let code = fixture.code(PC, &bytes);
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = 0x8000_0000_0000_0001;
                before.gpr[0] = 0x8000_0000_0000_0001;
                before.flags = 0xed7;
                let (result, flags) = double_shift(
                    kind,
                    width,
                    before.gpr[3],
                    before.gpr[0],
                    u64::from(count),
                    before.flags,
                );
                let mut after = before.clone();
                after.gpr[3] = result;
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
                    "{kind:?} width={width} count={count}"
                );
            }
        }
    }
}

#[test]
fn every_condition_observes_the_double_shift_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            for condition_code in 0u8..16 {
                let mut bytes = encoding(kind, width, false, None);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for count in [1, 2, 16, 31, 63] {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = DATA;
                    before.gpr[3] = 0x8000_0000_0000_0001;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) = double_shift(
                        kind,
                        width,
                        before.gpr[3],
                        before.gpr[0],
                        count,
                        before.flags,
                    );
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
                        "{kind:?} width={width} count={count} condition={condition_code}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn zero_count_preserves_an_incoming_deferred_record() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false, None);
            let code = fixture.code(PC, &bytes);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = DATA;
            before.gpr[1] = 0;
            before.flags = 0x202;
            before.deferred = DEFERRED_SUB;
            let mut after = before.clone();
            after.materialize_flags().unwrap();
            if width == 4 {
                after.gpr[3] &= 0xffff_ffff;
            }
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, finish(after, PC, bytes.len()));
        }
    }
}

#[test]
fn memory_destinations_cover_counts_and_real_writes() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true, None);
            let code = fixture.code(PC, &bytes);
            for &left in VALUES {
                for count in [0, 1, 2, 15, 16, 17, 31, 32, 33, 63, 64, 255] {
                    fixture.write_bytes(SLOT, &left.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) =
                        double_shift(kind, width, left, before.gpr[0], count, before.flags);
                    let mut after = before.clone();
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let mut expected_memory = fixture.bytes();
                    write_slot(&mut expected_memory, SLOT, result, width);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                    assert_eq!(state, finish(after, PC, bytes.len()));
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

#[test]
fn zero_count_memory_reads_preserve_old_record_without_write() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true, None);
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT, &DATA.to_le_bytes()[..width]);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = SLOT as u64;
            before.gpr[1] = 0;
            before.flags = 0x202;
            before.deferred = DEFERRED_SUB;
            let mut after = before.clone();
            after.materialize_flags().unwrap();
            let original = fixture.bytes();
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, finish(after, PC, bytes.len()));
            assert_eq!(fixture.bytes(), original);
        }
    }
}

#[test]
fn every_reachable_double_shift_word_restores_old_or_new_deferred_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for memory in [false, true] {
            let bytes = encoding(kind, 4, memory, Some(1));
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            let label = format!("{kind:?} memory={memory}");
            captured += fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::architectural(&label),
                |fixture| {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = if memory { SLOT as u64 } else { DATA };
                    before.gpr[0] = 0xdead_beef;
                    before.flags = 0xed7;
                    before.deferred = DEFERRED_SUB;
                    let mut old = before.clone();
                    old.materialize_flags().unwrap();
                    let (result, flags) = double_shift(kind, 4, DATA, before.gpr[0], 1, old.flags);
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
    eprintln!("x64 SHLD/SHRD BRK captured={captured}");
}

mod faults {
    use super::*;

    fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
        before.flags = flags;
        before.deferred = [0; 4];
        finish(before, PC, length)
    }

    #[test]
    fn memory_load_faults_include_zero_count_and_allow_retry() {
        let mut fixture = Fixture::new(CAPACITY);
        for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
            for width in [2, 4, 8] {
                for count in [0, 1] {
                    let bytes = encoding(kind, width, true, Some(count));
                    let code = fixture.code(PC, &bytes);
                    for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::load(SLOT, width, page, "double-shift-load"),
                            |fixture| {
                                let mut before = fixture.state(PC, STACK);
                                before.gpr[3] = SLOT as u64;
                                before.gpr[0] = 0xdead_beef;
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
                                let (result, flags) = double_shift(
                                    kind,
                                    width,
                                    retry,
                                    before.gpr[0],
                                    u64::from(count),
                                    before.flags,
                                );
                                write_slot(&mut memory, SLOT, result, width);
                                (expected(before.clone(), flags, bytes.len()), memory)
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
    #[ignore = "Android LSE: ./gradlew device --args='shim -- x64_double_shift::faults::lse --ignored'"]
    fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
        assert!(Arena::host_features().lse(), "LSE device required");
        write_matrix(true);
    }

    fn write_matrix(lse: bool) {
        let mut fixture = Fixture::new(CAPACITY);
        let mut count = 0;
        for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, true, Some(1));
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for (slot, protected) in write_positions(width) {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::write(slot, protected, width, "double-shift-store"),
                        |fixture| {
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[3] = slot as u64;
                            before.gpr[0] = 0xdead_beef;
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
                            let (result, flags) =
                                double_shift(kind, width, retry, before.gpr[0], 1, before.flags);
                            write_slot(&mut memory, slot, result, width);
                            (expected(before.clone(), flags, bytes.len()), memory)
                        },
                    );
                    count += 1;
                }
            }
        }
        eprintln!("x64 SHLD/SHRD memory destination lse={lse}: {count} exact faults and retries");
    }
}

#[test]
fn double_shift_followed_by_rotate_keeps_af_cleared() {
    let mut fixture = Fixture::new(CAPACITY);
    // shld rbx, rax, 1 (48 0f a4 c3 01); rol rdx, 1 (48 d1 c2)
    // 选择 left=0x10、source=0、count=1：left^count^result 的 bit4 == 1，若 rotate 错用算术 AF 公式会误置 AF=1。
    let bytes = [0x48, 0x0f, 0xa4, 0xc3, 0x01, 0x48, 0xd1, 0xc2];
    let code = fixture.code(PC, &bytes);
    let mut before = fixture.state(PC, STACK);
    before.gpr[3] = 0x10;
    before.gpr[0] = 0;
    before.gpr[2] = 0x55;
    before.flags = 0x212; // 初始 AF=1，SHLD 必须将其清零且后续 ROL 保留 AF=0。
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual.gpr[3], 0x20);
    assert_eq!(actual.gpr[2], 0xaa);
    assert_eq!(
        actual.flags & 0x10,
        0,
        "SHLD followed by ROL must keep AF=0"
    );
}
