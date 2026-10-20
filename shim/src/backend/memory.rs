//! 有效地址与片段内 SP 对齐证明；实际访存提交见 transfer。

mod transfer;

use super::{CompileError, Compiler};
use crate::{ir::*, state::Frame};
use dynasm::dynasm;
use dynasmrt::{DynasmApi, DynasmLabelApi};

struct MemoryOperand {
    /// 已编码的寻址模式；Rt、size 与 opc 由实际访存补入。
    fields: u32,
    writeback: Option<Register>,
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Write(Value),
    Prefetch,
}

impl Access {
    fn checks_sp(self) -> bool {
        !matches!(self, Self::Prefetch)
    }

    fn index_scratch(self) -> bool {
        match self {
            Self::Write(Value::Register(Register::Gpr(index))) => !Compiler::reserved(index),
            Self::Write(Value::Register(Register::Zero) | Value::Immediate(0)) => true,
            Self::Write(_) => false,
            Self::Read | Self::Prefetch => true,
        }
    }
}

impl Extend {
    fn encoding(self) -> u32 {
        match self {
            Self::Uxtw => 2,
            Self::Lsl => 3,
            Self::Sxtw => 6,
            Self::Sxtx => 7,
        }
    }
}

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn address(&mut self, address: Address, base: u8) -> Result<(), CompileError> {
        if base != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(base));
        }
        if let Some(index) = address.index {
            if index.shift > 4 {
                return Err(CompileError::Unsupported("address index shift"));
            }
            let register = self.read(Value::Register(index.register), 17)?;
            // ADD (extended register) 也覆盖 X64 的 LSL；不修改 NZCV。
            self.code.push_u32(
                0x8b20_0000
                    | (u32::from(register) << 16)
                    | (index.extend.encoding() << 13)
                    | (u32::from(index.shift) << 10)
                    | (16 << 5)
                    | 16,
            );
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

    fn check_sp(&mut self, base: Value, hardware: u8, instruction: &Instruction) {
        if base == Value::Register(Register::Sp) && !self.sp_aligned {
            let fault = self.code.new_dynamic_label();
            // 原始逻辑 SP 必须对齐；位移后的有效地址不参与本项检查。
            dynasm!(self.code; .arch aarch64; and x17, X(hardware), 15; cbnz x17, =>fault);
            self.sp_faults
                .push((fault, instruction.pc, instruction.length));
            self.sp_aligned = true;
        }
    }

    fn mapped_address(
        &mut self,
        address: MemoryAddress,
        width: Width,
        instruction: &Instruction,
        access: Access,
    ) -> Result<MemoryOperand, CompileError> {
        let address = match address {
            MemoryAddress::Offset(address) => address,
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != crate::source::Isa::A64 || !(-256..=255).contains(&offset) {
                    return Err(CompileError::Unsupported("indexed memory address"));
                }
                let value = Value::Register(base);
                let hardware = self.read(value, 16)?;
                if access.checks_sp() {
                    self.check_sp(value, hardware, instruction);
                }
                dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
                return Ok(MemoryOperand {
                    fields: 0x3800_0000
                        | ((u32::from(offset as u16) & 511) << 12)
                        | ((if mode == IndexMode::Pre { 3 } else { 1 }) << 10)
                        | (16 << 5),
                    writeback: Some(base),
                });
            }
        };
        let base = self.read(address.base, 16)?;
        if access.checks_sp() {
            self.check_sp(address.base, base, instruction);
        }
        let plain = !address.address32 && address.segment.is_none();
        let scale = u32::from(width.bits() / 8);
        let fields = if plain
            && address.index.is_none()
            && let Ok(offset) = u32::try_from(address.displacement)
            && offset.is_multiple_of(scale)
            && offset / scale < 4096
        {
            Some(0x3900_0000 | ((offset / scale) << 10))
        } else if plain && address.index.is_none() && (-256..=255).contains(&address.displacement) {
            Some(0x3800_0000 | (((address.displacement as u32) & 511) << 12))
        } else {
            None
        };
        if let Some(fields) = fields {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            return Ok(MemoryOperand {
                fields: fields | (16 << 5),
                writeback: None,
            });
        }
        if plain
            && address.displacement == 0
            && let Some(index) = address.index
            && (index.shift == 0 || u32::from(index.shift) == scale.trailing_zeros())
            && (access.index_scratch()
                || !matches!(index.register, Register::Sp)
                    && !matches!(index.register, Register::Gpr(i) if Self::reserved(i)))
        {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            let register = self.read(Value::Register(index.register), 17)?;
            return Ok(MemoryOperand {
                fields: 0x3820_0800
                    | (u32::from(register) << 16)
                    | (index.extend.encoding() << 13)
                    | (u32::from(index.shift != 0) << 12)
                    | (16 << 5),
                writeback: None,
            });
        }
        self.address(address, base)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(MemoryOperand {
            fields: 0x3900_0000 | (16 << 5),
            writeback: None,
        })
    }

    pub(super) fn sp_alignment_after(&mut self, operation: &Operation) {
        match operation {
            Operation::Load {
                address:
                    MemoryAddress::Indexed {
                        base: Register::Sp,
                        offset,
                        ..
                    },
                ..
            }
            | Operation::Store {
                address:
                    MemoryAddress::Indexed {
                        base: Register::Sp,
                        offset,
                        ..
                    },
                ..
            } => {
                self.sp_aligned &= offset % 16 == 0;
            }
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
