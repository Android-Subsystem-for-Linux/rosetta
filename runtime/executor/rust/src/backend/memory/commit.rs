//! 已成功访存的寄存器提交；每个中间状态都能直接恢复，不重读 guest 内存。

use super::{CompileError, Compiler, MemoryOperand, address::add_sub_imm};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

/// Soft-MMU 模式下 A64 前/后索引写回的提交计划（不使用 `Location::GuestAddress(16)`）。
#[derive(Clone, Copy)]
pub(super) enum SoftMmuWriteback {
    None,
    HwGpr {
        base: Register,
        hardware: u8,
        delta: i16,
    },
    Sp {
        delta: i16,
    },
    Register {
        base: Register,
        reg: u8,
        delta: i16,
    },
}

impl SoftMmuWriteback {
    pub(super) fn committed_binding(self) -> Option<Binding> {
        match self {
            Self::None => None,
            Self::HwGpr {
                base,
                hardware,
                delta,
            } => Some(Binding {
                register: base,
                location: Location::Displaced {
                    hardware,
                    delta: i64::from(delta),
                },
            }),
            Self::Sp { delta } => Some(Binding {
                register: Register::Sp,
                location: Location::DisplacedSp(i64::from(delta)),
            }),
            Self::Register { base, reg, .. } => Some(Binding {
                register: base,
                location: Location::Hardware(reg),
            }),
        }
    }
}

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
        if let Some((register, hardware, delta)) = operand.advance_after {
            // 后索引：访存已完成，Displaced 绑定持续到这条 ADD 执行为止。
            self.code.push_u32(Self::add_immediate(hardware, delta));
            bindings.retain(|binding| binding.register != register);
            self.memory_checkpoint(instruction, bindings);
            return Ok(());
        }
        let Some(base) = operand.writeback else {
            return Ok(());
        };
        // 原生访存已成功，x16 为更新后的映射地址。只转换一次并提交；
        // 中断恢复也只读寄存器，不重新访问可能变化的 guest 内存。
        if let Some(index) = self.hardware_register(base) {
            // SUB Xhw, X16, X27 直接提交逻辑基址，不先算入临时值再 MOV。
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

    /// 若写回目标是保留寄存器或向量 lane，在访存指令前先算好 `new_base = old_base + delta`
    /// 到预留寄存器 `reg`（`17` 或借用临时寄存器），使访存成功后的异步信号无需读 `x16`。
    pub(super) fn prepare_soft_mmu_writeback(
        &mut self,
        wb: SoftMmuWriteback,
    ) -> Result<(), CompileError> {
        if let SoftMmuWriteback::Register { base, reg, delta } = wb {
            let hw = self.read(Value::Register(base), reg)?;
            self.code.push_u32(add_sub_imm(
                delta < 0,
                u32::from(reg),
                u32::from(hw),
                u32::from(delta.unsigned_abs()),
                false,
            ));
        }
        Ok(())
    }

    /// 紧随 Soft-MMU 快路径访存完成后提交 A64 索引写回并刷新检查点。
    pub(super) fn commit_soft_mmu_writeback(
        &mut self,
        instruction: &Instruction,
        wb: SoftMmuWriteback,
        bindings: &mut Vec<Binding>,
    ) -> Result<(), CompileError> {
        match wb {
            SoftMmuWriteback::None => return Ok(()),
            SoftMmuWriteback::HwGpr {
                base,
                hardware,
                delta,
            } => {
                self.code.push_u32(Self::add_immediate(hardware, delta));
                bindings.retain(|binding| binding.register != base);
            }
            SoftMmuWriteback::Sp { delta } => {
                self.code.push_u32(add_sub_imm(
                    delta < 0,
                    31,
                    31,
                    u32::from(delta.unsigned_abs()),
                    false,
                ));
                bindings.retain(|binding| binding.register != Register::Sp);
            }
            SoftMmuWriteback::Register { base, reg, .. } => {
                self.write(base, reg, Width::Double)?;
                bindings.retain(|binding| binding.register != base);
            }
        }
        self.memory_checkpoint(instruction, bindings);
        Ok(())
    }
}
