//! 非锁定 NOT/NEG/INC/DEC：真实读改写、旧 CF 捕获与精确提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_unary(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        destination: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        match destination {
            Operand::Value(Value::Register(register)) => {
                let source = self.read(Value::Register(register), 23)?;
                if source != 23 {
                    dynasm!(self.code; .arch aarch64; mov x23, X(source));
                }
                self.x64_unary_value(kind, width)?;
                let layout = self.layout(Layout {
                    bindings: vec![Binding {
                        register,
                        location: Location::Frame(register),
                    }],
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                let source = if kind == UnaryKind::Not { 23 } else { 21 };
                self.write(register, source, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x24, x16; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; ldrb w23, [x24]),
                    Width::Half => dynasm!(self.code; .arch aarch64; ldrh w23, [x24]),
                    Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x24]),
                    Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x24]),
                }
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.x64_unary_value(kind, width)?;
                dynasm!(self.code; .arch aarch64; mov x16, x24);
                self.x64_write_probe(instruction, width.bits() / 8, true);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                let source = if kind == UnaryKind::Not { 23 } else { 21 };
                match width {
                    Width::Byte => dynasm!(self.code; .arch aarch64; strb W(source), [x24]),
                    Width::Half => dynasm!(self.code; .arch aarch64; strh W(source), [x24]),
                    Width::Word => dynasm!(self.code; .arch aarch64; str W(source), [x24]),
                    Width::Double => dynasm!(self.code; .arch aarch64; str X(source), [x24]),
                }
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    fn x64_unary_value(&mut self, kind: UnaryKind, width: Width) -> Result<(), CompileError> {
        if kind == UnaryKind::Inc || kind == UnaryKind::Dec {
            self.x64_capture_carry()?;
        }
        match kind {
            UnaryKind::Not => {
                dynasm!(self.code; .arch aarch64; mvn x23, x23);
            }
            UnaryKind::Neg => {
                dynasm!(self.code; .arch aarch64; mov x19, xzr; mov x20, x23);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x20, x20, mask);
                }
                dynasm!(self.code; .arch aarch64; neg x21, x20);
                self.constant(22, Binary::Sub.flag_tag(width));
            }
            UnaryKind::Inc | UnaryKind::Dec => {
                dynasm!(self.code; .arch aarch64; mov x19, x23);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x19, x19, mask);
                }
                self.constant(20, 1);
                match kind {
                    UnaryKind::Inc => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
                    UnaryKind::Dec => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
                    _ => unreachable!(),
                }
                let binary = if kind == UnaryKind::Inc {
                    Binary::Add
                } else {
                    Binary::Sub
                };
                self.constant(22, binary.flag_tag(width) | 0x20);
                dynasm!(self.code; .arch aarch64; lsl x26, x26, 6; orr x22, x22, x26);
            }
        }
        if kind != UnaryKind::Not && width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        // NOT 保留原记录；其余形式建立新记录。地址/条件辅助代码可能改写 NZCV。
        self.known_flags = None;
        Ok(())
    }

    pub(in crate::backend) fn x64_capture_carry(&mut self) -> Result<(), CompileError> {
        match self.known_flags {
            Some(Binary::Add) => {
                dynasm!(self.code; .arch aarch64; cset x26, cs);
                return Ok(());
            }
            Some(Binary::Sub) => {
                // A64 SUBS 的 C 表示无借位；x86 CF 恰好相反。
                dynasm!(self.code; .arch aarch64; cset x26, cc);
                return Ok(());
            }
            Some(Binary::And | Binary::Or | Binary::Xor) => {
                dynasm!(self.code; .arch aarch64; mov x26, xzr);
                return Ok(());
            }
            None => {}
        }
        let set = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x26, xzr);
        self.condition(Condition::X64(2), set)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>set; mov x26, 1);
        self.code.dynamic_label(done);
        Ok(())
    }
}
