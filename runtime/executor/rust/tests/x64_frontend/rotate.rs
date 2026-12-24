//! ROL/ROR/RCL/RCR 的方向、计数形式与操作数位置。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X64, bytes, 0x3000, A64Features::new(false, false)).unwrap()
}

fn encoding(kind: RotateKind, width: Width, memory: bool, form: u8, count: u8) -> Vec<u8> {
    let mut bytes = match width {
        Width::Half => vec![0x66],
        Width::Double => vec![0x48],
        _ => Vec::new(),
    };
    let group = match (width, form) {
        (Width::Byte, 0) => 0xc0,
        (Width::Byte, 1) => 0xd0,
        (Width::Byte, _) => 0xd2,
        (_, 0) => 0xc1,
        (_, 1) => 0xd1,
        (_, _) => 0xd3,
    };
    let field = match kind {
        RotateKind::Left => 0,
        RotateKind::Right => 1,
        RotateKind::CarryLeft => 2,
        RotateKind::CarryRight => 3,
    };
    bytes.extend([group, (field << 3) | if memory { 3 } else { 0xc3 }]);
    if form == 0 {
        bytes.push(count);
    }
    bytes
}

fn destination(memory: bool) -> Operand {
    if memory {
        Operand::Memory(Address {
            base: Value::Register(Register::Gpr(3)),
            index: None,
            displacement: 0,
            address_width: AddressWidth::Bits64,
            segment: None,
        })
    } else {
        Operand::Value(Value::Register(Register::Gpr(3)))
    }
}

#[test]
fn all_rotate_families_decode_width_memory_and_count_forms() {
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
            for memory in [false, true] {
                for form in 0..3 {
                    let bytes = encoding(kind, width, memory, form, 0x3f);
                    let instruction = decode(&bytes);
                    assert_eq!(instruction.next_pc(), 0x3000 + bytes.len() as u64);
                    assert_eq!(
                        instruction.operation,
                        Operation::X64Rotate {
                            kind,
                            destination: destination(memory),
                            count: match form {
                                0 => Value::Immediate(0x3f),
                                1 => Value::Immediate(1),
                                _ => Value::Register(Register::Gpr(1)),
                            },
                            width,
                        },
                        "{kind:?} {width:?} memory={memory} form={form}"
                    );
                }
            }
        }
    }
}

#[test]
fn rotate_record_materializes_cf_of_and_preserves_other_status() {
    let mut frame = shim::state::Frame::new(Isa::X64);
    frame.flags = 0xed6;
    frame.deferred = [
        0,
        1 | 0x40 | ((0xed6 & 0xd5) << 8),
        0,
        RotateKind::Left.flag_tag(Width::Byte),
    ];
    frame.materialize_flags().unwrap();
    assert_eq!(frame.flags, 0x6d6);
    assert_eq!(frame.deferred, [0; 4]);
}
