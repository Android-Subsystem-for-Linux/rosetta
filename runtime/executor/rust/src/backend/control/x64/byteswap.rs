//! BSWAP/MOVBE：真实字节序转换、内存故障与单目的提交。
use super::*;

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
        self.x64_commit(instruction, &[(destination, 23, width)])?;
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
                let preserve = self.preserve_deferred_layout();
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        23,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(());
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 23, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
                self.x64_reverse(width);
                self.x64_commit(instruction, &[(destination, 23, width)])?;
            }
            (Operand::Memory(address), Operand::Value(Value::Register(source))) => {
                let preserve = self.preserve_deferred_layout();
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let source = self.read(Value::Register(source), 23)?;
                if source != 23 {
                    dynasm!(self.code; .arch aarch64; mov x23, X(source));
                }
                self.x64_reverse(width);
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        23,
                        preserve,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(());
                    }
                    dynasm!(self.code; .arch aarch64; mov x24, x16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_store(width, 23, 24);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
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
}
