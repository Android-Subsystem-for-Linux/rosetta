use shim::{frontend, ir::*};

fn vex(operation: VectorOp) -> Operation {
    Operation::Vex {
        operation,
        wide: false,
    }
}

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn vex_three_operand_forms_keep_real_left_and_right_inputs() {
    assert_eq!(
        decode(&[0xc5, 0xf1, 0xfc, 0xd3]),
        vex(VectorOp::Binary {
            kind: VectorBinary::Add(Width::Byte),
            destination: 2,
            left: 1,
            right: VectorSource::Register(3),
        })
    );
    assert_eq!(
        decode(&[0xc5, 0xf2, 0x10, 0xd3]),
        vex(VectorOp::ScalarInsert {
            destination: 2,
            left: 1,
            source: 3,
            width: Width::Word,
        })
    );
    assert_eq!(
        decode(&[0xc5, 0xf0, 0xc2, 0xd3, 0x1f]),
        vex(VectorOp::Predicate {
            kind: VectorPredicate::from_control(31).unwrap(),
            destination: 2,
            left: 1,
            right: VectorSource::Register(3),
            width: Width::Word,
            scalar: false,
        })
    );
    assert_eq!(
        decode(&[0xc5, 0xf9, 0x70, 0xd3, 0xe4]),
        vex(VectorOp::Shuffle {
            kind: VectorShuffle::Dwords,
            destination: 2,
            left: 2,
            source: VectorSource::Register(3),
            control: 0xe4,
        })
    );
    assert_eq!(
        decode(&[0xc5, 0xe9, 0x71, 0xf1, 3]),
        vex(VectorOp::Shift {
            kind: VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
            destination: 2,
            left: 1,
            count: VectorCount::Immediate(3),
        })
    );
}

#[test]
fn vex_immediate_select_and_fp_families_keep_their_contracts() {
    assert_eq!(
        decode(&[0xc4, 0xe3, 0xf1, 0x22, 0xd2, 1]),
        vex(VectorOp::InsertGeneral {
            destination: 2,
            left: 1,
            source: Operand::Value(Value::Register(Register::Gpr(2))),
            width: Width::Double,
            lane: 1,
        })
    );
    assert_eq!(
        decode(&[0xc4, 0xe1, 0xf9, 0x6e, 0xc0]),
        vex(VectorOp::FromGeneral {
            destination: 0,
            source: Register::Gpr(0),
            width: Width::Double,
        })
    );
    assert!(matches!(
        decode(&[0xc5, 0xfa, 0x7e, 0x45, 0xf0]),
        Operation::VexMemory {
            direction: MemoryDirection::Load,
            width: SimdWidth::Double,
            ..
        }
    ));
    assert_eq!(
        decode(&[0xc4, 0xe3, 0x71, 0x4a, 0xd3, 0x40]),
        vex(VectorOp::Select {
            destination: 2,
            left: 1,
            right: VectorSource::Register(3),
            mask: 4,
            width: Width::Word,
        })
    );
    for (bytes, kind, width) in [
        (
            &[0xc5, 0xf3, 0xd0, 0xd3][..],
            VectorFpBinary::AddSub,
            Width::Word,
        ),
        (
            &[0xc5, 0xf1, 0x7d, 0xd3][..],
            VectorFpBinary::HorizontalSub,
            Width::Double,
        ),
    ] {
        assert_eq!(
            decode(bytes),
            vex(VectorOp::FpBinary {
                kind,
                destination: 2,
                left: 1,
                right: VectorSource::Register(3),
                width,
                scalar: false,
            })
        );
    }
    assert!(matches!(
        decode(&[0xc5, 0xf0, 0x12, 0x13]),
        Operation::Vex {
            operation: VectorOp::PartialMemory {
                direction: MemoryDirection::Load,
                register: 2,
                left: 1,
                high: false,
                ..
            },
            ..
        }
    ));
    assert_eq!(
        decode(&[0xc5, 0xf8, 0x2e, 0xd3]),
        vex(VectorOp::Compare {
            kind: VectorCompare::Unordered,
            left: 2,
            right: VectorSource::Register(3),
            width: Width::Word,
        })
    );
}

#[test]
fn vex_predicates_accept_only_the_32_architectural_controls() {
    for control in 0..32 {
        let operation = decode(&[0xc5, 0xf0, 0xc2, 0xd3, control]);
        assert_eq!(
            operation,
            vex(VectorOp::Predicate {
                kind: VectorPredicate::from_control(control).unwrap(),
                destination: 2,
                left: 1,
                right: VectorSource::Register(3),
                width: Width::Word,
                scalar: false,
            })
        );
    }
    for control in [32, 0x7f, 0x80, 0xff] {
        assert!(frontend::x64::decode(&[0xc5, 0xf0, 0xc2, 0xd3, control], 0x8000).is_err());
    }
}

#[test]
fn ymm_insert_decodes_both_sources_and_the_destination_half() {
    assert_eq!(
        decode(&[0xc4, 0xe3, 0x75, 0x38, 0xd3, 1]),
        Operation::Vex {
            operation: VectorOp::Insert128 {
                destination: 2,
                left: 1,
                right: VectorSource::Register(3),
                control: 1,
            },
            wide: true,
        }
    );
}

#[test]
fn pd2dq_decodes_source_precision_and_truncation() {
    for (prefix, truncate) in [(0xfb, false), (0xf9, true)] {
        assert_eq!(
            decode(&[0xc5, prefix, 0xe6, 0xd3]),
            Operation::Vex {
                operation: VectorOp::ToPackedInteger {
                    destination: 2,
                    source: VectorSource::Register(3),
                    from: Width::Double,
                    truncate,
                },
                wide: false,
            }
        );
    }
}

#[test]
fn vex_unary_shuffles_vtest_and_alignment_follow_intel_sdm() {
    // VPSHUFD / VPSHUFHW / VPSHUFLW / VPERMILPS imm8 / VPERMILPD imm8 内存源操作数均可译码且不要求对齐。
    for (bytes, wide, expected_kind) in [
        (
            &[0xc5, 0xf9, 0x70, 0x13, 0x1b][..],
            false,
            VectorShuffle::Dwords,
        ),
        (
            &[0xc5, 0xfd, 0x70, 0x13, 0x1b][..],
            true,
            VectorShuffle::Dwords,
        ),
        (
            &[0xc5, 0xfa, 0x70, 0x13, 0x1b][..],
            false,
            VectorShuffle::HighWords,
        ),
        (
            &[0xc5, 0xfb, 0x70, 0x13, 0x1b][..],
            false,
            VectorShuffle::LowWords,
        ),
        (
            &[0xc4, 0xe3, 0x79, 0x04, 0x13, 0x1b][..],
            false,
            VectorShuffle::Dwords,
        ),
        (
            &[0xc4, 0xe3, 0x7d, 0x04, 0x13, 0x1b][..],
            true,
            VectorShuffle::Dwords,
        ),
        (
            &[0xc4, 0xe3, 0x79, 0x05, 0x13, 0x01][..],
            false,
            VectorShuffle::Qwords,
        ),
        (
            &[0xc4, 0xe3, 0x7d, 0x05, 0x13, 0x09][..],
            true,
            VectorShuffle::Qwords,
        ),
    ] {
        assert!(
            matches!(
                decode(bytes),
                Operation::Vex {
                    operation: VectorOp::Shuffle {
                        kind,
                        destination: 2,
                        left: 2,
                        source: VectorSource::Memory { aligned: false, .. },
                        ..
                    },
                    wide: actual_wide,
                } if kind == expected_kind && actual_wide == wide
            ),
            "bytes={bytes:02x?}"
        );
    }

    // VPTEST / VTESTPS / VTESTPD 区分全位测试与符号位测试。
    for (opcode, expected_sign) in [
        (0x17, None),
        (0x0e, Some(Width::Word)),
        (0x0f, Some(Width::Double)),
    ] {
        for l_bit in [0x79, 0x7d] {
            let bytes = [0xc4, 0xe2, l_bit, opcode, 0x13];
            assert!(
                matches!(
                    decode(&bytes),
                    Operation::Vex {
                        operation: VectorOp::Test {
                            left: 2,
                            right: VectorSource::Memory { aligned: false, .. },
                            sign_width,
                        },
                        wide,
                    } if sign_width == expected_sign && wide == (l_bit == 0x7d)
                ),
                "bytes={bytes:02x?}"
            );
        }
    }

    // VEX 算术/浮点/舍入内存操作数不要求对齐，仅 VMOVAPS/VMOVAPD/VMOVDQA/VMOVNT* 要求对齐。
    assert!(matches!(
        decode(&[0xc5, 0xf4, 0x58, 0x13]), // vaddps ymm2, ymm1, [rbx]
        Operation::Vex {
            operation: VectorOp::FpBinary {
                right: VectorSource::Memory { aligned: false, .. },
                ..
            },
            wide: true,
        }
    ));
    assert!(matches!(
        decode(&[0xc5, 0xfc, 0x51, 0x13]), // vsqrtps ymm2, [rbx]
        Operation::Vex {
            operation: VectorOp::FpUnary {
                source: VectorSource::Memory { aligned: false, .. },
                ..
            },
            wide: true,
        }
    ));
    assert!(matches!(
        decode(&[0xc4, 0xe3, 0x7d, 0x08, 0x13, 0x00]), // vroundps ymm2, [rbx], 0
        Operation::Vex {
            operation: VectorOp::Round {
                source: VectorSource::Memory { aligned: false, .. },
                ..
            },
            wide: true,
        }
    ));
    assert!(matches!(
        decode(&[0xc5, 0xfc, 0x28, 0x13]), // vmovaps ymm2, [rbx]
        Operation::VexMemory {
            aligned: true,
            wide: true,
            ..
        }
    ));
    assert!(matches!(
        decode(&[0xc5, 0xfd, 0x6f, 0x13]), // vmovdqa ymm2, [rbx]
        Operation::VexMemory {
            aligned: true,
            wide: true,
            ..
        }
    ));

    // 传统 SSE2 64 位源内存转换/复制（CVTPS2PD/CVTDQ2PD/MOVDDUP）不要求对齐。
    for bytes in [
        &[0x0f, 0x5a, 0x13][..],       // cvtps2pd xmm2, [rbx]
        &[0xf3, 0x0f, 0xe6, 0x13][..], // cvtdq2pd xmm2, [rbx]
    ] {
        assert!(
            matches!(
                decode(bytes),
                Operation::Vector(VectorOp::PackedConvert {
                    source: VectorSource::Memory { aligned: false, .. },
                    ..
                })
            ),
            "bytes={bytes:02x?}"
        );
    }
    assert!(matches!(
        decode(&[0xf2, 0x0f, 0x12, 0x13]), // movddup xmm2, [rbx]
        Operation::Vector(VectorOp::Duplicate {
            source: VectorSource::Memory { aligned: false, .. },
            ..
        })
    ));
}
