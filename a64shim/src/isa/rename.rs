//! 编码寄存器重命名。重写前后由解码器核对完整操作数,不把立即数字段
//! 猜成寄存器字段。特别保留 SP/ZR、SIMD 与 CASP 连续偶数寄存器语义。
#![forbid(unsafe_code)]

use super::Reg;
use yaxpeax_arm::armv8::a64::{Instruction, Operand};

#[derive(Debug, thiserror::Error)]
pub enum RenameError {
    #[error("寄存器重命名前后不是同一条 A64 指令")]
    Shape,
    #[error("CASP 重命名必须保持偶数首寄存器和连续寄存器对")]
    Pair,
}

fn decode(word: u32) -> Result<Instruction, RenameError> {
    super::decode_raw(word).map_err(|_| RenameError::Shape)
}

fn map_operand(operand: Operand, map: &[Reg; 32]) -> Result<Operand, RenameError> {
    let m = |r: u16| u16::from(map[r as usize].index());
    Ok(match operand {
        Operand::Register(size, r) => Operand::Register(size, m(r)),
        Operand::RegisterOrSP(size, r) => {
            Operand::RegisterOrSP(size, if r == 31 { 31 } else { m(r) })
        }
        Operand::RegisterPair(size, r) => {
            let first = m(r);
            if first & 1 != 0 || (r < 30 && m(r + 1) != first + 1) {
                return Err(RenameError::Pair);
            }
            Operand::RegisterPair(size, first)
        }
        Operand::RegShift(kind, shift, size, r) => Operand::RegShift(kind, shift, size, m(r)),
        Operand::RegRegOffset(n, r, size, kind, shift) => {
            Operand::RegRegOffset(if n == 31 { 31 } else { m(n) }, m(r), size, kind, shift)
        }
        Operand::RegPreIndex(n, offset, writeback) => {
            Operand::RegPreIndex(if n == 31 { 31 } else { m(n) }, offset, writeback)
        }
        Operand::RegPostIndex(n, offset) => {
            Operand::RegPostIndex(if n == 31 { 31 } else { m(n) }, offset)
        }
        Operand::RegPostIndexReg(n, r) => {
            Operand::RegPostIndexReg(if n == 31 { 31 } else { m(n) }, m(r))
        }
        other => other,
    })
}

fn skeleton_operand(operand: Operand) -> Operand {
    match operand {
        Operand::Register(size, _) => Operand::Register(size, 0),
        Operand::RegisterOrSP(size, r) => Operand::RegisterOrSP(size, if r == 31 { 31 } else { 0 }),
        Operand::RegisterPair(size, _) => Operand::RegisterPair(size, 0),
        Operand::RegShift(kind, shift, size, _) => Operand::RegShift(kind, shift, size, 0),
        Operand::RegRegOffset(n, _, size, kind, shift) => {
            Operand::RegRegOffset(if n == 31 { 31 } else { 0 }, 0, size, kind, shift)
        }
        Operand::RegPreIndex(n, offset, writeback) => {
            Operand::RegPreIndex(if n == 31 { 31 } else { 0 }, offset, writeback)
        }
        Operand::RegPostIndex(n, offset) => {
            Operand::RegPostIndex(if n == 31 { 31 } else { 0 }, offset)
        }
        Operand::RegPostIndexReg(n, _) => Operand::RegPostIndexReg(if n == 31 { 31 } else { 0 }, 0),
        other => other,
    }
}

fn same_shape(left: &Instruction, right: &Instruction) -> bool {
    left.opcode == right.opcode
        && left.operands.map(skeleton_operand) == right.operands.map(skeleton_operand)
}

pub fn identity() -> [Reg; 32] {
    core::array::from_fn(|n| Reg::new(n as u8).expect("寄存器索引"))
}

pub fn rename(word: u32, map: &[Reg; 32]) -> Result<u32, RenameError> {
    let original = decode(word)?;
    let mut expected = original;
    for operand in &mut expected.operands {
        *operand = map_operand(*operand, map)?;
    }
    if expected == original {
        return Ok(word);
    }
    let mut result = word;
    for shift in [0, 5, 10, 16] {
        let old = ((word >> shift) & 31) as usize;
        let new = map[old].bits();
        if new == old as u32 {
            continue;
        }
        let candidate = (result & !(31 << shift)) | (new << shift);
        if let Ok(decoded) = decode(candidate) {
            if same_shape(&original, &decoded) {
                result = candidate;
            }
        }
    }
    if decode(result)? != expected {
        return Err(RenameError::Shape);
    }
    Ok(result)
}
