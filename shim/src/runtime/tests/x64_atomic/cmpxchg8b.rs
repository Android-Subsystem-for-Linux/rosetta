use super::*;
use bit_test::{condition, deferred};

pub(super) const OLD: u64 = 0x8000_0000_dead_beef;
pub(super) const NEW: u64 = 0x1234_5678_9abc_def0;

pub(super) fn encoding(locked: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if locked {
        bytes.push(0xf0);
    }
    bytes.extend([0x0f, 0xc7, 0x0f]);
    bytes
}

pub(super) fn input(fixture: &Fixture, slot: u64, expected: u64) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = 0x1111_1111_0000_0000 | (expected & u64::from(u32::MAX));
    before.gpr[2] = 0x2222_2222_0000_0000 | ((expected >> 32) & u64::from(u32::MAX));
    before.gpr[3] = 0x3333_3333_0000_0000 | (NEW & u64::from(u32::MAX));
    before.gpr[1] = 0x4444_4444_0000_0000 | ((NEW >> 32) & u64::from(u32::MAX));
    before.gpr[7] = slot;
    before.flags = 0xed7;
    before.deferred = deferred();
    before
}

fn matches(before: &Frame, old: u64) -> bool {
    let expected =
        (before.gpr[0] & u64::from(u32::MAX)) | ((before.gpr[2] & u64::from(u32::MAX)) << 32);
    expected == old
}

pub(super) fn expected(before: &Frame, old: u64, length: usize) -> (Frame, u64) {
    let matches = matches(before, old);
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let mut after = before.clone();
    after.flags = (materialized.flags & !0x40) | (u64::from(matches) << 6);
    after.deferred = [0; 4];
    if !matches {
        after.gpr[0] = u64::from(old as u32);
        after.gpr[2] = u64::from((old >> 32) as u32);
    }
    (finish(after, length), if matches { NEW } else { old })
}

#[test]
fn memory_values_cover_success_failure_alignment_and_both_backends() {
    for lse in [false, true] {
        for locked in [false, true] {
            let bytes = encoding(locked);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(artifact);
            for slot in (SLOT..SLOT + 32).chain([0x7000 - 3]) {
                for old in [OLD, 0, u64::MAX, 0x1234_5678_9abc_def0] {
                    for expected_pair in [old, old ^ 1, old ^ (1 << 32), old ^ 0xffff] {
                        fixture.write(slot, old);
                        let before = input(&fixture, slot, expected_pair);
                        let (after, memory) = expected(&before, old, bytes.len());
                        let mut expected_memory = fixture.bytes();
                        expected_memory[slot as usize..slot as usize + 8]
                            .copy_from_slice(&memory.to_le_bytes());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "lse={lse} locked={locked} slot={slot:#x} old={old:#x} expected={expected_pair:#x}"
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
fn every_condition_observes_only_the_new_zf_and_all_flag_patches() {
    let mut fixture = Fixture::new(CAPACITY);
    for success in [false, true] {
        for condition_code in 0..16 {
            let mut bytes = encoding(true);
            bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
            let code = fixture.code(PC, &bytes);
            for patch in 0..3 {
                let old = if success { OLD } else { OLD ^ 1 };
                fixture.write(SLOT, old);
                let mut before = input(&fixture, SLOT, OLD);
                match patch {
                    1 => {
                        before.flags = 0x202;
                        before.deferred = [0; 4];
                    }
                    2 => {
                        before.deferred[3] |= 0x1000 | 0x2000 | 0x4000 | 0x8000;
                    }
                    _ => {}
                }
                let (mut after, _) = expected(&before, old, bytes.len());
                let predicate = condition(after.flags, condition_code);
                write_width(&mut after, 2, u64::from(predicate), 1);
                let mut expected_memory = fixture.bytes();
                if success {
                    expected_memory[SLOT as usize..SLOT as usize + 8]
                        .copy_from_slice(&NEW.to_le_bytes());
                }
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "success={success} condition={condition_code} patch={patch}"
                );
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), expected_memory);
            }
        }
    }
}

#[test]
fn consecutive_pairs_replace_zf_and_preserve_the_other_patch() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut bytes = encoding(true);
    bytes.extend(encoding(true));
    bytes.extend([0x0f, 0x94, 0xc2]);
    let code = fixture.code(PC, &bytes);
    fixture.write(SLOT, OLD);
    let mut before = input(&fixture, SLOT, OLD);
    before.deferred[3] |= 0x1000 | 0x2000;
    let (first, _) = expected(&before, OLD, encoding(true).len());
    let (mut after, _) = expected(&first, NEW, bytes.len());
    write_width(&mut after, 2, 0, 1);
    let mut expected_memory = fixture.bytes();
    expected_memory[SLOT as usize..SLOT as usize + 8].copy_from_slice(&NEW.to_le_bytes());
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, after);
    assert_eq!(fixture.bytes(), expected_memory);
}

#[test]
fn every_reachable_pair_word_commits_once_with_exact_registers_and_flags() {
    let mut captured = 0;
    for lse in [false, true] {
        for unaligned in [false, true] {
            for success in [false, true] {
                let bytes = encoding(true);
                let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
                let mut fixture = Fixture::new(CAPACITY);
                let slot = if unaligned { SLOT + 1 } else { SLOT };
                for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                    if index != 0 && index % 16 == 0 {
                        drop(fixture);
                        fixture = Fixture::new(CAPACITY);
                    }
                    let old = if success { OLD } else { OLD ^ 1 };
                    fixture.write(slot, OLD);
                    let before = input(&fixture, slot, old);
                    let (after, result) = expected(&before, OLD, bytes.len());
                    let original_memory = fixture.bytes();
                    let mut committed_memory = original_memory.clone();
                    committed_memory[slot as usize..slot as usize + 8]
                        .copy_from_slice(&result.to_le_bytes());
                    let code = fixture.publish(artifact.with_trap(offset));
                    let mut state = before.clone();
                    match fixture.execute(&code, &mut state) {
                        Stop::Fault(fault) => {
                            assert_eq!(fault.signal(), libc::SIGTRAP);
                            let committed = state.pc == after.pc;
                            assert_eq!(
                                architectural(state.clone()),
                                architectural((if committed { &after } else { &before }).clone()),
                                "lse={lse} unaligned={unaligned} success={success} offset={offset}"
                            );
                            assert_eq!(
                                &fixture.bytes(),
                                if committed {
                                    &committed_memory
                                } else {
                                    &original_memory
                                },
                                "lse={lse} unaligned={unaligned} success={success} offset={offset}"
                            );
                            captured += 1;
                        }
                        Stop::Boundary(ExitKind::Fallthrough) => {}
                        other => panic!("unexpected CMPXCHG8B stop: {other:?}"),
                    }
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 CMPXCHG8B BRK captured={captured}");
}

#[test]
fn real_threads_allow_only_one_initial_pair_swap() {
    const THREADS: u64 = 4;
    for _ in 0..32 {
        for lse in [false, true] {
            for slot in [SLOT, SLOT + 1] {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.publish(Fixture::artifact(
                    PC,
                    &encoding(true),
                    Fixture::x64_target(lse),
                ));
                fixture.write(slot, 0);
                let base = fixture.memory.base();
                let barrier = std::sync::Barrier::new(THREADS as usize);
                let template = input(&fixture, slot, 0);
                let mut states = Vec::new();
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for thread in 0..THREADS {
                        let code = &code;
                        let barrier = &barrier;
                        let template = &template;
                        handles.push(scope.spawn(move || {
                            let token = 0x1234_5678_0000_0000 | (thread + 1);
                            let mut execution = ExecutionThread::new().unwrap();
                            let mut state = template.clone();
                            state.gpr[3] = token & u64::from(u32::MAX);
                            state.gpr[1] = token >> 32;
                            state.window_base = base;
                            barrier.wait();
                            // SAFETY: The scoped fixture and code outlive this finite execution.
                            assert_eq!(
                                unsafe { execution.run(code, &mut state, base) }.unwrap(),
                                Stop::Boundary(ExitKind::Fallthrough)
                            );
                            (state, token)
                        }));
                    }
                    for handle in handles {
                        states.push(handle.join().unwrap());
                    }
                });
                let memory = fixture.read(slot);
                let winners: Vec<_> = states
                    .iter()
                    .filter(|(state, _)| state.flags & 0x40 != 0)
                    .collect();
                assert_eq!(winners.len(), 1, "lse={lse} slot={slot:#x}");
                assert_eq!(memory, winners[0].1);
                for (state, token) in states {
                    let old = (state.gpr[0] & u64::from(u32::MAX))
                        | ((state.gpr[2] & u64::from(u32::MAX)) << 32);
                    if state.flags & 0x40 == 0 {
                        assert!(old == 0 || old == memory, "stale pair {old:#x}");
                    } else {
                        assert_eq!(old, 0);
                    }
                    assert_eq!(state.gpr[3], token & u64::from(u32::MAX));
                    assert_eq!(state.gpr[1], token >> 32);
                }
            }
        }
    }
}
