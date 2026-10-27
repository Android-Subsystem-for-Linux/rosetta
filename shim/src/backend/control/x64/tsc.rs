//! x64 时间戳读取；复用 Sentry/vDSO 相同的 CNTVCT_EL0 计数域。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_rdtsc(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        // MRS X16,CNTVCT_EL0；x16/x17只作本次读取的临时值。
        self.code.push_u32(0xd53b_e040 | 16);
        dynasm!(self.code; .arch aarch64;
            lsr x17, x16, 32;
            mov w0, w16;
            mov w2, w17
        );
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
