//! BMI 的 VEX 操作数、零输入、独立标志与内存故障。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::{modrm, vex3_0f38},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::BmiKind;

const PC: u64 = 0x6800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x7000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    3,
    0x8000_0000,
    0xdead_beef,
    0x8000_0000_0000_0000,
    u64::MAX,
];
const KINDS: [BmiKind; 6] = [
    BmiKind::Andn,
    BmiKind::Blsi,
    BmiKind::BlsMask,
    BmiKind::BlsReset,
    BmiKind::Bextr,
    BmiKind::Bzhi,
];

fn encoding(kind: BmiKind, width: usize, memory: bool) -> Vec<u8> {
    match kind {
        BmiKind::Andn => return vex3_0f38(width == 8, 0x70, 0xf2, modrm(0, 3, memory)),
        BmiKind::Bextr => return vex3_0f38(width == 8, 0x70, 0xf7, modrm(0, 3, memory)),
        BmiKind::Bzhi => return vex3_0f38(width == 8, 0x70, 0xf5, modrm(0, 3, memory)),
        _ => {}
    }
    let ext = match kind {
        BmiKind::BlsReset => 1,
        BmiKind::BlsMask => 2,
        BmiKind::Blsi => 3,
        BmiKind::Andn | BmiKind::Bextr | BmiKind::Bzhi => unreachable!(),
    };
    vex3_0f38(width == 8, 0x78, 0xf3, modrm(ext, 1, memory))
}

fn bmi(kind: BmiKind, width: usize, first: u64, source: u64, flags: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let (first, source) = (first & mask, source & mask);
    let result = match kind {
        BmiKind::Andn => !first & source,
        BmiKind::Blsi => source.isolate_lowest_one(),
        BmiKind::BlsMask => source ^ source.wrapping_sub(1),
        BmiKind::BlsReset => source & source.wrapping_sub(1),
        BmiKind::Bextr => {
            let start = (first & 0xff) as usize;
            let len = ((first >> 8) & 0xff) as usize;
            if start >= bits || len == 0 {
                0
            } else {
                let shifted = source >> start;
                if len >= 64 {
                    shifted
                } else {
                    shifted & ((1u64 << len) - 1)
                }
            }
        }
        BmiKind::Bzhi => {
            let index = (first & 0xff) as usize;
            if index >= bits {
                source
            } else if index == 0 {
                0
            } else {
                source & ((1u64 << index) - 1)
            }
        }
    } & mask;
    let carry = match kind {
        BmiKind::Andn | BmiKind::Bextr => false,
        BmiKind::Blsi => source != 0,
        BmiKind::BlsMask | BmiKind::BlsReset => source == 0,
        BmiKind::Bzhi => (first & 0xff) as usize >= bits,
    };
    let mut flags = flags & !0x8d5;
    flags |= u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & (1u64 << (bits - 1)) != 0) << 7);
    (result, flags)
}

fn assign(before: &mut Frame, kind: BmiKind, first: u64, source: u64, memory: bool) {
    match (kind, memory) {
        (BmiKind::Andn | BmiKind::Bextr | BmiKind::Bzhi, true) => {
            before.gpr[1] = first;
            before.gpr[3] = SLOT as u64;
        }
        (BmiKind::Andn | BmiKind::Bextr | BmiKind::Bzhi, false) => {
            before.gpr[1] = first;
            before.gpr[3] = source;
        }
        (_, true) => before.gpr[1] = SLOT as u64,
        (_, false) => before.gpr[1] = source,
    }
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    kind: BmiKind,
    memory: bool,
    first: u64,
    source: u64,
}

const CASES: [Case; 8] = [
    Case {
        name: "andn",
        kind: BmiKind::Andn,
        memory: false,
        first: 0xaaaa_5555,
        source: 0xdead_beef,
    },
    Case {
        name: "bextr",
        kind: BmiKind::Bextr,
        memory: false,
        first: 0x0c04,
        source: 0xdead_beef_1234_5678,
    },
    Case {
        name: "bzhi",
        kind: BmiKind::Bzhi,
        memory: false,
        first: 19,
        source: 0xdead_beef_1234_5678,
    },
    Case {
        name: "blsi",
        kind: BmiKind::Blsi,
        memory: false,
        first: 0,
        source: 0xdead_beef,
    },
    Case {
        name: "bls-mask",
        kind: BmiKind::BlsMask,
        memory: false,
        first: 0,
        source: 0xdead_beef,
    },
    Case {
        name: "bls-reset",
        kind: BmiKind::BlsReset,
        memory: false,
        first: 0,
        source: 0xdead_beef,
    },
    Case {
        name: "bls-reset-zero",
        kind: BmiKind::BlsReset,
        memory: false,
        first: 0,
        source: 0,
    },
    Case {
        name: "andn-memory",
        kind: BmiKind::Andn,
        memory: true,
        first: 0xaaaa_5555,
        source: 0xdead_beef,
    },
];

fn prepare_source(fixture: &mut Fixture, case: Case, source: u64) -> BoundarySnapshot {
    let bytes = encoding(case.kind, 8, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[2] = DATA;
    assign(&mut before, case.kind, case.first, source, case.memory);
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, source, 8);
    }
    fixture.write_bytes(0, &memory);
    let mut old = before.clone();
    old.materialize_flags().unwrap();
    let (result, flags) = bmi(case.kind, 8, case.first, source, old.flags);
    let mut after = before.clone();
    write_width(&mut after, 0, result, 8);
    after.flags = flags;
    after.deferred = [0; 4];
    after = finish(after, PC, bytes.len());
    BoundarySnapshot::unchanged(before, after, memory)
}

#[test]
fn register_forms_cover_all_results_and_carry_rules() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for first in [0, 0x0000, 0x0804, 0x201f, 0x4000, 0xff20, 0x0100, u64::MAX] {
                for &source in VALUES {
                    let (result, flags) = bmi(kind, width, first, source, 0xed7);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    assign(&mut before, kind, first, source, false);
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} first={first:#x} source={source:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} first={first:#x} source={source:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_sources_supply_the_actual_second_operand() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in KINDS {
        for width in [4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let first = match kind {
                    BmiKind::Andn => 0xaaaa_5555,
                    BmiKind::Bextr => 0x1008,
                    BmiKind::Bzhi => 24,
                    _ => 0,
                };
                let (result, flags) = bmi(kind, width, first, source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                assign(&mut before, kind, first, source, true);
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 0, result, width);
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} first={first:#x} source={source:#x}"
                );
                assert_eq!(
                    state, after,
                    "{kind:?} width={width} first={first:#x} source={source:#x}"
                );
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_condition_uses_the_bmi_specific_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in KINDS {
        for width in [4, 8] {
            for condition_code in 0..16 {
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for first in [0, 0x0000, 0x0804, 0x201f, 0x4000, 0xff20, 0x0100, u64::MAX] {
                    for &source in VALUES {
                        let (result, flags) = bmi(kind, width, first, source, 0xed7);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = DATA;
                        assign(&mut before, kind, first, source, false);
                        before.gpr[2] = DATA;
                        before.flags = 0xed7;
                        let mut after = before.clone();
                        write_width(&mut after, 0, result, width);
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
                            "{kind:?} width={width} first={first:#x} source={source:#x} condition={condition_code}"
                        );
                        assert_eq!(
                            state, after,
                            "{kind:?} width={width} first={first:#x} source={source:#x}"
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 BMI conditions: {count} full Frame cases");
}

#[test]
fn every_reachable_bmi_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.kind, 8, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural_exit(case.name),
            |fixture| prepare_source(fixture, case, case.source),
        );
    }
    eprintln!("x64 BMI BRK captured={captured}");
}

#[test]
fn memory_source_faults_preserve_destination_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES.into_iter().filter(|case| case.memory) {
        let code = fixture.code(PC, &encoding(case.kind, 8, true));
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
