#[path = "x64_simd_lanes/multiply.rs"]
mod multiply;

use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn bytes(prefix: Option<u8>, opcode: u16, destination: u8, source: u8, memory: bool) -> Vec<u8> {
    let mut bytes: Vec<_> = prefix.into_iter().collect();
    let rex = 0x40 | ((destination >> 3) << 2) | (source >> 3);
    if rex != 0x40 {
        bytes.push(rex);
    }
    bytes.push(0x0f);
    if opcode > 255 {
        bytes.push((opcode >> 8) as u8);
    }
    bytes.extend([
        opcode as u8,
        (if memory { 0 } else { 0xc0 }) | ((destination & 7) << 3) | (source & 7),
    ]);
    bytes
}

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn comparisons_and_unpack_keep_lane_width_signedness_and_half() {
    for (opcode, kind) in [
        (0x74, VectorBinary::Equal(Width::Byte)),
        (0x75, VectorBinary::Equal(Width::Half)),
        (0x76, VectorBinary::Equal(Width::Word)),
        (0x3829, VectorBinary::Equal(Width::Double)),
        (0x64, VectorBinary::GreaterSigned(Width::Byte)),
        (0x65, VectorBinary::GreaterSigned(Width::Half)),
        (0x66, VectorBinary::GreaterSigned(Width::Word)),
        (0x3837, VectorBinary::GreaterSigned(Width::Double)),
        (
            0x60,
            VectorBinary::Interleave {
                width: Width::Byte,
                high: false,
            },
        ),
        (
            0x61,
            VectorBinary::Interleave {
                width: Width::Half,
                high: false,
            },
        ),
        (
            0x62,
            VectorBinary::Interleave {
                width: Width::Word,
                high: false,
            },
        ),
        (
            0x6c,
            VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
        ),
        (
            0x68,
            VectorBinary::Interleave {
                width: Width::Byte,
                high: true,
            },
        ),
        (
            0x69,
            VectorBinary::Interleave {
                width: Width::Half,
                high: true,
            },
        ),
        (
            0x6a,
            VectorBinary::Interleave {
                width: Width::Word,
                high: true,
            },
        ),
        (
            0x6d,
            VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
        ),
    ] {
        for destination in 0..16 {
            assert_eq!(
                decode(&bytes(Some(0x66), opcode, destination, 15, false)),
                Operation::Vector(VectorOp::Binary {
                    kind,
                    destination,
                    left: destination,
                    right: VectorSource::Register(15),
                })
            );
            assert!(matches!(
                decode(&bytes(Some(0x66), opcode, destination, 3, true)),
                Operation::Vector(VectorOp::Binary {
                    right: VectorSource::Memory { aligned: true, .. },
                    ..
                })
            ));
        }
    }
}

#[test]
fn masks_are_scalar_outputs_and_shuffles_keep_all_control_bits() {
    for (prefix, opcode, width) in [
        (Some(0x66), 0xd7, Width::Byte),
        (None, 0x50, Width::Word),
        (Some(0x66), 0x50, Width::Double),
    ] {
        for destination in 0..16 {
            assert_eq!(
                decode(&bytes(prefix, opcode, destination, 15, false)),
                Operation::Vector(VectorOp::Mask {
                    destination: Register::Gpr(destination),
                    source: 15,
                    width,
                })
            );
            assert!(
                frontend::x64::decode(&bytes(prefix, opcode, destination, 3, true), 0x8000)
                    .is_err()
            );
        }
    }
    for (prefix, opcode, kind) in [
        (Some(0x66), 0x70, VectorShuffle::Dwords),
        (Some(0xf2), 0x70, VectorShuffle::LowWords),
        (Some(0xf3), 0x70, VectorShuffle::HighWords),
        (None, 0xc6, VectorShuffle::PackedSingles),
        (Some(0x66), 0xc6, VectorShuffle::PackedDoubles),
    ] {
        for control in 0..=255 {
            let mut input = bytes(prefix, opcode, 15, 8, false);
            input.push(control);
            assert_eq!(
                decode(&input),
                Operation::Vector(VectorOp::Shuffle {
                    kind,
                    destination: 15,
                    source: VectorSource::Register(8),
                    control
                })
            );
        }
    }
    for input in [
        &[0x0f, 0xd7, 0xc1][..],
        &[0x0f, 0x70, 0xc1, 0],
        &[0xc5, 0xf9, 0x74, 0xc1],
    ] {
        assert!(frontend::x64::decode(input, 0x8000).is_err());
    }
}

#[test]
fn hot_instruction_counts_do_not_depend_on_vector_contents() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for (input, expected) in [
        (bytes(Some(0x66), 0x74, 2, 3, false), 1),
        (bytes(Some(0x66), 0x3837, 2, 3, false), 1),
        (bytes(Some(0x66), 0x6d, 2, 3, false), 1),
        (bytes(Some(0x66), 0xd7, 5, 3, false), 7),
        (bytes(None, 0x50, 5, 3, false), 5),
        (bytes(Some(0x66), 0x50, 5, 3, false), 4),
        (bytes(Some(0x66), 0xd5, 2, 3, false), 1),
        (bytes(Some(0x66), 0x3840, 2, 3, false), 1),
        (bytes(Some(0x66), 0xe5, 2, 3, false), 3),
        (bytes(Some(0x66), 0xe4, 2, 3, false), 3),
        (bytes(Some(0x66), 0x3828, 2, 3, false), 3),
        (bytes(Some(0x66), 0xf4, 2, 3, false), 3),
        (bytes(Some(0x66), 0xf5, 2, 3, false), 3),
        (bytes(Some(0x66), 0x3828, 2, 2, false), 2),
        (bytes(Some(0x66), 0xf4, 2, 2, false), 2),
    ] {
        let artifact =
            Compiler::compile(Source::new(Isa::X64, 0x8000, input).unwrap(), target).unwrap();
        // 掩码的纯计算允许冷恢复前滚；热体仍以第一条出口常数写入为界。
        let exit = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|word| u32::from_le_bytes(*word) & 0xffe0_001f == 0xd280_0010)
            .unwrap();
        assert_eq!(exit, expected);
        assert!(
            artifact
                .state_points()
                .iter()
                .all(|point| matches!(point.pc, Pc::Guest(_) | Pc::Exit))
        );
    }
}
