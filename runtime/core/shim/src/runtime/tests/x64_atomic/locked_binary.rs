use super::*;
use crate::ir::Binary;
use model::{add_flags, sub_flags};
use std::sync::Barrier;

pub(super) const OLD: u64 = 0x8000_0000_dead_beef;
pub(super) const SOURCE: u64 = 0x1234_5678_9abc_def0;
pub(super) const KINDS: [Binary; 5] = [
    Binary::Add,
    Binary::Sub,
    Binary::And,
    Binary::Or,
    Binary::Xor,
];

pub(super) fn encoding(kind: Binary, width: usize, immediate: bool) -> Vec<u8> {
    if immediate {
        let field = match kind {
            Binary::Add => 0,
            Binary::Or => 1,
            Binary::And => 4,
            Binary::Sub => 5,
            Binary::Xor => 6,
        };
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
            modrm(field, 3, true),
            &[0xef, 0xbe, 0xad, 0xde][..len],
        );
    }
    let opcode = match kind {
        Binary::Add => 0x00,
        Binary::Or => 0x08,
        Binary::And => 0x20,
        Binary::Sub => 0x28,
        Binary::Xor => 0x30,
    } + u8::from(width != 1);
    legacy(true, width, &[opcode], 0x13)
}

pub(super) fn immediate(width: usize) -> u64 {
    match width {
        1 => 0xffff_ffff_ffff_ffef,
        2 => 0xffff_ffff_ffff_beef,
        _ => 0xffff_ffff_dead_beef,
    }
}

pub(super) fn evaluate(kind: Binary, old: u64, right: u64, width: usize, flags: u64) -> (u64, u64) {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    let result = match kind {
        Binary::Add => old.wrapping_add(right),
        Binary::Sub => old.wrapping_sub(right),
        Binary::And => old & right,
        Binary::Or => old | right,
        Binary::Xor => old ^ right,
    } & mask;
    let flags = match kind {
        Binary::Add => add_flags(old, right, width, flags),
        Binary::Sub => sub_flags(old, right, width, flags),
        _ => {
            let sign = 1u64 << (width * 8 - 1);
            (flags & !0x8d5)
                | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
                | (u64::from(result == 0) << 6)
                | (u64::from(result & sign != 0) << 7)
        }
    };
    (result, flags)
}

pub(super) fn input(fixture: &Fixture, slot: u64, right: u64) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[2] = right;
    before.gpr[3] = slot;
    before.flags = 0xed7;
    before.deferred = DEFERRED_SUB;
    before
}

#[test]
fn all_locked_binary_kinds_cover_widths_backends_and_immediates() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                for immediate_form in [false, true] {
                    let bytes = encoding(kind, width, immediate_form);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for old in [0, 1, 0x80, 0xdead_beef, OLD, u64::MAX] {
                        for right in [0, 1, SOURCE, u64::MAX] {
                            if immediate_form && right != 0 {
                                continue;
                            }
                            fixture.write(SLOT, old);
                            let right = if immediate_form {
                                immediate(width)
                            } else {
                                right
                            };
                            let before = input(&fixture, SLOT, right);
                            let mut materialized = before.clone();
                            materialized.materialize_flags().unwrap();
                            let (result, flags) =
                                evaluate(kind, old, right, width, materialized.flags);
                            let mut after = before.clone();
                            after.flags = flags;
                            after.deferred = [0; 4];
                            after = finish(after, bytes.len());
                            let mut expected_memory = fixture.bytes();
                            expected_memory[SLOT as usize..SLOT as usize + width]
                                .copy_from_slice(&result.to_le_bytes()[..width]);
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "lse={lse} {kind:?} width={width} immediate={immediate_form} old={old:#x} right={right:#x}"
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

#[test]
fn unaligned_locked_binary_preserves_neighbors() {
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, false);
                let code = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(code);
                for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                    fixture.write_bytes(slot, &OLD.to_le_bytes()[..width]);
                    let before = input(&fixture, slot as u64, SOURCE);
                    let mut materialized = before.clone();
                    materialized.materialize_flags().unwrap();
                    let (result, flags) = evaluate(kind, OLD, SOURCE, width, materialized.flags);
                    let mut after = before.clone();
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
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

fn expected_binary(
    before: &Frame,
    kind: Binary,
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
fn every_reachable_locked_binary_word_commits_once() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            let bytes = encoding(kind, 4, false);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            for unaligned in [false, true] {
                let slot = if unaligned { SLOT + 1 } else { SLOT };
                let label = format!("lse={lse} {kind:?} unaligned={unaligned}");
                captured += fixture.every_word_matches_boundary(
                    &artifact,
                    BoundaryOptions::architectural(&label),
                    |fixture| {
                        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
                        let before = input(fixture, slot, SOURCE);
                        let (after, result) = expected_binary(&before, kind, OLD, 4, bytes.len());
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        write_slot(&mut committed_memory, slot as usize, result, 4);
                        BoundarySnapshot::memory(before, after, original_memory, committed_memory)
                    },
                );
            }
        }
    }
    eprintln!("x64 LOCK Binary BRK captured={captured}");
}

#[test]
fn load_faults_preserve_old_memory_and_allow_a_fresh_retry() {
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
                        FaultCase::load(slot, width, page, "locked-binary-load"),
                        |fixture| {
                            let before = input(fixture, SLOT, SOURCE);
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
                            let (after, result) =
                                expected_binary(before, kind, retry, width, bytes.len());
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
fn readonly_and_cross_page_writes_never_commit_partial_results() {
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
                        FaultCase::write(slot, protected, width, "locked-binary-store"),
                        |fixture| {
                            let before = input(fixture, slot as u64, SOURCE);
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
                            let (after, result) =
                                expected_binary(before, kind, retry, width, bytes.len());
                            write_slot(&mut memory, slot, result, width);
                            (after, memory)
                        },
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 LOCK Binary exact write faults and retries: {count}");
}

#[test]
fn locked_add_updates_are_not_lost_on_either_backend() {
    const THREADS: u64 = 4;
    const ROUNDS: u64 = 400;
    for lse in [false, true] {
        for slot in [SLOT, SLOT + 1] {
            let mut fixture = Fixture::new(CAPACITY);
            let mut bytes = encoding(Binary::Add, 8, true);
            let immediate = bytes.len() - 4;
            bytes[immediate..].copy_from_slice(&1u32.to_le_bytes());
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            fixture.write(slot, 0);
            let base = fixture.memory.base();
            let barrier = Barrier::new(THREADS as usize);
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
            assert_eq!(fixture.read(slot), THREADS * ROUNDS);
            eprintln!(
                "x64 LOCK ADD concurrency lse={lse} slot={slot:#x}: {} updates",
                THREADS * ROUNDS
            );
        }
    }
}
