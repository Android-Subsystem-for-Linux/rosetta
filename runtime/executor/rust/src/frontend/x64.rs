//! x86/x64 原始编码直接译到共享操作，不生成供 A64 前端再次译码的机器码。
#![forbid(unsafe_code)]

mod avx;
mod crypto;
mod decoded;
mod fma;
mod gather;
mod hash;
mod mmx;
mod operand;
mod operation;
mod simd;
mod stack;
mod string_compare;
mod x86;
mod x87;

use super::DecodeError;
use crate::{ir::*, source::Isa};
use decoded::{Decoded, DecodedOperand, Opcode, RegClass, RegSpec};

struct X64 {
    isa: Isa,
    raw_bytes: [u8; 15],
    raw_len: u8,
    instruction: Decoded,
    pc: u64,
    length: u8,
    int3: bool,
    /// `F3 90`：自旋等待提示，映射为 A64 的 YIELD。
    pause: bool,
    vector: avx::VectorEncoding,
}

pub fn decode(bytes: &[u8], pc: u64) -> Result<Instruction, DecodeError> {
    decode_isa(Isa::X64, bytes, pc)
}

pub fn decode_isa(isa: Isa, bytes: &[u8], pc: u64) -> Result<Instruction, DecodeError> {
    decode_with_extra_length(isa, &bytes[..bytes.len().min(15)], pc, 0)
}

fn decode_with_extra_length(
    isa: Isa,
    bytes: &[u8],
    pc: u64,
    extra: u8,
) -> Result<Instruction, DecodeError> {
    let (instruction, length) = match Decoded::decode_raw(isa, bytes, extra) {
        Ok(decoded) => decoded,
        Err(error) => {
            if error.too_long
                && extra == 0
                && let Some(index) = redundant_prefix(bytes, isa)
            {
                // yaxpeax 2.2 在慢速循环中先检查已读取字节数，再解释第 15 个
                // 字节，因而拒绝 14 个前缀加一字节操作码的合法指令。只删除
                // 一个相同前缀；原长度和 RIP/EIP 基准仍由 extra 补回。
                let mut normalized = bytes.to_vec();
                normalized.remove(index);
                return decode_with_extra_length(isa, &normalized, pc, 1);
            }
            return Err(
                if error.exhausted && bytes.len() + usize::from(extra) < 15 {
                    DecodeError::Truncated { isa, pc }
                } else {
                    DecodeError::Invalid { isa, pc }
                },
            );
        }
    };
    let opcode = instruction.opcode();
    if matches!(opcode, Opcode::UD0 | Opcode::UD1 | Opcode::UD2) {
        return Err(DecodeError::Invalid { isa, pc });
    }
    let vector = avx::VectorEncoding::new(&instruction);
    let raw_len = length - extra;
    let mut raw_bytes = [0u8; 15];
    raw_bytes[..usize::from(raw_len)].copy_from_slice(&bytes[..usize::from(raw_len)]);
    let decoder = X64 {
        isa,
        raw_bytes,
        raw_len,
        instruction,
        pc,
        length,
        int3: opcode == Opcode::INT && is_int3(bytes, isa),
        pause: opcode == Opcode::NOP && is_pause(bytes, isa),
        vector,
    };
    decoder.validate_prefixes()?;
    decoder.validate_vex()?;
    let operation = decoder.operation()?;
    Ok(Instruction {
        pc,
        length: decoder.length(),
        x64_isa: decoder.vector.isa,
        operation: decoder.vector_operation(operation),
    })
}

fn is_prefix(byte: u8, isa: Isa) -> bool {
    matches!(
        byte,
        0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3
    ) || (isa == Isa::X64 && matches!(byte, 0x40..=0x4f))
}

fn prefix_end(bytes: &[u8], isa: Isa) -> usize {
    bytes
        .iter()
        .position(|byte| !is_prefix(*byte, isa))
        .unwrap_or(bytes.len())
}

/// 第一个非前缀字节是 `0x90` 且前缀里有 `F3`：`F3 90` 即 PAUSE。
fn is_pause(bytes: &[u8], isa: Isa) -> bool {
    let index = prefix_end(bytes, isa);
    bytes.get(index) == Some(&0x90) && bytes[..index].contains(&0xf3)
}

fn is_int3(bytes: &[u8], isa: Isa) -> bool {
    let index = prefix_end(bytes, isa);
    bytes.get(index) == Some(&0xcc)
}

impl X64 {
    fn validate_prefixes(&self) -> Result<(), DecodeError> {
        let prefixes = &self.instruction.prefixes;
        let mandatory_count_prefix = matches!(
            self.instruction.opcode(),
            Opcode::POPCNT | Opcode::LZCNT | Opcode::TZCNT
        );
        let string_prefix = (matches!(
            self.instruction.opcode(),
            Opcode::MOVS | Opcode::STOS | Opcode::LODS
        ) && prefixes.rep())
            || (matches!(self.instruction.opcode(), Opcode::CMPS | Opcode::SCAS)
                && prefixes.rep_any());
        let atomic_prefix = matches!(
            self.instruction.opcode(),
            Opcode::XADD
                | Opcode::CMPXCHG
                | Opcode::CMPXCHG8B
                | Opcode::CMPXCHG16B
                | Opcode::XCHG
                | Opcode::ADD
                | Opcode::SUB
                | Opcode::AND
                | Opcode::OR
                | Opcode::XOR
                | Opcode::ADC
                | Opcode::SBB
                | Opcode::NOT
                | Opcode::NEG
                | Opcode::INC
                | Opcode::DEC
                | Opcode::BTS
                | Opcode::BTR
                | Opcode::BTC
        ) && prefixes.lock()
            && self.instruction.operand(0).is_memory();
        let simd_prefix = matches!(
            self.instruction.opcode(),
            Opcode::MOVDQU
                | Opcode::LDDQU
                | Opcode::MOVQ
                | Opcode::PSHUFHW
                | Opcode::PSHUFLW
                | Opcode::MOVSS
                | Opcode::MOVSD
                | Opcode::MOVDDUP
                | Opcode::MOVSHDUP
                | Opcode::MOVSLDUP
                | Opcode::MOVNTDQ
                | Opcode::MOVNTDQA
                | Opcode::MOVNTPD
                | Opcode::CVTSS2SD
                | Opcode::CVTSD2SS
                | Opcode::CVTDQ2PD
                | Opcode::CVTPD2DQ
                | Opcode::CVTSI2SS
                | Opcode::CVTSI2SD
                | Opcode::CVTSD2SI
                | Opcode::CVTSS2SI
                | Opcode::CVTTSD2SI
                | Opcode::CVTTSS2SI
                | Opcode::CRC32
                | Opcode::CVTTPS2DQ
                | Opcode::CMPSS
                | Opcode::CMPSD
                | Opcode::MINSS
                | Opcode::MINSD
                | Opcode::MAXSS
                | Opcode::MAXSD
                | Opcode::ADDSS
                | Opcode::ADDSD
                | Opcode::SUBSS
                | Opcode::SUBSD
                | Opcode::MULSS
                | Opcode::MULSD
                | Opcode::DIVSS
                | Opcode::DIVSD
                | Opcode::SQRTSS
                | Opcode::SQRTSD
                | Opcode::RSQRTSS
                | Opcode::RCPSS
                | Opcode::HADDPS
                | Opcode::HSUBPS
                | Opcode::ADDSUBPS
        );
        let branch_prefix =
            matches!(self.instruction.opcode(), Opcode::JMP | Opcode::CALL) && prefixes.rep_any();
        let endbr_prefix = matches!(self.instruction.opcode(), Opcode::ENDBR64 | Opcode::ENDBR32);
        let rdssp_prefix = prefixes.rep() && self.rdssp();
        // PAUSE：`F3 90`，自旋循环的常规提示，不是拒绝项。必须没有操作数，否则是
        // CET 的影子栈读写（`F3 0F 1E …`），仍按未支持处理。
        let pause_prefix = self.pause;
        if prefixes.lock() && !atomic_prefix
            || prefixes.rep_any()
                && self.instruction.opcode() != Opcode::RETURN
                && !mandatory_count_prefix
                && !string_prefix
                && !simd_prefix
                && !branch_prefix
                && !endbr_prefix
                && !rdssp_prefix
                && !pause_prefix
        {
            return Err(self.unsupported());
        }
        Ok(())
    }

    fn rdssp(&self) -> bool {
        self.instruction.opcode() == Opcode::NOP
            && !self.instruction.prefixes.operand_size()
            && matches!(self.instruction.operand(0), DecodedOperand::Register { .. })
            && matches!(self.instruction.operand(1), DecodedOperand::Register { reg } if reg.num() == 1)
    }
}

fn redundant_prefix(bytes: &[u8], isa: Isa) -> Option<usize> {
    let count = bytes
        .iter()
        .take(16)
        .take_while(|byte| is_prefix(**byte, isa))
        .count();
    if count != 14 {
        return None;
    }
    (1..14).find_map(|index| (0..index).find(|previous| bytes[*previous] == bytes[index]))
}

impl X64 {
    fn length(&self) -> u8 {
        self.length
    }

    fn next_pc(&self) -> u64 {
        self.isa.next_pc(self.pc, self.length())
    }

    fn control_width(&self) -> Width {
        if self.isa == Isa::X86 {
            Width::Word
        } else {
            Width::Double
        }
    }

    fn target_pc(&self, offset: u64) -> u64 {
        let target = self.next_pc().wrapping_add(offset);
        if self.isa == Isa::X86 {
            u64::from(target as u32)
        } else {
            target
        }
    }

    fn unsupported(&self) -> DecodeError {
        self.instruction.unsupported(self.isa, self.pc)
    }

    fn multiply(&self, kind: MultiplyKind) -> Result<Operation, DecodeError> {
        let (destination, left, right) = match self.instruction.operand_count() {
            1 => (
                None,
                self.operand(0)?,
                Operand::Value(Value::Register(Register::Gpr(0))),
            ),
            2 if kind == MultiplyKind::Signed => {
                let destination = self.destination()?;
                (
                    Some(destination),
                    Operand::Value(Value::Register(destination)),
                    self.operand(1)?,
                )
            }
            3 if kind == MultiplyKind::Signed => (
                Some(self.destination()?),
                self.operand(1)?,
                Operand::Value(self.value(2)?),
            ),
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::X64Multiply {
            kind,
            destination,
            left,
            right,
            width: self.width(0)?,
        })
    }

    fn condition_code(&self) -> u8 {
        self.instruction.condition().expect("x86 condition")
    }

    fn mov(&self) -> Result<Operation, DecodeError> {
        if let Some(op) = self.mov_segment()? {
            return Ok(op);
        }
        Ok(if self.instruction.operand(0).is_memory() {
            Operation::Store {
                source: self.value(1)?,
                address: MemoryAddress::Offset(self.address(0, true)?),
                width: self.width(0)?,
                ordering: Ordering::Plain,
            }
        } else if self.instruction.operand(1).is_memory() {
            Operation::Load {
                destination: self.destination()?,
                address: MemoryAddress::Offset(self.address(1, true)?),
                width: self.width(0)?,
                extension: LoadExtension::Zero,
                ordering: Ordering::Plain,
            }
        } else {
            Operation::Move {
                destination: self.destination()?,
                source: self.value(1)?,
                width: self.width(0)?,
            }
        })
    }

    fn carry_binary(&self) -> Result<Operation, DecodeError> {
        let destination = self.operand(0)?;
        let kind = if self.instruction.opcode() == Opcode::ADC {
            CarryBinaryKind::Add
        } else {
            CarryBinaryKind::Subtract
        };
        if self.instruction.prefixes.lock() {
            let Operand::Memory(address) = destination else {
                return Err(self.unsupported());
            };
            return Ok(Operation::X64LockedCarry {
                kind,
                address,
                right: self.value(1)?,
                width: self.width(0)?,
            });
        }
        Ok(Operation::X64CarryBinary {
            kind,
            destination,
            left: destination,
            right: self.operand(1)?,
            width: self.width(0)?,
        })
    }

    fn binary(&self) -> Result<Operation, DecodeError> {
        let width = self.width(0)?;
        let opcode = self.instruction.opcode();
        let kind = match opcode {
            Opcode::ADD => Binary::Add,
            Opcode::SUB | Opcode::CMP => Binary::Sub,
            Opcode::AND | Opcode::TEST => Binary::And,
            Opcode::OR => Binary::Or,
            _ => Binary::Xor,
        };
        if self.instruction.prefixes.lock() {
            let Operand::Memory(address) = self.operand(0)? else {
                return Err(self.unsupported());
            };
            return Ok(Operation::X64LockedBinary {
                kind,
                address,
                right: self.value(1)?,
                width,
            });
        }
        let left = self.operand(0)?;
        let right = self.operand(1)?;
        let destination = if matches!(opcode, Opcode::CMP | Opcode::TEST) {
            None
        } else {
            Some(match left {
                Operand::Value(Value::Register(register)) => BinaryDestination::Register(register),
                Operand::Memory(_) => BinaryDestination::LeftMemory,
                _ => return Err(self.unsupported()),
            })
        };
        Ok(Operation::Binary {
            kind,
            destination,
            left,
            right,
            width,
            flags: Flags::X64,
        })
    }

    /// 64 位下 `REX.W=1` 在 Intel/AMD 均覆盖 `0x66`（如 SysV AMD64 GD TLS `66 66 48 E8 rel32`）；
    /// 不带 `REX.W` 的 `0x66` near 控制转移在 Intel/AMD 上行为不一，仍显式拒绝。
    fn has_narrow_control_override(&self) -> bool {
        self.instruction.prefixes.operand_size() && !self.instruction.prefixes.rex_w()
    }

    fn jump(&self, condition: Option<Condition>) -> Result<Operation, DecodeError> {
        match self.operand(0)? {
            Operand::Value(Value::Immediate(offset)) => Ok(Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(self.target_pc(offset)),
                condition,
            }),
            target
                if condition.is_none()
                    && !self.has_narrow_control_override()
                    && self.width(0)? == self.control_width() =>
            {
                Ok(Operation::X64Jump { target })
            }
            _ => Err(self.unsupported()),
        }
    }

    fn extend(&self) -> Result<Operation, DecodeError> {
        let (from, to) = self.extension_widths()?;
        if from.bits() > to.bits() {
            return Err(self.unsupported());
        }
        let signed = self.instruction.opcode() != Opcode::MOVZX;
        let destination = self.destination()?;
        Ok(if self.instruction.operand(1).is_memory() {
            Operation::Load {
                destination,
                address: MemoryAddress::Offset(self.address(1, true)?),
                width: from,
                extension: if from == to {
                    LoadExtension::Zero
                } else if signed {
                    LoadExtension::Sign(to)
                } else {
                    LoadExtension::ZeroExtend(to)
                },
                ordering: Ordering::Plain,
            }
        } else if from == to {
            Operation::Move {
                destination,
                source: self.value(1)?,
                width: to,
            }
        } else {
            Operation::Extend {
                destination,
                source: self.value(1)?,
                from,
                to,
                signed,
            }
        })
    }

    fn extension_widths(&self) -> Result<(Width, Width), DecodeError> {
        if self.instruction.opcode() != Opcode::MOVSXD {
            return Ok((self.width(1)?, self.width(0)?));
        }
        if self.isa != Isa::X64 {
            return Err(self.unsupported());
        }
        // yaxpeax 2.2 的 Gdq_Ed 固定给 Q/D；63/r 的实际宽度仍由前缀决定。
        if self.instruction.prefixes.rex_w() {
            return Ok((Width::Word, Width::Double));
        }
        if self.instruction.prefixes.operand_size() {
            // Intel 读16位、AMD读32位；未选择guest厂商时不能猜测故障范围。
            if self.instruction.operand(1).is_memory() {
                return Err(self.unsupported());
            }
            return Ok((Width::Half, Width::Half));
        }
        Ok((Width::Word, Width::Word))
    }

    fn call(&self) -> Result<Operation, DecodeError> {
        if self.has_narrow_control_override() {
            return Err(self.unsupported());
        }
        let target = if self.instruction.operand(0).is_memory() {
            Operand::Memory(self.address(0, true)?)
        } else {
            Operand::Value(match self.value(0)? {
                Value::Immediate(offset) => Value::Immediate(self.target_pc(offset)),
                register if self.width(0)? == self.control_width() => register,
                _ => return Err(self.unsupported()),
            })
        };
        Ok(Operation::X64Call { target })
    }

    fn ret(&self) -> Result<Operation, DecodeError> {
        if self.has_narrow_control_override()
            || self.instruction.prefixes.rep()
                && self.instruction.operand(0) != DecodedOperand::Nothing
        {
            return Err(self.unsupported());
        }
        let pop_bytes = match self.instruction.operand(0) {
            DecodedOperand::Nothing => 0,
            DecodedOperand::ImmediateU16 { imm } => imm,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::X64Return { pop_bytes })
    }
}

#[cfg(test)]
mod tests;
