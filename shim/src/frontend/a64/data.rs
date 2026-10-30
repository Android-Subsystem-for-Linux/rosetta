//! 无访存数据处理的原编码直通；核对寄存器字段与不能借用的宿主状态。

use super::DecodeError;
use crate::{ir::*, source::Isa};
use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Opcode, Operand};

pub(super) fn decode(word: u32, pc: u64) -> Result<Operation, DecodeError> {
    let encoded = word.to_le_bytes();
    let unsupported = || DecodeError::Unsupported {
        isa: Isa::A64,
        pc,
        detail: format!("编码 {word:08x}"),
    };
    let instruction = InstDecoder::default()
        .decode(&mut U8Reader::new(&encoded))
        .map_err(|_| DecodeError::Invalid { isa: Isa::A64, pc })?;
    if matches!(instruction.opcode, Opcode::Invalid | Opcode::UDF) {
        return Err(DecodeError::Invalid { isa: Isa::A64, pc });
    }
    let group = (word >> 25) & 15;
    // 仅数据处理组可直通。分支/系统/访存即使解码成功也必须显式实现。
    if !matches!(group, 8 | 9 | 5 | 13 | 7 | 15) {
        return Err(unsupported());
    }
    // 未承诺 PAuth/MTE 时必须交付 guest 的未定义指令异常，不能终止执行端。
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
        return Ok(Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        });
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
    Ok(Operation::A64 {
        word,
        registers,
        reads,
        writes,
    })
}
