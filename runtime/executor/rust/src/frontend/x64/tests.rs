use super::{decode, decode_with_extra_length, redundant_prefix};
use crate::{ir::*, source::Isa};

#[test]
fn only_an_actual_duplicate_can_be_removed() {
    let mut duplicate = [0x66; 15];
    duplicate[14] = 0x50;
    assert_eq!(redundant_prefix(&duplicate, Isa::X64), Some(0));
    assert_eq!(redundant_prefix(&duplicate, Isa::X86), Some(0));
    let unique = [
        0x26, 0x2e, 0x36, 0x3e, 0x64, 0x65, 0x66, 0x67, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x50,
    ];
    assert_eq!(redundant_prefix(&unique, Isa::X64), None);
    assert_eq!(redundant_prefix(&unique, Isa::X86), None);
    assert_eq!(redundant_prefix(&[0x66; 16], Isa::X64), None);
}

#[test]
fn crc32_byte_opcode_keeps_byte_width_with_rex_w_and_operand_size_prefix() {
    let cases = [
        // F2 0F 38 F0 C1: crc32 eax, cl
        (
            &[0xf2, 0x0f, 0x38, 0xf0, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Byte,
        ),
        // F2 48 0F 38 F0 C1: crc32 rax, cl
        (
            &[0xf2, 0x48, 0x0f, 0x38, 0xf0, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Byte,
        ),
        // 66 F2 0F 38 F0 C1: crc32 eax, cl with 0x66 prefix
        (
            &[0x66, 0xf2, 0x0f, 0x38, 0xf0, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Byte,
        ),
        // F2 48 0F 38 F0 03: crc32 rax, byte ptr [rbx]
        (
            &[0xf2, 0x48, 0x0f, 0x38, 0xf0, 0x03][..],
            Operand::Memory(Address {
                base: Value::Register(Register::Gpr(3)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: None,
            }),
            Width::Byte,
        ),
        // F2 0F 38 F0 C4: crc32 eax, ah
        (
            &[0xf2, 0x0f, 0x38, 0xf0, 0xc4][..],
            Operand::Value(Value::Register(Register::HighByte(0))),
            Width::Byte,
        ),
        // F2 48 0F 38 F0 C4: crc32 rax, spl
        (
            &[0xf2, 0x48, 0x0f, 0x38, 0xf0, 0xc4][..],
            Operand::Value(Value::Register(Register::Gpr(4))),
            Width::Byte,
        ),
        // 66 F2 0F 38 F1 C1: crc32 eax, cx
        (
            &[0x66, 0xf2, 0x0f, 0x38, 0xf1, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Half,
        ),
        // F2 0F 38 F1 C1: crc32 eax, ecx
        (
            &[0xf2, 0x0f, 0x38, 0xf1, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Word,
        ),
        // F2 48 0F 38 F1 C1: crc32 rax, rcx
        (
            &[0xf2, 0x48, 0x0f, 0x38, 0xf1, 0xc1][..],
            Operand::Value(Value::Register(Register::Gpr(1))),
            Width::Double,
        ),
    ];
    for (bytes, source, width) in cases {
        let decoded = decode(bytes, 0x8000).unwrap();
        assert_eq!(
            decoded.operation,
            Operation::X64Crc32 {
                destination: Register::Gpr(0),
                source,
                width,
            },
            "bytes={bytes:02x?}"
        );
    }
}

#[test]
fn int_imm8_reports_decoded_length_including_extra_prefix_byte() {
    let plain = decode(&[0xcd, 0x80], 0x1000).unwrap();
    assert_eq!(plain.length, 2);
    assert_eq!(
        plain.operation,
        Operation::Exit {
            kind: ExitKind::X64Interrupt {
                vector: 0x80,
                length: 2,
            },
            target: Value::Immediate(0x1000),
            condition: None,
        }
    );

    let prefixed = decode_with_extra_length(Isa::X64, &[0xcd, 0x80], 0x1000, 1).unwrap();
    assert_eq!(prefixed.length, 3);
    assert_eq!(
        prefixed.operation,
        Operation::Exit {
            kind: ExitKind::X64Interrupt {
                vector: 0x80,
                length: 3,
            },
            target: Value::Immediate(0x1000),
            condition: None,
        }
    );
}
