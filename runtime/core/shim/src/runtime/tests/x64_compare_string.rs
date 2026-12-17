//! CMPS/SCAS 的比较、REPE/REPNE 和逐迭代状态。
mod faults;
mod model;
mod values;

use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    encode::width_prefix,
    guard::{FaultCase, FaultPage},
};
use super::*;
use crate::ir::{CompareRepeat, CompareStringKind};

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SRC: u64 = 0x2000;
const DST: u64 = 0x4000;
const DATA: u64 = 0x1122_3344_5566_7788;

fn finish(state: Frame, length: usize) -> Frame {
    super::x64_fixture::finish(state, PC, length)
}

fn encoding(
    kind: CompareStringKind,
    width: usize,
    repeat: Option<CompareRepeat>,
    address32: bool,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4);
    if address32 {
        bytes.push(0x67);
    }
    if let Some(mode) = repeat {
        bytes.push(if mode == CompareRepeat::Equal {
            0xf3
        } else {
            0xf2
        });
    }
    bytes.extend_from_slice(width_prefix(width));
    bytes.push(match (kind, width == 1) {
        (CompareStringKind::Compare, true) => 0xa6,
        (CompareStringKind::Compare, false) => 0xa7,
        (CompareStringKind::Scan, true) => 0xae,
        (CompareStringKind::Scan, false) => 0xaf,
    });
    bytes
}

#[test]
fn every_reachable_compare_string_word_restores_old_or_new_state() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CompareStringKind::Compare, CompareStringKind::Scan] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, None, false);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            let label = format!("{kind:?} width={width}");
            fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::architectural(&label),
                |fixture| {
                    let (mut before, mut model) =
                        values::initial_for_test(fixture, kind, width, None, false, false, 1);
                    before.deferred = DEFERRED_SUB;
                    let mut old = before.clone();
                    old.materialize_flags().unwrap();
                    model.flags = old.flags;
                    let final_model =
                        model::run(kind, width, None, false, false, None, model.clone());
                    let mut after = before.clone();
                    after.gpr[0] = final_model.rax;
                    after.gpr[1] = final_model.rcx;
                    after.gpr[6] = final_model.rsi;
                    after.gpr[7] = final_model.rdi;
                    after.flags = final_model.flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    fixture.write_bytes(0, &model.memory);
                    BoundarySnapshot::unchanged(before, after, model.memory)
                },
            );
        }
    }
}
