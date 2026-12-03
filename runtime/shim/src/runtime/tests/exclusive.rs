//! 独占 monitor 与寄存器驻留的设备验证；native asm 独立于 Compiler。
mod child;
mod failure;
mod fixture;
mod native;
mod ordered;
mod pressure;
mod recovery;
mod update;
mod zero;

use super::*;
use crate::{recovery::Location, runtime::memory::Reservation};
use fixture::Fixture;
use native::Native;

const PC: u64 = 0x1000;
const OFFSET: u64 = 256;
const INITIAL: u64 = 0xfedc_ba98_7654_3210;
const MASK: u64 = 0x0102_0304_0506_0780;
const BANK: [u32; 5] = [16, 17, 18, 27, 28];

#[derive(Clone, Copy, Debug)]
struct Case {
    size: u32,
    acquire: bool,
    release: bool,
    base: u32,
    data: u32,
    status: u32,
    mask: u32,
}

impl Case {
    fn load(self) -> u32 {
        0x085f_7c00
            | (self.size << 30)
            | (u32::from(self.acquire) << 15)
            | (self.base << 5)
            | self.data
    }

    fn store(self) -> u32 {
        0x0800_7c00
            | (self.size << 30)
            | (u32::from(self.release) << 15)
            | (self.status << 16)
            | (self.base << 5)
            | self.data
    }

    fn words(self) -> Vec<u32> {
        vec![
            self.load(),
            (if self.size == 3 {
                0xaa00_0000
            } else {
                0x2a00_0000
            }) | (self.mask << 16)
                | (self.data << 5)
                | self.data,
            self.store(),
            0x35ff_ffa0 | self.status, // cbnz Ws, LDXR; a real monitor retry.
        ]
    }
}
