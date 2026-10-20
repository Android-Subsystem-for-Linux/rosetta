//! x64 原生编码直接译到共享操作，不生成供 A64 前端再次译码的中间机器码。
#![forbid(unsafe_code)]

use super::DecodeError;
use crate::{ir::*, source::Isa};
use yaxpeax_arch::{Decoder, LengthedInstruction, U8Reader};
use yaxpeax_x86::long_mode::{
    ConditionCode, InstDecoder, Opcode, Operand, RegSpec, Segment, register_class,
};

fn register(reg: RegSpec) -> Option<Register> {
    let class = reg.class();
    if ![
        register_class::Q,
        register_class::D,
        register_class::W,
        register_class::B,
        register_class::RB,
    ]
    .contains(&class)
        || (class == register_class::B && reg.num() >= 4)
    {
        return None;
    }
    Some(Register::Gpr(reg.num()))
}

fn value(operand: Operand) -> Option<Value> {
    Some(match operand {
        Operand::Register { reg } => Value::Register(register(reg)?),
        Operand::ImmediateI8 { imm } => Value::Immediate(imm as u64),
        Operand::ImmediateU8 { imm } => Value::Immediate(u64::from(imm)),
        Operand::ImmediateI16 { imm } => Value::Immediate(imm as u64),
        Operand::ImmediateU16 { imm } => Value::Immediate(u64::from(imm)),
        Operand::ImmediateI32 { imm } => Value::Immediate(imm as u64),
        Operand::ImmediateU32 { imm } => Value::Immediate(u64::from(imm)),
        Operand::ImmediateI64 { imm } => Value::Immediate(imm as u64),
        Operand::ImmediateU64 { imm } => Value::Immediate(imm),
        _ => return None,
    })
}

fn width(size: u8) -> Option<Width> {
    match size {
        1 => Some(Width::Byte),
        2 => Some(Width::Half),
        4 => Some(Width::Word),
        8 => Some(Width::Double),
        _ => None,
    }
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
    let unsupported = || DecodeError::Unsupported {
        isa: Isa::X64,
        pc,
        detail: format!("{:?}", instruction.opcode()),
    };
    if instruction.prefixes.lock() || instruction.prefixes.rep_any() {
        return Err(unsupported());
    }
    let length = instruction.len().to_const() as u8;
    let next_pc = pc.wrapping_add(u64::from(length));
    let destination = || match instruction.operand(0) {
        Operand::Register { reg } => register(reg).ok_or_else(unsupported),
        _ => Err(unsupported()),
    };
    let operand_width = |index| {
        let size = if let Operand::Register { reg } = instruction.operand(index) {
            Some(reg.width())
        } else {
            instruction.mem_size().and_then(|size| size.bytes_size())
        };
        size.and_then(width).ok_or_else(unsupported)
    };
    let address = |index, segment: bool| -> Result<Address, DecodeError> {
        let (base, index, displacement) = match instruction.operand(index) {
            Operand::AbsoluteU32 { addr } => (None, None, i64::from(addr)),
            Operand::AbsoluteU64 { addr } => (None, None, addr as i64),
            Operand::MemDeref { base } => (Some(base), None, 0),
            Operand::Disp { base, disp } => (Some(base), None, i64::from(disp)),
            Operand::MemIndexScale { index, scale } => (None, Some((index, scale)), 0),
            Operand::MemIndexScaleDisp { index, scale, disp } => {
                (None, Some((index, scale)), i64::from(disp))
            }
            Operand::MemBaseIndexScale { base, index, scale } => {
                (Some(base), Some((index, scale)), 0)
            }
            Operand::MemBaseIndexScaleDisp {
                base,
                index,
                scale,
                disp,
            } => (Some(base), Some((index, scale)), i64::from(disp)),
            _ => return Err(unsupported()),
        };
        let base = match base {
            Some(reg) if reg == RegSpec::rip() || reg == RegSpec::eip() => {
                Value::Immediate(next_pc)
            }
            Some(reg) => Value::Register(register(reg).ok_or_else(unsupported)?),
            None => Value::Immediate(0),
        };
        let index = index
            .map(|(reg, scale)| {
                Ok(AddressIndex {
                    register: register(reg).ok_or_else(unsupported)?,
                    extend: Extend::Lsl,
                    shift: scale.trailing_zeros() as u8,
                })
            })
            .transpose()?;
        Ok(Address {
            base,
            index,
            displacement,
            address32: instruction.prefixes.address_size(),
            segment: if !segment {
                None
            } else {
                match instruction.prefixes.segment() {
                    Segment::FS => Some(Tls::Fs),
                    Segment::GS => Some(Tls::Gs),
                    _ => None,
                }
            },
        })
    };
    let operation = match instruction.opcode() {
        Opcode::NOP => Operation::Nop,
        Opcode::MOV => {
            if instruction.operand(0).is_memory() {
                Operation::Store {
                    source: value(instruction.operand(1)).ok_or_else(unsupported)?,
                    address: MemoryAddress::Offset(address(0, true)?),
                    width: operand_width(0)?,
                    ordering: Ordering::X64Tso,
                }
            } else if instruction.operand(1).is_memory() {
                Operation::Load {
                    destination: destination()?,
                    address: MemoryAddress::Offset(address(1, true)?),
                    width: operand_width(0)?,
                    extension: LoadExtension::Zero,
                    ordering: Ordering::X64Tso,
                }
            } else {
                Operation::Move {
                    destination: destination()?,
                    source: value(instruction.operand(1)).ok_or_else(unsupported)?,
                    width: operand_width(0)?,
                }
            }
        }
        Opcode::LEA => Operation::Address {
            destination: destination()?,
            address: address(1, false)?,
            width: operand_width(0)?,
        },
        Opcode::ADD
        | Opcode::SUB
        | Opcode::AND
        | Opcode::OR
        | Opcode::XOR
        | Opcode::CMP
        | Opcode::TEST => {
            let width = operand_width(0)?;
            if !matches!(width, Width::Word | Width::Double) {
                return Err(unsupported());
            }
            Operation::Binary {
                kind: match instruction.opcode() {
                    Opcode::ADD => Binary::Add,
                    Opcode::SUB | Opcode::CMP => Binary::Sub,
                    Opcode::AND | Opcode::TEST => Binary::And,
                    Opcode::OR => Binary::Or,
                    _ => Binary::Xor,
                },
                destination: if matches!(instruction.opcode(), Opcode::CMP | Opcode::TEST) {
                    None
                } else {
                    Some(destination()?)
                },
                left: value(instruction.operand(0)).ok_or_else(unsupported)?,
                right: value(instruction.operand(1)).ok_or_else(unsupported)?,
                width,
                flags: Flags::X64,
            }
        }
        Opcode::SYSCALL => Operation::Exit {
            kind: ExitKind::Syscall,
            target: Value::Immediate(next_pc),
            condition: None,
        },
        Opcode::JMP => {
            let Some(Value::Immediate(offset)) = value(instruction.operand(0)) else {
                return Err(unsupported());
            };
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(next_pc.wrapping_add(offset)),
                condition: None,
            }
        }
        opcode if opcode.is_jcc() => {
            let Some(Value::Immediate(offset)) = value(instruction.operand(0)) else {
                return Err(unsupported());
            };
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
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(next_pc.wrapping_add(offset)),
                condition: Some(Condition::X64(condition)),
            }
        }
        _ => return Err(unsupported()),
    };
    Ok(Instruction {
        pc,
        length,
        operation,
    })
}
