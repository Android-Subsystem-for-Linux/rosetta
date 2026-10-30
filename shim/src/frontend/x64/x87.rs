//! x87 栈操作数与 32/64/80 位内存形式译码。
use super::*;

impl X64 {
    pub(super) fn x87_load(&self) -> Result<Operation, DecodeError> {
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

    pub(super) fn x87_load_integer(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Load {
            source: X87Source::IntegerMemory {
                address: self.address(1, true)?,
                width: self.width(1)?,
            },
        }))
    }

    pub(super) fn x87_store(&self) -> Result<Operation, DecodeError> {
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

    pub(super) fn x87_store_integer(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::StoreInteger {
            address: self.address(0, true)?,
            width: self.width(0)?,
            pop: true,
            truncate: self.instruction.opcode() == Opcode::FISTTP,
        }))
    }

    pub(super) fn x87_compare(
        &self,
        ordered: bool,
        result: X87CompareResult,
        pop: u8,
    ) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Compare {
            other: if pop == 2 { 1 } else { self.x87_stack(1)? },
            ordered,
            result,
            pop,
        }))
    }

    pub(super) fn x87_binary(&self, kind: X87Binary) -> Result<Operation, DecodeError> {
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

    pub(super) fn x87_exchange(&self) -> Result<Operation, DecodeError> {
        Ok(Operation::X87(X87Operation::Exchange {
            other: self.x87_stack(1)?,
        }))
    }

    fn x87_stack(&self, index: u8) -> Result<u8, DecodeError> {
        let DecodedOperand::Register { reg } = self.instruction.operand(index) else {
            return Err(self.unsupported());
        };
        if reg.num() >= 8 {
            return Err(self.unsupported());
        }
        Ok(reg.num())
    }

    fn x87_memory_width(&self) -> Result<X87Width, DecodeError> {
        match self
            .instruction
            .mem_size()
            .and_then(|size| size.bytes_size())
        {
            Some(4) => Ok(X87Width::Single),
            Some(8) => Ok(X87Width::Double),
            Some(10) => Ok(X87Width::Extended),
            _ => Err(self.unsupported()),
        }
    }
}
