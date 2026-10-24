//! 整数乘法的完整积、双目的、延迟条件与精确恢复。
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
use crate::ir::MultiplyKind;
use model::{Product, multiply};

const PC: u64 = 0x3800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    2,
    0x7f,
    0x80,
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

fn apply_product(state: &mut Frame, product: &Product, width: usize) {
    if width == 1 {
        let value = product.low | product.high.wrapping_shl(8);
        write_width(state, 0, value, 2);
    } else {
        write_width(state, 0, product.low, width);
        write_width(state, 2, product.high, width);
    }
    state.flags = product.flags;
    state.deferred = [0; 4];
}
