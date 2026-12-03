//! 只在合成有效地址时使用的逻辑 SP 对齐检查；直接以 SP 为基址的访存由
//! 硬件检查（硬件 SP 承载 B + guest SP，B 按 32 字节对齐，低 4 位不变）。

use super::Compiler;
use crate::ir::*;
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    /// `hardware` 是已读出的逻辑基址；必须在借用寄存器之前检查。
    pub(super) fn check_sp(&mut self, base: Value, hardware: u8, instruction: &Instruction) {
        if base == Value::Register(Register::Sp) {
            let fault = self.code.new_dynamic_label();
            // 原始逻辑 SP 必须对齐；位移后的有效地址不参与本项检查。
            dynasm!(self.code; .arch aarch64; and x17, X(hardware), 15);
            self.zero_condition(17, true, true, fault);
            self.sp_faults
                .push((fault, instruction.pc, instruction.length));
        }
    }
}
