//! 原始编码与显式测试操作数；不从前端 IR 推导预期结果。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Load,
    Store,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Payload {
    Gpr { registers: [u32; 2], signed: bool },
    Simd { registers: [u32; 2], pair: bool },
}

impl Payload {
    pub(super) fn registers(&self) -> &[u32] {
        match self {
            Self::Gpr { registers, .. }
            | Self::Simd {
                registers,
                pair: true,
            } => registers,
            Self::Simd {
                registers,
                pair: false,
            } => &registers[..1],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Addressing {
    Offset {
        base: u32,
        displacement: i64,
    },
    Pre {
        base: u32,
        displacement: i64,
    },
    Post {
        base: u32,
        displacement: i64,
    },
    Register {
        base: u32,
        index: u32,
        extend: u32,
        shift: u32,
        value: u64,
    },
    Literal(usize),
}

impl Addressing {
    pub(super) fn base(self) -> Option<u32> {
        match self {
            Self::Offset { base, .. }
            | Self::Pre { base, .. }
            | Self::Post { base, .. }
            | Self::Register { base, .. } => Some(base),
            Self::Literal(_) => None,
        }
    }
    pub(super) fn writeback(self) -> Option<(u32, i64)> {
        match self {
            Self::Pre { base, displacement } | Self::Post { base, displacement } => {
                Some((base, displacement))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub word: u32,
    pub access: Access,
    pub payload: Payload,
    pub bytes: usize,
    pub address: Addressing,
}

impl Case {
    pub(super) fn pair(
        simd: bool,
        size: u32,
        access: Access,
        registers: [u32; 2],
        base: u32,
        mode: u32,
    ) -> Self {
        let bytes = if simd {
            4 << size
        } else if size == 2 {
            8
        } else {
            4
        };
        let displacement = if mode == 1 {
            4 * bytes as i64
        } else {
            -4 * bytes as i64
        };
        let address = match mode {
            1 => Addressing::Post { base, displacement },
            2 => Addressing::Offset { base, displacement },
            3 => Addressing::Pre { base, displacement },
            _ => panic!("pair addressing mode"),
        };
        Self {
            word: 0x2800_0000
                | (size << 30)
                | (u32::from(simd) << 26)
                | (mode << 23)
                | (u32::from(access == Access::Load) << 22)
                | (((displacement / bytes as i64) as u32 & 127) << 15)
                | (registers[1] << 10)
                | (base << 5)
                | registers[0],
            access,
            payload: if simd {
                Payload::Simd {
                    registers,
                    pair: true,
                }
            } else {
                Payload::Gpr {
                    registers,
                    signed: size == 1,
                }
            },
            bytes,
            address,
        }
    }

    pub(super) fn simd_single(
        size: u32,
        access: Access,
        register: u32,
        base: u32,
        mode: u32,
    ) -> Self {
        let bytes = 1usize << size;
        let common = ((size & 3) << 30)
            | ((u32::from(access == Access::Load) + if size == 4 { 2 } else { 0 }) << 22)
            | (base << 5)
            | register;
        let displacement = if mode == 0 { -16 } else { 16 };
        let (word, address) = match mode {
            0 => (
                0x3c00_0000 | common | (0x1f0 << 12),
                Addressing::Offset { base, displacement },
            ),
            1 => (
                0x3c00_0400 | common | (16 << 12),
                Addressing::Post { base, displacement },
            ),
            2 => (
                0x3d00_0000 | common | ((16 / bytes as u32) << 10),
                Addressing::Offset { base, displacement },
            ),
            3 => (
                0x3c00_0c00 | common | (16 << 12),
                Addressing::Pre { base, displacement },
            ),
            _ => panic!("single addressing mode"),
        };
        Self {
            word,
            access,
            payload: Payload::Simd {
                registers: [register, 0],
                pair: false,
            },
            bytes,
            address,
        }
    }

    pub(super) fn simd_index(
        size: u32,
        access: Access,
        register: u32,
        base: u32,
        index: u32,
        extend: u32,
        scaled: bool,
    ) -> Self {
        let mut case = Self::simd_single(size, access, register, base, 0);
        case.word = 0x3c20_0800
            | ((size & 3) << 30)
            | ((u32::from(access == Access::Load) + if size == 4 { 2 } else { 0 }) << 22)
            | (index << 16)
            | (extend << 13)
            | (u32::from(scaled) << 12)
            | (base << 5)
            | register;
        case.address = Addressing::Register {
            base,
            index,
            extend,
            shift: if scaled { size } else { 0 },
            value: if base == index && index != 31 {
                16
            } else {
                match extend {
                    2 => 0x1234_5678_0000_0001,
                    6 => 0x1234_5678_ffff_ffff,
                    7 => u64::MAX,
                    _ => 1,
                }
            },
        };
        case
    }

    pub(super) fn simd_literal(size: u32, register: u32) -> Self {
        let address = 512;
        let displacement = address as i64 - super::PC as i64;
        Self {
            word: 0x1c00_0000
                | (size << 30)
                | (((displacement / 4) as u32 & 0x7ffff) << 5)
                | register,
            access: Access::Load,
            payload: Payload::Simd {
                registers: [register, 0],
                pair: false,
            },
            bytes: 4 << size,
            address: Addressing::Literal(address),
        }
    }
}
