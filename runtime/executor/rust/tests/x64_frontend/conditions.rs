//! SETcc/CMOVcc 的真实条件码、宽度和操作数形式。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x2000, A64Features::new(false, false)).unwrap()
}

#[test]
fn all_condition_codes_decode_for_set_and_cmov() {
    for condition in 0..16 {
        let set = decode(&[0x0f, 0x90 | condition, 0xc0]);
        assert_eq!(
            set.operation,
            Operation::X64Set {
                condition,
                destination: Operand::Value(Value::Register(Register::Gpr(0))),
            }
        );
        let cmov = decode(&[0x0f, 0x40 | condition, 0xc1]);
        assert_eq!(
            cmov.operation,
            Operation::X64Cmov {
                condition,
                destination: Register::Gpr(0),
                source: Operand::Value(Value::Register(Register::Gpr(1))),
                width: Width::Word,
            }
        );
    }
}

#[test]
fn widths_high_bytes_and_memory_keep_their_actual_meaning() {
    assert_eq!(
        decode(&[0x0f, 0x94, 0xc4]).operation,
        Operation::X64Set {
            condition: 4,
            destination: Operand::Value(Value::Register(Register::HighByte(0))),
        }
    );
    assert_eq!(
        decode(&[0x66, 0x0f, 0x44, 0xc1]).operation,
        Operation::X64Cmov {
            condition: 4,
            destination: Register::Gpr(0),
            source: Operand::Value(Value::Register(Register::Gpr(1))),
            width: Width::Half,
        }
    );
    assert_eq!(
        decode(&[0x48, 0x0f, 0x44, 0xc1]).operation,
        Operation::X64Cmov {
            condition: 4,
            destination: Register::Gpr(0),
            source: Operand::Value(Value::Register(Register::Gpr(1))),
            width: Width::Double,
        }
    );
    assert_eq!(
        decode(&[0x64, 0x0f, 0x94, 0x00]).operation,
        Operation::X64Set {
            condition: 4,
            destination: Operand::Memory(Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: Some(Tls::Fs),
            }),
        }
    );
    assert_eq!(
        decode(&[0x48, 0x0f, 0x44, 0x08]).operation,
        Operation::X64Cmov {
            condition: 4,
            destination: Register::Gpr(1),
            source: Operand::Memory(Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: None,
            }),
            width: Width::Double,
        }
    );
}
