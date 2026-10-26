//! 通用寄存器与向量之间的位搬运和符号掩码；不改变NZCV或延迟标志记录。
use super::*;
use crate::recovery::{Binding, Location};

impl Compiler {
    pub(super) fn vector_from_general(
        &mut self,
        destination: u8,
        source: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        let destination = self.vector_index(destination)?;
        let source = self.read(Value::Register(source), 16)?;
        let word = match width {
            Width::Word => 0x1e27_0000,
            Width::Double => 0x9e67_0000,
            _ => return Err(CompileError::Unsupported("GPR to vector width")),
        };
        self.code
            .push_u32(word | (u32::from(source) << 5) | destination);
        Ok(())
    }

    pub(super) fn vector_to_general(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: u8,
        width: Width,
    ) -> Result<(), CompileError> {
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
                &[Binding {
                    register: destination,
                    location: Location::Hardware(16),
                }],
            );
            self.write(destination, 16, width)?;
        }
        Ok(())
    }

    pub(super) fn vector_mask(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X64 {
            return Err(CompileError::Unsupported(
                "vector mask requires x64 scratch bank",
            ));
        }
        let Register::Gpr(destination @ 0..=15) = destination else {
            return Err(CompileError::Register);
        };
        let source = self.vector_index(source)?;
        let layout = self.layout(Layout {
            complete_vector: Some(VectorCompletion::Mask {
                destination: Register::Gpr(destination),
                source: source as u8,
                width,
            }),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        let bits = u32::from(width.bits());
        self.code
            .push_u32(0x6f00_0400 | ((bits + 1) << 16) | (source << 5) | 16);
        let (mut group, mut mask_bits) = (bits * 2, 1);
        while group <= 64 {
            let shift = group / 2 - mask_bits;
            self.code
                .push_u32(0x6f00_1400 | ((2 * group - shift) << 16) | (16 << 5) | 16);
            mask_bits *= 2;
            group *= 2;
        }
        let destination = u32::from(destination);
        self.code.push_u32(0x0e01_3c00 | (16 << 5) | destination);
        self.code.push_u32(0x0e11_3c00 | (16 << 5) | 17);
        self.code.push_u32(
            0x2a00_0000 | (17 << 16) | (mask_bits << 10) | (destination << 5) | destination,
        );
        Ok(())
    }
}
