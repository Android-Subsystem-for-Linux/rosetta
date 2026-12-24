//! ADC/SBB 的操作数位置、宽度和内存形式。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x5000, A64Features::new(false, false)).unwrap()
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

fn immediate(width: Width) -> Vec<u8> {
    match width {
        Width::Byte => vec![1],
        Width::Half => vec![1, 0],
        _ => vec![1, 0, 0, 0],
    }
}

#[test]
fn immediate_and_memory_forms_decode_adc_and_sbb() {
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        let group = if kind == CarryBinaryKind::Add { 2 } else { 3 };
        for (prefix, width, byte) in [
            (&[][..], Width::Word, false),
            (&[0x66][..], Width::Half, false),
            (&[0x48][..], Width::Double, false),
            (&[][..], Width::Byte, true),
        ] {
            let opcode = if byte { 0x80 } else { 0x81 };
            let mut register = prefix.to_vec();
            register.extend([opcode, (group << 3) | 0xc3]);
            register.extend(immediate(width));
            assert_eq!(
                decode(&register).operation,
                Operation::X64CarryBinary {
                    kind,
                    destination: Operand::Value(Value::Register(Register::Gpr(3))),
                    left: Operand::Value(Value::Register(Register::Gpr(3))),
                    right: Operand::Value(Value::Immediate(1)),
                    width,
                }
            );

            let mut destination = prefix.to_vec();
            destination.extend([opcode, (group << 3) | 0x03]);
            destination.extend(immediate(width));
            assert_eq!(
                decode(&destination).operation,
                Operation::X64CarryBinary {
                    kind,
                    destination: memory(),
                    left: memory(),
                    right: Operand::Value(Value::Immediate(1)),
                    width,
                }
            );

            let opcode = match (kind, byte) {
                (CarryBinaryKind::Add, true) => 0x12,
                (CarryBinaryKind::Add, false) => 0x13,
                (CarryBinaryKind::Subtract, true) => 0x1a,
                (CarryBinaryKind::Subtract, false) => 0x1b,
            };
            let mut source = prefix.to_vec();
            source.extend([opcode, 0x03]);
            assert_eq!(
                decode(&source).operation,
                Operation::X64CarryBinary {
                    kind,
                    destination: Operand::Value(Value::Register(Register::Gpr(0))),
                    left: Operand::Value(Value::Register(Register::Gpr(0))),
                    right: memory(),
                    width,
                }
            );
        }
    }
}
