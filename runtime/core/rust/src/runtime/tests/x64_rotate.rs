//! 旋转的值、旧标志、条件和精确恢复。
mod faults;
mod memory;
mod model;
mod values;

use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    condition,
    encode::shift_group,
    guard::{FaultCase, FaultPage, Guard, write_positions_at},
    write_slot, write_width,
};
use super::*;
use crate::ir::RotateKind;
use model::rotate;

const PC: u64 = 0x3000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 192 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const KINDS: [RotateKind; 4] = [
    RotateKind::Left,
    RotateKind::Right,
    RotateKind::CarryLeft,
    RotateKind::CarryRight,
];
const VALUES: &[u64] = &[
    0,
    1,
    0x80,
    0x8000,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

fn finish(state: Frame, length: usize) -> Frame {
    super::x64_fixture::finish(state, PC, length)
}

fn encoding(kind: RotateKind, width: usize, memory: bool, cl: bool, implicit: bool) -> Vec<u8> {
    let ext = match kind {
        RotateKind::Left => 0,
        RotateKind::Right => 1,
        RotateKind::CarryLeft => 2,
        RotateKind::CarryRight => 3,
    };
    shift_group(width, cl, implicit, ext, 3, memory)
}

#[test]
fn every_reachable_rotate_word_restores_old_or_new_deferred_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in KINDS {
        for memory in [false, true] {
            let mut bytes = encoding(kind, 4, memory, false, false);
            bytes.push(1);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
            let label = format!("{kind:?} memory={memory}");
            captured += fixture.every_word_matches_boundary(
                &artifact,
                BoundaryOptions::architectural(&label),
                |fixture| {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = if memory { 0x4000 } else { DATA };
                    before.flags = 0xed7;
                    before.deferred = DEFERRED_SUB;
                    let mut old = before.clone();
                    old.materialize_flags().unwrap();
                    let (result, flags) = rotate(kind, 4, DATA, 1, old.flags);
                    let mut after = before.clone();
                    if memory {
                        fixture.write_bytes(0x4000, &DATA.to_le_bytes()[..4]);
                    } else {
                        after.gpr[3] = result;
                    }
                    after.flags = flags;
                    after.deferred = [0; 4];
                    let before_memory = fixture.bytes();
                    let mut after_memory = before_memory.clone();
                    if memory {
                        write_slot(&mut after_memory, 0x4000, result, 4);
                    }
                    BoundarySnapshot::memory(
                        before,
                        finish(after, bytes.len()),
                        before_memory,
                        after_memory,
                    )
                },
            );
        }
    }
    eprintln!("x64 rotate BRK captured={captured}");
}
