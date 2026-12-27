//! 原生 LSE CAS；只展开地址和受保护操作数，不拆分原子提交。
use super::{Access, CompileError, Compiler};
use crate::{
    backend::aliases::Place,
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
};
use dynasmrt::DynasmApi;

impl Compiler {
    fn atomic_size(width: Width) -> u32 {
        width.bits().trailing_zeros() - 3
    }

    pub(in crate::backend) fn emit_ldxr(
        &mut self,
        width: Width,
        acquire: bool,
        base: u8,
        destination: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x085f_7c00
                | (size << 30)
                | (u32::from(acquire) << 15)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    pub(in crate::backend) fn emit_stxr(
        &mut self,
        width: Width,
        release: bool,
        status: u8,
        base: u8,
        data: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x0800_7c00
                | (size << 30)
                | (u32::from(release) << 15)
                | (u32::from(status) << 16)
                | (u32::from(base) << 5)
                | u32::from(data),
        );
    }

    pub(in crate::backend) fn emit_ldxp(
        &mut self,
        width: Width,
        acquire: bool,
        base: u8,
        first: u8,
        second: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x087f_0000
                | (size << 30)
                | (u32::from(acquire) << 15)
                | (u32::from(second) << 10)
                | (u32::from(base) << 5)
                | u32::from(first),
        );
    }

    pub(in crate::backend) fn emit_stxp(
        &mut self,
        width: Width,
        release: bool,
        status: u8,
        base: u8,
        first: u8,
        second: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x0820_0000
                | (size << 30)
                | (u32::from(status) << 16)
                | (u32::from(release) << 15)
                | (u32::from(second) << 10)
                | (u32::from(base) << 5)
                | u32::from(first),
        );
    }

    pub(in crate::backend) fn emit_cas(
        &mut self,
        width: Width,
        acquire: bool,
        release: bool,
        expected: u8,
        base: u8,
        desired: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x08a0_7c00
                | (size << 30)
                | (u32::from(acquire) << 22)
                | (u32::from(expected) << 16)
                | (u32::from(release) << 15)
                | (u32::from(base) << 5)
                | u32::from(desired),
        );
    }

    pub(in crate::backend) fn emit_ldop(
        &mut self,
        kind: Rmw,
        width: Width,
        acquire: bool,
        release: bool,
        source: u8,
        base: u8,
        destination: u8,
    ) {
        let size = Self::atomic_size(width);
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (u32::from(acquire) << 23)
                | (u32::from(release) << 22)
                | (u32::from(source) << 16)
                | ((kind as u32) << 12)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    pub(in crate::backend) fn compare_swap(
        &mut self,
        instruction: &Instruction,
        expected: Register,
        desired: Register,
        base: Register,
        width: Width,
        acquire: bool,
        release: bool,
    ) -> Result<(), CompileError> {
        if self.isa != Isa::A64 {
            return Err(CompileError::Unsupported("non-A64 compare and swap"));
        }
        let direct = self.atomic_register(expected)?;
        let result = direct.unwrap_or(17);
        let data = self.atomic_register(desired)?;
        let rn = self.register_base(Value::Register(base), instruction, Access::Read)?;

        let mut bindings = Vec::new();
        let mut temporary = None;
        let data = if desired == expected {
            result
        } else if let Some(data) = data {
            data
        } else {
            let scratch = if result != 17 {
                17
            } else {
                let index = (0..31u8)
                    .find(|index| {
                        !Self::reserved(*index)
                            && ![expected, desired, base].contains(&Register::Gpr(*index))
                            && !self.aliases.occupied(*index)
                    })
                    .ok_or(CompileError::Register)?;
                let saved = self.preserve_temporary(index, 0)?;
                bindings.push(Binding {
                    register: Register::Gpr(index),
                    location: saved,
                });
                let layout = self.layout(Layout {
                    bindings: bindings.clone(),
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), layout, false);
                temporary = Some((index, saved));
                index
            };
            self.read(Value::Register(desired), scratch)?
        };
        if direct.is_none() {
            self.read(Value::Register(expected), result)?;
        }
        let before = self.layout(Layout {
            bindings: bindings.clone(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), before, true);
        // Rs/Rt=31 保留原生 ZR 编码，A/R 也保留；不在软件中重解释 acquire。
        self.emit_cas(width, acquire, release, result, rn as u8, data);
        if direct.is_none() {
            bindings.push(Binding {
                register: expected,
                location: Location::Hardware(result),
            });
        }
        self.memory_checkpoint(instruction, &bindings);
        if direct.is_none() {
            self.write(expected, result, width)?;
            bindings.retain(|binding| binding.register != expected);
            self.memory_checkpoint(instruction, &bindings);
        }
        if let Some((index, saved)) = temporary {
            self.restore_temporary(index, saved);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn atomic_register(&self, register: Register) -> Result<Option<u8>, CompileError> {
        match register {
            Register::Zero => Ok(Some(31)),
            Register::Gpr(index) if index < 31 => Ok(match self.aliased(register) {
                Some(Place::Gpr(index)) => Some(index),
                Some(Place::Lane { .. }) => None,
                None => (!Self::reserved(index)).then_some(index),
            }),
            _ => Err(CompileError::Register),
        }
    }
}
