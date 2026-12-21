//! Advanced SIMD 结构访存保留一条原生指令：Rn 换成映射地址，Rm 换成实际硬件寄存器。

use super::{Access, CompileError, Compiler, MemoryOperand};
use crate::{ir::*, recovery::Pc};
use dynasmrt::DynasmApi;

impl Compiler {
    pub(in crate::backend) fn simd_structure(
        &mut self,
        instruction: &Instruction,
        word: u32,
        base: Register,
        advance: Option<Value>,
    ) -> Result<(), CompileError> {
        // 数据在 Q 中，x17 只用于装入保留寄存器中的 Rm。无偏移与立即数后索引
        // 原样保留 Rm 字段（0 或 31）。
        let rm = match advance {
            Some(value @ Value::Register(_)) => u32::from(self.read(value, 17)?),
            _ => (word >> 16) & 31,
        };
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        // SP 基址的原生写回即提交；x16 中的映射地址写回后再提交到 guest 基址。
        let operand = MemoryOperand {
            writeback: (advance.is_some() && rn == 16).then_some(base),
            ..MemoryOperand::direct(0)
        };
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code
            .push_u32(word & !((31 << 16) | (31 << 5)) | (rm << 16) | (rn << 5));
        let mut bindings: crate::recovery::Bindings = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_base(instruction, &operand, &mut bindings)
    }
}
