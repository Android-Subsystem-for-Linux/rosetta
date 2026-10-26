use super::*;

#[test]
fn simd_single_width_and_byte_offsets_match_assembler() {
    use Register::{Gpr as X, Sp};
    use SimdWidth::{Byte, Double, Half, Quad, Word};
    for (word, direction, register, address, width) in [
        (
            0x3d7f_fe1fu32,
            MemoryDirection::Load,
            31,
            offset(X(16), 4095),
            Byte,
        ),
        (
            0x7d7f_fff0,
            MemoryDirection::Load,
            16,
            offset(Sp, 8190),
            Half,
        ),
        (
            0xbd3f_fe51,
            MemoryDirection::Store,
            17,
            offset(X(18), 16380),
            Word,
        ),
        (
            0xfd7f_ff72,
            MemoryDirection::Load,
            18,
            offset(X(27), 32760),
            Double,
        ),
        (
            0x3dbf_fffc,
            MemoryDirection::Store,
            28,
            offset(Sp, 65520),
            Quad,
        ),
        (
            0x3c50_021f,
            MemoryDirection::Load,
            31,
            offset(X(16), -256),
            Byte,
        ),
        (
            0x7c4f_f3f0,
            MemoryDirection::Load,
            16,
            offset(Sp, 255),
            Half,
        ),
        (
            0xbc1f_f251,
            MemoryDirection::Store,
            17,
            offset(X(18), -1),
            Word,
        ),
        (
            0xfc4f_f772,
            MemoryDirection::Load,
            18,
            indexed(X(27), 255, IndexMode::Post),
            Double,
        ),
        (
            0x3c90_0ffc,
            MemoryDirection::Store,
            28,
            indexed(Sp, -256, IndexMode::Pre),
            Quad,
        ),
    ] {
        assert_eq!(
            decode(word),
            Operation::SimdMemory {
                direction,
                registers: SimdRegisters::Single(register),
                address,
                width,
                ordering: Ordering::A64,
                aligned: false,
            }
        );
    }
}

#[test]
fn simd_register_offsets_preserve_extension_and_zero_index() {
    use Register::{Gpr as X, Sp, Zero};
    for (word, direction, target, base, index, extend, shift, width) in [
        // ldr q31,[sp,wzr,sxtw #4]
        (
            0x3cff_dbffu32,
            MemoryDirection::Load,
            31,
            Sp,
            Zero,
            Extend::Sxtw,
            4,
            SimdWidth::Quad,
        ),
        // str q16,[x17,x18,lsl #4]
        (
            0x3cb2_7a30,
            MemoryDirection::Store,
            16,
            X(17),
            X(18),
            Extend::Lsl,
            4,
            SimdWidth::Quad,
        ),
        // ldr b31,[x16,w17,uxtw]
        (
            0x3c71_4a1f,
            MemoryDirection::Load,
            31,
            X(16),
            X(17),
            Extend::Uxtw,
            0,
            SimdWidth::Byte,
        ),
        // str h16,[x17,w18,sxtw #1]
        (
            0x7c32_da30,
            MemoryDirection::Store,
            16,
            X(17),
            X(18),
            Extend::Sxtw,
            1,
            SimdWidth::Half,
        ),
        // ldr s17,[x18,x27,sxtx #2]
        (
            0xbc7b_fa51,
            MemoryDirection::Load,
            17,
            X(18),
            X(27),
            Extend::Sxtx,
            2,
            SimdWidth::Word,
        ),
    ] {
        assert_eq!(
            decode(word),
            Operation::SimdMemory {
                direction,
                registers: SimdRegisters::Single(target),
                width,
                ordering: Ordering::A64,
                aligned: false,
                address: MemoryAddress::Offset(Address {
                    base: Value::Register(base),
                    index: Some(AddressIndex {
                        register: index,
                        extend,
                        shift
                    }),
                    displacement: 0,
                    address32: false,
                    segment: None,
                }),
            }
        );
    }
}
