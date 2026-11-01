//! x64 原始编码直接译到共享操作，不生成供 A64 前端再次译码的机器码。
#![forbid(unsafe_code)]

mod avx;
mod crypto;
mod hash;
mod mmx;
mod operand;
mod operation;
mod simd;
mod stack;
mod string_compare;
mod x87;

use super::DecodeError;
use crate::{ir::*, source::Isa};
use yaxpeax_arch::{Decoder, LengthedInstruction, U8Reader};
use yaxpeax_x86::long_mode::{
    ConditionCode, InstDecoder, Instruction as Decoded, Opcode, Operand as DecodedOperand,
};

struct X64 {
    instruction: Decoded,
    pc: u64,
    length: u8,
    int3: bool,
    /// `F3 90`：自旋等待提示，映射为 A64 的 YIELD。
    pause: bool,
    vector: avx::VectorEncoding,
}

pub fn decode(bytes: &[u8], pc: u64) -> Result<Instruction, DecodeError> {
    decode_with_extra_length(&bytes[..bytes.len().min(15)], pc, 0)
}

fn decode_with_extra_length(bytes: &[u8], pc: u64, extra: u8) -> Result<Instruction, DecodeError> {
    let instruction = match InstDecoder::default().decode(&mut U8Reader::new(bytes)) {
        Ok(instruction) => instruction,
        Err(error) => {
            if error == yaxpeax_x86::long_mode::DecodeError::TooLong
                && extra == 0
                && let Some(index) = redundant_prefix(bytes)
            {
                // yaxpeax 2.2 在慢速循环中先检查已读取字节数，再解释第 15 个
                // 字节，因而拒绝 14 个前缀加一字节操作码的合法指令。只删除
                // 一个相同前缀；原长度和 RIP 基准仍由 extra 补回。
                let mut normalized = bytes.to_vec();
                normalized.remove(index);
                return decode_with_extra_length(&normalized, pc, 1);
            }
            return Err(
                if error == yaxpeax_x86::long_mode::DecodeError::ExhaustedInput
                    && bytes.len() + usize::from(extra) < 15
                {
                    DecodeError::Truncated { isa: Isa::X64, pc }
                } else {
                    DecodeError::Invalid { isa: Isa::X64, pc }
                },
            );
        }
    };
    let length = instruction.len().to_const() as u8 + extra;
    if length > 15 {
        return Err(DecodeError::Invalid { isa: Isa::X64, pc });
    }
    let vector = avx::VectorEncoding::new(&instruction);
    let decoder = X64 {
        instruction,
        pc,
        length,
        int3: is_int3(bytes),
        pause: is_pause(bytes),
        vector,
    };
    decoder.validate_prefixes()?;
    let operation = decoder.operation()?;
    Ok(Instruction {
        pc,
        length: decoder.length(),
        operation: decoder.vector_operation(operation),
    })
}

/// 第一个非前缀字节是 `0x90` 且前缀里有 `F3`：`F3 90` 即 PAUSE。
fn is_pause(bytes: &[u8]) -> bool {
    let index = bytes
        .iter()
        .position(|byte| {
            !matches!(
                byte,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3 | 0x40
                    ..=0x4f
            )
        })
        .unwrap_or(bytes.len());
    bytes.get(index) == Some(&0x90) && bytes[..index].contains(&0xf3)
}

fn is_int3(bytes: &[u8]) -> bool {
    let index = bytes
        .iter()
        .position(|byte| {
            !matches!(
                byte,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x66 | 0x67 | 0xf0 | 0xf2 | 0xf3 | 0x40
                    ..=0x4f
            )
        })
        .unwrap_or(bytes.len());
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
                | Opcode::HADDPS
        );
        let branch_prefix =
            matches!(self.instruction.opcode(), Opcode::JMP | Opcode::CALL) && prefixes.rep_any();
        let endbr_prefix = self.instruction.opcode() == Opcode::ENDBR64;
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

fn redundant_prefix(bytes: &[u8]) -> Option<usize> {
    fn prefix(byte: u8) -> bool {
        matches!(byte, 0x26 | 0x2e | 0x36 | 0x3e | 0x40..=0x4f | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3)
    }

    let count = bytes
        .iter()
        .take(16)
        .take_while(|byte| prefix(**byte))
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
        self.pc.wrapping_add(u64::from(self.length()))
    }

    fn unsupported(&self) -> DecodeError {
        DecodeError::Unsupported {
            isa: Isa::X64,
            pc: self.pc,
            detail: format!("{:?}", self.instruction),
        }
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
        match self
            .instruction
            .opcode()
            .condition()
            .expect("x64 condition")
        {
            ConditionCode::O => 0,
            ConditionCode::NO => 1,
            ConditionCode::B => 2,
            ConditionCode::AE => 3,
            ConditionCode::Z => 4,
            ConditionCode::NZ => 5,
            ConditionCode::BE => 6,
            ConditionCode::A => 7,
            ConditionCode::S => 8,
            ConditionCode::NS => 9,
            ConditionCode::P => 10,
            ConditionCode::NP => 11,
            ConditionCode::L => 12,
            ConditionCode::GE => 13,
            ConditionCode::LE => 14,
            ConditionCode::G => 15,
        }
    }

    fn mov(&self) -> Result<Operation, DecodeError> {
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

    fn jump(&self, condition: Option<Condition>) -> Result<Operation, DecodeError> {
        match self.operand(0)? {
            Operand::Value(Value::Immediate(offset)) => Ok(Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(self.next_pc().wrapping_add(offset)),
                condition,
            }),
            target
                if condition.is_none()
                    && !self.instruction.prefixes.operand_size()
                    && self.width(0)? == Width::Double =>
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
        // yaxpeax 2.2 的 Gdq_Ed 固定给 Q/D；63/r 的实际宽度仍由前缀决定。
        if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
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
        // 66 的 near 分支在 Intel/AMD 上不同；没有 guest 厂商契约时不猜测。
        if self.instruction.prefixes.operand_size() {
            return Err(self.unsupported());
        }
        let target = if self.instruction.operand(0).is_memory() {
            Operand::Memory(self.address(0, true)?)
        } else {
            Operand::Value(match self.value(0)? {
                Value::Immediate(offset) => Value::Immediate(self.next_pc().wrapping_add(offset)),
                register if self.width(0)? == Width::Double => register,
                _ => return Err(self.unsupported()),
            })
        };
        Ok(Operation::X64Call { target })
    }

    fn ret(&self) -> Result<Operation, DecodeError> {
        if self.instruction.prefixes.operand_size()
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
mod tests {
    use super::redundant_prefix;

    #[test]
    fn only_an_actual_duplicate_can_be_removed() {
        let mut duplicate = [0x66; 15];
        duplicate[14] = 0x50;
        assert_eq!(redundant_prefix(&duplicate), Some(0));
        let unique = [
            0x26, 0x2e, 0x36, 0x3e, 0x64, 0x65, 0x66, 0x67, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45,
            0x50,
        ];
        assert_eq!(redundant_prefix(&unique), None);
        assert_eq!(redundant_prefix(&[0x66; 16]), None);
    }
}
