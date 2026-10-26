//! Advanced SIMD/FP 单寄存器、成对及 literal 访存；结构访存见 structure.rs。

use super::{DecodeError, address_index, base, immediate_address, offset, target};
use crate::{ir::*, source::Isa};

fn width(scale: u32) -> SimdWidth {
    match scale {
        0 => SimdWidth::Byte,
        1 => SimdWidth::Half,
        2 => SimdWidth::Word,
        3 => SimdWidth::Double,
        4 => SimdWidth::Quad,
        _ => unreachable!("validated SIMD transfer scale"),
    }
}

pub(super) fn decode(word: u32, pc: u64) -> Result<Option<Operation>, DecodeError> {
    let invalid = || DecodeError::Invalid { isa: Isa::A64, pc };
    let rt = (word & 31) as u8;
    let operation = if word & 0x3f00_0000 == 0x1c00_0000 {
        let opc = word >> 30;
        if opc == 3 {
            return Err(invalid());
        }
        Operation::SimdMemory {
            direction: MemoryDirection::Load,
            registers: SimdRegisters::Single(rt),
            address: MemoryAddress::Offset(offset(
                Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
                0,
            )),
            width: width(opc + 2),
            ordering: Ordering::A64,
            aligned: false,
        }
    } else if word & 0x3e00_0000 == 0x2c00_0000 {
        let opc = word >> 30;
        if opc == 3 {
            return Err(invalid());
        }
        let mode = (word >> 23) & 3;
        let load = word & (1 << 22) != 0;
        if mode == 0 {
            return Err(DecodeError::Unsupported {
                isa: Isa::A64,
                pc,
                detail: if load { "SIMD LDNP" } else { "SIMD STNP" }.into(),
            });
        }
        let rt2 = ((word >> 10) & 31) as u8;
        // Q31 是普通 SIMD 寄存器；t==t2 同样选择 LDPOVERLAP 的 UNDEF。
        if load && rt == rt2 {
            return Err(invalid());
        }
        let signed = (((word >> 15) & 127) as i16) << 9 >> 9;
        let offset_bytes = signed << (opc + 2);
        let index = match mode {
            1 => Some(IndexMode::Post),
            2 => None,
            3 => Some(IndexMode::Pre),
            _ => unreachable!("mode 0 handled above"),
        };
        // SIMD 数据和 GPR base 分属不同寄存器文件，同编号不抑制写回。
        Operation::SimdMemory {
            direction: if load {
                MemoryDirection::Load
            } else {
                MemoryDirection::Store
            },
            registers: SimdRegisters::Pair(rt, rt2),
            address: immediate_address(base(word >> 5), offset_bytes, index),
            width: width(opc + 2),
            ordering: Ordering::A64,
            aligned: false,
        }
    } else if word & 0x3f00_0000 == 0x3d00_0000
        || word & 0x3f20_0000 == 0x3c00_0000
        || word & 0x3f20_0c00 == 0x3c20_0800
    {
        let size = word >> 30;
        let opc = (word >> 22) & 3;
        if opc & 2 != 0 && size != 0 {
            return Err(invalid());
        }
        let scale = if opc & 2 != 0 { 4 } else { size };
        let base = base(word >> 5);
        let address = if word & 0x3f00_0000 == 0x3d00_0000 {
            MemoryAddress::Offset(offset(
                Value::Register(base),
                i64::from((word >> 10) & 4095) << scale,
            ))
        } else if word & (1 << 21) == 0 {
            let signed = (((word >> 12) & 511) as i16) << 7 >> 7;
            let index = match (word >> 10) & 3 {
                0 => None,
                1 => Some(IndexMode::Post),
                3 => Some(IndexMode::Pre),
                _ => return Err(invalid()), // SIMD 没有 LDTR/STTR 形式。
            };
            immediate_address(base, signed, index)
        } else {
            MemoryAddress::Offset(Address {
                index: Some(address_index(word, scale as u8).ok_or_else(invalid)?),
                ..offset(Value::Register(base), 0)
            })
        };
        Operation::SimdMemory {
            direction: if opc & 1 != 0 {
                MemoryDirection::Load
            } else {
                MemoryDirection::Store
            },
            registers: SimdRegisters::Single(rt),
            address,
            width: width(scale),
            ordering: Ordering::A64,
            aligned: false,
        }
    } else {
        return Ok(None);
    };
    Ok(Some(operation))
}
