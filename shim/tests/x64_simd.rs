use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x1000)
        .unwrap_or_else(|e| panic!("{bytes:02x?}: {e}"))
        .operation
}

fn encoding(prefix: Option<u8>, opcode: u8, vector: u8, other: u8, memory: bool) -> Vec<u8> {
    let mut bytes: Vec<_> = prefix.into_iter().collect();
    let rex = 0x40 | ((vector >> 3) << 2) | (other >> 3);
    if rex != 0x40 {
        bytes.push(rex);
    }
    bytes.extend([
        0x0f,
        opcode,
        (if memory { 0 } else { 0xc0 }) | ((vector & 7) << 3) | (other & 7),
    ]);
    bytes
}

#[test]
fn legacy_integer_vectors_decode_all_xmm_registers_and_aligned_memory_sources() {
    for (opcode, kind) in [
        (0xdb, VectorBinary::And),
        (0xdf, VectorBinary::AndNot),
        (0xeb, VectorBinary::Or),
        (0xef, VectorBinary::Xor),
        (0xfc, VectorBinary::Add(Width::Byte)),
        (0xfd, VectorBinary::Add(Width::Half)),
        (0xfe, VectorBinary::Add(Width::Word)),
        (0xd4, VectorBinary::Add(Width::Double)),
        (0xf8, VectorBinary::Sub(Width::Byte)),
        (0xf9, VectorBinary::Sub(Width::Half)),
        (0xfa, VectorBinary::Sub(Width::Word)),
        (0xfb, VectorBinary::Sub(Width::Double)),
    ] {
        for destination in 0..16 {
            for source in 0..16 {
                assert_eq!(
                    decode(&encoding(Some(0x66), opcode, destination, source, false)),
                    Operation::Vector(VectorOp::Binary {
                        kind,
                        destination,
                        left: destination,
                        right: VectorSource::Register(source)
                    })
                );
            }
            let Operation::Vector(VectorOp::Binary {
                right: VectorSource::Memory { address, aligned },
                ..
            }) = decode(&encoding(Some(0x66), opcode, destination, 3, true))
            else {
                panic!("memory source");
            };
            assert!(aligned);
            assert_eq!(address.base, Value::Register(Register::Gpr(3)));
        }
    }
    for prefix in [None, Some(0x66)] {
        for (opcode, kind) in [
            (0x54, VectorBinary::And),
            (0x55, VectorBinary::AndNot),
            (0x56, VectorBinary::Or),
            (0x57, VectorBinary::Xor),
        ] {
            assert_eq!(
                decode(&encoding(prefix, opcode, 12, 15, false)),
                Operation::Vector(VectorOp::Binary {
                    kind,
                    destination: 12,
                    left: 12,
                    right: VectorSource::Register(15),
                })
            );
        }
    }
}

#[test]
fn full_width_transfers_keep_alignment_and_direction() {
    for (prefix, load, store, aligned) in [
        (Some(0x66), 0x6f, 0x7f, true),
        (Some(0xf3), 0x6f, 0x7f, false),
        (None, 0x28, 0x29, true),
        (None, 0x10, 0x11, false),
        (Some(0x66), 0x28, 0x29, true),
        (Some(0x66), 0x10, 0x11, false),
    ] {
        for vector in 0..16 {
            for (opcode, direction) in [
                (load, MemoryDirection::Load),
                (store, MemoryDirection::Store),
            ] {
                let Operation::SimdMemory {
                    direction: actual,
                    registers,
                    width,
                    ordering,
                    aligned: alignment,
                    ..
                } = decode(&encoding(prefix, opcode, vector, 3, true))
                else {
                    panic!("memory transfer");
                };
                assert_eq!(
                    (actual, registers, width, ordering, alignment),
                    (
                        direction,
                        SimdRegisters::Single(vector),
                        SimdWidth::Quad,
                        Ordering::X64Tso,
                        aligned
                    )
                );
            }
            assert_eq!(
                decode(&encoding(prefix, load, vector, 15, false)),
                Operation::Vector(VectorOp::Move {
                    destination: vector,
                    source: 15,
                    width: SimdWidth::Quad,
                })
            );
        }
    }
}

#[test]
fn scalar_moves_distinguish_gpr_vector_memory_and_mmx() {
    for (wide, width) in [(false, Width::Word), (true, Width::Double)] {
        let mut prefix = vec![0x66];
        if wide {
            prefix.push(0x48);
        }
        let mut bytes = prefix.clone();
        bytes.extend([0x0f, 0x6e, 0xc1]);
        assert_eq!(
            decode(&bytes),
            Operation::Vector(VectorOp::FromGeneral {
                destination: 0,
                source: Register::Gpr(1),
                width
            })
        );
        let mut bytes = prefix;
        bytes.extend([0x0f, 0x7e, 0xc1]);
        assert_eq!(
            decode(&bytes),
            Operation::Vector(VectorOp::ToGeneral {
                destination: Register::Gpr(1),
                source: 0,
                width
            })
        );
    }
    for (bytes, destination, source) in [
        (&[0xf3, 0x0f, 0x7e, 0xc1][..], 0, 1),
        (&[0x66, 0x0f, 0xd6, 0xc1][..], 1, 0),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::Vector(VectorOp::Move {
                destination,
                source,
                width: SimdWidth::Double
            })
        );
    }
    assert_eq!(
        decode(&[0x0f, 0x6f, 0xc1]),
        Operation::Mmx(MmxOperation::Move {
            destination: 0,
            source: 1,
        })
    );
    assert_eq!(
        decode(&[0xc5, 0xf9, 0xef, 0xc1]),
        Operation::Vex {
            operation: VectorOp::Binary {
                kind: VectorBinary::Xor,
                destination: 0,
                left: 0,
                right: VectorSource::Register(1),
            },
            wide: false,
        }
    );
    assert!(frontend::x64::decode(&[0xf0, 0x66, 0x0f, 0xfc, 0x03], 0x1000).is_err());
}

#[test]
fn register_vector_operations_have_one_native_data_instruction() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for bytes in [
        &[0x66, 0x0f, 0xfc, 0xc1][..],
        &[0x66, 0x0f, 0xef, 0xc1],
        &[0x66, 0x0f, 0xdf, 0xc1],
        &[0x66, 0x0f, 0x6f, 0xc1],
        &[0xf3, 0x0f, 0x7e, 0xc1],
        &[0x66, 0x0f, 0x6e, 0xc1],
        &[0x66, 0x0f, 0x7e, 0xc1],
    ] {
        let artifact =
            Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), target).unwrap();
        let words: u32 = artifact
            .state_points()
            .iter()
            .filter(|point| point.pc == Pc::Guest(0x1000) && point.start == 0)
            .map(|point| (point.end - point.start) / 4)
            .sum();
        assert_eq!(words, 1, "{bytes:02x?}");
    }
}
