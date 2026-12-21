use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn crc32_widths_are_derived_from_encoding() {
    for (bytes, width) in [
        (&[0xf2, 0x0f, 0x38, 0xf0, 0xc1][..], Width::Byte),
        (&[0x66, 0xf2, 0x0f, 0x38, 0xf1, 0xc1][..], Width::Half),
        (&[0xf2, 0x0f, 0x38, 0xf1, 0xc1][..], Width::Word),
        (&[0xf2, 0x48, 0x0f, 0x38, 0xf1, 0xc1][..], Width::Double),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X64Crc32 {
                destination: Register::Gpr(0),
                source: Operand::Value(Value::Register(Register::Gpr(1))),
                width,
            }
        );
    }
}
