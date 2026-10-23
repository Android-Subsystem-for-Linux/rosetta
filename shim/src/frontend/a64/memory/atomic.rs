//! LSE 单寄存器 CAS 的四种宽度和原始 A/R 位；其他原子族仍独立拒绝。
use super::{base, register};
use crate::{ir::*, target::A64Features};

pub(super) fn decode(word: u32, pc: u64, features: A64Features) -> Option<Operation> {
    if word & 0x3fa0_7c00 != 0x08a0_7c00 {
        return None;
    }
    Some(if features.lse() {
        Operation::CompareSwap {
            expected: register(word >> 16),
            desired: register(word),
            base: base(word >> 5),
            width: match word >> 30 {
                0 => Width::Byte,
                1 => Width::Half,
                2 => Width::Word,
                _ => Width::Double,
            },
            acquire: word & (1 << 22) != 0,
            release: word & (1 << 15) != 0,
        }
    } else {
        Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        }
    })
}
