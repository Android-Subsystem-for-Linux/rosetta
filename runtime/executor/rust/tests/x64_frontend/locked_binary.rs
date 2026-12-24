//! LOCK ADD/SUB/AND/OR/XOR 的内存译码和立即数规则。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false))
        .unwrap_or_else(|error| panic!("{bytes:02x?}: {error:?}"))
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
fn register_and_immediate_forms_decode_only_for_memory() {
    for (opcode, kind) in [
        (0x01, Binary::Add),
        (0x09, Binary::Or),
        (0x21, Binary::And),
        (0x29, Binary::Sub),
        (0x31, Binary::Xor),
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
                decode(&bytes).operation,
                Operation::X64LockedBinary {
                    kind,
                    address: address(),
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
    for (bytes, kind, width, right) in [
        (
            &[0xf0, 0x80, 0x03, 0xef][..],
            Binary::Add,
            Width::Byte,
            0xffff_ffff_ffff_ffef,
        ),
        (
            &[0xf0, 0x66, 0x81, 0x2b, 0xef, 0xbe][..],
            Binary::Sub,
            Width::Half,
            0xffff_ffff_ffff_beef,
        ),
        (
            &[0xf0, 0x81, 0x23, 0xef, 0xbe, 0xad, 0xde][..],
            Binary::And,
            Width::Word,
            0xffff_ffff_dead_beef,
        ),
        (
            &[0xf0, 0x48, 0x81, 0x0b, 0xef, 0xbe, 0xad, 0xde][..],
            Binary::Or,
            Width::Double,
            0xffff_ffff_dead_beef,
        ),
        (
            &[0xf0, 0x48, 0x83, 0x33, 0xff][..],
            Binary::Xor,
            Width::Double,
            u64::MAX,
        ),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::X64LockedBinary {
                kind,
                address: address(),
                right: Value::Immediate(right),
                width,
            }
        );
    }
}
