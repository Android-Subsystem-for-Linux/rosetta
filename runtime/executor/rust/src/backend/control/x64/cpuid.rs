//! x64 CPUID：通过冷路径 Rust Helper 查询当前特性模型，不修改 RFLAGS。
use super::*;
use crate::helpers::HelperId;

impl Compiler {
    pub(in crate::backend) fn x64_cpuid(&mut self, instruction: &Instruction) {
        // 跳板完整保存并恢复 NZCV 与其余 guest 寄存器；CPUID 仅改写 EAX/ECX/EDX/EBX（x0..x3）。
        self.emit_helper_call(HelperId::Cpuid, 0b1111);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
    }
}
