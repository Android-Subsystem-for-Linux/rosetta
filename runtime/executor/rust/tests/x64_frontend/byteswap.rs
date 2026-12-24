//! BSWAP 与 MOVBE 的宽度和内存方向。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn bswap_decodes_word_and_double_only() {
    for (bytes, width) in [
        (&[0x0f, 0xcb][..], Width::Word),
        (&[0x48, 0x0f, 0xcb][..], Width::Double),
    ] {
        assert_eq!(
            frontend::decode(Isa::X64, bytes, 0x5800, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::X64Byteswap {
                destination: Register::Gpr(3),
                width,
            }
        );
    }
}

#[test]
fn movbe_decodes_both_memory_directions_and_widths() {
    for (prefix, width) in [
        (&[0x66][..], Width::Half),
        (&[][..], Width::Word),
        (&[0x48][..], Width::Double),
    ] {
        for (opcode, memory_first) in [(0xf0, false), (0xf1, true)] {
            let mut bytes = prefix.to_vec();
            bytes.extend([0x0f, 0x38, opcode, 0x01]);
            let memory = Operand::Memory(Address {
                base: Value::Register(Register::Gpr(1)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: None,
            });
            let register = Operand::Value(Value::Register(Register::Gpr(0)));
            assert_eq!(
                frontend::decode(Isa::X64, &bytes, 0x5800, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::X64Movbe {
                    destination: if memory_first { memory } else { register },
                    source: if memory_first { register } else { memory },
                    width,
                }
            );
        }
    }
}
