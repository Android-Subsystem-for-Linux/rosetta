//! 字编码由 NDK clang 的 A64 汇编器独立生成；覆盖宽度、字节位移与别名。

#[path = "a64_memory_families/simd.rs"]
mod simd;
#[path = "a64_memory_families/simd_pair.rs"]
mod simd_pair;

use shim::{
    frontend::{self, DecodeError},
    ir::*,
    source::Isa,
    target::A64Features,
};

fn decode(word: u32) -> Operation {
    let instruction = frontend::decode(
        Isa::A64,
        &word.to_le_bytes(),
        0x1000,
        A64Features::new(false, false),
    )
    .unwrap();
    assert_eq!(instruction.length, 4);
    instruction.operation
}

fn offset(base: Register, displacement: i64) -> MemoryAddress {
    MemoryAddress::Offset(Address {
        base: Value::Register(base),
        index: None,
        displacement,
        address32: false,
        segment: None,
    })
}

fn indexed(base: Register, displacement: i16, mode: IndexMode) -> MemoryAddress {
    MemoryAddress::Indexed {
        base,
        offset: displacement,
        mode,
    }
}

#[test]
fn gpr_pair_width_extension_and_byte_offsets_match_assembler() {
    use Register::{Gpr as X, Sp};
    for (word, destinations, address, width, extension) in [
        // ldp w0,w1,[x2,#-256]
        (
            0x2960_0440u32,
            [X(0), X(1)],
            offset(X(2), -256),
            Width::Word,
            LoadExtension::Zero,
        ),
        // ldp x16,x17,[x18],#504
        (
            0xa8df_c650,
            [X(16), X(17)],
            indexed(X(18), 504, IndexMode::Post),
            Width::Double,
            LoadExtension::Zero,
        ),
        // ldp x27,x28,[sp,#-512]!
        (
            0xa9e0_73fb,
            [X(27), X(28)],
            indexed(Sp, -512, IndexMode::Pre),
            Width::Double,
            LoadExtension::Zero,
        ),
        // ldpsw x16,x17,[x18,#252] -- 内存项为4字节，结果扩展到8字节。
        (
            0x695f_c650,
            [X(16), X(17)],
            offset(X(18), 252),
            Width::Word,
            LoadExtension::Sign(Width::Double),
        ),
    ] {
        assert_eq!(
            decode(word),
            Operation::LoadPair {
                destinations,
                address,
                width,
                extension
            }
        );
    }
    for (word, sources, address, width) in [
        // stp w16,w17,[x18],#-256
        (
            0x28a0_4650,
            [X(16), X(17)],
            indexed(X(18), -256, IndexMode::Post),
            Width::Word,
        ),
        // stp x16,x17,[sp,#504]
        (0xa91f_c7f0, [X(16), X(17)], offset(Sp, 504), Width::Double),
    ] {
        assert_eq!(
            decode(word),
            Operation::StorePair {
                sources,
                address,
                width
            }
        );
    }
}

#[test]
fn gpr_pair_writeback_aliases_have_deterministic_architectural_policy() {
    use Register::{Gpr as X, Sp, Zero};
    for (mode, displacement) in [(1, 0), (3, 8)] {
        for (rn, rt, rt2) in [(16, 16, 17), (16, 17, 16)] {
            let word = 0xa840_0000 | (mode << 23) | (1 << 15) | (rt2 << 10) | (rn << 5) | rt;
            assert_eq!(
                decode(word),
                Operation::LoadPair {
                    destinations: [X(rt as u8), X(rt2 as u8)],
                    address: offset(X(16), displacement),
                    width: Width::Double,
                    extension: LoadExtension::Zero,
                }
            );
        }
    }
    // ldp xzr,x0,[sp],#8：base31与data31不重叠，必须保留SP写回。
    assert_eq!(
        decode(0xa8c0_83ff),
        Operation::LoadPair {
            destinations: [Zero, X(0)],
            address: indexed(Sp, 8, IndexMode::Post),
            width: Width::Double,
            extension: LoadExtension::Zero,
        }
    );
    // stp x16,x17,[x16],#8：NONE策略保留两个原source和写回，不将source提前改成新base。
    assert_eq!(
        decode(0xa880_c610),
        Operation::StorePair {
            sources: [X(16), X(17)],
            address: indexed(X(16), 8, IndexMode::Post),
            width: Width::Double,
        }
    );
    // 重复store source允许，包括两个ZR。
    assert_eq!(
        decode(0xa900_7fff),
        Operation::StorePair {
            sources: [Zero, Zero],
            address: offset(Sp, 0),
            width: Width::Double,
        }
    );
}

#[test]
fn duplicate_pair_load_destinations_choose_undef_including_zero() {
    // LDP W、LDP X、LDPSW 的相同目的，t==t2没有排除ZR。
    for opcode in [0x2940_0000u32, 0xa940_0000, 0x6940_0000] {
        for rt in [0, 16, 17, 18, 27, 28, 31] {
            let word = opcode | (rt << 10) | (1 << 5) | rt;
            assert!(
                matches!(
                    frontend::decode(
                        Isa::A64,
                        &word.to_le_bytes(),
                        0x1000,
                        A64Features::new(false, false)
                    ),
                    Err(DecodeError::Invalid { .. })
                ),
                "{word:08x}"
            );
        }
    }
}

#[test]
fn unrelated_memory_families_are_not_misdecoded() {
    for word in [
        0xa840_0440u32, // LDNP X
        0x2800_0440,    // STNP W
        0xac40_0440,    // SIMD LDNP Q
        0x6c00_0440,    // SIMD STNP D
        0x6900_0440,    // STGP
    ] {
        assert!(
            matches!(
                frontend::decode(
                    Isa::A64,
                    &word.to_le_bytes(),
                    0x1000,
                    A64Features::new(false, false)
                ),
                Err(DecodeError::Unsupported { .. })
            ),
            "{word:08x}"
        );
    }
    for word in [
        0xe940_0440u32, // integer pair opc=11
        0x6840_0440,    // sign-extending non-temporal load不存在
        0x6800_0440,    // tag+non-temporal store不存在
        0xec40_0440,    // SIMD pair opc=11
        0xdc00_0000,    // SIMD literal opc=11
        0x7d80_0000,    // Quad encoding with size!=00
        0x3c40_0800,    // SIMD没有LDTR
        0x3c62_0800,    // SIMD register offset option=000非法
    ] {
        assert!(
            matches!(
                frontend::decode(
                    Isa::A64,
                    &word.to_le_bytes(),
                    0x1000,
                    A64Features::new(false, false)
                ),
                Err(DecodeError::Invalid { .. })
            ),
            "{word:08x}"
        );
    }
    for word in [
        0x4c40_7020u32, // LD1 structure
        0x0d40_0020,    // LD1 lane
        0xa400_a020,    // SVE LD1B
        0xe000_0000,    // SME load group
    ] {
        assert!(
            frontend::decode(
                Isa::A64,
                &word.to_le_bytes(),
                0x1000,
                A64Features::new(false, false)
            )
            .is_err(),
            "{word:08x}"
        );
    }
}
