//! 单寄存器 Load/Store 的 Soft-MMU 路径与索引写回规划。

use super::super::{
    Access, CompileError, Compiler, CrossPrepare, DMB_ISHLD, SoftMmuAccess, SoftMmuCrossStub,
    X64LoadOrder, address::mem_uimm12_fields, commit::SoftMmuWriteback, encode_ldapr,
    encode_ldapur,
};
use crate::{
    backend::ActivePoint,
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    soft_mmu::{
        SOFT_MMU_BRK_SLOW_READ, SOFT_MMU_BRK_SLOW_WRITE, SoftMmuCrossDesc, SoftMmuExt,
        SoftMmuNormalDesc, SoftMmuOp, TargetSlot,
    },
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(super) fn load_soft_mmu(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
        ordering: Ordering,
        opc: u32,
        destination_width: Width,
    ) -> Result<(), CompileError> {
        if let MemoryAddress::Indexed { offset, .. } = address
            && (self.isa != Isa::A64 || !(-256..=255).contains(&offset))
        {
            return Err(CompileError::Unsupported("indexed memory address"));
        }
        let x64_order = if ordering == Ordering::Acquire {
            X64LoadOrder::Plain
        } else {
            self.x64_load_order(instruction.pc)
        };
        let lrcpc1_signed = x64_order == X64LoadOrder::Lrcpc1 && opc >= 2;
        let bytes = width.bits() / 8;
        let partial =
            self.isa.is_x86_family() && matches!(destination_width, Width::Byte | Width::Half);
        let addr = self.soft_mmu_guest_address(address, instruction, Access::Read)?;
        let address_input =
            addr.base_reg == Some(destination) || addr.index_reg == Some(destination);
        let target = match destination {
            Register::Zero => 31,
            _ if lrcpc1_signed => 17,
            Register::Gpr(_) => match self.hardware_register(destination) {
                Some(hw) if !partial && !address_input => hw,
                _ => 17,
            },
            _ => 17,
        };
        let (wb, borrow) = self.plan_soft_mmu_wb(
            instruction,
            addr.writeback,
            target == 17,
            &[Some(destination), addr.base_reg, addr.index_reg],
        )?;
        let before: Vec<Binding> = borrow
            .into_iter()
            .map(|(index, location)| Binding {
                register: Register::Gpr(index),
                location,
            })
            .collect();
        let before_layout = if before.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: before.clone(),
                ..Layout::default()
            })
        };
        let fault_point = self.make_point(Pc::Guest(instruction.pc), before_layout, true);
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let restore_point = self.make_point(next_pc, before_layout, false);
        let restore_label = self.code.new_dynamic_label();
        let cross_resume = if ordering == Ordering::Acquire && bytes > 1 {
            Some(self.code.new_dynamic_label())
        } else {
            None
        };
        let cross_label = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let ext = match extension {
                LoadExtension::Zero | LoadExtension::ZeroExtend(_) => SoftMmuExt::Zero64,
                LoadExtension::Sign(Width::Double) => SoftMmuExt::Sign64,
                LoadExtension::Sign(Width::Word | Width::Half) => SoftMmuExt::Sign32,
                LoadExtension::Sign(Width::Byte) => unreachable!("validated load extension"),
            };
            let (wb_target, wb_is_pre, wb_delta) = match addr.writeback {
                Some((base, offset, mode)) if offset != 0 => (
                    self.soft_mmu_wb_slot(base)?,
                    mode == IndexMode::Pre,
                    if mode == IndexMode::Pre { 0 } else { offset },
                ),
                _ => (TargetSlot::None, false, 0),
            };
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::GprLoad,
                size_log2: bytes.trailing_zeros() as u8,
                ext,
                wb_is_pre,
                wb_wrap32: false,
                target0: self.soft_mmu_load_slot(destination, destination_width)?,
                target1: TargetSlot::None,
                wb_target,
                wb_delta,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: restore_point,
                resume_label: cross_resume.unwrap_or(restore_label),
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_READ,
                prepare: CrossPrepare::None,
                reload_x16: false,
            });
            Some(cross)
        } else {
            None
        };
        self.emit_soft_mmu_translate(bytes, SoftMmuAccess::Read, cross_label, fault_point, false);
        self.prepare_soft_mmu_writeback(wb)?;
        self.restore_point(fault_point);
        let size = width.bits().trailing_zeros() - 3;
        if ordering == Ordering::Acquire {
            self.code
                .push_u32(0x08df_fc00 | (size << 30) | (16 << 5) | u32::from(target));
        } else {
            match x64_order {
                X64LoadOrder::Plain | X64LoadOrder::HalfBarrier => {
                    self.code.push_u32(
                        mem_uimm12_fields(0, 16) | (size << 30) | (opc << 22) | u32::from(target),
                    );
                }
                X64LoadOrder::Lrcpc2 => {
                    self.code.push_u32(encode_ldapur(width, opc, 0, target, 16));
                }
                X64LoadOrder::Lrcpc1 => {
                    self.code.push_u32(encode_ldapr(width, target, 16));
                    if lrcpc1_signed && target != 31 {
                        self.restore_point(ActivePoint {
                            memory: false,
                            ..fault_point
                        });
                        self.emit_x64_sign_extend(width, destination_width, target);
                    }
                }
            }
        }
        let mut bindings = before;
        if let Some(binding) = wb.committed_binding()
            && !(target == 17 && binding.register == destination)
        {
            bindings.push(binding);
        }
        if target == 17 {
            bindings.push(Self::load_result_binding(
                destination,
                destination_width,
                partial,
            )?);
        }
        self.memory_checkpoint(instruction, &bindings);
        if x64_order == X64LoadOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
        self.commit_soft_mmu_writeback(instruction, wb, &mut bindings)?;
        if target == 17 {
            self.write(destination, target, destination_width)?;
            bindings.retain(|binding| binding.register != destination);
            self.memory_checkpoint(instruction, &bindings);
        }
        if let Some(cross_acq) = cross_resume {
            dynasm!(self.code; .arch aarch64; b =>restore_label; =>cross_acq; dmb ish);
        }
        self.code.dynamic_label(restore_label);
        self.restore_point(restore_point);
        if let Some((index, saved)) = borrow {
            self.restore_temporary(index, saved);
            self.checkpoint(next_pc, 0, false);
        }
        Ok(())
    }

    pub(super) fn store_soft_mmu(
        &mut self,
        instruction: &Instruction,
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        if let MemoryAddress::Indexed { offset, .. } = address
            && (self.isa != Isa::A64 || !(-256..=255).contains(&offset))
        {
            return Err(CompileError::Unsupported("indexed memory address"));
        }
        let bytes = width.bits() / 8;
        let addr = self.soft_mmu_guest_address(address, instruction, Access::Write(source))?;
        let source_uses_17 = match source {
            Value::Immediate(0) | Value::Register(Register::Zero) => false,
            Value::Register(reg) => self.hardware_register(reg).is_none(),
            _ => true,
        };
        let source_reg = match source {
            Value::Register(reg) => Some(reg),
            _ => None,
        };
        let (wb, borrow) = self.plan_soft_mmu_wb(
            instruction,
            addr.writeback,
            source_uses_17,
            &[source_reg, addr.base_reg, addr.index_reg],
        )?;
        let before: Vec<Binding> = borrow
            .into_iter()
            .map(|(index, location)| Binding {
                register: Register::Gpr(index),
                location,
            })
            .collect();
        let before_layout = if before.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: before.clone(),
                ..Layout::default()
            })
        };
        let fault_point = self.make_point(Pc::Guest(instruction.pc), before_layout, true);
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        let restore_point = self.make_point(next_pc, before_layout, false);
        let restore_label = self.code.new_dynamic_label();
        let cross_rel = if ordering == Ordering::Release && bytes > 1 {
            Some(self.code.new_dynamic_label())
        } else {
            None
        };
        let cross_stub = if bytes > 1 {
            let cross = self.code.new_dynamic_label();
            let (target0, prepare) = match source {
                Value::Immediate(0) | Value::Register(Register::Zero) => {
                    (TargetSlot::Zero, CrossPrepare::None)
                }
                Value::Immediate(val) => (TargetSlot::SoftMmuVal0, CrossPrepare::Immediate(val)),
                Value::GuestPc(val) => (TargetSlot::SoftMmuVal0, CrossPrepare::GuestPc(val)),
                Value::Register(reg) => (self.soft_mmu_store_slot(reg)?, CrossPrepare::None),
            };
            let (wb_target, wb_is_pre, wb_delta) = match addr.writeback {
                Some((base, offset, mode)) if offset != 0 => (
                    self.soft_mmu_wb_slot(base)?,
                    mode == IndexMode::Pre,
                    if mode == IndexMode::Pre { 0 } else { offset },
                ),
                _ => (TargetSlot::None, false, 0),
            };
            let desc = SoftMmuCrossDesc::encode_normal(SoftMmuNormalDesc {
                op: SoftMmuOp::GprStore,
                size_log2: bytes.trailing_zeros() as u8,
                ext: SoftMmuExt::Zero64,
                wb_is_pre,
                wb_wrap32: false,
                target0,
                target1: TargetSlot::None,
                wb_target,
                wb_delta,
            });
            self.queue_soft_mmu_cross(SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: restore_point,
                resume_label: restore_label,
                desc,
                slow_brk: SOFT_MMU_BRK_SLOW_WRITE,
                prepare,
                reload_x16: false,
            });
            Some(cross)
        } else {
            None
        };
        self.emit_soft_mmu_translate(
            bytes,
            SoftMmuAccess::Write,
            cross_rel.or(cross_stub),
            fault_point,
            false,
        );
        self.prepare_soft_mmu_writeback(wb)?;
        let src_hw = self.read(source, 17)?;
        self.restore_point(fault_point);
        if ordering == Ordering::Release {
            let size = width.bits().trailing_zeros() - 3;
            self.code
                .push_u32(0x089f_fc00 | (size << 30) | (16 << 5) | u32::from(src_hw));
        } else {
            self.emit_x64_store(instruction.pc, width, src_hw, 16);
        }
        let mut bindings = before;
        if let Some(binding) = wb.committed_binding() {
            bindings.push(binding);
        }
        self.memory_checkpoint(instruction, &bindings);
        self.commit_soft_mmu_writeback(instruction, wb, &mut bindings)?;
        if let (Some(rel_label), Some(stub_label)) = (cross_rel, cross_stub) {
            dynasm!(self.code; .arch aarch64; b =>restore_label; =>rel_label);
            self.restore_point(crate::backend::ActivePoint {
                memory: false,
                ..fault_point
            });
            dynasm!(self.code; .arch aarch64; dmb ish; b =>stub_label);
        }
        self.code.dynamic_label(restore_label);
        self.restore_point(restore_point);
        if let Some((index, saved)) = borrow {
            self.restore_temporary(index, saved);
            self.checkpoint(next_pc, 0, false);
        }
        Ok(())
    }

    pub(in crate::backend::memory) fn plan_soft_mmu_wb(
        &mut self,
        instruction: &Instruction,
        writeback: Option<(Register, i16, IndexMode)>,
        x17_busy: bool,
        avoid: &[Option<Register>],
    ) -> Result<(SoftMmuWriteback, Option<(u8, Location)>), CompileError> {
        let Some((base, delta, _)) = writeback else {
            return Ok((SoftMmuWriteback::None, None));
        };
        if delta == 0 {
            return Ok((SoftMmuWriteback::None, None));
        }
        if let Some(hardware) = self.hardware_register(base) {
            return Ok((
                SoftMmuWriteback::HwGpr {
                    base,
                    hardware,
                    delta,
                },
                None,
            ));
        }
        if base == Register::Sp {
            return Ok((SoftMmuWriteback::Sp { delta }, None));
        }
        if !x17_busy {
            return Ok((
                SoftMmuWriteback::Register {
                    base,
                    reg: 17,
                    delta,
                },
                None,
            ));
        }
        let mask = avoid.iter().flatten().fold(0u32, |mask, reg| match reg {
            Register::Gpr(index) => mask | (1 << index),
            _ => mask,
        });
        let index = (0..31u8)
            .find(|index| {
                !Self::reserved(*index)
                    && mask & (1 << index) == 0
                    && !self.aliases.occupied(*index)
            })
            .ok_or(CompileError::Register)?;
        let saved = self.preserve_temporary(index, 0)?;
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(index),
                location: saved,
            }],
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        Ok((
            SoftMmuWriteback::Register {
                base,
                reg: index,
                delta,
            },
            Some((index, saved)),
        ))
    }
}
