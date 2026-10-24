//! BSWAP/MOVBE：真实字节序转换、内存故障与单目的提交。
use super::*;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_byteswap(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x64 BSWAP width"));
        }
        let source = self.read(Value::Register(destination), 23)?;
        if source != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(source));
        }
        self.x64_reverse(width);
        let layout = self.layout(Layout {
            bindings: vec![Binding {
                register: destination,
                location: Location::Frame(destination),
            }],
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        self.write(destination, 23, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_movbe(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 MOVBE width"));
        }
        match (destination, source) {
            (Operand::Value(Value::Register(destination)), Operand::Memory(address)) => {
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                self.x64_movbe_load(width);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.x64_reverse(width);
                let layout = self.layout(Layout {
                    bindings: vec![Binding {
                        register: destination,
                        location: Location::Frame(destination),
                    }],
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                self.write(destination, 23, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            (Operand::Memory(address), Operand::Value(Value::Register(source))) => {
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let source = self.read(Value::Register(source), 23)?;
                if source != 23 {
                    dynasm!(self.code; .arch aarch64; mov x23, X(source));
                }
                self.x64_reverse(width);
                if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                    return Ok(());
                }
                dynasm!(self.code; .arch aarch64; mov x24, x16);
                self.x64_write_probe(instruction, width.bits() / 8, true);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                self.x64_movbe_store(width);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            _ => return Err(CompileError::Unsupported("x64 MOVBE operands")),
        }
        self.known_flags = None;
        Ok(())
    }

    fn x64_reverse(&mut self, width: Width) {
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; rev16 w23, w23),
            Width::Word => dynasm!(self.code; .arch aarch64; rev w23, w23),
            Width::Double => dynasm!(self.code; .arch aarch64; rev x23, x23),
            Width::Byte => unreachable!("validated byte reversal width"),
        }
    }

    fn x64_movbe_load(&mut self, width: Width) {
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh w23, [x16]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr w23, [x16]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr x23, [x16]),
            Width::Byte => unreachable!("validated MOVBE width"),
        }
    }

    fn x64_movbe_store(&mut self, width: Width) {
        match width {
            Width::Half => dynasm!(self.code; .arch aarch64; strh w23, [x24]),
            Width::Word => dynasm!(self.code; .arch aarch64; str w23, [x24]),
            Width::Double => dynasm!(self.code; .arch aarch64; str x23, [x24]),
            Width::Byte => unreachable!("validated MOVBE width"),
        }
    }
}
