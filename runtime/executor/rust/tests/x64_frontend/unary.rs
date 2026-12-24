//! 非锁定一元整数操作的译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn register_and_memory_forms_decode_all_widths() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
        (&[][..], Width::Byte),
    ] {
        for (kind, register_modrm) in [
            (UnaryKind::Inc, 0xc3),
            (UnaryKind::Dec, 0xcb),
            (UnaryKind::Not, 0xd3),
            (UnaryKind::Neg, 0xdb),
        ] {
            for memory in [false, true] {
                let mut bytes = prefix.to_vec();
                bytes.extend([
                    match kind {
                        UnaryKind::Inc | UnaryKind::Dec if width == Width::Byte => 0xfe,
                        UnaryKind::Inc | UnaryKind::Dec => 0xff,
                        _ if width == Width::Byte => 0xf6,
                        _ => 0xf7,
                    },
                    if memory {
                        match kind {
                            UnaryKind::Inc => 0x01,
                            UnaryKind::Dec => 0x09,
                            UnaryKind::Not => 0x11,
                            UnaryKind::Neg => 0x19,
                        }
                    } else {
                        register_modrm
                    },
                ]);
                let instruction =
                    frontend::decode(Isa::X64, &bytes, 0x5000, A64Features::new(false, false))
                        .unwrap();
                assert_eq!(instruction.next_pc(), 0x5000 + bytes.len() as u64);
                assert_eq!(
                    instruction.operation,
                    Operation::X64Unary {
                        kind,
                        destination: if memory {
                            Operand::Memory(Address {
                                base: Value::Register(Register::Gpr(1)),
                                index: None,
                                displacement: 0,
                                address_width: AddressWidth::Bits64,
                                segment: None,
                            })
                        } else {
                            Operand::Value(Value::Register(Register::Gpr(3)))
                        },
                        width,
                    }
                );
            }
        }
    }
}
