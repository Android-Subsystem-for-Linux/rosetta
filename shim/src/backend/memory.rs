//! 各访存族共享的有效地址编码；对齐证明和成功提交各自归属子模块。

mod alignment;
mod atomic;
mod commit;
mod exclusive;
mod fault;
mod pair;
mod rmw;
mod simd;
mod transfer;

use super::{CompileError, Compiler};
use crate::ir::*;
use dynasm::dynasm;
use dynasmrt::DynasmApi;

struct MemoryOperand {
    /// 已编码的寻址模式；Rt、size 与 opc 由实际访存补入。
    fields: u32,
    writeback: Option<Register>,
    /// 真实 Rn 是否仍为 B + 原逻辑基址；合成完整有效地址后不成立。
    original_base: bool,
    /// 真正留在访存编码中的逻辑索引；保留其原生 abort 别名约束。
    native_index: Option<Register>,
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
    fn memory_base(
        &mut self,
        value: Value,
        instruction: &Instruction,
        access: Access,
    ) -> Result<u8, CompileError> {
        let hardware = self.read(value, 16)?;
        if access.checks_sp() {
            self.check_sp(value, hardware, instruction);
        }
        Ok(hardware)
    }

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
            let tls = self.read_tls(slot, 17);
            dynasm!(self.code; .arch aarch64; add x16, x16, X(tls));
        }
        Ok(())
    }

    fn mapped_address(
        &mut self,
        address: MemoryAddress,
        bytes: u8,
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
                let hardware = self.memory_base(value, instruction, access)?;
                dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
                return Ok(MemoryOperand {
                    fields: 0x3800_0000
                        | ((u32::from(offset as u16) & 511) << 12)
                        | ((if mode == IndexMode::Pre { 3 } else { 1 }) << 10)
                        | (16 << 5),
                    writeback: Some(base),
                    original_base: true,
                    native_index: None,
                });
            }
        };
        let base = self.memory_base(address.base, instruction, access)?;
        let plain = !address.address32 && address.segment.is_none();
        let scale = u32::from(bytes);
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
                original_base: true,
                native_index: None,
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
                original_base: true,
                native_index: Some(index.register),
            });
        }
        self.address(address, base)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(MemoryOperand {
            fields: 0x3900_0000 | (16 << 5),
            writeback: None,
            original_base: false,
            native_index: None,
        })
    }

    fn pair_address(
        &mut self,
        address: MemoryAddress,
        bytes: u8,
        instruction: &Instruction,
    ) -> Result<MemoryOperand, CompileError> {
        let scale = i64::from(bytes);
        let encode = |offset: i64, mode: u32, writeback, original_base| MemoryOperand {
            fields: 0x2800_0000
                | (mode << 23)
                | (((offset / scale) as u32 & 127) << 15)
                | (16 << 5),
            writeback,
            original_base,
            native_index: None,
        };
        let address = match address {
            MemoryAddress::Indexed { base, offset, mode } => {
                if self.isa != crate::source::Isa::A64
                    || i64::from(offset) % scale != 0
                    || !(-64..=63).contains(&(i64::from(offset) / scale))
                {
                    return Err(CompileError::Unsupported("indexed pair memory address"));
                }
                let hardware =
                    self.memory_base(Value::Register(base), instruction, Access::Read)?;
                dynasm!(self.code; .arch aarch64; add x16, x27, X(hardware));
                return Ok(encode(
                    i64::from(offset),
                    if mode == IndexMode::Pre { 3 } else { 1 },
                    Some(base),
                    true,
                ));
            }
            MemoryAddress::Offset(address) => address,
        };
        let base = self.memory_base(address.base, instruction, Access::Read)?;
        if !address.address32
            && address.segment.is_none()
            && address.index.is_none()
            && address.displacement % scale == 0
            && (-64..=63).contains(&(address.displacement / scale))
        {
            dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
            return Ok(encode(address.displacement, 2, None, true));
        }
        self.address(address, base)?;
        dynasm!(self.code; .arch aarch64; add x16, x27, x16);
        Ok(encode(0, 2, None, false))
    }
}
