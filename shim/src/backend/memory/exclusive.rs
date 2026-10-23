//! 独占指令保持原生 monitor；地址搬运与状态提交只用真实寄存器。
use super::{Access, CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn exclusive_load(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        base: Register,
        width: Width,
        acquire: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 exclusive load"));
        }
        let hardware = self.memory_base(Value::Register(base), instruction, Access::Read)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code
            .push_u32(0x085f_7c00 | (size << 30) | (u32::from(acquire) << 15) | (16 << 5) | 17);
        // 固定 scratch 目的使 guest Rn/Rt 别名在真实 Data Abort 时仍有原值。
        // 已完成的 load 从硬件结果恢复，不重新读取可能变化的 guest 内存。
        let bindings = if destination == Register::Zero {
            Vec::new()
        } else {
            vec![Binding {
                register: destination,
                location: Location::Hardware(17),
            }]
        };
        self.memory_checkpoint(instruction, &bindings);
        self.write(destination, 17, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn exclusive_store(
        &mut self,
        instruction: &Instruction,
        status: Register,
        source: Register,
        base: Register,
        width: Width,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 exclusive store"));
        }
        let hardware = self.memory_base(
            Value::Register(base),
            instruction,
            Access::Write(Value::Register(source)),
        )?;
        dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
        let data = self.read(Value::Register(source), 17)?;
        let direct = match status {
            Register::Zero => Some(31),
            Register::Gpr(index) if !Self::reserved(index) => Some(index),
            _ => match self.aliased(status) {
                Some(super::super::aliases::Place::Gpr(index)) => Some(index),
                _ => None,
            },
        };
        let (result, saved) = if let Some(index) = direct {
            (index, None)
        } else {
            let index = (0..31u8)
                .find(|index| {
                    !Self::reserved(*index) && *index != data && !self.aliases.occupied(*index)
                })
                .ok_or(CompileError::Register)?;
            let location = self.preserve_temporary(index, 0)?;
            (index, Some(location))
        };
        let before: Vec<_> = saved
            .into_iter()
            .map(|location| Binding {
                register: Register::Gpr(result),
                location,
            })
            .collect();
        let layout = self.layout(Layout {
            bindings: before.clone(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x0800_7c00
                | (size << 30)
                | (u32::from(release) << 15)
                | (u32::from(result) << 16)
                | (16 << 5)
                | u32::from(data),
        );
        let mut after = before.clone();
        if direct.is_none() {
            after.push(Binding {
                register: status,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &after);
        if direct.is_none() {
            self.write(status, result, Width::Word)?;
            self.memory_checkpoint(instruction, &before);
            self.restore_temporary(result, saved.expect("saved temporary"));
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
