//! x64 near 控制转移：完整目标与精确提交，CALL/RET 使用真实 guest 栈。
mod atomic;
pub(in crate::backend) use atomic::AtomicResume;
mod bit_test;
mod bitcount;
mod bmi;
mod byteswap;
mod carry;
mod cmpxchg16b;
mod cmpxchg8b;
mod commit;
mod compare_string;
mod cpuid;
mod crc32;
mod direction;
mod divide;
mod double_shift;
mod fx;
mod helper;
mod memory;
mod mmx;
mod multiply;
mod mulx;
mod permute;
mod rotate;
mod select;
mod shift;
mod shiftx;
mod signfill;
mod stack;
mod string;
mod string_compare;
mod tsc;
mod unary;
mod x86;
mod x87;
pub(in crate::backend) use x87::{X87Fallback, X87SlowRun};
mod xsave;
use crate::{
    backend::{
        CompileError, Compiler,
        control::{ExitTarget, PendingTransfer},
        memory::{DMB_ISH, DMB_ISHLD, X64LoadOrder, X64StoreOrder},
    },
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

impl Compiler {
    pub(in crate::backend) fn x64_jump(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        let target = self.x64_folded_target(target);
        if let Operand::Value(Value::Immediate(address)) = target {
            let canonical = self.isa != Isa::X64
                || self
                    .x64_address_width
                    .expect("validated x64 target")
                    .is_canonical(address);
            if canonical
                && self.isa == Isa::X64
                && self.native.is_some()
                && let Some(bridge) = self.reads.bridge().filter(|bridge| bridge.pc == address)
            {
                self.emit_bridge_direct(Pc::Guest(instruction.pc), bridge);
                return Ok(());
            }
            return self.exit(
                if canonical {
                    ExitKind::Jump
                } else {
                    ExitKind::X64GeneralProtection
                },
                Value::Immediate(if canonical { address } else { instruction.pc }),
                instruction.length,
            );
        }
        let Some(register) = self.x64_capture_target(instruction, target)? else {
            return Ok(());
        };
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.exit_saved(
            ExitKind::Jump,
            instruction.length,
            ExitTarget::Register(register),
            Some(PendingTransfer {
                pc: instruction.pc,
                fault,
                pop: 0,
            }),
        );
        Ok(())
    }

    pub(in crate::backend) fn x64_call(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported("x64 CALL in non-x86 source"));
        }
        let x86 = self.isa == Isa::X86;
        let target = match self.x64_folded_target(target) {
            Operand::Value(Value::Immediate(address))
                if !x86
                    && !self
                        .x64_address_width
                        .expect("validated x64 target")
                        .is_canonical(address) =>
            {
                return self.exit(
                    ExitKind::X64GeneralProtection,
                    Value::Immediate(instruction.pc),
                    instruction.length,
                );
            }
            Operand::Value(Value::Immediate(address)) => ExitTarget::Constant(address),
            target => {
                let Some(register) = self.x64_capture_target(instruction, target)? else {
                    return Ok(());
                };
                if !x86 {
                    // 压栈是可见副作用，非规范目标必须在它之前报告 #GP。
                    let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
                    self.x64_canonical_register(register, fault);
                }
                ExitTarget::Register(register)
            }
        };
        let bytes = if x86 { 4u32 } else { 8u32 };
        let next_pc = instruction.next_pc_for(self.isa);
        // `call $+5`（`target == next_pc`）为 x86 PIC 获取 PC 惯用法，不配对 `RET`，跳过 RAS 避免污染硬件 RSB。
        let ras_next_pc = (self.native.is_some()
            && next_pc >> crate::state::JumpLayout::GUEST_BITS == 0
            && target != ExitTarget::Constant(next_pc))
        .then_some(next_pc);
        if self.is_soft_mmu(instruction.pc) {
            // x23 可能承载目标寄存器，返回地址存入 x24（避让 Soft-MMU 占用的 x16/x17）。
            self.guest_constant(24, next_pc);
            if x86 {
                dynasm!(self.code; .arch aarch64; sub w16, w4, bytes);
            } else {
                dynasm!(self.code; .arch aarch64; sub x16, x4, bytes);
            }
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            let done_point = self.make_point(target.point(), 0, false);
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let desc = crate::soft_mmu::SoftMmuCrossDesc::encode_normal(
                crate::soft_mmu::SoftMmuNormalDesc {
                    op: crate::soft_mmu::SoftMmuOp::GprStore,
                    size_log2: bytes.trailing_zeros() as u8,
                    ext: crate::soft_mmu::SoftMmuExt::Zero64,
                    wb_is_pre: true,
                    wb_wrap32: x86,
                    target0: crate::soft_mmu::TargetSlot::HwGpr(24),
                    target1: crate::soft_mmu::TargetSlot::None,
                    wb_target: crate::soft_mmu::TargetSlot::HwGpr(4),
                    wb_delta: 0,
                },
            );
            self.queue_soft_mmu_cross(crate::backend::memory::SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point: done_point,
                resume_label: done,
                desc,
                slow_brk: crate::soft_mmu::SOFT_MMU_BRK_SLOW_WRITE,
                prepare: crate::backend::memory::CrossPrepare::None,
                reload_x16: false,
            });
            self.emit_soft_mmu_translate(
                bytes as u8,
                crate::backend::memory::SoftMmuAccess::Write,
                Some(cross),
                fault_point,
                false,
            );
            self.x64_sub_sp(bytes);
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(4),
                    location: Location::Displaced {
                        hardware: 4,
                        delta: i64::from(bytes),
                    },
                }],
                ..Layout::default()
            });
            let width = if x86 { Width::Word } else { Width::Double };
            self.checkpoint(Pc::Guest(instruction.pc), layout, true);
            self.emit_x64_store(instruction.pc, width, 24, 16);
            self.code.dynamic_label(done);
            self.restore_point(done_point);
            if ras_next_pc.is_some() {
                dynasm!(self.code; .arch aarch64; mov x17, x24);
            }
            self.exit_call(instruction.length, target, ras_next_pc);
            return Ok(());
        }
        let width = if x86 { Width::Word } else { Width::Double };
        self.guest_constant(17, next_pc);
        // 压栈 store 是 CALL 的提交点；之后按转移目标恢复。
        self.x64_stack_push_direct(instruction, width, 17);
        self.checkpoint(target.point(), 0, false);
        self.exit_call(instruction.length, target, ras_next_pc);
        Ok(())
    }

    /// 来源折叠了常数内存目标的 4/8 字节时（见 [`crate::source::Reads`]），目标就是读到的值，
    /// 不再访存。
    fn x64_folded_target(&mut self, target: Operand) -> Operand {
        if let Operand::Memory(address) = target
            && let Some((address, _)) = address.constant()
            && let Some(value) = if self.isa == Isa::X86 {
                self.reads.u32_at(address).map(u64::from)
            } else {
                self.reads.u64_at(address)
            }
        {
            // 值是 guest 数据，不随产物的 guest PC 平移。
            self.rebase_safe = false;
            return Operand::Value(Value::Immediate(value));
        }
        target
    }

    /// 动态目标所在的原生寄存器：guest GPR 本身（出口不改写它），或捕获到 x23。
    /// CALL RSP/ESP 的目标是压栈前的旧 x4，也须捕获。None 表示常数地址已发射必然
    /// 发生的原指令异常。
    fn x64_capture_target(
        &mut self,
        instruction: &Instruction,
        target: Operand,
    ) -> Result<Option<u8>, CompileError> {
        let x86 = self.isa == Isa::X86;
        match target {
            Operand::Value(value) => {
                let register = self.read(value, 23)?;
                if x86 {
                    dynasm!(self.code; .arch aarch64; mov w23, W(register));
                } else if matches!(register, 0..=3 | 5..=15 | 23) {
                    return Ok(Some(register));
                } else {
                    self.code
                        .push_u32(0xaa00_03f7 | (u32::from(register) << 16)); // MOV X23, Xn
                }
            }
            Operand::Memory(address) => {
                let bytes = if x86 { 4 } else { 8 };
                if self.x64_constant_fault(instruction, address, bytes)? {
                    return Ok(None);
                }
                let width = if x86 { Width::Word } else { Width::Double };
                self.x64_load_source(instruction, address, width, 23)?;
            }
        }
        Ok(Some(23))
    }

    pub(in crate::backend) fn x64_return(
        &mut self,
        instruction: &Instruction,
        pop_bytes: u16,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported("x64 RET in non-x86 source"));
        }
        let x86 = self.isa == Isa::X86;
        let width = if x86 { Width::Word } else { Width::Double };
        if self.is_soft_mmu(instruction.pc) {
            self.x64_guest_stack_top();
            self.x64_soft_mmu_load_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
        } else {
            let order = self.x64_load_order(instruction.pc);
            if matches!(order, X64LoadOrder::Lrcpc2 | X64LoadOrder::Lrcpc1) {
                self.x64_stack_top();
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_x64_load(instruction.pc, width, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            } else {
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                if x86 {
                    dynasm!(self.code; .arch aarch64; ldr w23, [x27, x4]);
                } else {
                    dynasm!(self.code; .arch aarch64; ldr x23, [x27, x4]);
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                if order == X64LoadOrder::HalfBarrier {
                    self.code.push_u32(DMB_ISHLD);
                }
            }
        }
        let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        self.exit_saved(
            ExitKind::Return,
            instruction.length,
            ExitTarget::Register(23),
            Some(PendingTransfer {
                pc: instruction.pc,
                fault,
                pop: u32::from(pop_bytes) + if x86 { 4 } else { 8 },
            }),
        );
        Ok(())
    }

    fn preserve_deferred_layout(&mut self) -> u32 {
        self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        })
    }

    pub(in crate::backend) fn emit_load(&mut self, width: Width, dst: u8, base: u8) {
        self.emit_x64_load(self.current_pc, width, dst, base);
    }

    pub(in crate::backend) fn emit_store(&mut self, width: Width, src: u8, base: u8) {
        self.emit_x64_store(self.current_pc, width, src, base);
    }

    pub(in crate::backend) fn x64_fault_label(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
    ) -> DynamicLabel {
        self.x64_fault_label_at(instruction.pc, instruction.length, kind)
    }

    pub(in crate::backend::control::x64) fn x64_fault_label_at(
        &mut self,
        pc: u64,
        length: u8,
        kind: ExitKind,
    ) -> DynamicLabel {
        if let Some((label, ..)) = self.x64_faults.iter().find(|(_, entry, _, fault, layout)| {
            *entry == pc && *fault == kind && *layout == self.active_layout
        }) {
            return *label;
        }
        let label = self.code.new_dynamic_label();
        self.x64_faults
            .push((label, pc, length, kind, self.active_layout));
        label
    }

    pub(in crate::backend) fn finish_x64_faults(&mut self) -> Result<(), CompileError> {
        for (label, pc, length, layout_id) in std::mem::take(&mut self.x87_fault_dispatches) {
            self.checkpoint(Pc::Guest(pc), layout_id, false);
            self.code.dynamic_label(label);
            self.x87_dispatch_fault_bits(pc, length, 23, true);
        }
        for (label, pc, length, kind, layout_id) in std::mem::take(&mut self.x64_faults) {
            let (fault_flags, fpcr, saved_vectors, x87_cache) = self
                .layouts
                .iter()
                .find_map(|(layout, &id)| {
                    (id == layout_id).then_some((
                        layout.fault_flags,
                        layout.fpcr,
                        layout.saved_vectors,
                        layout.x87_cache,
                    ))
                })
                .expect("fault label has a published recovery layout");
            self.checkpoint(Pc::Guest(pc), layout_id, false);
            self.code.dynamic_label(label);
            if let Some(register) = fault_flags {
                self.store64(register, Frame::FLAGS);
                for register in 19..23 {
                    self.load64(register, Frame::DEFERRED + u32::from(register - 19) * 8);
                }
                self.checkpoint(Pc::Guest(pc), 0, false);
            }
            if let Some(location) = fpcr {
                let Location::Hardware(register) = location else {
                    return Err(CompileError::Unsupported("x64 fault FPCR location"));
                };
                self.code.push_u32(0xd51b_4400 | u32::from(register));
            }
            for index in 0..32u8 {
                if saved_vectors & (1 << index) != 0 {
                    self.vector_frame_access(index, index, true);
                }
            }
            if let Some(cache_state) = x87_cache {
                self.x87_cache_emit_flush(cache_state);
                self.checkpoint(Pc::Guest(pc), 0, false);
            }
            self.exit(kind, Value::Immediate(pc), length)?;
        }
        Ok(())
    }
}
