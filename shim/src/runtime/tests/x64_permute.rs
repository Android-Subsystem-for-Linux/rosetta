//! PDEP/PEXT 的位序、mask 内存故障与精确恢复。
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
use crate::ir::BitPermuteKind;
use model::permute;

const PC: u64 = 0x8000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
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

fn encoding(kind: BitPermuteKind, width: usize, memory: bool) -> Vec<u8> {
    vec![
        0xc4,
        0xe2,
        match (kind, width) {
            (BitPermuteKind::Deposit, 4) => 0x73,
            (BitPermuteKind::Deposit, 8) => 0xf3,
            (BitPermuteKind::Extract, 4) => 0x72,
            (BitPermuteKind::Extract, 8) => 0xf2,
            _ => unreachable!(),
        },
        0xf5,
        if memory { 0x03 } else { 0xc3 },
    ]
}
