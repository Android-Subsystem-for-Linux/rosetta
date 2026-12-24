//! BMI VEX 操作数顺序与真实编码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn andn_keeps_vvvv_first_source_and_modrm_second_source_separate() {
    for (bytes, width) in [
        (&[0xc4, 0xe2, 0x70, 0xf2, 0xc3][..], Width::Word),
        (&[0xc4, 0xe2, 0xf0, 0xf2, 0xc3][..], Width::Double),
    ] {
        assert_eq!(
            frontend::decode(Isa::X64, bytes, 0x6800, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::X64Bmi {
                kind: BmiKind::Andn,
                destination: Register::Gpr(0),
                first: Some(Register::Gpr(1)),
                source: Operand::Value(Value::Register(Register::Gpr(3))),
                width,
            }
        );
    }
    assert_eq!(
        frontend::decode(
            Isa::X64,
            &[0xc4, 0xe2, 0xf0, 0xf2, 0x03],
            0x6800,
            A64Features::new(false, false),
        )
        .unwrap()
        .operation,
        Operation::X64Bmi {
            kind: BmiKind::Andn,
            destination: Register::Gpr(0),
            first: Some(Register::Gpr(1)),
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

#[test]
fn bls_families_decode_register_and_memory_sources() {
    for (kind, modrm) in [
        (BmiKind::Blsi, 0xd9),
        (BmiKind::BlsMask, 0xd1),
        (BmiKind::BlsReset, 0xc9),
    ] {
        for (vex, width) in [(0x78, Width::Word), (0xf8, Width::Double)] {
            let bytes = [0xc4, 0xe2, vex, 0xf3, modrm];
            assert_eq!(
                frontend::decode(Isa::X64, &bytes, 0x6800, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::X64Bmi {
                    kind,
                    destination: Register::Gpr(0),
                    first: None,
                    source: Operand::Value(Value::Register(Register::Gpr(1))),
                    width,
                }
            );
        }
        let bytes = [0xc4, 0xe2, 0xf8, 0xf3, modrm - 0xc0];
        assert_eq!(
            frontend::decode(Isa::X64, &bytes, 0x6800, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::X64Bmi {
                kind,
                destination: Register::Gpr(0),
                first: None,
                source: Operand::Memory(Address {
                    base: Value::Register(Register::Gpr(1)),
                    index: None,
                    displacement: 0,
                    address_width: AddressWidth::Bits64,
                    segment: None,
                }),
                width: Width::Double,
            }
        );
    }
}
