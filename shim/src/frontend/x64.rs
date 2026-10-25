//! x64 原始编码直接译到共享操作，不生成供 A64 前端再次译码的机器码。
#![forbid(unsafe_code)]

mod operand;
mod stack;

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
}

pub fn decode(bytes: &[u8], pc: u64) -> Result<Instruction, DecodeError> {
    decode_with_extra_length(bytes, pc, 0)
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
                if error == yaxpeax_x86::long_mode::DecodeError::ExhaustedInput {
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
    let decoder = X64 {
        instruction,
        pc,
        length,
    };
    let prefixes = &decoder.instruction.prefixes;
    let mandatory_count_prefix = matches!(
        decoder.instruction.opcode(),
        Opcode::POPCNT | Opcode::LZCNT | Opcode::TZCNT
    );
    let string_prefix = (matches!(
        decoder.instruction.opcode(),
        Opcode::MOVS | Opcode::STOS | Opcode::LODS
    ) && prefixes.rep())
        || (matches!(decoder.instruction.opcode(), Opcode::CMPS | Opcode::SCAS)
            && prefixes.rep_any());
    let atomic_prefix = matches!(
        decoder.instruction.opcode(),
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
        && decoder.instruction.operand(0).is_memory();
    if prefixes.lock() && !atomic_prefix
        || prefixes.rep_any()
            && decoder.instruction.opcode() != Opcode::RETURN
            && !mandatory_count_prefix
            && !string_prefix
    {
        return Err(decoder.unsupported());
    }
    Ok(Instruction {
        pc,
        length: decoder.length(),
        operation: decoder.operation()?,
    })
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

    fn operation(&self) -> Result<Operation, DecodeError> {
        Ok(match self.instruction.opcode() {
            Opcode::NOP => Operation::Nop,
            Opcode::CLD => Operation::X64DirectionFlag { set: false },
            Opcode::STD => Operation::X64DirectionFlag { set: true },
            Opcode::MOV => self.mov()?,
            Opcode::MOVZX | Opcode::MOVSX | Opcode::MOVSXD => self.extend()?,
            Opcode::LEA => Operation::Address {
                destination: self.destination()?,
                address: self.address(1, false)?,
                width: self.width(0)?,
            },
            Opcode::POPCNT | Opcode::LZCNT | Opcode::TZCNT | Opcode::BSF | Opcode::BSR => {
                Operation::X64BitCount {
                    kind: match self.instruction.opcode() {
                        Opcode::POPCNT => BitCountKind::Popcount,
                        Opcode::LZCNT => BitCountKind::LeadingZero,
                        Opcode::TZCNT => BitCountKind::TrailingZero,
                        Opcode::BSF => BitCountKind::ScanForward,
                        _ => BitCountKind::ScanBackward,
                    },
                    destination: self.destination()?,
                    source: self.operand(1)?,
                    width: if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
                        Width::Double
                    } else if self.instruction.prefixes.operand_size() {
                        Width::Half
                    } else {
                        Width::Word
                    },
                }
            }
            Opcode::PDEP | Opcode::PEXT => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64BitPermute {
                    kind: if self.instruction.opcode() == Opcode::PDEP {
                        BitPermuteKind::Deposit
                    } else {
                        BitPermuteKind::Extract
                    },
                    destination: self.destination()?,
                    source,
                    mask: self.operand(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::MULX => {
                let high = self.destination()?;
                let Value::Register(low) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Mulx {
                    high,
                    low,
                    source: self.operand(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::RORX | Opcode::SHLX | Opcode::SHRX | Opcode::SARX => Operation::X64ShiftX {
                kind: match self.instruction.opcode() {
                    Opcode::RORX => ShiftXKind::RotateRight,
                    Opcode::SHLX => ShiftXKind::Left,
                    Opcode::SHRX => ShiftXKind::Right,
                    _ => ShiftXKind::Arithmetic,
                },
                destination: self.destination()?,
                source: self.operand(1)?,
                count: self.value(2)?,
                width: self.width(0)?,
            },
            Opcode::ANDN | Opcode::BLSI | Opcode::BLSMSK | Opcode::BLSR => {
                let kind = match self.instruction.opcode() {
                    Opcode::ANDN => BmiKind::Andn,
                    Opcode::BLSI => BmiKind::Blsi,
                    Opcode::BLSMSK => BmiKind::BlsMask,
                    _ => BmiKind::BlsReset,
                };
                let first = if kind == BmiKind::Andn {
                    let Value::Register(register) = self.value(1)? else {
                        return Err(self.unsupported());
                    };
                    Some(register)
                } else {
                    None
                };
                Operation::X64Bmi {
                    kind,
                    destination: self.destination()?,
                    first,
                    source: if kind == BmiKind::Andn {
                        self.operand(2)?
                    } else {
                        self.operand(1)?
                    },
                    width: self.width(0)?,
                }
            }
            Opcode::BSWAP => Operation::X64Byteswap {
                destination: self.destination()?,
                width: if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
                    Width::Double
                } else {
                    Width::Word
                },
            },
            Opcode::MOVBE => Operation::X64Movbe {
                destination: self.operand(0)?,
                source: self.operand(1)?,
                width: self.width(0)?,
            },
            Opcode::BT | Opcode::BTS | Opcode::BTR | Opcode::BTC => {
                let width = if matches!(
                    self.instruction.operand(1),
                    DecodedOperand::ImmediateI8 { .. } | DecodedOperand::ImmediateU8 { .. }
                ) {
                    // yaxpeax 将 BA 立即数形式默认成 64 位；Intel 默认是 32 位。
                    if self.instruction.prefixes.rex().is_some_and(|rex| rex.w()) {
                        Width::Double
                    } else if self.instruction.prefixes.operand_size() {
                        Width::Half
                    } else {
                        Width::Word
                    }
                } else {
                    self.width(0)?
                };
                Operation::X64BitTest {
                    kind: match self.instruction.opcode() {
                        Opcode::BT => BitTestKind::Test,
                        Opcode::BTS => BitTestKind::Set,
                        Opcode::BTR => BitTestKind::Reset,
                        _ => BitTestKind::Complement,
                    },
                    destination: self.operand(0)?,
                    offset: self.value(1)?,
                    width,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::NOT | Opcode::NEG | Opcode::INC | Opcode::DEC => {
                let kind = match self.instruction.opcode() {
                    Opcode::NOT => UnaryKind::Not,
                    Opcode::NEG => UnaryKind::Neg,
                    Opcode::INC => UnaryKind::Inc,
                    _ => UnaryKind::Dec,
                };
                if self.instruction.prefixes.lock() {
                    let Operand::Memory(address) = self.operand(0)? else {
                        return Err(self.unsupported());
                    };
                    Operation::X64LockedUnary {
                        kind,
                        address,
                        width: self.width(0)?,
                    }
                } else {
                    Operation::X64Unary {
                        kind,
                        destination: self.operand(0)?,
                        width: self.width(0)?,
                    }
                }
            }
            Opcode::CBW | Opcode::CWDE | Opcode::CDQE => {
                let (from, to) = match self.instruction.opcode() {
                    Opcode::CBW => (Width::Byte, Width::Half),
                    Opcode::CWDE => (Width::Half, Width::Word),
                    _ => (Width::Word, Width::Double),
                };
                Operation::Extend {
                    destination: Register::Gpr(0),
                    source: Value::Register(Register::Gpr(0)),
                    from,
                    to,
                    signed: true,
                }
            }
            Opcode::CWD => Operation::X64SignFill { width: Width::Half },
            Opcode::CDQ => Operation::X64SignFill { width: Width::Word },
            Opcode::CQO => Operation::X64SignFill {
                width: Width::Double,
            },
            Opcode::DIV => Operation::X64Divide {
                kind: DivideKind::Unsigned,
                source: self.operand(0)?,
                width: self.width(0)?,
            },
            Opcode::IDIV => Operation::X64Divide {
                kind: DivideKind::Signed,
                source: self.operand(0)?,
                width: self.width(0)?,
            },
            Opcode::MUL => self.multiply(MultiplyKind::Unsigned)?,
            Opcode::IMUL => self.multiply(MultiplyKind::Signed)?,
            Opcode::SHL | Opcode::SHR | Opcode::SAR => Operation::X64Shift {
                kind: match self.instruction.opcode() {
                    Opcode::SHL => ShiftKind::Left,
                    Opcode::SHR => ShiftKind::Right,
                    _ => ShiftKind::Arithmetic,
                },
                destination: self.operand(0)?,
                count: self.value(1)?,
                width: self.width(0)?,
            },
            Opcode::CMPS | Opcode::SCAS => Operation::X64CompareString {
                kind: if self.instruction.opcode() == Opcode::CMPS {
                    CompareStringKind::Compare
                } else {
                    CompareStringKind::Scan
                },
                repeat: if self.instruction.prefixes.rep() {
                    Some(CompareRepeat::Equal)
                } else if self.instruction.prefixes.repnz() {
                    Some(CompareRepeat::NotEqual)
                } else {
                    None
                },
                address32: self.instruction.prefixes.address_size(),
                width: self.width(0)?,
            },
            Opcode::XADD | Opcode::CMPXCHG => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                if self.instruction.opcode() == Opcode::XADD {
                    Operation::X64Xadd {
                        destination: self.operand(0)?,
                        source,
                        width: self.width(0)?,
                        locked: self.instruction.prefixes.lock(),
                    }
                } else {
                    Operation::X64Cmpxchg {
                        destination: self.operand(0)?,
                        source,
                        width: self.width(0)?,
                        locked: self.instruction.prefixes.lock(),
                    }
                }
            }
            Opcode::CMPXCHG8B => {
                let Operand::Memory(address) = self.operand(0)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Cmpxchg8b {
                    address,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::CMPXCHG16B => {
                let Operand::Memory(address) = self.operand(0)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Cmpxchg16b {
                    address,
                    locked: self.instruction.prefixes.lock(),
                }
            }
            Opcode::XCHG => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64Xchg {
                    destination: self.operand(0)?,
                    source,
                    width: self.width(0)?,
                }
            }
            Opcode::MOVS | Opcode::STOS | Opcode::LODS => Operation::X64String {
                kind: match self.instruction.opcode() {
                    Opcode::MOVS => StringKind::Move,
                    Opcode::STOS => StringKind::Store,
                    _ => StringKind::Load,
                },
                repeat: self.instruction.prefixes.rep(),
                address32: self.instruction.prefixes.address_size(),
                width: self.width(0)?,
            },
            Opcode::SHLD | Opcode::SHRD => {
                let Value::Register(source) = self.value(1)? else {
                    return Err(self.unsupported());
                };
                Operation::X64DoubleShift {
                    kind: if self.instruction.opcode() == Opcode::SHLD {
                        DoubleShiftKind::Left
                    } else {
                        DoubleShiftKind::Right
                    },
                    destination: self.operand(0)?,
                    source,
                    count: self.value(2)?,
                    width: self.width(0)?,
                }
            }
            Opcode::ROL | Opcode::ROR | Opcode::RCL | Opcode::RCR => Operation::X64Rotate {
                kind: match self.instruction.opcode() {
                    Opcode::ROL => RotateKind::Left,
                    Opcode::ROR => RotateKind::Right,
                    Opcode::RCL => RotateKind::CarryLeft,
                    _ => RotateKind::CarryRight,
                },
                destination: self.operand(0)?,
                count: self.value(1)?,
                width: self.width(0)?,
            },
            Opcode::ADC | Opcode::SBB => self.carry_binary()?,
            Opcode::ADD
            | Opcode::SUB
            | Opcode::AND
            | Opcode::OR
            | Opcode::XOR
            | Opcode::CMP
            | Opcode::TEST => self.binary()?,
            Opcode::CALL => self.call()?,
            Opcode::RETURN => self.ret()?,
            Opcode::PUSH => self.push()?,
            Opcode::POP => self.pop()?,
            opcode if opcode.is_setcc() => Operation::X64Set {
                condition: self.condition_code(),
                destination: self.operand(0)?,
            },
            opcode if opcode.is_cmovcc() => Operation::X64Cmov {
                condition: self.condition_code(),
                destination: self.destination()?,
                source: self.operand(1)?,
                width: self.width(0)?,
            },
            Opcode::LEAVE => Operation::X64Leave {
                width: self.stack_width(),
            },
            Opcode::SYSCALL => Operation::Exit {
                kind: ExitKind::Syscall,
                target: Value::Immediate(self.next_pc()),
                condition: None,
            },
            Opcode::JMP => self.jump(None)?,
            opcode if opcode.is_jcc() => self.jump(Some(Condition::X64(self.condition_code())))?,
            _ => return Err(self.unsupported()),
        })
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
                ordering: Ordering::X64Tso,
            }
        } else if self.instruction.operand(1).is_memory() {
            Operation::Load {
                destination: self.destination()?,
                address: MemoryAddress::Offset(self.address(1, true)?),
                width: self.width(0)?,
                extension: LoadExtension::Zero,
                ordering: Ordering::X64Tso,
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
        Ok(Operation::Binary {
            kind,
            destination: if matches!(opcode, Opcode::CMP | Opcode::TEST) {
                None
            } else {
                Some(self.destination()?)
            },
            left: self.value(0)?,
            right: self.value(1)?,
            width,
            flags: Flags::X64,
        })
    }

    fn jump(&self, condition: Option<Condition>) -> Result<Operation, DecodeError> {
        let Value::Immediate(offset) = self.value(0)? else {
            return Err(self.unsupported());
        };
        Ok(Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(self.next_pc().wrapping_add(offset)),
            condition,
        })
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
                ordering: Ordering::X64Tso,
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
