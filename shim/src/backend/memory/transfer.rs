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
        let operand = self.mapped_address(address, width.bits() / 8, instruction, Access::Read)?;
        let fault_bindings = self.load_fault_bindings(&[destination], address, &operand)?;
        let fault_layout = if fault_bindings.is_empty() {
            0
        } else {
            self.layout(Layout {
                bindings: fault_bindings,
                complete_binary: None,
                ..Layout::default()
            })
        };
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
        self.checkpoint(Pc::Guest(instruction.pc), fault_layout, true);
        self.code.push_u32(if ordering == Ordering::Acquire {
            0x08df_fc00
                | ((width.bits().trailing_zeros() - 3) << 30)
                | operand.base_field()
                | u32::from(target)
        } else {
            operand.encode(target, width, opc)
        });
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
        let operand = self.mapped_address(
            address,
            width.bits() / 8,
            instruction,
            Access::Write(source),
        )?;
        let source = self.read(source, 17)?;
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.code.push_u32(if ordering == Ordering::Release {
            0x089f_fc00
                | ((width.bits().trailing_zeros() - 3) << 30)
                | operand.base_field()
                | u32::from(source)
        } else {
            operand.encode(source, width, 0)
        });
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
            8,
            instruction,
            Access::Prefetch,
        )?;
        // PRFM/PRFUM 保留 hint；不是会读取数据或更新状态的 Load。
        self.code.push_u32(operand.encode(hint, Width::Double, 2));
        Ok(())
    }
}
