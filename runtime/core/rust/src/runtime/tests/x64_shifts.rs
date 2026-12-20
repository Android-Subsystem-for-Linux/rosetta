//! 普通移位的值、延迟条件与精确恢复。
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
    write_slot,
};
use super::*;
use crate::ir::ShiftKind;
use model::shift;

const PC: u64 = 0x3000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const KINDS: [ShiftKind; 3] = [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic];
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

fn encoding(kind: ShiftKind, width: usize, cl: bool, memory: bool) -> Vec<u8> {
    let ext = match kind {
        ShiftKind::Left => 4,
        ShiftKind::Right => 5,
        ShiftKind::Arithmetic => 7,
    };
    shift_group(width, cl, false, ext, 0, memory)
}

#[test]
fn every_reachable_shift_word_restores_old_or_new_deferred_state() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for kind in KINDS {
        let mut bytes = encoding(kind, 4, false, false);
        bytes.push(1);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        let label = format!("{kind:?}");
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::exact(&label),
            |fixture| {
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.flags = 0xed7;
                let (result, flags) = shift(kind, DATA, 1, 4, before.flags);
                let mut after = before.clone();
                after.gpr[0] = result;
                after.flags = flags;
                after.deferred = [0; 4];
                BoundarySnapshot::registers(before, finish(after, bytes.len()))
            },
        );
    }
    eprintln!("x64 shift BRK captured={captured}");
}
