use shim::{
    backend::Compiler,
    frontend,
    ir::{ExitKind, Operation, Value},
    source::{Isa, Source},
    target::{A64Features, Target},
};

#[test]
fn every_hint_encoding_compiles_exactly_like_nop() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let compile = |word: u32| {
        let bytes = word.to_le_bytes();
        Compiler::compile(
            Source::new(Isa::A64, 0x1000, bytes.as_slice()).unwrap(),
            target,
        )
        .unwrap()
        .code()
        .to_vec()
    };
    let nop = compile(0xd503_201f);
    for immediate in 0..128u32 {
        let word = 0xd503_201f | (immediate << 5);
        assert_eq!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, features)
                .unwrap()
                .operation,
            Operation::Nop,
            "hint #{immediate}"
        );
        // PACIASP、BTI c 等的原编码不能进入宿主代码。
        assert_eq!(compile(word), nop, "hint #{immediate}");
    }
}

#[test]
fn x64rt_hlt_gates_are_internal_exits_not_native_traps() {
    let features = A64Features::new(false, false);
    for (immediate, expected) in [
        (0x724, ExitKind::X64rtEnter),
        (0x725, ExitKind::X64rtResume),
    ] {
        let word = 0xd440_0000u32 | (immediate << 5);
        assert!(matches!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, features)
                .unwrap()
                .operation,
            Operation::Exit {
                kind,
                target: Value::Immediate(0x1004),
                condition: None,
            } if kind == expected
        ));
    }
}

#[test]
fn unsupported_el0_instructions_are_guest_undefined() {
    let features = A64Features::new(false, false);
    for word in [0xd440_0000u32, 0xdac1_43e0, 0xdac1_03e0, 0xdac1_23e0] {
        assert!(matches!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, features)
                .unwrap()
                .operation,
            Operation::Exit {
                kind: ExitKind::UndefinedInstruction,
                target: Value::Immediate(0x1000),
                condition: None,
            }
        ));
    }
}

#[test]
fn nzcv_fpcr_and_fpsr_transfers_keep_the_original_encoding() {
    let features = A64Features::new(false, false);
    for base in [
        0xd53b_4200u32,
        0xd53b_4400,
        0xd53b_4420,
        0xd51b_4200,
        0xd51b_4400,
        0xd51b_4420,
    ] {
        for rt in [0u32, 15, 30, 31] {
            let word = base | rt;
            assert!(
                matches!(
                    frontend::a64::decode(&word.to_le_bytes(), 0x1000, features)
                        .unwrap()
                        .operation,
                    Operation::A64 { word: decoded, .. } if decoded == word
                ),
                "{word:08x}"
            );
        }
    }
}
