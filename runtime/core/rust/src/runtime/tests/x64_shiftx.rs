//! BMI2 无标志移位的结果、内存故障与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::{modrm, vex3_0f38},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::ShiftXKind;

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x7000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[0, 1, 0x80, 0xdead_beef, 0x8000_0000_0000_0000, u64::MAX];
const KINDS: [ShiftXKind; 4] = [
    ShiftXKind::Left,
    ShiftXKind::Right,
    ShiftXKind::Arithmetic,
    ShiftXKind::RotateRight,
];

fn encoding(kind: ShiftXKind, width: usize, memory: bool, count: u8) -> Vec<u8> {
    let rm = modrm(0, 1, memory);
    if kind == ShiftXKind::RotateRight {
        return vec![
            0xc4,
            0xe3,
            if width == 8 { 0xfb } else { 0x7b },
            0xf0,
            rm,
            count,
        ];
    }
    let low = match kind {
        ShiftXKind::Left => 0x69,
        ShiftXKind::Right => 0x6b,
        ShiftXKind::Arithmetic => 0x6a,
        ShiftXKind::RotateRight => unreachable!(),
    };
    vex3_0f38(width == 8, low, 0xf7, rm)
}

fn shiftx(kind: ShiftXKind, width: usize, source: u64, count: u64) -> u64 {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let source = source & mask;
    let count = count & if bits == 64 { 63 } else { 31 };
    match kind {
        ShiftXKind::Left => (source << count) & mask,
        ShiftXKind::Right => source >> count,
        ShiftXKind::Arithmetic => {
            let sign = 1u64 << (bits - 1);
            (((source ^ sign).wrapping_sub(sign)) as i64 >> count) as u64 & mask
        }
        ShiftXKind::RotateRight => {
            if count == 0 {
                source
            } else {
                (source >> count) | ((source << (bits as u64 - count)) & mask)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    kind: ShiftXKind,
    memory: bool,
    count: u8,
    source: u64,
}

const CASES: [Case; 5] = [
    Case {
        name: "shlx",
        kind: ShiftXKind::Left,
        memory: false,
        count: 7,
        source: 0xdead_beef,
    },
    Case {
        name: "shrx",
        kind: ShiftXKind::Right,
        memory: false,
        count: 7,
        source: 0xdead_beef,
    },
    Case {
        name: "sarx",
        kind: ShiftXKind::Arithmetic,
        memory: false,
        count: 7,
        source: 0xdead_beef,
    },
    Case {
        name: "rorx",
        kind: ShiftXKind::RotateRight,
        memory: false,
        count: 7,
        source: 0xdead_beef,
    },
    Case {
        name: "rorx-memory",
        kind: ShiftXKind::RotateRight,
        memory: true,
        count: 7,
        source: 0xdead_beef,
    },
];

fn prepare_source(fixture: &mut Fixture, case: Case, source: u64) -> BoundarySnapshot {
    let bytes = encoding(case.kind, 8, case.memory, case.count);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = if case.memory { SLOT as u64 } else { source };
    before.gpr[2] = u64::from(case.count);
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, source, 8);
    }
    fixture.write_bytes(0, &memory);
    let result = shiftx(case.kind, 8, source, u64::from(case.count));
    let mut after = before.clone();
    write_width(&mut after, 0, result, 8);
    after.materialize_flags().unwrap();
    after = finish(after, PC, bytes.len());
    BoundarySnapshot::unchanged(before, after, memory)
}

#[test]
fn register_forms_cover_counts_widths_and_preserved_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [4, 8] {
            for count in [0, 1, 3, 7, 31, 32, 63, 64, 255] {
                let bytes = encoding(kind, width, false, count);
                let code = fixture.code(PC, &bytes);
                for &source in VALUES {
                    let result = shiftx(kind, width, source, u64::from(count));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = source;
                    before.gpr[2] = u64::from(count);
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} count={count}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_the_shift_result() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [4, 8] {
            for count in [0, 1, 31, 63, 255] {
                let bytes = encoding(kind, width, true, count);
                let code = fixture.code(PC, &bytes);
                for &source in VALUES {
                    fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                    let result = shiftx(kind, width, source, u64::from(count));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = SLOT as u64;
                    before.gpr[2] = u64::from(count);
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} count={count}"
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
}

#[test]
fn every_reachable_shiftx_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.kind, 8, case.memory, case.count);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural_exit(case.name),
            |fixture| prepare_source(fixture, case, case.source),
        );
    }
    eprintln!("x64 BMI2 shift BRK captured={captured}");
}

#[test]
fn memory_source_faults_preserve_destination_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES.into_iter().filter(|case| case.memory) {
        let code = fixture.code(PC, &encoding(case.kind, 8, true, case.count));
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(SLOT, 8, page, case.name),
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
