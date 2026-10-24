//! 整数乘法的隐含目的、显式形式、内存源和有符号立即数。
use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x3800, A64Features::new(false, false)).unwrap()
}

fn prefix(width: usize) -> Vec<u8> {
    if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    }
}

fn ir_width(width: usize) -> Width {
    match width {
        1 => Width::Byte,
        2 => Width::Half,
        4 => Width::Word,
        8 => Width::Double,
        _ => unreachable!(),
    }
}

fn memory() -> Operand {
    Operand::Memory(Address {
        base: Value::Register(Register::Gpr(1)),
        index: None,
        displacement: 0,
        address32: false,
        segment: None,
    })
}

#[test]
fn single_operand_forms_keep_the_implicit_accumulator_and_width() {
    for width in [1, 2, 4, 8] {
        for (kind, register_modrm) in [(MultiplyKind::Unsigned, 0xe3), (MultiplyKind::Signed, 0xeb)]
        {
            for source_memory in [false, true] {
                let mut bytes = prefix(width);
                bytes.extend([
                    if width == 1 { 0xf6 } else { 0xf7 },
                    if source_memory {
                        match kind {
                            MultiplyKind::Unsigned => 0x21,
                            MultiplyKind::Signed => 0x29,
                        }
                    } else {
                        register_modrm
                    },
                ]);
                assert_eq!(
                    decode(&bytes).operation,
                    Operation::X64Multiply {
                        kind,
                        destination: None,
                        left: if source_memory {
                            memory()
                        } else {
                            Operand::Value(Value::Register(Register::Gpr(3)))
                        },
                        right: Operand::Value(Value::Register(Register::Gpr(0))),
                        width: ir_width(width),
                    }
                );
            }
        }
    }
}

#[test]
fn two_operand_forms_use_the_old_explicit_destination_as_left_input() {
    for width in [2, 4, 8] {
        for source_memory in [false, true] {
            let mut bytes = prefix(width);
            bytes.extend([0x0f, 0xaf, if source_memory { 0x01 } else { 0xc3 }]);
            assert_eq!(
                decode(&bytes).operation,
                Operation::X64Multiply {
                    kind: MultiplyKind::Signed,
                    destination: Some(Register::Gpr(0)),
                    left: Operand::Value(Value::Register(Register::Gpr(0))),
                    right: if source_memory {
                        memory()
                    } else {
                        Operand::Value(Value::Register(Register::Gpr(3)))
                    },
                    width: ir_width(width),
                }
            );
        }
    }
}

#[test]
fn three_operand_forms_keep_source_and_signed_immediate_separate() {
    for width in [2, 4, 8] {
        for source_memory in [false, true] {
            let mut bytes = prefix(width);
            bytes.extend([0x6b, if source_memory { 0x01 } else { 0xc3 }, 0xfe]);
            assert_eq!(
                decode(&bytes).operation,
                Operation::X64Multiply {
                    kind: MultiplyKind::Signed,
                    destination: Some(Register::Gpr(0)),
                    left: if source_memory {
                        memory()
                    } else {
                        Operand::Value(Value::Register(Register::Gpr(3)))
                    },
                    right: Operand::Value(Value::Immediate(-2i64 as u64)),
                    width: ir_width(width),
                }
            );
        }
    }
    assert_eq!(
        decode(&[0x69, 0xc3, 0x78, 0x56, 0x34, 0x12]).operation,
        Operation::X64Multiply {
            kind: MultiplyKind::Signed,
            destination: Some(Register::Gpr(0)),
            left: Operand::Value(Value::Register(Register::Gpr(3))),
            right: Operand::Value(Value::Immediate(0x1234_5678)),
            width: Width::Word,
        }
    );
    for (bytes, width) in [
        (&[0x66, 0x69, 0xc3, 0xff, 0xff][..], Width::Half),
        (
            &[0x48, 0x69, 0xc3, 0xff, 0xff, 0xff, 0xff][..],
            Width::Double,
        ),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::X64Multiply {
                kind: MultiplyKind::Signed,
                destination: Some(Register::Gpr(0)),
                left: Operand::Value(Value::Register(Register::Gpr(3))),
                right: Operand::Value(Value::Immediate(u64::MAX)),
                width,
            }
        );
    }
}

#[test]
fn noncanonical_constant_memory_multiply_never_emits_a_guest_access() {
    let features = A64Features::new(false, false);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let target = Target::new(features, features)
            .unwrap()
            .with_x64_address_width(width);
        let edge = 1u64 << (width.bits() - 1);
        for (pc, displacement) in [
            (edge - 8, 1i32),
            (edge - 8, -2),
            (0u64.wrapping_sub(edge), -10),
        ] {
            let mut bytes = vec![0x48, 0xf7, 0x25];
            bytes.extend(displacement.to_le_bytes());
            let artifact =
                Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target).unwrap();
            assert!(
                artifact
                    .state_points()
                    .iter()
                    .all(|point| !point.memory && point.pc != Pc::Target)
            );
        }
    }
}
