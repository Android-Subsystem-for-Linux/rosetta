//! 普通栈指令的独立编码、有效宽度与取码边界；不将译码器展示宽度当作架构语义。
use shim::{
    frontend::{self, DecodeError},
    ir::*,
    source::Isa,
    target::A64Features,
};

const PC: u64 = 0x1234_5678_1003;

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false))
        .unwrap_or_else(|error| panic!("bytes={bytes:02x?}: {error}"))
}

fn stack(bytes: &[u8], operand: Operand, width: Width, push: bool) {
    let instruction = decode(bytes);
    assert_eq!(usize::from(instruction.length), bytes.len(), "{bytes:02x?}");
    let expected = if push {
        Operation::X64Push {
            source: operand,
            width,
        }
    } else {
        Operation::X64Pop {
            destination: operand,
            width,
        }
    };
    assert_eq!(instruction.operation, expected, "{bytes:02x?}");
}

#[test]
fn flags_stack_forms_use_only_the_effective_operand_size() {
    for (prefix, width) in [
        (&[][..], Width::Double),
        (&[0x66][..], Width::Half),
        (&[0x67][..], Width::Double),
        (&[0x48][..], Width::Double),
        (&[0x66, 0x48][..], Width::Double),
        (&[0x48, 0x66][..], Width::Half),
    ] {
        for (opcode, push) in [(0x9c, true), (0x9d, false)] {
            let mut bytes = prefix.to_vec();
            bytes.push(opcode);
            let instruction = decode(&bytes);
            assert_eq!(usize::from(instruction.length), bytes.len());
            let expected = if push {
                Operation::X64PushFlags { width }
            } else {
                Operation::X64PopFlags { width }
            };
            assert_eq!(instruction.operation, expected, "{bytes:02x?}");
        }
    }
}

#[test]
fn short_register_forms_use_effective_stack_width_and_rex_b_identity() {
    let prefixes: &[(&[u8], Width, u8)] = &[
        (&[], Width::Double, 0),
        (&[0x66], Width::Half, 0),
        (&[0x67], Width::Double, 0),
        (&[0x66, 0x67], Width::Half, 0),
        (&[0x40], Width::Double, 0),
        (&[0x48], Width::Double, 0),
        (&[0x66, 0x40], Width::Half, 0),
        (&[0x66, 0x48], Width::Double, 0),
        (&[0x48, 0x66], Width::Half, 0),
        (&[0x66, 0x48, 0x67], Width::Half, 0),
        (&[0x66, 0x67, 0x48], Width::Double, 0),
        (&[0x64], Width::Double, 0),
        (&[0x65, 0x66], Width::Half, 0),
        (&[0x41], Width::Double, 8),
        (&[0x66, 0x41], Width::Half, 8),
        (&[0x66, 0x49], Width::Double, 8),
        (&[0x66, 0x4f], Width::Double, 8),
        (&[0x66, 0x49, 0x64], Width::Half, 0),
        (&[0x48, 0x66, 0x49], Width::Double, 8),
        (&[0x49, 0x67, 0x66], Width::Half, 0),
    ];
    for &(prefix, width, bank) in prefixes {
        for register in 0..8 {
            for (opcode, push) in [(0x50, true), (0x58, false)] {
                let mut bytes = prefix.to_vec();
                bytes.push(opcode + register);
                stack(
                    &bytes,
                    Operand::Value(Value::Register(Register::Gpr(bank + register))),
                    width,
                    push,
                );
            }
        }
    }
}

#[test]
fn modrm_register_forms_do_not_import_the_decoders_default_dword_size() {
    for (prefix, width, bank) in [
        (&[][..], Width::Double, 0),
        (&[0x66][..], Width::Half, 0),
        (&[0x66, 0x48][..], Width::Double, 0),
        (&[0x66, 0x41][..], Width::Half, 8),
        (&[0x67, 0x4d][..], Width::Double, 8),
        (&[0x4d, 0x67][..], Width::Double, 0),
    ] {
        for register in 0..8 {
            for (opcode, modrm, push) in [(0xff, 0xf0, true), (0x8f, 0xc0, false)] {
                let mut bytes = prefix.to_vec();
                bytes.extend([opcode, modrm | register]);
                stack(
                    &bytes,
                    Operand::Value(Value::Register(Register::Gpr(bank + register))),
                    width,
                    push,
                );
            }
        }
    }
}

struct Immediate {
    bytes: &'static [u8],
    width: Width,
    value: u64,
}

const IMMEDIATES: &[Immediate] = &[
    Immediate {
        bytes: &[0x6a, 0x7f],
        width: Width::Double,
        value: 127,
    },
    Immediate {
        bytes: &[0x6a, 0x80],
        width: Width::Double,
        value: (-128i64) as u64,
    },
    Immediate {
        bytes: &[0x66, 0x6a, 0x80],
        width: Width::Half,
        value: (-128i64) as u64,
    },
    Immediate {
        bytes: &[0x66, 0x48, 0x6a, 0xff],
        width: Width::Double,
        value: u64::MAX,
    },
    Immediate {
        bytes: &[0x68, 0xff, 0xff, 0xff, 0x7f],
        width: Width::Double,
        value: 0x7fff_ffff,
    },
    Immediate {
        bytes: &[0x68, 0, 0, 0, 0x80],
        width: Width::Double,
        value: 0xffff_ffff_8000_0000,
    },
    Immediate {
        bytes: &[0x66, 0x68, 0, 0x80],
        width: Width::Half,
        value: 0xffff_ffff_ffff_8000,
    },
    Immediate {
        bytes: &[0x66, 0x48, 0x68, 0x34, 0x12, 0x78, 0x56],
        width: Width::Double,
        value: 0x5678_1234,
    },
    Immediate {
        bytes: &[0x48, 0x66, 0x68, 0x34, 0x12],
        width: Width::Half,
        value: 0x1234,
    },
    Immediate {
        bytes: &[0x66, 0x40, 0x68, 0xff, 0xff],
        width: Width::Half,
        value: u64::MAX,
    },
    Immediate {
        bytes: &[0x66, 0x48, 0x67, 0x68, 0x34, 0x12],
        width: Width::Half,
        value: 0x1234,
    },
    Immediate {
        bytes: &[0x66, 0x67, 0x48, 0x68, 0, 0, 0, 0x80],
        width: Width::Double,
        value: 0xffff_ffff_8000_0000,
    },
    Immediate {
        bytes: &[0x64, 0x66, 0x48, 0x68, 0xff, 0xff, 0xff, 0xff],
        width: Width::Double,
        value: u64::MAX,
    },
];

#[test]
fn immediate_lengths_and_sign_extension_follow_the_effective_operand_size() {
    for case in IMMEDIATES {
        stack(
            case.bytes,
            Operand::Value(Value::Immediate(case.value)),
            case.width,
            true,
        );
        let mut adjacent = case.bytes.to_vec();
        adjacent.extend([0x90; 8]);
        let instruction = decode(&adjacent);
        assert_eq!(usize::from(instruction.length), case.bytes.len());
        assert_eq!(instruction.next_pc(), PC + case.bytes.len() as u64);
        assert_eq!(
            decode(&adjacent[case.bytes.len()..]).operation,
            Operation::Nop
        );
        for end in 0..case.bytes.len() {
            assert!(
                matches!(
                    frontend::decode(
                        Isa::X64,
                        &case.bytes[..end],
                        PC,
                        A64Features::new(false, false)
                    ),
                    Err(DecodeError::Truncated { .. })
                ),
                "bytes={:02x?} end={end}",
                case.bytes
            );
        }
    }
}

#[test]
fn explicit_memory_stack_operands_keep_old_effective_address_inputs() {
    for (prefix, width, address32, segment) in [
        (&[][..], Width::Double, false, None),
        (&[0x66][..], Width::Half, false, None),
        (&[0x66, 0x48][..], Width::Double, false, None),
        (&[0x67][..], Width::Double, true, None),
        (&[0x64, 0x67, 0x66][..], Width::Half, true, Some(Tls::Fs)),
        (
            &[0x65, 0x66, 0x67, 0x48][..],
            Width::Double,
            true,
            Some(Tls::Gs),
        ),
    ] {
        for (opcode, modrm, push) in [(0xff, 0x74, true), (0x8f, 0x44, false)] {
            let mut bytes = prefix.to_vec();
            bytes.extend([opcode, modrm, 0x24, 0xf8]);
            stack(
                &bytes,
                Operand::Memory(Address {
                    base: Value::Register(Register::Gpr(4)),
                    index: None,
                    displacement: -8,
                    address_width: if address32 {
                        AddressWidth::Bits32
                    } else {
                        AddressWidth::Bits64
                    },
                    segment,
                }),
                width,
                push,
            );
        }
    }
}

#[test]
fn rip_relative_and_sib_addresses_use_full_instruction_length_and_actual_prefixes() {
    for (prefix, width, address32, segment) in [
        (&[][..], Width::Double, false, None),
        (&[0x66, 0x48][..], Width::Double, false, None),
        (&[0x64, 0x67, 0x66][..], Width::Half, true, Some(Tls::Fs)),
    ] {
        for (opcode, modrm, push) in [(0xff, 0x35, true), (0x8f, 0x05, false)] {
            let mut bytes = prefix.to_vec();
            bytes.extend([opcode, modrm, 0xf0, 0xff, 0xff, 0xff]);
            stack(
                &bytes,
                Operand::Memory(Address {
                    base: Value::GuestPc(PC + bytes.len() as u64),
                    index: None,
                    displacement: -16,
                    address_width: if address32 {
                        AddressWidth::Bits32
                    } else {
                        AddressWidth::Bits64
                    },
                    segment,
                }),
                width,
                push,
            );
        }
    }
    for (prefix, width, segment) in [
        (&[0x64, 0x67, 0x66, 0x4b][..], Width::Double, Tls::Fs),
        (&[0x65, 0x66, 0x67, 0x43][..], Width::Half, Tls::Gs),
    ] {
        for (opcode, modrm, push) in [(0xff, 0x74, true), (0x8f, 0x44, false)] {
            let mut bytes = prefix.to_vec();
            bytes.extend([opcode, modrm, 0xd5, 0xf0]);
            stack(
                &bytes,
                Operand::Memory(Address {
                    base: Value::Register(Register::Gpr(13)),
                    index: Some(AddressIndex {
                        register: Register::Gpr(10),
                        extend: Extend::Lsl,
                        shift: 3,
                    }),
                    displacement: -16,
                    address_width: AddressWidth::Bits32,
                    segment: Some(segment),
                }),
                width,
                push,
            );
        }
    }
}

#[test]
fn displacement_only_sib_sign_extends_only_in_sixty_four_bit_address_mode() {
    for (prefix, address32, displacement) in
        [(&[][..], false, -16), (&[0x67][..], true, 0xffff_fff0)]
    {
        for (opcode, modrm, push) in [(0xff, 0x34, true), (0x8f, 0x04, false)] {
            let mut bytes = prefix.to_vec();
            bytes.extend([opcode, modrm, 0x25, 0xf0, 0xff, 0xff, 0xff]);
            stack(
                &bytes,
                Operand::Memory(Address {
                    base: Value::Immediate(0),
                    index: None,
                    displacement,
                    address_width: if address32 {
                        AddressWidth::Bits32
                    } else {
                        AddressWidth::Bits64
                    },
                    segment: None,
                }),
                Width::Double,
                push,
            );
        }
    }
    let instruction = decode(&[0x48, 0xa1, 0xf0, 0xff, 0xff, 0xff, 0, 0, 0, 0]);
    let Operation::Load {
        address: MemoryAddress::Offset(address),
        ..
    } = instruction.operation
    else {
        panic!("MOV moffs64");
    };
    assert_eq!(address.displacement, 0xffff_fff0);
    assert_eq!(address.address_width, AddressWidth::Bits64);
}

#[test]
fn leave_ignores_address_and_segment_prefixes_but_keeps_effective_operand_size() {
    for (prefix, width) in [
        (&[][..], Width::Double),
        (&[0x66][..], Width::Half),
        (&[0x67][..], Width::Double),
        (&[0x66, 0x67][..], Width::Half),
        (&[0x66, 0x48][..], Width::Double),
        (&[0x48, 0x66][..], Width::Half),
        (&[0x64, 0x67][..], Width::Double),
        (&[0x65, 0x66, 0x4f][..], Width::Double),
    ] {
        let mut bytes = prefix.to_vec();
        bytes.push(0xc9);
        let instruction = decode(&bytes);
        assert_eq!(usize::from(instruction.length), bytes.len());
        assert_eq!(instruction.operation, Operation::X64Leave { width });
    }
}

#[test]
fn stack_encodings_respect_the_fifteen_byte_instruction_limit() {
    for (prefix_count, tail) in [
        (12, &[0x68, 1, 0][..]),
        (9, &[0x48, 0x68, 1, 0, 0, 0][..]),
        (14, &[0x50][..]),
        (12, &[0x8f, 0x04, 0x24][..]),
    ] {
        let mut bytes = vec![0x66; prefix_count];
        bytes.extend(tail);
        assert_eq!(decode(&bytes).length, 15);
        bytes.insert(0, 0x66);
        assert!(
            matches!(
                frontend::decode(Isa::X64, &bytes, PC, A64Features::new(false, false)),
                Err(DecodeError::Invalid { .. })
            ),
            "{bytes:02x?}"
        );
    }
}

#[test]
fn memory_forms_require_only_their_actual_modrm_sib_and_displacement() {
    for bytes in [
        &[0xff, 0x34, 0x24][..],
        &[0x66, 0x48, 0xff, 0x74, 0x24, 0x80][..],
        &[0xff, 0x35, 0, 0, 0, 0][..],
        &[0x67, 0x8f, 0x84, 0x24, 0, 0, 0, 0][..],
    ] {
        assert_eq!(usize::from(decode(bytes).length), bytes.len());
        for end in 0..bytes.len() {
            assert!(
                matches!(
                    frontend::decode(Isa::X64, &bytes[..end], PC, A64Features::new(false, false)),
                    Err(DecodeError::Truncated { .. })
                ),
                "bytes={bytes:02x?} end={end}"
            );
        }
    }
}

#[test]
fn segment_lock_and_repeat_operations_are_not_ordinary_stack_operations() {
    for (bytes, expected) in [
        (
            &[0x0f, 0xa0][..],
            Operation::X86(X86Operation::PushSegment {
                segment: 4, // FS
                width: Width::Double,
            }),
        ),
        (
            &[0x0f, 0xa1],
            Operation::X86(X86Operation::PopSegment {
                segment: 4, // FS
                width: Width::Double,
            }),
        ),
        (
            &[0x0f, 0xa8],
            Operation::X86(X86Operation::PushSegment {
                segment: 5, // GS
                width: Width::Double,
            }),
        ),
        (
            &[0x0f, 0xa9],
            Operation::X86(X86Operation::PopSegment {
                segment: 5, // GS
                width: Width::Double,
            }),
        ),
    ] {
        assert_eq!(decode(bytes).operation, expected, "{bytes:02x?}");
    }
    for bytes in [
        &[0xf0, 0x50][..],
        &[0xf0, 0x8f, 0x04, 0x24],
        &[0xf3, 0x50],
        &[0xf2, 0x58],
        &[0xf3, 0xc9],
    ] {
        assert!(
            frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).is_err(),
            "{bytes:02x?}"
        );
    }
}
