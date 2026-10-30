//! 整个来源的实际操作数使用；仅在独占区域的冷编译分配时执行。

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
            match instruction.operation {
                Operation::Mmx(operation) => match operation {
                    MmxOperation::Load { source, .. } => match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    },
                    MmxOperation::Store { destination, .. } => match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    },
                    MmxOperation::Vector(operation) => {
                        let saved = vectors;
                        let result = Self::use_vector_operation(
                            operation,
                            &mut gpr,
                            &mut vectors,
                            &mut slots,
                        );
                        vectors = saved;
                        result?;
                    }
                    MmxOperation::Move { .. } | MmxOperation::Empty => {}
                },
                Operation::X64StringCompare {
                    implicit,
                    result,
                    left,
                    right,
                    ..
                } => {
                    vectors |= Self::vector_mask(left.into(), 1)?;
                    match right {
                        VectorSource::Register(register) => {
                            vectors |= Self::vector_mask(register.into(), 1)?
                        }
                        VectorSource::Memory { address, .. } => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    if !implicit {
                        Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                        Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                    }
                    if result == StringCompareResult::Index {
                        Self::use_register(Register::Gpr(1), &mut gpr, &mut slots)?;
                    }
                }
                Operation::Vector(operation) | Operation::Vex { operation, .. } => {
                    Self::use_vector_operation(operation, &mut gpr, &mut vectors, &mut slots)?;
                }
                Operation::X64Push {
                    source: operand, ..
                }
                | Operation::X64Pop {
                    destination: operand,
                    ..
                } => {
                    Self::use_register(Register::Gpr(4), &mut gpr, &mut slots)?;
                    match operand {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64PushFlags { .. } | Operation::X64PopFlags { .. } => {
                    Self::use_register(Register::Gpr(4), &mut gpr, &mut slots)?;
                }
                Operation::X64Shift {
                    destination, count, ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_value(count, &mut gpr, &mut slots)?;
                }
                Operation::X64Rotate {
                    destination, count, ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_value(count, &mut gpr, &mut slots)?;
                }
                Operation::X64CarryBinary {
                    destination,
                    left,
                    right,
                    ..
                } => {
                    for operand in [destination, left, right] {
                        match operand {
                            Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                            Operand::Memory(address) => {
                                Self::use_address(address, &mut gpr, &mut slots)?
                            }
                        }
                    }
                }
                Operation::X64DoubleShift {
                    destination,
                    source,
                    count,
                    ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_register(source, &mut gpr, &mut slots)?;
                    Self::use_value(count, &mut gpr, &mut slots)?;
                }
                Operation::X64CompareString { kind, repeat, .. } => {
                    if repeat.is_some() {
                        Self::use_register(Register::Gpr(1), &mut gpr, &mut slots)?;
                    }
                    match kind {
                        CompareStringKind::Compare => {
                            Self::use_register(Register::Gpr(6), &mut gpr, &mut slots)?;
                            Self::use_register(Register::Gpr(7), &mut gpr, &mut slots)?;
                        }
                        CompareStringKind::Scan => {
                            Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                            Self::use_register(Register::Gpr(7), &mut gpr, &mut slots)?;
                        }
                    }
                }
                Operation::X64DirectionFlag { .. } => {}
                Operation::X64String { kind, repeat, .. } => {
                    Self::use_register(Register::Gpr(1), &mut gpr, &mut slots)?;
                    match kind {
                        StringKind::Move => {
                            Self::use_register(Register::Gpr(6), &mut gpr, &mut slots)?;
                            Self::use_register(Register::Gpr(7), &mut gpr, &mut slots)?;
                        }
                        StringKind::Store => {
                            Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                            Self::use_register(Register::Gpr(7), &mut gpr, &mut slots)?;
                        }
                        StringKind::Load => {
                            Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                            Self::use_register(Register::Gpr(6), &mut gpr, &mut slots)?;
                        }
                    }
                    if repeat {
                        Self::use_register(Register::Gpr(1), &mut gpr, &mut slots)?;
                    }
                }
                Operation::X64Xadd {
                    destination,
                    source,
                    ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_register(source, &mut gpr, &mut slots)?;
                }
                Operation::X64Cmpxchg {
                    destination,
                    source,
                    ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_register(source, &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                }
                Operation::X64LockedCarry { address, right, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                    Self::use_value(right, &mut gpr, &mut slots)?;
                }
                Operation::X64LockedBinary { address, right, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                    Self::use_value(right, &mut gpr, &mut slots)?;
                }
                Operation::X64Xchg {
                    destination,
                    source,
                    ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_register(source, &mut gpr, &mut slots)?;
                }
                Operation::X64Multiply {
                    destination,
                    left,
                    right,
                    ..
                } => {
                    if let Some(destination) = destination {
                        Self::use_register(destination, &mut gpr, &mut slots)?;
                    }
                    for operand in [left, right] {
                        match operand {
                            Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                            Operand::Memory(address) => {
                                Self::use_address(address, &mut gpr, &mut slots)?
                            }
                        }
                    }
                }
                Operation::X64Divide { source, .. } => {
                    Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64SignFill { .. } => {
                    Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                }
                Operation::X64Rdtsc => {
                    Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                }
                Operation::X64Cpuid => {
                    for index in 0..=3 {
                        Self::use_register(Register::Gpr(index), &mut gpr, &mut slots)?;
                    }
                }
                Operation::X87(operation) => match operation {
                    X87Operation::Load {
                        source:
                            X87Source::Memory { address, .. } | X87Source::IntegerMemory { address, .. },
                    }
                    | X87Operation::Binary {
                        source:
                            X87Source::Memory { address, .. } | X87Source::IntegerMemory { address, .. },
                        ..
                    } => Self::use_address(address, &mut gpr, &mut slots)?,
                    X87Operation::Store {
                        destination: X87Destination::Memory { address, .. },
                        ..
                    }
                    | X87Operation::StoreInteger { address, .. } => {
                        Self::use_address(address, &mut gpr, &mut slots)?
                    }
                    _ => {}
                },
                Operation::X64FxState { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                    vectors |= Self::vector_mask(0, 16)?;
                }
                Operation::X64XState { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(0), &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                    vectors |= Self::vector_mask(0, 16)?;
                }
                Operation::X64Xgetbv => {
                    for index in 0..=2 {
                        Self::use_register(Register::Gpr(index), &mut gpr, &mut slots)?;
                    }
                }
                Operation::X64FpControl { address, .. } | Operation::X64Mxcsr { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                }
                Operation::X64FpStatus {
                    destination,
                    address,
                } => {
                    if let Some(address) = address {
                        Self::use_address(address, &mut gpr, &mut slots)?;
                    } else if let Some(destination) = destination {
                        Self::use_register(destination, &mut gpr, &mut slots)?;
                    }
                }
                Operation::X64FpInit => {}
                Operation::X64BitTest {
                    destination,
                    offset,
                    ..
                } => {
                    match destination {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_value(offset, &mut gpr, &mut slots)?;
                }
                Operation::X64Cmpxchg8b { address, .. }
                | Operation::X64Cmpxchg16b { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                    for index in 0..=3 {
                        Self::use_register(Register::Gpr(index), &mut gpr, &mut slots)?;
                    }
                }
                Operation::X64LockedUnary { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                }
                Operation::X64Unary { destination, .. } => match destination {
                    Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                    Operand::Memory(address) => Self::use_address(address, &mut gpr, &mut slots)?,
                },
                Operation::X64Byteswap { destination, .. } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                }
                Operation::X64Movbe {
                    destination,
                    source,
                    ..
                } => {
                    for operand in [destination, source] {
                        match operand {
                            Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                            Operand::Memory(address) => {
                                Self::use_address(address, &mut gpr, &mut slots)?
                            }
                        }
                    }
                }
                Operation::X64Crc32 {
                    destination,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64BitCount {
                    destination,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64Bmi {
                    destination,
                    first,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    if let Some(first) = first {
                        Self::use_register(first, &mut gpr, &mut slots)?;
                    }
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64ShiftX {
                    destination,
                    source,
                    count,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                    Self::use_value(count, &mut gpr, &mut slots)?;
                }
                Operation::X64Mulx {
                    high, low, source, ..
                } => {
                    Self::use_register(high, &mut gpr, &mut slots)?;
                    Self::use_register(low, &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(2), &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64BitPermute {
                    destination,
                    source,
                    mask,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_register(source, &mut gpr, &mut slots)?;
                    match mask {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64Set { destination, .. } => match destination {
                    Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                    Operand::Memory(address) => Self::use_address(address, &mut gpr, &mut slots)?,
                },
                Operation::X64Cmov {
                    destination,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    match source {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64Leave { .. } => {
                    Self::use_register(Register::Gpr(4), &mut gpr, &mut slots)?;
                    Self::use_register(Register::Gpr(5), &mut gpr, &mut slots)?;
                }
                Operation::Extend {
                    destination,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_value(source, &mut gpr, &mut slots)?;
                }
                Operation::X64Call { target } | Operation::X64Jump { target } => {
                    if matches!(instruction.operation, Operation::X64Call { .. }) {
                        Self::use_register(Register::Gpr(4), &mut gpr, &mut slots)?;
                    }
                    match target {
                        Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                        Operand::Memory(address) => {
                            Self::use_address(address, &mut gpr, &mut slots)?
                        }
                    }
                }
                Operation::X64Return { .. } => {
                    Self::use_register(Register::Gpr(4), &mut gpr, &mut slots)?;
                }
                Operation::A64 {
                    word, registers, ..
                } => {
                    for register in registers.into_iter().flatten() {
                        Self::use_register(register, &mut gpr, &mut slots)?;
                    }
                    vectors |= Self::instruction_vectors(word, instruction.pc)?;
                }
                Operation::Move {
                    destination,
                    source,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_value(source, &mut gpr, &mut slots)?;
                }
                Operation::Binary {
                    destination,
                    left,
                    right,
                    ..
                } => {
                    if let Some(BinaryDestination::Register(register)) = destination {
                        Self::use_register(register, &mut gpr, &mut slots)?;
                    }
                    for operand in [left, right] {
                        match operand {
                            Operand::Value(value) => Self::use_value(value, &mut gpr, &mut slots)?,
                            Operand::Memory(address) => {
                                Self::use_address(address, &mut gpr, &mut slots)?
                            }
                        }
                    }
                }
                Operation::Address {
                    destination,
                    address,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_address(address, &mut gpr, &mut slots)?;
                }
                Operation::Load {
                    destination,
                    address,
                    ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_memory(address, &mut gpr, &mut slots)?;
                }
                Operation::Store {
                    source, address, ..
                } => {
                    Self::use_value(source, &mut gpr, &mut slots)?;
                    Self::use_memory(address, &mut gpr, &mut slots)?;
                }
                Operation::ExclusiveLoad {
                    destination, base, ..
                } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_register(base, &mut gpr, &mut slots)?;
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
                        Self::use_register(register, &mut gpr, &mut slots)?;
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
                        Self::use_register(register, &mut gpr, &mut slots)?;
                    }
                    Self::use_memory(address, &mut gpr, &mut slots)?;
                }
                Operation::SimdMemory {
                    registers, address, ..
                } => {
                    vectors |= match registers {
                        SimdRegisters::Single(index) => Self::vector_mask(index.into(), 1)?,
                        SimdRegisters::Pair(first, second) => {
                            Self::vector_mask(first.into(), 1)?
                                | Self::vector_mask(second.into(), 1)?
                        }
                    };
                    Self::use_memory(address, &mut gpr, &mut slots)?;
                }
                Operation::VexMemory {
                    register, address, ..
                } => {
                    vectors |= Self::vector_mask(register.into(), 1)?;
                    Self::use_address(address, &mut gpr, &mut slots)?;
                }
                Operation::SimdStructure {
                    base,
                    advance,
                    first,
                    count,
                    ..
                } => {
                    vectors |= Self::vector_mask(first.into(), count)?;
                    Self::use_register(base, &mut gpr, &mut slots)?;
                    if let Some(advance) = advance {
                        Self::use_value(advance, &mut gpr, &mut slots)?;
                    }
                }
                Operation::Prefetch { address, .. } => {
                    Self::use_address(address, &mut gpr, &mut slots)?;
                }
                Operation::Cache { address, .. } => {
                    Self::use_register(address, &mut gpr, &mut slots)?;
                }
                Operation::TlsRead { destination, slot } => {
                    Self::use_register(destination, &mut gpr, &mut slots)?;
                    Self::use_tls(slot, &mut slots);
                }
                Operation::TlsWrite { source, slot } => {
                    Self::use_register(source, &mut gpr, &mut slots)?;
                    Self::use_tls(slot, &mut slots);
                }
                Operation::Exit {
                    kind,
                    target,
                    condition,
                } => {
                    Self::use_value(target, &mut gpr, &mut slots)?;
                    match kind {
                        ExitKind::Call => {
                            Self::use_register(Register::Gpr(30), &mut gpr, &mut slots)?;
                        }
                        ExitKind::CacheInvalidate { address } => {
                            Self::use_register(address, &mut gpr, &mut slots)?;
                        }
                        _ => {}
                    }
                    if let Some(
                        Condition::Zero { register, .. } | Condition::Bit { register, .. },
                    ) = condition
                    {
                        Self::use_register(register, &mut gpr, &mut slots)?;
                    }
                }
                Operation::ClearExclusive { .. }
                | Operation::Barrier { .. }
                | Operation::X64ZeroUpper { .. }
                | Operation::Nop => {}
            }
        }
        Ok((gpr, vectors, slots))
    }
}
