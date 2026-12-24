//! MULX 的高低目的和隐含乘数译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn mulx_decodes_high_low_source_and_width() {
    for (bytes, width) in [
        (&[0xc4, 0xe2, 0x7b, 0xf6, 0xd3][..], Width::Word),
        (&[0xc4, 0xe2, 0xfb, 0xf6, 0xd3][..], Width::Double),
    ] {
        assert_eq!(
            frontend::decode(Isa::X64, bytes, 0x7800, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::X64Mulx {
                high: Register::Gpr(2),
                low: Register::Gpr(0),
                source: Operand::Value(Value::Register(Register::Gpr(3))),
                width,
            }
        );
    }
    assert_eq!(
        frontend::decode(
            Isa::X64,
            &[0xc4, 0xe2, 0xfb, 0xf6, 0x13],
            0x7800,
            A64Features::new(false, false),
        )
        .unwrap()
        .operation,
        Operation::X64Mulx {
            high: Register::Gpr(2),
            low: Register::Gpr(0),
            source: Operand::Memory(Address {
                base: Value::Register(Register::Gpr(3)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: None,
            }),
            width: Width::Double,
        }
    );
}
