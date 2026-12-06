//! 通用寄存器与向量之间的位搬运和符号掩码；不改变NZCV或延迟标志记录。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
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

    pub(super) fn vector_insert_general(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        left: u8,
        source: Operand,
        width: Width,
        lane: u8,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        self.vector_index(left)?;
        let bytes = width.bits() / 8;
        if lane >= 16 / bytes {
            return Err(CompileError::Unsupported("vector general insert lane"));
        }
        let memory = matches!(source, Operand::Memory(_));
        let native = match source {
            Operand::Value(value) => self.read(value, 23)?,
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w23, [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w23, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
                }
                23
            }
        };
        let completion = VectorCompletion::InsertGeneral {
            destination,
            left,
            value: Location::Hardware(native),
            width,
            lane,
        };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(completion)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        }
        if left == destination {
            self.vector_insert_general_lane(destination, lane, width, native);
        } else {
            self.vector_move(17, left, SimdWidth::Quad)?;
            self.vector_insert_general_lane(17, lane, width, native);
            self.vector_move(destination, 17, SimdWidth::Quad)?;
        }
        Ok(())
    }

    pub(in crate::backend) fn vector_insert_general_lane(
        &mut self,
        destination: u8,
        lane: u8,
        width: Width,
        source: u8,
    ) {
        let size = width.bits().trailing_zeros() - 3;
        let imm5 = (1 << size) | (u32::from(lane) << (size + 1));
        self.code.push_u32(
            0x4e00_1c00 | (imm5 << 16) | (u32::from(source) << 5) | u32::from(destination),
        );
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
            complete_vector: Some(Box::new(VectorCompletion::Mask {
                destination: Register::Gpr(destination),
                source: source as u8,
                width,
            })),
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
        let destination_word = u32::from(destination);
        let output = if self.vector_state.upper_pass {
            26
        } else {
            destination_word
        };
        self.code.push_u32(0x0e01_3c00 | (16 << 5) | output);
        self.code.push_u32(0x0e11_3c00 | (16 << 5) | 17);
        self.code
            .push_u32(0x2a00_0000 | (17 << 16) | (mask_bits << 10) | (output << 5) | output);
        if self.vector_state.upper_pass {
            let shift = 128 / bits;
            dynasm!(self.code; .arch aarch64; orr X(destination), X(destination), x26, lsl shift);
        }
        Ok(())
    }

    pub(super) fn vector_duplicate(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        kind: VectorDuplicate,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        let (shuffle, control, bytes) = match kind {
            VectorDuplicate::LowDoubles => (VectorShuffle::PackedDoubles, 0, 8),
            VectorDuplicate::EvenWords => (VectorShuffle::PackedSingles, 0xa0, 16),
            VectorDuplicate::OddWords => (VectorShuffle::PackedSingles, 0xf5, 16),
        };
        let memory = matches!(source, VectorSource::Memory { .. });
        let native = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, .. } => {
                let Some(access) = self.vector_access(instruction, address, bytes, false)? else {
                    return Ok(());
                };
                self.vector_load(
                    instruction,
                    if bytes == 8 {
                        SimdWidth::Double
                    } else {
                        SimdWidth::Quad
                    },
                    access,
                );
                16
            }
        };
        let completion = VectorCompletion::Shuffle {
            kind: shuffle,
            destination,
            left: native,
            source: native,
            control,
        };
        if memory {
            self.vector_capture(instruction, completion);
        } else {
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(completion)),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        }
        match kind {
            VectorDuplicate::LowDoubles => {
                self.code
                    .push_u32(0x4e08_0400 | (u32::from(native) << 5) | 17);
            }
            VectorDuplicate::EvenWords => {
                dynasm!(self.code; .arch aarch64; trn1 V(17).S4, V(native).S4, V(native).S4)
            }
            VectorDuplicate::OddWords => {
                dynasm!(self.code; .arch aarch64; trn2 V(17).S4, V(native).S4, V(native).S4)
            }
        }
        self.vector_move(destination, 17, SimdWidth::Quad)
    }

    pub(super) fn vector_broadcast(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: VectorSource,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        self.vector_index(destination)?;
        let source = match source {
            VectorSource::Register(register) => {
                self.vector_index(register)?;
                register
            }
            VectorSource::Memory { address, .. } => {
                let Some(access) =
                    self.vector_access(instruction, address, width.bytes(), false)?
                else {
                    return Ok(());
                };
                self.vector_load(instruction, width, access);
                self.vector_capture(
                    instruction,
                    VectorCompletion::Broadcast {
                        destination,
                        source: 16,
                        width,
                    },
                );
                16
            }
        };
        if width == SimdWidth::Quad {
            self.vector_move(destination, source, width)
        } else {
            let word = 0x4e00_0400 | (u32::from(width.bytes()) << 16);
            self.code
                .push_u32(word | (u32::from(source) << 5) | u32::from(destination));
            Ok(())
        }
    }
}
