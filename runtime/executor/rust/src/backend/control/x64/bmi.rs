//! BMI ANDN/BLSI/BLSMSK/BLSR：VEX 操作数、结果与独立标志。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_bmi(
        &mut self,
        instruction: &Instruction,
        kind: BmiKind,
        destination: Register,
        first: Option<Register>,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double)
            || (kind == BmiKind::Andn) != first.is_some()
        {
            return Err(CompileError::Unsupported("x64 BMI operands"));
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if kind == BmiKind::Andn {
            let first = self.read(Value::Register(first.unwrap()), 23)?;
            if first != 23 {
                dynasm!(self.code; .arch aarch64; mov x23, X(first));
            }
            if width == Width::Word {
                dynasm!(self.code; .arch aarch64; mov w23, w23);
            }
            if !self.x64_bmi_source(instruction, source, 24, width, preserve)? {
                return Ok(());
            }
            dynasm!(self.code; .arch aarch64; mov x19, xzr; mvn x16, x23; and x21, x24, x16);
        } else {
            if !self.x64_bmi_source(instruction, source, 19, width, preserve)? {
                return Ok(());
            }
            match kind {
                BmiKind::Blsi => {
                    dynasm!(self.code; .arch aarch64; neg x16, x19; and x21, x19, x16)
                }
                BmiKind::BlsMask => {
                    dynasm!(self.code; .arch aarch64; sub x16, x19, 1; eor x21, x19, x16)
                }
                BmiKind::BlsReset => {
                    dynasm!(self.code; .arch aarch64; sub x16, x19, 1; and x21, x19, x16)
                }
                BmiKind::Andn => unreachable!(),
            }
        }
        dynasm!(self.code; .arch aarch64; mov x20, xzr);
        self.deferred_tag(kind.flag_tag(width));
        self.known_flags = None;
        self.x64_commit(instruction, &[(destination, 21, width)])?;
        Ok(())
    }

    fn x64_bmi_source(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        scratch: u8,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match source {
            Operand::Value(value) => {
                let source = self.read(value, scratch)?;
                if source != scratch {
                    dynasm!(self.code; .arch aarch64; mov X(scratch), X(source));
                }
            }
            Operand::Memory(address) => {
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                        return Ok(false);
                    }
                    self.x64_soft_mmu_load_ea(
                        instruction,
                        width,
                        scratch,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(false);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, scratch, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov W(scratch), W(scratch));
        }
        Ok(true)
    }
}
