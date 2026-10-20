//! 保留原编码的 A64 数据处理与保留寄存器重命名。

use super::{CompileError, Compiler};
use crate::{
    ir::{Instruction, Register},
    recovery::{Binding, Layout, Location, Pc},
    state::Frame,
};
use dynasmrt::DynasmApi;

impl Compiler {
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
        let mut candidates = [
            16, 17, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 24,
            25, 26, 29, 30,
        ]
        .into_iter()
        .filter(|index| touched & (1 << index) == 0);
        let mut patched = word;
        for (slot, register) in registers.into_iter().enumerate() {
            let Some(register) = register else {
                continue;
            };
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
            self.code.push_u32(word);
            return Ok(());
        }
        let mut before = Layout::default();
        for (_, physical, _, _) in &mappings {
            if !Self::reserved(*physical) {
                self.store64(*physical, Frame::register_offset(*physical));
                before.bindings.push(Binding {
                    register: Register::Gpr(*physical),
                    location: Location::Frame(Register::Gpr(*physical)),
                });
                let layout = self.layout(before.clone());
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
            }
        }
        for (register, physical, read, _) in &mappings {
            if *read {
                self.load64(*physical, Self::home(*register)?);
            }
        }
        self.code.push_u32(patched);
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
                self.store64(*physical, Self::home(*register)?);
            }
        }
        let layout = self.layout(before);
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        for (_, physical, _, _) in &mappings {
            if !Self::reserved(*physical) {
                self.load64(*physical, Frame::register_offset(*physical));
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }
}
