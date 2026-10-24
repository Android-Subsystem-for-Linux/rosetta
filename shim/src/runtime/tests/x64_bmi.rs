//! BMI 的 VEX 操作数、零输入、独立标志与内存故障。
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
use crate::ir::BmiKind;
use model::bmi;

const PC: u64 = 0x6800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    3,
    0x8000_0000,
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

fn encoding(kind: BmiKind, width: usize, memory: bool) -> Vec<u8> {
    if kind == BmiKind::Andn {
        return vec![
            0xc4,
            0xe2,
            if width == 8 { 0xf0 } else { 0x70 },
            0xf2,
            if memory { 0x03 } else { 0xc3 },
        ];
    }
    let modrm = match (kind, memory) {
        (BmiKind::Blsi, false) => 0xd9,
        (BmiKind::BlsMask, false) => 0xd1,
        (BmiKind::BlsReset, false) => 0xc9,
        (BmiKind::Blsi, true) => 0x19,
        (BmiKind::BlsMask, true) => 0x11,
        (BmiKind::BlsReset, true) => 0x09,
        (BmiKind::Andn, _) => unreachable!(),
    };
    vec![
        0xc4,
        0xe2,
        if width == 8 { 0xf8 } else { 0x78 },
        0xf3,
        modrm,
    ]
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
