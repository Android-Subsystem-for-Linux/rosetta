//! DIV/IDIV 的方向、位宽与内存除数译码。
use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

#[test]
fn register_and_memory_divisors_decode_all_widths() {
    for (prefix, width) in [
        (&[][..], Width::Word),
        (&[0x66][..], Width::Half),
        (&[0x48][..], Width::Double),
        (&[][..], Width::Byte),
    ] {
        for (kind, register_modrm) in [(DivideKind::Unsigned, 0xf3), (DivideKind::Signed, 0xfb)] {
            for memory in [false, true] {
                let mut bytes = prefix.to_vec();
                bytes.extend([
                    if width == Width::Byte { 0xf6 } else { 0xf7 },
                    if memory {
                        match kind {
                            DivideKind::Unsigned => 0x31,
                            DivideKind::Signed => 0x39,
                        }
                    } else {
                        register_modrm
                    },
                ]);
                let instruction =
                    frontend::decode(Isa::X64, &bytes, 0x4000, A64Features::new(false, false))
                        .unwrap();
                assert_eq!(instruction.next_pc(), 0x4000 + bytes.len() as u64);
                assert_eq!(
                    instruction.operation,
                    Operation::X64Divide {
                        kind,
                        source: if memory {
                            Operand::Memory(Address {
                                base: Value::Register(Register::Gpr(1)),
                                index: None,
                                displacement: 0,
                                address32: false,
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

#[test]
fn noncanonical_constant_memory_divisor_never_emits_a_guest_access() {
    let features = A64Features::new(false, false);
    for width in [X64AddressWidth::Bits48, X64AddressWidth::Bits57] {
        let target = Target::new(features, features)
            .unwrap()
            .with_x64_address_width(width);
        let edge = 1u64 << (width.bits() - 1);
        for (pc, displacement) in [
            (edge - 8, 1i32),
            (edge - 8, -2),
            (0u64.wrapping_sub(edge), -10),
        ] {
            let mut bytes = vec![0x48, 0xf7, 0x35];
            bytes.extend(displacement.to_le_bytes());
            let artifact =
                Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target).unwrap();
            assert!(
                artifact
                    .state_points()
                    .iter()
                    .all(|point| !point.memory && point.pc != Pc::Target)
            );
        }
    }
}
