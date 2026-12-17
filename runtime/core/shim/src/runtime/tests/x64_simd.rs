//! SSE2完整现场验证；整数数学预期与生产向量恢复器独立。
mod addresses;
mod cases;
mod compare;
mod convert;
mod dot;
mod faults;
mod fp_arithmetic;
mod fp_binary;
mod from_integer;
mod insert;
mod integer_convert;
mod lanes;
mod minmax;
mod multiply;
mod packed;
mod partial;
mod predicate;
mod reciprocal;
mod recovery;
mod round;
mod scalar;
mod shifts;
mod sse41;
mod ssse3;
mod values;

pub(super) use super::x64_fixture::advance as finish;
use super::x64_fixture::boundary::{BoundaryOptions, BoundarySnapshot, FrameCompare, TrapConfig};
use super::x64_fixture::guard::{FaultCase, FaultPage, Guard};
use super::x64_fixture::{Fixture, native_fp as native};
use super::*;
use cases::OperationCase;

pub(super) const PC: u64 = 0x8000;
pub(super) const SLOT: u64 = 0x5000;
pub(super) const CAPACITY: usize = 128 * 1024;

pub(super) fn encoding(
    prefix: Option<u8>,
    opcode: u16,
    vector: u8,
    other: u8,
    memory: bool,
    wide: bool,
) -> Vec<u8> {
    let mut bytes: Vec<_> = prefix.into_iter().collect();
    let rex = 0x40 | if wide { 8 } else { 0 } | ((vector >> 3) << 2) | (other >> 3);
    if rex != 0x40 {
        bytes.push(rex);
    }
    bytes.push(0x0f);
    if opcode > 255 {
        bytes.push((opcode >> 8) as u8);
    }
    bytes.extend([
        opcode as u8,
        (if memory { 0 } else { 0xc0 }) | ((vector & 7) << 3) | (other & 7),
    ]);
    bytes
}

fn vector(index: u8, seed: u8) -> [u8; 16] {
    core::array::from_fn(|lane| {
        index
            .wrapping_mul(19)
            .wrapping_add(seed)
            .wrapping_add((lane as u8).wrapping_mul(37))
    })
}

pub(super) fn state(fixture: &Fixture) -> Frame {
    let mut state = fixture.state(PC, 0x10000);
    state.gpr[3] = SLOT;
    state.q = core::array::from_fn(|index| vector(index as u8, 0x91));
    state
}
