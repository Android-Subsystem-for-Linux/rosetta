use super::*;

#[test]
fn simd_pair_preserves_register_file_and_byte_scaled_addressing() {
    use Register::{Gpr as X, Sp};
    for (word, direction, registers, address, width) in [
        // ldp s16,s17,[sp,#-256]
        (
            0x2d60_47f0u32,
            MemoryDirection::Load,
            SimdRegisters::Pair(16, 17),
            offset(Sp, -256),
            SimdWidth::Word,
        ),
        // stp d18,d27,[x28],#504
        (
            0x6c9f_ef92,
            MemoryDirection::Store,
            SimdRegisters::Pair(18, 27),
            indexed(X(28), 504, IndexMode::Post),
            SimdWidth::Double,
        ),
        // ldp q28,q31,[sp,#-1024]!
        (
            0xade0_7ffc,
            MemoryDirection::Load,
            SimdRegisters::Pair(28, 31),
            indexed(Sp, -1024, IndexMode::Pre),
            SimdWidth::Quad,
        ),
        // ldp q0,q1,[x0],#16: Qt和Xn同编号不抑制写回。
        (
            0xacc0_8400,
            MemoryDirection::Load,
            SimdRegisters::Pair(0, 1),
            indexed(X(0), 16, IndexMode::Post),
            SimdWidth::Quad,
        ),
        // stp q31,q31,[sp]: 重复store source允许，Q31不是ZR。
        (
            0xad00_7fff,
            MemoryDirection::Store,
            SimdRegisters::Pair(31, 31),
            offset(Sp, 0),
            SimdWidth::Quad,
        ),
    ] {
        assert_eq!(
            decode(word),
            Operation::SimdMemory {
                direction,
                registers,
                address,
                width,
                ordering: Ordering::A64,
                aligned: false,
            }
        );
    }
    for opc in 0..3 {
        for rt in [0, 16, 31] {
            let word = 0x2d40_0000u32 | (opc << 30) | (rt << 10) | (1 << 5) | rt;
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
fn simd_literal_uses_original_guest_pc_including_negative_offset() {
    for (word, register, target, width) in [
        (0x1c00_0050u32, 16, 0x1008, SimdWidth::Word),
        (0x5cff_ffd1, 17, 0xff8, SimdWidth::Double),
        (0x9c7f_ffff, 31, 0x1000 + 1048572, SimdWidth::Quad),
    ] {
        assert_eq!(
            decode(word),
            Operation::SimdMemory {
                direction: MemoryDirection::Load,
                registers: SimdRegisters::Single(register),
                width,
                ordering: Ordering::A64,
                aligned: false,
                address: MemoryAddress::Offset(Address {
                    base: Value::Immediate(target),
                    index: None,
                    displacement: 0,
                    address32: false,
                    segment: None,
                }),
            }
        );
    }
}
