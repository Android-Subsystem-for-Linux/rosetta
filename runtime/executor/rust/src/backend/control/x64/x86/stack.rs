//! x86 批量栈操作（PUSHA/PUSHAD、POPA/POPAD 与 ENTER）。

use super::super::*;
use crate::backend::memory::encode_ldapr;

impl Compiler {
    pub(super) fn x86_push_all(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X86 || !matches!(width, Width::Half | Width::Word) {
            return Err(CompileError::Unsupported("x86 PUSHA/PUSHAD mode or width"));
        }
        let step = width.bits() / 8;
        let total = step * 8;
        if self.is_soft_mmu(instruction.pc) {
            // 先探查首尾两字节写权限，保证任一页写故障时零部分写入。
            dynasm!(self.code; .arch aarch64; sub w23, w4, u32::from(total); mov x16, x23);
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            self.emit_soft_mmu_translate(
                1,
                crate::backend::memory::SoftMmuAccess::Write,
                None,
                fault_point,
                false,
            );
            dynasm!(self.code; .arch aarch64; add w16, w23, u32::from(total - 1));
            self.emit_soft_mmu_translate(
                1,
                crate::backend::memory::SoftMmuAccess::Write,
                None,
                fault_point,
                false,
            );
            for slot in 0..8u32 {
                let reg = (7 - slot) as u8;
                let offset = slot * u32::from(step);
                if offset == 0 {
                    dynasm!(self.code; .arch aarch64; mov x16, x23);
                } else {
                    dynasm!(self.code; .arch aarch64; add w16, w23, offset);
                }
                self.x64_soft_mmu_store_ea(
                    instruction,
                    width,
                    reg,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                );
            }
            dynasm!(self.code; .arch aarch64; sub w4, w4, u32::from(total));
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; sub w16, w4, u32::from(total); add x16, x27, x16);
        self.x64_write_probe(instruction, total, true);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // 压栈顺序 EAX, ECX, EDX, EBX, old_ESP, EBP, ESI, EDI；[new_ESP + k*step] 对应 Gpr(7 - k)。
        for slot in 0..8u32 {
            let reg = (7 - slot) as u8;
            let offset = slot * u32::from(step);
            self.emit_x64_store_offset(instruction.pc, width, reg, 16, offset, 17);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; sub w4, w4, u32::from(total));
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(super) fn x86_pop_all(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X86 || !matches!(width, Width::Half | Width::Word) {
            return Err(CompileError::Unsupported("x86 POPA/POPAD mode or width"));
        }
        const SLOTS: [(u32, u8, u8); 7] = [
            (0, 7, 17), // EDI
            (1, 6, 23), // ESI
            (2, 5, 24), // EBP
            (4, 3, 25), // EBX (slot 3 = ESP skipped)
            (5, 2, 26), // EDX
            (6, 1, 29), // ECX
            (7, 0, 30), // EAX
        ];
        let step = width.bits() / 8;
        let total = step * 8;
        if self.is_soft_mmu(instruction.pc) {
            // 先读槽 1..7 到 x23..x30，最后读槽 0 经 SoftMmuVal0/x16 再移入 w17，避让 x16/x17。
            for &(slot, _, scratch) in &SLOTS[1..] {
                let offset = slot * u32::from(step);
                dynasm!(self.code; .arch aarch64; add w16, w4, offset);
                self.x64_soft_mmu_load_ea(
                    instruction,
                    width,
                    scratch,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                );
            }
            dynasm!(self.code; .arch aarch64; mov w16, w4);
            let fault_point = self.make_point(Pc::Guest(instruction.pc), 0, true);
            let resume_point = self.make_point(Pc::Guest(instruction.pc), 0, false);
            let cross = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            let desc = crate::soft_mmu::SoftMmuCrossDesc::encode_normal(
                crate::soft_mmu::SoftMmuNormalDesc {
                    op: crate::soft_mmu::SoftMmuOp::GprLoad,
                    size_log2: step.trailing_zeros() as u8,
                    ext: crate::soft_mmu::SoftMmuExt::Zero64,
                    wb_is_pre: false,
                    wb_wrap32: false,
                    target0: crate::soft_mmu::TargetSlot::SoftMmuVal0,
                    target1: crate::soft_mmu::TargetSlot::None,
                    wb_target: crate::soft_mmu::TargetSlot::None,
                    wb_delta: 0,
                },
            );
            self.queue_soft_mmu_cross(crate::backend::memory::SoftMmuCrossStub {
                label: cross,
                fault_point,
                resume_point,
                resume_label: done,
                desc,
                slow_brk: crate::soft_mmu::SOFT_MMU_BRK_SLOW_READ,
                prepare: crate::backend::memory::CrossPrepare::None,
                reload_x16: true,
            });
            self.emit_soft_mmu_translate(
                step,
                crate::backend::memory::SoftMmuAccess::Read,
                Some(cross),
                fault_point,
                false,
            );
            self.restore_point(fault_point);
            self.emit_x64_load(instruction.pc, width, 16, 16);
            self.restore_point(resume_point);
            self.code.dynamic_label(done);
            dynasm!(self.code; .arch aarch64; mov w17, w16);
        } else {
            self.x64_stack_top();
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            if self.x64_load_order(instruction.pc) == X64LoadOrder::Lrcpc1 {
                // 槽 0 写入 x17，后续槽原地推进 x16（不占用 x17）以保留升序故障顺序。
                let mut prev_offset = 0u32;
                for (slot, _, scratch) in SLOTS {
                    let offset = slot * u32::from(step);
                    let delta = offset - prev_offset;
                    if delta != 0 {
                        // ADD X16, X16, #delta
                        self.emit_non_memory_word(0x9100_0210 | (delta << 10));
                        prev_offset = offset;
                    }
                    self.code.push_u32(encode_ldapr(width, scratch, 16));
                }
            } else {
                for (slot, _, scratch) in SLOTS {
                    let offset = slot * u32::from(step);
                    self.emit_x64_load_offset(instruction.pc, width, scratch, 16, offset, 17);
                }
            }
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        let bindings = SLOTS
            .into_iter()
            .map(|(_, gpr, scratch)| Binding {
                register: Register::Gpr(gpr),
                location: if width == Width::Half {
                    Location::Partial {
                        hardware: scratch,
                        original: gpr,
                        shift: 0,
                        width: Width::Half,
                    }
                } else {
                    Location::Hardware(scratch)
                },
            })
            .collect();
        let next_pc = instruction.next_pc_for(self.isa);
        let layout = self.layout(Layout {
            bindings,
            ..Layout::default()
        });
        dynasm!(self.code; .arch aarch64; add w4, w4, u32::from(total));
        self.checkpoint(Pc::Guest(next_pc), layout, false);
        for (_, gpr, scratch) in SLOTS {
            self.write(Register::Gpr(gpr), scratch, width)?;
        }
        self.checkpoint(Pc::Guest(next_pc), 0, false);
        Ok(())
    }

    fn x86_sub_ptr(&mut self, dst: u8, src: u8, imm: u32) {
        if self.isa == Isa::X86 {
            dynasm!(self.code; .arch aarch64; sub WSP(dst), WSP(src), imm);
        } else {
            dynasm!(self.code; .arch aarch64; sub XSP(dst), XSP(src), imm);
        }
    }

    pub(super) fn x86_enter(
        &mut self,
        instruction: &Instruction,
        frame_size: u16,
        nesting: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let step = u32::from(self.x64_stack_bytes(instruction, width)?);
        let nesting = nesting & 31;
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        self.x86_sub_ptr(23, 4, step);
        if soft_mmu {
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_soft_mmu_store_ea(instruction, width, 5, 0, Pc::Guest(instruction.pc), 0);
        } else {
            dynasm!(self.code; .arch aarch64; add x16, x27, x23);
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            self.emit_store(width, 5, 16);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        }
        dynasm!(self.code; .arch aarch64; mov x24, x23);
        if nesting > 0 {
            if nesting > 1 {
                let copy = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; mov x25, x5; mov x26, u64::from(nesting - 1); =>copy);
                self.x86_sub_ptr(25, 25, step);
                if soft_mmu {
                    // 影子关闭，使用 x29 跨 Soft-MMU 暂存复制的帧指针（避让 x17）。
                    dynasm!(self.code; .arch aarch64; mov x16, x25);
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        29,
                        0,
                        Pc::Guest(instruction.pc),
                        0,
                    );
                    self.x86_sub_ptr(24, 24, step);
                    dynasm!(self.code; .arch aarch64; mov x16, x24);
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        29,
                        0,
                        Pc::Guest(instruction.pc),
                        0,
                    );
                } else {
                    dynasm!(self.code; .arch aarch64; add x16, x27, x25);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_load(width, 17, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                    self.x86_sub_ptr(24, 24, step);
                    dynasm!(self.code; .arch aarch64; add x16, x27, x24);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_store(width, 17, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                }
                dynasm!(self.code; .arch aarch64; sub x26, x26, 1; cbnz x26, =>copy);
            }
            self.x86_sub_ptr(24, 24, step);
            if soft_mmu {
                dynasm!(self.code; .arch aarch64; mov x16, x24);
                self.x64_soft_mmu_store_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
            } else {
                dynasm!(self.code; .arch aarch64; add x16, x27, x24);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_store(width, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            }
        }
        if frame_size != 0 {
            self.constant(17, u64::from(frame_size));
            if self.isa == Isa::X86 {
                dynasm!(self.code; .arch aarch64; sub w24, w24, w17);
            } else {
                dynasm!(self.code; .arch aarch64; sub x24, x24, x17);
            }
        }
        let next_pc = instruction.next_pc_for(self.isa);
        let bp_loc = if width == Width::Half {
            Location::Partial {
                hardware: 23,
                original: 5,
                shift: 0,
                width: Width::Half,
            }
        } else {
            Location::Hardware(23)
        };
        let layout = self.layout(Layout {
            bindings: vec![
                Binding {
                    register: Register::Gpr(5),
                    location: bp_loc,
                },
                Binding {
                    register: Register::Gpr(4),
                    location: Location::Hardware(24),
                },
            ],
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(next_pc), layout, false);
        self.write(Register::Gpr(5), 23, width)?;
        dynasm!(self.code; .arch aarch64; mov x4, x24);
        self.checkpoint(Pc::Guest(next_pc), 0, false);
        Ok(())
    }
}
