//! 已成功访存的寄存器提交；每个中间状态都能直接恢复，不重读 guest 内存。

use super::{CompileError, Compiler, MemoryOperand};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(in crate::backend) fn memory_checkpoint(
        &mut self,
        instruction: &Instruction,
        bindings: &[Binding],
    ) {
        let layout = if bindings.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: bindings.to_vec(),
                complete_binary: None,
                ..Layout::default()
            })
        };
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    pub(super) fn commit_base(
        &mut self,
        instruction: &Instruction,
        operand: &MemoryOperand,
        bindings: &mut Vec<Binding>,
    ) -> Result<(), CompileError> {
        if let Some((index, delta)) = operand.advance_after {
            // 后索引：访存已完成，Displaced 绑定持续到这条 ADD 执行为止。
            self.code.push_u32(Self::add_immediate(index, delta));
            bindings.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, bindings);
            return Ok(());
        }
        let Some(base) = operand.writeback else {
            return Ok(());
        };
        // 原生访存已成功，x16 为更新后的映射地址。只转换一次并提交；
        // 中断恢复也只读寄存器，不重新访问可能变化的 guest 内存。
        if let Register::Gpr(index) = base
            && !Self::reserved(index)
        {
            // SUB Xn, X16, X27 直接提交逻辑基址，不先算入临时值再 MOV。
            self.code.push_u32(0xcb1b_0200 | u32::from(index));
        } else {
            dynasm!(self.code; .arch aarch64; sub x16, x16, x27);
            bindings
                .iter_mut()
                .find(|binding| binding.register == base)
                .expect("writeback recovery binding")
                .location = Location::Hardware(16);
            self.memory_checkpoint(instruction, bindings);
            self.write(base, 16, Width::Double)?;
        }
        bindings.retain(|binding| binding.register != base);
        self.memory_checkpoint(instruction, bindings);
        Ok(())
    }
}
