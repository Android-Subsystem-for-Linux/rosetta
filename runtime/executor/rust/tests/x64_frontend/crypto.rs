use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn aes_rounds_keep_round_kind_direction_and_key_source() {
    for (opcode, kind) in [
        (0xdc, VectorCryptoBinary::Encrypt { last: false }),
        (0xdd, VectorCryptoBinary::Encrypt { last: true }),
        (0xde, VectorCryptoBinary::Decrypt { last: false }),
        (0xdf, VectorCryptoBinary::Decrypt { last: true }),
    ] {
        assert_eq!(
            decode(&[0x66, 0x0f, 0x38, opcode, 0xc1]),
            Operation::Vector(VectorOp::CryptoBinary {
                kind,
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
            })
        );
    }
    assert_eq!(
        decode(&[0x66, 0x0f, 0x38, 0xdb, 0xc1]),
        Operation::Vector(VectorOp::CryptoUnary {
            kind: VectorCryptoUnary::InverseMixColumns,
            destination: 0,
            source: VectorSource::Register(1),
        })
    );
    assert_eq!(
        decode(&[0x66, 0x0f, 0x3a, 0xdf, 0xc1, 0x04]),
        Operation::Vector(VectorOp::CryptoUnary {
            kind: VectorCryptoUnary::KeyGenAssist(4),
            destination: 0,
            source: VectorSource::Register(1),
        })
    );
}

#[test]
fn carryless_multiply_keeps_independent_lane_selection() {
    for (control, left_high, right_high) in [
        (0x00, false, false),
        (0x01, true, false),
        (0x10, false, true),
        (0x11, true, true),
        (0xff, true, true),
    ] {
        assert_eq!(
            decode(&[0x66, 0x0f, 0x3a, 0x44, 0xc1, control]),
            Operation::Vector(VectorOp::CryptoBinary {
                kind: VectorCryptoBinary::CarrylessMultiply {
                    left_high,
                    right_high,
                },
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
            })
        );
    }
}

#[test]
fn crypto_memory_sources_do_not_invent_alignment_faults() {
    let address = Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    };
    assert_eq!(
        decode(&[0x66, 0x0f, 0x38, 0xdb, 0x03]),
        Operation::Vector(VectorOp::CryptoUnary {
            kind: VectorCryptoUnary::InverseMixColumns,
            destination: 0,
            source: VectorSource::Memory {
                address,
                aligned: false,
            },
        })
    );
}
