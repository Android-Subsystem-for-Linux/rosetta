//! 位计数的零输入、目的提交、标志与内存故障。
mod faults;
mod model;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;
use crate::ir::BitCountKind;
use model::bit_count;

const PC: u64 = 0x6000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    3,
    0x80,
    0x8000,
    0x1_0000,
    0xdead_beef,
    0x8000_0000_0000_0000,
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

fn encoding(kind: BitCountKind, width: usize, memory: bool) -> Vec<u8> {
    let mut bytes = match (kind, width) {
        (BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero, 2) => {
            vec![0x66, 0xf3]
        }
        (BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero, 8) => {
            vec![0xf3, 0x48]
        }
        (BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero, _) => {
            vec![0xf3]
        }
        (_, 2) => vec![0x66],
        (_, 8) => vec![0x48],
        _ => Vec::new(),
    };
    let opcode = match kind {
        BitCountKind::Popcount => 0xb8,
        BitCountKind::LeadingZero | BitCountKind::ScanBackward => 0xbd,
        BitCountKind::TrailingZero | BitCountKind::ScanForward => 0xbc,
    };
    bytes.extend([0x0f, opcode, if memory { 0x01 } else { 0xc3 }]);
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
