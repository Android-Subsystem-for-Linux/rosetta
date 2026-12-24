//! SHLD/SHRD 的方向、源寄存器、位宽和计数形式。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x6000, A64Features::new(false, false)).unwrap()
}

fn memory() -> Operand {
    Operand::Memory(Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    })
}

#[test]
fn all_double_shift_forms_decode_source_destination_and_count() {
    for (kind, immediate_opcode, cl_opcode) in [
        (DoubleShiftKind::Left, 0xa4, 0xa5),
        (DoubleShiftKind::Right, 0xac, 0xad),
    ] {
        for (prefix, width) in [
            (&[0x66][..], Width::Half),
            (&[][..], Width::Word),
            (&[0x48][..], Width::Double),
        ] {
            for memory_form in [false, true] {
                for cl in [false, true] {
                    let mut bytes = prefix.to_vec();
                    bytes.extend([
                        0x0f,
                        if cl { cl_opcode } else { immediate_opcode },
                        if memory_form { 0x03 } else { 0xc3 },
                    ]);
                    if !cl {
                        bytes.push(0x3f);
                    }
                    let instruction = decode(&bytes);
                    assert_eq!(instruction.next_pc(), 0x6000 + bytes.len() as u64);
                    assert_eq!(
                        instruction.operation,
                        Operation::X64DoubleShift {
                            kind,
                            destination: if memory_form {
                                memory()
                            } else {
                                Operand::Value(Value::Register(Register::Gpr(3)))
                            },
                            source: Register::Gpr(0),
                            count: if cl {
                                Value::Register(Register::Gpr(1))
                            } else {
                                Value::Immediate(0x3f)
                            },
                            width,
                        },
                        "{kind:?} {width:?} memory={memory_form} cl={cl}"
                    );
                }
            }
        }
    }
}
