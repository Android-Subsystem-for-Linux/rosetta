//! x64 CPUID：通过 `w23` 透传 Target 能力位图给冷路径 Rust Helper，不修改 RFLAGS。
use super::*;
use crate::helpers::{
    HelperId,
    cpuid::{CAPS_AES, CAPS_AVX, CAPS_AVX2, CAPS_PMULL},
};

impl Compiler {
    pub(in crate::backend) fn x64_cpuid(&mut self, instruction: &Instruction) {
        let caps = if self.x64_avx_enabled { CAPS_AVX } else { 0 }
            | if self.x64_avx2_enabled { CAPS_AVX2 } else { 0 }
            | if self.native_aes { CAPS_AES } else { 0 }
            | if self.native_pmull { CAPS_PMULL } else { 0 };
        dynasm!(self.code; .arch aarch64; mov w23, caps);
        // 跳板完整保存并恢复 NZCV 与其余 guest 寄存器；CPUID 仅改写 EAX/ECX/EDX/EBX（x0..x3）。
        self.emit_helper_call(HelperId::Cpuid, 0b1111);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
    }
}
