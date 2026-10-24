//! 字编码由 NDK clang 的 A64 汇编器生成；覆盖多结构、单 lane、LDnR 与三种寻址。

use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::{MemoryDirection, Operation, Register, Value},
    source::{Isa, Source},
    target::{A64Features, Target},
};

fn decode(word: u32) -> Result<Operation, DecodeError> {
    frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, false))
        .map(|instruction| instruction.operation)
}

#[test]
fn structure_transfers_keep_registers_and_post_index_amounts() {
    use MemoryDirection::{Load, Store};
    use Register::{Gpr as X, Sp};
    let immediate = |bytes| Some(Value::Immediate(bytes));
    let register = |index| Some(Value::Register(X(index)));
    for (word, direction, base, advance, first, count) in [
        (0x4c40_7020u32, Load, X(1), None, 0, 1), // ld1 {v0.16b}, [x1]
        (0x4cdf_a020, Load, X(1), immediate(32), 0, 2), // ld1 {v0.16b, v1.16b}, [x1], #32
        (0x4cc3_2ffe, Load, Sp, register(3), 30, 4), // ld1 {v30.2d-v1.2d}, [sp], x3
        (0x4c00_6842, Store, X(2), None, 2, 3),   // st1 {v2.4s-v4.4s}, [x2]
        (0x4cdf_84a4, Load, X(5), immediate(32), 4, 2), // ld2 {v4.8h, v5.8h}, [x5], #32
        (0x0c9f_0120, Store, X(9), immediate(32), 0, 4), // st4 {v0.8b-v3.8b}, [x9], #32
        (0x0cdf_7c00, Load, X(0), immediate(8), 0, 1), // ld1 {v0.1d}, [x0], #8
        (0x4d40_1c67, Load, X(3), None, 7, 1),    // ld1 {v7.b}[15], [x3]
        (0x4d9f_8467, Store, X(3), immediate(8), 7, 1), // st1 {v7.d}[1], [x3], #8
        (0x4dc6_a081, Load, X(4), register(6), 1, 3), // ld3 {v1.s-v3.s}[2], [x4], x6
        (0x4d40_c840, Load, X(2), None, 0, 1),    // ld1r {v0.4s}, [x2]
        (0x4dff_ec40, Load, X(2), immediate(32), 0, 4), // ld4r {v0.2d-v3.2d}, [x2], #32
        (0x0dd1_c200, Load, X(16), register(17), 0, 1), // ld1r {v0.8b}, [x16], x17
    ] {
        assert_eq!(
            decode(word).unwrap(),
            Operation::SimdStructure {
                word,
                direction,
                base,
                advance,
                first,
                count,
            },
            "{word:08x}"
        );
    }
}

#[test]
fn reserved_structure_encodings_are_undefined() {
    for word in [
        0x4c41_7020u32, // 多结构无偏移形式 Rm≠0
        0x4c40_5020,    // opcode 0101 不分配
        0x0c40_8c00,    // ld2 {v0.1d, v1.1d}：.1D 只允许 LD1/ST1
        0x4d00_c840,    // st1r 不存在
        0x4d40_8c67,    // 单 lane .D 要求 size=01
    ] {
        assert!(
            matches!(decode(word), Err(DecodeError::Invalid { .. })),
            "{word:08x}"
        );
    }
}

#[test]
fn structure_transfer_maps_the_base_and_keeps_one_native_access() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    for (word, expected) in [
        // ld1 {v0.16b}, [x1] → add x16, x27, x1; ld1 {v0.16b}, [x16]
        (0x4c40_7020u32, 0x4c40_7200u32),
        // ld1 {v30.2d..}, [sp], x3 → 原生 SP 写回
        (0x4cc3_2ffe, 0x4cc3_2ffe),
        // ld1r {v0.8b}, [x16], x17 → 保留寄存器从 Frame 装入；x17 作 Rm、x16 作映射地址
        (0x0dd1_c200, 0x0dd1_c200),
    ] {
        let bytes = word.to_le_bytes();
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.as_slice()).unwrap(),
            target,
        )
        .unwrap();
        let words: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(
            words
                .iter()
                .filter(|&&w| w & 0xbe00_0000 == 0x0c00_0000)
                .count(),
            1,
            "{word:08x}: {words:08x?}"
        );
        assert!(words.contains(&expected), "{word:08x}: {words:08x?}");
    }
}
