//! 旋转的值、旧标志、条件和精确恢复。
mod faults;
mod memory;
mod model;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;
use crate::ir::RotateKind;
use model::rotate;

const PC: u64 = 0x3000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 192 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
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

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

fn write_width(state: &mut Frame, register: usize, value: u64, width: usize) {
    if width == 4 {
        state.gpr[register] = value as u32 as u64;
    } else {
        let mut bytes = state.gpr[register].to_le_bytes();
        bytes[..width].copy_from_slice(&value.to_le_bytes()[..width]);
        state.gpr[register] = u64::from_le_bytes(bytes);
    }
}

fn encoding(kind: RotateKind, width: usize, memory: bool, cl: bool, implicit: bool) -> Vec<u8> {
    let mut bytes = match width {
        2 => vec![0x66],
        8 => vec![0x48],
        _ => Vec::new(),
    };
    let group = match (width, cl, implicit) {
        (1, false, false) => 0xc0,
        (1, false, true) => 0xd0,
        (1, true, _) => 0xd2,
        (_, false, false) => 0xc1,
        (_, false, true) => 0xd1,
        (_, true, _) => 0xd3,
    };
    let field = match kind {
        RotateKind::Left => 0,
        RotateKind::Right => 1,
        RotateKind::CarryLeft => 2,
        RotateKind::CarryRight => 3,
    };
    bytes.extend([group, (field << 3) | if memory { 3 } else { 0xc3 }]);
    bytes
}

fn condition(flags: u64, condition: u8) -> bool {
    let bit = |index| flags & (1u64 << index) != 0u64;
    match condition {
        0 => bit(11),
        1 => !bit(11),
        2 => bit(0),
        3 => !bit(0),
        4 => bit(6),
        5 => !bit(6),
        6 => bit(0) || bit(6),
        7 => !bit(0) && !bit(6),
        8 => bit(7),
        9 => !bit(7),
        10 => bit(2),
        11 => !bit(2),
        12 => bit(7) != bit(11),
        13 => bit(7) == bit(11),
        14 => bit(6) || bit(7) != bit(11),
        15 => !bit(6) && bit(7) == bit(11),
        _ => unreachable!(),
    }
}
