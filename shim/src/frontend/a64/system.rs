//! 显式实现的 EL0 系统操作；不放行任意 SYS/MRS/MSR。

mod barrier;
mod cache;

use super::register;
use crate::{ir::*, target::A64Features};

pub(super) fn decode(word: u32, pc: u64, features: A64Features) -> Option<Operation> {
    if let Some(operation) = cache::decode(word, pc).or_else(|| barrier::decode(word)) {
        return Some(operation);
    }
    let (registers, reads, writes) = match word & !31 {
        0xd53b_42a0 => ([Some(register(word)), None, None, None], 0, 1),
        0xd51b_42a0 => ([Some(register(word)), None, None, None], 1, 0),
        _ if word & !0xf00 == 0xd503_405f => ([None; 4], 0, 0),
        _ => return None,
    };
    if !features.dit() {
        return Some(Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        });
    }
    // MSR immediate 的 CRm 为完整 imm4，架构仅使用 bit0；其余位不是
    // 非法编码。原样保留，并复用后端对 MRS/MSR Rt 的保留寄存器重命名。
    Some(Operation::A64 {
        word,
        registers,
        reads,
        writes,
    })
}
