use super::*;
use crate::ir::{Binary, CarryBinaryKind, Width};
use locked_binary::{OLD, SOURCE, immediate};

pub(super) const KINDS: [CarryBinaryKind; 2] = [CarryBinaryKind::Add, CarryBinaryKind::Subtract];

pub(super) fn encoding(kind: CarryBinaryKind, width: usize, immediate_form: bool) -> Vec<u8> {
    if immediate_form {
        let ext = if kind == CarryBinaryKind::Add { 2 } else { 3 };
        let len = if width == 1 {
            1
        } else if width == 2 {
            2
        } else {
            4
        };
        return legacy_imm(
            true,
            width,
            &[if width == 1 { 0x80 } else { 0x81 }],
            modrm(ext, 3, true),
            &[0xef, 0xbe, 0xad, 0xde][..len],
        );
    }
    let opcode = (if kind == CarryBinaryKind::Add {
        0x10
    } else {
        0x18
    }) + u8::from(width != 1);
    legacy(true, width, &[opcode], 0x13)
}

pub(super) fn input(fixture: &Fixture, slot: u64, right: u64, carry: u64) -> Frame {
    let mut before = locked_binary::input(fixture, slot, right);
    if carry == 0 {
        before.deferred = [0, 0, 0, Binary::Add.flag_tag(Width::Word)];
    }
    before
}

pub(super) fn evaluate(
    kind: CarryBinaryKind,
    old: u64,
    right: u64,
    width: usize,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b, old_carry) = (old & mask, right & mask, flags & 1);
    let (result, carry, overflow) = match kind {
        CarryBinaryKind::Add => {
            let full = u128::from(a) + u128::from(b) + u128::from(old_carry);
            let result = full as u64 & mask;
            (
                result,
                full > u128::from(mask),
                (!(a ^ b) & (a ^ result) & sign) != 0,
            )
        }
        CarryBinaryKind::Subtract => {
            let result = a.wrapping_sub(b).wrapping_sub(old_carry) & mask;
            (
                result,
                u128::from(a) < u128::from(b) + u128::from(old_carry),
                ((a ^ b) & (a ^ result) & sign) != 0,
            )
        }
    };
    let flags = (flags & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11);
    (result, flags)
}

fn execute(fixture: &mut Fixture, code: &Executable, state: &mut Frame, details: &str) -> Stop {
    // SAFETY: The fixture owns the window and finite code; details preserves the failing offset.
    unsafe { fixture.thread.run(code, state, fixture.memory.base()) }.unwrap_or_else(|error| {
        panic!(
            "{details}: {error:?} pc={:#x} deferred={:x?}",
            state.pc, state.deferred
        )
    })
}

pub(super) fn expected(
    before: &Frame,
    kind: CarryBinaryKind,
    old: u64,
    width: usize,
    length: usize,
) -> (Frame, u64) {
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let (result, flags) = evaluate(kind, old, before.gpr[2], width, materialized.flags);
    let mut after = before.clone();
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result)
}

#[test]
fn locked_carry_covers_old_cf_widths_backends_and_immediates() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                for immediate_form in [false, true] {
                    let bytes = encoding(kind, width, immediate_form);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for old in [0, 1, 0x7f, 0x80, OLD, u64::MAX] {
                        for right in [0, 1, SOURCE, u64::MAX] {
                            if immediate_form && right != 0 {
                                continue;
                            }
                            for carry in [0, 1] {
                                fixture.write(SLOT, old);
                                let right = if immediate_form {
                                    immediate(width)
                                } else {
                                    right
                                };
                                let before = input(&fixture, SLOT, right, carry);
                                let (after, result) =
                                    expected(&before, kind, old, width, bytes.len());
                                let mut expected_memory = fixture.bytes();
                                expected_memory[SLOT as usize..SLOT as usize + width]
                                    .copy_from_slice(&result.to_le_bytes()[..width]);
                                let mut state = before;
                                assert_eq!(
                                    fixture.execute(&code, &mut state),
                                    Stop::Boundary(ExitKind::Fallthrough),
                                    "lse={lse} {kind:?} width={width} immediate={immediate_form} old={old:#x} right={right:#x} cf={carry}"
                                );
                                assert_eq!(state, after);
                                assert_eq!(fixture.bytes(), expected_memory);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn unaligned_locked_carry_preserves_neighbors() {
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, false);
                let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(code);
                for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                    fixture.write_bytes(slot, &OLD.to_le_bytes()[..width]);
                    let before = input(&fixture, slot as u64, SOURCE, 1);
                    let (after, result) = expected(&before, kind, OLD, width, bytes.len());
                    let mut expected_memory = fixture.bytes();
                    expected_memory[slot..slot + width]
                        .copy_from_slice(&result.to_le_bytes()[..width]);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

fn check_locked_carry_traps(
    fixture: &mut Fixture,
    kind: CarryBinaryKind,
    lse: bool,
    slot: u64,
    carry: u64,
    verify_completion: bool,
    label: &str,
) -> usize {
    let bytes = encoding(kind, 4, false);
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
    let normal = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new(label),
        |fixture| {
            fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
            let before = input(fixture, slot, SOURCE, carry);
            let (after, result) = expected(&before, kind, OLD, 4, bytes.len());
            let original_memory = fixture.bytes();
            let mut committed_memory = original_memory.clone();
            write_slot(&mut committed_memory, slot as usize, result, 4);
            (
                before.clone(),
                (before, after, original_memory, committed_memory),
            )
        },
        |fixture, offset, mut state, (before, after, original_memory, committed_memory)| {
            let committed = state.pc == after.pc;
            assert_eq!(
                architectural(state.clone()),
                architectural((if committed { &after } else { &before }).clone()),
                "{label} offset={offset}"
            );
            assert_eq!(
                &fixture.bytes(),
                if committed {
                    &committed_memory
                } else {
                    &original_memory
                },
                "{label} offset={offset}"
            );
            if !committed {
                assert_eq!(
                    execute(
                        fixture,
                        &normal,
                        &mut state,
                        &format!("retry {label} offset={offset}")
                    ),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "retry {label} offset={offset}"
                );
                assert_eq!(state, after, "retry {label} offset={offset}");
                assert_eq!(
                    fixture.bytes(),
                    committed_memory,
                    "retry {label} offset={offset}"
                );
            }
        },
        |fixture, offset, state, (_, after, _, committed_memory)| {
            if verify_completion {
                assert_eq!(state, after, "{label} offset={offset}");
                assert_eq!(fixture.bytes(), committed_memory, "{label} offset={offset}");
            }
        },
    )
}

#[test]
fn every_reachable_locked_carry_word_commits_once_with_old_cf() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for unaligned in [false, true] {
                let slot = if unaligned { SLOT + 1 } else { SLOT };
                for carry in [0, 1] {
                    let label = format!("lse={lse} {kind:?} unaligned={unaligned} cf={carry}");
                    captured += check_locked_carry_traps(
                        &mut fixture,
                        kind,
                        lse,
                        slot,
                        carry,
                        false,
                        &label,
                    );
                }
            }
        }
    }
    eprintln!("x64 LOCK ADC/SBB BRK captured={captured}");
}

#[test]
fn straight_line_binary_cf_fast_path_matches_generic_execution() {
    for lse in [false, true] {
        for subtract in [false, true] {
            for kind in KINDS {
                for carry in [0, 1] {
                    let old = if subtract {
                        1 - carry
                    } else if carry == 0 {
                        0
                    } else {
                        u64::MAX
                    };
                    let right = 1;
                    let mut bytes = vec![if subtract { 0x29 } else { 0x01 }, 0xd1];
                    bytes.extend(encoding(kind, 4, false));
                    let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.publish(code);
                    fixture.write(SLOT, OLD);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[1] = old;
                    before.gpr[2] = right;
                    before.gpr[3] = SLOT;
                    before.flags = 0xed7;
                    let (first, first_flags) = if subtract {
                        (
                            old.wrapping_sub(right) as u32 as u64,
                            model::sub_flags(old, right, 4, before.flags),
                        )
                    } else {
                        (
                            old.wrapping_add(right) as u32 as u64,
                            model::add_flags(old, right, 4, before.flags),
                        )
                    };
                    assert_eq!(first_flags & 1, carry);
                    let (result, flags) = evaluate(kind, OLD, right, 4, first_flags);
                    let mut after = before.clone();
                    after.gpr[1] = first;
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut expected_memory = fixture.bytes();
                    expected_memory[SLOT as usize..SLOT as usize + 4]
                        .copy_from_slice(&result.to_le_bytes()[..4]);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "lse={lse} subtract={subtract} {kind:?} cf={carry}"
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

#[test]
fn repeated_generic_capture_traps_keep_flags_and_retry_states_valid() {
    let mut fixture = Fixture::new(CAPACITY);
    for round in 0..100 {
        let label = format!("round={round}");
        check_locked_carry_traps(
            &mut fixture,
            CarryBinaryKind::Add,
            false,
            SLOT,
            1,
            true,
            &label,
        );
    }
    eprintln!("x64 generic CF capture: 100 complete trap/retry rounds");
}

#[test]
fn load_faults_preserve_old_cf_memory_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width, false);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::load(slot, width, page, "locked-carry-load"),
                        |fixture| {
                            let before = input(fixture, SLOT, SOURCE, 1);
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, OLD, width);
                            fixture.write_bytes(0, &memory);
                            (before, memory)
                        },
                        |fixture, before| {
                            let retry = OLD ^ 0xffff;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, retry, width);
                            fixture.write_bytes(0, &memory);
                            let (after, result) = expected(before, kind, retry, width, bytes.len());
                            write_slot(&mut memory, slot, result, width);
                            (after, memory)
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn readonly_and_cross_page_writes_preserve_old_cf_and_memory() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width, false);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for (slot, protected) in write_positions(width) {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::write(slot, protected, width, "locked-carry-store"),
                        |fixture| {
                            let before = input(fixture, slot as u64, SOURCE, 1);
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, OLD, width);
                            fixture.write_bytes(0, &memory);
                            (before, memory)
                        },
                        |fixture, before| {
                            let retry = OLD ^ 0xffff;
                            let mut memory = fixture.bytes();
                            write_slot(&mut memory, slot, retry, width);
                            fixture.write_bytes(0, &memory);
                            let (after, result) = expected(before, kind, retry, width, bytes.len());
                            write_slot(&mut memory, slot, result, width);
                            (after, memory)
                        },
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 LOCK ADC/SBB exact write faults and retries: {count}");
}

#[test]
fn real_contention_never_uses_a_previous_carry_tag_as_old_cf() {
    const THREADS: u64 = 4;
    const ROUNDS: u64 = 400;
    for lse in [false, true] {
        for kind in KINDS {
            for slot in [SLOT, SLOT + 1] {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(Fixture::artifact(
                    PC,
                    &encoding(kind, 8, false),
                    Fixture::x64_target(lse),
                ));
                fixture.write(slot, 0);
                let base = fixture.memory.base();
                let barrier = std::sync::Barrier::new(THREADS as usize);
                std::thread::scope(|scope| {
                    for _ in 0..THREADS {
                        let code = &code;
                        let barrier = &barrier;
                        scope.spawn(move || {
                            let mut execution = ExecutionThread::new().unwrap();
                            barrier.wait();
                            for _ in 0..ROUNDS {
                                let mut state = frame(Isa::X64);
                                state.pc = PC;
                                state.gpr[2] = 1;
                                state.gpr[3] = slot;
                                state.gpr[4] = STACK;
                                state.flags = 0x202;
                                state.window_base = base;
                                assert_eq!(
                                    unsafe { execution.run(code, &mut state, base) }.unwrap(),
                                    Stop::Boundary(ExitKind::Fallthrough)
                                );
                            }
                        });
                    }
                });
                let expected = if kind == CarryBinaryKind::Add {
                    THREADS * ROUNDS
                } else {
                    (THREADS * ROUNDS).wrapping_neg()
                };
                assert_eq!(
                    fixture.read(slot),
                    expected,
                    "lse={lse} {kind:?} slot={slot:#x}"
                );
                eprintln!(
                    "x64 LOCK carry contention lse={lse} {kind:?} slot={slot:#x}: {expected}"
                );
            }
        }
    }
}
