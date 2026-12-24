use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn extract_width_and_lane_are_preserved() {
    for (bytes, width, lane) in [
        (&[0x66, 0x0f, 0x3a, 0x14, 0xc1, 0x02][..], Width::Byte, 2),
        (&[0x66, 0x0f, 0x3a, 0x15, 0xc1, 0x03][..], Width::Half, 3),
        (&[0x66, 0x0f, 0x3a, 0x16, 0xc1, 0x01][..], Width::Word, 1),
        (
            &[0x66, 0x48, 0x0f, 0x3a, 0x16, 0xc1, 0xff][..],
            Width::Double,
            1,
        ),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::Vector(VectorOp::ExtractGeneral {
                destination: Operand::Value(Value::Register(Register::Gpr(1))),
                source: 0,
                width,
                lane,
            })
        );
    }
}

#[test]
fn extract_memory_destination_keeps_address_and_width() {
    let address = Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    };
    assert_eq!(
        decode(&[0x66, 0x48, 0x0f, 0x3a, 0x16, 0x0b, 0x01]),
        Operation::Vector(VectorOp::ExtractGeneral {
            destination: Operand::Memory(address),
            source: 1,
            width: Width::Double,
            lane: 1,
        })
    );
}
