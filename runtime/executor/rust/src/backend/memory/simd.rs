//! SIMD/FP 访存直接使用原生 Q 寄存器；恢复只补充尚未提交的基址写回。

use super::{
    Access, AddressMode, CompileError, Compiler, CrossPrepare, SoftMmuAccess, SoftMmuCrossStub,
    address::{PAIR_SIGNED_OFFSET, mem_uimm12_fields, pair_fields},
};
use crate::{
    ir::*,
    recovery::Pc,
    soft_mmu::{
        SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuExt,
        SoftMmuNormalDesc, SoftMmuOp, TargetSlot,
    },
    source::Isa,
};
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    /// 单寄存器 SIMD/FP 访存：`fields` 是寻址字段（同整数访存的 Rn/Rm/立即数编码）。
    /// B/H/S/D 用 size=0/1/2/3；Q 用 size=0、opc[1]=1。
    pub(in crate::backend) fn simd_transfer(
        fields: u32,
        width: SimdWidth,
        load: bool,
        register: u8,
    ) -> u32 {
        let load = u32::from(load);
        let (size, opc) = if width == SimdWidth::Quad {
            (0, 2 | load)
        } else {
            (width.bytes().trailing_zeros(), load)
        };
        fields | (1 << 26) | (size << 30) | (opc << 22) | u32::from(register)
    }

    /// x64 单次 SIMD 访存的寻址字段，与整数访存相同选最短形式：`[X27, Xn]`、基址
    /// 影子加缩放索引或位移，其余先在 x16 合成映射地址。只读地址寄存器，故障后整条
    /// 重做。
    pub(in crate::backend) fn x64_simd_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
    ) -> Result<u32, CompileError> {
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            bytes,
            instruction,
            Access::Read,
            AddressMode::General,
        )?;
        Ok(operand.fields)
    }

    /// x64 单次 SIMD 访存的 `FEAT_LRCPC3` 寻址（`[Rn, #simm9]`），返回 `(rn, simm9)`。
    pub(in crate::backend) fn x64_simd_unscaled_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
    ) -> Result<(u8, i32), CompileError> {
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            bytes,
            instruction,
            Access::Read,
            AddressMode::UnscaledImm9,
        )?;
        Ok((operand.rn(), operand.simm9))
    }

    pub(in crate::backend) fn simd_memory(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        if self.is_soft_mmu(instruction.pc) {
            return self.simd_memory_soft_mmu(instruction, direction, registers, address, width);
        }
        let load = u32::from(direction == MemoryDirection::Load);
        let bytes = width.bytes();
        let (operand, fields) = match registers {
            SimdRegisters::Single(register) => {
                if register >= 32 {
                    return Err(CompileError::Register);
                }
                // store 的源在 Q 中，不占用地址计算需要的 x17。
                let operand = self.mapped_address(
                    address,
                    bytes,
                    instruction,
                    Access::Read,
                    AddressMode::General,
                )?;
                let fields = Self::simd_transfer(0, width, load != 0, register);
                (operand, fields)
            }
            SimdRegisters::Pair(first, second) => {
                if first >= 32 || second >= 32 {
                    return Err(CompileError::Register);
                }
                if direction == MemoryDirection::Load && first == second {
                    return Err(CompileError::Unsupported(
                        "duplicate SIMD pair load destinations",
                    ));
                }
                let size = match width {
                    SimdWidth::Word => 0,
                    SimdWidth::Double => 1,
                    SimdWidth::Quad => 2,
                    SimdWidth::Byte | SimdWidth::Half => {
                        return Err(CompileError::Unsupported("SIMD pair transfer width"));
                    }
                };
                // Q 数据寄存器不可能与 GPR 基址重合。
                let operand = self.pair_address(address, bytes, instruction, &[])?;
                let fields = (1 << 26)
                    | (size << 30)
                    | (load << 22)
                    | (u32::from(second) << 10)
                    | u32::from(first);
                (operand, fields)
            }
        };
        let layout = self.access_layout(Vec::new(), &operand);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // 成对指令保留一次原生 LDP/STP，不拆成两次独立 guest 访存。
        self.code.push_u32(operand.fields | fields);
        // Q 寄存器就是当前架构值；原生 scalar load 同时清零目标高位，
        // 不另造向量 shadow。成功后的信号恢复不重新读取 guest 内存。
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_base(instruction, &operand, &mut bindings)?;
        self.a64_mapped_base = operand.cached_base;
        Ok(())
    }

    fn simd_memory_soft_mmu(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        let load = direction == MemoryDirection::Load;
        let elem_bytes = width.bytes();
        let (total_bytes, fast_word, op, target0, target1) = match registers {
            SimdRegisters::Single(register) => {
                if register >= 32 {
                    return Err(CompileError::Register);
                }
                if let MemoryAddress::Indexed { offset, .. } = address
                    && (self.isa != Isa::A64 || !(-256..=255).contains(&offset))
                {
                    return Err(CompileError::Unsupported("indexed memory address"));
                }
                (
                    elem_bytes,
                    Self::simd_transfer(mem_uimm12_fields(0, 16), width, load, register),
                    if load {
                        SoftMmuOp::SimdLoad
                    } else {
                        SoftMmuOp::SimdStore
                    },
                    TargetSlot::SimdQ(register),
                    TargetSlot::None,
                )
            }
            SimdRegisters::Pair(first, second) => {
                if first >= 32 || second >= 32 {
                    return Err(CompileError::Register);
                }
                if load && first == second {
                    return Err(CompileError::Unsupported(
                        "duplicate SIMD pair load destinations",
                    ));
                }
                let size = match width {
                    SimdWidth::Word => 0,
                    SimdWidth::Double => 1,
                    SimdWidth::Quad => 2,
                    SimdWidth::Byte | SimdWidth::Half => {
                        return Err(CompileError::Unsupported("SIMD pair transfer width"));
                    }
                };
                if let MemoryAddress::Indexed { offset, .. } = address {
                    let scale = i64::from(elem_bytes);
                    if i64::from(offset) % scale != 0
                        || !(-64..=63).contains(&(i64::from(offset) / scale))
                    {
                        return Err(CompileError::Unsupported("indexed pair memory address"));
                    }
                }
                let word = pair_fields(0, PAIR_SIGNED_OFFSET, 16)
                    | (1 << 26)
                    | (size << 30)
                    | (u32::from(load) << 22)
                    | (u32::from(second) << 10)
                    | u32::from(first);
                (
                    elem_bytes * 2,
                    word,
                    if load {
                        SoftMmuOp::SimdLoadPair
                    } else {
                        SoftMmuOp::SimdStorePair
                    },
                    TargetSlot::SimdQ(first),
                    TargetSlot::SimdQ(second),
                )
            }
        };
        let addr = self.soft_mmu_guest_address(address, instruction, Access::Read)?;
        // 数据在 Q 寄存器中，x17 恒为空闲，无需借用普通 GPR。
        let (wb, borrow) = self.plan_soft_mmu_wb(instruction, addr.writeback, false, &[])?;
        debug_assert!(borrow.is_none());
        let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
        let next_pc = Pc::Guest(instruction.next_pc());
        let done_point = self.make_point(next_pc, 0, false);
        let done_label = self.code.new_dynamic_label();
        let cross_label = if total_bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let (wb_target, wb_is_pre, wb_delta) = match addr.writeback {
                Some((base, offset, mode)) if offset != 0 => (
                    self.soft_mmu_wb_slot(base)?,
                    mode == IndexMode::Pre,
                    if mode == IndexMode::Pre { 0 } else { offset },
                ),
                _ => (TargetSlot::None, false, 0),
            };
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op,
                size_log2: elem_bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre,
                wb_wrap32: false,
                target0,
                target1,
                wb_target,
                wb_delta,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: done_point,
                resume_label: done_label,
                desc,
                slow_brk: if load {
                    SOFT_MMU_BRK_SLOW_READ
                } else {
                    SOFT_MMU_BRK_SLOW_WRITE
                },
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            Some(cross)
        } else {
            None
        };
        self.emit_soft_mmu_translate(
            total_bytes,
            if load {
                SoftMmuAccess::Read
            } else {
                SoftMmuAccess::Write
            },
            cross_label,
            fault_point,
            false,
        );
        self.prepare_soft_mmu_writeback(wb)?;
        self.restore_point(fault_point);
        self.code.push_u32(fast_word);
        let mut bindings: Vec<_> = wb.committed_binding().into_iter().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_soft_mmu_writeback(instruction, wb, &mut bindings)?;
        self.code.dynamic_label(done_label);
        self.restore_point(done_point);
        Ok(())
    }
}
