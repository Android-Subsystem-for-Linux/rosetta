use shim::target::{A64Features, Target};
use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::*,
    source::{Isa, Source},
};

fn decode(word: u32) -> Operation {
    frontend::decode(
        Isa::A64,
        &word.to_le_bytes(),
        0x1000,
        A64Features::new(false, false),
    )
    .unwrap()
    .operation
}

#[test]
fn integer_address_modes_preserve_their_commit_semantics() {
    for (mode, expected) in [(1, IndexMode::Post), (3, IndexMode::Pre)] {
        let Operation::Load { address, .. } = decode(0xf840_0020 | (0x1ff << 12) | (mode << 10))
        else {
            panic!("not load")
        };
        assert_eq!(
            address,
            MemoryAddress::Indexed {
                base: Register::Gpr(1),
                offset: -1,
                mode: expected
            }
        );
    }
    for (option, extend) in [
        (2, Extend::Uxtw),
        (3, Extend::Lsl),
        (6, Extend::Sxtw),
        (7, Extend::Sxtx),
    ] {
        let Operation::Load {
            address: MemoryAddress::Offset(address),
            ..
        } = decode(0xf862_1820 | (option << 13))
        else {
            panic!("not register load")
        };
        assert_eq!(
            address.index,
            Some(AddressIndex {
                register: Register::Gpr(2),
                extend,
                shift: 3
            })
        );
    }
    // 在没有原生执行的宿主上，编码结果仍必须匹配已知 A64 指令。
    for (source, expected) in [
        (0xf940_0020u32, vec![0xf861_6b60]), // ldr x0,[x1] -> ldr x0,[x27,x1]
        (0xf85f_f020, vec![0x8b01_0370, 0xf85f_f200]), // ldur x0,[x1,#-1]
        (0xf862_6820, vec![0x8b01_0370, 0xf862_6a00]), // ldr x0,[x1,x2]
        (0xf862_d820, vec![0x8b01_0370, 0xf862_da00]), // ldr x0,[x1,w2,sxtw #3]
        // Indexed forms use [x27, x1] and a separate ADD of x1, so the next
        // address depends on one ADD instead of the load writeback.
        (0xf840_8c20, vec![0x9100_2021, 0xf861_6b60]), // pre-index: add; ldr
        (0xf840_8420, vec![0xf861_6b60, 0x9100_2021]), // post-index: ldr; add
    ] {
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, &source.to_le_bytes()[..]).unwrap(),
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        let actual: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .take(expected.len())
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn signed_destination_width_and_literal_pc_are_explicit() {
    for (word, width, extension) in [
        (
            0x3980_0020u32,
            Width::Byte,
            LoadExtension::Sign(Width::Double),
        ),
        (0x39c0_0020, Width::Byte, LoadExtension::Sign(Width::Word)),
        (0x7980_0020, Width::Half, LoadExtension::Sign(Width::Double)),
        (0x79c0_0020, Width::Half, LoadExtension::Sign(Width::Word)),
        (0xb980_0020, Width::Word, LoadExtension::Sign(Width::Double)),
    ] {
        assert!(
            matches!(decode(word), Operation::Load { width: w, extension: e, .. } if w == width && e == extension)
        );
    }
    for (word, expected) in [
        (0x1800_0040u32, 0x1008),
        (0x58ff_ffc0, 0xff8),
        (0x9800_0040, 0x1008),
    ] {
        assert!(
            matches!(decode(word), Operation::Load { address: MemoryAddress::Offset(Address { base: Value::GuestPc(pc), .. }), .. } if pc == expected)
        );
    }
    assert!(matches!(
        decode(0xd800_0040),
        Operation::Prefetch {
            address: Address {
                base: Value::GuestPc(0x1008),
                ..
            },
            hint: 0
        }
    ));
}

#[test]
fn writeback_alias_policy_distinguishes_sp_and_zero() {
    // LDR x1,[x1,#8]! chooses WBSUPPRESS; data wins and base is not also updated.
    assert!(matches!(
        decode(0xf840_8c21),
        Operation::Load {
            address: MemoryAddress::Offset(Address {
                displacement: 8,
                ..
            }),
            ..
        }
    ));
    // LDR xzr,[sp,#8]! still writes SP: SP and ZR are different architectural values.
    assert!(matches!(
        decode(0xf840_8fff),
        Operation::Load {
            destination: Register::Zero,
            address: MemoryAddress::Indexed {
                base: Register::Sp,
                ..
            },
            ..
        }
    ));
    // STR x1,[x1],#8 keeps the original source (allowed NONE constraint).
    assert!(matches!(
        decode(0xf800_8421),
        Operation::Store {
            source: Value::Register(Register::Gpr(1)),
            address: MemoryAddress::Indexed {
                base: Register::Gpr(1),
                ..
            },
            ..
        }
    ));
}

#[test]
fn illegal_memory_encodings_and_unimplemented_families_are_explicit() {
    for word in [0xb9c0_0020u32, 0xf9c0_0020, 0xf862_0820, 0xf880_0c20] {
        assert!(
            matches!(
                frontend::decode(
                    Isa::A64,
                    &word.to_le_bytes(),
                    0,
                    A64Features::new(false, false)
                ),
                Err(DecodeError::Invalid { .. })
            ),
            "{word:08x}"
        );
    }
    for word in [0xf840_0820u32, 0xa840_0420] {
        assert!(
            matches!(
                frontend::decode(
                    Isa::A64,
                    &word.to_le_bytes(),
                    0,
                    A64Features::new(false, false)
                ),
                Err(DecodeError::Unsupported { .. })
            ),
            "{word:08x}"
        );
    }
    assert!(matches!(
        decode(0xc85f_7c20),
        Operation::ExclusiveLoad {
            destination: Register::Gpr(0),
            base: Register::Gpr(1),
            width: Width::Double,
            acquire: false
        }
    ));
}

#[test]
fn indexed_sp_writeback_is_the_native_instruction() {
    // ldr x0,[sp],#8 / #16 followed by ldr x2,[sp]: the hardware SP is window
    // base + guest SP, so both keep their encoding and the hardware alignment
    // check; no software guard or Frame SP commit is emitted.
    for offset in [8u32, 16] {
        let first = 0xf840_07e0 | (offset << 12);
        let words = [first, 0xf940_03e2];
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let artifact = Compiler::compile(
            Source::new(Isa::A64, 0x1000, &bytes[..]).unwrap(),
            Target::new(
                A64Features::new(false, false),
                A64Features::new(false, false),
            )
            .unwrap(),
        )
        .unwrap();
        let emitted: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(&emitted[..2], &words);
        assert!(!emitted.iter().any(|word| word & 0xff00_001f == 0xb500_0011));
    }
}

#[test]
fn x64_prefetch_hints_map_to_prfm_and_register_forms_are_nops() {
    for (modrm, hint) in [(0x03, 3), (0x0b, 0), (0x13, 2), (0x1b, 4)] {
        let operation = frontend::decode(
            Isa::X64,
            &[0x0f, 0x18, modrm],
            0x2000,
            A64Features::new(false, false),
        )
        .unwrap()
        .operation;
        assert!(matches!(
            operation,
            Operation::Prefetch {
                address: Address {
                    base: Value::Register(Register::Gpr(3)),
                    ..
                },
                hint: actual
            } if actual == hint
        ));
    }
    for modrm in [0xc0, 0xc8, 0xd0, 0xd8] {
        assert_eq!(
            frontend::decode(
                Isa::X64,
                &[0x0f, 0x18, modrm],
                0x2000,
                A64Features::new(false, false),
            )
            .unwrap()
            .operation,
            Operation::Nop
        );
    }
}
