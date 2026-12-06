//! XADD/CMPXCHG 的操作数、宽度和 LOCK 译码。
#[path = "support/atomic.rs"]
mod atomic_emission;

use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false)).unwrap()
}

fn memory() -> Operand {
    Operand::Memory(Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address32: false,
        segment: None,
    })
}

#[test]
fn atomic_forms_decode_width_and_lock() {
    for (xadd, _) in [(true, 0xc0), (true, 0xc1), (false, 0xb0), (false, 0xb1)] {
        for (prefix, width, byte) in [
            (&[][..], Width::Word, false),
            (&[0x66][..], Width::Half, false),
            (&[0x48][..], Width::Double, false),
            (&[][..], Width::Byte, true),
        ] {
            let opcode = match (xadd, byte) {
                (true, true) => 0xc0,
                (true, false) => 0xc1,
                (false, true) => 0xb0,
                (false, false) => 0xb1,
            };
            for memory_form in [false, true] {
                for locked in [false, true] {
                    if locked && !memory_form {
                        continue;
                    }
                    let mut bytes = Vec::new();
                    if locked {
                        bytes.push(0xf0);
                    }
                    bytes.extend(prefix);
                    bytes.extend([0x0f, opcode, if memory_form { 0x13 } else { 0xd3 }]);
                    let instruction = decode(&bytes);
                    let destination = if memory_form {
                        memory()
                    } else {
                        Operand::Value(Value::Register(Register::Gpr(3)))
                    };
                    if xadd {
                        assert_eq!(
                            instruction.operation,
                            Operation::X64Xadd {
                                destination,
                                source: Register::Gpr(2),
                                width,
                                locked
                            }
                        );
                    } else {
                        assert_eq!(
                            instruction.operation,
                            Operation::X64Cmpxchg {
                                destination,
                                source: Register::Gpr(2),
                                width,
                                locked
                            }
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn lock_on_a_register_destination_is_rejected() {
    for opcode in [0xc1, 0xb1] {
        assert!(
            frontend::decode(
                Isa::X64,
                &[0xf0, 0x0f, opcode, 0xd3],
                0x8000,
                A64Features::new(false, false)
            )
            .is_err()
        );
    }
}

#[test]
fn lock_places_fences_before_access_and_after_every_commit_primitive() {
    use shim::{
        backend::Compiler,
        source::Source,
        target::{Target, X64AddressWidth},
    };
    for lse in [false, true] {
        for opcode in [0xc1, 0xb1] {
            let features = A64Features::new(false, lse);
            let target = Target::new(features, features)
                .unwrap()
                .with_x64_address_width(X64AddressWidth::Bits48);
            let artifact = Compiler::compile(
                Source::new(Isa::X64, 0x8000, vec![0xf0, 0x0f, opcode, 0x13]).unwrap(),
                target,
            )
            .unwrap();
            atomic_emission::ordered_memory_updates(&artifact);
        }
    }
}
