//! 同步 Data Abort 必须恢复原指令的基址/索引别名；其他 load 目的为 UNKNOWN。

use super::{Compiler, MemoryOperand};
use crate::{
    ir::*,
    recovery::{Binding, Location},
    source::Isa,
    state::Frame,
};

impl Compiler {
    pub(super) fn load_fault_bindings(
        &mut self,
        destinations: &[Register],
        address: MemoryAddress,
        operand: &MemoryOperand,
    ) -> Vec<Binding> {
        if self.isa != Isa::A64 {
            return Vec::new();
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
        let mut bindings = Vec::new();
        for register in destinations.iter().copied() {
            let Register::Gpr(hardware) = register else {
                continue;
            };
            if Self::reserved(hardware) {
                continue; // 原值已经在 canonical Frame，不读取可能部分更新的 scratch。
            }
            let location = if base == Some(register) && operand.original_base {
                Location::GuestAddress(16)
            } else if base == Some(register)
                || index == Some(register) && operand.native_index != Some(register)
            {
                // 合成地址丢失了原生 Rn/Rm 别名。保存原值，而不是在故障
                // 恢复时重读内存或从可能截断的完整有效地址猜回输入。
                self.store64(hardware, Frame::register_offset(hardware));
                Location::Frame(register)
            } else {
                continue;
            };
            bindings.push(Binding { register, location });
        }
        bindings
    }
}
