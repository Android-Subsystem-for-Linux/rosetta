//! 译码失败和合法但尚未实现分别报告；不交给旧引擎或 Box64 dynarec。
#![forbid(unsafe_code)]

pub mod a64;
mod block;
pub mod x64;

pub use block::{Block, MAX_SOURCE_BYTES, Scan};

use crate::{ir::Instruction, source::Isa, target::A64Features};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("{isa:?} {pc:#x}: 指令截断")]
    Truncated { isa: Isa, pc: u64 },
    #[error("{isa:?} {pc:#x}: 非法指令")]
    Invalid { isa: Isa, pc: u64 },
    #[error("{isa:?} {pc:#x}: 尚未实现 {detail}")]
    Unsupported { isa: Isa, pc: u64, detail: String },
}

pub fn decode(
    isa: Isa,
    bytes: &[u8],
    pc: u64,
    features: A64Features,
) -> Result<Instruction, DecodeError> {
    match isa {
        Isa::A64 => a64::decode(bytes, pc, features),
        Isa::X64 => x64::decode(bytes, pc),
        Isa::X86 => x64::decode_isa(Isa::X86, bytes, pc),
    }
}
