//! SETcc/CMOVcc 的条件提交；不修改延迟 RFLAGS 记录。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_set(
        &mut self,
        instruction: &Instruction,
        condition: u8,
        destination: Operand,
    ) -> Result<(), CompileError> {
        let yes = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.condition(Condition::X64(condition), yes)?;
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.write(register, 31, Width::Byte)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; b =>done; =>yes);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                self.constant(17, 1);
                self.write(register, 17, Width::Byte)?;
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                dynasm!(self.code; .arch aarch64; mov x23, xzr; b =>done; =>yes);
                self.constant(23, 1);
                self.code.dynamic_label(done);
                if !self.x64_memory_address(instruction, address, 1)? {
                    return Ok(());
                }
                self.x64_stack_write_probe(instruction, 1);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                dynasm!(self.code; .arch aarch64; strb w23, [x16]);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    pub(in crate::backend) fn x64_cmov(
        &mut self,
        instruction: &Instruction,
        condition: u8,
        destination: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 CMOVcc width"));
        }
        let yes = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.condition(Condition::X64(condition), yes)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>yes);
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 17)?;
                self.write(destination, source, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                self.load(
                    instruction,
                    destination,
                    MemoryAddress::Offset(address),
                    width,
                    LoadExtension::Zero,
                    Ordering::X64Tso,
                )?;
            }
        }
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
