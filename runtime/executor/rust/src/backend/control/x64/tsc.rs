//! x64 时间戳读取（RDTSC / RDTSCP）；复用 Sentry/vDSO 相同的 CNTVCT_EL0 计数域。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_rdtsc(&mut self, instruction: &Instruction) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        // MRS X16,CNTVCT_EL0；x16/x17只作本次读取的临时值。
        self.code.push_u32(0xd53b_e040 | 16);
        dynasm!(self.code; .arch aarch64;
            lsr x17, x16, 32;
            mov w0, w16;
            mov w2, w17
        );
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
    }

    pub(in crate::backend) fn x64_rdtscp(&mut self, instruction: &Instruction) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        // Intel SDM：RDTSCP 须等待在先指令完成且在先 load 全局可见；ARM64 用 DMB ISHLD（非 Relaxed）+ ISB 防止 CNTVCT_EL0 乱序推测。
        if self.x64_tso != crate::target::X64TsoMode::Relaxed {
            self.code.push_u32(crate::backend::memory::DMB_ISHLD);
        }
        self.code.push_u32(0xd503_3fdf); // isb
        // MRS X16,CNTVCT_EL0；同步写入 EDX:EAX 并清零 RCX（IA32_TSC_AUX = 0）。
        self.code.push_u32(0xd53b_e040 | 16);
        dynasm!(self.code; .arch aarch64;
            lsr x17, x16, 32;
            mov w0, w16;
            mov w2, w17;
            mov w1, wzr
        );
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
    }
}
