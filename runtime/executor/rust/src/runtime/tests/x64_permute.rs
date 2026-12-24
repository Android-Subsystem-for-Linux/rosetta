//! PDEP/PEXT 的位序、mask 内存故障与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::{modrm, vex3_0f38},
    finish,
    guard::{FaultCase, FaultPage},
    write_slot, write_width,
};
use super::*;
use crate::ir::BitPermuteKind;

const PC: u64 = 0x8000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: usize = 0x7000;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x55,
    0xaa,
    0x0f0f,
    0xdead_beef,
    0x8000_0000_0000_0000,
    u64::MAX,
];

fn encoding(kind: BitPermuteKind, width: usize, memory: bool) -> Vec<u8> {
    let low = match kind {
        BitPermuteKind::Deposit => 0x73,
        BitPermuteKind::Extract => 0x72,
    };
    vex3_0f38(width == 8, low, 0xf5, modrm(0, 3, memory))
}

fn permute(kind: BitPermuteKind, width: usize, source: u64, mask: u64) -> u64 {
    let bits = width * 8;
    let width_mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let (mask, source) = (mask & width_mask, source & width_mask);
    let mut result = 0;
    let mut index = 0;
    for bit in 0..bits {
        if mask & (1u64 << bit) == 0 {
            continue;
        }
        let (value, position) = match kind {
            BitPermuteKind::Deposit => ((source >> index) & 1, bit),
            BitPermuteKind::Extract => ((source >> bit) & 1, index),
        };
        result |= value << position;
        index += 1;
    }
    result
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    kind: BitPermuteKind,
    source: u64,
    mask: u64,
}

const CASES: [Case; 2] = [
    Case {
        name: "pdep-memory",
        kind: BitPermuteKind::Deposit,
        source: 0xdead_beef,
        mask: 0xaa55,
    },
    Case {
        name: "pext-memory",
        kind: BitPermuteKind::Extract,
        source: 0xdead_beef,
        mask: 0xaa55,
    },
];

fn prepare_mask(fixture: &mut Fixture, case: Case, mask: u64) -> BoundarySnapshot {
    let bytes = encoding(case.kind, 8, true);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = DATA;
    before.gpr[1] = case.source;
    before.gpr[3] = SLOT as u64;
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
    let mut memory = fixture.bytes();
    write_slot(&mut memory, SLOT, mask, 8);
    fixture.write_bytes(0, &memory);
    let result = permute(case.kind, 8, case.source, mask);
    let mut after = before.clone();
    write_width(&mut after, 0, result, 8);
    after.materialize_flags().unwrap();
    after = finish(after, PC, bytes.len());
    BoundarySnapshot::unchanged(before, after, memory)
}

#[test]
fn register_forms_cover_zero_full_sparse_and_alternating_masks() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [BitPermuteKind::Deposit, BitPermuteKind::Extract] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                for &mask in VALUES {
                    let result = permute(kind, width, source, mask);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = source;
                    before.gpr[3] = mask;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_masks_are_read_before_the_permutation() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [BitPermuteKind::Deposit, BitPermuteKind::Extract] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for &source in VALUES {
                for &mask in VALUES {
                    fixture.write_bytes(SLOT, &mask.to_le_bytes()[..width]);
                    let result = permute(kind, width, source, mask);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = source;
                    before.gpr[3] = SLOT as u64;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, PC, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        &fixture.bytes()[SLOT..SLOT + width],
                        &mask.to_le_bytes()[..width]
                    );
                }
            }
        }
    }
}

#[test]
fn every_reachable_permute_word_restores_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let bytes = encoding(case.kind, 8, true);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural_exit(case.name),
            |fixture| prepare_mask(fixture, case, case.mask),
        );
    }
    eprintln!("x64 bit permute BRK captured={captured}");
}

#[test]
fn memory_mask_faults_preserve_destination_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES {
        let code = fixture.code(PC, &encoding(case.kind, 8, true));
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(SLOT, 8, page, case.name),
                |fixture| {
                    let snapshot = prepare_mask(fixture, case, case.mask);
                    (snapshot.before, snapshot.before_memory.unwrap())
                },
                |fixture, _| {
                    let snapshot = prepare_mask(fixture, case, case.mask ^ 0xffff);
                    (snapshot.after, snapshot.before_memory.unwrap())
                },
            );
        }
    }
}
