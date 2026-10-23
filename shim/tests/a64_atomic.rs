//! 单寄存器 CAS 的真实编码、ZR/SP 身份与相邻原子族边界。
#[path = "a64_atomic/emission.rs"]
mod emission;

use shim::{
    frontend,
    ir::{ExitKind, Operation, Register, Value, Width},
    target::A64Features,
};

const WORDS: [(u32, Width, bool, bool); 16] = [
    (0x08a0_7c41, Width::Byte, false, false),
    (0x08e0_7c41, Width::Byte, true, false),
    (0x08a0_fc41, Width::Byte, false, true),
    (0x08e0_fc41, Width::Byte, true, true),
    (0x48a0_7c41, Width::Half, false, false),
    (0x48e0_7c41, Width::Half, true, false),
    (0x48a0_fc41, Width::Half, false, true),
    (0x48e0_fc41, Width::Half, true, true),
    (0x88a0_7c41, Width::Word, false, false),
    (0x88e0_7c41, Width::Word, true, false),
    (0x88a0_fc41, Width::Word, false, true),
    (0x88e0_fc41, Width::Word, true, true),
    (0xc8a0_7c41, Width::Double, false, false),
    (0xc8e0_7c41, Width::Double, true, false),
    (0xc8a0_fc41, Width::Double, false, true),
    (0xc8e0_fc41, Width::Double, true, true),
];

#[test]
fn all_single_register_cas_widths_and_memory_orders_decode() {
    for (word, width, acquire, release) in WORDS {
        let instruction =
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, true))
                .unwrap();
        assert_eq!(instruction.length, 4);
        assert_eq!(
            instruction.operation,
            Operation::CompareSwap {
                expected: Register::Gpr(0),
                desired: Register::Gpr(1),
                base: Register::Gpr(2),
                width,
                acquire,
                release,
            },
            "{word:08x}"
        );
    }
}

#[test]
fn overlap_is_legal_and_zero_is_distinct_from_stack_pointer() {
    for (expected, desired, base) in [
        (0, 0, 2),
        (0, 1, 0),
        (0, 1, 1),
        (0, 0, 0),
        (16, 17, 28),
        (27, 18, 31),
        (31, 17, 31),
        (16, 31, 31),
        (31, 31, 31),
    ] {
        let word = 0xc8e0_fc00u32 | (expected << 16) | (base << 5) | desired;
        let register = |index| {
            if index == 31 {
                Register::Zero
            } else {
                Register::Gpr(index as u8)
            }
        };
        assert_eq!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, true))
                .unwrap()
                .operation,
            Operation::CompareSwap {
                expected: register(expected),
                desired: register(desired),
                base: if base == 31 {
                    Register::Sp
                } else {
                    register(base)
                },
                width: Width::Double,
                acquire: true,
                release: true,
            }
        );
    }
}

#[test]
fn unpromised_lse_is_undefined_while_other_atomic_families_stay_unimplemented() {
    for (word, ..) in WORDS {
        assert_eq!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1234, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::Exit {
                kind: ExitKind::UndefinedInstruction,
                target: Value::Immediate(0x1234),
                condition: None,
            }
        );
    }
    for word in [0x0820_7c82u32, 0x4820_fc82] {
        assert!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, true))
                .is_err(),
            "{word:08x}"
        );
    }
}
