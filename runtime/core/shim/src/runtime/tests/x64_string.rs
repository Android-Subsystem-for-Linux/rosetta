//! MOVS/STOS/LODS 的逐迭代状态、DF 和地址宽度。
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
use crate::ir::StringKind;

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SRC: u64 = 0x2000;
const DST: u64 = 0x4000;
const DATA: u64 = 0x1122_3344_5566_7788;

fn finish(state: Frame, length: usize) -> Frame {
    super::x64_fixture::finish(state, PC, length)
}

fn encoding(kind: StringKind, width: usize, repeat: bool, address32: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4);
    if address32 {
        bytes.push(0x67);
    }
    if repeat {
        bytes.push(0xf3);
    }
    bytes.extend_from_slice(width_prefix(width));
    bytes.push(match (kind, width == 1) {
        (StringKind::Move, true) => 0xa4,
        (StringKind::Move, false) => 0xa5,
        (StringKind::Store, true) => 0xaa,
        (StringKind::Store, false) => 0xab,
        (StringKind::Load, true) => 0xac,
        (StringKind::Load, false) => 0xad,
    });
    bytes
}

#[test]
fn every_reachable_string_word_restores_old_or_new_state() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [StringKind::Move, StringKind::Store, StringKind::Load] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(kind, width, false, false);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            let label = format!("{kind:?} width={width}");
            fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::architectural(&label),
                |fixture| {
                    let (mut before, model) =
                        values::initial_for_test(fixture, false, false, false, 1);
                    before.deferred = DEFERRED_SUB;
                    let mut old = before.clone();
                    old.materialize_flags().unwrap();
                    let final_model =
                        model::run(kind, width, false, false, false, None, model.clone());
                    let mut after = before.clone();
                    after.flags = old.flags;
                    after.deferred = [0; 4];
                    after.gpr[0] = final_model.rax;
                    after.gpr[1] = final_model.rcx;
                    after.gpr[6] = final_model.rsi;
                    after.gpr[7] = final_model.rdi;
                    after = finish(after, bytes.len());
                    fixture.write_bytes(0, &model.memory);
                    BoundarySnapshot::memory(before, after, model.memory, final_model.memory)
                },
            );
        }
    }
}
