//! BT/BTS/BTR/BTC 的寄存器、内存、立即数和 LOCK 译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false)).unwrap()
}

#[test]
fn bit_test_forms_decode_width_offset_and_lock() {
    for (opcode, kind) in [
        (0xa3, BitTestKind::Test),
        (0xab, BitTestKind::Set),
        (0xb3, BitTestKind::Reset),
        (0xbb, BitTestKind::Complement),
    ] {
        for (prefix, width) in [
            (&[][..], Width::Word),
            (&[0x66][..], Width::Half),
            (&[0x48][..], Width::Double),
        ] {
            for memory in [false, true] {
                for locked in [false, true] {
                    if locked && (!memory || kind == BitTestKind::Test) {
                        continue;
                    }
                    let mut bytes = Vec::new();
                    if locked {
                        bytes.push(0xf0);
                    }
                    bytes.extend(prefix);
                    bytes.extend([0x0f, opcode, if memory { 0x13 } else { 0xd3 }]);
                    assert_eq!(
                        decode(&bytes).operation,
                        Operation::X64BitTest {
                            kind,
                            destination: if memory {
                                Operand::Memory(Address {
                                    base: Value::Register(Register::Gpr(3)),
                                    index: None,
                                    displacement: 0,
                                    address_width: AddressWidth::Bits64,
                                    segment: None,
                                })
                            } else {
                                Operand::Value(Value::Register(Register::Gpr(3)))
                            },
                            offset: Value::Register(Register::Gpr(2)),
                            width,
                            locked,
                        }
                    );
                }
            }
        }
    }
    for (modrm, kind) in [
        (0x23, BitTestKind::Test),
        (0x2b, BitTestKind::Set),
        (0x33, BitTestKind::Reset),
        (0x3b, BitTestKind::Complement),
    ] {
        assert_eq!(
            decode(&[0x0f, 0xba, modrm, 0xff]).operation,
            Operation::X64BitTest {
                kind,
                destination: Operand::Memory(Address {
                    base: Value::Register(Register::Gpr(3)),
                    index: None,
                    displacement: 0,
                    address_width: AddressWidth::Bits64,
                    segment: None,
                }),
                offset: Value::Immediate(u64::MAX),
                width: Width::Word,
                locked: false,
            }
        );
    }
    assert!(
        frontend::decode(
            Isa::X64,
            &[0xf0, 0x0f, 0xa3, 0x13],
            0x8000,
            A64Features::new(false, false)
        )
        .is_err()
    );
    assert!(
        frontend::decode(
            Isa::X64,
            &[0xf0, 0x0f, 0xab, 0xd3],
            0x8000,
            A64Features::new(false, false)
        )
        .is_err()
    );
}
