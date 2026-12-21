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

#[test]
fn short_prefix_len_matches_actual_entry_segments_for_a64_and_x64() {
    let features = A64Features::new(false, false);

    // 1. A64 3 条指令短块（12 B）后紧跟下一函数字节。
    let a64_12: Vec<u8> = [0xd503_201fu32, 0x9100_0400, 0xd65f_03c0, 0xa9bf_7bfd]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert_eq!(
        Block::short_prefix_len(Isa::A64, 0x1000, &a64_12, 4096, features, 3),
        Some(12)
    );
    let Scan::Complete(scanned) = Block::scan(
        0x1000,
        Source::new(Isa::A64, 0x1000, a64_12).unwrap(),
        features,
    )
    .unwrap() else {
        panic!("expected complete A64 block");
    };
    assert_eq!(scanned.source().segments()[0].bytes().len(), 12);

    // 2. A64 入口单条向后跳转（4 B）指向同页前部循环体，入口段后半仅 4 B。
    let mut a64_back: Vec<u8> = [0xd503_201fu32, 0x9100_0400, 0xd65f_03c0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    // 0x100c: B -12 (0x1000), 后接无关指令。
    a64_back.extend_from_slice(&0x17ff_fffdu32.to_le_bytes());
    a64_back.extend_from_slice(&0xd503_201fu32.to_le_bytes());
    a64_back.extend_from_slice(&0xd503_201fu32.to_le_bytes());
    a64_back.extend_from_slice(&0xd503_201fu32.to_le_bytes());
    assert_eq!(
        Block::short_prefix_len(Isa::A64, 0x100c, &a64_back[12..28], 4084, features, 3),
        Some(4)
    );

    // 3. A64 内部条件分支跨过 ret 命中第二个 ret：连续入口段长 12 B（非 8 B）。
    let a64_cbz_ret_ret: Vec<u8> = [0xb400_0040u32, 0xd65f_03c0, 0xd65f_03c0, 0xa9bf_7bfd]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert_eq!(
        Block::short_prefix_len(Isa::A64, 0x1000, &a64_cbz_ret_ret, 4096, features, 3),
        Some(12)
    );

    // 4. A64 仅 2 条直线指令（< min_instructions）与 >= 16 B 常规块均返回 None。
    let a64_two: Vec<u8> = [0x9100_0400u32, 0xd65f_03c0, 0xd503_201f, 0xd503_201f]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert_eq!(
        Block::short_prefix_len(Isa::A64, 0x1000, &a64_two, 4096, features, 3),
        None
    );
    let a64_full: Vec<u8> = [0xd503_201fu32; 4]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert_eq!(
        Block::short_prefix_len(Isa::A64, 0x1000, &a64_full, 4096, features, 3),
        None
    );

    // 5. x64 3 B 短块（nop; nop; ret）与 8 B 短函数，后接任意下一函数字节。
    let x64_3 = [
        0x90u8, 0x90, 0xc3, 0x55, 0x48, 0x89, 0xe5, 0x31, 0xc0, 0x5d, 0xc3, 0x90, 0x90, 0x90, 0x90,
        0x90,
    ];
    assert_eq!(
        Block::short_prefix_len(Isa::X64, 0x2000, &x64_3, 4096, features, 3),
        Some(3)
    );
    let x64_8 = [
        0x55u8, 0x48, 0x89, 0xe5, 0x8b, 0x07, 0x5d, 0xc3, 0x55, 0x48, 0x89, 0xe5, 0x31, 0xc0, 0x5d,
        0xc3,
    ];
    assert_eq!(
        Block::short_prefix_len(Isa::X64, 0x2000, &x64_8, 4096, features, 3),
        Some(8)
    );
    let Scan::Complete(x64_scanned) = Block::scan(
        0x2000,
        Source::new(Isa::X64, 0x2000, x64_8).unwrap(),
        features,
    )
    .unwrap() else {
        panic!("expected complete x64 block");
    };
    assert_eq!(x64_scanned.source().segments()[0].bytes().len(), 8);

    // 6. x64 短跳跨过 1 B 填充（eb 01 cc 90 90 c3）：入口段长 2 B，且后续仍有指令。
    let x64_gap = [
        0xebu8, 0x01, 0xcc, 0x90, 0x90, 0xc3, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
        0x90,
    ];
    assert_eq!(
        Block::short_prefix_len(Isa::X64, 0x2000, &x64_gap, 4096, features, 3),
        Some(2)
    );

    // 7. x64 仅 2 条指令（xor eax, eax; ret）与跨 16 B 缓冲边界截断的常规长块均返回 None。
    let x64_two = [0x31u8, 0xc0, 0xc3, 0x90, 0x90, 0x90, 0x90, 0x90];
    assert_eq!(
        Block::short_prefix_len(Isa::X64, 0x2000, &x64_two, 4096, features, 3),
        None
    );
    let mut x64_truncated = [0x90u8; 16];
    // 字节 14..16 是 5 B 指令 `mov eax, imm32` 的截断头部。
    x64_truncated[14] = 0xb8;
    x64_truncated[15] = 0x11;
    assert_eq!(
        Block::short_prefix_len(Isa::X64, 0x2000, &x64_truncated, 4096, features, 3),
        None
    );
}
