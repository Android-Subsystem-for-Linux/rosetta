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
                        address_width: AddressWidth::Bits64,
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
                address_width: AddressWidth::Bits64,
                segment: None,
            },
            right: Value::Immediate(u64::MAX),
            width: Width::Double,
        }
    );
}

#[test]
fn known_binary_carry_capture_uses_the_nzcv_fast_path() {
    use shim::{
        backend::Compiler,
        source::Source,
        target::{Target, X64AddressWidth},
    };
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for (prefix, condition) in [(0x01, 3), (0x29, 2)] {
        let code = Compiler::compile(
            Source::new(Isa::X64, 0x8000, vec![prefix, 0xd3, 0xf0, 0x11, 0x13]).unwrap(),
            target,
        )
        .unwrap();
        let start = code
            .state_points()
            .iter()
            .find(|point| {
                point.pc == shim::recovery::Pc::Guest(0x8002)
                    && code.layouts()[point.layout as usize].preserve_deferred
            })
            .unwrap()
            .start as usize;
        let word = u32::from_le_bytes(code.code()[start..start + 4].try_into().unwrap());
        // CSET 是 CSINC 的两个输入均为 XZR 的别名；编码中的条件取反。
        assert_eq!(word & 0xffe0_0c00, 0x9a80_0400);
        assert_eq!((word >> 16) & 31, 31);
        assert_eq!((word >> 5) & 31, 31);
        assert_eq!(word & 31, 26);
        assert_eq!((word >> 12) & 15, condition);
    }
}
