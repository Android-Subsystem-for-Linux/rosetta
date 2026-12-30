use super::*;

#[test]
fn variable_select_and_test_keep_implicit_mask_and_real_memory_sources() {
    for (opcode, width) in [
        (0x3810, Width::Byte),
        (0x3814, Width::Word),
        (0x3815, Width::Double),
    ] {
        assert_eq!(
            decode(&bytes(Some(0x66), opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Select {
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
                mask: 0,
                width,
            })
        );
        assert!(matches!(
            decode(&bytes(Some(0x66), opcode, 15, 3, true)),
            Operation::Vector(VectorOp::Select {
                right: VectorSource::Memory { aligned: true, .. },
                ..
            })
        ));
    }
    assert_eq!(
        decode(&bytes(Some(0x66), 0x3817, 15, 8, false)),
        Operation::Vector(VectorOp::Test {
            left: 15,
            right: VectorSource::Register(8),
            sign_width: None,
        })
    );
}

#[test]
fn immediate_align_blend_and_integer_minmax_keep_all_controls() {
    for (opcode, control, kind) in [
        (
            0x3a0e,
            0xaa,
            VectorBinary::BlendImmediate {
                width: Width::Half,
                control: 0xaa,
            },
        ),
        (0x3a0f, 0, VectorBinary::Align(0)),
        (0x3a0f, 15, VectorBinary::Align(15)),
        (0x3a0f, 16, VectorBinary::Align(16)),
        (0x3a0f, 0xff, VectorBinary::Align(0xff)),
    ] {
        let mut input = bytes(Some(0x66), opcode, 15, 8, false);
        input.push(control);
        assert_eq!(
            decode(&input),
            Operation::Vector(VectorOp::Binary {
                kind,
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
            })
        );
    }
    for (opcode, width, signed, maximum) in [
        (0xda, Width::Byte, false, false),
        (0xde, Width::Byte, false, true),
        (0xea, Width::Half, true, false),
        (0xee, Width::Half, true, true),
        (0x3838, Width::Byte, true, false),
        (0x3839, Width::Word, true, false),
        (0x383a, Width::Half, false, false),
        (0x383b, Width::Word, false, false),
        (0x383c, Width::Byte, true, true),
        (0x383d, Width::Word, true, true),
        (0x383e, Width::Half, false, true),
        (0x383f, Width::Word, false, true),
    ] {
        assert_eq!(
            decode(&bytes(Some(0x66), opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Binary {
                kind: VectorBinary::LaneMinMax {
                    width,
                    signed,
                    maximum,
                },
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
            })
        );
    }
}

#[test]
fn packed_integer_operations_and_lane_insertions_keep_actual_semantics() {
    for (opcode, kind) in [
        (
            0x63,
            VectorBinary::Pack {
                to: Width::Byte,
                unsigned: false,
            },
        ),
        (
            0x6b,
            VectorBinary::Pack {
                to: Width::Half,
                unsigned: false,
            },
        ),
        (
            0x67,
            VectorBinary::Pack {
                to: Width::Byte,
                unsigned: true,
            },
        ),
        (
            0x382b,
            VectorBinary::Pack {
                to: Width::Half,
                unsigned: true,
            },
        ),
        (
            0xdc,
            VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: false,
            },
        ),
        (
            0xd8,
            VectorBinary::Saturating {
                width: Width::Byte,
                signed: false,
                subtract: true,
            },
        ),
        (
            0xec,
            VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: false,
            },
        ),
        (
            0xe8,
            VectorBinary::Saturating {
                width: Width::Byte,
                signed: true,
                subtract: true,
            },
        ),
        (0xe0, VectorBinary::RoundedAverage(Width::Byte)),
        (0xe3, VectorBinary::RoundedAverage(Width::Half)),
        (0xf6, VectorBinary::SumAbsoluteDifference),
        (
            0x14,
            VectorBinary::Interleave {
                width: Width::Double,
                high: false,
            },
        ),
        (
            0x15,
            VectorBinary::Interleave {
                width: Width::Double,
                high: true,
            },
        ),
    ] {
        assert_eq!(
            decode(&bytes(Some(0x66), opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Binary {
                kind,
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
            })
        );
    }
    for (opcode, high) in [(0x14, false), (0x15, true)] {
        assert_eq!(
            decode(&bytes(None, opcode, 15, 8, false)),
            Operation::Vector(VectorOp::Binary {
                kind: VectorBinary::Interleave {
                    width: Width::Word,
                    high,
                },
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
            })
        );
    }
    for (opcode, destination_high, source_high) in [(0x12, false, true), (0x16, true, false)] {
        assert_eq!(
            decode(&bytes(None, opcode, 15, 8, false)),
            Operation::Vector(VectorOp::InsertLane {
                destination: 15,
                left: 15,
                source: 8,
                destination_high,
                source_high,
            })
        );
    }
}

#[test]
fn packed_and_scalar_fp_operations_keep_kind_width_and_memory_alignment() {
    for (prefix, opcode, kind, width, scalar) in [
        (None, 0x58, VectorFpBinary::Add, Width::Word, false),
        (Some(0x66), 0x58, VectorFpBinary::Add, Width::Double, false),
        (Some(0xf3), 0x58, VectorFpBinary::Add, Width::Word, true),
        (Some(0xf2), 0x58, VectorFpBinary::Add, Width::Double, true),
        (None, 0x5c, VectorFpBinary::Sub, Width::Word, false),
        (Some(0x66), 0x59, VectorFpBinary::Mul, Width::Double, false),
        (Some(0xf3), 0x5e, VectorFpBinary::Div, Width::Word, true),
        (None, 0x5d, VectorFpBinary::Min, Width::Word, false),
        (Some(0x66), 0x5f, VectorFpBinary::Max, Width::Double, false),
        (
            Some(0xf2),
            0x7c,
            VectorFpBinary::HorizontalAdd,
            Width::Word,
            false,
        ),
        (
            Some(0x66),
            0x7c,
            VectorFpBinary::HorizontalAdd,
            Width::Double,
            false,
        ),
    ] {
        assert_eq!(
            decode(&bytes(prefix, opcode, 15, 8, false)),
            Operation::Vector(VectorOp::FpBinary {
                kind,
                destination: 15,
                left: 15,
                right: VectorSource::Register(8),
                width,
                scalar,
            })
        );
        let Operation::Vector(VectorOp::FpBinary {
            right: VectorSource::Memory { aligned, .. },
            ..
        }) = decode(&bytes(prefix, opcode, 15, 3, true))
        else {
            panic!("expected a memory FP operand")
        };
        assert_eq!(aligned, !scalar);
    }
}

#[test]
fn packed_square_root_keeps_width_and_aligned_memory_source() {
    for (prefix, width) in [(None, Width::Word), (Some(0x66), Width::Double)] {
        assert_eq!(
            decode(&bytes(prefix, 0x51, 15, 8, false)),
            Operation::Vector(VectorOp::FpUnary {
                kind: VectorFpUnary::SquareRoot(width),
                destination: 15,
                left: 15,
                source: VectorSource::Register(8),
            })
        );
        assert!(matches!(
            decode(&bytes(prefix, 0x51, 15, 3, true)),
            Operation::Vector(VectorOp::FpUnary {
                source: VectorSource::Memory { aligned: true, .. },
                ..
            })
        ));
    }
}

#[test]
fn widening_keeps_signedness_direction_and_unaligned_small_memory_inputs() {
    for (base, from, to, signed) in [
        (0x3820, Width::Byte, Width::Half, true),
        (0x3821, Width::Byte, Width::Word, true),
        (0x3822, Width::Byte, Width::Double, true),
        (0x3823, Width::Half, Width::Word, true),
        (0x3824, Width::Half, Width::Double, true),
        (0x3825, Width::Word, Width::Double, true),
        (0x3830, Width::Byte, Width::Half, false),
        (0x3831, Width::Byte, Width::Word, false),
        (0x3832, Width::Byte, Width::Double, false),
        (0x3833, Width::Half, Width::Word, false),
        (0x3834, Width::Half, Width::Double, false),
        (0x3835, Width::Word, Width::Double, false),
    ] {
        assert_eq!(
            decode(&bytes(Some(0x66), base, 15, 8, false)),
            Operation::Vector(VectorOp::Widen {
                destination: 15,
                source: VectorSource::Register(8),
                from,
                to,
                signed,
            })
        );
        assert!(matches!(
            decode(&bytes(Some(0x66), base, 15, 3, true)),
            Operation::Vector(VectorOp::Widen {
                source: VectorSource::Memory { aligned: false, .. },
                ..
            })
        ));
    }
}

#[test]
fn reciprocal_keeps_packed_unary_form_and_aligned_memory_source() {
    assert_eq!(
        decode(&bytes(None, 0x53, 15, 8, false)),
        Operation::Vector(VectorOp::FpUnary {
            kind: VectorFpUnary::Reciprocal,
            destination: 15,
            left: 15,
            source: VectorSource::Register(8),
        })
    );
    assert!(matches!(
        decode(&bytes(None, 0x53, 15, 3, true)),
        Operation::Vector(VectorOp::FpUnary {
            kind: VectorFpUnary::Reciprocal,
            source: VectorSource::Memory { aligned: true, .. },
            ..
        })
    ));
}

#[test]
fn scalar_square_root_keeps_prefix_width_and_unaligned_scalar_memory() {
    for (prefix, width) in [(Some(0xf3), Width::Word), (Some(0xf2), Width::Double)] {
        assert_eq!(
            decode(&bytes(prefix, 0x51, 15, 8, false)),
            Operation::Vector(VectorOp::FpUnary {
                kind: VectorFpUnary::ScalarSquareRoot(width),
                destination: 15,
                left: 15,
                source: VectorSource::Register(8),
            })
        );
        assert!(matches!(
            decode(&bytes(prefix, 0x51, 15, 3, true)),
            Operation::Vector(VectorOp::FpUnary {
                kind: VectorFpUnary::ScalarSquareRoot(_),
                source: VectorSource::Memory { aligned: false, .. },
                ..
            })
        ));
    }
}

#[test]
fn insert_general_keeps_width_lane_mask_and_real_gpr_or_memory_source() {
    for (opcode, width, lane) in [
        (0x3a20, Width::Byte, 15),
        (0x00c4, Width::Half, 7),
        (0x3a22, Width::Word, 3),
        (0x3a22, Width::Double, 1),
    ] {
        for memory in [false, true] {
            let source = if memory { 3 } else { 8 };
            let mut input = bytes(Some(0x66), opcode, 15, source, memory);
            if width == Width::Double {
                input[1] |= 8;
            }
            input.push(0xff);
            let operation = decode(&input);
            let Operation::Vector(VectorOp::InsertGeneral {
                destination,
                left,
                source: actual_source,
                width: actual_width,
                lane: actual_lane,
            }) = operation
            else {
                panic!("expected PINSR operation: {operation:?}")
            };
            assert_eq!(destination, 15);
            assert_eq!(left, 15);
            assert_eq!(actual_width, width);
            assert_eq!(actual_lane, lane);
            if memory {
                assert!(matches!(actual_source, Operand::Memory(_)));
            } else {
                assert_eq!(
                    actual_source,
                    Operand::Value(Value::Register(Register::Gpr(8)))
                );
            }
        }
    }
}

#[test]
fn packed_integer_conversion_keeps_truncation_and_aligned_memory_source() {
    for (prefix, truncate) in [(Some(0x66), false), (Some(0xf3), true)] {
        assert_eq!(
            decode(&bytes(prefix, 0x5b, 15, 8, false)),
            Operation::Vector(VectorOp::ToPackedInteger {
                destination: 15,
                source: VectorSource::Register(8),
                from: Width::Word,
                truncate,
            })
        );
        assert!(matches!(
            decode(&bytes(prefix, 0x5b, 15, 3, true)),
            Operation::Vector(VectorOp::ToPackedInteger {
                source: VectorSource::Memory { aligned: true, .. },
                ..
            })
        ));
    }
}

#[test]
fn dot_product_keeps_both_immediate_nibbles_and_aligned_memory_source() {
    for memory in [false, true] {
        let mut input = bytes(Some(0x66), 0x3a40, 15, if memory { 3 } else { 8 }, memory);
        input.push(0xa5);
        assert_eq!(
            decode(&input),
            Operation::Vector(VectorOp::DotProduct {
                destination: 15,
                left: 15,
                right: if memory {
                    VectorSource::Memory {
                        address: Address {
                            base: Value::Register(Register::Gpr(3)),
                            index: None,
                            displacement: 0,
                            address_width: AddressWidth::Bits64,
                            segment: None,
                        },
                        aligned: true,
                    }
                } else {
                    VectorSource::Register(8)
                },
                width: Width::Word,
                control: 0xa5,
            })
        );
    }
}

#[test]
fn round_keeps_form_control_and_scalar_memory_alignment() {
    for (opcode, width, scalar) in [
        (0x3a08, Width::Word, false),
        (0x3a09, Width::Double, false),
        (0x3a0a, Width::Word, true),
        (0x3a0b, Width::Double, true),
    ] {
        for memory in [false, true] {
            let mut input = bytes(Some(0x66), opcode, 15, if memory { 3 } else { 8 }, memory);
            input.push(0xac);
            assert_eq!(
                decode(&input),
                Operation::Vector(VectorOp::Round {
                    destination: 15,
                    left: 15,
                    source: if memory {
                        VectorSource::Memory {
                            address: Address {
                                base: Value::Register(Register::Gpr(3)),
                                index: None,
                                displacement: 0,
                                address_width: AddressWidth::Bits64,
                                segment: None,
                            },
                            aligned: !scalar,
                        }
                    } else {
                        VectorSource::Register(8)
                    },
                    width,
                    scalar,
                    control: 0xac,
                })
            );
        }
    }
}
