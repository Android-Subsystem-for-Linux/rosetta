//! x64 DIV/IDIV：8/16/32/64 位快路径内联，128÷64 长除法冷路径交由纯 Rust Helper。
use super::*;
use crate::helpers::HelperId;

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
        self.x64_commit(instruction, &writes)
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
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w24, [x16]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w24, [x16]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w24, [x16]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x24, [x16]),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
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

    /// 64 位可单条 `UDIV`/`SDIV` 求解的常见情形留在内联快路径；真 128÷64 或有符号 `divisor == -1`
    /// 走冷路径 `Divide128*` Helper，返回 `x23 != 0` 时转 `#DE`。
    fn x64_divide64(&mut self, kind: DivideKind, fault: DynamicLabel) {
        let slow = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        match kind {
            DivideKind::Unsigned => {
                self.zero_condition(25, true, true, slow);
                dynasm!(self.code; .arch aarch64
                    ; udiv x26, x23, x24
                    ; msub x25, x26, x24, x23
                    ; b =>done
                    ; =>slow
                );
                self.emit_helper_call(HelperId::Divide128Unsigned, 0);
            }
            DivideKind::Signed => {
                dynasm!(self.code; .arch aarch64
                    ; asr x16, x23, 63
                    ; cmp x16, x25
                    ; b.ne =>slow
                    ; cmn x24, 1
                    ; b.eq =>slow
                    ; sdiv x26, x23, x24
                    ; msub x25, x26, x24, x23
                    ; b =>done
                    ; =>slow
                );
                self.emit_helper_call(HelperId::Divide128Signed, 0);
            }
        }
        self.zero_condition(23, true, true, fault);
        self.code.dynamic_label(done);
    }
}
