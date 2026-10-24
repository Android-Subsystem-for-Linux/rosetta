//! 窄整数与高字节寄存器的真实执行、访存提交和完整现场。
mod arithmetic;
mod extension;
mod memory;
mod model;
mod notification;
mod recovery;
mod registers;

use super::*;
use model::{Alu, Lane};

const PC: u64 = 0x1000;
const STATUS: u64 = 0x8d5;

fn initial() -> Frame {
    let mut state = frame(Isa::X64);
    state.pc = PC;
    state.flags = 0xed7;
    state.fpcr = 0x0040_0000;
    state.fpsr = 0x0800_0001;
    state
}

fn artifact(bytes: &[u8]) -> Artifact {
    let artifact = Compiler::compile(Source::new(Isa::X64, PC, bytes).unwrap(), target())
        .unwrap_or_else(|error| panic!("bytes={bytes:02x?}: {error}"));
    capture(&artifact);
    artifact
}

fn after(before: &Frame, bytes: &[u8]) -> Frame {
    let mut expected = before.clone();
    expected.pc = PC + bytes.len() as u64;
    expected.exit = ExitKind::Fallthrough.encode(0);
    expected
}

fn assert_frame(actual: &Frame, expected: &Frame, undefined_flags: u64) {
    let mut expected = expected.clone();
    expected.flags = (expected.flags & !undefined_flags) | (actual.flags & undefined_flags);
    assert_eq!(actual, &expected);
}
