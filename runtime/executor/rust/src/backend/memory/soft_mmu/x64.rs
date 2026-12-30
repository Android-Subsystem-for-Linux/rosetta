//! x64/x86 Soft-MMU 有效地址合成与标量/SIMD 访存辅助。

use super::{
    super::{
        DMB_ISH, DMB_ISHLD, X64LoadOrder, X64SimdOrder, X64StoreOrder, address::mem_uimm12_fields,
        encode_ldapr, encode_ldapur, encode_simd_ldapur, encode_simd_stlur, encode_stlr,
        encode_stlur,
    },
    CompileError, Compiler, CrossPrepare, SoftMmuAccess, SoftMmuCrossStub,
};
use crate::{
    backend::ActivePoint,
    ir::*,
    recovery::Pc,
    soft_mmu::{
        SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuExt,
        SoftMmuNormalDesc, SoftMmuOp, TargetSlot,
    },
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    /// x64/x86 合成逻辑 `guest_ea` 到 `x16`（先做 canonical 常数检查；false 表示已发射 `#GP`）。
    pub(in crate::backend) fn x64_guest_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u16,
    ) -> Result<bool, CompileError> {
        if self.x64_constant_fault(instruction, address, bytes)? {
            return Ok(false);
        }
        if let Some((value, relative)) = address.constant() {
            if relative {
                self.guest_constant(16, value);
            } else {
                self.rebase_safe = false;
                self.constant(16, value);
            }
        } else {
            let base = self.read(address.base, 16)?;
            self.address(address, base)?;
        }
        Ok(true)
    }

    /// `x16 = guest RSP/ESP`（32 位 x86 自动零扩展到 64 位）。
    pub(in crate::backend) fn x64_guest_stack_top(&mut self) {
        if self.isa == Isa::X86 {
            dynasm!(self.code; .arch aarch64; mov w16, w4);
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, x4);
        }
    }

    /// 从 `x16 = guest_ea` 通过 Soft-MMU 零扩展加载 `width` 字节到硬件 GPR `dst_hw`（禁止 16/17）。
    pub(in crate::backend) fn x64_soft_mmu_load_ea(
        &mut self,
        instruction: &Instruction,
        width: Width,
        dst_hw: u8,
        fault_layout: u32,
        resume_pc: Pc,
        resume_layout: u32,
    ) {
        debug_assert!(!matches!(dst_hw, 16 | 17));
        let bytes = width.bits() / 8;
        let fault_point = self.make_point(Pc::Guest(instruction.pc), fault_layout, true);
        let resume_point = self.make_point(resume_pc, resume_layout, false);
        let (cross_label, done_label) = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::GprLoad,
                size_log2: bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre: false,
                wb_wrap32: false,
                target0: TargetSlot::HwGpr(dst_hw),
                target1: TargetSlot::None,
                wb_target: TargetSlot::None,
                wb_delta: 0,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point,
                resume_label: done,
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_READ,
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            (Some(cross), Some(done))
        } else {
            (None, None)
        };
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Read, cross_label, fault_point, false);
        let order = self.x64_load_order(instruction.pc);
        self.restore_point(fault_point);
        match order {
            X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => {
                self.emit_plain_load(width, dst_hw, 16);
            }
            X64LoadOrder::Lrcpc2 => self.code.push_u32(encode_ldapur(width, 1, 0, dst_hw, 16)),
            X64LoadOrder::Lrcpc1 => self.code.push_u32(encode_ldapr(width, dst_hw, 16)),
        }
        self.restore_point(resume_point);
        if order == X64LoadOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
        if let Some(done) = done_label {
            self.code.dynamic_label(done);
        }
    }

    /// 把硬件 GPR `src_hw`（禁止 16/17；31 表示零）通过 Soft-MMU 写入 `x16 = guest_ea`。
    pub(in crate::backend) fn x64_soft_mmu_store_ea(
        &mut self,
        instruction: &Instruction,
        width: Width,
        src_hw: u8,
        fault_layout: u32,
        resume_pc: Pc,
        resume_layout: u32,
    ) {
        debug_assert!(!matches!(src_hw, 16 | 17));
        let bytes = width.bits() / 8;
        let fault_point = self.make_point(Pc::Guest(instruction.pc), fault_layout, true);
        let resume_point = self.make_point(resume_pc, resume_layout, false);
        let (cross_label, done_label) = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let target0 = if src_hw == 31 {
                TargetSlot::Zero
            } else {
                TargetSlot::HwGpr(src_hw)
            };
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::GprStore,
                size_log2: bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre: false,
                wb_wrap32: false,
                target0,
                target1: TargetSlot::None,
                wb_target: TargetSlot::None,
                wb_delta: 0,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point,
                resume_label: done,
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_WRITE,
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            (Some(cross), Some(done))
        } else {
            (None, None)
        };
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Write, cross_label, fault_point, false);
        let order = self.x64_store_order(instruction.pc);
        if order == X64StoreOrder::HalfBarrier {
            self.restore_point(ActivePoint {
                memory: false,
                ..fault_point
            });
            self.code.push_u32(DMB_ISH);
        }
        self.restore_point(fault_point);
        match order {
            X64StoreOrder::Plain | X64StoreOrder::HalfBarrier => {
                self.emit_plain_store(width, src_hw, 16);
            }
            X64StoreOrder::Lrcpc2 => self.code.push_u32(encode_stlur(width, 0, src_hw, 16)),
            X64StoreOrder::Stlr => self.code.push_u32(encode_stlr(width, src_hw, 16)),
        }
        self.restore_point(resume_point);
        if let Some(done) = done_label {
            self.code.dynamic_label(done);
        }
    }

    /// 从 `x16 = guest_ea` 通过 Soft-MMU 加载 SIMD `width` 字节到 `Q(dst_q)`（标量清零高位）。
    pub(in crate::backend) fn x64_soft_mmu_simd_load_ea(
        &mut self,
        instruction: &Instruction,
        width: SimdWidth,
        dst_q: u8,
        fault_layout: u32,
        resume_pc: Pc,
        resume_layout: u32,
    ) {
        let bytes = width.bytes();
        let fault_point = self.make_point(Pc::Guest(instruction.pc), fault_layout, true);
        let resume_point = self.make_point(resume_pc, resume_layout, false);
        let (cross_label, done_label) = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::SimdLoad,
                size_log2: bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre: false,
                wb_wrap32: false,
                target0: TargetSlot::SimdQ(dst_q),
                target1: TargetSlot::None,
                wb_target: TargetSlot::None,
                wb_delta: 0,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point,
                resume_label: done,
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_READ,
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            (Some(cross), Some(done))
        } else {
            (None, None)
        };
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Read, cross_label, fault_point, false);
        let order = self.x64_simd_order(instruction.pc);
        self.restore_point(fault_point);
        match order {
            X64SimdOrder::Plain | X64SimdOrder::HalfBarrier => {
                self.code.push_u32(Self::simd_transfer(
                    mem_uimm12_fields(0, 16),
                    width,
                    true,
                    dst_q,
                ));
            }
            X64SimdOrder::Lrcpc3 => {
                self.code.push_u32(encode_simd_ldapur(width, 0, dst_q, 16));
            }
        }
        self.restore_point(resume_point);
        if order == X64SimdOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
        if let Some(done) = done_label {
            self.code.dynamic_label(done);
        }
    }

    /// 把 `Q(src_q)` 的低 `width` 字节通过 Soft-MMU 写入 `x16 = guest_ea`。
    pub(in crate::backend) fn x64_soft_mmu_simd_store_ea(
        &mut self,
        instruction: &Instruction,
        width: SimdWidth,
        src_q: u8,
        fault_layout: u32,
        resume_pc: Pc,
        resume_layout: u32,
    ) {
        let bytes = width.bytes();
        let fault_point = self.make_point(Pc::Guest(instruction.pc), fault_layout, true);
        let resume_point = self.make_point(resume_pc, resume_layout, false);
        let (cross_label, done_label) = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::SimdStore,
                size_log2: bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre: false,
                wb_wrap32: false,
                target0: TargetSlot::SimdQ(src_q),
                target1: TargetSlot::None,
                wb_target: TargetSlot::None,
                wb_delta: 0,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point,
                resume_label: done,
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_WRITE,
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            (Some(cross), Some(done))
        } else {
            (None, None)
        };
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Write, cross_label, fault_point, false);
        let order = self.x64_simd_order(instruction.pc);
        if order == X64SimdOrder::HalfBarrier {
            self.restore_point(ActivePoint {
                memory: false,
                ..fault_point
            });
            self.code.push_u32(DMB_ISH);
        }
        self.restore_point(fault_point);
        match order {
            X64SimdOrder::Plain | X64SimdOrder::HalfBarrier => {
                self.code.push_u32(Self::simd_transfer(
                    mem_uimm12_fields(0, 16),
                    width,
                    false,
                    src_q,
                ));
            }
            X64SimdOrder::Lrcpc3 => {
                self.code.push_u32(encode_simd_stlur(width, 0, src_q, 16));
            }
        }
        self.restore_point(resume_point);
        if let Some(done) = done_label {
            self.code.dynamic_label(done);
        }
    }
}
