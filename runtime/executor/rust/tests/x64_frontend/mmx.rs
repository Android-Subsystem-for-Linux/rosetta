use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

fn address() -> Address {
    Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    }
}

#[test]
fn moves_keep_mm_bank_width_and_direction() {
    assert_eq!(
        decode(&[0x0f, 0x6f, 0x03]),
        Operation::Mmx(MmxOperation::Load {
            destination: 0,
            source: Operand::Memory(address()),
            width: Width::Double,
        })
    );
    assert_eq!(
        decode(&[0x0f, 0x7f, 0x0b]),
        Operation::Mmx(MmxOperation::Store {
            destination: Operand::Memory(address()),
            source: 1,
            width: Width::Double,
        })
    );
    assert_eq!(
        decode(&[0x0f, 0x6e, 0xc0]),
        Operation::Mmx(MmxOperation::Load {
            destination: 0,
            source: Operand::Value(Value::Register(Register::Gpr(0))),
            width: Width::Word,
        })
    );
    assert_eq!(
        decode(&[0x0f, 0x7e, 0xc8]),
        Operation::Mmx(MmxOperation::Store {
            destination: Operand::Value(Value::Register(Register::Gpr(0))),
            source: 1,
            width: Width::Word,
        })
    );
    assert_eq!(
        decode(&[0x48, 0x0f, 0x7e, 0xc8]),
        Operation::Mmx(MmxOperation::Store {
            destination: Operand::Value(Value::Register(Register::Gpr(0))),
            source: 1,
            width: Width::Double,
        })
    );
    assert_eq!(
        decode(&[0x0f, 0x6f, 0xc1]),
        Operation::Mmx(MmxOperation::Move {
            destination: 0,
            source: 1,
        })
    );
}

#[test]
fn vector_operations_reuse_shared_descriptions_without_alignment_assumptions() {
    assert_eq!(
        decode(&[0x0f, 0x38, 0x00, 0xc1]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Binary {
            kind: VectorBinary::ShuffleBytes,
            destination: 0,
            left: 0,
            right: VectorSource::Register(1),
        }))
    );
    assert_eq!(
        decode(&[0x0f, 0x38, 0x00, 0x03]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Binary {
            kind: VectorBinary::ShuffleBytes,
            destination: 0,
            left: 0,
            right: VectorSource::Memory {
                address: address(),
                aligned: false,
            },
        }))
    );
    assert_eq!(
        decode(&[0x0f, 0xfc, 0xd3]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Binary {
            kind: VectorBinary::Add(Width::Byte),
            destination: 2,
            left: 2,
            right: VectorSource::Register(3),
        }))
    );
    assert_eq!(
        decode(&[0x0f, 0x70, 0xc1, 0x1b]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Shuffle {
            kind: VectorShuffle::LowWords,
            destination: 0,
            left: 0,
            source: VectorSource::Register(1),
            control: 0x1b,
        }))
    );
    assert_eq!(decode(&[0x0f, 0x77]), Operation::Mmx(MmxOperation::Empty));
}
