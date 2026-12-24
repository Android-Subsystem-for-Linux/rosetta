//! BMI2 无标志移位的 VEX 操作数与计数。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn encoding(kind: ShiftXKind, width: Width, memory: bool, count: u8) -> Vec<u8> {
    if kind == ShiftXKind::RotateRight {
        return vec![
            0xc4,
            0xe3,
            if width == Width::Double { 0xfb } else { 0x7b },
            0xf0,
            if memory { 0x01 } else { 0xc1 },
            count,
        ];
    }
    let vex = match (kind, width) {
        (ShiftXKind::Left, Width::Word) => 0x69,
        (ShiftXKind::Left, Width::Double) => 0xe9,
        (ShiftXKind::Right, Width::Word) => 0x6b,
        (ShiftXKind::Right, Width::Double) => 0xeb,
        (ShiftXKind::Arithmetic, Width::Word) => 0x6a,
        (ShiftXKind::Arithmetic, Width::Double) => 0xea,
        _ => unreachable!(),
    };
    vec![0xc4, 0xe2, vex, 0xf7, if memory { 0x01 } else { 0xc1 }]
}

#[test]
fn all_shiftx_families_decode_source_count_and_width() {
    for kind in [
        ShiftXKind::Left,
        ShiftXKind::Right,
        ShiftXKind::Arithmetic,
        ShiftXKind::RotateRight,
    ] {
        for width in [Width::Word, Width::Double] {
            for memory in [false, true] {
                let count = if kind == ShiftXKind::RotateRight {
                    63
                } else {
                    7
                };
                let bytes = encoding(kind, width, memory, count);
                let instruction =
                    frontend::decode(Isa::X64, &bytes, 0x7000, A64Features::new(false, false))
                        .unwrap();
                assert_eq!(instruction.next_pc(), 0x7000 + bytes.len() as u64);
                assert_eq!(
                    instruction.operation,
                    Operation::X64ShiftX {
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
                            Operand::Value(Value::Register(Register::Gpr(1)))
                        },
                        count: if kind == ShiftXKind::RotateRight {
                            Value::Immediate(63)
                        } else {
                            Value::Register(Register::Gpr(2))
                        },
                        width,
                    }
                );
            }
        }
    }
}
