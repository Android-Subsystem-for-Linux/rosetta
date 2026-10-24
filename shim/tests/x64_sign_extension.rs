//! CBW/CWDE/CDQE 与 CWD/CDQ/CQO 的独立语义。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn accumulator_extensions_and_sign_fill_are_not_conflated() {
    for (bytes, operation) in [
        (
            &[0x66, 0x98][..],
            Operation::Extend {
                destination: Register::Gpr(0),
                source: Value::Register(Register::Gpr(0)),
                from: Width::Byte,
                to: Width::Half,
                signed: true,
            },
        ),
        (
            &[0x98][..],
            Operation::Extend {
                destination: Register::Gpr(0),
                source: Value::Register(Register::Gpr(0)),
                from: Width::Half,
                to: Width::Word,
                signed: true,
            },
        ),
        (
            &[0x48, 0x98][..],
            Operation::Extend {
                destination: Register::Gpr(0),
                source: Value::Register(Register::Gpr(0)),
                from: Width::Word,
                to: Width::Double,
                signed: true,
            },
        ),
        (
            &[0x66, 0x99][..],
            Operation::X64SignFill { width: Width::Half },
        ),
        (&[0x99][..], Operation::X64SignFill { width: Width::Word }),
        (
            &[0x48, 0x99][..],
            Operation::X64SignFill {
                width: Width::Double,
            },
        ),
    ] {
        let instruction =
            frontend::decode(Isa::X64, bytes, 0x4800, A64Features::new(false, false)).unwrap();
        assert_eq!(instruction.next_pc(), 0x4800 + bytes.len() as u64);
        assert_eq!(instruction.operation, operation);
    }
}
