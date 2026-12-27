//! 整个来源的实际操作数使用；A64 编译时据此选择空闲载体。

mod operands;
#[cfg(test)]
mod tests;

use super::{Aliases, CompileError, Slot};
use crate::ir::*;

impl Aliases {
    // 穷举操作到寄存器使用的映射表：新增 IR 变体必须在同一 match 补齐。
    pub(super) fn usage(
        instructions: &[Instruction],
    ) -> Result<(u32, u32, Vec<Slot>), CompileError> {
        let (mut gpr, mut vectors, mut slots) = (0, 0, Vec::new());
        for instruction in instructions {
            Self::usage_instruction(instruction, &mut gpr, &mut vectors, &mut slots)?;
        }
        Ok((gpr, vectors, slots))
    }

    pub(super) fn usage_instruction(
        instruction: &Instruction,
        gpr: &mut u32,
        vectors: &mut u32,
        slots: &mut Vec<Slot>,
    ) -> Result<(), CompileError> {
        match instruction.operation {
            Operation::ClearExclusive { .. }
            | Operation::Barrier { .. }
            | Operation::Pause
            | Operation::Nop => {}
            Operation::Prefetch { address, .. } => {
                Self::use_address(address, gpr, slots)?;
            }
            Operation::Extend {
                destination,
                source,
                ..
            }
            | Operation::Move {
                destination,
                source,
                ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                Self::use_value(source, gpr, slots)?;
            }
            Operation::A64 {
                word, registers, ..
            } => {
                for register in registers.into_iter().flatten() {
                    Self::use_register(register, gpr, slots)?;
                }
                *vectors |= Self::instruction_vectors(word, instruction.pc)?;
            }
            Operation::Binary {
                destination,
                left,
                right,
                ..
            } => {
                if let Some(BinaryDestination::Register(register)) = destination {
                    Self::use_register(register, gpr, slots)?;
                }
                for operand in [left, right] {
                    match operand {
                        Operand::Value(value) => Self::use_value(value, gpr, slots)?,
                        Operand::Memory(address) => Self::use_address(address, gpr, slots)?,
                    }
                }
            }
            Operation::Address {
                destination,
                address,
                ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                Self::use_address(address, gpr, slots)?;
            }
            Operation::Load {
                destination,
                address,
                ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                Self::use_memory(address, gpr, slots)?;
            }
            Operation::Store {
                source, address, ..
            } => {
                Self::use_value(source, gpr, slots)?;
                Self::use_memory(address, gpr, slots)?;
            }
            Operation::ExclusiveLoad {
                destination, base, ..
            } => {
                Self::use_register(destination, gpr, slots)?;
                Self::use_register(base, gpr, slots)?;
            }
            Operation::ExclusiveLoadPair {
                destinations, base, ..
            } => {
                for register in destinations {
                    Self::use_register(register, gpr, slots)?;
                }
                Self::use_register(base, gpr, slots)?;
            }
            Operation::ExclusiveStorePair {
                status,
                sources,
                base,
                ..
            } => {
                Self::use_register(status, gpr, slots)?;
                for register in sources {
                    Self::use_register(register, gpr, slots)?;
                }
                Self::use_register(base, gpr, slots)?;
            }
            Operation::ExclusiveStore {
                status: first,
                source: second,
                base,
                ..
            }
            | Operation::CompareSwap {
                expected: first,
                desired: second,
                base,
                ..
            }
            | Operation::AtomicRmw {
                source: first,
                destination: second,
                base,
                ..
            } => {
                for register in [first, second, base] {
                    Self::use_register(register, gpr, slots)?;
                }
            }
            Operation::LoadPair {
                destinations: registers,
                address,
                ..
            }
            | Operation::StorePair {
                sources: registers,
                address,
                ..
            } => {
                for register in registers {
                    Self::use_register(register, gpr, slots)?;
                }
                Self::use_memory(address, gpr, slots)?;
            }
            Operation::SimdMemory {
                registers, address, ..
            } => {
                *vectors |= match registers {
                    SimdRegisters::Single(index) => Self::vector_mask(index.into(), 1)?,
                    SimdRegisters::Pair(first, second) => {
                        Self::vector_mask(first.into(), 1)? | Self::vector_mask(second.into(), 1)?
                    }
                };
                Self::use_memory(address, gpr, slots)?;
            }
            Operation::SimdStructure {
                base,
                advance,
                first,
                count,
                ..
            } => {
                *vectors |= Self::vector_mask(first.into(), count)?;
                Self::use_register(base, gpr, slots)?;
                if let Some(advance) = advance {
                    Self::use_value(advance, gpr, slots)?;
                }
            }
            Operation::Cache { address, .. } => {
                Self::use_register(address, gpr, slots)?;
            }
            Operation::TlsRead { destination, slot } => {
                Self::use_register(destination, gpr, slots)?;
                Self::use_tls(slot, slots);
            }
            Operation::TlsWrite { source, slot } => {
                Self::use_register(source, gpr, slots)?;
                Self::use_tls(slot, slots);
            }
            Operation::Exit {
                kind,
                target,
                condition,
            } => {
                Self::use_value(target, gpr, slots)?;
                if kind == ExitKind::Call {
                    Self::use_register(Register::Gpr(30), gpr, slots)?;
                }
                if let Some(Condition::Zero { register, .. } | Condition::Bit { register, .. }) =
                    condition
                {
                    Self::use_register(register, gpr, slots)?;
                }
            }
            _ => {
                return Err(CompileError::Unsupported(
                    "non-a64 operation in alias analysis",
                ));
            }
        }
        Ok(())
    }
}
