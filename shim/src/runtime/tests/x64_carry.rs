//! ADC/SBB 的进位算术、旧标志、条件和精确恢复。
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
use crate::ir::CarryBinaryKind;
use model::carry;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x7f,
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

fn immediate_encoding(
    kind: CarryBinaryKind,
    width: usize,
    memory: bool,
    immediate: u32,
) -> Vec<u8> {
    let mut bytes = match width {
        2 => vec![0x66],
        8 => vec![0x48],
        _ => Vec::new(),
    };
    let group = match kind {
        CarryBinaryKind::Add => 2,
        CarryBinaryKind::Subtract => 3,
    };
    bytes.extend([
        if width == 1 { 0x80 } else { 0x81 },
        (group << 3) | if memory { 3 } else { 0xc3 },
    ]);
    if width == 1 {
        bytes.push(immediate as u8);
    } else {
        let length = if width == 2 { 2 } else { 4 };
        bytes.extend(&immediate.to_le_bytes()[..length]);
    }
    bytes
}
