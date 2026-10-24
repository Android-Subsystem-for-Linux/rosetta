//! CMPS/SCAS 的比较、REPE/REPNE 和逐迭代状态。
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
use crate::ir::{CompareRepeat, CompareStringKind};

const PC: u64 = 0x7000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const SRC: u64 = 0x2000;
const DST: u64 = 0x4000;
const DATA: u64 = 0x1122_3344_5566_7788;

fn finish(mut state: Frame, length: usize) -> Frame {
    state.pc = PC + length as u64;
    state.exit = ExitKind::Fallthrough.encode(0);
    state
}

fn encoding(
    kind: CompareStringKind,
    width: usize,
    repeat: Option<CompareRepeat>,
    address32: bool,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    if address32 {
        bytes.push(0x67);
    }
    if let Some(mode) = repeat {
        bytes.push(if mode == CompareRepeat::Equal {
            0xf3
        } else {
            0xf2
        });
    }
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    bytes.push(match (kind, width == 1) {
        (CompareStringKind::Compare, true) => 0xa6,
        (CompareStringKind::Compare, false) => 0xa7,
        (CompareStringKind::Scan, true) => 0xae,
        (CompareStringKind::Scan, false) => 0xaf,
    });
    bytes
}
