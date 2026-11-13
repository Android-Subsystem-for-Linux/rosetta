use super::*;
use crate::ir::{Binary, CarryBinaryKind, Width};
use locked_binary::{OLD, SOURCE, immediate};

pub(super) const KINDS: [CarryBinaryKind; 2] = [CarryBinaryKind::Add, CarryBinaryKind::Subtract];

pub(super) fn encoding(kind: CarryBinaryKind, width: usize, immediate_form: bool) -> Vec<u8> {
    let mut bytes = vec![0xf0];
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    if immediate_form {
        bytes.extend([
            if width == 1 { 0x80 } else { 0x81 },
            (if kind == CarryBinaryKind::Add { 2 } else { 3 } << 3) | 3,
        ]);
        bytes.extend([0xef, 0xbe, 0xad, 0xde].iter().take(if width == 1 {
            1
        } else if width == 2 {
            2
        } else {
            4
        }));
    } else {
        bytes.extend([
            (if kind == CarryBinaryKind::Add {
                0x10
            } else {
                0x18
            }) + u8::from(width != 1),
            0x13,
        ]);
    }
    bytes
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

#[test]
fn every_reachable_locked_carry_word_commits_once_with_old_cf() {
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for unaligned in [false, true] {
                for carry in [0, 1] {
                    let bytes = encoding(kind, 4, false);
                    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                    let mut fixture = Fixture::new(CAPACITY);
                    let slot = if unaligned { SLOT + 1 } else { SLOT };
                    for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                        if index != 0 && index % 16 == 0 {
                            drop(fixture);
                            fixture = Fixture::new(CAPACITY);
                        }
                        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
                        let before = input(&fixture, slot, SOURCE, carry);
                        let (after, result) = expected(&before, kind, OLD, 4, bytes.len());
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        committed_memory[slot as usize..slot as usize + 4]
                            .copy_from_slice(&result.to_le_bytes()[..4]);
                        let code = fixture.publish(artifact.with_trap(offset));
                        let mut state = before.clone();
                        match execute(
                            &mut fixture,
                            &code,
                            &mut state,
                            &format!(
                                "trap lse={lse} {kind:?} unaligned={unaligned} cf={carry} offset={offset}"
                            ),
                        ) {
                            Stop::Fault(fault) => {
                                assert_eq!(fault.signal(), libc::SIGTRAP);
                                let committed = state.pc == after.pc;
                                assert_eq!(
                                    architectural(state.clone()),
                                    architectural(
                                        (if committed { &after } else { &before }).clone()
                                    ),
                                    "lse={lse} {kind:?} unaligned={unaligned} cf={carry} offset={offset}"
                                );
                                assert_eq!(
                                    &fixture.bytes(),
                                    if committed {
                                        &committed_memory
                                    } else {
                                        &original_memory
                                    },
                                    "lse={lse} {kind:?} unaligned={unaligned} cf={carry} offset={offset}"
                                );
                                if !committed {
                                    let normal = fixture.publish(Fixture::artifact(
                                        PC,
                                        &bytes,
                                        Fixture::x64_target(lse),
                                    ));
                                    assert_eq!(
                                        execute(
                                            &mut fixture,
                                            &normal,
                                            &mut state,
                                            &format!(
                                                "retry lse={lse} {kind:?} unaligned={unaligned} cf={carry} offset={offset}"
                                            ),
                                        ),
                                        Stop::Boundary(ExitKind::Fallthrough),
                                        "retry lse={lse} {kind:?} unaligned={unaligned} cf={carry} offset={offset}"
                                    );
                                    assert_eq!(state, after, "retry offset={offset}");
                                    assert_eq!(
                                        fixture.bytes(),
                                        committed_memory,
                                        "retry offset={offset}"
                                    );
                                }
                                captured += 1;
                            }
                            Stop::Boundary(ExitKind::Fallthrough) => {}
                            other => panic!("unexpected LOCK carry stop: {other:?}"),
                        }
                    }
                }
            }
        }
    }
    assert!(captured > 0);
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
    let kind = CarryBinaryKind::Add;
    let lse = false;
    let carry = 1;
    let bytes = encoding(kind, 4, false);
    let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
    for round in 0..100 {
        let mut fixture = Fixture::new(CAPACITY);
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            fixture.write(SLOT, OLD);
            let before = input(&fixture, SLOT, SOURCE, carry);
            let (after, result) = expected(&before, kind, OLD, 4, bytes.len());
            let original_memory = fixture.bytes();
            let mut committed_memory = original_memory.clone();
            committed_memory[SLOT as usize..SLOT as usize + 4]
                .copy_from_slice(&result.to_le_bytes()[..4]);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            let details = format!("round={round} offset={offset}");
            match execute(&mut fixture, &code, &mut state, &details) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{details}");
                    let committed = state.pc == after.pc;
                    assert_eq!(
                        architectural(state.clone()),
                        architectural((if committed { &after } else { &before }).clone()),
                        "{details}"
                    );
                    assert_eq!(
                        &fixture.bytes(),
                        if committed {
                            &committed_memory
                        } else {
                            &original_memory
                        },
                        "{details}"
                    );
                    if !committed {
                        let normal = fixture.publish(Fixture::artifact(
                            PC,
                            &bytes,
                            Fixture::x64_target(lse),
                        ));
                        assert_eq!(
                            execute(&mut fixture, &normal, &mut state, &details),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{details}"
                        );
                        assert_eq!(state, after, "{details}");
                        assert_eq!(fixture.bytes(), committed_memory, "{details}");
                    }
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(state, after, "{details}");
                    assert_eq!(fixture.bytes(), committed_memory, "{details}");
                }
                other => panic!("{details}: {other:?}"),
            }
        }
    }
    eprintln!("x64 generic CF capture: 100 complete trap/retry rounds");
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
