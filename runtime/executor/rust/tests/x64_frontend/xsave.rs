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
fn xsave_variants_keep_direction_and_rex_width() {
    for (bytes, restore, wide) in [
        (&[0x0f, 0xae, 0x23][..], false, false),
        (&[0x0f, 0xae, 0x2b][..], true, false),
        (&[0x48, 0x0f, 0xae, 0x23][..], false, true),
        (&[0x48, 0x0f, 0xae, 0x2b][..], true, true),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X64XState {
                restore,
                wide,
                address: address(),
            }
        );
    }
    assert_eq!(decode(&[0x0f, 0x01, 0xd0]), Operation::X64Xgetbv);
}
