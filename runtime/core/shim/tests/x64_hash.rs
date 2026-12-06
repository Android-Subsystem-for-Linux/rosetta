use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn sha_operations_keep_family_third_input_and_immediate() {
    assert_eq!(
        decode(&[0x0f, 0x3a, 0xcc, 0xc1, 0x02]),
        Operation::Vector(VectorOp::Hash {
            kind: VectorHash::Sha1Rounds(2),
            destination: 0,
            left: 0,
            right: VectorSource::Register(1),
            third: None,
        })
    );
    for (opcode, kind) in [
        (0xc9, VectorHash::Sha1Message1),
        (0xca, VectorHash::Sha1Message2),
        (0xc8, VectorHash::Sha1NextE),
        (0xcc, VectorHash::Sha256Message1),
        (0xcd, VectorHash::Sha256Message2),
    ] {
        assert_eq!(
            decode(&[0x0f, 0x38, opcode, 0xc1]),
            Operation::Vector(VectorOp::Hash {
                kind,
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
                third: None,
            })
        );
    }
    assert_eq!(
        decode(&[0x0f, 0x38, 0xcb, 0xc1]),
        Operation::Vector(VectorOp::Hash {
            kind: VectorHash::Sha256Rounds2,
            destination: 0,
            left: 0,
            right: VectorSource::Register(1),
            third: Some(0),
        })
    );
}
