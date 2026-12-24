use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

fn immediate(opcode: u8, group: u8, destination: u8, count: u8) -> Vec<u8> {
    let mut bytes = vec![0x66];
    if destination >= 8 {
        bytes.push(0x41);
    }
    bytes.extend([0x0f, opcode, 0xc0 | (group << 3) | (destination & 7), count]);
    bytes
}

#[test]
fn immediate_forms_preserve_every_count_and_all_xmm_indices() {
    for (opcode, group, kind) in [
        (
            0x71,
            6,
            VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
        ),
        (
            0x72,
            6,
            VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Word,
            },
        ),
        (
            0x73,
            6,
            VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Double,
            },
        ),
        (
            0x71,
            2,
            VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Half,
            },
        ),
        (
            0x72,
            2,
            VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Word,
            },
        ),
        (
            0x73,
            2,
            VectorShift::Lanes {
                kind: ShiftKind::Right,
                width: Width::Double,
            },
        ),
        (
            0x71,
            4,
            VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Half,
            },
        ),
        (
            0x72,
            4,
            VectorShift::Lanes {
                kind: ShiftKind::Arithmetic,
                width: Width::Word,
            },
        ),
        (0x73, 7, VectorShift::Bytes { left: true }),
        (0x73, 3, VectorShift::Bytes { left: false }),
    ] {
        for destination in 0..16 {
            for count in 0..=255 {
                let bytes = immediate(opcode, group, destination, count);
                assert_eq!(
                    frontend::x64::decode(&bytes, 0x8000).unwrap().operation,
                    Operation::Vector(VectorOp::Shift {
                        kind,
                        destination,
                        left: destination,
                        count: VectorCount::Immediate(count)
                    })
                );
            }
        }
    }
}

#[test]
fn variable_count_is_an_xmm_or_full_memory_operand_not_a_scalar_masked_value() {
    for opcode in [0xf1, 0xf2, 0xf3, 0xd1, 0xd2, 0xd3, 0xe1, 0xe2] {
        let instruction = frontend::x64::decode(&[0x66, 0x45, 0x0f, opcode, 0xc7], 0x8000).unwrap();
        assert!(matches!(
            instruction.operation,
            Operation::Vector(VectorOp::Shift {
                destination: 8,
                count: VectorCount::Source(VectorSource::Register(15)),
                ..
            })
        ));
        let instruction = frontend::x64::decode(&[0x66, 0x0f, opcode, 0x03], 0x8000).unwrap();
        assert!(matches!(
            instruction.operation,
            Operation::Vector(VectorOp::Shift {
                count: VectorCount::Source(VectorSource::Memory { aligned: true, .. }),
                ..
            })
        ));
    }
    assert_eq!(
        decode(&[0x0f, 0xf1, 0xc1]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Shift {
            kind: VectorShift::Lanes {
                kind: ShiftKind::Left,
                width: Width::Half,
            },
            destination: 0,
            left: 0,
            count: VectorCount::Source(VectorSource::Register(1)),
        }))
    );
    assert!(frontend::x64::decode(&[0x66, 0x0f, 0x71, 0x33, 1], 0x8000).is_err());
    assert_eq!(
        decode(&[0xc5, 0xf9, 0x71, 0xf0, 1]),
        Operation::Vex {
            operation: VectorOp::Shift {
                kind: VectorShift::Lanes {
                    kind: ShiftKind::Left,
                    width: Width::Half,
                },
                destination: 0,
                left: 0,
                count: VectorCount::Immediate(1),
            },
            wide: false,
        }
    );
}

#[test]
fn immediate_nonzero_lane_shifts_have_one_native_data_instruction() {
    let f = A64Features::new(false, false);
    let target = Target::new(f, f)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for bytes in [
        immediate(0x71, 6, 2, 3),
        immediate(0x72, 2, 2, 31),
        immediate(0x72, 4, 2, 255),
    ] {
        let artifact =
            Compiler::compile(Source::new(Isa::X64, 0x8000, bytes).unwrap(), target).unwrap();
        let exit = artifact
            .state_points()
            .iter()
            .find(|point| matches!(point.pc, shim::recovery::Pc::TargetConstant(_)))
            .unwrap()
            .start as usize
            / 4;
        assert_eq!(exit, 1);
    }
}
