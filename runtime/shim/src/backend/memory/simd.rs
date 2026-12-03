//! SIMD/FP 访存直接使用原生 Q 寄存器；恢复只补充尚未提交的基址写回。

use super::{Access, CompileError, Compiler};
use crate::{ir::*, recovery::Pc};
use dynasmrt::DynasmApi;

impl Compiler {
    /// 单寄存器 SIMD/FP 访存：`fields` 是寻址字段（同整数访存的 Rn/Rm/立即数编码）。
    /// B/H/S/D 用 size=0/1/2/3；Q 用 size=0、opc[1]=1。
    pub(in crate::backend) fn simd_transfer(
        fields: u32,
        width: SimdWidth,
        load: bool,
        register: u8,
    ) -> u32 {
        let load = u32::from(load);
        let (size, opc) = if width == SimdWidth::Quad {
            (0, 2 | load)
        } else {
            (width.bytes().trailing_zeros(), load)
        };
        fields | (1 << 26) | (size << 30) | (opc << 22) | u32::from(register)
    }

    /// x64 单次 SIMD 访存的寻址字段，与整数访存相同选最短形式：`[X27, Xn]`、基址
    /// 影子加缩放索引或位移，其余先在 x16 合成映射地址。只读地址寄存器，故障后整条
    /// 重做。
    pub(in crate::backend) fn x64_simd_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
    ) -> Result<u32, CompileError> {
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            bytes,
            instruction,
            Access::Read,
            true,
        )?;
        Ok(operand.fields)
    }

    pub(in crate::backend) fn simd_memory(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        registers: SimdRegisters,
        address: MemoryAddress,
        width: SimdWidth,
    ) -> Result<(), CompileError> {
        let load = u32::from(direction == MemoryDirection::Load);
        let bytes = width.bytes();
        let (operand, fields) = match registers {
            SimdRegisters::Single(register) => {
                if register >= 32 {
                    return Err(CompileError::Register);
                }
                // store 的源在 Q 中，不占用地址计算需要的 x17。
                let operand =
                    self.mapped_address(address, bytes, instruction, Access::Read, true)?;
                let fields = Self::simd_transfer(0, width, load != 0, register);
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
                // Q 数据寄存器不可能与 GPR 基址重合。
                let operand = self.pair_address(address, bytes, instruction, &[])?;
                let fields = (1 << 26)
                    | (size << 30)
                    | (load << 22)
                    | (u32::from(second) << 10)
                    | u32::from(first);
                (operand, fields)
            }
        };
        let layout = self.access_layout(Vec::new(), &operand);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        // 成对指令保留一次原生 LDP/STP，不拆成两次独立 guest 访存。
        self.code.push_u32(operand.fields | fields);
        // Q 寄存器就是当前架构值；原生 scalar load 同时清零目标高位，
        // 不另造向量 shadow。成功后的信号恢复不重新读取 guest 内存。
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        self.commit_base(instruction, &operand, &mut bindings)?;
        self.a64_mapped_base = if operand.native_base {
            self.a64_reuse_base
        } else {
            operand.cached_base
        };
        Ok(())
    }
}
