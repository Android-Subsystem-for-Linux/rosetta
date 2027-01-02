//! x87 发射与内联 A64 快路径调度：热路径零跳板内联执行，异常/罕见边界落冷桩调用 Rust Helper。
mod arithmetic;
mod cache;
mod cache_emit;
mod cache_ops;
mod cache_sim;
mod compare;
mod load;
mod stack;
mod store;

pub(in crate::backend) use cache::X87SlowRun;

use super::*;
use crate::{
    backend::control::range::ConditionalBranch,
    helpers::{HelperId, x87, x87_transcendental},
    recovery::X87Completion,
};

/// 产物末尾发射的 x87 冷回退桩：从热路径条件跳入，调用原 Rust Helper 后跳回续点。
pub(in crate::backend) struct X87Fallback {
    label: DynamicLabel,
    resume: DynamicLabel,
    resume_pc: Option<Pc>,
    point: crate::backend::ActivePoint,
    base: (Layout, u32),
    pc: u64,
    length: u8,
    helper: HelperId,
    arg_reg: u8,
    arg_value: u64,
}

impl Compiler {
    pub(in crate::backend) fn finish_x87_fallbacks(&mut self) {
        let base = (self.recovery_base.clone(), self.recovery_base_id);
        for fallback in std::mem::take(&mut self.x87_fallbacks) {
            (self.recovery_base, self.recovery_base_id) = fallback.base;
            self.restore_point(fallback.point);
            self.code.dynamic_label(fallback.label);
            self.constant(fallback.arg_reg, fallback.arg_value);
            self.emit_x87_helper_call_at(fallback.pc, fallback.length, fallback.helper);
            if let Some(resume_pc) = fallback.resume_pc {
                self.checkpoint(resume_pc, 0, false);
            }
            let resume = fallback.resume;
            dynasm!(self.code; .arch aarch64; b =>resume);
        }
        (self.recovery_base, self.recovery_base_id) = base;
    }

    pub(in crate::backend) fn x64_x87(
        &mut self,
        instruction: &Instruction,
        operation: X87Operation,
    ) -> Result<(), CompileError> {
        match operation {
            X87Operation::Load { source } => return self.x87_load(instruction, source),
            X87Operation::Store { destination, pop } => {
                return self.x87_store(instruction, destination, pop);
            }
            X87Operation::StoreInteger {
                address,
                width,
                pop,
                truncate,
            } => return self.x87_store_integer(instruction, address, width, pop, truncate),
            X87Operation::Binary {
                kind,
                destination,
                source,
                pop,
            } => return self.x87_binary(instruction, kind, destination, source, pop),
            X87Operation::SaveState { address, size16 } => {
                return self.x64_x87_save_state(instruction, address, size16);
            }
            X87Operation::RestoreState { address, size16 } => {
                return self.x64_x87_restore_state(instruction, address, size16);
            }
            X87Operation::Wait => {
                self.x87_wait(instruction);
                return Ok(());
            }
            X87Operation::Sign { absolute } => {
                self.x87_sign(instruction, absolute);
                return Ok(());
            }
            X87Operation::Compare {
                other,
                ordered,
                result,
                pop,
            } => return self.x87_compare(instruction, other, ordered, result, pop),
            X87Operation::SquareRoot => self.emit_x87_helper_call(instruction, HelperId::X87Sqrt),
            X87Operation::RoundIntegral => {
                self.emit_x87_helper_call(instruction, HelperId::X87RoundIntegral);
            }
            X87Operation::Exchange { other } => {
                self.x87_exchange(instruction, other);
                return Ok(());
            }
            X87Operation::Examine => {
                self.constant(23, 0);
                self.emit_x87_helper_call(instruction, HelperId::X87Misc);
            }
            X87Operation::ConditionalMove { condition, source } => {
                let skip = self.code.new_dynamic_label();
                self.condition(Condition::X64(condition ^ 1), skip)?;
                self.constant(23, 1 | (u64::from(source & 7) << 8));
                self.emit_x87_helper_call(instruction, HelperId::X87Misc);
                self.code.dynamic_label(skip);
            }
            X87Operation::ClearExceptions => {
                self.load64(16, Frame::X87_STATUS);
                self.constant(17, 0x80ff_0000);
                dynasm!(self.code; .arch aarch64; bic x16, x16, x17);
                self.store64(16, Frame::X87_STATUS);
            }
            X87Operation::Free { index, pop } => {
                self.x87_free(instruction, index, pop);
                return Ok(());
            }
            X87Operation::StepTop { increment } => {
                self.x87_step_top(instruction, increment);
                return Ok(());
            }
            X87Operation::Transcendental(op) => {
                self.constant(23, x87_transcendental::encode_transcendental(op));
                self.emit_x87_helper_call(instruction, HelperId::X87Transcendental);
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x87_wait(&mut self, instruction: &Instruction) {
        self.load64(16, Frame::X87_STATUS);
        self.x87_dispatch_fault_bits(instruction.pc, instruction.length, 16, false);
    }

    /// 按 Linux `#MF` `si_code` 优先级检查未屏蔽 x87 异常位（`status_reg` 含 `Frame::X87_STATUS`）。
    /// `must_fault` 为 true 时，最后一个候选直接无条件跳转（避免冷分派桩落空）。
    pub(in crate::backend::control::x64) fn x87_dispatch_fault_bits(
        &mut self,
        pc: u64,
        length: u8,
        status_reg: u8,
        must_fault: bool,
    ) {
        dynasm!(self.code; .arch aarch64;
            bic x16, X(status_reg), X(status_reg), LSL 16;
            ubfx x16, x16, 16, 6
        );
        let ready = (!must_fault).then(|| self.code.new_dynamic_label());
        if let Some(ready) = ready {
            self.zero_condition(16, false, false, ready);
        }
        let priority = [
            (0, ExitKind::X64InvalidOperation),
            (2, ExitKind::X64DivideByZero),
            (3, ExitKind::X64Overflow),
            (1, ExitKind::X64Underflow),
            (4, ExitKind::X64Underflow),
            (5, ExitKind::X64InexactResult),
        ];
        for (index, (bit, kind)) in priority.into_iter().enumerate() {
            let fault = self.x64_fault_label_at(pc, length, kind);
            if must_fault && index + 1 == priority.len() {
                dynasm!(self.code; .arch aarch64; b =>fault);
            } else {
                self.x64_bit_condition(16, bit, true, fault);
            }
        }
        if let Some(ready) = ready {
            self.code.dynamic_label(ready);
        }
    }

    pub(super) fn x87_capture_source(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
    ) -> Result<Option<u64>, CompileError> {
        match source {
            X87Source::Stack(index) => Ok(Some(x87::encode_load_stack(index))),
            X87Source::Constant(constant) => Ok(Some(x87::encode_load_constant(constant))),
            X87Source::Memory { address, width } => {
                let bytes = match width {
                    X87Width::Single => 4,
                    X87Width::Double => 8,
                    X87Width::Extended => 10,
                };
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                        return Ok(None);
                    }
                    match width {
                        X87Width::Single => self.x64_soft_mmu_load_ea(
                            instruction,
                            Width::Word,
                            23,
                            0,
                            Pc::Guest(instruction.pc),
                            0,
                        ),
                        X87Width::Double => self.x64_soft_mmu_load_ea(
                            instruction,
                            Width::Double,
                            23,
                            0,
                            Pc::Guest(instruction.pc),
                            0,
                        ),
                        X87Width::Extended => self.x87_soft_mmu_ext_transfer(instruction, true),
                    }
                } else {
                    if !self.x64_memory_address(instruction, address, bytes)? {
                        return Ok(None);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    match width {
                        X87Width::Single => self.emit_x64_load(instruction.pc, Width::Word, 23, 16),
                        X87Width::Double => {
                            self.emit_x64_load(instruction.pc, Width::Double, 23, 16);
                        }
                        X87Width::Extended => {
                            self.emit_x64_load(instruction.pc, Width::Double, 23, 16);
                            self.emit_x64_load_offset(instruction.pc, Width::Half, 24, 16, 8, 17);
                        }
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                }
                Ok(Some(x87::encode_load_memory(width)))
            }
            X87Source::IntegerMemory { address, width } => {
                if !matches!(width, Width::Half | Width::Word | Width::Double) {
                    return Err(CompileError::Unsupported("x87 integer load width"));
                }
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(None);
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        0,
                        Pc::Guest(instruction.pc),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(None);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_load(width, 23, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                }
                Ok(Some(x87::encode_load_integer(width)))
            }
        }
    }

    pub(super) fn x87_soft_mmu_ext_transfer(&mut self, instruction: &Instruction, load: bool) {
        let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
        let resume_point = self.make_point(Pc::Guest(instruction.pc), 0, false);
        let cross = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        let desc =
            crate::soft_mmu::SoftMmuCrossDesc::encode_normal(crate::soft_mmu::SoftMmuNormalDesc {
                op: if load {
                    crate::soft_mmu::SoftMmuOp::X87ExtLoad
                } else {
                    crate::soft_mmu::SoftMmuOp::X87ExtStore
                },
                size_log2: 0,
                ext: crate::soft_mmu::SoftMmuExt::Zero64,
                wb_is_pre: false,
                wb_wrap32: false,
                target0: crate::soft_mmu::TargetSlot::HwGpr(23),
                target1: crate::soft_mmu::TargetSlot::HwGpr(24),
                wb_target: crate::soft_mmu::TargetSlot::None,
                wb_delta: 0,
            });
        self.queue_soft_mmu_cross(crate::backend::memory::SoftMmuCrossStub {
            label: cross,
            fault_point,
            resume_point,
            resume_label: done,
            desc,
            slow_brk: if load {
                crate::soft_mmu::SOFT_MMU_BRK_SLOW_READ
            } else {
                crate::soft_mmu::SOFT_MMU_BRK_SLOW_WRITE
            },
            prepare: crate::backend::memory::CrossPrepare::None,
            reload_x16: false,
        });
        self.emit_soft_mmu_translate(
            10,
            if load {
                crate::backend::memory::SoftMmuAccess::Read
            } else {
                crate::backend::memory::SoftMmuAccess::Write
            },
            Some(cross),
            fault_point,
            false,
        );
        self.restore_point(fault_point);
        if load {
            self.emit_x64_load(instruction.pc, Width::Double, 23, 16);
            self.emit_x64_load_offset(instruction.pc, Width::Half, 24, 16, 8, 17);
        } else {
            self.emit_x64_store(instruction.pc, Width::Double, 23, 16);
            self.emit_x64_store_offset(instruction.pc, Width::Half, 24, 16, 8, 17);
        }
        self.restore_point(resume_point);
        self.code.dynamic_label(done);
    }

    pub(super) fn x87_queue_fallback(
        &mut self,
        instruction: &Instruction,
        helper: HelperId,
        arg_reg: u8,
        arg_value: u64,
        resume: DynamicLabel,
        resume_pc: Option<Pc>,
    ) -> DynamicLabel {
        let label = self.code.new_dynamic_label();
        self.x87_fallbacks.push(X87Fallback {
            label,
            resume,
            resume_pc,
            point: self.active_point(),
            base: (self.recovery_base.clone(), self.recovery_base_id),
            pc: instruction.pc,
            length: instruction.length,
            helper,
            arg_reg,
            arg_value,
        });
        label
    }

    pub(super) fn x87_b_cond(&mut self, condition: u8, target: DynamicLabel) {
        self.conditional_branch(ConditionalBranch::Flags(condition), target);
    }

    pub(super) fn x87_cbz(&mut self, register: u8, wide: bool, target: DynamicLabel) {
        self.conditional_branch(
            ConditionalBranch::Zero {
                register,
                wide,
                nonzero: false,
            },
            target,
        );
    }

    pub(super) fn x87_cbnz(&mut self, register: u8, wide: bool, target: DynamicLabel) {
        self.conditional_branch(
            ConditionalBranch::Zero {
                register,
                wide,
                nonzero: true,
            },
            target,
        );
    }

    pub(super) fn x87_tbz(&mut self, register: u8, bit: u8, target: DynamicLabel) {
        self.conditional_branch(
            ConditionalBranch::Bit {
                register,
                bit,
                nonzero: false,
            },
            target,
        );
    }

    pub(super) fn x87_tbnz(&mut self, register: u8, bit: u8, target: DynamicLabel) {
        self.conditional_branch(
            ConditionalBranch::Bit {
                register,
                bit,
                nonzero: true,
            },
            target,
        );
    }

    /// 计算 `Frame.x87[phys]` 的宿主地址存入 `addr_reg`。
    pub(super) fn x87_slot_addr(&mut self, addr_reg: u8, phys_reg: u8) {
        dynasm!(self.code; .arch aarch64
            ; add XSP(addr_reg), x28, Frame::X87
            ; add X(addr_reg), X(addr_reg), X(phys_reg), lsl 4
        );
    }

    /// 读取 `FTW[phys]` 到 `tag_reg`（0..3），并把位移 `32 + 2*phys` 留在 `shift_reg`。
    pub(super) fn x87_read_tag(
        &mut self,
        tag_reg: u8,
        shift_reg: u8,
        status_reg: u8,
        phys_reg: u8,
    ) {
        dynasm!(self.code; .arch aarch64
            ; add X(shift_reg), X(phys_reg), X(phys_reg)
            ; add XSP(shift_reg), XSP(shift_reg), 32
            ; lsr X(tag_reg), X(status_reg), X(shift_reg)
            ; and XSP(tag_reg), X(tag_reg), 3
        );
    }

    /// 将 `status_reg` 中 `FTW[phys]`（已知当前为 `TAG_EMPTY = 3`）更新为 `tag_reg`（0..3），
    /// 破坏 `tag_reg`、`shift_reg`。
    pub(super) fn x87_set_tag_from_empty(
        &mut self,
        status_reg: u8,
        phys_reg: u8,
        tag_reg: u8,
        shift_reg: u8,
    ) {
        dynasm!(self.code; .arch aarch64
            ; add X(shift_reg), X(phys_reg), X(phys_reg)
            ; add XSP(shift_reg), XSP(shift_reg), 32
            ; eor XSP(tag_reg), X(tag_reg), 3
            ; lsl X(tag_reg), X(tag_reg), X(shift_reg)
            ; bic X(status_reg), X(status_reg), X(tag_reg)
        );
    }

    /// 将 `status_reg` 中 `FTW[phys]` 设为常量 `tag`（0..3），破坏 `tmp1`/`tmp2`。
    pub(super) fn x87_set_tag_const(
        &mut self,
        status_reg: u8,
        phys_reg: u8,
        tag: u64,
        tmp1: u8,
        tmp2: u8,
    ) {
        dynasm!(self.code; .arch aarch64
            ; add X(tmp1), X(phys_reg), X(phys_reg)
            ; add XSP(tmp1), XSP(tmp1), 32
            ; mov X(tmp2), 3
            ; lsl X(tmp2), X(tmp2), X(tmp1)
        );
        if tag == 3 {
            dynasm!(self.code; .arch aarch64; orr X(status_reg), X(status_reg), X(tmp2));
            return;
        }
        dynasm!(self.code; .arch aarch64; bic X(status_reg), X(status_reg), X(tmp2));
        if tag != 0 {
            dynasm!(self.code; .arch aarch64
                ; mov X(tmp2), tag
                ; lsl X(tmp2), X(tmp2), X(tmp1)
                ; orr X(status_reg), X(status_reg), X(tmp2)
            );
        }
    }

    /// 弹栈：`FTW[TOP] = EMPTY`，`TOP = (TOP + 1) & 7`。破坏 `tmp1`/`tmp2`。
    pub(super) fn x87_pop_status(&mut self, status_reg: u8, tmp1: u8, tmp2: u8) {
        dynasm!(self.code; .arch aarch64
            ; ubfx X(tmp1), X(status_reg), 27, 3
            ; add X(tmp2), X(tmp1), X(tmp1)
            ; add XSP(tmp2), XSP(tmp2), 32
            ; add XSP(tmp1), XSP(tmp1), 1
            ; bfi X(status_reg), X(tmp1), 27, 3
            ; mov X(tmp1), 3
            ; lsl X(tmp1), X(tmp1), X(tmp2)
            ; orr X(status_reg), X(status_reg), X(tmp1)
        );
    }

    /// 原子提交单槽写入（`Frame.x87[phys_reg]` + `Frame.x87_status`）：
    /// 中断在两条存储间触发时由 `X87Completion::WriteSlot` 前滚到 `next_pc`。
    pub(super) fn x87_commit_slot(
        &mut self,
        instruction: &Instruction,
        phys_reg: u8,
        sig_reg: u8,
        exp_reg: u8,
        status_reg: u8,
        addr_reg: u8,
    ) {
        self.x87_slot_addr(addr_reg, phys_reg);
        let commit_layout = self.layout(Layout {
            complete_x87: Some(Box::new(X87Completion::WriteSlot {
                slot_reg: phys_reg,
                sig_reg,
                exp_reg,
                status_reg,
            })),
            ..Layout::default()
        });
        let next_pc = Pc::Guest(instruction.next_pc_for(self.isa));
        self.checkpoint(next_pc, commit_layout, false);
        dynasm!(self.code; .arch aarch64; stp X(sig_reg), X(exp_reg), [X(addr_reg)]);
        self.store64(status_reg, Frame::X87_STATUS);
        self.checkpoint(next_pc, 0, false);
    }
}
