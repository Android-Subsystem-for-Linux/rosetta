//! x64 浮点 SIMD 比较、转换、算术、舍入与点积译码。
use super::super::*;

impl X64 {
    pub(in crate::frontend::x64) fn vector_compare(&self) -> Result<Operation, DecodeError> {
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

    pub(in crate::frontend::x64) fn vector_predicate(&self) -> Result<Operation, DecodeError> {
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

    pub(in crate::frontend::x64) fn vector_minmax(&self) -> Result<Operation, DecodeError> {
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

    pub(in crate::frontend::x64) fn vector_convert(&self) -> Result<Operation, DecodeError> {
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

    pub(in crate::frontend::x64) fn vector_from_integer(&self) -> Result<Operation, DecodeError> {
        let to = match self.vector.opcode {
            Opcode::CVTSI2SS => Width::Word,
            Opcode::CVTSI2SD => Width::Double,
            _ => return Err(self.unsupported()),
        };
        let from = self.width(self.vector.right)?;
        if self.isa == Isa::X86 && from == Width::Double {
            return Err(self.unsupported());
        }
        Ok(Operation::Vector(VectorOp::FromInteger {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            source: self.operand(self.vector.right)?,
            from,
            to,
        }))
    }

    pub(in crate::frontend::x64) fn vector_to_integer(&self) -> Result<Operation, DecodeError> {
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
        let width = self.width(0)?;
        if self.isa == Isa::X86 && width == Width::Double {
            return Err(self.unsupported());
        }
        Ok(Operation::Vector(VectorOp::ToInteger {
            destination: self.destination()?,
            source,
            from,
            width,
            truncate,
        }))
    }

    pub(in crate::frontend::x64) fn vector_to_packed_integer(
        &self,
    ) -> Result<Operation, DecodeError> {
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

    // 指令到运算的单一译码表按编码族保留在一起，避免多处分派同一Opcode。
    pub(in crate::frontend::x64) fn vector_fp_binary(&self) -> Result<Operation, DecodeError> {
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
                aligned: !scalar && !self.vector.vex,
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

    pub(in crate::frontend::x64) fn vector_fp_unary(&self) -> Result<Operation, DecodeError> {
        let opcode = self.vector.opcode;
        let kind = match opcode {
            Opcode::SQRTPS => VectorFpUnary::SquareRoot(Width::Word),
            Opcode::SQRTPD => VectorFpUnary::SquareRoot(Width::Double),
            Opcode::SQRTSS => VectorFpUnary::ScalarSquareRoot(Width::Word),
            Opcode::SQRTSD => VectorFpUnary::ScalarSquareRoot(Width::Double),
            Opcode::RCPPS => VectorFpUnary::Reciprocal,
            Opcode::RCPSS => VectorFpUnary::ReciprocalScalar,
            Opcode::RSQRTPS => VectorFpUnary::ReciprocalSquareRoot,
            Opcode::RSQRTSS => VectorFpUnary::ReciprocalSquareRootScalar,
            _ => return Err(self.unsupported()),
        };
        let scalar = matches!(
            opcode,
            Opcode::SQRTSS | Opcode::SQRTSD | Opcode::RCPSS | Opcode::RSQRTSS
        );
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: !scalar && !self.vector.vex,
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

    pub(in crate::frontend::x64) fn vector_round(&self) -> Result<Operation, DecodeError> {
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
                aligned: !scalar && !self.vector.vex,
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

    pub(in crate::frontend::x64) fn vector_dot_product(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let width = if self.vector.opcode == Opcode::DPPD {
            Width::Double
        } else {
            Width::Word
        };
        Ok(Operation::Vector(VectorOp::DotProduct {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            right: self.vector_source(self.vector.right)?,
            width,
            control: control as u8,
        }))
    }

    pub(in crate::frontend::x64) fn vector_insert_float(&self) -> Result<Operation, DecodeError> {
        let Value::Immediate(control) = self.value(self.vector_immediate()?)? else {
            return Err(self.unsupported());
        };
        let source = if self.instruction.operand(self.vector.right).is_memory() {
            VectorSource::Memory {
                address: self.address(self.vector.right, true)?,
                aligned: false,
            }
        } else {
            VectorSource::Register(self.xmm(self.vector.right)?)
        };
        Ok(Operation::Vector(VectorOp::InsertFloat {
            destination: self.xmm(0)?,
            left: self.xmm(self.vector.left)?,
            source,
            control: control as u8,
        }))
    }
}
