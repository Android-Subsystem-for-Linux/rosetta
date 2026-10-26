//! 共享128位向量发射；寄存器操作直接对应一条NEON，内存提交由memory负责。
mod memory;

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
                let destination = self.vector_index(destination)?;
                let source = self.read(Value::Register(source), 16)?;
                let word = match width {
                    Width::Word => 0x1e27_0000,
                    Width::Double => 0x9e67_0000,
                    _ => return Err(CompileError::Unsupported("GPR to vector width")),
                };
                self.code
                    .push_u32(word | (u32::from(source) << 5) | destination);
            }
            VectorOp::ToGeneral {
                destination,
                source,
                width,
            } => {
                let source = self.vector_index(source)?;
                let word = match width {
                    Width::Word => 0x1e26_0000,
                    Width::Double => 0x9e66_0000,
                    _ => return Err(CompileError::Unsupported("vector to GPR width")),
                };
                let native = match destination {
                    Register::Gpr(index)
                        if index < if self.isa == Isa::X64 { 16 } else { 31 }
                            && !Self::reserved(index)
                            && self.aliased(destination).is_none() =>
                    {
                        index
                    }
                    _ => 16,
                };
                self.code.push_u32(word | (source << 5) | u32::from(native));
                if native == 16 {
                    self.memory_checkpoint(
                        instruction,
                        &[crate::recovery::Binding {
                            register: destination,
                            location: crate::recovery::Location::Hardware(16),
                        }],
                    );
                    self.write(destination, 16, width)?;
                }
            }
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
                let layout = self.layout(Layout {
                    complete_vector: Some(VectorCompletion::Binary {
                        kind,
                        destination,
                        left,
                        right: 16,
                    }),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                16
            }
        };
        self.vector_binary_word(kind, destination, left, right);
        Ok(())
    }

    fn vector_binary_word(&mut self, kind: VectorBinary, destination: u8, left: u8, right: u8) {
        let (left, right) = if kind == VectorBinary::AndNot {
            (right, left)
        } else {
            (left, right)
        };
        let word = match kind {
            VectorBinary::And => 0x4e20_1c00,
            VectorBinary::AndNot => 0x4e60_1c00,
            VectorBinary::Or => 0x4ea0_1c00,
            VectorBinary::Xor => 0x6e20_1c00,
            VectorBinary::Add(width) | VectorBinary::Sub(width) => {
                let size = width.bits().trailing_zeros() - 3;
                (if matches!(kind, VectorBinary::Add(_)) {
                    0x4e20_8400
                } else {
                    0x6e20_8400
                }) | (size << 22)
            }
        };
        self.code.push_u32(
            word | (u32::from(right) << 16) | (u32::from(left) << 5) | u32::from(destination),
        );
    }
}
