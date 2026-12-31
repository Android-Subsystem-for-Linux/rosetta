//! A64 轻路径：仅把需要虚拟化的效果展开，其他指令保留原编码。
#![forbid(unsafe_code)]

mod data;
mod memory;
mod pair;
mod simd;
mod structure;
mod system;

use super::DecodeError;
use crate::{ir::*, source::Isa, target::A64Features};

fn register(bits: u32) -> Register {
    if bits & 31 == 31 {
        Register::Zero
    } else {
        Register::Gpr((bits & 31) as u8)
    }
}
fn base(bits: u32) -> Register {
    if bits & 31 == 31 {
        Register::Sp
    } else {
        register(bits)
    }
}
fn target(pc: u64, immediate: u32, bits: u32, shift: u32) -> u64 {
    pc.wrapping_add_signed(((i64::from(immediate) << (64 - bits)) >> (64 - bits)) << shift)
}

fn offset(base: Value, displacement: i64) -> Address {
    Address {
        base,
        index: None,
        displacement,
        address_width: AddressWidth::Bits64,
        segment: None,
    }
}

fn immediate_address(base: Register, offset_bytes: i16, mode: Option<IndexMode>) -> MemoryAddress {
    if let Some(mode) = mode {
        MemoryAddress::Indexed {
            base,
            offset: offset_bytes,
            mode,
        }
    } else {
        MemoryAddress::Offset(offset(Value::Register(base), i64::from(offset_bytes)))
    }
}

fn address_index(word: u32, scale: u8) -> Option<AddressIndex> {
    let extend = match (word >> 13) & 7 {
        2 => Extend::Uxtw,
        3 => Extend::Lsl,
        6 => Extend::Sxtw,
        7 => Extend::Sxtx,
        _ => return None,
    };
    Some(AddressIndex {
        register: register(word >> 16),
        extend,
        shift: if word & (1 << 12) != 0 { scale } else { 0 },
    })
}

pub fn decode(bytes: &[u8], pc: u64, features: A64Features) -> Result<Instruction, DecodeError> {
    let encoded: [u8; 4] = bytes
        .get(..4)
        .ok_or(DecodeError::Truncated { isa: Isa::A64, pc })?
        .try_into()
        .expect("four bytes");
    let word = u32::from_le_bytes(encoded);
    let rt = register(word);
    let rn = register(word >> 5);
    let operation = if word & 0x7c00_0000 == 0x1400_0000 {
        Operation::Exit {
            kind: if word >> 31 == 0 {
                ExitKind::Jump
            } else {
                ExitKind::Call
            },
            target: Value::Immediate(target(pc, word & 0x3ff_ffff, 26, 2)),
            condition: None,
        }
    } else if word & 0xff00_0010 == 0x5400_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
            condition: Some(Condition::A64((word & 15) as u8)),
        }
    } else if word & 0x7e00_0000 == 0x3400_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
            condition: Some(Condition::Zero {
                register: rt,
                width: if word >> 31 != 0 {
                    Width::Double
                } else {
                    Width::Word
                },
                nonzero: word & (1 << 24) != 0,
            }),
        }
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x3fff, 14, 2)),
            condition: Some(Condition::Bit {
                register: rt,
                bit: (((word >> 19) & 31) | ((word >> 26) & 32)) as u8,
                nonzero: word & (1 << 24) != 0,
            }),
        }
    } else if matches!(word & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000) {
        Operation::Exit {
            kind: if word & 0x0040_0000 != 0 {
                ExitKind::Return
            } else if word & 0x0020_0000 != 0 {
                ExitKind::Call
            } else {
                ExitKind::Jump
            },
            target: Value::Register(rn),
            condition: None,
        }
    } else if word & 0xffe0_001f == 0xd400_0001 {
        Operation::Exit {
            kind: ExitKind::Syscall,
            target: Value::Immediate(pc + 4),
            condition: None,
        }
    } else if let Some(operation) = system::decode(word, pc, features) {
        operation
    } else if matches!(word & !31, 0xd53b_d040 | 0xd53b_d060) {
        Operation::TlsRead {
            destination: rt,
            slot: if word & 0x20 == 0 {
                Tls::Tpidr
            } else {
                Tls::TpidrReadOnly
            },
        }
    } else if word & !31 == 0xd51b_d040 {
        Operation::TlsWrite {
            source: rt,
            slot: Tls::Tpidr,
        }
    } else if word & 0x1f00_0000 == 0x1000_0000 {
        let immediate = (((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3);
        let value = if word >> 31 != 0 {
            target(pc & !4095, immediate, 21, 12)
        } else {
            target(pc, immediate, 21, 0)
        };
        Operation::Move {
            destination: rt,
            source: Value::GuestPc(value),
            width: Width::Double,
        }
    } else if word & 0x1f80_0000 == 0x1100_0000 {
        let set_flags = word & (1 << 29) != 0;
        Operation::Binary {
            kind: if word & (1 << 30) == 0 {
                Binary::Add
            } else {
                Binary::Sub
            },
            destination: Some(BinaryDestination::Register(if set_flags {
                rt
            } else {
                base(word)
            })),
            left: Operand::Value(Value::Register(base(word >> 5))),
            right: Operand::Value(Value::Immediate(
                u64::from((word >> 10) & 4095) << if word & (1 << 22) != 0 { 12 } else { 0 },
            )),
            width: if word >> 31 == 0 {
                Width::Word
            } else {
                Width::Double
            },
            flags: if set_flags {
                Flags::A64
            } else {
                Flags::Preserve
            },
        }
    } else if let Some(operation) = memory::decode(word, pc, features)? {
        operation
    } else if let Some(operation) = pair::decode(word, pc)? {
        operation
    } else if let Some(operation) = simd::decode(word, pc)? {
        operation
    } else if let Some(operation) = structure::decode(word, pc)? {
        operation
    } else {
        data::decode(word, pc)?
    };
    Ok(Instruction {
        pc,
        length: 4,
        x64_isa: X64Isa::Base,
        operation,
    })
}
