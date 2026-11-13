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
    let mut bytes = vec![0xf0];
    if width == 2 {
        bytes.push(0x66);
    }
    if width == 8 {
        bytes.push(0x48);
    }
    if immediate {
        let field = match kind {
            Binary::Add => 0,
            Binary::Or => 1,
            Binary::And => 4,
            Binary::Sub => 5,
            Binary::Xor => 6,
        };
        bytes.extend([if width == 1 { 0x80 } else { 0x81 }, (field << 3) | 3]);
        bytes.extend([0xef, 0xbe, 0xad, 0xde].iter().take(if width == 1 {
            1
        } else if width == 2 {
            2
        } else {
            4
        }));
    } else {
        let opcode = match kind {
            Binary::Add => 0x00,
            Binary::Or => 0x08,
            Binary::And => 0x20,
            Binary::Sub => 0x28,
            Binary::Xor => 0x30,
        } + u8::from(width != 1);
        bytes.extend([opcode, 0x13]);
    }
    bytes
}

pub(super) fn immediate(width: usize) -> u64 {
    match width {
        1 => 0xffff_ffff_ffff_ffef,
        2 => 0xffff_ffff_ffff_beef,
        _ => 0xffff_ffff_dead_beef,
    }
}

pub(super) fn deferred() -> [u64; 4] {
    [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ]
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
    before.deferred = deferred();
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

#[test]
fn every_reachable_locked_binary_word_commits_once() {
    let mut captured = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for unaligned in [false, true] {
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
                    let before = input(&fixture, slot, SOURCE);
                    let mut materialized = before.clone();
                    materialized.materialize_flags().unwrap();
                    let (result, flags) = evaluate(kind, OLD, SOURCE, 4, materialized.flags);
                    let mut after = before.clone();
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let original_memory = fixture.bytes();
                    let mut committed_memory = original_memory.clone();
                    committed_memory[slot as usize..slot as usize + 4]
                        .copy_from_slice(&result.to_le_bytes()[..4]);
                    let code = fixture.publish(artifact.with_trap(offset));
                    let mut state = before.clone();
                    match fixture.execute(&code, &mut state) {
                        Stop::Fault(fault) => {
                            assert_eq!(fault.signal(), libc::SIGTRAP);
                            let committed = state.pc == after.pc;
                            assert_eq!(
                                architectural(state.clone()),
                                architectural((if committed { &after } else { &before }).clone()),
                                "lse={lse} {kind:?} unaligned={unaligned} offset={offset}"
                            );
                            assert_eq!(
                                &fixture.bytes(),
                                if committed {
                                    &committed_memory
                                } else {
                                    &original_memory
                                },
                                "lse={lse} {kind:?} unaligned={unaligned} offset={offset}"
                            );
                            captured += 1;
                        }
                        Stop::Boundary(ExitKind::Fallthrough) => {}
                        other => panic!("unexpected locked binary stop: {other:?}"),
                    }
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 LOCK Binary BRK captured={captured}");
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
