//! A64 整数单寄存器访存；编码字段保留其寻址和扩展语义。

mod atomic;
mod exclusive;
mod rmw;

use super::{DecodeError, address_index, base, immediate_address, offset, register, target};
use crate::{ir::*, source::Isa, target::A64Features};

/// 整数访存编码 bits 31:30 的 size 字段。
fn size_width(word: u32) -> Width {
    match word >> 30 {
        0 => Width::Byte,
        1 => Width::Half,
        2 => Width::Word,
        _ => Width::Double,
    }
}

pub(super) fn decode(
    word: u32,
    pc: u64,
    features: A64Features,
) -> Result<Option<Operation>, DecodeError> {
    if let Some(operation) = atomic::decode(word, pc, features) {
        return Ok(Some(operation));
    }
    if let Some(operation) = rmw::decode(word, pc, features) {
        return Ok(Some(operation));
    }
    if let Some(operation) = exclusive::decode(word, pc)? {
        return Ok(Some(operation));
    }
    if word & (1 << 26) != 0 {
        return Ok(None); // SIMD 访存不属于整数单寄存器编码。
    }
    let invalid = || DecodeError::Invalid { isa: Isa::A64, pc };
    let unsupported = || DecodeError::Unsupported {
        isa: Isa::A64,
        pc,
        detail: format!("整数访存编码 {word:08x}"),
    };
    let rt = register(word);
    let size = word >> 30;
    let opc = (word >> 22) & 3;
    let width = size_width(word);
    if word & 0x3b00_0000 == 0x1800_0000 {
        let opc = word >> 30;
        let address = offset(
            Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
            0,
        );
        return Ok(Some(if opc == 3 {
            Operation::Prefetch {
                address,
                hint: (word & 31) as u8,
            }
        } else {
            Operation::Load {
                destination: rt,
                address: MemoryAddress::Offset(address),
                width: if opc == 1 { Width::Double } else { Width::Word },
                extension: if opc == 2 {
                    LoadExtension::Sign(Width::Double)
                } else {
                    LoadExtension::Zero
                },
                ordering: Ordering::A64,
            }
        }));
    }
    let base = base(word >> 5);
    let mut address = if word & 0x3b00_0000 == 0x3900_0000 {
        MemoryAddress::Offset(offset(
            Value::Register(base),
            i64::from((word >> 10) & 4095) << size,
        ))
    } else if word & 0x3b20_0000 == 0x3800_0000 {
        let immediate = (((word >> 12) & 511) as i16) << 7 >> 7;
        let mode = (word >> 10) & 3;
        match mode {
            0 => immediate_address(base, immediate, None),
            1 => immediate_address(base, immediate, Some(IndexMode::Post)),
            3 => immediate_address(base, immediate, Some(IndexMode::Pre)),
            _ => return Err(unsupported()), // LDTR/STTR 的非特权访问尚未实现。
        }
    } else if word & 0x3b20_0c00 == 0x3820_0800 {
        MemoryAddress::Offset(Address {
            index: Some(address_index(word, size as u8).ok_or_else(invalid)?),
            ..offset(Value::Register(base), 0)
        })
    } else {
        return Ok(None);
    };
    if size == 3 && opc == 2 {
        let MemoryAddress::Offset(address) = address else {
            return Err(invalid()); // PRFM/PRFUM 没有基址写回形式。
        };
        return Ok(Some(Operation::Prefetch {
            address,
            hint: (word & 31) as u8,
        }));
    }
    let extension = match (size, opc) {
        (_, 0 | 1) => LoadExtension::Zero,
        (0..=2, 2) => LoadExtension::Sign(Width::Double),
        (0..=1, 3) => LoadExtension::Sign(Width::Word),
        _ => return Err(invalid()),
    };
    if opc == 0 {
        return Ok(Some(Operation::Store {
            source: Value::Register(rt),
            address,
            width,
            ordering: Ordering::A64,
        }));
    }
    // WBOVERLAPLD 选择架构允许的 WBSUPPRESS，仍使用原索引有效地址。
    // base31 是 SP、rt31 是 ZR，二者不能按编码编号判为别名。
    if rt == base
        && let MemoryAddress::Indexed {
            base,
            offset: displacement,
            mode,
        } = address
    {
        address = MemoryAddress::Offset(offset(
            Value::Register(base),
            if mode == IndexMode::Pre {
                i64::from(displacement)
            } else {
                0
            },
        ));
    }
    Ok(Some(Operation::Load {
        destination: rt,
        address,
        width,
        extension,
        ordering: Ordering::A64,
    }))
}
