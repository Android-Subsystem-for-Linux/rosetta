//! 共享操作分派；各发射职责直接使用同一 Compiler。

use super::{CompileError, Compiler};
use crate::ir::*;

use dynasmrt::DynasmApi;

impl Compiler {
    // IR 到发射职责的穷举分派表；保持同一 Compiler，不复制发射或恢复状态。
    pub(super) fn emit(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        self.current_pc = instruction.pc;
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
                left: _,
                right,
                width,
            } => self.x64_carry_binary(instruction, kind, destination, right, width)?,
            Operation::X64DoubleShift {
                kind,
                destination,
                source,
                count,
                width,
            } => self.x64_double_shift(instruction, kind, destination, source, count, width)?,
            Operation::X64DirectionFlag { set } => self.x64_direction_flag(instruction, set),
            Operation::X64CompareString {
                kind,
                repeat,
                address_width,
                source_segment,
                width,
            } => self.x64_compare_string(
                instruction,
                kind,
                repeat,
                address_width,
                source_segment,
                width,
            )?,
            Operation::X64String {
                kind,
                repeat,
                address_width,
                source_segment,
                width,
            } => self.x64_string(
                instruction,
                kind,
                repeat,
                address_width,
                source_segment,
                width,
            )?,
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
            Operation::X64Cpuid => self.x64_cpuid(instruction),
            Operation::X64Rdtsc => self.x64_rdtsc(instruction),
            Operation::X64Rdtscp => self.x64_rdtscp(instruction),
            Operation::X64Clflush { address } => self.x64_clflush(instruction, address)?,
            Operation::X64Gather { .. } => self.x64_gather(instruction)?,
            Operation::X64Float16Pack {
                destination,
                source,
                control,
                wide,
            } => self.x64_f16_pack(instruction, destination, source, control, wide)?,
            Operation::X87(operation) => self.x64_x87(instruction, operation)?,
            Operation::X64FxState {
                restore,
                wide,
                address,
            } => self.x64_fx_state(instruction, restore, wide, address)?,
            Operation::X64XState {
                restore,
                wide,
                address,
            } => self.x64_xstate(instruction, restore, wide, address)?,
            Operation::X64Xgetbv => self.x64_xgetbv(instruction)?,
            Operation::X64Mxcsr { store, address } => {
                self.x64_mxcsr(instruction, store, address)?
            }
            Operation::X64FpControl {
                store,
                environment,
                size16,
                address,
            } => self.x64_fp_control(instruction, store, environment, size16, address)?,
            Operation::X64FpStatus {
                destination,
                address,
            } => self.x64_fp_status(instruction, destination, address)?,
            Operation::X64FpInit => self.x64_fp_init(instruction),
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
            Operation::X64Crc32 {
                destination,
                source,
                width,
            } => self.x64_crc32(instruction, destination, source, width)?,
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
            Operation::X64PushFlags { width } => self.x64_push_flags(instruction, width)?,
            Operation::X64PopFlags { width } => self.x64_pop_flags(instruction, width)?,
            Operation::X64Leave { width } => self.x64_leave(instruction, width)?,
            Operation::X64Jump { target } => self.x64_jump(instruction, target)?,
            Operation::X64Call { target } => self.x64_call(instruction, target)?,
            Operation::X64Return { pop_bytes } => self.x64_return(instruction, pop_bytes)?,
            Operation::X86(operation) => self.x86_operation(instruction, operation)?,
            Operation::Pause => self.code.push_u32(0xd503_203f), // YIELD
            Operation::Nop => self.a64_mapped_base = self.a64_reuse_base,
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
            } => self.move_value(instruction, destination, source, width)?,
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
            } => match address.constant() {
                // `lea r, [rip+disp]`：未跨 0/u64::MAX 回绕时作为随产物重定位的 guest PC 常数，
                // 回绕导致有符号偏移溢出时退为非重定位常数。
                Some((value, true))
                    if width == Width::Double && address.address_width == AddressWidth::Bits64 =>
                {
                    if i64::try_from(i128::from(value) - i128::from(instruction.pc)).is_ok() {
                        self.move_value(instruction, destination, Value::GuestPc(value), width)?
                    } else {
                        self.rebase_safe = false;
                        self.move_value(instruction, destination, Value::Immediate(value), width)?
                    }
                }
                _ => {
                    let base = self.read(address.base, 16)?;
                    match self.hardware_register(destination) {
                        Some(result)
                            if width == Width::Double
                                || (width == Width::Word
                                    && address.address_width == AddressWidth::Bits32
                                    && address.segment.is_none()) =>
                        {
                            self.address_into(address, base, result)?
                        }
                        _ => {
                            self.address(address, base)?;
                            self.write(destination, 16, width)?;
                        }
                    }
                }
            },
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
            Operation::Mmx(operation) => self.x64_mmx(instruction, operation)?,
            Operation::X64StringCompare {
                implicit,
                result,
                left,
                right,
                control,
                vex,
            } => {
                self.x64_string_compare(instruction, implicit, result, left, right, control, vex)?
            }
            Operation::Vector(operation) => self.vector(instruction, operation)?,
            Operation::Vex { operation, wide } => self.vector_vex(instruction, operation, wide)?,
            Operation::X64ZeroUpper { all } => self.x64_zero_upper(instruction, all),
            Operation::VexMemory { .. } => {
                self.x64_vex_memory(instruction, &instruction.operation)?
            }
            Operation::SimdMemory { .. } if self.isa.is_x86_family() => {
                self.x64_vector_memory(instruction)?;
            }
            Operation::SimdMemory {
                direction,
                registers,
                address,
                width,
                aligned: _,
            } => self.simd_memory(instruction, direction, registers, address, width)?,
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
            Operation::ExclusiveLoadPair {
                destinations,
                base,
                width,
                acquire,
            } => self.exclusive_load_pair(instruction, destinations, base, width, acquire)?,
            Operation::ExclusiveStore {
                status,
                source,
                base,
                width,
                release,
            } => self.exclusive_store(instruction, status, source, base, width, release)?,
            Operation::ExclusiveStorePair {
                status,
                sources,
                base,
                width,
                release,
            } => self.exclusive_store_pair(instruction, status, sources, base, width, release)?,
            Operation::ClearExclusive { option } => {
                self.code.push_u32(0xd503_305f | (u32::from(option) << 8));
                if self.a64_exclusive_soft_mmu() == super::memory::A64ExclusiveSoftMmu::AtomicSync {
                    self.store64(31, crate::state::Frame::SOFT_MMU_VAL + 8);
                }
            }
            Operation::Cache { kind, address } => self.cache(instruction, kind, address)?,
            Operation::Barrier { kind, option } => self.barrier(instruction, kind, option)?,
            Operation::Binary { .. } => self.binary(instruction)?,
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
