//! 真正访存与成功后的结果/写回提交；每个中间点都能无重读地恢复。

use super::{Access, CompileError, Compiler, MemoryOperand};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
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
    fn memory_checkpoint(&mut self, instruction: &Instruction, bindings: &[Binding]) {
        let layout = if bindings.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: bindings.to_vec(),
                complete_binary: None,
            })
        };
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    fn commit_base(
        &mut self,
        instruction: &Instruction,
        base: Option<Register>,
        bindings: &mut Vec<Binding>,
    ) -> Result<(), CompileError> {
        let Some(base) = base else { return Ok(()) };
        // 原生访存已成功，x16 为更新后的映射地址。只转换一次并提交；
        // 中断恢复也只读寄存器，不重新访问可能变化的 guest 内存。
        if let Register::Gpr(index) = base
            && !Self::reserved(index)
        {
            // SUB Xn, X16, X27 直接提交逻辑基址，不先算入临时值再 MOV。
            self.code.push_u32(0xcb1b_0200 | u32::from(index));
        } else {
            dynasm!(self.code; .arch aarch64; sub x16, x16, x27);
            bindings
                .iter_mut()
                .find(|binding| binding.register == base)
                .expect("writeback recovery binding")
                .location = Location::Hardware(16);
            self.memory_checkpoint(instruction, bindings);
            self.write(base, 16, Width::Double)?;
        }
        bindings.retain(|binding| binding.register != base);
        self.memory_checkpoint(instruction, bindings);
        Ok(())
    }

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
            (Width::Byte | Width::Half | Width::Word, LoadExtension::Sign(Width::Double)) => {
                (2, Width::Double)
            }
            (Width::Byte | Width::Half, LoadExtension::Sign(Width::Word)) => (3, Width::Word),
            _ => return Err(CompileError::Unsupported("load extension")),
        };
        let operand = self.mapped_address(address, width, instruction, Access::Read)?;
        let partial = self.isa == Isa::X64
            && extension == LoadExtension::Zero
            && matches!(width, Width::Byte | Width::Half);
        let target = match destination {
            Register::Gpr(index) if index < 31 && !Self::reserved(index) && !partial => index,
            Register::Zero => 31,
            _ => 17,
        };
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code.push_u32(operand.encode(target, width, opc));
        let mut bindings = Vec::new();
        if let Some(base) = operand.writeback {
            bindings.push(Binding {
                register: base,
                location: Location::GuestAddress(16),
            });
        }
        if target == 17 {
            let location = if partial {
                let Register::Gpr(original) = destination else {
                    return Err(CompileError::Register);
                };
                Location::Low {
                    hardware: target,
                    original,
                    width,
                }
            } else {
                Location::Hardware(target)
            };
            bindings.push(Binding {
                register: destination,
                location,
            });
        }
        self.memory_checkpoint(instruction, &bindings);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.commit_base(instruction, operand.writeback, &mut bindings)?;
        if target == 17 {
            self.write(destination, target, destination_width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    pub(in crate::backend) fn store(
        &mut self,
        instruction: &Instruction,
        source: Value,
        address: MemoryAddress,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let operand = self.mapped_address(address, width, instruction, Access::Write(source))?;
        let source = self.read(source, 17)?;
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code.push_u32(operand.encode(source, width, 0));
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
            Width::Double,
            instruction,
            Access::Prefetch,
        )?;
        // PRFM/PRFUM 保留 hint；不是会读取数据或更新状态的 Load。
        self.code.push_u32(operand.encode(hint, Width::Double, 2));
        Ok(())
    }
}
