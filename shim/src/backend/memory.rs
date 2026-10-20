//! 有效地址、访存提交与片段内 SP 对齐证明。

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn address(&mut self, address: Address, base: u8) -> Result<(), CompileError> {
        if base != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(base));
        }
        if let Some((index, shift)) = address.index {
            let index = self.read(Value::Register(index), 17)?;
            dynasm!(self.code; .arch aarch64; add x16, x16, X(index), LSL u32::from(shift));
        }
        if address.displacement != 0 {
            self.constant(17, address.displacement as u64);
            dynasm!(self.code; .arch aarch64; add x16, x16, x17);
        }
        if address.address32 {
            dynasm!(self.code; .arch aarch64; mov w16, w16);
        }
        if let Some(slot) = address.segment {
            self.load64(17, Frame::TLS + slot as u32 * 8);
            dynasm!(self.code; .arch aarch64; add x16, x16, x17);
        }
        Ok(())
    }

    /// 可编码偏移留在 LDR/STR 中，SP 对齐检查复用原基址装入。
    fn mapped_address(
        &mut self,
        address: Address,
        width: Width,
        instruction: &Instruction,
    ) -> Result<u32, CompileError> {
        let base = self.read(address.base, 16)?;
        if address.base == Value::Register(Register::Sp) && !self.sp_aligned {
            let fault = self.code.new_dynamic_label();
            // 保留 NZCV，检查原始逻辑 SP，而不是加位移后的有效地址。
            dynasm!(self.code; .arch aarch64; and x17, X(base), 15; cbnz x17, =>fault);
            self.sp_faults
                .push((fault, instruction.pc, instruction.length));
            self.sp_aligned = true;
        }
        let scale = u32::from(width.bits() / 8);
        if address.index.is_none()
            && !address.address32
            && address.segment.is_none()
            && let Ok(offset) = u32::try_from(address.displacement)
            && offset.is_multiple_of(scale)
            && offset / scale < 4096
        {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            return Ok(offset);
        }
        self.address(address, base)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(0)
    }

    pub(super) fn load(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        address: Address,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let offset = self.mapped_address(address, width, instruction)?;
        let target = match destination {
            Register::Gpr(index)
                if index < 31
                    && !Self::reserved(index)
                    && !(self.isa == Isa::X64 && matches!(width, Width::Byte | Width::Half)) =>
            {
                index
            }
            Register::Zero => 31,
            _ => 17,
        };
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(target), [x16, offset]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(target), [x16, offset]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr W(target), [x16, offset]),
            Width::Double => {
                dynasm!(self.code; .arch aarch64; ldr X(target), [x16, offset])
            }
        }
        // 真正的访存已经成功，不能通过重读 guest 内存恢复。
        // 保留/部分目的尚未写回时，结果仍在 scratch x17。
        let layout = if target == 17 {
            let location = if self.isa == Isa::X64 && matches!(width, Width::Byte | Width::Half) {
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
            self.layout(Layout {
                bindings: vec![Binding {
                    register: destination,
                    location,
                }],
                complete_binary: None,
            })
        } else {
            0
        };
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        if target == 17 {
            self.write(destination, target, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    pub(super) fn store(
        &mut self,
        instruction: &Instruction,
        source: Value,
        address: Address,
        width: Width,
        ordering: Ordering,
    ) -> Result<(), CompileError> {
        let offset = self.mapped_address(address, width, instruction)?;
        let source = self.read(source, 17)?;
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb W(source), [x16, offset]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh W(source), [x16, offset]),
            Width::Word => dynasm!(self.code; .arch aarch64; str W(source), [x16, offset]),
            Width::Double => {
                dynasm!(self.code; .arch aarch64; str X(source), [x16, offset])
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        if ordering == Ordering::X64Tso {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
        Ok(())
    }

    pub(super) fn sp_alignment_after(&mut self, operation: &Operation) {
        match operation {
            Operation::Binary {
                destination: Some(Register::Sp),
                kind: Binary::Add | Binary::Sub,
                left: Value::Register(Register::Sp),
                right: Value::Immediate(value),
                ..
            } if value.is_multiple_of(16) => {}
            Operation::Move {
                destination: Register::Sp,
                source,
                ..
            } => {
                self.sp_aligned = match source {
                    Value::Immediate(value) => value.is_multiple_of(16),
                    Value::Register(Register::Zero) => true,
                    Value::Register(Register::Sp) => self.sp_aligned,
                    _ => false,
                };
            }
            Operation::Binary {
                destination: Some(Register::Sp),
                ..
            }
            | Operation::Address {
                destination: Register::Sp,
                ..
            }
            | Operation::Load {
                destination: Register::Sp,
                ..
            }
            | Operation::TlsRead {
                destination: Register::Sp,
                ..
            } => self.sp_aligned = false,
            Operation::A64 {
                registers, writes, ..
            } if registers.iter().enumerate().any(|(index, register)| {
                *register == Some(Register::Sp) && writes & (1 << index) != 0
            }) =>
            {
                self.sp_aligned = false
            }
            _ => {}
        }
    }
}
