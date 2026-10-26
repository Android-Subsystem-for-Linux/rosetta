//! 共享操作分派；各发射职责直接使用同一 Compiler。

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{BinaryCompletion, Layout, Pc},
};

use dynasmrt::DynasmApi;

impl Compiler {
    // IR 到发射职责的穷举分派表；保持同一 Compiler，不复制发射或恢复状态。
    pub(super) fn emit(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        match instruction.operation {
            Operation::X64Shift {
                kind,
                destination,
                count,
                width,
            } => self.x64_shift(instruction, kind, destination, count, width)?,
            Operation::X64Rotate {
                kind,
                destination,
                count,
                width,
            } => self.x64_rotate(instruction, kind, destination, count, width)?,
            Operation::X64CarryBinary {
                kind,
                destination,
                left,
                right,
                width,
            } => self.x64_carry_binary(instruction, kind, destination, left, right, width)?,
            Operation::X64DoubleShift {
                kind,
                destination,
                source,
                count,
                width,
            } => self.x64_double_shift(instruction, kind, destination, source, count, width)?,
            Operation::X64DirectionFlag { set } => self.x64_direction_flag(instruction, set)?,
            Operation::X64CompareString {
                kind,
                repeat,
                address32,
                source_segment,
                width,
            } => self.x64_compare_string(
                instruction,
                kind,
                repeat,
                address32,
                source_segment,
                width,
            )?,
            Operation::X64String {
                kind,
                repeat,
                address32,
                source_segment,
                width,
            } => self.x64_string(instruction, kind, repeat, address32, source_segment, width)?,
            Operation::X64Xadd {
                destination,
                source,
                width,
                locked,
            } => self.x64_xadd(instruction, destination, source, width, locked)?,
            Operation::X64Cmpxchg {
                destination,
                source,
                width,
                locked,
            } => self.x64_cmpxchg(instruction, destination, source, width, locked)?,
            Operation::X64LockedCarry {
                kind,
                address,
                right,
                width,
            } => self.x64_locked_carry(instruction, kind, address, right, width)?,
            Operation::X64LockedBinary {
                kind,
                address,
                right,
                width,
            } => self.x64_locked_binary(instruction, kind, address, right, width)?,
            Operation::X64Xchg {
                destination,
                source,
                width,
            } => self.x64_xchg(instruction, destination, source, width)?,
            Operation::X64Multiply {
                kind,
                destination,
                left,
                right,
                width,
            } => self.x64_multiply(instruction, kind, destination, left, right, width)?,
            Operation::X64Divide {
                kind,
                source,
                width,
            } => self.x64_divide(instruction, kind, source, width)?,
            Operation::X64SignFill { width } => self.x64_sign_fill(instruction, width)?,
            Operation::X64BitTest {
                kind,
                destination,
                offset,
                width,
                locked,
            } => self.x64_bit_test(instruction, kind, destination, offset, width, locked)?,
            Operation::X64Cmpxchg8b { address, locked } => {
                self.x64_cmpxchg8b(instruction, address, locked)?
            }
            Operation::X64Cmpxchg16b { address, locked } => {
                self.x64_cmpxchg16b(instruction, address, locked)?
            }
            Operation::X64LockedUnary {
                kind,
                address,
                width,
            } => self.x64_locked_unary(instruction, kind, address, width)?,
            Operation::X64Unary {
                kind,
                destination,
                width,
            } => self.x64_unary(instruction, kind, destination, width)?,
            Operation::X64Byteswap { destination, width } => {
                self.x64_byteswap(instruction, destination, width)?
            }
            Operation::X64Movbe {
                destination,
                source,
                width,
            } => self.x64_movbe(instruction, destination, source, width)?,
            Operation::X64BitCount {
                kind,
                destination,
                source,
                width,
            } => self.x64_bit_count(instruction, kind, destination, source, width)?,
            Operation::X64Bmi {
                kind,
                destination,
                first,
                source,
                width,
            } => self.x64_bmi(instruction, kind, destination, first, source, width)?,
            Operation::X64ShiftX {
                kind,
                destination,
                source,
                count,
                width,
            } => self.x64_shiftx(instruction, kind, destination, source, count, width)?,
            Operation::X64Mulx {
                high,
                low,
                source,
                width,
            } => self.x64_mulx(instruction, high, low, source, width)?,
            Operation::X64BitPermute {
                kind,
                destination,
                source,
                mask,
                width,
            } => self.x64_permute(instruction, kind, destination, source, mask, width)?,
            Operation::X64Set {
                condition,
                destination,
            } => self.x64_set(instruction, condition, destination)?,
            Operation::X64Cmov {
                condition,
                destination,
                source,
                width,
            } => self.x64_cmov(instruction, condition, destination, source, width)?,
            Operation::X64Push { source, width } => self.x64_push(instruction, source, width)?,
            Operation::X64Pop { destination, width } => {
                self.x64_pop(instruction, destination, width)?
            }
            Operation::X64Leave { width } => self.x64_leave(instruction, width)?,
            Operation::X64Jump { target } => self.x64_jump(instruction, target)?,
            Operation::X64Call { target } => self.x64_call(instruction, target)?,
            Operation::X64Return { pop_bytes } => self.x64_return(instruction, pop_bytes)?,
            Operation::Nop => {}
            Operation::A64 {
                word,
                registers,
                reads,
                writes,
            } => self.native(instruction, word, registers, reads, writes)?,
            Operation::Move {
                destination,
                source,
                width,
            } => {
                let source = self.read(source, 16)?;
                self.write(destination, source, width)?;
            }
            Operation::Extend {
                destination,
                source,
                from,
                to,
                signed,
            } => {
                self.extend_value(destination, source, from, to, signed)?;
            }
            Operation::Address {
                destination,
                address,
                width,
            } => {
                let base = self.read(address.base, 16)?;
                self.address(address, base)?;
                self.write(destination, 16, width)?;
            }
            Operation::TlsRead { destination, slot } => {
                let source = self.read_tls(slot, 16);
                self.write(destination, source, Width::Double)?;
            }
            Operation::TlsWrite { source, slot } => {
                let source = self.read(Value::Register(source), 16)?;
                self.write_tls(slot, source);
            }
            Operation::Load {
                destination,
                address,
                width,
                extension,
                ordering,
            } => self.load(
                instruction,
                destination,
                address,
                width,
                extension,
                ordering,
            )?,
            Operation::Store {
                source,
                address,
                width,
                ordering,
            } => self.store(instruction, source, address, width, ordering)?,
            Operation::AtomicRmw {
                kind,
                source,
                destination,
                base,
                width,
                acquire,
                release,
            } => self.atomic_rmw(
                instruction,
                kind,
                source,
                destination,
                base,
                width,
                acquire,
                release,
            )?,
            Operation::CompareSwap {
                expected,
                desired,
                base,
                width,
                acquire,
                release,
            } => self.compare_swap(
                instruction,
                expected,
                desired,
                base,
                width,
                acquire,
                release,
            )?,
            Operation::LoadPair {
                destinations,
                address,
                width,
                extension,
            } => self.memory_pair(
                instruction,
                MemoryDirection::Load,
                destinations,
                address,
                width,
                extension,
            )?,
            Operation::StorePair {
                sources,
                address,
                width,
            } => self.memory_pair(
                instruction,
                MemoryDirection::Store,
                sources,
                address,
                width,
                LoadExtension::Zero,
            )?,
            Operation::SimdMemory {
                direction,
                registers,
                address,
                width,
                ordering,
            } => self.simd_memory(instruction, direction, registers, address, width, ordering)?,
            Operation::SimdStructure {
                word,
                base,
                advance,
                ..
            } => self.simd_structure(instruction, word, base, advance)?,
            Operation::Prefetch { address, hint } => self.prefetch(instruction, address, hint)?,
            Operation::ExclusiveLoad {
                destination,
                base,
                width,
                acquire,
            } => self.exclusive_load(instruction, destination, base, width, acquire)?,
            Operation::ExclusiveStore {
                status,
                source,
                base,
                width,
                release,
            } => self.exclusive_store(instruction, status, source, base, width, release)?,
            Operation::ClearExclusive { option } => {
                self.code.push_u32(0xd503_305f | (u32::from(option) << 8))
            }
            Operation::Cache { kind, address } => self.cache(instruction, kind, address)?,
            Operation::Barrier { kind, option } => self.barrier(instruction, kind, option)?,
            Operation::Binary {
                kind,
                destination,
                left,
                right,
                width,
                flags,
            } => {
                let layout = self.layout(Layout {
                    bindings: Vec::new(),
                    complete_binary: Some(BinaryCompletion {
                        kind,
                        destination,
                        left,
                        right,
                        width,
                        flags,
                    }),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
                self.binary(kind, destination, left, right, width, flags)?;
            }
            Operation::Exit {
                kind,
                target,
                condition,
            } => {
                self.branch(instruction, kind, target, condition)?;
            }
        }
        Ok(())
    }
}
