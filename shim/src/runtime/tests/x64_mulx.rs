//! MULX 的完整积、无标志双目的与精确恢复。
mod faults;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;

const PC: u64 = 0x7800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[0, 1, 2, 0xdead_beef, 0x8000_0000_0000_0000, u64::MAX];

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

fn encoding(width: usize, memory: bool) -> Vec<u8> {
    vec![
        0xc4,
        0xe2,
        if width == 8 { 0xfb } else { 0x7b },
        0xf6,
        if memory { 0x13 } else { 0xd3 },
    ]
}

fn product(width: usize, left: u64, right: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let full = (u128::from(left) & mask) * (u128::from(right) & mask);
    ((full >> bits) as u64, (full & mask) as u64)
}
