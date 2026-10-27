//! 共享128位向量分派与逐元素发射；标量交互、重排和内存提交按职责组织。
mod general;
mod memory;
mod multiply;
mod shift;
mod shuffle;

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Layout, Pc, VectorCompletion},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(super) fn vector(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
        match operation {
            VectorOp::Shift {
                kind,
                destination,
                count,
            } => self.vector_shift(instruction, kind, destination, count)?,
            VectorOp::Move {
                destination,
                source,
                width,
            } => {
                self.vector_index(destination)?;
                self.vector_index(source)?;
                self.vector_move(destination, source, width)?;
            }
            VectorOp::FromGeneral {
                destination,
                source,
                width,
            } => {
                self.vector_from_general(destination, source, width)?;
            }
            VectorOp::ToGeneral {
                destination,
                source,
                width,
            } => {
                self.vector_to_general(instruction, destination, source, width)?;
            }
            VectorOp::Mask {
                destination,
                source,
                width,
            } => self.vector_mask(instruction, destination, source, width)?,
            VectorOp::Shuffle {
                kind,
                destination,
                source,
                control,
            } => self.vector_shuffle(instruction, kind, destination, source, control)?,
            VectorOp::PartialMemory {
                direction,
                register,
                address,
                high,
            } => self.vector_partial_memory(instruction, direction, register, address, high)?,
            VectorOp::Binary {
                kind,
                destination,
                left,
                right,
            } => {
                self.vector_binary(instruction, kind, destination, left, right)?;
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn vector_index(&self, index: u8) -> Result<u32, CompileError> {
        if index >= if self.isa == Isa::X64 { 16 } else { 32 } {
            return Err(CompileError::Register);
        }
        Ok(u32::from(index))
    }

    fn vector_move(
        &mut self,
        destination: u8,
        source: u8,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        let (destination, source) = (u32::from(destination), u32::from(source));
        let word = match width {
            SimdWidth::Quad if destination == source => return Ok(()),
            SimdWidth::Quad => 0x4ea0_1c00 | (source << 16),
            SimdWidth::Double => 0x1e60_4000,
            SimdWidth::Word => 0x1e20_4000,
            _ => return Err(CompileError::Unsupported("vector register move width")),
        };
        self.code.push_u32(word | (source << 5) | destination);
        Ok(())
    }

    fn vector_binary(
        &mut self,
        instruction: &Instruction,
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: VectorSource,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let right = match right {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, aligned } => {
                if !self.vector_address(instruction, address, 16, aligned)? {
                    return Ok(());
                }
                self.vector_load(instruction, SimdWidth::Quad);
                self.vector_capture(
                    instruction,
                    VectorCompletion::Binary {
                        kind,
                        destination,
                        left,
                        right: 16,
                    },
                );
                16
            }
        };
        self.vector_binary_word(kind, destination, left, right)?;
        Ok(())
    }

    fn vector_binary_word(
        &mut self,
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: u8,
    ) -> Result<(), CompileError> {
        let (left, right) = if kind == VectorBinary::AndNot {
            (right, left)
        } else {
            (left, right)
        };
        let word = match kind {
            VectorBinary::Multiply(kind) => {
                return self.vector_multiply(kind, destination, left, right);
            }
            VectorBinary::And => 0x4e20_1c00,
            VectorBinary::AndNot => 0x4e60_1c00,
            VectorBinary::Or => 0x4ea0_1c00,
            VectorBinary::Xor => 0x6e20_1c00,
            VectorBinary::Add(width)
            | VectorBinary::Sub(width)
            | VectorBinary::Equal(width)
            | VectorBinary::GreaterSigned(width)
            | VectorBinary::Interleave { width, .. } => {
                let size = width.bits().trailing_zeros() - 3;
                let opcode = match kind {
                    VectorBinary::Add(_) => 0x4e20_8400,
                    VectorBinary::Sub(_) => 0x6e20_8400,
                    VectorBinary::Equal(_) => 0x6e20_8c00,
                    VectorBinary::GreaterSigned(_) => 0x4e20_3400,
                    VectorBinary::Interleave { high, .. } => {
                        if high {
                            0x4e00_7800
                        } else {
                            0x4e00_3800
                        }
                    }
                    _ => unreachable!("lane operation"),
                };
                opcode | (size << 22)
            }
        };
        self.vector_three_registers(word, destination, left, right);
        Ok(())
    }

    fn vector_three_registers(&mut self, word: u32, destination: u8, left: u8, right: u8) {
        self.code.push_u32(
            word | (u32::from(right) << 16) | (u32::from(left) << 5) | u32::from(destination),
        );
    }
}
