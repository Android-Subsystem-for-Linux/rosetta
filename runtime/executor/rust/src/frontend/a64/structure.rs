//! Advanced SIMD 结构访存的编码类：多结构（LD1–LD4/ST1–ST4）、单 lane 与 LDnR 复制。

use super::{DecodeError, base, register};
use crate::{ir::*, source::Isa};

pub(super) fn decode(word: u32, pc: u64) -> Result<Option<Operation>, DecodeError> {
    if word & 0xbe00_0000 != 0x0c00_0000 {
        return Ok(None);
    }
    let invalid = || DecodeError::Invalid { isa: Isa::A64, pc };
    let single = word & (1 << 24) != 0;
    let post = word & (1 << 23) != 0;
    let load = word & (1 << 22) != 0;
    let rm = (word >> 16) & 31;
    // 无偏移形式的 Rm 字段必须为零；多结构的后索引形式 bit21 必须为零。
    let reserved = match (single, post) {
        (false, false) => (word >> 16) & 63,
        (false, true) => (word >> 21) & 1,
        (true, false) => rm,
        (true, true) => 0,
    };
    if reserved != 0 {
        return Err(invalid());
    }
    let size = (word >> 10) & 3;
    let (count, bytes) = if single {
        let opcode = (word >> 13) & 7;
        let s = (word >> 12) & 1;
        let count = (((opcode & 1) << 1) | ((word >> 21) & 1)) + 1;
        let element = match opcode >> 1 {
            0 => 1,
            1 if size & 1 == 0 => 2,
            2 if size == 0 => 4,
            2 if size == 1 && s == 0 => 8,
            3 if load && s == 0 => 1 << size,
            _ => return Err(invalid()),
        };
        (count, count * element)
    } else {
        // (寄存器数, 每结构元素数)；.1D 排列只允许 LD1/ST1。
        let (count, elements) = match (word >> 12) & 15 {
            0b0000 => (4, 4),
            0b0010 => (4, 1),
            0b0100 => (3, 3),
            0b0110 => (3, 1),
            0b0111 => (1, 1),
            0b1000 => (2, 2),
            0b1010 => (2, 1),
            _ => return Err(invalid()),
        };
        let quad = word & (1 << 30) != 0;
        if elements != 1 && size == 3 && !quad {
            return Err(invalid());
        }
        (count, count * if quad { 16 } else { 8 })
    };
    // Rm=31 是按传输字节数的立即数后索引，不是 XZR。
    let advance = post.then(|| {
        if rm == 31 {
            Value::Immediate(u64::from(bytes))
        } else {
            Value::Register(register(rm))
        }
    });
    Ok(Some(Operation::SimdStructure {
        word,
        direction: if load {
            MemoryDirection::Load
        } else {
            MemoryDirection::Store
        },
        base: base(word >> 5),
        advance,
        first: (word & 31) as u8,
        count: count as u8,
    }))
}
