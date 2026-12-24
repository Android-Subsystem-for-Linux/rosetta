use super::*;
use crate::ir::{UnaryKind, Width};
use locked_binary::OLD;

pub(super) const KINDS: [UnaryKind; 4] = [
    UnaryKind::Not,
    UnaryKind::Neg,
    UnaryKind::Inc,
    UnaryKind::Dec,
];

pub(super) fn encoding(kind: UnaryKind, width: usize) -> Vec<u8> {
    let (inc_dec, ext) = match kind {
        UnaryKind::Inc => (true, 0),
        UnaryKind::Dec => (true, 1),
        UnaryKind::Not => (false, 2),
        UnaryKind::Neg => (false, 3),
    };
    unary_group(inc_dec, true, width, ext, 3, true)
}

pub(super) fn input(fixture: &Fixture, slot: u64, carry: u64) -> Frame {
    let mut before = locked_binary::input(fixture, slot, 0);
    if carry == 0 {
        before.deferred = [0, 0, 0, crate::ir::Binary::Add.flag_tag(Width::Word)];
    }
    before
}

pub(super) fn evaluate(kind: UnaryKind, old: u64, width: usize, flags: u64) -> (u64, u64) {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    match kind {
        UnaryKind::Not => (!old & mask, flags),
        UnaryKind::Neg => (
            old.wrapping_neg() & mask,
            model::sub_flags(0, old, width, flags),
        ),
        UnaryKind::Inc => {
            let result = old.wrapping_add(1) & mask;
            let updated = model::add_flags(old, 1, width, flags);
            (result, (updated & !1) | (flags & 1))
        }
        UnaryKind::Dec => {
            let result = old.wrapping_sub(1) & mask;
            let updated = model::sub_flags(old, 1, width, flags);
            (result, (updated & !1) | (flags & 1))
        }
    }
}

pub(super) fn expected(
    before: &Frame,
    kind: UnaryKind,
    old: u64,
    width: usize,
    length: usize,
) -> (Frame, u64) {
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let (result, flags) = evaluate(kind, old, width, materialized.flags);
    let mut after = before.clone();
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result)
}

#[test]
fn locked_unary_covers_widths_backends_values_and_old_cf() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for old in [0, 1, 0x7f, 0x80, OLD, u64::MAX] {
                    for carry in [0, 1] {
                        fixture.write(SLOT, old);
                        let before = input(&fixture, SLOT, carry);
                        let (after, result) = expected(&before, kind, old, width, bytes.len());
                        let mut expected_memory = fixture.bytes();
                        expected_memory[SLOT as usize..SLOT as usize + width]
                            .copy_from_slice(&result.to_le_bytes()[..width]);
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "lse={lse} {kind:?} width={width} old={old:#x} cf={carry}"
                        );
                        assert_eq!(state, after);
                        assert_eq!(fixture.bytes(), expected_memory);
                    }
                }
            }
        }
    }
}

#[test]
fn unaligned_locked_unary_preserves_neighbors() {
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width);
                let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(code);
                for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                    fixture.write_bytes(slot, &OLD.to_le_bytes()[..width]);
                    let before = input(&fixture, slot as u64, 1);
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
fn every_reachable_locked_unary_word_commits_once() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            let bytes = encoding(kind, 4);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            for unaligned in [false, true] {
                let slot = if unaligned { SLOT + 1 } else { SLOT };
                let label = format!("lse={lse} {kind:?} unaligned={unaligned}");
                captured += fixture.every_word_matches_boundary(
                    &artifact,
                    BoundaryOptions::architectural(&label),
                    |fixture| {
                        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
                        let before = input(fixture, slot, 1);
                        let (after, result) = expected(&before, kind, OLD, 4, bytes.len());
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        write_slot(&mut committed_memory, slot as usize, result, 4);
                        BoundarySnapshot::memory(before, after, original_memory, committed_memory)
                    },
                );
            }
        }
    }
    eprintln!("x64 LOCK unary BRK captured={captured}");
}

#[test]
fn load_faults_preserve_old_state_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::load(slot, width, page, "locked-unary-load"),
                        |fixture| {
                            let before = input(fixture, SLOT, 1);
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
fn readonly_and_cross_page_writes_never_partially_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for (slot, protected) in write_positions(width) {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::write(slot, protected, width, "locked-unary-store"),
                        |fixture| {
                            let before = input(fixture, slot as u64, 1);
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
    eprintln!("x64 LOCK unary exact write faults and retries: {count}");
}

#[test]
fn locked_inc_dec_updates_survive_real_contention() {
    const THREADS: u64 = 4;
    const ROUNDS: u64 = 400;
    for lse in [false, true] {
        for kind in [UnaryKind::Inc, UnaryKind::Dec] {
            for slot in [SLOT, SLOT + 1] {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(Fixture::artifact(
                    PC,
                    &encoding(kind, 8),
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
                                state.gpr[3] = slot;
                                state.gpr[4] = STACK;
                                state.flags = 0x203;
                                state.window_base = base;
                                assert_eq!(
                                    unsafe { execution.run(code, &mut state, base) }.unwrap(),
                                    Stop::Boundary(ExitKind::Fallthrough)
                                );
                            }
                        });
                    }
                });
                let expected = if kind == UnaryKind::Inc {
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
                    "x64 LOCK unary contention lse={lse} {kind:?} slot={slot:#x}: {expected}"
                );
            }
        }
    }
}
