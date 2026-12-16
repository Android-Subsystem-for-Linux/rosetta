//! 新访存族写回 SP 后，连续执行与分支入口都重新建立对齐事实。

use super::*;
use crate::runtime::tests::target;

fn program(harness: &mut Harness, words: &[u32]) -> Arc<Executable> {
    let source: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let artifact = Compiler::compile(Source::new(Isa::A64, PC, source).unwrap(), target()).unwrap();
    let executable = harness.publish(words[0], artifact);
    harness
        .source
        .extend(words[1..].iter().flat_map(|word| word.to_le_bytes()));
    executable
}

fn zero_offset(mut case: Case) -> Case {
    case.address = Addressing::Offset {
        base: 31,
        displacement: 0,
    };
    case.word &= if case.payload.registers().len() == 2 {
        !(127 << 15)
    } else {
        !(4095 << 10)
    };
    case
}

fn offset(mut case: Case, displacement: i64) -> Case {
    case.address = Addressing::Post {
        base: 31,
        displacement,
    };
    if case.payload.registers().len() == 2 {
        case.word = (case.word & !(127 << 15))
            | ((((displacement / case.bytes as i64) as u32) & 127) << 15);
    } else {
        case.word = (case.word & !(511 << 12)) | (((displacement as u32) & 511) << 12);
    }
    case
}

#[test]
fn pair_and_simd_sp_writeback_is_checked_before_a_following_memory_family() {
    let mut harness = Harness::new("pair-simd-sp-continuation");
    let mut window = Window::new();
    let first = [
        offset(Case::pair(false, 0, Access::Load, [16, 17], 31, 1), 4),
        offset(Case::pair(false, 2, Access::Store, [16, 17], 31, 1), 8),
        offset(Case::pair(false, 1, Access::Load, [16, 17], 31, 1), -4),
        offset(Case::pair(true, 0, Access::Load, [30, 31], 31, 1), 4),
        offset(Case::pair(true, 1, Access::Store, [30, 31], 31, 1), 8),
        offset(Case::pair(true, 2, Access::Store, [30, 31], 31, 1), 16),
        offset(Case::simd_single(0, Access::Load, 31, 31, 1), 1),
        offset(Case::simd_single(4, Access::Store, 31, 31, 1), -16),
    ];
    for first in first {
        for second in [
            zero_offset(Case::pair(false, 2, Access::Load, [27, 28], 31, 2)),
            zero_offset(Case::simd_single(4, Access::Load, 0, 31, 2)),
        ] {
            window.reset();
            let mut state = initial();
            let mut expected_memory = window.bytes().to_vec();
            let mut expected = first.after(&state, &mut expected_memory);
            let executable = program(&mut harness, &[first.word, second.word]);
            let result = unsafe {
                harness
                    .thread
                    .run(&executable, &mut state, window.base as u64)
            }
            .unwrap();
            if expected.sp.is_multiple_of(16) {
                assert_eq!(result, Stop::Boundary(ExitKind::Fallthrough));
                expected = second.after(&expected, &mut expected_memory);
                expected.pc = PC + 8;
            } else {
                let Stop::Fault(fault) = result else {
                    panic!("unaligned written SP must fault before next access")
                };
                assert_eq!(
                    (fault.signal(), fault.code(), fault.address()),
                    (libc::SIGBUS, libc::BUS_ADRALN, expected.sp)
                );
                assert!(fault.native_pc.is_some(), "hardware SP alignment fault");
                expected.pc = PC + 4;
            }
            architectural_eq(&state, &expected);
            assert_eq!(window.bytes(), expected_memory);
        }
    }
}

#[test]
fn pair_and_simd_branch_entries_do_not_inherit_skipped_sp_proofs() {
    let mut harness = Harness::new("pair-simd-sp-branch");
    let mut window = Window::new();
    for skipped in [
        Case::pair(false, 2, Access::Load, [16, 17], 31, 1),
        Case::simd_single(4, Access::Load, 31, 31, 1),
    ] {
        for target in [
            zero_offset(Case::pair(false, 2, Access::Store, [16, 17], 31, 2)),
            zero_offset(Case::simd_single(4, Access::Store, 31, 31, 2)),
        ] {
            window.reset();
            let mut state = initial();
            state.sp = 513;
            state.gpr[2] = 1;
            let mut expected = state.clone();
            expected.pc = PC + 8;
            let expected_memory = window.bytes().to_vec();
            let executable = program(&mut harness, &[0xb500_0042, skipped.word, target.word]);
            let Stop::Fault(fault) = unsafe {
                harness
                    .thread
                    .run(&executable, &mut state, window.base as u64)
            }
            .unwrap() else {
                panic!("branch target must check actual incoming SP")
            };
            assert_eq!(
                (fault.signal(), fault.code(), fault.address()),
                (libc::SIGBUS, libc::BUS_ADRALN, 513)
            );
            assert!(fault.native_pc.is_some(), "hardware SP alignment fault");
            architectural_eq(&state, &expected);
            assert_eq!(window.bytes(), expected_memory);
        }
    }
}

#[test]
fn indexed_simd_writeback_invalidates_cached_mapped_base() {
    let mut harness = Harness::new("indexed-simd-cached-base");
    let mut window = Window::new();
    // str xzr, [x2, #0x10] -> str q31, [x2, #0x18]! / [x2], #0x18 -> str xzr, [x2, #0x10]
    for (indexed_simd, q_offset) in [(0x3c81_8c5fu32, 0x18usize), (0x3c81_845fu32, 0x00usize)] {
        window.reset();
        let mut state = initial();
        let base = 0x100usize;
        state.gpr[2] = base as u64;
        state.q[31] = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00u128.to_le_bytes();
        let mut expected_memory = window.bytes().to_vec();
        expected_memory[base + 0x10..base + 0x18].fill(0);
        expected_memory[base + q_offset..base + q_offset + 16].copy_from_slice(&state.q[31]);
        expected_memory[base + 0x28..base + 0x30].fill(0);
        let executable = program(&mut harness, &[0xf900_085f, indexed_simd, 0xf900_085f]);
        let result = unsafe {
            harness
                .thread
                .run(&executable, &mut state, window.base as u64)
        }
        .unwrap();
        assert_eq!(result, Stop::Boundary(ExitKind::Fallthrough));
        assert_eq!(state.gpr[2], (base + 0x18) as u64);
        assert_eq!(window.bytes(), expected_memory);
    }
}
