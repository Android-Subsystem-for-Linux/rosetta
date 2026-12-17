//! 位计数的零输入、目的提交、标志与内存故障。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::{modrm, width_prefix},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::BitCountKind;

const PC: u64 = 0x6000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x7000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    3,
    0x80,
    0x8000,
    0x1_0000,
    0xdead_beef,
    0x8000_0000_0000_0000,
    u64::MAX,
];
const KINDS: [BitCountKind; 5] = [
    BitCountKind::Popcount,
    BitCountKind::LeadingZero,
    BitCountKind::TrailingZero,
    BitCountKind::ScanForward,
    BitCountKind::ScanBackward,
];

fn encoding(kind: BitCountKind, width: usize, memory: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(6);
    let f3 = matches!(
        kind,
        BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero
    );
    if width == 2 {
        bytes.push(0x66);
    }
    if f3 {
        bytes.push(0xf3);
    }
    if width == 8 {
        bytes.extend_from_slice(width_prefix(8));
    }
    let opcode = match kind {
        BitCountKind::Popcount => 0xb8,
        BitCountKind::LeadingZero | BitCountKind::ScanBackward => 0xbd,
        BitCountKind::TrailingZero | BitCountKind::ScanForward => 0xbc,
    };
    bytes.extend([0x0f, opcode, modrm(0, if memory { 1 } else { 3 }, memory)]);
    bytes
}

fn bit_count(kind: BitCountKind, width: usize, source: u64, flags: u64) -> (u64, u64, bool) {
    let bits = width * 8;
    let source = if bits == 64 {
        source
    } else {
        source & ((1u64 << bits) - 1)
    };
    let (result, write) = match kind {
        BitCountKind::Popcount => (u64::from(source.count_ones()), true),
        BitCountKind::LeadingZero => (
            if source == 0 {
                bits as u64
            } else {
                u64::from(source.leading_zeros() - (64 - bits as u32))
            },
            true,
        ),
        BitCountKind::TrailingZero => (
            if source == 0 {
                bits as u64
            } else {
                u64::from(source.trailing_zeros())
            },
            true,
        ),
        BitCountKind::ScanForward => (
            if source == 0 {
                bits as u64
            } else {
                u64::from(source.trailing_zeros())
            },
            source != 0,
        ),
        BitCountKind::ScanBackward => (
            if source == 0 {
                0
            } else {
                u64::from(63 - source.leading_zeros())
            },
            source != 0,
        ),
    };
    let zero = match kind {
        BitCountKind::LeadingZero | BitCountKind::TrailingZero => result == 0,
        _ => source == 0,
    };
    let carry =
        matches!(kind, BitCountKind::LeadingZero | BitCountKind::TrailingZero) && source == 0;
    let (sign, parity) = if kind == BitCountKind::Popcount {
        (false, false)
    } else {
        (
            result & (1u64 << (bits - 1)) != 0,
            (result as u8).count_ones().is_multiple_of(2),
        )
    };
    let mut flags = flags & !0x8d5;
    flags |= u64::from(carry)
        | (u64::from(parity) << 2)
        | (u64::from(zero) << 6)
        | (u64::from(sign) << 7);
    (result, flags, write)
}

#[derive(Clone, Copy)]
struct Case {
    kind: BitCountKind,
    width: usize,
    memory: bool,
    source: u64,
}

const CASES: [Case; 7] = [
    Case {
        kind: BitCountKind::Popcount,
        width: 8,
        memory: false,
        source: 0xdead_beef,
    },
    Case {
        kind: BitCountKind::LeadingZero,
        width: 8,
        memory: false,
        source: 0x8000,
    },
    Case {
        kind: BitCountKind::TrailingZero,
        width: 8,
        memory: false,
        source: 0x8000,
    },
    Case {
        kind: BitCountKind::ScanForward,
        width: 8,
        memory: false,
        source: 0x8000,
    },
    Case {
        kind: BitCountKind::ScanBackward,
        width: 8,
        memory: false,
        source: 0x8000,
    },
    Case {
        kind: BitCountKind::ScanForward,
        width: 4,
        memory: false,
        source: 0,
    },
    Case {
        kind: BitCountKind::Popcount,
        width: 8,
        memory: true,
        source: 0xdead_beef,
    },
];

fn prepare_source(fixture: &mut Fixture, case: Case, source: u64) -> BoundarySnapshot {
    let bytes = encoding(case.kind, case.width, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = SLOT as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = if case.memory { DATA } else { source };
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, source, case.width);
    }
    fixture.write_bytes(0, &memory);
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags, write) = bit_count(case.kind, case.width, source, old.flags);
    let mut after = before.clone();
    if write {
        write_width(&mut after, 0, result, case.width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, PC, bytes.len());
    BoundarySnapshot::unchanged(before, after, memory)
}

#[test]
fn register_sources_cover_zero_bit_positions_and_destination_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                let (result, flags, write) = bit_count(kind, width, source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[3] = source;
                before.flags = 0xed7;
                let mut after = before.clone();
                if write {
                    write_width(&mut after, 0, result, width);
                }
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(state, after, "{kind:?} width={width} source={source:#x}");
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_any_destination_write() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let (result, flags, write) = bit_count(kind, width, source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                if write {
                    write_width(&mut after, 0, result, width);
                }
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(state, after);
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_condition_uses_the_bit_count_specific_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in KINDS {
        for width in [2, 4, 8] {
            for condition_code in 0..16 {
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for &source in VALUES {
                    let (result, flags, write) = bit_count(kind, width, source, 0xed7);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[2] = DATA;
                    before.gpr[3] = source;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    if write {
                        write_width(&mut after, 0, result, width);
                    }
                    write_width(
                        &mut after,
                        2,
                        u64::from(condition(flags, condition_code)),
                        1,
                    );
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} condition={condition_code}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} condition={condition_code}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 bit count conditions: {count} full Frame cases");
}

#[test]
fn every_reachable_bit_count_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.kind, case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        let label = format!("{:?}", case.kind);
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural_exit(&label),
            |fixture| prepare_source(fixture, case, case.source),
        );
    }
    eprintln!("x64 bit count BRK captured={captured}");
}

#[test]
fn memory_source_faults_preserve_destination_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES.into_iter().filter(|case| case.memory) {
        let code = fixture.code(PC, &encoding(case.kind, case.width, true));
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(SLOT, case.width, page, "bitcount-load"),
                |fixture| {
                    let snapshot = prepare_source(fixture, case, case.source);
                    (snapshot.before, snapshot.before_memory.unwrap())
                },
                |fixture, _| {
                    let snapshot = prepare_source(fixture, case, case.source ^ 0xffff);
                    (snapshot.after, snapshot.before_memory.unwrap())
                },
            );
        }
    }
}
