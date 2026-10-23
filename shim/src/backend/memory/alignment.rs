//! 逻辑 SP 的原生对齐检查和片段内证明；基址必须在借用寄存器前检查。

use super::Compiler;
use crate::ir::*;
use dynasm::dynasm;
use dynasmrt::DynasmApi;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn check_sp(&mut self, base: Value, hardware: u8, instruction: &Instruction) {
        if base == Value::Register(Register::Sp) && !self.sp_aligned {
            let fault = self.code.new_dynamic_label();
            // 原始逻辑 SP 必须对齐；位移后的有效地址不参与本项检查。
            dynasm!(self.code; .arch aarch64; and x17, X(hardware), 15);
            self.zero_condition(17, true, true, fault);
            self.sp_faults
                .push((fault, instruction.pc, instruction.length));
            self.sp_aligned = true;
        }
    }

    pub(in crate::backend) fn sp_alignment_after(&mut self, operation: &Operation) {
        let address = match operation {
            Operation::Load { address, .. }
            | Operation::Store { address, .. }
            | Operation::LoadPair { address, .. }
            | Operation::StorePair { address, .. }
            | Operation::SimdMemory { address, .. } => Some(address),
            _ => None,
        };
        if let Some(MemoryAddress::Indexed {
            base: Register::Sp,
            offset,
            ..
        }) = address
        {
            self.sp_aligned &= offset % 16 == 0;
            return;
        }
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
            } if registers
                .iter()
                .enumerate()
                .any(|(i, register)| *register == Some(Register::Sp) && writes & (1 << i) != 0) =>
            {
                self.sp_aligned = false
            }
            _ => {}
        }
    }
}
