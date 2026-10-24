//! 整数除法的商/余数、#DE、128 位被除数与精确恢复。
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
use crate::ir::DivideKind;
use model::{Division, divide};

const PC: u64 = 0x4000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;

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

fn apply_division(state: &mut Frame, division: &Division, width: usize) {
    if width == 1 {
        write_width(
            state,
            0,
            (division.quotient & 0xff) | ((division.remainder & 0xff) << 8),
            2,
        );
    } else {
        write_width(state, 0, division.quotient, width);
        write_width(state, 2, division.remainder, width);
    }
}
