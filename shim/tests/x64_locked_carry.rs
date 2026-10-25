//! LOCK ADC/SBB 的内存形式与立即数译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn locked_carry_decodes_only_for_memory() {
    for (opcode, kind) in [
        (0x11, CarryBinaryKind::Add),
        (0x19, CarryBinaryKind::Subtract),
    ] {
        for (prefix, width) in [
            (&[][..], Width::Word),
            (&[0x66][..], Width::Half),
            (&[0x48][..], Width::Double),
        ] {
            let mut bytes = vec![0xf0];
            bytes.extend(prefix);
            bytes.extend([opcode, 0x13]);
            assert_eq!(
                frontend::decode(Isa::X64, &bytes, 0x8000, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::X64LockedCarry {
                    kind,
                    address: Address {
                        base: Value::Register(Register::Gpr(3)),
                        index: None,
                        displacement: 0,
                        address32: false,
                        segment: None,
                    },
                    right: Value::Register(Register::Gpr(2)),
                    width,
                }
            );
            let modrm = bytes.len() - 1;
            bytes[modrm] = 0xd3;
            assert!(
                frontend::decode(Isa::X64, &bytes, 0x8000, A64Features::new(false, false)).is_err()
            );
        }
    }
    assert_eq!(
        frontend::decode(
            Isa::X64,
            &[0xf0, 0x48, 0x81, 0x13, 0xff, 0xff, 0xff, 0xff],
            0x8000,
            A64Features::new(false, false)
        )
        .unwrap()
        .operation,
        Operation::X64LockedCarry {
            kind: CarryBinaryKind::Add,
            address: Address {
                base: Value::Register(Register::Gpr(3)),
                index: None,
                displacement: 0,
                address32: false,
                segment: None,
            },
            right: Value::Immediate(u64::MAX),
            width: Width::Double,
        }
    );
}
