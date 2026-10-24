//! x64 原始编码直接译到共享操作，不生成供 A64 前端再次译码的机器码。
#![forbid(unsafe_code)]

mod operand;

use super::DecodeError;
use crate::{ir::*, source::Isa};
use yaxpeax_arch::{Decoder, LengthedInstruction, U8Reader};
use yaxpeax_x86::long_mode::{ConditionCode, InstDecoder, Instruction as Decoded, Opcode, Operand};

struct X64 {
    instruction: Decoded,
    pc: u64,
}

pub fn decode(bytes: &[u8], pc: u64) -> Result<Instruction, DecodeError> {
    let instruction = InstDecoder::default()
        .decode(&mut U8Reader::new(bytes))
        .map_err(|error| {
            if error == yaxpeax_x86::long_mode::DecodeError::ExhaustedInput {
                DecodeError::Truncated { isa: Isa::X64, pc }
            } else {
                DecodeError::Invalid { isa: Isa::X64, pc }
            }
        })?;
    let decoder = X64 { instruction, pc };
    let prefixes = &decoder.instruction.prefixes;
    if prefixes.lock() || prefixes.rep_any() && decoder.instruction.opcode() != Opcode::RETURN {
        return Err(decoder.unsupported());
    }
    Ok(Instruction {
        pc,
        length: decoder.length(),
        operation: decoder.operation()?,
    })
}

impl X64 {
    fn length(&self) -> u8 {
        self.instruction.len().to_const() as u8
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
            Opcode::MOV => self.mov()?,
            Opcode::MOVZX | Opcode::MOVSX | Opcode::MOVSXD => self.extend()?,
            Opcode::LEA => Operation::Address {
                destination: self.destination()?,
                address: self.address(1, false)?,
                width: self.width(0)?,
            },
            Opcode::ADD
            | Opcode::SUB
            | Opcode::AND
            | Opcode::OR
            | Opcode::XOR
            | Opcode::CMP
            | Opcode::TEST => self.binary()?,
            Opcode::CALL => self.call()?,
            Opcode::RETURN => self.ret()?,
            Opcode::SYSCALL => Operation::Exit {
                kind: ExitKind::Syscall,
                target: Value::Immediate(self.next_pc()),
                condition: None,
            },
            Opcode::JMP => self.jump(None)?,
            opcode if opcode.is_jcc() => {
                let condition = match opcode.condition().expect("Jcc condition") {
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
                };
                self.jump(Some(Condition::X64(condition)))?
            }
            _ => return Err(self.unsupported()),
        })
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

    fn binary(&self) -> Result<Operation, DecodeError> {
        let width = self.width(0)?;
        let opcode = self.instruction.opcode();
        Ok(Operation::Binary {
            kind: match opcode {
                Opcode::ADD => Binary::Add,
                Opcode::SUB | Opcode::CMP => Binary::Sub,
                Opcode::AND | Opcode::TEST => Binary::And,
                Opcode::OR => Binary::Or,
                _ => Binary::Xor,
            },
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
            ControlTarget::Memory(self.address(0, true)?)
        } else {
            ControlTarget::Value(match self.value(0)? {
                Value::Immediate(offset) => Value::Immediate(self.next_pc().wrapping_add(offset)),
                register if self.width(0)? == Width::Double => register,
                _ => return Err(self.unsupported()),
            })
        };
        Ok(Operation::X64Call { target })
    }

    fn ret(&self) -> Result<Operation, DecodeError> {
        if self.instruction.prefixes.operand_size()
            || self.instruction.prefixes.rep() && self.instruction.operand(0) != Operand::Nothing
        {
            return Err(self.unsupported());
        }
        let pop_bytes = match self.instruction.operand(0) {
            Operand::Nothing => 0,
            Operand::ImmediateU16 { imm } => imm,
            _ => return Err(self.unsupported()),
        };
        Ok(Operation::X64Return { pop_bytes })
    }
}
