//! 真正访存与成功后的结果/写回提交；每个中间点都能无重读地恢复。

use super::{Access, CompileError, Compiler, MemoryOperand};
use crate::{
    ir::*,
    recovery::{Binding, Location, Pc},
    source::Isa,
};
use dynasm::dynasm;
use dynasmrt::DynasmApi;

impl MemoryOperand {
    fn encode(&self, target: u8, width: Width, opc: u32) -> u32 {
        let size = width.bits().trailing_zeros() - 3;
        self.fields | (size << 30) | (opc << 22) | u32::from(target)
    }
}

impl Compiler {
    pub(in crate::backend) fn load(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        address: MemoryAddress,
        width: Width,
        extension: LoadExtension,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let (opc, destination_width) = match (width, extension) {
            (_, LoadExtension::Zero) => (1, width),
            (_, LoadExtension::ZeroExtend(destination)) if destination.bits() > width.bits() => {
                (1, destination)
            }
            (Width::Byte | Width::Half | Width::Word, LoadExtension::Sign(Width::Double)) => {
                (2, Width::Double)
            }
            (Width::Byte | Width::Half, LoadExtension::Sign(Width::Word)) => (3, Width::Word),
            (Width::Byte, LoadExtension::Sign(Width::Half)) => (3, Width::Half),
            _ => return Err(CompileError::Unsupported("load extension")),
        };
        let operand = self.mapped_address(
            address,
            width.bits() / 8,
            instruction,
            Access::Read,
            ordering != Ordering::Acquire,
        )?;
        let fault_bindings = self.load_fault_bindings(&[destination], address, &operand)?;
        let fault_layout = self.access_layout(fault_bindings, &operand);
        let partial =
            self.isa == Isa::X64 && matches!(destination_width, Width::Byte | Width::Half);
        let target = self.load_target(destination, address, &operand, partial);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), fault_layout, true);
        self.code.push_u32(if ordering == Ordering::Acquire {
            0x08df_fc00
                | ((width.bits().trailing_zeros() - 3) << 30)
                | operand.base_field()
                | u32::from(target)
        } else {
            operand.encode(target, width, opc)
        });
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        if target == 17 {
            bindings.push(self.load_result_binding(destination, destination_width, partial)?);
        }
        self.memory_checkpoint(instruction, &bindings);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.commit_base(instruction, &operand, &mut bindings)?;
        if target == 17 {
            self.write(destination, target, destination_width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn load_target(
        &self,
        destination: Register,
        address: MemoryAddress,
        operand: &MemoryOperand,
        partial: bool,
    ) -> u8 {
        let preserves_input = match address {
            MemoryAddress::Offset(address) => {
                operand.native_base && address.base == Value::Register(destination)
                    || operand.native_index == Some(destination)
            }
            MemoryAddress::Indexed { .. } => false,
        };
        // A64 Data Abort 可把非基址/索引的 load 目的置 UNKNOWN；x64 必须保留旧值。
        // 只有真实原生地址别名能直接写 guest，其余用 scratch 在成功后提交。
        match destination {
            Register::Gpr(index)
                if index < 31
                    && !Self::reserved(index)
                    && !partial
                    && (self.isa != Isa::X64 || preserves_input) =>
            {
                index
            }
            Register::Zero => 31,
            _ => 17,
        }
    }

    fn load_result_binding(
        &self,
        destination: Register,
        width: Width,
        partial: bool,
    ) -> Result<Binding, CompileError> {
        let (register, location) = if partial {
            let (original, shift) = match destination {
                Register::Gpr(index @ 0..=15) => (index, 0),
                Register::HighByte(index @ 0..=3) if width == Width::Byte => (index, 8),
                _ => return Err(CompileError::Register),
            };
            (
                Register::Gpr(original),
                Location::Partial {
                    hardware: 17,
                    original,
                    shift,
                    width,
                },
            )
        } else {
            (destination, Location::Hardware(17))
        };
        Ok(Binding { register, location })
    }

    pub(in crate::backend) fn store(
        &mut self,
        instruction: &Instruction,
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let operand = self.mapped_address(
            address,
            width.bits() / 8,
            instruction,
            Access::Write(source),
            ordering != Ordering::Release,
        )?;
        let source = self.read(source, 17)?;
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        let layout = self.access_layout(Vec::new(), &operand);
        self.checkpoint(Pc::Guest(instruction.pc), layout, true);
        self.code.push_u32(if ordering == Ordering::Release {
            0x089f_fc00
                | ((width.bits().trailing_zeros() - 3) << 30)
                | operand.base_field()
                | u32::from(source)
        } else {
            operand.encode(source, width, 0)
        });
        let mut bindings: Vec<_> = operand.committed_bindings().collect();
        self.memory_checkpoint(instruction, &bindings);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.commit_base(instruction, &operand, &mut bindings)
    }

    pub(in crate::backend) fn prefetch(
        &mut self,
        instruction: &Instruction,
        address: Address,
        hint: u8,
    ) -> Result<(), CompileError> {
        if hint >= 32 {
            return Err(CompileError::Unsupported("prefetch hint"));
        }
        let operand = self.mapped_address(
            MemoryAddress::Offset(address),
            8,
            instruction,
            Access::Prefetch,
            true,
        )?;
        // PRFM/PRFUM 保留 hint；不是会读取数据或更新状态的 Load。
        self.code.push_u32(operand.encode(hint, Width::Double, 2));
        Ok(())
    }
}
