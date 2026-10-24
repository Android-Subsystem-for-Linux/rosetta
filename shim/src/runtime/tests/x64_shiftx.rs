//! BMI2 无标志移位的结果、内存故障与精确恢复。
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
use crate::ir::ShiftXKind;
use model::shiftx;

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[0, 1, 0x80, 0xdead_beef, 0x8000_0000_0000_0000, u64::MAX];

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

fn encoding(kind: ShiftXKind, width: usize, memory: bool, count: u8) -> Vec<u8> {
    if kind == ShiftXKind::RotateRight {
        return vec![
            0xc4,
            0xe3,
            if width == 8 { 0xfb } else { 0x7b },
            0xf0,
            if memory { 0x01 } else { 0xc1 },
            count,
        ];
    }
    let vex = match (kind, width) {
        (ShiftXKind::Left, 4) => 0x69,
        (ShiftXKind::Left, 8) => 0xe9,
        (ShiftXKind::Right, 4) => 0x6b,
        (ShiftXKind::Right, 8) => 0xeb,
        (ShiftXKind::Arithmetic, 4) => 0x6a,
        (ShiftXKind::Arithmetic, 8) => 0xea,
        _ => unreachable!(),
    };
    vec![0xc4, 0xe2, vex, 0xf7, if memory { 0x01 } else { 0xc1 }]
}
