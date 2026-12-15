//! 保留原编码的 A64 数据处理与保留寄存器重命名。

use super::{CompileError, Compiler};
use crate::{
    ir::{Instruction, Register},
    ir::{Value, Width},
    recovery::{Binding, Layout, Location, Pc},
};
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    /// 原样发射一条已重命名的 A64 指令。guest 读到的 CTR_EL0 清除 DIC：
    /// 代码修改只在 IC IVAU 处发现，宿主 DIC=1 时 guest 也必须执行 IC。
    fn push_native(&mut self, word: u32) {
        self.code.push_u32(word);
        let target = (word & 31) as u8;
        if word & !31 == 0xd53b_0020 && target != 31 {
            use dynasm::dynasm;
            let mask: u64 = !(1 << 29);
            dynasm!(self.code; .arch aarch64; and XSP(target), X(target), mask);
        }
    }

    pub(super) fn native(
        &mut self,
        instruction: &Instruction,
        word: u32,
        registers: [Option<Register>; 4],
        reads: u8,
        writes: u8,
    ) -> Result<(), CompileError> {
        let mut mappings = Vec::<(Register, u8, bool, bool)>::new();
        let touched = registers
            .iter()
            .flatten()
            .fold(0u32, |mask, register| match register {
                Register::Gpr(index) if !Self::reserved(*index) => mask | (1 << index),
                _ => mask,
            });
        let occupied = (0..31u8).fold(0u32, |mask, index| {
            mask | if self.aliases.occupied(index) {
                1 << index
            } else {
                0
            }
        });
        let mut candidates = [
            16, 17, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 24,
            25, 26, 29, 30,
        ]
        .into_iter()
        .filter(|index| touched & (1 << index) == 0 && occupied & (1 << index) == 0);
        let mut patched = word;
        for (slot, register) in registers.into_iter().enumerate() {
            let Some(register) = register else {
                continue;
            };
            if let Some(super::aliases::Place::Gpr(physical)) = self.aliased(register) {
                let shift = [0, 5, 16, 10][slot];
                patched = (patched & !(31 << shift)) | (u32::from(physical) << shift);
                continue;
            }
            if !matches!(register, Register::Sp)
                && !matches!(register,Register::Gpr(index) if Self::reserved(index))
            {
                continue;
            }
            let index = if let Some(index) = mappings
                .iter()
                .position(|(logical, _, _, _)| *logical == register)
            {
                index
            } else {
                let physical = candidates.next().ok_or(CompileError::Register)?;
                mappings.push((register, physical, false, false));
                mappings.len() - 1
            };
            mappings[index].2 |= reads & (1 << slot) != 0;
            mappings[index].3 |= writes & (1 << slot) != 0;
            let shift = [0, 5, 16, 10][slot];
            patched = (patched & !(31 << shift)) | (u32::from(mappings[index].1) << shift);
        }
        if mappings.is_empty() {
            self.push_native(patched);
            if let Some(base) = self.a64_reuse_base
                && word & 0xffe0_001f != 0xd420_0000
                && !registers.iter().enumerate().any(|(slot, register)| {
                    writes & (1 << slot) != 0
                        && register.and_then(|r| self.hardware_register(r)) == Some(base)
                })
            {
                self.a64_mapped_base = Some(base);
            }
            return Ok(());
        }
        let mut before = Layout::default();
        let mut saved = Vec::new();
        for (_, physical, _, _) in &mappings {
            if !Self::reserved(*physical) {
                let location = self.preserve_temporary(*physical, saved.len() as u8)?;
                saved.push((*physical, location));
                before.bindings.push(Binding {
                    register: Register::Gpr(*physical),
                    location,
                });
                let layout = self.layout(before.clone());
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            }
        }
        for (register, physical, read, _) in &mappings {
            if *read {
                let source = self.read(Value::Register(*register), *physical)?;
                if source != *physical {
                    use dynasm::dynasm;
                    dynasm!(self.code; .arch aarch64; mov X(*physical), X(source));
                }
            }
        }
        self.push_native(patched);
        let mut after = before.clone();
        for (register, physical, _, write) in &mappings {
            if *write {
                after.bindings.push(Binding {
                    register: *register,
                    location: Location::Hardware(*physical),
                });
            }
        }
        let layout = self.layout(after);
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        for (register, physical, _, write) in &mappings {
            if *write {
                self.write(*register, *physical, Width::Double)?;
            }
        }
        let layout = self.layout(before);
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        for (physical, location) in saved {
            self.restore_temporary(physical, location);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
