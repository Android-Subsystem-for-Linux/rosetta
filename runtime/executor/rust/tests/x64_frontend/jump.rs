//! near JMP 的独立编码向量；目标读取、地址校验与完整现场由设备验证。
use shim::{
    frontend,
    ir::{
        Address, AddressIndex, AddressWidth, ExitKind, Extend, Operand, Operation, Register, Tls,
        Value,
    },
    source::Isa,
    target::A64Features,
};

const PC: u64 = 0x2003;

fn decode(bytes: &[u8]) -> shim::ir::Instruction {
    frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).unwrap()
}

#[test]
fn register_jumps_use_all_64_bits_without_implying_stack_effects() {
    for (bytes, register) in [
        (&[0xff, 0xe0][..], 0),
        (&[0x66, 0x48, 0xff, 0xe0][..], 0),
        (&[0x66, 0x49, 0xff, 0xe0][..], 8),
        (&[0xff, 0xe4][..], 4),
        (&[0x41, 0xff, 0xe7][..], 15),
        (&[0x67, 0xff, 0xe0][..], 0),
    ] {
        let instruction = decode(bytes);
        assert_eq!(usize::from(instruction.length), bytes.len());
        assert_eq!(
            instruction.operation,
            Operation::X64Jump {
                target: Operand::Value(Value::Register(Register::Gpr(register))),
            }
        );
    }
}

#[test]
fn memory_jumps_preserve_stack_rip_index_and_segment_addressing() {
    let cases = [
        (
            vec![0xff, 0x64, 0x24, 0xf8],
            Address {
                base: Value::Register(Register::Gpr(4)),
                index: None,
                displacement: -8,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0xff, 0x64, 0x4c, 8],
            Address {
                base: Value::Register(Register::Gpr(4)),
                index: Some(AddressIndex {
                    register: Register::Gpr(1),
                    extend: Extend::Lsl,
                    shift: 1,
                }),
                displacement: 8,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0xff, 0x25, 0xf0, 0xff, 0xff, 0xff],
            Address {
                base: Value::GuestPc(PC + 6),
                index: None,
                displacement: -16,
                address_width: AddressWidth::Bits64,
                segment: None,
            },
        ),
        (
            vec![0x64, 0x67, 0xff, 0x60, 0x10],
            Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 16,
                address_width: AddressWidth::Bits32,
                segment: Some(Tls::Fs),
            },
        ),
        (
            vec![0x65, 0xff, 0x20],
            Address {
                base: Value::Register(Register::Gpr(0)),
                index: None,
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: Some(Tls::Gs),
            },
        ),
    ];
    for (bytes, address) in cases {
        let instruction = decode(&bytes);
        assert_eq!(usize::from(instruction.length), bytes.len());
        assert_eq!(
            instruction.operation,
            Operation::X64Jump {
                target: Operand::Memory(address)
            }
        );
    }
}

#[test]
fn relative_jump_displacements_still_use_the_actual_next_pc() {
    for (bytes, target) in [
        (&[0xeb, 0xfe][..], PC),
        (&[0xe9, 0xfb, 0xff, 0xff, 0xff][..], PC),
        (&[0xe9, 0x10, 0, 0, 0][..], PC + 21),
        (&[0x66, 0x48, 0xe9, 0x10, 0, 0, 0][..], PC + 23),
    ] {
        assert_eq!(
            decode(bytes).operation,
            Operation::Exit {
                kind: ExitKind::Jump,
                target: Value::Immediate(target),
                condition: None,
            }
        );
    }
}

#[test]
fn unsupported_far_operand_size_and_locked_jumps_are_explicit() {
    for bytes in [
        &[0xff, 0x28][..],
        &[0x66, 0xff, 0xe0][..],
        &[0x66, 0x41, 0xff, 0xe0][..],
        &[0x48, 0x66, 0xff, 0xe0][..],
        &[0xf0, 0xff, 0xe0][..],
    ] {
        assert!(frontend::decode(Isa::X64, bytes, PC, A64Features::new(false, false)).is_err());
    }
}
