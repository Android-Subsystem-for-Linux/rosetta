//! x87 栈操作数、32/64/80 位内存形式、环境控制与超越函数译码。
use super::*;

impl X64 {
    pub(super) fn x87_dispatch(&self) -> Option<Result<Operation, DecodeError>> {
        self.try_x87_dispatch().transpose()
    }

    fn try_x87_dispatch(&self) -> Result<Option<Operation>, DecodeError> {
        let opcode = self.vector.opcode;
        let size16 = self.instruction.prefixes.operand_size();
        if let Some(constant) = Self::x87_constant(opcode) {
            return Ok(Some(Operation::X87(X87Operation::Load {
                source: X87Source::Constant(constant),
            })));
        }
        if let Some(op) = Self::x87_transcendental(opcode) {
            return Ok(Some(Operation::X87(X87Operation::Transcendental(op))));
        }
        if let Some((ordered, result, pop, integer)) = Self::x87_compare_spec(opcode) {
            return self.x87_compare(ordered, result, pop, integer).map(Some);
        }
        if let Some(cond) = Self::x87_cmov_condition(opcode) {
            return self.x87_cmov(cond).map(Some);
        }
        if let Some(kind) = Self::x87_binary_kind(opcode) {
            return self.x87_binary(kind).map(Some);
        }
        let op = match opcode {
            Opcode::FNSTCW | Opcode::FLDCW => Operation::X64FpControl {
                store: opcode == Opcode::FNSTCW,
                environment: false,
                size16: false,
                address: self.address(0, true)?,
            },
            Opcode::FNSTENV | Opcode::FLDENV => Operation::X64FpControl {
                store: opcode == Opcode::FNSTENV,
                environment: true,
                size16,
                address: self.address(0, true)?,
            },
            Opcode::FNSAVE => Operation::X87(X87Operation::SaveState {
                address: self.address(0, true)?,
                size16,
            }),
            Opcode::FRSTOR => Operation::X87(X87Operation::RestoreState {
                address: self.address(0, true)?,
                size16,
            }),
            Opcode::FNSTSW => self.x87_status_word()?,
            Opcode::FNINIT => Operation::X64FpInit,
            Opcode::FNCLEX => Operation::X87(X87Operation::ClearExceptions),
            Opcode::FLD => self.x87_load()?,
            Opcode::FILD => self.x87_load_integer()?,
            Opcode::FST | Opcode::FSTP => self.x87_store()?,
            Opcode::FIST | Opcode::FISTTP | Opcode::FISTP => self.x87_store_integer()?,
            Opcode::FCHS | Opcode::FABS => Operation::X87(X87Operation::Sign {
                absolute: opcode == Opcode::FABS,
            }),
            Opcode::FTST => Operation::X87(X87Operation::Compare {
                other: X87Source::Constant(X87Constant::Zero),
                ordered: true,
                result: X87CompareResult::Status,
                pop: 0,
            }),
            Opcode::FXAM => Operation::X87(X87Operation::Examine),
            Opcode::FFREE | Opcode::FFREEP => self.x87_free(opcode == Opcode::FFREEP)?,
            Opcode::FINCSTP | Opcode::FDECSTP => Operation::X87(X87Operation::StepTop {
                increment: opcode == Opcode::FINCSTP,
            }),
            Opcode::FSQRT => Operation::X87(X87Operation::SquareRoot),
            Opcode::FRNDINT => Operation::X87(X87Operation::RoundIntegral),
            Opcode::FXCH => self.x87_exchange()?,
            Opcode::WAIT => Operation::X87(X87Operation::Wait),
            _ => return Ok(None),
        };
        Ok(Some(op))
    }

    const fn x87_constant(opcode: Opcode) -> Option<X87Constant> {
        Some(match opcode {
            Opcode::FLD1 => X87Constant::One,
            Opcode::FLDL2T => X87Constant::Log2Ten,
            Opcode::FLDL2E => X87Constant::Log2E,
            Opcode::FLDPI => X87Constant::Pi,
            Opcode::FLDLG2 => X87Constant::Log10Two,
            Opcode::FLDLN2 => X87Constant::NaturalLogTwo,
            Opcode::FLDZ => X87Constant::Zero,
            _ => return None,
        })
    }

    const fn x87_transcendental(opcode: Opcode) -> Option<X87Transcendental> {
        Some(match opcode {
            Opcode::FSIN => X87Transcendental::Sin,
            Opcode::FCOS => X87Transcendental::Cos,
            Opcode::FSINCOS => X87Transcendental::SinCos,
            Opcode::FPTAN => X87Transcendental::PartialTan,
            Opcode::FPATAN => X87Transcendental::PartialAtan,
            Opcode::F2XM1 => X87Transcendental::TwoXMinusOne,
            Opcode::FYL2X => X87Transcendental::YL2X,
            Opcode::FYL2XP1 => X87Transcendental::YL2XP1,
            Opcode::FSCALE => X87Transcendental::Scale,
            Opcode::FPREM => X87Transcendental::PartialRemainder,
            Opcode::FPREM1 => X87Transcendental::PartialRemainderIeee,
            Opcode::FXTRACT => X87Transcendental::Extract,
            _ => return None,
        })
    }

    const fn x87_compare_spec(opcode: Opcode) -> Option<(bool, X87CompareResult, u8, bool)> {
        use X87CompareResult::{Rflags, Status};
        Some(match opcode {
            Opcode::FCOM => (true, Status, 0, false),
            Opcode::FCOMP => (true, Status, 1, false),
            Opcode::FCOMPP => (true, Status, 2, false),
            Opcode::FUCOM => (false, Status, 0, false),
            Opcode::FUCOMP => (false, Status, 1, false),
            Opcode::FUCOMPP => (false, Status, 2, false),
            Opcode::FICOM => (true, Status, 0, true),
            Opcode::FICOMP => (true, Status, 1, true),
            Opcode::FCOMI => (true, Rflags, 0, false),
            Opcode::FCOMIP => (true, Rflags, 1, false),
            Opcode::FUCOMI => (false, Rflags, 0, false),
            Opcode::FUCOMIP => (false, Rflags, 1, false),
            _ => return None,
        })
    }

    const fn x87_cmov_condition(opcode: Opcode) -> Option<u8> {
        Some(match opcode {
            Opcode::FCMOVB => 2,
            Opcode::FCMOVNB => 3,
            Opcode::FCMOVE => 4,
            Opcode::FCMOVNE => 5,
            Opcode::FCMOVBE => 6,
            Opcode::FCMOVNBE => 7,
            Opcode::FCMOVU => 10,
            Opcode::FCMOVNU => 11,
            _ => return None,
        })
    }

    const fn x87_binary_kind(opcode: Opcode) -> Option<X87Binary> {
        Some(match opcode {
            Opcode::FADD | Opcode::FADDP | Opcode::FIADD => X87Binary::Add,
            Opcode::FSUB | Opcode::FSUBP | Opcode::FISUB => X87Binary::Subtract,
            Opcode::FSUBR | Opcode::FSUBRP | Opcode::FISUBR => X87Binary::ReverseSubtract,
            Opcode::FMUL | Opcode::FMULP | Opcode::FIMUL => X87Binary::Multiply,
            Opcode::FDIV | Opcode::FDIVP | Opcode::FIDIV => X87Binary::Divide,
            Opcode::FDIVR | Opcode::FDIVRP | Opcode::FIDIVR => X87Binary::ReverseDivide,
            _ => return None,
        })
    }

    fn x87_status_word(&self) -> Result<Operation, DecodeError> {
        let memory = self.instruction.operand(0).is_memory();
        Ok(Operation::X64FpStatus {
            destination: if memory {
                None
            } else {
                Some(self.destination()?)
            },
            address: if memory {
                Some(self.address(0, true)?)
            } else {
                None
            },
        })
    }

    fn x87_load(&self) -> Result<Operation, DecodeError> {
        let source = if self.instruction.operand(1).is_memory() {
            X87Source::Memory {
                address: self.address(1, true)?,
                width: self.x87_memory_width()?,
            }
        } else {
            X87Source::Stack(self.x87_stack(1)?)
        };
        Ok(Operation::X87(X87Operation::Load { source }))
    }

    fn x87_load_integer(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Load {
            source: X87Source::IntegerMemory {
                address: self.address(1, true)?,
                width: self.width(1)?,
            },
        }))
    }

    fn x87_store(&self) -> Result<Operation, DecodeError> {
        let destination = if self.instruction.operand(0).is_memory() {
            X87Destination::Memory {
                address: self.address(0, true)?,
                width: self.x87_memory_width()?,
            }
        } else {
            X87Destination::Stack(self.x87_stack(0)?)
        };
        Ok(Operation::X87(X87Operation::Store {
            destination,
            pop: self.instruction.opcode() == Opcode::FSTP,
        }))
    }

    fn x87_store_integer(&self) -> Result<Operation, DecodeError> {
        let opcode = self.instruction.opcode();
        let pop = opcode != Opcode::FIST;
        let width = self.width(0)?;
        if !pop && !matches!(width, Width::Half | Width::Word) {
            return Err(self.unsupported());
        }
        Ok(Operation::X87(X87Operation::StoreInteger {
            address: self.address(0, true)?,
            width,
            pop,
            truncate: opcode == Opcode::FISTTP,
        }))
    }

    fn x87_compare(
        &self,
        ordered: bool,
        result: X87CompareResult,
        pop: u8,
        integer: bool,
    ) -> Result<Operation, DecodeError> {
        let other = if pop == 2 {
            X87Source::Stack(1)
        } else if self.instruction.operand(1).is_memory() {
            if integer {
                X87Source::IntegerMemory {
                    address: self.address(1, true)?,
                    width: self.width(1)?,
                }
            } else {
                X87Source::Memory {
                    address: self.address(1, true)?,
                    width: self.x87_memory_width()?,
                }
            }
        } else {
            X87Source::Stack(self.x87_stack(1)?)
        };
        Ok(Operation::X87(X87Operation::Compare {
            other,
            ordered,
            result,
            pop,
        }))
    }

    fn x87_cmov(&self, condition: u8) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::ConditionalMove {
            condition,
            source: self.x87_stack(1)?,
        }))
    }

    fn x87_free(&self, pop: bool) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Free {
            index: self.x87_stack(0)?,
            pop,
        }))
    }

    fn x87_binary(&self, kind: X87Binary) -> Result<Operation, DecodeError> {
        let pop = matches!(
            self.instruction.opcode(),
            Opcode::FADDP
                | Opcode::FSUBP
                | Opcode::FSUBRP
                | Opcode::FMULP
                | Opcode::FDIVP
                | Opcode::FDIVRP
        );
        let source = if self.instruction.operand(1).is_memory() {
            match self.instruction.opcode() {
                Opcode::FIADD
                | Opcode::FISUB
                | Opcode::FISUBR
                | Opcode::FIMUL
                | Opcode::FIDIV
                | Opcode::FIDIVR => X87Source::IntegerMemory {
                    address: self.address(1, true)?,
                    width: self.width(1)?,
                },
                _ => X87Source::Memory {
                    address: self.address(1, true)?,
                    width: self.x87_memory_width()?,
                },
            }
        } else {
            X87Source::Stack(self.x87_stack(1)?)
        };
        Ok(Operation::X87(X87Operation::Binary {
            kind,
            destination: self.x87_stack(0)?,
            source,
            pop,
        }))
    }

    fn x87_exchange(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Exchange {
            other: self.x87_stack(1)?,
        }))
    }

    fn x87_stack(&self, index: u8) -> Result<u8, DecodeError> {
        let DecodedOperand::Register { reg } = self.instruction.operand(index) else {
            return Err(self.unsupported());
        };
        if reg.class() != RegClass::St || reg.num() >= 8 {
            return Err(self.unsupported());
        }
        Ok(reg.num())
    }

    fn x87_memory_width(&self) -> Result<X87Width, DecodeError> {
        match self.instruction.mem_size() {
            Some(4) => Ok(X87Width::Single),
            Some(8) => Ok(X87Width::Double),
            Some(10) => Ok(X87Width::Extended),
            _ => Err(self.unsupported()),
        }
    }
}
