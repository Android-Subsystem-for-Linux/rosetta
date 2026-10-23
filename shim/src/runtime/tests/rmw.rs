//! 九族标量 LSE RMW 的原生 oracle、全状态、故障与逐词恢复。
mod faults;
mod fixture;
mod native;
mod ordered;
mod recovery;
mod values;
use super::*;
use crate::{
    ir::Rmw,
    runtime::memory::Reservation,
    target::{A64Features, Target},
};
use fixture::Fixture;
use native::Native;

const PC: u64 = 0x1000;
const OFFSET: u64 = 256;
const INITIAL: u64 = 0xfedc_ba98_7654_3210;
const INPUT: u64 = 0x0123_4567_89ab_cdef;
const OPERATIONS: [Rmw; 9] = [
    Rmw::Add,
    Rmw::Clear,
    Rmw::Xor,
    Rmw::Set,
    Rmw::SignedMax,
    Rmw::SignedMin,
    Rmw::UnsignedMax,
    Rmw::UnsignedMin,
    Rmw::Swap,
];

#[derive(Clone, Copy, Debug)]
struct Case {
    kind: Rmw,
    size: u32,
    acquire: bool,
    release: bool,
    source: u8,
    destination: u8,
    base: u8,
}
impl Case {
    fn word(self) -> u32 {
        0x3820_0000
            | (self.size << 30)
            | (u32::from(self.acquire) << 23)
            | (u32::from(self.release) << 22)
            | (u32::from(self.source) << 16)
            | ((self.kind as u32) << 12)
            | (u32::from(self.base) << 5)
            | u32::from(self.destination)
    }
    fn mask(self) -> u64 {
        u64::MAX >> (64 - (8 << self.size))
    }
    fn read(state: &Frame, index: u8) -> u64 {
        if index == 31 {
            0
        } else {
            state.gpr[index as usize]
        }
    }
    fn input(self, source: u64) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = PC;
        state.flags = 0xb000_1000;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        if self.source != 31 {
            state.gpr[self.source as usize] = source;
        }
        self.set_base(&mut state, OFFSET);
        state
    }
    fn set_base(self, state: &mut Frame, base: u64) {
        if self.base == 31 {
            state.sp = base;
        } else {
            state.gpr[self.base as usize] = base;
        }
    }
    fn after(self, before: &Frame, old: u64) -> Frame {
        let mut state = before.clone();
        if self.destination != 31 {
            state.gpr[self.destination as usize] = old & self.mask();
        }
        state.pc += 4;
        state
    }
    fn update(self, old: u64, source: u64) -> u64 {
        let (a, b) = (old & self.mask(), source & self.mask());
        let shift = 64 - (8 << self.size);
        let signed = |value: u64| ((value << shift) as i64) >> shift;
        let value = match self.kind {
            Rmw::Add => a.wrapping_add(b),
            Rmw::Clear => a & !b,
            Rmw::Xor => a ^ b,
            Rmw::Set => a | b,
            Rmw::SignedMax => {
                if signed(a) >= signed(b) {
                    a
                } else {
                    b
                }
            }
            Rmw::SignedMin => {
                if signed(a) <= signed(b) {
                    a
                } else {
                    b
                }
            }
            Rmw::UnsignedMax => a.max(b),
            Rmw::UnsignedMin => a.min(b),
            Rmw::Swap => b,
        };
        (old & !self.mask()) | (value & self.mask())
    }
}
