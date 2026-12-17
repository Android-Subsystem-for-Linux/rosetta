//! MULX 的完整积、无标志双目的与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::{modrm, vex3_0f38},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;

const PC: u64 = 0x7800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x7000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[0, 1, 2, 0xdead_beef, 0x8000_0000_0000_0000, u64::MAX];

fn encoding(width: usize, memory: bool) -> Vec<u8> {
    vex3_0f38(width == 8, 0x7b, 0xf6, modrm(2, 3, memory))
}

fn product(width: usize, left: u64, right: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let full = (u128::from(left) & mask) * (u128::from(right) & mask);
    ((full >> bits) as u64, (full & mask) as u64)
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    width: usize,
    memory: bool,
    left: u64,
    right: u64,
}

const CASES: [Case; 3] = [
    Case {
        name: "register-word",
        width: 4,
        memory: false,
        left: 0xdead_beef,
        right: 0x8000_0001,
    },
    Case {
        name: "register-double",
        width: 8,
        memory: false,
        left: 0xdead_beef,
        right: 0x8000_0001,
    },
    Case {
        name: "memory-double",
        width: 8,
        memory: true,
        left: 0xdead_beef,
        right: 0x8000_0001,
    },
];

fn prepare_source(fixture: &mut Fixture, case: Case, source: u64) -> BoundarySnapshot {
    let bytes = encoding(case.width, case.memory);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[2] = case.left;
    before.gpr[3] = if case.memory { SLOT as u64 } else { source };
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    if case.memory {
        write_slot(&mut memory, SLOT, source, case.width);
    }
    fixture.write_bytes(0, &memory);
    let (high, low) = product(case.width, case.left, source);
    let mut after = before.clone();
    write_width(&mut after, 2, high, case.width);
    write_width(&mut after, 0, low, case.width);
    after.materialize_flags().unwrap();
    after = finish(after, PC, bytes.len());
    BoundarySnapshot::unchanged(before, after, memory)
}

#[test]
fn register_forms_commit_full_products_without_changing_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [4, 8] {
        let bytes = encoding(width, false);
        let code = fixture.code(PC, &bytes);
        for &left in VALUES {
            for &right in VALUES {
                let (high, low) = product(width, left, right);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[2] = left;
                before.gpr[3] = right;
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 2, high, width);
                write_width(&mut after, 0, low, width);
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} left={left:#x} right={right:#x}"
                );
                assert_eq!(state, after);
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_either_destination_write() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [4, 8] {
        let bytes = encoding(width, true);
        let code = fixture.code(PC, &bytes);
        for &left in VALUES {
            for &right in VALUES {
                fixture.write_bytes(SLOT, &right.to_le_bytes()[..width]);
                let (high, low) = product(width, left, right);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[2] = left;
                before.gpr[3] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 2, high, width);
                write_width(&mut after, 0, low, width);
                after = finish(after, PC, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} left={left:#x} right={right:#x}"
                );
                assert_eq!(state, after);
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &right.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_reachable_mulx_word_restores_both_destinations() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.width, case.memory);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural_exit(case.name),
            |fixture| prepare_source(fixture, case, case.right),
        );
    }
    eprintln!("x64 MULX BRK captured={captured}");
}

#[test]
fn memory_source_faults_preserve_both_destinations_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES.into_iter().filter(|case| case.memory) {
        let code = fixture.code(PC, &encoding(case.width, true));
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(SLOT, case.width, page, case.name),
                |fixture| {
                    let snapshot = prepare_source(fixture, case, case.right);
                    (snapshot.before, snapshot.before_memory.unwrap())
                },
                |fixture, _| {
                    let snapshot = prepare_source(fixture, case, case.right ^ 0xffff);
                    (snapshot.after, snapshot.before_memory.unwrap())
                },
            );
        }
    }
}
