//! SWP 与八种 LSE 标量运算；保留原始 A/R 和 ZR，不展开成 load/store。
use super::{base, register};
use crate::{ir::*, target::A64Features};

pub(super) fn decode(word: u32, pc: u64, features: A64Features) -> Option<Operation> {
    if word & 0x3f20_0c00 != 0x3820_0000 {
        return None;
    }
    let kind = match (word >> 12) & 15 {
        0 => Rmw::Add,
        1 => Rmw::Clear,
        2 => Rmw::Xor,
        3 => Rmw::Set,
        4 => Rmw::SignedMax,
        5 => Rmw::SignedMin,
        6 => Rmw::UnsignedMax,
        7 => Rmw::UnsignedMin,
        8 => Rmw::Swap,
        _ => return None,
    };
    Some(if features.lse() {
        Operation::AtomicRmw {
            kind,
            source: register(word >> 16),
            destination: register(word),
            base: base(word >> 5),
            width: match word >> 30 {
                0 => Width::Byte,
                1 => Width::Half,
                2 => Width::Word,
                _ => Width::Double,
            },
            acquire: word & (1 << 23) != 0,
            release: word & (1 << 22) != 0,
        }
    } else {
        Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        }
    })
}
