//! x64普通内存ALU的共享操作、访问方向和有效地址。
use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false)).unwrap()
}

#[test]
fn both_directions_and_immediates_keep_one_memory_operand_and_exact_width() {
    for (byte, group, kind, writes) in [
        (0x00, 0, Binary::Add, true),
        (0x28, 5, Binary::Sub, true),
        (0x38, 7, Binary::Sub, false),
        (0x20, 4, Binary::And, true),
        (0x08, 1, Binary::Or, true),
        (0x30, 6, Binary::Xor, true),
    ] {
        for (prefix, width) in [
            (None, Width::Byte),
            (Some(0x66), Width::Half),
            (None, Width::Word),
            (Some(0x48), Width::Double),
        ] {
            for register_left in [false, true] {
                let mut bytes: Vec<_> = prefix.into_iter().collect();
                bytes.extend([
                    byte + u8::from(width != Width::Byte) + u8::from(register_left) * 2,
                    0x13,
                ]);
                let Operation::Binary {
                    kind: actual,
                    destination,
                    left,
                    right,
                    width: actual_width,
                    flags,
                } = decode(&bytes).operation
                else {
                    panic!("memory binary");
                };
                assert_eq!((actual, actual_width, flags), (kind, width, Flags::X64));
                assert_eq!(
                    destination,
                    writes.then_some(if register_left {
                        BinaryDestination::Register(Register::Gpr(2))
                    } else {
                        BinaryDestination::LeftMemory
                    })
                );
                let (memory, register) = if register_left {
                    (right, left)
                } else {
                    (left, right)
                };
                assert_eq!(register, Operand::Value(Value::Register(Register::Gpr(2))));
                let Operand::Memory(address) = memory else {
                    panic!("one memory operand");
                };
                assert_eq!(address.base, Value::Register(Register::Gpr(3)));
            }
            let mut bytes: Vec<_> = prefix.into_iter().collect();
            bytes.extend([
                if width == Width::Byte { 0x80 } else { 0x83 },
                (group << 3) | 3,
                0x80,
            ]);
            let Operation::Binary {
                left: Operand::Memory(_),
                right: Operand::Value(Value::Immediate(value)),
                ..
            } = decode(&bytes).operation
            else {
                panic!("memory immediate");
            };
            assert_eq!(value & width.mask(), ((-128i64) as u64) & width.mask());
        }
    }
}

#[test]
fn read_only_memory_alu_keeps_rip_and_segment_address_rules() {
    let instruction = decode(&[0x48, 0x3b, 0x15, 0xf0, 0xff, 0xff, 0xff]);
    let Operation::Binary {
        destination: None,
        right: Operand::Memory(address),
        ..
    } = instruction.operation
    else {
        panic!("RIP-relative CMP");
    };
    assert_eq!(address.base, Value::GuestPc(instruction.next_pc()));
    assert_eq!(address.displacement, -16);
    for (segment, expected) in [(0x64, Tls::Fs), (0x65, Tls::Gs)] {
        let Operation::Binary {
            destination: None,
            left: Operand::Memory(address),
            ..
        } = decode(&[segment, 0x67, 0x85, 0x13]).operation
        else {
            panic!("segment TEST");
        };
        assert_eq!(address.address_width, AddressWidth::Bits32);
        assert_eq!(address.segment, Some(expected));
    }
    for bytes in [&[0xf0, 0x39, 0x13][..], &[0xf0, 0x85, 0x13][..]] {
        assert!(frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false)).is_err());
    }
}

#[test]
fn ordinary_rmw_uses_a_plain_store_and_compare_has_only_a_read() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    for (opcode, stores) in [(0x01, 1), (0x39, 0), (0x85, 0)] {
        let artifact = Compiler::compile(
            Source::new(Isa::X64, 0x8000, vec![0x48, opcode, 0x13]).unwrap(),
            target,
        )
        .unwrap();
        let stores_found = artifact
            .state_points()
            .iter()
            .filter(|point| point.memory)
            .flat_map(|point| {
                artifact.code()[point.start as usize..point.end as usize]
                    .as_chunks::<4>()
                    .0
            })
            .map(|bytes| u32::from_le_bytes(*bytes))
            .filter(|word| word & 0x3fc0_0000 == 0x3900_0000)
            .count();
        assert_eq!(stores_found, stores);
    }
}
