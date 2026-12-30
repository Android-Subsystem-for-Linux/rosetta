//! x86/x64 SIMD 传送、移位、重排、掩码与通用寄存器交互；浮点与打包二元归属子模块。
mod binary;
mod fp;

use super::*;

impl X64 {
    pub(super) fn vector_shift(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::PSLLW => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
            Opcode::PSLLD | Opcode::VPSLLVD => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Word,
            },
            Opcode::PSLLQ | Opcode::VPSLLVQ => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Double,
            },
            Opcode::PSRLW => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Half,
            },
            Opcode::PSRLD | Opcode::VPSRLVD => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Word,
            },
            Opcode::PSRLQ | Opcode::VPSRLVQ => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Double,
            },
            Opcode::PSRAW => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Half,
            },
            Opcode::PSRAD | Opcode::VPSRAVD => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Word,
            },
            Opcode::PSLLDQ => VectorShift::Bytes { left: true },
            Opcode::PSRLDQ => VectorShift::Bytes { left: false },
            _ => return Err(self.unsupported()),
        };
        let count = match self.vector.immediate {
            Some(index) => match self.instruction.operand(index) {
                DecodedOperand::ImmediateU8 { imm } => VectorCount::Immediate(imm),
                DecodedOperand::ImmediateI8 { imm } => VectorCount::Immediate(imm as u8),
                _ => return Err(self.unsupported()),
            },
            None if matches!(kind, VectorShift::Bytes { .. }) => return Err(self.unsupported()),
            None if matches!(
                self.vector.opcode,
                Opcode::VPSLLVD
                    | Opcode::VPSLLVQ
                    | Opcode::VPSRLVD
                    | Opcode::VPSRLVQ
                    | Opcode::VPSRAVD
            ) =>
            {
                VectorCount::Lanes(self.vector_source(self.vector.right)?)
            }
            None => VectorCount::Source(self.vector_source(self.vector.right)?),
        };
        Ok(Operation::Vector(VectorOp::Shift {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            count,
        }))
    }

    pub(super) fn fx_state(&self) -> Result<Operation, DecodeError> {
        if !self.instruction.operand(0).is_memory() {
            return Err(self.unsupported());
        }
        Ok(Operation::X64FxState {
            restore: self.vector.opcode == Opcode::FXRSTOR,
            wide: self.isa == Isa::X64 && self.instruction.prefixes.rex_w(),
            address: self.address(0, true)?,
        })
    }

    pub(super) fn vector_scalar_move(&self) -> Result<Operation, DecodeError> {
        let (width, vector_width) = if self.vector.opcode == Opcode::MOVSS {
            (Width::Word, SimdWidth::Word)
        } else {
            (Width::Double, SimdWidth::Double)
        };
        if self.instruction.operand(0).is_memory() {
            self.vector_memory(MemoryDirection::Store, 1, 0, vector_width, false)
        } else if self.instruction.operand(self.vector.right).is_memory() {
            self.vector_memory(MemoryDirection::Load, 0, 1, vector_width, false)
        } else {
            Ok(Operation::Vector(VectorOp::ScalarInsert {
                destination: self.xmm(0)?,
                left: self.xmm(self.vector.left)?,
                source: self.xmm(self.vector.right)?,
                width,
            }))
        }
    }

    pub(super) fn vector_partial_transfer(&self) -> Result<Operation, DecodeError> {
        let high = matches!(self.vector.opcode, Opcode::MOVHPS | Opcode::MOVHPD);
        let (direction, register, memory) = if self.instruction.operand(0).is_memory() {
            (MemoryDirection::Store, self.vector.right, 0)
        } else if self.instruction.operand(self.vector.right).is_memory() {
            (MemoryDirection::Load, 0, self.vector.right)
        } else {
            let destination_high = self.vector.opcode == Opcode::MOVLHPS;
            return Ok(Operation::Vector(VectorOp::InsertLane {
                destination: self.xmm(0)?,
                left: self.xmm(self.vector.left)?,
                source: self.xmm(self.vector.right)?,
                destination_high,
                source_high: !destination_high,
            }));
        };
        Ok(Operation::Vector(VectorOp::PartialMemory {
            direction,
            register: self.xmm(register)?,
            left: if direction == MemoryDirection::Store {
                register
            } else {
                self.xmm(self.vector.left)?
            },
            address: self.address(memory, true)?,
            high,
        }))
    }

    pub(super) fn xmm(&self, index: u8) -> Result<u8, DecodeError> {
        let max_xmm = if self.isa == Isa::X86 { 8 } else { 16 };
        match self.instruction.operand(index) {
            DecodedOperand::Register { reg }
                if ((reg.class() == RegClass::X
                    || (self.vector.wide && reg.class() == RegClass::Y))
                    && reg.num() < max_xmm)
                    || (reg.class() == RegClass::Mm && reg.num() < 8) =>
            {
                Ok(reg.num())
            }
            _ => Err(self.unsupported()),
        }
    }

    pub(super) fn vector_transfer(&self) -> Result<Operation, DecodeError> {
        let aligned = matches!(
            self.vector.opcode,
            Opcode::MOVDQA
                | Opcode::MOVAPS
                | Opcode::MOVAPD
                | Opcode::MOVNTDQ
                | Opcode::MOVNTDQA
                | Opcode::MOVNTPS
                | Opcode::MOVNTPD
        );
        if matches!(
            self.vector.opcode,
            Opcode::MOVNTDQ | Opcode::MOVNTPS | Opcode::MOVNTPD
        ) && !self.instruction.operand(0).is_memory()
        {
            return Err(self.unsupported());
        }
        if self.vector.opcode == Opcode::MOVNTDQA
            && !self.instruction.operand(self.vector.right).is_memory()
        {
            return Err(self.unsupported());
        }
        if self.vector.opcode == Opcode::LDDQU
            && !self.instruction.operand(self.vector.right).is_memory()
        {
            return Err(DecodeError::Invalid {
                isa: self.isa,
                pc: self.pc,
            });
        }
        if self.instruction.operand(0).is_memory() {
            self.vector_memory(MemoryDirection::Store, 1, 0, SimdWidth::Quad, aligned)
        } else if self.instruction.operand(self.vector.right).is_memory() {
            self.vector_memory(MemoryDirection::Load, 0, 1, SimdWidth::Quad, aligned)
        } else {
            Ok(Operation::Vector(VectorOp::Move {
                destination: self.xmm(0)?,
                source: self.xmm(self.vector.right)?,
                width: SimdWidth::Quad,
            }))
        }
    }

    fn vector_memory(
        &self,
        direction: MemoryDirection,
        register: u8,
        memory: u8,
        width: SimdWidth,
        aligned: bool,
    ) -> Result<Operation, DecodeError> {
        Ok(Operation::SimdMemory {
            direction,
            registers: SimdRegisters::Single(self.xmm(register)?),
            address: MemoryAddress::Offset(self.address(memory, true)?),
            width,
            aligned,
        })
    }

    pub(super) fn vector_scalar(&self) -> Result<Operation, DecodeError> {
        let xmm_destination = matches!(self.instruction.operand(0), DecodedOperand::Register { reg } if reg.class() == RegClass::X);
        let xmm_source = matches!(self.instruction.operand(self.vector.right), DecodedOperand::Register { reg } if reg.class() == RegClass::X);
        let rex_w = if self.isa == Isa::X86 {
            false
        } else if self.vector.vex {
            self.instruction.prefixes.vex_w()
        } else {
            self.instruction.prefixes.rex_w()
        };
        // yaxpeax 2.2把66 0F 6E固定译成MOVQ/r64；该形式实际由REX.W选32/64位。
        // F3 0F 7E及66 0F D6是另一组固定64位形式，不能一并缩为32位。
        let wide = if self.vector.vex {
            self.vector.opcode == Opcode::MOVQ || rex_w
        } else if xmm_destination && !xmm_source && !self.instruction.prefixes.rep() {
            rex_w
        } else {
            self.vector.opcode == Opcode::MOVQ || rex_w
        };
        let (width, vector_width) = if wide {
            (Width::Double, SimdWidth::Double)
        } else {
            (Width::Word, SimdWidth::Word)
        };
        if self.instruction.operand(0).is_memory() {
            return self.vector_memory(MemoryDirection::Store, 1, 0, vector_width, false);
        }
        if self.instruction.operand(self.vector.right).is_memory() {
            return self.vector_memory(MemoryDirection::Load, 0, 1, vector_width, false);
        }
        if xmm_destination {
            let destination = self.xmm(0)?;
            if xmm_source {
                let source = self.xmm(self.vector.right)?;
                return Ok(Operation::Vector(VectorOp::Move {
                    destination,
                    source,
                    width: vector_width,
                }));
            }
            if self.isa == Isa::X86 && width == Width::Double {
                return Err(self.unsupported());
            }
            let Value::Register(source) = self.value(self.vector.right)? else {
                return Err(self.unsupported());
            };
            Ok(Operation::Vector(VectorOp::FromGeneral {
                destination,
                source,
                width,
            }))
        } else {
            if self.isa == Isa::X86 && width == Width::Double {
                return Err(self.unsupported());
            }
            Ok(Operation::Vector(VectorOp::ToGeneral {
                destination: self.destination()?,
                source: self.xmm(self.vector.right)?,
                width,
            }))
        }
    }

    pub(super) fn vector_insert_general(&self) -> Result<Operation, DecodeError> {
        let (width, mask) = match self.vector.opcode {
            Opcode::PINSRB => (Width::Byte, 15),
            Opcode::PINSRW => (Width::Half, 7),
            Opcode::PINSRD => (Width::Word, 3),
            Opcode::PINSRQ if self.isa == Isa::X64 => (Width::Double, 1),
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let max_gpr = if self.isa == Isa::X86 { 8 } else { 16 };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            Operand::Memory(self.address(self.vector.right, true)?)
        } else {
            // yaxpeax 2.2 将 PINSR 的通用寄存器源标成 X bank；num 是实际 GPR 编号。
            let DecodedOperand::Register { reg } = self.instruction.operand(self.vector.right)
            else {
                return Err(self.unsupported());
            };
            if reg.num() >= max_gpr {
                return Err(self.unsupported());
            }
            Operand::Value(Value::Register(Register::Gpr(reg.num())))
        };
        Ok(Operation::Vector(VectorOp::InsertGeneral {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            source,
            width,
            lane: (control as u8) & mask,
        }))
    }

    pub(super) fn vector_extract_general(&self) -> Result<Operation, DecodeError> {
        let (width, mask) = match self.vector.opcode {
            Opcode::PEXTRB => (Width::Byte, 15),
            Opcode::PEXTRW => (Width::Half, 7),
            Opcode::PEXTRD | Opcode::EXTRACTPS => (Width::Word, 3),
            Opcode::PEXTRQ if self.isa == Isa::X64 => (Width::Double, 1),
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::Vector(VectorOp::ExtractGeneral {
            destination: self.operand(0)?,
            source: self.xmm(self.vector.right)?,
            width,
            lane: (control as u8) & mask,
        }))
    }

    pub(super) fn vector_source(&self, index: u8) -> Result<VectorSource, DecodeError> {
        Ok(if self.instruction.operand(index).is_memory() {
            VectorSource::Memory {
                address: self.address(index, true)?,
                aligned: !self.mmx_present() && !self.vector.vex,
            }
        } else {
            VectorSource::Register(self.xmm(index)?)
        })
    }

    pub(super) fn vector_mask(&self) -> Result<Operation, DecodeError> {
        let width = match self.vector.opcode {
            Opcode::PMOVMSKB => Width::Byte,
            Opcode::MOVMSKPS => Width::Word,
            Opcode::MOVMSKPD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Mask {
            destination: self.destination()?,
            source: self.xmm(self.vector.right)?,
            width,
        }))
    }

    pub(super) fn vector_shuffle(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::PSHUFD => VectorShuffle::Dwords,
            Opcode::PSHUFLW => VectorShuffle::LowWords,
            Opcode::PSHUFHW => VectorShuffle::HighWords,
            Opcode::VPERMILPD => VectorShuffle::Qwords,
            Opcode::SHUFPS => VectorShuffle::PackedSingles,
            Opcode::SHUFPD => VectorShuffle::PackedDoubles,
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let destination = self.xmm(0)?;
        let left = if self.vector.vex
            && matches!(
                kind,
                VectorShuffle::PackedSingles | VectorShuffle::PackedDoubles
            ) {
            self.xmm(self.vector.left)?
        } else {
            destination
        };
        Ok(Operation::Vector(VectorOp::Shuffle {
            kind,
            destination,
            left,
            source: self.vector_source(self.vector.right)?,
            control: control as u8,
        }))
    }
}
