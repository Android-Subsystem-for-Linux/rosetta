use super::*;

#[test]
fn products_keep_signedness_width_even_lane_selection_and_real_memory_source() {
    for (opcode, kind) in [
        (0xd5, VectorMultiply::Low16),
        (0x3840, VectorMultiply::Low32),
        (0xe5, VectorMultiply::HighSigned16),
        (0xe4, VectorMultiply::HighUnsigned16),
        (0x3828, VectorMultiply::EvenSigned32),
        (0xf4, VectorMultiply::EvenUnsigned32),
        (0xf5, VectorMultiply::PairAddSigned16),
        (0x380b, VectorMultiply::RoundedHighSigned16),
        (0x3804, VectorMultiply::PairAddUnsignedSigned8Saturating),
    ] {
        for destination in 0..16 {
            for source in 0..16 {
                assert_eq!(
                    decode(&bytes(Some(0x66), opcode, destination, source, false)),
                    Operation::Vector(VectorOp::Binary {
                        kind: VectorBinary::Multiply(kind),
                        destination,
                        left: destination,
                        right: VectorSource::Register(source)
                    })
                );
            }
            assert!(
                matches!(decode(&bytes(Some(0x66), opcode, destination, 3, true)),
                Operation::Vector(VectorOp::Binary { kind: VectorBinary::Multiply(actual), right: VectorSource::Memory { aligned: true, .. }, .. }) if actual == kind)
            );
        }
    }
    assert_eq!(
        decode(&[0x0f, 0xd5, 0xc1]),
        Operation::Mmx(MmxOperation::Vector(VectorOp::Binary {
            kind: VectorBinary::Multiply(VectorMultiply::Low16),
            destination: 0,
            left: 0,
            right: VectorSource::Register(1),
        }))
    );
    assert_eq!(
        decode(&[0xc5, 0xf9, 0xd5, 0xc1]),
        Operation::Vex {
            operation: VectorOp::Binary {
                kind: VectorBinary::Multiply(VectorMultiply::Low16),
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
            },
            wide: false,
        }
    );
    assert!(frontend::x64::decode(&[0xf0, 0x66, 0x0f, 0xf5, 0x03], 0x8000).is_err());
}
