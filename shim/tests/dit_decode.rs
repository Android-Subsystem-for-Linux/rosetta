//! DIT 字编码由 NDK r29 clang 21 独立汇编生成；未执行宿主 DIT。
//! Arm DDI0602 2025-03 的 MSR immediate（p658–660）允许完整 imm4。

use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::{ExitKind, Operation, Register, Value},
    source::{Isa, Source},
    target::{A64Features, Target},
};

const MRS: [u32; 32] = [
    0xd53b_42a0,
    0xd53b_42a1,
    0xd53b_42a2,
    0xd53b_42a3,
    0xd53b_42a4,
    0xd53b_42a5,
    0xd53b_42a6,
    0xd53b_42a7,
    0xd53b_42a8,
    0xd53b_42a9,
    0xd53b_42aa,
    0xd53b_42ab,
    0xd53b_42ac,
    0xd53b_42ad,
    0xd53b_42ae,
    0xd53b_42af,
    0xd53b_42b0,
    0xd53b_42b1,
    0xd53b_42b2,
    0xd53b_42b3,
    0xd53b_42b4,
    0xd53b_42b5,
    0xd53b_42b6,
    0xd53b_42b7,
    0xd53b_42b8,
    0xd53b_42b9,
    0xd53b_42ba,
    0xd53b_42bb,
    0xd53b_42bc,
    0xd53b_42bd,
    0xd53b_42be,
    0xd53b_42bf,
];
const MSR: [u32; 32] = [
    0xd51b_42a0,
    0xd51b_42a1,
    0xd51b_42a2,
    0xd51b_42a3,
    0xd51b_42a4,
    0xd51b_42a5,
    0xd51b_42a6,
    0xd51b_42a7,
    0xd51b_42a8,
    0xd51b_42a9,
    0xd51b_42aa,
    0xd51b_42ab,
    0xd51b_42ac,
    0xd51b_42ad,
    0xd51b_42ae,
    0xd51b_42af,
    0xd51b_42b0,
    0xd51b_42b1,
    0xd51b_42b2,
    0xd51b_42b3,
    0xd51b_42b4,
    0xd51b_42b5,
    0xd51b_42b6,
    0xd51b_42b7,
    0xd51b_42b8,
    0xd51b_42b9,
    0xd51b_42ba,
    0xd51b_42bb,
    0xd51b_42bc,
    0xd51b_42bd,
    0xd51b_42be,
    0xd51b_42bf,
];
const IMMEDIATE: [u32; 16] = [
    0xd503_405f,
    0xd503_415f,
    0xd503_425f,
    0xd503_435f,
    0xd503_445f,
    0xd503_455f,
    0xd503_465f,
    0xd503_475f,
    0xd503_485f,
    0xd503_495f,
    0xd503_4a5f,
    0xd503_4b5f,
    0xd503_4c5f,
    0xd503_4d5f,
    0xd503_4e5f,
    0xd503_4f5f,
];

#[test]
fn register_forms_retain_exact_words_and_all_rt_dependencies() {
    for (words, reads, writes) in [(MRS, 0, 1), (MSR, 1, 0)] {
        for (rt, word) in words.into_iter().enumerate() {
            let instruction = frontend::decode(
                Isa::A64,
                &word.to_le_bytes(),
                0x1000,
                A64Features::new(true, false),
            )
            .unwrap();
            assert_eq!((instruction.pc, instruction.length), (0x1000, 4));
            let register = if rt == 31 {
                Register::Zero
            } else {
                Register::Gpr(rt as u8)
            };
            assert_eq!(
                instruction.operation,
                Operation::A64 {
                    word,
                    registers: [Some(register), None, None, None],
                    reads,
                    writes,
                }
            );
        }
    }
}

#[test]
fn immediate_forms_keep_all_sixteen_architectural_encodings() {
    for word in IMMEDIATE {
        let instruction = frontend::decode(
            Isa::A64,
            &word.to_le_bytes(),
            0x1000,
            A64Features::new(true, false),
        )
        .unwrap();
        assert_eq!(
            instruction.operation,
            Operation::A64 {
                word,
                registers: [None; 4],
                reads: 0,
                writes: 0,
            }
        );
    }
}

#[test]
fn absent_guest_dit_exits_at_the_original_pc_for_every_form() {
    for word in MRS.into_iter().chain(MSR).chain(IMMEDIATE) {
        for pc in [0x1000, 0x1_0000_1000] {
            let instruction = frontend::decode(
                Isa::A64,
                &word.to_le_bytes(),
                pc,
                A64Features::new(false, false),
            )
            .unwrap();
            assert_eq!((instruction.pc, instruction.length), (pc, 4));
            assert_eq!(
                instruction.operation,
                Operation::Exit {
                    kind: ExitKind::UndefinedInstruction,
                    target: Value::Immediate(pc),
                    condition: None,
                }
            );
        }
    }
}

#[test]
fn absent_guest_dit_never_reaches_native_emission() {
    let target = Target::new(
        A64Features::new(false, false),
        A64Features::new(false, false),
    )
    .unwrap();
    for word in MRS.into_iter().chain(MSR).chain(IMMEDIATE) {
        let source = Source::new(Isa::A64, 0x1000, word.to_le_bytes().as_slice()).unwrap();
        let artifact = Compiler::compile(source, target).unwrap();
        for emitted in artifact.code().as_chunks::<4>().0 {
            let emitted = u32::from_le_bytes(*emitted);
            assert!(
                !MRS.contains(&emitted) && !MSR.contains(&emitted) && !IMMEDIATE.contains(&emitted),
                "guest {word:08x} leaked native DIT {emitted:08x}"
            );
        }
    }
}

#[test]
fn adjacent_unimplemented_system_effects_remain_unsupported() {
    for word in [
        0xd53b_4200u32, // MRS x0,NZCV
        0xd51b_4200,    // MSR NZCV,x0
        0xd53b_4220,    // MRS x0,DAIF
        0xd51b_4220,    // MSR DAIF,x0
        0xd53b_42c0,    // MRS x0,SSBS
        0xd51b_42c0,    // MSR SSBS,x0
        0xd503_403f,    // MSR SSBS,#0
        0xd503_413f,    // MSR SSBS,#1
        0xd503_409f,    // MSR TCO,#0
    ] {
        for dit in [false, true] {
            assert!(
                matches!(
                    frontend::decode(
                        Isa::A64,
                        &word.to_le_bytes(),
                        0x1000,
                        A64Features::new(dit, false)
                    ),
                    Err(DecodeError::Unsupported { .. })
                ),
                "{word:08x}, dit={dit}"
            );
        }
    }
}

#[test]
fn malformed_immediate_fixed_fields_are_not_accepted_as_dit() {
    // immediate 只有4位；#16会落入CRn，#-1会破坏其他固定字段。
    // 固定Rt必须是11111，不能因屏蔽寄存器字段而接受近邻编码。
    for word in [0xd503_505fu32, 0xffff_ff5f, 0xd503_405e, 0xd503_4040] {
        for dit in [false, true] {
            assert!(
                frontend::decode(
                    Isa::A64,
                    &word.to_le_bytes(),
                    0x1000,
                    A64Features::new(dit, false)
                )
                .is_err(),
                "{word:08x}, dit={dit}"
            );
        }
    }
}

#[test]
fn undefined_exit_is_kind_seven_and_requires_exact_a64_length() {
    for length in 0..=u8::MAX {
        let exit = ExitKind::UndefinedInstruction.encode(length);
        assert_eq!(exit & 255, 7);
        if length == 4 {
            assert_eq!(
                ExitKind::decode(exit),
                Ok((ExitKind::UndefinedInstruction, 4))
            );
            assert_eq!(ExitKind::recover_pc(exit, 0x1_0000_1000), Ok(0x1_0000_1000));
        } else {
            assert!(ExitKind::decode(exit).is_err());
        }
    }
}
