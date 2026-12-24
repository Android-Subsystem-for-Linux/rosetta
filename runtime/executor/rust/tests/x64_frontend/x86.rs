//! 32 位 x86（`Isa::X86`）前端译码边界与编译回归测试（执行语义由 `runtime::tests::x64_x86` 覆盖）。
use shim::{
    backend::Compiler,
    frontend,
    ir::*,
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

const PC: u64 = 0x0804_8000;

fn decode_x86(bytes: &[u8]) -> Instruction {
    frontend::decode(Isa::X86, bytes, PC, A64Features::new(false, false))
        .unwrap_or_else(|error| panic!("Isa::X86 decode {bytes:02x?}: {error}"))
}

fn decode_x86_err(bytes: &[u8]) {
    assert!(
        frontend::decode(Isa::X86, bytes, PC, A64Features::new(false, false)).is_err(),
        "Isa::X86 must reject {bytes:02x?}"
    );
}

#[test]
fn x86_decodes_single_byte_inc_dec_without_rex_prefixes() {
    for reg in 0..8u8 {
        assert_eq!(
            decode_x86(&[0x40 + reg]).operation,
            Operation::X64Unary {
                kind: UnaryKind::Inc,
                destination: Operand::Value(Value::Register(Register::Gpr(reg))),
                width: Width::Word,
            }
        );
        assert_eq!(
            decode_x86(&[0x48 + reg]).operation,
            Operation::X64Unary {
                kind: UnaryKind::Dec,
                destination: Operand::Value(Value::Register(Register::Gpr(reg))),
                width: Width::Word,
            }
        );
    }
    let inc_ax = decode_x86(&[0x66, 0x40]);
    assert_eq!(inc_ax.length, 2);
    assert_eq!(
        inc_ax.operation,
        Operation::X64Unary {
            kind: UnaryKind::Inc,
            destination: Operand::Value(Value::Register(Register::Gpr(0))),
            width: Width::Half,
        }
    );
    // 0x40 在 32 位下是 1 字节 INC EAX，不是 REX 前缀。
    assert_eq!(decode_x86(&[0x40, 0x89, 0xc0]).length, 1);
}

#[test]
fn x86_rejects_64bit_only_far_and_sysenter_forms() {
    for bytes in [
        &[0x0f, 0x05][..],                // SYSCALL
        &[0x0f, 0x34][..],                // SYSENTER
        &[0x0f, 0x35][..],                // SYSEXIT
        &[0x9a, 0, 0, 0, 0, 0x23, 0][..], // CALL FAR ptr16:32
        &[0xea, 0, 0, 0, 0, 0x23, 0][..], // JMP FAR ptr16:32
        &[0xcb][..],                      // RETF
        &[0xca, 4, 0][..],                // RETF 4
        &[0x8e, 0xc8][..],                // MOV CS, AX
    ] {
        decode_x86_err(bytes);
    }
    assert_eq!(
        decode_x86(&[0xf3, 0x0f, 0x1e, 0xfb]).operation,
        Operation::Nop
    ); // ENDBR32
    assert_eq!(
        decode_x86(&[0xcd, 0x80]).operation,
        Operation::Exit {
            kind: ExitKind::X64Interrupt {
                vector: 0x80,
                length: 2,
            },
            target: Value::Immediate(PC),
            condition: None,
        }
    );
}

#[test]
fn x86_addressing_modes_support_32bit_16bit_and_segment_overrides() {
    // 0x67 mov eax, [bx + si + 4]
    assert_eq!(
        decode_x86(&[0x67, 0x8b, 0x40, 0x04]).operation,
        Operation::Load {
            destination: Register::Gpr(0),
            address: MemoryAddress::Offset(Address {
                base: Value::Register(Register::Gpr(3)),
                index: Some(AddressIndex {
                    register: Register::Gpr(6),
                    extend: Extend::Lsl,
                    shift: 0,
                }),
                displacement: 4,
                address_width: AddressWidth::Bits16,
                segment: None,
            }),
            width: Width::Word,
            extension: LoadExtension::Zero,
            ordering: Ordering::Plain,
        }
    );
    // 0x67 mov eax, [0x1234]
    assert_eq!(
        decode_x86(&[0x67, 0x8b, 0x06, 0x34, 0x12]).operation,
        Operation::Load {
            destination: Register::Gpr(0),
            address: MemoryAddress::Offset(Address {
                base: Value::Immediate(0),
                index: None,
                displacement: 0x1234,
                address_width: AddressWidth::Bits16,
                segment: None,
            }),
            width: Width::Word,
            extension: LoadExtension::Zero,
            ordering: Ordering::Plain,
        }
    );
    // mov eax, gs:[-4]
    assert_eq!(
        decode_x86(&[0x65, 0x8b, 0x05, 0xfc, 0xff, 0xff, 0xff]).operation,
        Operation::Load {
            destination: Register::Gpr(0),
            address: MemoryAddress::Offset(Address {
                base: Value::Immediate(0),
                index: None,
                displacement: 0xffff_fffc,
                address_width: AddressWidth::Bits32,
                segment: Some(Tls::Gs),
            }),
            width: Width::Word,
            extension: LoadExtension::Zero,
            ordering: Ordering::Plain,
        }
    );
}

#[test]
fn x86_compiles_without_x64_address_width() {
    let features = A64Features::new(false, false);
    // Isa::X86 不依赖 X64AddressWidth，也兼容带 X64AddressWidth 的 Target。
    for target in [
        Target::new(features, features).unwrap(),
        Target::new(features, features)
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48),
    ] {
        // pushad; mov eax, gs:[-4]; inc eax; arpl ax, bx; fsin; popad; ret
        let code = [
            0x60, 0x65, 0x8b, 0x05, 0xfc, 0xff, 0xff, 0xff, 0x40, 0x63, 0xd8, 0xd9, 0xfe, 0x61,
            0xc3,
        ];
        let artifact =
            Compiler::compile(Source::new(Isa::X86, PC, &code[..]).unwrap(), target).unwrap();
        assert_eq!(artifact.source().isa(), Isa::X86);
        assert_eq!(artifact.entry(), PC);
        assert!(!artifact.code().is_empty());
    }
}
