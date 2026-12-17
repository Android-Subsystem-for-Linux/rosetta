#[path = "x64_simd_lanes/multiply.rs"]
mod multiply;
#[path = "x64_simd_lanes/sse41.rs"]
mod sse41;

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
        (0x3800, VectorBinary::ShuffleBytes),
        (
            0x3801,
            VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: false,
            },
        ),
        (
            0x3802,
            VectorBinary::Horizontal {
                width: Width::Word,
                subtract: false,
                saturating: false,
            },
        ),
        (
            0x3803,
            VectorBinary::Horizontal {
                width: Width::Half,
                subtract: false,
                saturating: true,
            },
        ),
        (
            0x3805,
            VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: false,
            },
        ),
        (
            0x3806,
            VectorBinary::Horizontal {
                width: Width::Word,
                subtract: true,
                saturating: false,
            },
        ),
        (
            0x3807,
            VectorBinary::Horizontal {
                width: Width::Half,
                subtract: true,
                saturating: true,
            },
        ),
        (0x3808, VectorBinary::Sign(Width::Byte)),
        (0x3809, VectorBinary::Sign(Width::Half)),
        (0x380a, VectorBinary::Sign(Width::Word)),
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
fn absolute_values_are_unary_and_keep_real_memory_sources() {
    for (opcode, width) in [
        (0x381c, Width::Byte),
        (0x381d, Width::Half),
        (0x381e, Width::Word),
    ] {
        assert_eq!(
            decode(&bytes(Some(0x66), opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Unary {
                kind: VectorUnary::Abs(width),
                destination: 15,
                source: VectorSource::Register(8),
            })
        );
        assert!(matches!(
            decode(&bytes(Some(0x66), opcode, 15, 3, true)),
            Operation::Vector(VectorOp::Unary {
                source: VectorSource::Memory { aligned: true, .. },
                ..
            })
        ));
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
                    left: 15,
                    source: VectorSource::Register(8),
                    control
                })
            );
        }
    }
    assert!(frontend::x64::decode(&[0x0f, 0xd7, 0xc1], 0x8000).is_err());
    assert_eq!(
        decode(&[0x0f, 0x70, 0xc1, 0]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Shuffle {
            kind: VectorShuffle::LowWords,
            destination: 0,
            left: 0,
            source: VectorSource::Register(1),
            control: 0,
        }))
    );
    assert_eq!(
        decode(&[0xc5, 0xf9, 0x74, 0xc1]),
        Operation::Vex {
            operation: VectorOp::Binary {
                kind: VectorBinary::Equal(Width::Byte),
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
            },
            wide: false,
        }
    );
}

#[test]
fn scalar_moves_distinguish_register_merge_from_memory_transfer() {
    for (prefix, width, vector_width) in [
        (0xf3, Width::Word, SimdWidth::Word),
        (0xf2, Width::Double, SimdWidth::Double),
    ] {
        assert_eq!(
            decode(&bytes(Some(prefix), 0x10, 15, 8, false)),
            Operation::Vector(VectorOp::ScalarInsert {
                destination: 15,
                left: 15,
                source: 8,
                width,
            })
        );
        assert!(matches!(
            decode(&bytes(Some(prefix), 0x10, 15, 8, true)),
            Operation::SimdMemory {
                direction: MemoryDirection::Load,
                width: actual,
                ..
            } if actual == vector_width
        ));
        assert!(matches!(
            decode(&bytes(Some(prefix), 0x11, 15, 8, true)),
            Operation::SimdMemory {
                direction: MemoryDirection::Store,
                width: actual,
                ..
            } if actual == vector_width
        ));
    }
}

#[test]
fn scalar_widening_keeps_the_legacy_destination_and_unaligned_memory_source() {
    assert_eq!(
        decode(&bytes(Some(0xf3), 0x5a, 15, 8, false)),
        Operation::Vector(VectorOp::Convert {
            destination: 15,
            left: 15,
            source: VectorSource::Register(8),
            from: Width::Word,
            to: Width::Double,
        })
    );
    assert!(matches!(
        decode(&bytes(Some(0xf3), 0x5a, 15, 3, true)),
        Operation::Vector(VectorOp::Convert {
            source: VectorSource::Memory { aligned: false, .. },
            from: Width::Word,
            to: Width::Double,
            ..
        })
    ));
}

#[test]
fn scalar_to_integer_keeps_the_gpr_width_and_rounding_operation() {
    for (prefix, opcode, from, truncate) in [
        (Some(0xf2), 0x2d, Width::Double, false),
        (Some(0xf3), 0x2d, Width::Word, false),
        (Some(0xf2), 0x2c, Width::Double, true),
        (Some(0xf3), 0x2c, Width::Word, true),
    ] {
        for wide in [false, true] {
            let mut input = bytes(prefix, opcode, 15, 8, false);
            if wide {
                input[1] |= 8;
            }
            assert_eq!(
                decode(&input),
                Operation::Vector(VectorOp::ToInteger {
                    destination: Register::Gpr(15),
                    source: VectorSource::Register(8),
                    from,
                    width: if wide { Width::Double } else { Width::Word },
                    truncate,
                })
            );
        }
        let mut input = bytes(prefix, opcode, 15, 3, true);
        input[1] |= 8;
        assert!(matches!(
            decode(&input),
            Operation::Vector(VectorOp::ToInteger {
                source: VectorSource::Memory { aligned: false, .. },
                from: actual_from,
                width: Width::Double,
                truncate: actual_truncate,
                ..
            }) if actual_from == from && actual_truncate == truncate
        ));
    }
}

#[test]
fn scalar_from_integer_keeps_source_and_destination_precision() {
    for (prefix, to) in [(Some(0xf3), Width::Word), (Some(0xf2), Width::Double)] {
        for wide in [false, true] {
            let from = if wide { Width::Double } else { Width::Word };
            let mut input = bytes(prefix, 0x2a, 15, 8, false);
            if wide {
                input[1] |= 8;
            }
            assert_eq!(
                decode(&input),
                Operation::Vector(VectorOp::FromInteger {
                    destination: 15,
                    left: 15,
                    source: Operand::Value(Value::Register(Register::Gpr(8))),
                    from,
                    to,
                })
            );
            let mut input = bytes(prefix, 0x2a, 15, 3, true);
            if wide {
                input[1] |= 8;
            }
            assert!(matches!(
                decode(&input),
                Operation::Vector(VectorOp::FromInteger {
                    source: Operand::Memory(_),
                    from: actual_from,
                    to: actual_to,
                    ..
                }) if actual_from == from && actual_to == to
            ));
        }
    }
}

#[test]
fn scalar_compares_keep_order_width_and_unaligned_memory_source() {
    for (prefix, opcode, kind, width) in [
        (None, 0x2e, VectorCompare::Unordered, Width::Word),
        (Some(0x66), 0x2e, VectorCompare::Unordered, Width::Double),
        (None, 0x2f, VectorCompare::Ordered, Width::Word),
        (Some(0x66), 0x2f, VectorCompare::Ordered, Width::Double),
    ] {
        assert_eq!(
            decode(&bytes(prefix, opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Compare {
                kind,
                left: 15,
                right: VectorSource::Register(8),
                width,
            })
        );
        assert!(matches!(
            decode(&bytes(prefix, opcode, 15, 8, true)),
            Operation::Vector(VectorOp::Compare {
                right: VectorSource::Memory { aligned: false, .. },
                ..
            })
        ));
    }
}

#[test]
fn scalar_minmax_keeps_direction_width_and_unaligned_memory_source() {
    for (prefix, opcode, width, minimum) in [
        (0xf3, 0x5d, Width::Word, true),
        (0xf2, 0x5d, Width::Double, true),
        (0xf3, 0x5f, Width::Word, false),
        (0xf2, 0x5f, Width::Double, false),
    ] {
        assert_eq!(
            decode(&bytes(Some(prefix), opcode, 15, 8, false)),
            Operation::Vector(VectorOp::MinMax {
                minimum,
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
                width,
            })
        );
        assert!(matches!(
            decode(&bytes(Some(prefix), opcode, 15, 3, true)),
            Operation::Vector(VectorOp::MinMax {
                right: VectorSource::Memory { aligned: false, .. },
                ..
            })
        ));
    }
}

#[test]
fn scalar_predicates_keep_all_legacy_controls_and_reject_extended_ones() {
    for (prefix, width) in [(0xf3, Width::Word), (0xf2, Width::Double)] {
        for control in 0..8 {
            let mut input = bytes(Some(prefix), 0xc2, 15, 8, false);
            input.push(control);
            assert_eq!(
                decode(&input),
                Operation::Vector(VectorOp::Predicate {
                    kind: VectorPredicate::from_control(control).unwrap(),
                    destination: 15,
                    left: 15,
                    right: VectorSource::Register(8),
                    width,
                    scalar: true,
                })
            );
        }
        for control in [8, 0x7f, 0x80, 0xff] {
            let mut input = bytes(Some(prefix), 0xc2, 15, 8, false);
            input.push(control);
            assert!(frontend::x64::decode(&input, 0x8000).is_err());
        }
        let mut input = bytes(Some(prefix), 0xc2, 15, 3, true);
        input.push(3);
        assert!(matches!(
            decode(&input),
            Operation::Vector(VectorOp::Predicate {
                right: VectorSource::Memory { aligned: false, .. },
                scalar: true,
                ..
            })
        ));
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
        // PSHUFB 必须先把索引压回低4位，不能用裸 TBL 冒充单指令实现。
        (bytes(Some(0x66), 0x3800, 2, 3, false), 3),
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
        // 掩码全部在临时寄存器中归约，最后一条 ORR 原子写入目的；热体以出口的第一个原生字为界。
        let exit = artifact
            .state_points()
            .iter()
            .find(|point| matches!(point.pc, shim::recovery::Pc::TargetConstant(_)))
            .unwrap()
            .start as usize
            / 4;
        assert_eq!(exit, expected);
        assert!(
            artifact
                .state_points()
                .iter()
                .all(|point| matches!(point.pc, Pc::Guest(_) | Pc::Exit | Pc::TargetConstant(_)))
        );
    }
}
