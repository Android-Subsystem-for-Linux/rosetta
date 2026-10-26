//! XCHG 的 ModRM、短形式、高字节与内存隐式 LOCK。
#[path = "support/atomic.rs"]
mod atomic_emission;

use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false)).unwrap()
}

#[test]
fn modrm_and_accumulator_forms_decode() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
    ] {
        for memory in [false, true] {
            for locked in [false, true] {
                if locked && !memory {
                    continue;
                }
                let mut bytes = Vec::new();
                if locked {
                    bytes.push(0xf0);
                }
                bytes.extend(prefix);
                bytes.extend([0x87, if memory { 0x13 } else { 0xd3 }]);
                assert_eq!(
                    decode(&bytes).operation,
                    Operation::X64Xchg {
                        destination: if memory {
                            Operand::Memory(Address {
                                base: Value::Register(Register::Gpr(3)),
                                index: None,
                                displacement: 0,
                                address32: false,
                                segment: None,
                            })
                        } else {
                            Operand::Value(Value::Register(Register::Gpr(3)))
                        },
                        source: Register::Gpr(2),
                        width,
                    }
                );
            }
        }
    }
    assert_eq!(
        decode(&[0x86, 0xe0]).operation,
        Operation::X64Xchg {
            destination: Operand::Value(Value::Register(Register::Gpr(0))),
            source: Register::HighByte(0),
            width: Width::Byte,
        }
    );
    for (bytes, source, width) in [
        (&[0x91][..], Register::Gpr(1), Width::Word),
        (&[0x66, 0x91][..], Register::Gpr(1), Width::Half),
        (&[0x48, 0x91][..], Register::Gpr(1), Width::Double),
        (&[0x41, 0x90][..], Register::Gpr(8), Width::Word),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::X64Xchg {
                destination: Operand::Value(Value::Register(Register::Gpr(0))),
                source,
                width,
            }
        );
    }
    assert_eq!(decode(&[0x90]).operation, Operation::Nop);
    assert!(
        frontend::decode(
            Isa::X64,
            &[0xf0, 0x87, 0xd3],
            0x8000,
            A64Features::new(false, false)
        )
        .is_err()
    );
}

#[test]
fn memory_has_implicit_lock_fences_but_register_has_none() {
    for lse in [false, true] {
        let features = A64Features::new(false, lse);
        let target = Target::new(features, features)
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48);
        let compile = |bytes: &[u8]| {
            Compiler::compile(
                Source::new(Isa::X64, 0x8000, bytes.to_vec()).unwrap(),
                target,
            )
            .unwrap()
        };
        let register = compile(&[0x87, 0xd3]);
        assert!(
            register
                .code()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|word| u32::from_le_bytes(*word) != 0xd503_3bbf)
        );
        for bytes in [&[0x87, 0x13][..], &[0xf0, 0x87, 0x13][..]] {
            atomic_emission::ordered_memory_updates(&compile(bytes));
        }
    }
}
