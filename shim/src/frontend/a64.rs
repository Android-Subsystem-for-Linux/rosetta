//! A64 轻路径：仅把需要虚拟化的效果展开，其他指令保留原编码。
#![forbid(unsafe_code)]

mod memory;
mod pair;
mod simd;
mod system;

use super::DecodeError;
use crate::{ir::*, source::Isa, target::A64Features};
use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Opcode, Operand};

fn register(bits: u32) -> Register {
    if bits & 31 == 31 {
        Register::Zero
    } else {
        Register::Gpr((bits & 31) as u8)
    }
}
fn base(bits: u32) -> Register {
    if bits & 31 == 31 {
        Register::Sp
    } else {
        register(bits)
    }
}
fn target(pc: u64, immediate: u32, bits: u32, shift: u32) -> u64 {
    pc.wrapping_add_signed(((i64::from(immediate) << (64 - bits)) >> (64 - bits)) << shift)
}

fn offset(base: Value, displacement: i64) -> Address {
    Address {
        base,
        index: None,
        displacement,
        address32: false,
        segment: None,
    }
}

fn immediate_address(base: Register, offset_bytes: i16, mode: Option<IndexMode>) -> MemoryAddress {
    if let Some(mode) = mode {
        MemoryAddress::Indexed {
            base,
            offset: offset_bytes,
            mode,
        }
    } else {
        MemoryAddress::Offset(offset(Value::Register(base), i64::from(offset_bytes)))
    }
}

fn address_index(word: u32, scale: u8) -> Option<AddressIndex> {
    let extend = match (word >> 13) & 7 {
        2 => Extend::Uxtw,
        3 => Extend::Lsl,
        6 => Extend::Sxtw,
        7 => Extend::Sxtx,
        _ => return None,
    };
    Some(AddressIndex {
        register: register(word >> 16),
        extend,
        shift: if word & (1 << 12) != 0 { scale } else { 0 },
    })
}

pub fn decode(bytes: &[u8], pc: u64, features: A64Features) -> Result<Instruction, DecodeError> {
    let encoded: [u8; 4] = bytes
        .get(..4)
        .ok_or(DecodeError::Truncated { isa: Isa::A64, pc })?
        .try_into()
        .expect("four bytes");
    let word = u32::from_le_bytes(encoded);
    let unsupported = || DecodeError::Unsupported {
        isa: Isa::A64,
        pc,
        detail: format!("编码 {word:08x}"),
    };
    let rt = register(word);
    let rn = register(word >> 5);
    let operation = if word & 0x7c00_0000 == 0x1400_0000 {
        Operation::Exit {
            kind: if word >> 31 == 0 {
                ExitKind::Jump
            } else {
                ExitKind::Call
            },
            target: Value::Immediate(target(pc, word & 0x3ff_ffff, 26, 2)),
            condition: None,
        }
    } else if word & 0xff00_0010 == 0x5400_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
            condition: Some(Condition::A64((word & 15) as u8)),
        }
    } else if word & 0x7e00_0000 == 0x3400_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x7ffff, 19, 2)),
            condition: Some(Condition::Zero {
                register: rt,
                wide: word >> 31 != 0,
                nonzero: word & (1 << 24) != 0,
            }),
        }
    } else if word & 0x7e00_0000 == 0x3600_0000 {
        Operation::Exit {
            kind: ExitKind::Jump,
            target: Value::Immediate(target(pc, (word >> 5) & 0x3fff, 14, 2)),
            condition: Some(Condition::Bit {
                register: rt,
                bit: (((word >> 19) & 31) | ((word >> 26) & 32)) as u8,
                nonzero: word & (1 << 24) != 0,
            }),
        }
    } else if matches!(word & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000) {
        Operation::Exit {
            kind: if word & 0x0040_0000 != 0 {
                ExitKind::Return
            } else if word & 0x0020_0000 != 0 {
                ExitKind::Call
            } else {
                ExitKind::Jump
            },
            target: Value::Register(rn),
            condition: None,
        }
    } else if word & 0xffe0_001f == 0xd400_0001 {
        Operation::Exit {
            kind: ExitKind::Syscall,
            target: Value::Immediate(pc + 4),
            condition: None,
        }
    } else if word == 0xd503_3fdf {
        Operation::Exit {
            kind: ExitKind::InstructionSync,
            target: Value::Immediate(pc + 4),
            condition: None,
        }
    } else if let Some(operation) = system::decode(word, pc, features) {
        operation
    } else if matches!(word & !31, 0xd53b_d040 | 0xd53b_d060) {
        Operation::TlsRead {
            destination: rt,
            slot: if word & 0x20 == 0 {
                Tls::Tpidr
            } else {
                Tls::TpidrReadOnly
            },
        }
    } else if word & !31 == 0xd51b_d040 {
        Operation::TlsWrite {
            source: rt,
            slot: Tls::Tpidr,
        }
    } else if word & 0x1f00_0000 == 0x1000_0000 {
        let immediate = (((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3);
        let value = if word >> 31 != 0 {
            target(pc & !4095, immediate, 21, 12)
        } else {
            target(pc, immediate, 21, 0)
        };
        Operation::Move {
            destination: rt,
            source: Value::Immediate(value),
            width: Width::Double,
        }
    } else if word & 0x1f80_0000 == 0x1100_0000 {
        let set_flags = word & (1 << 29) != 0;
        Operation::Binary {
            kind: if word & (1 << 30) == 0 {
                Binary::Add
            } else {
                Binary::Sub
            },
            destination: Some(if set_flags { rt } else { base(word) }),
            left: Value::Register(base(word >> 5)),
            right: Value::Immediate(
                u64::from((word >> 10) & 4095) << if word & (1 << 22) != 0 { 12 } else { 0 },
            ),
            width: if word >> 31 == 0 {
                Width::Word
            } else {
                Width::Double
            },
            flags: if set_flags {
                Flags::A64
            } else {
                Flags::Preserve
            },
        }
    } else if let Some(operation) = memory::decode(word, pc)? {
        operation
    } else if let Some(operation) = pair::decode(word, pc)? {
        operation
    } else if let Some(operation) = simd::decode(word, pc)? {
        operation
    } else {
        let instruction = InstDecoder::default()
            .decode(&mut U8Reader::new(&encoded))
            .map_err(|_| DecodeError::Invalid { isa: Isa::A64, pc })?;
        if matches!(instruction.opcode, Opcode::Invalid | Opcode::UDF) {
            return Err(DecodeError::Invalid { isa: Isa::A64, pc });
        }
        let group = (word >> 25) & 15;
        // 仅数据处理组可直通。分支/系统/访存即使解码成功也必须显式实现。
        if !matches!(group, 8 | 9 | 5 | 13 | 7 | 15) {
            if word == 0xd503_201f {
                return Ok(Instruction {
                    pc,
                    length: 4,
                    operation: Operation::Nop,
                });
            }
            return Err(unsupported());
        }
        // 这些指令依赖宿主认证密钥或 tag 状态，不能借用 Android 的状态。
        if matches!(
            instruction.opcode,
            Opcode::PACIA
                | Opcode::PACIB
                | Opcode::PACDA
                | Opcode::PACDB
                | Opcode::AUTIA
                | Opcode::AUTIB
                | Opcode::AUTDA
                | Opcode::AUTDB
                | Opcode::PACIZA
                | Opcode::PACIZB
                | Opcode::PACDZA
                | Opcode::PACDZB
                | Opcode::AUTIZA
                | Opcode::AUTIZB
                | Opcode::AUTDZA
                | Opcode::AUTDZB
                | Opcode::XPACI
                | Opcode::XPACD
                | Opcode::PACGA
                | Opcode::IRG
                | Opcode::GMI
        ) {
            return Err(unsupported());
        }
        let mut registers = [None; 4];
        let mut reads = 0u8;
        let mut writes = 0u8;
        for (index, operand) in instruction.operands.into_iter().enumerate() {
            let (number, register) = match operand {
                Operand::Register(_, n) | Operand::RegShift(_, _, _, n) => (
                    n,
                    if n == 31 {
                        Register::Zero
                    } else {
                        Register::Gpr(n as u8)
                    },
                ),
                Operand::RegisterOrSP(_, n) => (
                    n,
                    if n == 31 {
                        Register::Sp
                    } else {
                        Register::Gpr(n as u8)
                    },
                ),
                Operand::SIMDRegister(..)
                | Operand::SIMDRegisterElements(..)
                | Operand::SIMDRegisterElementsLane(..)
                | Operand::SIMDRegisterElementsMultipleLane(..)
                | Operand::SIMDRegisterGroup(..)
                | Operand::SIMDRegisterGroupLane(..)
                | Operand::Immediate(..)
                | Operand::ImmediateDouble(..)
                | Operand::ImmShift(..)
                | Operand::ImmShiftMSL(..)
                | Operand::Imm64(..)
                | Operand::Imm16(..)
                | Operand::Nothing
                | Operand::ConditionCode(..) => continue,
                _ => return Err(unsupported()),
            };
            let readonly = matches!(
                instruction.opcode,
                Opcode::CCMP | Opcode::CCMN | Opcode::RMIF | Opcode::SETF8 | Opcode::SETF16
            );
            let slot = if matches!(instruction.opcode, Opcode::CCMP | Opcode::CCMN) {
                match index {
                    0 => 1,
                    1 => 2,
                    _ => return Err(unsupported()),
                }
            } else if readonly {
                if index != 0 {
                    return Err(unsupported());
                }
                1
            } else {
                index
            };
            let shift = [0, 5, 16, 10][slot];
            if number > 31 || ((word >> shift) & 31) != u32::from(number) {
                return Err(unsupported());
            }
            registers[slot] = Some(register);
            if index == 0 && !readonly {
                writes |= 1 << slot;
                if matches!(instruction.opcode, Opcode::MOVK | Opcode::BFM) {
                    reads |= 1 << slot;
                }
            } else {
                reads |= 1 << slot;
            }
        }
        Operation::A64 {
            word,
            registers,
            reads,
            writes,
        }
    };
    Ok(Instruction {
        pc,
        length: 4,
        operation,
    })
}
