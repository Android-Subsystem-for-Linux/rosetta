//! x64 窄操作数的编码身份、扩展目标宽度和真正的共享 IR。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x1000, A64Features::new(false, false))
        .unwrap_or_else(|error| panic!("bytes={bytes:02x?}: {error}"))
}

#[test]
fn immediate_byte_registers_change_identity_when_rex_is_present() {
    for index in 0..4 {
        for (prefix, destination) in [
            (None, Register::HighByte(index)),
            (Some(0x40), Register::Gpr(index + 4)),
            (Some(0x41), Register::Gpr(index + 12)),
        ] {
            let mut bytes: Vec<_> = prefix.into_iter().collect();
            bytes.extend([0xb4 + index, 0x80]);
            assert_eq!(
                decode(&bytes).operation,
                Operation::Move {
                    destination,
                    source: Value::Immediate(0x80),
                    width: Width::Byte,
                }
            );
        }
    }
}

#[test]
fn both_modrm_directions_decode_each_high_byte_without_changing_its_bank() {
    for destination in 0..4 {
        for source in 0..4 {
            for (opcode, register, memory) in [
                (0x88, source + 4, destination + 4),
                (0x8a, destination + 4, source + 4),
            ] {
                let bytes = [opcode, 0xc0 | (register << 3) | memory];
                assert_eq!(
                    decode(&bytes).operation,
                    Operation::Move {
                        destination: Register::HighByte(destination),
                        source: Value::Register(Register::HighByte(source)),
                        width: Width::Byte,
                    }
                );
            }
        }
    }
}

#[test]
fn narrow_alu_register_and_immediate_forms_retain_precise_width() {
    for (byte_opcode, word_opcode, group, kind, writes) in [
        (0x00, 0x01, 0, Binary::Add, true),
        (0x28, 0x29, 5, Binary::Sub, true),
        (0x38, 0x39, 7, Binary::Sub, false),
        (0x20, 0x21, 4, Binary::And, true),
        (0x08, 0x09, 1, Binary::Or, true),
        (0x30, 0x31, 6, Binary::Xor, true),
        (0x84, 0x85, 0, Binary::And, false),
    ] {
        let Operation::Binary {
            destination,
            left,
            right,
            width,
            flags,
            kind: actual,
        } = decode(&[byte_opcode, 0xdc]).operation
        else {
            panic!("byte ALU")
        };
        assert_eq!((actual, width, flags), (kind, Width::Byte, Flags::X64));
        assert_eq!(
            destination,
            writes.then_some(BinaryDestination::Register(Register::HighByte(0)))
        );
        assert_eq!(
            (left, right),
            (
                Operand::Value(Value::Register(Register::HighByte(0))),
                Operand::Value(Value::Register(Register::Gpr(3)))
            )
        );
        let Operation::Binary {
            destination, width, ..
        } = decode(&[0x66, word_opcode, 0xd8]).operation
        else {
            panic!("half ALU")
        };
        assert_eq!(
            (destination, width),
            (
                writes.then_some(BinaryDestination::Register(Register::Gpr(0))),
                Width::Half
            )
        );
        let opcode = if byte_opcode == 0x84 { 0xf6 } else { 0x80 };
        let Operation::Binary { right, width, .. } =
            decode(&[opcode, 0xc4 | (group << 3), 0xff]).operation
        else {
            panic!("immediate byte ALU")
        };
        assert_eq!(width, Width::Byte);
        let Operand::Value(Value::Immediate(value)) = right else {
            panic!("immediate operand")
        };
        assert_eq!(value as u8, 0xff);
    }
}

#[test]
fn signed_byte_immediate_keeps_its_sign_before_half_width_arithmetic() {
    for group in [0, 1, 4, 5, 6, 7] {
        let Operation::Binary { right, width, .. } =
            decode(&[0x66, 0x83, 0xc0 | group << 3, 0x80]).operation
        else {
            panic!("83 half ALU")
        };
        assert_eq!(width, Width::Half);
        assert_eq!(right, Operand::Value(Value::Immediate((-128i64) as u64)));
    }
}

#[test]
fn register_extensions_distinguish_source_lane_and_destination_width() {
    for (prefix, from, to, opcode, signed) in [
        (vec![0x66], Width::Byte, Width::Half, 0xb6, false),
        (vec![], Width::Byte, Width::Word, 0xb6, false),
        (vec![0x48], Width::Byte, Width::Double, 0xb6, false),
        (vec![], Width::Half, Width::Word, 0xb7, false),
        (vec![0x48], Width::Half, Width::Double, 0xb7, false),
        (vec![0x66], Width::Byte, Width::Half, 0xbe, true),
        (vec![], Width::Byte, Width::Word, 0xbe, true),
        (vec![0x48], Width::Byte, Width::Double, 0xbe, true),
        (vec![], Width::Half, Width::Word, 0xbf, true),
        (vec![0x48], Width::Half, Width::Double, 0xbf, true),
    ] {
        let mut bytes = prefix;
        bytes.extend([0x0f, opcode, 0xc1]);
        assert_eq!(
            decode(&bytes).operation,
            Operation::Extend {
                destination: Register::Gpr(0),
                source: Value::Register(Register::Gpr(1)),
                from,
                to,
                signed,
            }
        );
    }
    for prefix in [vec![], vec![0x66]] {
        let to = if prefix.is_empty() {
            Width::Word
        } else {
            Width::Half
        };
        let mut bytes = prefix;
        bytes.extend([0x0f, 0xbe, 0xc4]);
        assert_eq!(
            decode(&bytes).operation,
            Operation::Extend {
                destination: Register::Gpr(0),
                source: Value::Register(Register::HighByte(0)),
                from: Width::Byte,
                to,
                signed: true
            }
        );
    }
}

#[test]
fn memory_extensions_encode_the_target_width_separately_from_transfer_width() {
    for (prefix, opcode, from, extension) in [
        (
            vec![0x66],
            0xb6,
            Width::Byte,
            LoadExtension::ZeroExtend(Width::Half),
        ),
        (
            vec![],
            0xb6,
            Width::Byte,
            LoadExtension::ZeroExtend(Width::Word),
        ),
        (
            vec![0x48],
            0xb6,
            Width::Byte,
            LoadExtension::ZeroExtend(Width::Double),
        ),
        (
            vec![],
            0xb7,
            Width::Half,
            LoadExtension::ZeroExtend(Width::Word),
        ),
        (
            vec![0x48],
            0xb7,
            Width::Half,
            LoadExtension::ZeroExtend(Width::Double),
        ),
        (
            vec![0x66],
            0xbe,
            Width::Byte,
            LoadExtension::Sign(Width::Half),
        ),
        (vec![], 0xbe, Width::Byte, LoadExtension::Sign(Width::Word)),
        (
            vec![0x48],
            0xbe,
            Width::Byte,
            LoadExtension::Sign(Width::Double),
        ),
        (vec![], 0xbf, Width::Half, LoadExtension::Sign(Width::Word)),
        (
            vec![0x48],
            0xbf,
            Width::Half,
            LoadExtension::Sign(Width::Double),
        ),
    ] {
        let mut bytes = prefix;
        bytes.extend([0x0f, opcode, 0x03]);
        let Operation::Load {
            destination,
            width,
            extension: actual,
            address,
            ..
        } = decode(&bytes).operation
        else {
            panic!("extending load")
        };
        assert_eq!(
            (destination, width, actual),
            (Register::Gpr(0), from, extension)
        );
        let MemoryAddress::Offset(address) = address else {
            panic!("offset address")
        };
        assert_eq!(address.base, Value::Register(Register::Gpr(3)));
    }
}

#[test]
fn movsxd_without_rex_w_is_a_32_bit_write_and_rex_w_sign_extends() {
    assert_eq!(
        decode(&[0x63, 0xc1]).operation,
        Operation::Move {
            destination: Register::Gpr(0),
            source: Value::Register(Register::Gpr(1)),
            width: Width::Word,
        }
    );
    assert_eq!(
        decode(&[0x48, 0x63, 0xc1]).operation,
        Operation::Extend {
            destination: Register::Gpr(0),
            source: Value::Register(Register::Gpr(1)),
            from: Width::Word,
            to: Width::Double,
            signed: true,
        }
    );
    for (bytes, extension) in [
        (&[0x63, 0x03][..], LoadExtension::Zero),
        (&[0x48, 0x63, 0x03][..], LoadExtension::Sign(Width::Double)),
    ] {
        let Operation::Load {
            width,
            extension: actual,
            ..
        } = decode(bytes).operation
        else {
            panic!("MOVSXD load")
        };
        assert_eq!((width, actual), (Width::Word, extension));
    }
}

#[test]
fn same_width_extensions_and_movsxd_prefix_priority_keep_exact_load_sizes() {
    for opcode in [0xb7, 0xbf] {
        assert_eq!(
            decode(&[0x66, 0x0f, opcode, 0xc1]).operation,
            Operation::Move {
                destination: Register::Gpr(0),
                source: Value::Register(Register::Gpr(1)),
                width: Width::Half,
            }
        );
        let Operation::Load {
            width, extension, ..
        } = decode(&[0x66, 0x0f, opcode, 0x01]).operation
        else {
            panic!("same-width load")
        };
        assert_eq!((width, extension), (Width::Half, LoadExtension::Zero));
    }
    assert_eq!(
        decode(&[0x66, 0x63, 0xc1]).operation,
        Operation::Move {
            destination: Register::Gpr(0),
            source: Value::Register(Register::Gpr(1)),
            width: Width::Half,
        }
    );
    assert!(
        frontend::decode(
            Isa::X64,
            &[0x66, 0x63, 0x01],
            0x1000,
            A64Features::new(false, false)
        )
        .is_err()
    );
    assert_eq!(
        decode(&[0x66, 0x48, 0x63, 0xc1]).operation,
        Operation::Extend {
            destination: Register::Gpr(0),
            source: Value::Register(Register::Gpr(1)),
            from: Width::Word,
            to: Width::Double,
            signed: true,
        }
    );
    let Operation::Load {
        width, extension, ..
    } = decode(&[0x66, 0x48, 0x63, 0x01]).operation
    else {
        panic!("REX.W-priority load")
    };
    assert_eq!(
        (width, extension),
        (Width::Word, LoadExtension::Sign(Width::Double))
    );
}
