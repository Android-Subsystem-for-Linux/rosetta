//! 单寄存器 LSE CAS：独立原生对照、完整状态与原子提交边界。
mod child;
mod faults;
mod fixture;
mod native;
mod notification;
mod ordered;
mod recovery;
mod values;

use super::*;
use crate::{
    runtime::memory::Reservation,
    target::{A64Features, Target},
};
use fixture::Fixture;
use native::Native;

const PC: u64 = 0x1000;
const OFFSET: u64 = 256;
const INITIAL: u64 = 0xfedc_ba98_7654_3210;
const DESIRED: u64 = 0x0123_4567_89ab_cdef;

#[derive(Clone, Copy, Debug)]
struct Case {
    size: u32,
    acquire: bool,
    release: bool,
    expected: u8,
    desired: u8,
    base: u8,
}

impl Case {
    fn word(self) -> u32 {
        0x08a0_7c00
            | (self.size << 30)
            | (u32::from(self.acquire) << 22)
            | (u32::from(self.expected) << 16)
            | (u32::from(self.release) << 15)
            | (u32::from(self.base) << 5)
            | u32::from(self.desired)
    }

    fn mask(self) -> u64 {
        u64::MAX >> (64 - (8 << self.size))
    }

    fn read(state: &Frame, register: u8) -> u64 {
        if register == 31 {
            0
        } else {
            state.gpr[register as usize]
        }
    }

    fn input(self) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = PC;
        state.flags = 0xb000_1000;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        if self.expected != 31 {
            state.gpr[self.expected as usize] = INITIAL;
        }
        if self.desired != 31 && self.desired != self.expected {
            state.gpr[self.desired as usize] = DESIRED;
        }
        self.set_base(&mut state, OFFSET);
        state
    }

    fn set_base(self, state: &mut Frame, value: u64) {
        if self.base == 31 {
            state.sp = value;
        } else {
            state.gpr[self.base as usize] = value;
        }
    }

    fn after(self, before: &Frame, old: u64) -> Frame {
        let mut state = before.clone();
        if self.expected != 31 {
            state.gpr[self.expected as usize] = old & self.mask();
        }
        state.pc += 4;
        state
    }
}
