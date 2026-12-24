//! 位计数指令及其 F3 前缀、位宽和内存源。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn encoding(kind: BitCountKind, width: Width, memory: bool) -> Vec<u8> {
    let mut bytes = match (kind, width) {
        (
            BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero,
            Width::Half,
        ) => vec![0x66, 0xf3],
        (
            BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero,
            Width::Double,
        ) => vec![0xf3, 0x48],
        (BitCountKind::Popcount | BitCountKind::LeadingZero | BitCountKind::TrailingZero, _) => {
            vec![0xf3]
        }
        (_, Width::Half) => vec![0x66],
        (_, Width::Double) => vec![0x48],
        _ => Vec::new(),
    };
    let opcode = match kind {
        BitCountKind::Popcount => 0xb8,
        BitCountKind::LeadingZero | BitCountKind::ScanBackward => 0xbd,
        BitCountKind::TrailingZero | BitCountKind::ScanForward => 0xbc,
    };
    bytes.extend([0x0f, opcode, if memory { 0x01 } else { 0xc3 }]);
    bytes
}

#[test]
fn all_families_decode_with_their_actual_prefixes() {
    for kind in [
        BitCountKind::Popcount,
        BitCountKind::LeadingZero,
        BitCountKind::TrailingZero,
        BitCountKind::ScanForward,
        BitCountKind::ScanBackward,
    ] {
        for width in [Width::Half, Width::Word, Width::Double] {
            for memory in [false, true] {
                let bytes = encoding(kind, width, memory);
                let instruction =
                    frontend::decode(Isa::X64, &bytes, 0x6000, A64Features::new(false, false))
                        .unwrap();
                assert_eq!(instruction.next_pc(), 0x6000 + bytes.len() as u64);
                assert_eq!(
                    instruction.operation,
                    Operation::X64BitCount {
                        kind,
                        destination: Register::Gpr(0),
                        source: if memory {
                            Operand::Memory(Address {
                                base: Value::Register(Register::Gpr(1)),
                                index: None,
                                displacement: 0,
                                address_width: AddressWidth::Bits64,
                                segment: None,
                            })
                        } else {
                            Operand::Value(Value::Register(Register::Gpr(3)))
                        },
                        width,
                    }
                );
            }
        }
    }
}
