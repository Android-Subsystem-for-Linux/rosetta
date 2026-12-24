//! x86 家族补充指令（CLC/STC/CMC、LAHF/SAHF、LOOP*、PUSHAD/POPAD、ENTER、XLAT、BCD、ARPL 与段寄存器操作）。
use super::*;
use crate::helpers::HelperId;

impl Compiler {
    pub(in crate::backend) fn x86_operation(
        &mut self,
        instruction: &Instruction,
        operation: X86Operation,
    ) -> Result<(), CompileError> {
        if !self.isa.is_x86_family() {
            return Err(CompileError::Unsupported("x86 operation in non-x86 source"));
        }
        match operation {
            X86Operation::CarryFlag(op) => self.x86_carry_flag(instruction, op),
            X86Operation::Lahf => self.x86_flags_ah(instruction, true),
            X86Operation::Sahf => self.x86_flags_ah(instruction, false),
            X86Operation::Loop {
                count_width,
                condition,
                target,
            } => self.x86_loop(instruction, count_width, condition, target),
            X86Operation::PushAll { width } => self.x86_push_all(instruction, width),
            X86Operation::PopAll { width } => self.x86_pop_all(instruction, width),
            X86Operation::Enter {
                frame_size,
                nesting,
                width,
            } => self.x86_enter(instruction, frame_size, nesting, width),
            X86Operation::Xlat {
                address_width,
                segment,
            } => self.x86_xlat(instruction, address_width, segment),
            X86Operation::Bcd(op) => self.x86_bcd(instruction, op),
            X86Operation::Arpl {
                destination,
                source,
            } => self.x86_arpl(instruction, destination, source),
            X86Operation::ReadSegment {
                segment,
                destination,
                width,
            } => self.x86_read_segment(instruction, segment, destination, width),
            X86Operation::PushSegment { segment, width } => {
                self.x86_push_segment(instruction, segment, width)
            }
            X86Operation::WriteSegment { segment, source } => {
                self.x86_write_segment(instruction, segment, source)
            }
            X86Operation::PopSegment { segment, width } => {
                self.x86_pop_segment(instruction, segment, width)
            }
        }
    }

    fn x86_carry_flag(
        &mut self,
        instruction: &Instruction,
        op: X86CarryOp,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match op {
            X86CarryOp::Clear => dynasm!(self.code; .arch aarch64; mov x17, xzr),
            X86CarryOp::Set => dynasm!(self.code; .arch aarch64; mov x17, 1),
            X86CarryOp::Complement => {
                let carry = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                self.condition(Condition::X64(2), carry)?;
                dynasm!(self.code; .arch aarch64; mov x17, 1; b =>done; =>carry; mov x17, xzr; =>done);
            }
        }
        self.x64_bit_test_patch();
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_flags_ah(&mut self, instruction: &Instruction, load: bool) -> Result<(), CompileError> {
        let slow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.zero_condition(22, true, true, slow);
        self.load64(16, Frame::FLAGS);
        self.constant(17, 0xd5);
        if load {
            dynasm!(self.code; .arch aarch64;
                and x16, x16, x17;
                orr x16, x16, 2;
                bfi x0, x16, 8, 8
            );
        } else {
            dynasm!(self.code; .arch aarch64;
                ubfx x23, x0, 8, 8;
                bic x16, x16, x17;
                and x23, x23, x17;
                orr x16, x16, x23
            );
            self.store64(16, Frame::FLAGS);
        }
        dynasm!(self.code; .arch aarch64; b =>done; =>slow);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.constant(23, u64::from(load));
        // LAHF 写回 RAX（bit 0），SAHF 只写标志。
        self.emit_helper_call(HelperId::X86Flags, if load { 1 } else { 0 });
        self.code.dynamic_label(done);
        self.known_flags = None;
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_loop(
        &mut self,
        instruction: &Instruction,
        count_width: Width,
        condition: Option<bool>,
        target: u64,
    ) -> Result<(), CompileError> {
        let not_taken = self.code.new_dynamic_label();
        if let Some(want_zf) = condition {
            // LOOPE (want_zf=true): ZF=0 (JNE=5) 时不跳；LOOPNE (want_zf=false): ZF=1 (JE=4) 时不跳。
            self.condition(Condition::X64(if want_zf { 5 } else { 4 }), not_taken)?;
        }
        match count_width {
            Width::Half => dynasm!(self.code; .arch aarch64; sub w16, w1, 1; and w16, w16, 0xffff),
            Width::Word => dynasm!(self.code; .arch aarch64; sub w16, w1, 1),
            Width::Double => dynasm!(self.code; .arch aarch64; sub x16, x1, 1),
            Width::Byte => return Err(CompileError::Unsupported("x86 LOOP byte count width")),
        }
        self.zero_condition(16, count_width == Width::Double, false, not_taken);
        let canonical = self.isa != Isa::X64
            || self
                .x64_address_width
                .expect("validated x64 target")
                .is_canonical(target);
        if !canonical {
            self.exit(
                ExitKind::X64GeneralProtection,
                Value::Immediate(instruction.pc),
                instruction.length,
            )?;
        } else {
            match count_width {
                Width::Half => dynasm!(self.code; .arch aarch64; bfi x1, x16, 0, 16),
                Width::Word => dynasm!(self.code; .arch aarch64; mov w1, w16),
                Width::Double => dynasm!(self.code; .arch aarch64; mov x1, x16),
                Width::Byte => unreachable!(),
            }
            self.checkpoint(Pc::Guest(target), 0, false);
            if let Some(&label) = self.labels.get(&target) {
                dynasm!(self.code; .arch aarch64; b =>label);
            } else {
                self.exit(ExitKind::Jump, Value::Immediate(target), instruction.length)?;
            }
        }
        self.code.dynamic_label(not_taken);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        match count_width {
            Width::Half => {
                dynasm!(self.code; .arch aarch64; sub w16, w1, 1; bfi x1, x16, 0, 16);
            }
            Width::Word => dynasm!(self.code; .arch aarch64; sub w1, w1, 1),
            Width::Double => dynasm!(self.code; .arch aarch64; sub x1, x1, 1),
            Width::Byte => unreachable!(),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_push_all(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X86 || !matches!(width, Width::Half | Width::Word) {
            return Err(CompileError::Unsupported("x86 PUSHA/PUSHAD mode or width"));
        }
        let step = width.bits() / 8;
        let total = step * 8;
        dynasm!(self.code; .arch aarch64; sub w16, w4, u32::from(total); add x16, x27, x16);
        self.x64_write_probe(instruction, total, true);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // 压栈顺序 EAX, ECX, EDX, EBX, old_ESP, EBP, ESI, EDI；[new_ESP + k*step] 对应 Gpr(7 - k)。
        for slot in 0..8u32 {
            let reg = (7 - slot) as u8;
            let offset = slot * u32::from(step);
            if width == Width::Word {
                dynasm!(self.code; .arch aarch64; str W(reg), [x16, offset]);
            } else {
                dynasm!(self.code; .arch aarch64; strh W(reg), [x16, offset]);
            }
        }
        dynasm!(self.code; .arch aarch64; sub w4, w4, u32::from(total));
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_pop_all(&mut self, instruction: &Instruction, width: Width) -> Result<(), CompileError> {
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
        self.x64_stack_top();
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        for (slot, _, scratch) in SLOTS {
            let offset = slot * u32::from(step);
            if width == Width::Word {
                dynasm!(self.code; .arch aarch64; ldr W(scratch), [x16, offset]);
            } else {
                dynasm!(self.code; .arch aarch64; ldrh W(scratch), [x16, offset]);
            }
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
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

    fn x86_enter(
        &mut self,
        instruction: &Instruction,
        frame_size: u16,
        nesting: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        let step = u32::from(self.x64_stack_bytes(instruction, width)?);
        let nesting = nesting & 31;
        self.x86_sub_ptr(23, 4, step);
        dynasm!(self.code; .arch aarch64; add x16, x27, x23);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.emit_store(width, 5, 16);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; mov x24, x23);
        if nesting > 0 {
            if nesting > 1 {
                let copy = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; mov x25, x5; mov x26, u64::from(nesting - 1); =>copy);
                self.x86_sub_ptr(25, 25, step);
                dynasm!(self.code; .arch aarch64; add x16, x27, x25);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_load(width, 17, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                self.x86_sub_ptr(24, 24, step);
                dynasm!(self.code; .arch aarch64; add x16, x27, x24);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_store(width, 17, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                dynasm!(self.code; .arch aarch64; sub x26, x26, 1; cbnz x26, =>copy);
            }
            self.x86_sub_ptr(24, 24, step);
            dynasm!(self.code; .arch aarch64; add x16, x27, x24);
            self.checkpoint(Pc::Guest(instruction.pc), 0, true);
            self.emit_store(width, 23, 16);
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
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

    fn x86_xlat(
        &mut self,
        instruction: &Instruction,
        address_width: AddressWidth,
        segment: Option<Tls>,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; and x16, x0, 0xff; add x16, x3, x16);
        match address_width {
            AddressWidth::Bits16 => dynasm!(self.code; .arch aarch64; and w16, w16, 0xffff),
            AddressWidth::Bits32 => dynasm!(self.code; .arch aarch64; mov w16, w16),
            AddressWidth::Bits64 => {}
        }
        if let Some(slot) = segment {
            let tls = self.read_tls(slot, 17);
            if self.isa == Isa::X86 {
                dynasm!(self.code; .arch aarch64; add w16, W(tls), w16);
            } else {
                dynasm!(self.code; .arch aarch64; add x16, x16, X(tls));
            }
        }
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        dynasm!(self.code; .arch aarch64; ldrb w17, [x16]);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        dynasm!(self.code; .arch aarch64; bfi x0, x17, 0, 8);
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_bcd(&mut self, instruction: &Instruction, op: X86BcdOp) -> Result<(), CompileError> {
        if self.isa != Isa::X86 {
            return Err(CompileError::Unsupported("BCD instruction in non-X86 mode"));
        }
        if op == X86BcdOp::Aam(0) {
            return self.exit(
                ExitKind::X64DivideError,
                Value::Immediate(instruction.pc),
                instruction.length,
            );
        }
        let code = match op {
            X86BcdOp::Daa => 0,
            X86BcdOp::Das => 1,
            X86BcdOp::Aaa => 2,
            X86BcdOp::Aas => 3,
            X86BcdOp::Aam(base) => 4 | (u64::from(base) << 8),
            X86BcdOp::Aad(base) => 5 | (u64::from(base) << 8),
            X86BcdOp::Salc => 6,
        };
        self.constant(23, code);
        self.emit_helper_call(HelperId::X86Bcd, 1);
        self.known_flags = None;
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_arpl(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::X86 {
            return Err(CompileError::Unsupported("ARPL in non-X86 mode"));
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let src = self.read(Value::Register(source), 25)?;
        dynasm!(self.code; .arch aarch64; and w25, W(src), 3);
        let next_pc = instruction.next_pc_for(self.isa);
        match destination {
            Operand::Value(Value::Register(dst_reg)) => {
                let dst = self.read(Value::Register(dst_reg), 24)?;
                dynasm!(self.code; .arch aarch64;
                    and w16, W(dst), 3;
                    cmp w16, w25;
                    cset x17, lo;
                    and w24, W(dst), 0xffff_fffc;
                    orr w24, w24, w25;
                    csel w24, w24, W(dst), lo
                );
                self.x86_patch_zf(17);
                let bindings = [Self::x64_result_binding(dst_reg, 24, Width::Half)?];
                self.memory_checkpoint(instruction, &bindings);
                self.write(dst_reg, 24, Width::Half)?;
                self.checkpoint(Pc::Guest(next_pc), 0, false);
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, 2)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x23, x16);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                dynasm!(self.code; .arch aarch64; ldrh w24, [x23]);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let no_adjust = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; and w16, w24, 3; cmp w16, w25; b.hs =>no_adjust);
                // 预写 ZF=1（由 preserve 兜底），使 strh 成为内存与标志的单一原子提交点。
                dynasm!(self.code; .arch aarch64; and w24, w24, 0xffff_fffc; orr w24, w24, w25; mov x17, 1);
                self.x86_patch_zf(17);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                dynasm!(self.code; .arch aarch64; strh w24, [x23]);
                self.checkpoint(Pc::Guest(next_pc), 0, false);
                dynasm!(self.code; .arch aarch64; b =>done; =>no_adjust);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; mov x17, xzr);
                self.x86_patch_zf(17);
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(next_pc), 0, false);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    fn x86_patch_zf(&mut self, value_reg: u8) {
        dynasm!(self.code; .arch aarch64;
            bfi x22, xzr, 15, 1;
            lsl X(value_reg), X(value_reg), 15;
            orr x22, x22, X(value_reg)
        );
        self.constant(16, 0x4000);
        dynasm!(self.code; .arch aarch64; orr x22, x22, x16);
        self.known_flags = None;
    }

    fn check_segment(segment: u8, writable: bool) -> Result<(), CompileError> {
        if usize::from(segment) >= asl_abi_shim::EXECUTION_SEG_COUNT
            || (writable && segment == asl_abi_shim::EXECUTION_SEG_CS)
        {
            return Err(CompileError::Unsupported("invalid x86 segment index"));
        }
        Ok(())
    }

    fn x86_read_segment(
        &mut self,
        instruction: &Instruction,
        segment: u8,
        destination: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        Self::check_segment(segment, false)?;
        let offset = Frame::SEG_SELECTORS + u32::from(segment) * 2;
        dynasm!(self.code; .arch aarch64; ldrh w17, [x28, offset]);
        match destination {
            Operand::Value(Value::Register(reg)) => {
                self.write(reg, 17, width)?;
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, 2)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                dynasm!(self.code; .arch aarch64; strh w17, [x16]);
            }
            _ => return Err(CompileError::Register),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    fn x86_push_segment(
        &mut self,
        instruction: &Instruction,
        segment: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        Self::check_segment(segment, false)?;
        let bytes = self.x64_stack_bytes(instruction, width)?;
        let offset = Frame::SEG_SELECTORS + u32::from(segment) * 2;
        dynasm!(self.code; .arch aarch64; ldrh w17, [x28, offset]);
        self.x64_stack_push(instruction, bytes, 17);
        Ok(())
    }

    fn x86_write_segment(
        &mut self,
        instruction: &Instruction,
        segment: u8,
        source: Operand,
    ) -> Result<(), CompileError> {
        Self::check_segment(segment, true)?;
        match source {
            Operand::Value(value) => {
                let reg = self.read(value, 23)?;
                dynasm!(self.code; .arch aarch64; and w23, W(reg), 0xffff);
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, 2)? {
                    return Ok(());
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                dynasm!(self.code; .arch aarch64; ldrh w23, [x16]);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            }
        }
        self.x86_emit_segment_exit(instruction, segment, 0);
        Ok(())
    }

    fn x86_pop_segment(
        &mut self,
        instruction: &Instruction,
        segment: u8,
        width: Width,
    ) -> Result<(), CompileError> {
        Self::check_segment(segment, true)?;
        let bytes = self.x64_stack_bytes(instruction, width)?;
        self.x64_stack_top();
        self.x64_stack_read(instruction, bytes);
        dynasm!(self.code; .arch aarch64; and w23, w23, 0xffff);
        self.x86_emit_segment_exit(instruction, segment, bytes);
        Ok(())
    }

    fn x86_emit_segment_exit(&mut self, instruction: &Instruction, segment: u8, pop_bytes: u8) {
        self.leave_aliases();
        self.guest_constant(16, instruction.next_pc_for(self.isa));
        self.store64(16, Frame::PC);
        self.constant(
            17,
            ExitKind::X86SegmentLoad {
                segment,
                selector: 0,
            }
            .encode(instruction.length),
        );
        dynasm!(self.code; .arch aarch64; orr x17, x17, x23, lsl 24);
        self.store64(17, Frame::EXIT);
        if pop_bytes != 0 {
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(4),
                    location: Location::Displaced {
                        hardware: 4,
                        delta: -i64::from(pop_bytes),
                    },
                }],
                ..Layout::default()
            });
            self.x64_add_sp(u32::from(pop_bytes));
            self.checkpoint_raw(Pc::Guest(instruction.pc), layout, false);
        } else {
            self.checkpoint_exit(Pc::Guest(instruction.pc));
        }
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }
}
