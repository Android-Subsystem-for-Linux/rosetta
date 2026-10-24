//! BSWAP/MOVBE 的字节序、内存故障与精确恢复。
mod faults;
mod recovery;
mod values;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;

const PC: u64 = 0x5800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x80,
    0x1234,
    0xdead_beef,
    0x8000_0000_0000_0000,
    u64::MAX,
];

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

fn reversed(value: u64, width: usize) -> Vec<u8> {
    let mut bytes = value.to_le_bytes()[..width].to_vec();
    bytes.reverse();
    bytes
}

fn reversed_value(value: u64, width: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes[..width].copy_from_slice(&reversed(value, width));
    u64::from_le_bytes(bytes)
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

fn movbe(width: usize, store: bool) -> Vec<u8> {
    let mut bytes = if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    };
    bytes.extend([0x0f, 0x38, if store { 0xf1 } else { 0xf0 }, 0x01]);
    bytes
}
