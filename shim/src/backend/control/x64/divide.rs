//! x64 DIV/IDIV：真实被除数、#DE、128/64 长除法与双目的提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
#[expect(
    clippy::identity_op,
    reason = "dynasm immediate operands generate constant arithmetic"
)]
impl Compiler {
    pub(in crate::backend) fn x64_divide(
        &mut self,
        instruction: &Instruction,
        kind: DivideKind,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_divide_source(instruction, source, kind, width, preserve)? {
            return Ok(());
        }
        let fault = self.x64_fault_label(instruction, ExitKind::X64DivideError);
        self.zero_condition(24, true, false, fault);
        self.x64_dividend(kind, width);
        match width {
            Width::Double => self.x64_divide64(kind, fault),
            _ => self.x64_divide_narrow(kind, width, fault),
        }
        // 本指令保留 guest RFLAGS，但上述比较已经改写宿主 NZCV。
        self.known_flags = None;
        let writes = if width == Width::Byte {
            dynasm!(self.code; .arch aarch64;
                and x23, x26, 0xff;
                and x25, x25, 0xff;
                lsl x25, x25, 8;
                orr x23, x23, x25
            );
            vec![(Register::Gpr(0), 23, Width::Half)]
        } else {
            vec![(Register::Gpr(0), 26, width), (Register::Gpr(2), 25, width)]
        };
        let layout = self.layout(Layout {
            bindings: writes
                .iter()
                .map(|&(register, _, _)| Binding {
                    register,
                    location: Location::Frame(register),
                })
                .collect(),
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        for (destination, source, width) in writes {
            self.write(destination, source, width)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_divide_source(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        kind: DivideKind,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 24)?;
                if source != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(source));
                }
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(false);
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w24, [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w24, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w24, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x24, [x16]),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        match (kind, width) {
            (DivideKind::Unsigned, Width::Word) => {
                dynasm!(self.code; .arch aarch64; mov w24, w24)
            }
            (DivideKind::Unsigned, Width::Byte | Width::Half) => {
                let mask = width.mask();
                dynasm!(self.code; .arch aarch64; and x24, x24, mask)
            }
            (DivideKind::Signed, Width::Double) => {}
            (DivideKind::Signed, _) => {
                let bits = width.bits();
                dynasm!(self.code; .arch aarch64; sbfx x24, x24, 0, u32::from(bits))
            }
            _ => {}
        }
        Ok(true)
    }

    fn x64_dividend(&mut self, kind: DivideKind, width: Width) {
        let low = self
            .read(Value::Register(Register::Gpr(0)), 23)
            .expect("RAX");
        if low != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(low));
        }
        if width == Width::Byte {
            dynasm!(self.code; .arch aarch64; and x23, x23, 0xffff);
        } else {
            let high = self
                .read(Value::Register(Register::Gpr(2)), 25)
                .expect("RDX");
            if high != 25 {
                dynasm!(self.code; .arch aarch64; mov x25, X(high));
            }
            if width == Width::Double {
                return;
            }
            let bits = width.bits();
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64;
                and x23, x23, mask;
                and x25, x25, mask;
                lsl x25, x25, u32::from(bits);
                orr x23, x23, x25
            );
        }
        if kind == DivideKind::Signed && width != Width::Double {
            let bits = if width == Width::Byte {
                16
            } else {
                width.bits() * 2
            };
            dynasm!(self.code; .arch aarch64; sbfx x23, x23, 0, u32::from(bits));
        }
    }

    fn x64_divide_narrow(&mut self, kind: DivideKind, width: Width, fault: DynamicLabel) {
        match kind {
            DivideKind::Unsigned => {
                dynasm!(self.code; .arch aarch64; udiv x26, x23, x24)
            }
            DivideKind::Signed => {
                dynasm!(self.code; .arch aarch64; sdiv x26, x23, x24)
            }
        }
        dynasm!(self.code; .arch aarch64; msub x25, x26, x24, x23);
        let bits = width.bits();
        match kind {
            DivideKind::Unsigned => {
                dynasm!(self.code; .arch aarch64; lsr x16, x26, u32::from(bits));
                self.zero_condition(16, true, true, fault);
            }
            DivideKind::Signed => {
                dynasm!(self.code; .arch aarch64;
                    sbfx x16, x26, 0, u32::from(bits);
                    eor x16, x16, x26
                );
                self.zero_condition(16, true, true, fault);
            }
        }
    }

    fn x64_divide64(&mut self, kind: DivideKind, fault: DynamicLabel) {
        if kind == DivideKind::Signed {
            let positive_dividend = self.code.new_dynamic_label();
            let positive_divisor = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64;
                lsr x16, x25, 63;
                lsr x17, x24, 63;
                lsl x26, x16, 9;
                eor x16, x16, x17;
                lsl x16, x16, 8;
                orr x26, x26, x16
            );
            self.x64_bit_condition(25, 63, false, positive_dividend);
            dynasm!(self.code; .arch aarch64;
                mvn x23, x23;
                mvn x25, x25;
                adds x23, x23, 1;
                adc x25, x25, xzr
            );
            self.code.dynamic_label(positive_dividend);
            self.x64_bit_condition(24, 63, false, positive_divisor);
            dynasm!(self.code; .arch aarch64; neg x24, x24);
            self.code.dynamic_label(positive_divisor);
        } else {
            dynasm!(self.code; .arch aarch64; mov x26, xzr);
        }
        self.x64_magnitude64(fault);
        if kind == DivideKind::Signed {
            self.x64_signed_quotient64(fault);
        }
        dynasm!(self.code; .arch aarch64; mov x26, x23);
    }

    /// x25:x23（高:低）是无符号 128 位被除数，x24 是非零除数；x26 高位保存符号。
    fn x64_magnitude64(&mut self, fault: DynamicLabel) {
        dynasm!(self.code; .arch aarch64; cmp x25, x24; b.hs =>fault; orr x26, x26, 64);
        let slow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.zero_condition(25, true, true, slow);
        dynasm!(self.code; .arch aarch64;
            udiv x16, x23, x24;
            msub x25, x16, x24, x23;
            mov x23, x16;
            b =>done;
            =>slow
        );
        let loop_head = self.code.new_dynamic_label();
        let no_subtract = self.code.new_dynamic_label();
        self.code.dynamic_label(loop_head);
        dynasm!(self.code; .arch aarch64;
            lsr x16, x25, 63;
            lsl x25, x25, 1;
            lsr x17, x23, 63;
            orr x25, x25, x17;
            lsl x23, x23, 1;
            cmp x25, x24;
            cset x17, hs;
            orr x17, x17, x16
        );
        self.zero_condition(17, false, false, no_subtract);
        dynasm!(self.code; .arch aarch64; sub x25, x25, x24; orr x23, x23, 1);
        self.code.dynamic_label(no_subtract);
        dynasm!(self.code; .arch aarch64; sub x26, x26, 1; and w17, w26, 0xff);
        self.zero_condition(17, false, true, loop_head);
        self.code.dynamic_label(done);
    }

    fn x64_signed_quotient64(&mut self, fault: DynamicLabel) {
        let valid = self.code.new_dynamic_label();
        let quotient_done = self.code.new_dynamic_label();
        let remainder_done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; lsr x16, x23, 63);
        self.zero_condition(16, true, false, valid);
        dynasm!(self.code; .arch aarch64; and x16, x26, 0x100);
        self.zero_condition(16, false, false, fault);
        dynasm!(self.code; .arch aarch64; lsl x16, x23, 1);
        self.zero_condition(16, true, true, fault);
        self.code.dynamic_label(valid);
        dynasm!(self.code; .arch aarch64; and x16, x26, 0x100);
        self.zero_condition(16, false, false, quotient_done);
        dynasm!(self.code; .arch aarch64; neg x23, x23);
        self.code.dynamic_label(quotient_done);
        dynasm!(self.code; .arch aarch64; and x16, x26, 0x200);
        self.zero_condition(16, false, false, remainder_done);
        dynasm!(self.code; .arch aarch64; neg x25, x25);
        self.code.dynamic_label(remainder_done);
    }
}
