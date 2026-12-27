//! 独占指令保持原生 monitor；地址搬运与状态提交只用真实寄存器。
use super::{Access, CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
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
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.emit_ldxr(width, acquire, rn as u8, 17);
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
        let rn = self.register_base(
            Value::Register(base),
            instruction,
            Access::Write(Value::Register(source)),
        )?;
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
        self.emit_stxr(width, release, result, rn as u8, data);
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

    pub(in crate::backend) fn exclusive_load_pair(
        &mut self,
        instruction: &Instruction,
        destinations: [Register; 2],
        base: Register,
        width: Width,
        acquire: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 || !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("non-A64 exclusive load pair"));
        }
        if destinations[0] == destinations[1] {
            return Err(CompileError::Unsupported("overlapping exclusive load pair"));
        }
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        // Hardware Xt1=16, Xt2=17 guarantees Xt1 != Xt2 and preserves guest Rn/Rt on abort.
        self.emit_ldxp(width, acquire, rn as u8, 16, 17);
        let mut bindings = Vec::with_capacity(2);
        for (slot, hardware) in [(0usize, 16u8), (1usize, 17u8)] {
            if destinations[slot] != Register::Zero {
                bindings.push(Binding {
                    register: destinations[slot],
                    location: Location::Hardware(hardware),
                });
            }
        }
        self.memory_checkpoint(instruction, &bindings);
        // Commit x17 before x16: Word writes to Sp, reserved GPRs, or vector lanes clobber x17.
        for (slot, hardware) in [(1usize, 17u8), (0usize, 16u8)] {
            let dest = destinations[slot];
            if dest == Register::Zero {
                continue;
            }
            self.write(dest, hardware, width)?;
            bindings.retain(|binding| binding.register != dest);
            self.memory_checkpoint(instruction, &bindings);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn exclusive_store_pair(
        &mut self,
        instruction: &Instruction,
        status: Register,
        sources: [Register; 2],
        base: Register,
        width: Width,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 || !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("non-A64 exclusive store pair"));
        }
        let rn = self.register_base(
            Value::Register(base),
            instruction,
            Access::Write(Value::Register(sources[0])),
        )?;
        let mut avoid = 0u32;
        for register in [status, sources[0], sources[1], base] {
            if let Register::Gpr(index) = register {
                avoid |= 1 << index;
            }
        }
        let mut saved: Vec<(u8, Location)> = Vec::new();
        let mut before: Vec<Binding> = Vec::new();
        let data0 = if let Some(index) = self.direct_exclusive_reg(sources[0]) {
            index
        } else {
            self.read(Value::Register(sources[0]), 17)?
        };
        let data1 = if sources[1] == sources[0] {
            data0
        } else if let Some(index) = self.direct_exclusive_reg(sources[1]) {
            index
        } else if data0 != 17 {
            self.read(Value::Register(sources[1]), 17)?
        } else {
            let index = self.borrow_exclusive_temp(instruction, avoid, &mut saved, &mut before)?;
            avoid |= 1 << index;
            self.read(Value::Register(sources[1]), index)?
        };
        let direct_status = self.direct_exclusive_reg(status);
        let result = if let Some(index) = direct_status {
            index
        } else {
            self.borrow_exclusive_temp(instruction, avoid, &mut saved, &mut before)?
        };
        let layout = self.layout(Layout {
            bindings: before.clone(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        self.emit_stxp(width, release, result, rn as u8, data0, data1);
        let mut after = before;
        if direct_status.is_none() {
            after.push(Binding {
                register: status,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &after);
        if direct_status.is_none() {
            self.write(status, result, Width::Word)?;
            after.retain(|binding| binding.register != status);
            self.memory_checkpoint(instruction, &after);
        }
        for (index, location) in saved.into_iter().rev() {
            self.restore_temporary(index, location);
            after.retain(|binding| binding.register != Register::Gpr(index));
            self.memory_checkpoint(instruction, &after);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn direct_exclusive_reg(&self, register: Register) -> Option<u8> {
        match register {
            Register::Zero => Some(31),
            Register::Gpr(index) if !Self::reserved(index) => Some(index),
            _ => match self.aliased(register) {
                Some(super::super::aliases::Place::Gpr(index)) => Some(index),
                _ => None,
            },
        }
    }

    fn borrow_exclusive_temp(
        &mut self,
        instruction: &Instruction,
        avoid: u32,
        saved: &mut Vec<(u8, Location)>,
        before: &mut Vec<Binding>,
    ) -> Result<u8, CompileError> {
        let index = (0..31u8)
            .find(|index| {
                !Self::reserved(*index)
                    && avoid & (1 << index) == 0
                    && !self.aliases.occupied(*index)
            })
            .ok_or(CompileError::Register)?;
        let location = self.preserve_temporary(index, saved.len() as u8)?;
        saved.push((index, location));
        before.push(Binding {
            register: Register::Gpr(index),
            location,
        });
        let layout = self.layout(Layout {
            bindings: before.clone(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), layout, false);
        Ok(index)
    }
}
