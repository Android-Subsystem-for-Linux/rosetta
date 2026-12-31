use super::*;
use crate::ir::{ExitKind, Operation, Value};

#[test]
fn original_guest_exception_boundaries_are_not_engine_failures() {
    for kind in [
        ExitKind::Syscall,
        ExitKind::UndefinedInstruction,
        ExitKind::StackAlignment,
    ] {
        let instruction = Instruction {
            pc: 0x1004,
            length: 4,
            x64_isa: crate::ir::X64Isa::Base,
            operation: Operation::Exit {
                kind,
                target: Value::Immediate(0x1004),
                condition: None,
            },
        };
        let mut scanner = Scanner::new(
            0x1000,
            Source::new(Isa::A64, 0x1000, 0xd503_201fu32.to_le_bytes().as_slice()).unwrap(),
            A64Features::new(false, false),
            MAX_SOURCE_BYTES,
            false,
            Vec::new(),
        );
        scanner.pending.clear();
        scanner.edges(&instruction, true);
        assert!(scanner.pending.is_empty(), "{kind:?}");
    }
}
