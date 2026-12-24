//! 普通移位的方向、计数形式和位宽。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x3000, A64Features::new(false, false)).unwrap()
}

#[test]
fn immediate_and_cl_forms_decode_all_widths() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
        (&[][..], Width::Byte),
    ] {
        for (opcode, kind) in [
            (0xe0, ShiftKind::Left),
            (0xe8, ShiftKind::Right),
            (0xf8, ShiftKind::Arithmetic),
        ] {
            let (immediate_group, cl_group) = if width == Width::Byte {
                (0xc0, 0xd2)
            } else {
                (0xc1, 0xd3)
            };
            let mut immediate = prefix.to_vec();
            immediate.extend([immediate_group, opcode, 0x7f]);
            assert_eq!(
                decode(&immediate).operation,
                Operation::X64Shift {
                    kind,
                    destination: Operand::Value(Value::Register(Register::Gpr(0))),
                    count: Value::Immediate(0x7f),
                    width,
                }
            );
            let mut cl = prefix.to_vec();
            cl.extend([cl_group, opcode]);
            assert_eq!(
                decode(&cl).operation,
                Operation::X64Shift {
                    kind,
                    destination: Operand::Value(Value::Register(Register::Gpr(0))),
                    count: Value::Register(Register::Gpr(1)),
                    width,
                }
            );
        }
    }
}

#[test]
fn memory_forms_decode_all_widths_and_counts() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
        (&[][..], Width::Byte),
    ] {
        let (immediate_group, cl_group) = if width == Width::Byte {
            (0xc0, 0xd2)
        } else {
            (0xc1, 0xd3)
        };
        for (modrm, kind) in [
            (0x20, ShiftKind::Left),
            (0x28, ShiftKind::Right),
            (0x38, ShiftKind::Arithmetic),
        ] {
            let destination = Operand::Memory(Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: None,
            });
            let mut immediate = prefix.to_vec();
            immediate.extend([immediate_group, modrm, 0x7f]);
            assert_eq!(
                decode(&immediate).operation,
                Operation::X64Shift {
                    kind,
                    destination,
                    count: Value::Immediate(0x7f),
                    width,
                }
            );
            let mut cl = prefix.to_vec();
            cl.extend([cl_group, modrm]);
            assert_eq!(
                decode(&cl).operation,
                Operation::X64Shift {
                    kind,
                    destination,
                    count: Value::Register(Register::Gpr(1)),
                    width,
                }
            );
        }
    }
}

#[test]
fn implicit_one_forms_decode_for_registers_and_memory() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
        (&[][..], Width::Byte),
    ] {
        let group = if width == Width::Byte { 0xd0 } else { 0xd1 };
        for (register_modrm, kind) in [
            (0xe0, ShiftKind::Left),
            (0xe8, ShiftKind::Right),
            (0xf8, ShiftKind::Arithmetic),
        ] {
            for memory in [false, true] {
                let modrm = if memory {
                    register_modrm - 0xc0
                } else {
                    register_modrm
                };
                let mut bytes = prefix.to_vec();
                bytes.extend([group, modrm]);
                let destination = if memory {
                    Operand::Memory(Address {
                        base: Value::Register(Register::Gpr(0)),
                        index: None,
                        displacement: 0,
                        address_width: AddressWidth::Bits64,
                        segment: None,
                    })
                } else {
                    Operand::Value(Value::Register(Register::Gpr(0)))
                };
                let instruction = decode(&bytes);
                assert_eq!(instruction.next_pc(), 0x3000 + bytes.len() as u64);
                assert_eq!(
                    instruction.operation,
                    Operation::X64Shift {
                        kind,
                        destination,
                        count: Value::Immediate(1),
                        width,
                    }
                );
            }
        }
    }
}
