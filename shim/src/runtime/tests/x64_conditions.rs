//! SETcc/CMOVcc 的条件、宽度、内存访问与完整现场。
mod cmov;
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
use model::condition;

const PC: u64 = 0x2000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const SOURCE: u64 = 0x8877_6655_4433_2211;

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

fn write_width(state: &mut Frame, register: usize, value: u64, width: usize) {
    let mut bytes = state.gpr[register].to_le_bytes();
    bytes[..width].copy_from_slice(&value.to_le_bytes()[..width]);
    state.gpr[register] = u64::from_le_bytes(bytes);
}

fn recovered(actual: &Frame, expected: &Frame, details: &str) {
    let mut expected = expected.clone();
    assert!(actual.exit == expected.exit || actual.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = actual.exit;
    assert_eq!(actual, &expected, "{details}");
}
