//! 同步 Data Abort 必须恢复原指令的基址/索引别名；其他 load 目的为 UNKNOWN。

use super::{CompileError, Compiler, MemoryOperand};
use crate::{
    ir::*,
    recovery::{Binding, Bindings, Location},
    source::Isa,
};

impl Compiler {
    pub(super) fn load_fault_bindings(
        &mut self,
        destinations: &[Register],
        address: MemoryAddress,
        operand: &MemoryOperand,
    ) -> Result<Bindings, CompileError> {
        if self.isa != Isa::A64 {
            return Ok(Bindings::new());
        }
        let (base, index) = match address {
            MemoryAddress::Offset(address) => (
                match address.base {
                    Value::Register(register) => Some(register),
                    _ => None,
                },
                address.index.map(|index| index.register),
            ),
            MemoryAddress::Indexed { base, .. } => (Some(base), None),
        };
        let mut bindings = Bindings::new();
        for register in destinations.iter().copied() {
            let Some(hardware) = self.hardware_register(register) else {
                continue; // 未驻留保留寄存器与向量 lane 经 x17 中转，原值仍在 Frame/lane。
            };
            if base == Some(register) && operand.native_base {
                continue; // 故障的访存不改 Rm，原值仍在硬件寄存器。
            }
            let location = if base == Some(register) && operand.original_base {
                Location::GuestAddress((operand.base_field() >> 5) as u8)
            } else if base == Some(register)
                || index == Some(register) && operand.native_index != Some(register)
            {
                if self.aliased(register).is_some() {
                    // 驻留别名的合成地址自覆盖由 load_target / pair 走 x17，原值仍在载体中。
                    continue;
                }
                // 合成地址丢失了原生 Rn/Rm 别名。保存原值，而不是在故障
                // 恢复时重读内存或从可能截断的完整有效地址猜回输入。
                self.preserve_temporary(hardware, bindings.len() as u8)?
            } else {
                continue;
            };
            bindings.push(Binding { register, location });
        }
        Ok(bindings)
    }
}
