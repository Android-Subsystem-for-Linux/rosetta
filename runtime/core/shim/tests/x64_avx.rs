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
            left: 3,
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
