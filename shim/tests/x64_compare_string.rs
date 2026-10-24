//! CMPS/SCAS 的宽度、REPE/REPNE 和 address-size 译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x7000, A64Features::new(false, false)).unwrap()
}

#[test]
fn compare_string_forms_decode_repeat_and_address_size() {
    for (kind, byte, word) in [
        (CompareStringKind::Compare, 0xa6, 0xa7),
        (CompareStringKind::Scan, 0xae, 0xaf),
    ] {
        for (prefix, width, opcode) in [
            (&[][..], Width::Byte, byte),
            (&[0x66][..], Width::Half, word),
            (&[][..], Width::Word, word),
            (&[0x48][..], Width::Double, word),
        ] {
            for (repeat, marker) in [
                (None, 0),
                (Some(CompareRepeat::Equal), 0xf3),
                (Some(CompareRepeat::NotEqual), 0xf2),
            ] {
                for address32 in [false, true] {
                    let mut bytes = Vec::new();
                    if address32 {
                        bytes.push(0x67);
                    }
                    if marker != 0 {
                        bytes.push(marker);
                    }
                    bytes.extend(prefix);
                    bytes.push(opcode);
                    let instruction = decode(&bytes);
                    assert_eq!(instruction.next_pc(), 0x7000 + bytes.len() as u64);
                    assert_eq!(
                        instruction.operation,
                        Operation::X64CompareString {
                            kind,
                            repeat,
                            address32,
                            width
                        }
                    );
                }
            }
        }
    }
}
