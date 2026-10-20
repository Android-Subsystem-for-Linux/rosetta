//! SIMD/FP 访存直接使用原生 Q 寄存器；恢复只补充尚未提交的基址写回。

use super::{Access, CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Location, Pc},
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

impl Compiler {
    pub(in crate::backend) fn simd_memory(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let load = u32::from(direction == MemoryDirection::Load);
        let bytes = width.bytes();
        let (operand, fields) = match registers {
            SimdRegisters::Single(register) => {
                if register >= 32 {
                    return Err(CompileError::Register);
                }
                // B/H/S/D 用 size=0/1/2/3；Q 用 size=0、opc[1]=1。
                let (size, opc) = if width == SimdWidth::Quad {
                    (0, 2 | load)
                } else {
                    (bytes.trailing_zeros(), load)
                };
                // store 的源在 Q 中，不占用地址计算需要的 x17。
                let operand = self.mapped_address(address, bytes, instruction, Access::Read)?;
                let fields = (1 << 26) | (size << 30) | (opc << 22) | u32::from(register);
                (operand, fields)
            }
            SimdRegisters::Pair(first, second) => {
                if first >= 32 || second >= 32 {
                    return Err(CompileError::Register);
                }
                if direction == MemoryDirection::Load && first == second {
                    return Err(CompileError::Unsupported(
                        "duplicate SIMD pair load destinations",
                    ));
                }
                let size = match width {
                    SimdWidth::Word => 0,
                    SimdWidth::Double => 1,
                    SimdWidth::Quad => 2,
                    SimdWidth::Byte | SimdWidth::Half => {
                        return Err(CompileError::Unsupported("SIMD pair transfer width"));
                    }
                };
                let operand = self.pair_address(address, bytes, instruction)?;
                let fields = (1 << 26)
                    | (size << 30)
                    | (load << 22)
                    | (u32::from(second) << 10)
                    | u32::from(first);
                (operand, fields)
            }
        };
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // 成对指令保留一次原生 LDP/STP，不拆成两次独立 guest 访存。
        self.code.push_u32(operand.fields | fields);
        // Q 寄存器就是当前架构值；原生 scalar load 同时清零目标高位，
        // 不另造向量 shadow。成功后的信号恢复不重新读取 guest 内存。
        let mut bindings: Vec<_> = operand
            .writeback
            .into_iter()
            .map(|register| Binding {
                register,
                location: Location::GuestAddress(16),
            })
            .collect();
        self.memory_checkpoint(instruction, &bindings);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.commit_base(instruction, operand.writeback, &mut bindings)
    }
}
