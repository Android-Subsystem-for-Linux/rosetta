//! XADD/CMPXCHG 的寄存器与原子内存操作。
mod aliases;
mod bit_test;
mod bit_test_faults;
mod bit_test_notification;
mod bit_test_read;
mod bit_test_read_faults;
mod cmpxchg16b;
mod cmpxchg16b_faults;
mod cmpxchg16b_notification;
mod cmpxchg8b;
mod cmpxchg8b_faults;
mod cmpxchg8b_notification;
mod concurrency;
mod faults;
mod locked_binary;
mod locked_binary_faults;
mod locked_binary_notification;
mod locked_carry;
mod locked_carry_faults;
mod locked_carry_notification;
mod locked_unary;
mod locked_unary_faults;
mod locked_unary_notification;
mod model;
mod notification;
mod recovery;
mod values;
mod xchg;
mod xchg_faults;
mod xchg_notification;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;

const PC: u64 = 0x8000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SLOT: u64 = 0x6000;
const DATA: u64 = 0x1122_3344_5566_7788;

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

fn encoding(xadd: bool, width: usize, memory: bool, locked: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if locked {
        bytes.push(0xf0);
    }
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    bytes.extend([
        0x0f,
        match (xadd, width == 1) {
            (true, true) => 0xc0,
            (true, false) => 0xc1,
            (false, true) => 0xb0,
            (false, false) => 0xb1,
        },
        if memory { 0x13 } else { 0xd3 },
    ]);
    bytes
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
