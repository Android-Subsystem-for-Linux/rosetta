//! x64整数SIMD数据操作；MMX与AVX不借此入口回退。
use super::*;
use yaxpeax_x86::long_mode::register_class;

impl X64 {
    pub(super) fn vector_shift(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::PSLLW => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
            Opcode::PSLLD => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Word,
            },
            Opcode::PSLLQ => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Double,
            },
            Opcode::PSRLW => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Half,
            },
            Opcode::PSRLD => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Word,
            },
            Opcode::PSRLQ => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Double,
            },
            Opcode::PSRAW => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Half,
            },
            Opcode::PSRAD => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Word,
            },
            Opcode::PSLLDQ => VectorShift::Bytes { left: true },
            Opcode::PSRLDQ => VectorShift::Bytes { left: false },
            Opcode::VPSLLVD => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Word,
            },
            Opcode::VPSLLVQ => VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Double,
            },
            Opcode::VPSRLVD => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Word,
            },
            Opcode::VPSRLVQ => VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Double,
            },
            Opcode::VPSRAVD => VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Word,
            },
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
            wide: self.instruction.prefixes.rex().is_some_and(|rex| rex.w()),
            address: self.address(0, true)?,
        })
    }

    pub(super) fn vector_compare(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::UCOMISS | Opcode::UCOMISD => VectorCompare::Unordered,
            Opcode::COMISS | Opcode::COMISD => VectorCompare::Ordered,
            _ => return Err(self.unsupported()),
        };
        let width = if matches!(self.vector.opcode, Opcode::UCOMISS | Opcode::COMISS) {
            Width::Word
        } else {
            Width::Double
        };
        let right = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::Compare {
            kind,
            left: self.xmm(0)?,
            right,
            width,
        }))
    }

    pub(super) fn vector_predicate(&self) -> Result<Operation, DecodeError> {
        let scalar = matches!(self.vector.opcode, Opcode::CMPSS | Opcode::CMPSD);
        let width = if matches!(self.vector.opcode, Opcode::CMPSS | Opcode::CMPPS) {
            Width::Word
        } else {
            Width::Double
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        if !self.vector.vex && control >= 8 {
            return Err(self.unsupported());
        }
        let Some(kind) = VectorPredicate::from_control(control as u8) else {
            return Err(self.unsupported());
        };
        let right = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::Predicate {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right,
            width,
            scalar,
        }))
    }

    pub(super) fn vector_minmax(&self) -> Result<Operation, DecodeError> {
        let single = matches!(self.vector.opcode, Opcode::MINSS | Opcode::MAXSS);
        let right = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::MinMax {
            minimum: matches!(self.vector.opcode, Opcode::MINSS | Opcode::MINSD),
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right,
            width: if single { Width::Word } else { Width::Double },
        }))
    }

    pub(super) fn vector_convert(&self) -> Result<Operation, DecodeError> {
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        let (from, to) = match self.vector.opcode {
            Opcode::CVTSS2SD => (Width::Word, Width::Double),
            Opcode::CVTSD2SS => (Width::Double, Width::Word),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Convert {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            source,
            from,
            to,
        }))
    }

    pub(super) fn vector_from_integer(&self) -> Result<Operation, DecodeError> {
        let to = match self.vector.opcode {
            Opcode::CVTSI2SS => Width::Word,
            Opcode::CVTSI2SD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::FromInteger {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            source: self.operand(self.vector.right)?,
            from: self.width(self.vector.right)?,
            to,
        }))
    }

    pub(super) fn vector_to_integer(&self) -> Result<Operation, DecodeError> {
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        let (from, truncate) = match self.vector.opcode {
            Opcode::CVTSD2SI => (Width::Double, false),
            Opcode::CVTSS2SI => (Width::Word, false),
            Opcode::CVTTSD2SI => (Width::Double, true),
            Opcode::CVTTSS2SI => (Width::Word, true),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::ToInteger {
            destination: self.destination()?,
            source,
            from,
            width: self.width(0)?,
            truncate,
        }))
    }

    pub(super) fn vector_to_packed_integer(&self) -> Result<Operation, DecodeError> {
        let (from, truncate) = match self.vector.opcode {
            Opcode::CVTPS2DQ => (Width::Word, false),
            Opcode::CVTTPS2DQ => (Width::Word, true),
            Opcode::CVTPD2DQ => (Width::Double, false),
            Opcode::CVTTPD2DQ => (Width::Double, true),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::ToPackedInteger {
            destination: self.xmm(0)?,
            source: self.vector_source(self.vector.right)?,
            from,
            truncate,
        }))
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
        match self.instruction.operand(index) {
            DecodedOperand::Register { reg }
                if ((reg.class() == register_class::X
                    || (self.vector.wide && reg.class() == register_class::Y))
                    && reg.num() < 16)
                    || (reg.class() == register_class::MM && reg.num() < 8) =>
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
            ordering: Ordering::X64Tso,
            aligned,
        })
    }

    pub(super) fn vector_scalar(&self) -> Result<Operation, DecodeError> {
        let xmm_destination = matches!(self.instruction.operand(0), DecodedOperand::Register { reg } if reg.class() == register_class::X);
        let xmm_source = matches!(self.instruction.operand(self.vector.right), DecodedOperand::Register { reg } if reg.class() == register_class::X);
        let rex_w = if self.vector.vex {
            self.instruction.prefixes.vex().is_some_and(|vex| vex.w())
        } else {
            self.instruction.prefixes.rex().is_some_and(|rex| rex.w())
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
            let Value::Register(source) = self.value(self.vector.right)? else {
                return Err(self.unsupported());
            };
            Ok(Operation::Vector(VectorOp::FromGeneral {
                destination,
                source,
                width,
            }))
        } else {
            Ok(Operation::Vector(VectorOp::ToGeneral {
                destination: self.destination()?,
                source: self.xmm(self.vector.right)?,
                width,
            }))
        }
    }

    // 指令到运算的单一译码表按编码族保留在一起，避免多处分派同一Opcode。
    pub(super) fn vector_fp_binary(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::ADDPS | Opcode::ADDPD | Opcode::ADDSS | Opcode::ADDSD => VectorFpBinary::Add,
            Opcode::SUBPS | Opcode::SUBPD | Opcode::SUBSS | Opcode::SUBSD => VectorFpBinary::Sub,
            Opcode::MULPS | Opcode::MULPD | Opcode::MULSS | Opcode::MULSD => VectorFpBinary::Mul,
            Opcode::DIVPS | Opcode::DIVPD | Opcode::DIVSS | Opcode::DIVSD => VectorFpBinary::Div,
            Opcode::MINPS | Opcode::MINPD => VectorFpBinary::Min,
            Opcode::MAXPS | Opcode::MAXPD => VectorFpBinary::Max,
            Opcode::HADDPS | Opcode::HADDPD => VectorFpBinary::HorizontalAdd,
            Opcode::HSUBPS | Opcode::HSUBPD => VectorFpBinary::HorizontalSub,
            Opcode::ADDSUBPS | Opcode::ADDSUBPD => VectorFpBinary::AddSub,
            _ => return Err(self.unsupported()),
        };
        let scalar = matches!(
            self.vector.opcode,
            Opcode::ADDSS
                | Opcode::ADDSD
                | Opcode::SUBSS
                | Opcode::SUBSD
                | Opcode::MULSS
                | Opcode::MULSD
                | Opcode::DIVSS
                | Opcode::DIVSD
        );
        let single = matches!(
            self.vector.opcode,
            Opcode::ADDPS
                | Opcode::ADDSS
                | Opcode::SUBPS
                | Opcode::SUBSS
                | Opcode::MULPS
                | Opcode::MULSS
                | Opcode::DIVPS
                | Opcode::DIVSS
                | Opcode::MINPS
                | Opcode::MAXPS
                | Opcode::HADDPS
                | Opcode::HSUBPS
                | Opcode::ADDSUBPS
        );
        let right = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: !scalar,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::FpBinary {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right,
            width: if single { Width::Word } else { Width::Double },
            scalar,
        }))
    }

    pub(super) fn vector_insert_general(&self) -> Result<Operation, DecodeError> {
        let (width, mask) = match self.vector.opcode {
            Opcode::PINSRB => (Width::Byte, 15),
            Opcode::PINSRW => (Width::Half, 7),
            Opcode::PINSRD => (Width::Word, 3),
            Opcode::PINSRQ => (Width::Double, 1),
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            Operand::Memory(self.address(self.vector.right, true)?)
        } else {
            // yaxpeax 2.2 将 PINSR 的通用寄存器源标成 X bank；num 是实际 GPR 编号。
            let DecodedOperand::Register { reg } = self.instruction.operand(self.vector.right)
            else {
                return Err(self.unsupported());
            };
            if reg.num() >= 16 {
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
            Opcode::PEXTRD => (Width::Word, 3),
            Opcode::PEXTRQ => (Width::Double, 1),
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

    pub(super) fn vector_fp_unary(&self) -> Result<Operation, DecodeError> {
        let opcode = self.vector.opcode;
        let kind = match opcode {
            Opcode::SQRTPS => VectorFpUnary::SquareRoot(Width::Word),
            Opcode::SQRTPD => VectorFpUnary::SquareRoot(Width::Double),
            Opcode::SQRTSS => VectorFpUnary::ScalarSquareRoot(Width::Word),
            Opcode::SQRTSD => VectorFpUnary::ScalarSquareRoot(Width::Double),
            Opcode::RCPPS => VectorFpUnary::Reciprocal,
            _ => return Err(self.unsupported()),
        };
        let scalar = matches!(opcode, Opcode::SQRTSS | Opcode::SQRTSD);
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: !scalar,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::FpUnary {
            kind,
            destination: self.xmm(0)?,
            left: if scalar {
                self.xmm(self.vector.left)?
            } else {
                self.xmm(0)?
            },
            source,
        }))
    }

    pub(super) fn vector_select(&self) -> Result<Operation, DecodeError> {
        let width = match self.vector.opcode {
            Opcode::PBLENDVB => Width::Byte,
            Opcode::BLENDVPS => Width::Word,
            Opcode::BLENDVPD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        let mask = if self.vector.vex { self.xmm(3)? } else { 0 };
        Ok(Operation::Vector(VectorOp::Select {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
            mask,
            width,
        }))
    }

    pub(super) fn vector_test(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::Vector(VectorOp::Test {
            left: self.xmm(0)?,
            right: self.vector_source(self.vector.right)?,
        }))
    }

    pub(super) fn vector_widen(&self) -> Result<Operation, DecodeError> {
        let signed = matches!(
            self.vector.opcode,
            Opcode::PMOVSXBW
                | Opcode::PMOVSXBD
                | Opcode::PMOVSXBQ
                | Opcode::PMOVSXWD
                | Opcode::PMOVSXWQ
                | Opcode::PMOVSXDQ
        );
        let (from, to) = match self.vector.opcode {
            Opcode::PMOVSXBW | Opcode::PMOVZXBW => (Width::Byte, Width::Half),
            Opcode::PMOVSXBD | Opcode::PMOVZXBD => (Width::Byte, Width::Word),
            Opcode::PMOVSXBQ | Opcode::PMOVZXBQ => (Width::Byte, Width::Double),
            Opcode::PMOVSXWD | Opcode::PMOVZXWD => (Width::Half, Width::Word),
            Opcode::PMOVSXWQ | Opcode::PMOVZXWQ => (Width::Half, Width::Double),
            Opcode::PMOVSXDQ | Opcode::PMOVZXDQ => (Width::Word, Width::Double),
            _ => return Err(self.unsupported()),
        };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::Widen {
            destination: self.xmm(0)?,
            source,
            from,
            to,
            signed,
        }))
    }

    pub(super) fn vector_round(&self) -> Result<Operation, DecodeError> {
        let (width, scalar) = match self.vector.opcode {
            Opcode::ROUNDPS => (Width::Word, false),
            Opcode::ROUNDPD => (Width::Double, false),
            Opcode::ROUNDSS => (Width::Word, true),
            Opcode::ROUNDSD => (Width::Double, true),
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: !scalar,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::Round {
            destination: self.xmm(0)?,
            left: if scalar {
                self.xmm(self.vector.left)?
            } else {
                self.xmm(0)?
            },
            source,
            width,
            scalar,
            control: control as u8,
        }))
    }

    pub(super) fn vector_dot_product(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::Vector(VectorOp::DotProduct {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
            control: control as u8,
        }))
    }

    pub(super) fn vector_immediate_binary(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let kind = match self.vector.opcode {
            Opcode::PBLENDW => VectorBinary::BlendImmediate {
                width: Width::Half,
                control: control as u8,
            },
            Opcode::BLENDPS | Opcode::VPBLENDD => VectorBinary::BlendImmediate {
                width: Width::Word,
                control: control as u8,
            },
            Opcode::BLENDPD => VectorBinary::BlendImmediate {
                width: Width::Double,
                control: control as u8,
            },
            Opcode::PALIGNR => VectorBinary::Align(control as u8),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
        }))
    }

    pub(super) fn vector_unary(&self) -> Result<Operation, DecodeError> {
        let kind = match self.vector.opcode {
            Opcode::PABSB => VectorUnary::Abs(Width::Byte),
            Opcode::PABSW => VectorUnary::Abs(Width::Half),
            Opcode::PABSD => VectorUnary::Abs(Width::Word),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::Vector(VectorOp::Unary {
            kind,
            destination: self.xmm(0)?,
            source: self.vector_source(self.vector.right)?,
        }))
    }

    pub(super) fn vector_binary(&self) -> Result<Operation, DecodeError> {
        let destination = self.xmm(0)?;
        let kind = match self.vector.opcode {
            Opcode::PAND | Opcode::ANDPS | Opcode::ANDPD => VectorBinary::And,
            Opcode::PANDN | Opcode::ANDNPS | Opcode::ANDNPD => VectorBinary::AndNot,
            Opcode::POR | Opcode::ORPS | Opcode::ORPD => VectorBinary::Or,
            Opcode::PXOR | Opcode::XORPS | Opcode::XORPD => VectorBinary::Xor,
            Opcode::PSHUFB => VectorBinary::ShuffleBytes,
            Opcode::PACKSSWB => VectorBinary::Pack {
                to: Width::Byte,
                unsigned: false,
            },
            Opcode::PACKSSDW => VectorBinary::Pack {
                to: Width::Half,
                unsigned: false,
            },
            Opcode::PACKUSWB => VectorBinary::Pack {
                to: Width::Byte,
                unsigned: true,
            },
            Opcode::PACKUSDW => VectorBinary::Pack {
                to: Width::Half,
                unsigned: true,
            },
            Opcode::PADDUSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: false,
            },
            Opcode::PADDUSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: false,
                subtract: false,
            },
            Opcode::PSUBUSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: true,
            },
            Opcode::PSUBUSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: false,
                subtract: true,
            },
            Opcode::PADDSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: false,
            },
            Opcode::PADDSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: true,
                subtract: false,
            },
            Opcode::PSUBSB => VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: true,
            },
            Opcode::PSUBSW => VectorBinary::Saturating {
                width: Width::Half,
                signed: true,
                subtract: true,
            },
            Opcode::PAVGB => VectorBinary::RoundedAverage(Width::Byte),
            Opcode::PAVGW => VectorBinary::RoundedAverage(Width::Half),
            Opcode::PSADBW => VectorBinary::SumAbsoluteDifference,
            Opcode::UNPCKLPS => VectorBinary::Interleave {
                width: Width::Word,
                high: false,
            },
            Opcode::UNPCKHPS => VectorBinary::Interleave {
                width: Width::Word,
                high: true,
            },
            Opcode::UNPCKLPD => VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
            Opcode::UNPCKHPD => VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
            Opcode::PMINSB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: true,
                maximum: false,
            },
            Opcode::PMINSW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: true,
                maximum: false,
            },
            Opcode::PMINSD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: true,
                maximum: false,
            },
            Opcode::PMINUB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: false,
                maximum: false,
            },
            Opcode::PMINUW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: false,
                maximum: false,
            },
            Opcode::PMINUD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: false,
                maximum: false,
            },
            Opcode::PMAXSB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXSW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXSD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: true,
                maximum: true,
            },
            Opcode::PMAXUB => VectorBinary::LaneMinMax {
                width: Width::Byte,
                signed: false,
                maximum: true,
            },
            Opcode::PMAXUW => VectorBinary::LaneMinMax {
                width: Width::Half,
                signed: false,
                maximum: true,
            },
            Opcode::PMAXUD => VectorBinary::LaneMinMax {
                width: Width::Word,
                signed: false,
                maximum: true,
            },
            Opcode::PHADDW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: false,
            },
            Opcode::PHADDD => VectorBinary::Horizontal {
                width: Width::Word,
                subtract: false,
                saturating: false,
            },
            Opcode::PHADDSW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: true,
            },
            Opcode::PHSUBW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: false,
            },
            Opcode::PHSUBD => VectorBinary::Horizontal {
                width: Width::Word,
                subtract: true,
                saturating: false,
            },
            Opcode::PHSUBSW => VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: true,
            },
            Opcode::PSIGNB => VectorBinary::Sign(Width::Byte),
            Opcode::PSIGNW => VectorBinary::Sign(Width::Half),
            Opcode::PSIGND => VectorBinary::Sign(Width::Word),
            Opcode::PMULHRSW => VectorBinary::Multiply(VectorMultiply::RoundedHighSigned16),
            Opcode::PMADDUBSW => {
                VectorBinary::Multiply(VectorMultiply::PairAddUnsignedSigned8Saturating)
            }
            Opcode::PADDB => VectorBinary::Add(Width::Byte),
            Opcode::PADDW => VectorBinary::Add(Width::Half),
            Opcode::PADDD => VectorBinary::Add(Width::Word),
            Opcode::PADDQ => VectorBinary::Add(Width::Double),
            Opcode::PSUBB => VectorBinary::Sub(Width::Byte),
            Opcode::PSUBW => VectorBinary::Sub(Width::Half),
            Opcode::PSUBD => VectorBinary::Sub(Width::Word),
            Opcode::PSUBQ => VectorBinary::Sub(Width::Double),
            Opcode::PMULLW => VectorBinary::Multiply(VectorMultiply::Low16),
            Opcode::PMULLD => VectorBinary::Multiply(VectorMultiply::Low32),
            Opcode::PMULHW => VectorBinary::Multiply(VectorMultiply::HighSigned16),
            Opcode::PMULHUW => VectorBinary::Multiply(VectorMultiply::HighUnsigned16),
            Opcode::PMULDQ => VectorBinary::Multiply(VectorMultiply::EvenSigned32),
            Opcode::PMULUDQ => VectorBinary::Multiply(VectorMultiply::EvenUnsigned32),
            Opcode::PMADDWD => VectorBinary::Multiply(VectorMultiply::PairAddSigned16),
            Opcode::PCMPEQB => VectorBinary::Equal(Width::Byte),
            Opcode::PCMPEQW => VectorBinary::Equal(Width::Half),
            Opcode::PCMPEQD => VectorBinary::Equal(Width::Word),
            Opcode::PCMPEQQ => VectorBinary::Equal(Width::Double),
            Opcode::PCMPGTB => VectorBinary::GreaterSigned(Width::Byte),
            Opcode::PCMPGTW => VectorBinary::GreaterSigned(Width::Half),
            Opcode::PCMPGTD => VectorBinary::GreaterSigned(Width::Word),
            Opcode::PCMPGTQ => VectorBinary::GreaterSigned(Width::Double),
            Opcode::PUNPCKLBW => VectorBinary::Interleave {
                width: Width::Byte,
                high: false,
            },
            Opcode::PUNPCKLWD => VectorBinary::Interleave {
                width: Width::Half,
                high: false,
            },
            Opcode::PUNPCKLDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: false,
            },
            Opcode::PUNPCKLQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
            Opcode::PUNPCKHBW => VectorBinary::Interleave {
                width: Width::Byte,
                high: true,
            },
            Opcode::PUNPCKHWD => VectorBinary::Interleave {
                width: Width::Half,
                high: true,
            },
            Opcode::PUNPCKHDQ => VectorBinary::Interleave {
                width: Width::Word,
                high: true,
            },
            Opcode::PUNPCKHQDQ => VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
            _ => return Err(self.unsupported()),
        };
        let right = self.vector_source(self.vector.right)?;
        Ok(Operation::Vector(VectorOp::Binary {
            kind,
            destination,
            left: self.xmm(self.vector.left)?,
            right,
        }))
    }

    pub(super) fn vector_source(&self, index: u8) -> Result<VectorSource, DecodeError> {
        Ok(if self.instruction.operand(index).is_memory() {
            VectorSource::Memory {
                address: self.address(index, true)?,
                aligned: !self.mmx_present(),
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
            Opcode::SHUFPS => VectorShuffle::PackedSingles,
            Opcode::SHUFPD => VectorShuffle::PackedDoubles,
            _ => return Err(self.unsupported()),
        };
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let left = if self.vector.vex {
            self.xmm(self.vector.left)?
        } else {
            self.xmm(0)?
        };
        Ok(Operation::Vector(VectorOp::Shuffle {
            kind,
            destination: self.xmm(0)?,
            left,
            source: self.vector_source(self.vector.right)?,
            control: control as u8,
        }))
    }
}
