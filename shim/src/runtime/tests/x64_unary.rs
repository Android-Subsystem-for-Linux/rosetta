//! 一元整数操作的值、旧 CF、内存故障与精确恢复。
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
use crate::ir::UnaryKind;
use model::unary;

const PC: u64 = 0x5000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0x7fff,
    0x8000,
    0x7fff_ffff,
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

fn encoding(kind: UnaryKind, width: usize, memory: bool) -> Vec<u8> {
    let modrm = match (kind, memory) {
        (UnaryKind::Inc, false) => 0xc3,
        (UnaryKind::Dec, false) => 0xcb,
        (UnaryKind::Not, false) => 0xd3,
        (UnaryKind::Neg, false) => 0xdb,
        (UnaryKind::Inc, true) => 0x01,
        (UnaryKind::Dec, true) => 0x09,
        (UnaryKind::Not, true) => 0x11,
        (UnaryKind::Neg, true) => 0x19,
    };
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    let group = match kind {
        UnaryKind::Inc | UnaryKind::Dec if width == 1 => 0xfe,
        UnaryKind::Inc | UnaryKind::Dec => 0xff,
        _ if width == 1 => 0xf6,
        _ => 0xf7,
    };
    bytes.extend([group, modrm]);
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
