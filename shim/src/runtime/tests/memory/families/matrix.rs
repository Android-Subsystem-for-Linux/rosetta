//! 普通执行矩阵同时比较完整架构现场和整个可访问数据页。

use super::*;
use crate::runtime::tests::target;

fn execute(harness: &mut Harness, window: &mut Window, case: Case) {
    window.reset();
    let mut state = before(&case);
    let mut expected_memory = window.bytes().to_vec();
    let expected = case.after(&state, &mut expected_memory);
    assert_eq!(
        harness.execute(case.word, &mut state, window.bytes_mut()),
        Stop::Boundary(ExitKind::Fallthrough),
        "{case:?}"
    );
    architectural_eq(&state, &expected);
    assert_eq!(window.bytes(), expected_memory, "{case:?}");
}

#[test]
fn gpr_pairs_cover_width_sign_protected_data_writeback_and_alias_policy() {
    let mut harness = Harness::new("gpr-pairs");
    let mut window = Window::new();
    for size in 0..=2 {
        for access in [Access::Load, Access::Store] {
            if size == 1 && access == Access::Store {
                continue;
            }
            for base in [1, 16, 17, 18, 27, 28, 31] {
                for registers in [
                    [0, 1],
                    [16, 17],
                    [16, 16],
                    [18, 27],
                    [27, 28],
                    [28, 16],
                    [31, 17],
                    [16, 31],
                    [31, 31],
                ] {
                    if access == Access::Load && registers[0] == registers[1] {
                        continue;
                    }
                    for mode in 1..=3 {
                        execute(
                            &mut harness,
                            &mut window,
                            Case::pair(false, size, access, registers, base, mode),
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn simd_single_loads_clear_high_bits_and_stores_keep_other_lanes() {
    let mut harness = Harness::new("simd-single");
    let mut window = Window::new();
    for size in 0..=4 {
        for access in [Access::Load, Access::Store] {
            for base in [1, 16, 17, 18, 27, 28, 31] {
                for register in [0, 1, 16, 17, 18, 27, 28, 31] {
                    for mode in 0..=3 {
                        execute(
                            &mut harness,
                            &mut window,
                            Case::simd_single(size, access, register, base, mode),
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn simd_pairs_and_literals_cover_q31_and_protected_bases() {
    let mut harness = Harness::new("simd-pair-literal");
    let mut window = Window::new();
    for size in 0..=2 {
        for access in [Access::Load, Access::Store] {
            for base in [1, 16, 17, 18, 27, 28, 31] {
                for registers in [[0, 1], [16, 17], [30, 31], [31, 0], [31, 31]] {
                    if access == Access::Load && registers[0] == registers[1] {
                        continue;
                    }
                    for mode in 1..=3 {
                        execute(
                            &mut harness,
                            &mut window,
                            Case::pair(true, size, access, registers, base, mode),
                        );
                    }
                }
            }
        }
        for register in [0, 16, 31] {
            execute(
                &mut harness,
                &mut window,
                Case::simd_literal(size, register),
            );
        }
    }
}

#[test]
fn simd_register_offsets_preserve_extension_shift_and_all_gpr_state() {
    let mut harness = Harness::new("simd-register-offset");
    let mut window = Window::new();
    for size in 0..=4 {
        for access in [Access::Load, Access::Store] {
            for (base, index) in [
                (1, 16),
                (16, 17),
                (17, 18),
                (18, 27),
                (27, 28),
                (28, 16),
                (31, 17),
                (28, 31),
                (31, 31),
                (1, 1),
                (28, 28),
            ] {
                for register in [0, 31] {
                    for extend in [2, 3, 6, 7] {
                        for scaled in [false, true] {
                            execute(
                                &mut harness,
                                &mut window,
                                Case::simd_index(
                                    size, access, register, base, index, extend, scaled,
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn duplicate_load_pair_destinations_are_explicit_invalid_instructions() {
    for simd in [false, true] {
        for size in 0..=2 {
            for register in [0, 16, 31] {
                for mode in 1..=3 {
                    let case = Case::pair(simd, size, Access::Load, [register, register], 1, mode);
                    assert!(
                        matches!(
                            crate::frontend::decode(
                                Isa::A64,
                                &case.word.to_le_bytes(),
                                PC,
                                target().guest_a64()
                            ),
                            Err(crate::frontend::DecodeError::Invalid { .. })
                        ),
                        "{case:?}"
                    );
                }
            }
        }
    }
}
