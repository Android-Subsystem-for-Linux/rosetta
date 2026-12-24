//! LOCK NOT/NEG/INC/DEC 的内存形式译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn locked_unary_decodes_only_for_memory() {
    for (modrm, kind) in [
        (0x13, UnaryKind::Not),
        (0x1b, UnaryKind::Neg),
        (0x03, UnaryKind::Inc),
        (0x0b, UnaryKind::Dec),
    ] {
        for (prefix, width) in [
            (&[][..], Width::Word),
            (&[0x66][..], Width::Half),
            (&[0x48][..], Width::Double),
        ] {
            let mut bytes = vec![0xf0];
            bytes.extend(prefix);
            let group = if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                0xff
            } else {
                0xf7
            };
            bytes.extend([group, modrm]);
            assert_eq!(
                frontend::decode(Isa::X64, &bytes, 0x8000, A64Features::new(false, false))
                    .unwrap_or_else(|error| panic!("{bytes:02x?}: {error:?}"))
                    .operation,
                Operation::X64LockedUnary {
                    kind,
                    address: Address {
                        base: Value::Register(Register::Gpr(3)),
                        index: None,
                        displacement: 0,
                        address_width: AddressWidth::Bits64,
                        segment: None,
                    },
                    width,
                }
            );
            let last = bytes.len() - 1;
            bytes[last] = modrm | 0xc0;
            assert!(
                frontend::decode(Isa::X64, &bytes, 0x8000, A64Features::new(false, false)).is_err()
            );
        }
    }
}
