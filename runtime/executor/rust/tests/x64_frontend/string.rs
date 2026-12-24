//! MOVS/STOS/LODS 的宽度、REP 和 address-size 译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x7000, A64Features::new(false, false)).unwrap()
}

#[test]
fn string_forms_decode_width_repeat_and_address_size() {
    for (kind, byte, word) in [
        (StringKind::Move, 0xa4, 0xa5),
        (StringKind::Store, 0xaa, 0xab),
        (StringKind::Load, 0xac, 0xad),
    ] {
        for (prefix, width, opcode) in [
            (&[][..], Width::Byte, byte),
            (&[0x66][..], Width::Half, word),
            (&[][..], Width::Word, word),
            (&[0x48][..], Width::Double, word),
        ] {
            for repeat in [false, true] {
                for address32 in [false, true] {
                    let mut bytes = Vec::new();
                    if address32 {
                        bytes.push(0x67);
                    }
                    if repeat {
                        bytes.push(0xf3);
                    }
                    bytes.extend(prefix);
                    bytes.push(opcode);
                    let instruction = decode(&bytes);
                    assert_eq!(instruction.next_pc(), 0x7000 + bytes.len() as u64);
                    assert_eq!(
                        instruction.operation,
                        Operation::X64String {
                            kind,
                            repeat,
                            address_width: if address32 {
                                AddressWidth::Bits32
                            } else {
                                AddressWidth::Bits64
                            },
                            source_segment: None,
                            width
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn repnz_and_lock_are_not_silently_accepted_as_string_rep() {
    assert!(
        frontend::decode(
            Isa::X64,
            &[0xf2, 0xa4],
            0x7000,
            A64Features::new(false, false)
        )
        .is_err()
    );
    assert!(
        frontend::decode(
            Isa::X64,
            &[0xf0, 0xa4],
            0x7000,
            A64Features::new(false, false)
        )
        .is_err()
    );
}

#[test]
fn source_segment_override_is_preserved_and_destination_override_is_ignored() {
    for opcode in [0xa4, 0xac] {
        let plain = decode(&[opcode]).operation;
        let fs = decode(&[0x64, opcode]).operation;
        let gs = decode(&[0x65, opcode]).operation;
        assert_ne!(fs, plain, "opcode={opcode:#x}: FS source was lost");
        assert_ne!(gs, plain, "opcode={opcode:#x}: GS source was lost");
        assert_ne!(fs, gs, "opcode={opcode:#x}: FS and GS are different bases");
    }
    for segment in [0x64, 0x65] {
        assert_eq!(
            decode(&[segment, 0xaa]).operation,
            decode(&[0xaa]).operation
        );
    }
}
