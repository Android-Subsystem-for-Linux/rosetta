//! BMI2 PDEP/PEXT：mask 访存与结果提交留在 Arena，位沉积/提取计算交由冷路径 Helper。
use super::*;
use crate::helpers::HelperId;

impl Compiler {
    pub(in crate::backend) fn x64_permute(
        &mut self,
        instruction: &Instruction,
        kind: BitPermuteKind,
        destination: Register,
        source: Register,
        mask: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("x64 bit permute width"));
        }
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let source = self.read(Value::Register(source), 23)?;
        if source != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(source));
        }
        if !self.x64_permute_mask(instruction, mask, width, preserve)? {
            return Ok(());
        }
        let extract = u32::from(matches!(kind, BitPermuteKind::Extract));
        dynasm!(self.code; .arch aarch64; mov w25, extract);
        self.emit_helper_call(HelperId::Permute, 0);
        self.known_flags = None;
        self.x64_commit(instruction, &[(destination, 25, width)])?;
        Ok(())
    }

    fn x64_permute_mask(
        &mut self,
        instruction: &Instruction,
        mask: Operand,
        width: Width,
        preserve: u32,
    ) -> Result<bool, CompileError> {
        match mask {
            Operand::Value(value) => {
                let mask = self.read(value, 24)?;
                if mask != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(mask));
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
                        24,
                        preserve,
                        Pc::Guest(instruction.pc),
                        preserve,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
                        return Ok(false);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                    self.emit_load(width, 24, 16);
                    self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                }
            }
        }
        if width == Width::Word {
            dynasm!(self.code; .arch aarch64; mov w24, w24; mov w23, w23);
        }
        Ok(true)
    }
}
