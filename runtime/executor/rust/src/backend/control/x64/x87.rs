//! x87 发射：全部 guest 访存（含先写内存后弹栈）留在 Arena，80 位软浮点与栈状态交由冷路径 Helper。
use super::*;
use crate::helpers::{HelperId, x87, x87_transcendental};

impl Compiler {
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
                self.constant(23, u64::from(absolute));
                self.emit_x87_helper_call(instruction, HelperId::X87Sign);
            }
            X87Operation::Compare {
                other,
                ordered,
                result,
                pop,
            } => {
                let Some(source_code) = self.x87_capture_source(instruction, other)? else {
                    return Ok(());
                };
                self.known_flags = None;
                self.constant(
                    25,
                    x87::encode_compare(
                        source_code,
                        ordered,
                        result == X87CompareResult::Rflags,
                        pop,
                    ),
                );
                self.emit_x87_helper_call(instruction, HelperId::X87Compare);
            }
            X87Operation::SquareRoot => self.emit_x87_helper_call(instruction, HelperId::X87Sqrt),
            X87Operation::RoundIntegral => {
                self.emit_x87_helper_call(instruction, HelperId::X87RoundIntegral);
            }
            X87Operation::Exchange { other } => {
                self.constant(23, u64::from(other));
                self.emit_x87_helper_call(instruction, HelperId::X87Exchange);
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
                self.constant(23, 2 | (u64::from(index & 7) << 8) | (u64::from(pop) << 11));
                self.emit_x87_helper_call(instruction, HelperId::X87Misc);
            }
            X87Operation::StepTop { increment } => {
                self.constant(23, 3 | (u64::from(increment) << 8));
                self.emit_x87_helper_call(instruction, HelperId::X87Misc);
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
        // Linux #MF si_code 优先级。非规格化输入与下溢共用 FPE_FLTUND。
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

    fn x87_capture_source(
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

    fn x87_load(
        &mut self,
        instruction: &Instruction,
        source: X87Source,
    ) -> Result<(), CompileError> {
        let Some(code) = self.x87_capture_source(instruction, source)? else {
            return Ok(());
        };
        self.constant(25, code);
        self.emit_x87_helper_call(instruction, HelperId::X87Load);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x87_binary(
        &mut self,
        instruction: &Instruction,
        kind: X87Binary,
        destination: u8,
        source: X87Source,
        pop: bool,
    ) -> Result<(), CompileError> {
        if matches!(source, X87Source::Constant(_)) {
            return Err(CompileError::Unsupported("x87 arithmetic constant source"));
        }
        let Some(source_code) = self.x87_capture_source(instruction, source)? else {
            return Ok(());
        };
        self.constant(25, x87::encode_binary(kind, destination, source_code, pop));
        self.emit_x87_helper_call(instruction, HelperId::X87Binary);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x87_store(
        &mut self,
        instruction: &Instruction,
        destination: X87Destination,
        pop: bool,
    ) -> Result<(), CompileError> {
        let X87Destination::Memory { address, width } = destination else {
            let X87Destination::Stack(index) = destination else {
                unreachable!("only Stack and Memory variants exist");
            };
            self.constant(23, x87::encode_store_stack(index, pop));
            self.emit_x87_helper_call(instruction, HelperId::X87Store);
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            return Ok(());
        };
        let bytes = match width {
            X87Width::Single => 4,
            X87Width::Double => 8,
            X87Width::Extended => 10,
        };
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; fmov d16, x16);
        self.constant(23, x87::encode_store_memory(width, pop));
        self.emit_x87_helper_call(instruction, HelperId::X87Store);
        // Helper 仅返回待写值（x23/x24）与最终 X87_STATUS（x25）；跳板保留 q16（目的地址），
        // 先在 Arena 写回 guest 内存成功后再提交弹栈与状态字。
        dynasm!(self.code; .arch aarch64; fmov x16, d16);
        if soft_mmu {
            match width {
                X87Width::Single => self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Word,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                ),
                X87Width::Double => self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Double,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                ),
                X87Width::Extended => self.x87_soft_mmu_ext_transfer(instruction, false),
            }
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            match width {
                X87Width::Single => self.emit_x64_store(instruction.pc, Width::Word, 23, 16),
                X87Width::Double => self.emit_x64_store(instruction.pc, Width::Double, 23, 16),
                X87Width::Extended => {
                    self.emit_x64_store(instruction.pc, Width::Double, 23, 16);
                    self.emit_x64_store_offset(instruction.pc, Width::Half, 24, 16, 8, 17);
                }
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x87_soft_mmu_ext_transfer(&mut self, instruction: &Instruction, load: bool) {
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

    fn x87_store_integer(
        &mut self,
        instruction: &Instruction,
        address: Address,
        width: Width,
        pop: bool,
        truncate: bool,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Half | Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x87 integer store width"));
        }
        let bytes = width.bits() / 8;
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        if soft_mmu {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; fmov d16, x16);
        self.constant(23, x87::encode_store_integer(width, truncate, pop));
        self.emit_x87_helper_call(instruction, HelperId::X87StoreInteger);
        dynasm!(self.code; .arch aarch64; fmov x16, d16);
        if soft_mmu {
            self.x64_soft_mmu_store_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            self.emit_store(width, 23, 16);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        self.store64(25, Frame::X87_STATUS);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }
}
