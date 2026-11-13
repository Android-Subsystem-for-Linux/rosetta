use super::*;
use crate::runtime::execution::X64_SOFTWARE_GP_ESR;
use bit_test::{condition, deferred};

pub(super) const OLD_LOW: u64 = 0xdead_beef_9abc_def0;
pub(super) const OLD_HIGH: u64 = 0x8000_0000_1234_5678;
pub(super) const NEW_LOW: u64 = 0x0123_4567_89ab_cdef;
pub(super) const NEW_HIGH: u64 = 0xfedc_ba98_7654_3210;

pub(super) fn encoding(locked: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    if locked {
        bytes.push(0xf0);
    }
    bytes.extend([0x48, 0x0f, 0xc7, 0x0f]);
    bytes
}

pub(super) fn input(fixture: &Fixture, slot: u64, expected: [u64; 2]) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = expected[0];
    before.gpr[2] = expected[1];
    before.gpr[3] = NEW_LOW;
    before.gpr[1] = NEW_HIGH;
    before.gpr[7] = slot;
    before.flags = 0xed7;
    before.deferred = deferred();
    before
}

pub(super) fn expected(before: &Frame, old: [u64; 2], length: usize) -> (Frame, [u64; 2]) {
    let matches = before.gpr[0] == old[0] && before.gpr[2] == old[1];
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let mut after = before.clone();
    after.flags = (materialized.flags & !0x40) | (u64::from(matches) << 6);
    after.deferred = [0; 4];
    if !matches {
        after.gpr[0] = old[0];
        after.gpr[2] = old[1];
    }
    (
        finish(after, length),
        if matches { [NEW_LOW, NEW_HIGH] } else { old },
    )
}

pub(super) fn write_pair(fixture: &mut Fixture, slot: u64, pair: [u64; 2]) {
    fixture.write(slot, pair[0]);
    fixture.write(slot + 8, pair[1]);
}

pub(super) fn expected_memory(fixture: &Fixture, slot: u64, pair: [u64; 2]) -> Vec<u8> {
    let mut memory = fixture.bytes();
    memory[slot as usize..slot as usize + 8].copy_from_slice(&pair[0].to_le_bytes());
    memory[slot as usize + 8..slot as usize + 16].copy_from_slice(&pair[1].to_le_bytes());
    memory
}

#[test]
fn memory_values_cover_success_failure_and_both_atomic_backends() {
    for lse in [false, true] {
        for locked in [false, true] {
            let bytes = encoding(locked);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(artifact);
            for slot in [SLOT, 0x7000 - 16] {
                for old in [
                    [OLD_LOW, OLD_HIGH],
                    [0, 0],
                    [u64::MAX, u64::MAX],
                    [NEW_LOW, NEW_HIGH],
                ] {
                    for expected_pair in [
                        old,
                        [old[0] ^ 1, old[1]],
                        [old[0], old[1] ^ 1],
                        [old[0] ^ 0xffff, old[1]],
                    ] {
                        write_pair(&mut fixture, slot, old);
                        let before = input(&fixture, slot, expected_pair);
                        let (after, result) = expected(&before, old, bytes.len());
                        let memory = expected_memory(&fixture, slot, result);
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "lse={lse} locked={locked} slot={slot:#x} old={old:x?} expected={expected_pair:x?}"
                        );
                        assert_eq!(state, after);
                        assert_eq!(fixture.bytes(), memory);
                    }
                }
            }
        }
    }
}

#[test]
fn every_condition_observes_only_new_zf_and_combined_patches() {
    let mut fixture = Fixture::new(CAPACITY);
    for success in [false, true] {
        for condition_code in 0..16 {
            let mut bytes = encoding(true);
            bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
            let code = fixture.code(PC, &bytes);
            for patch in 0..3 {
                let old = if success {
                    [OLD_LOW, OLD_HIGH]
                } else {
                    [OLD_LOW ^ 1, OLD_HIGH]
                };
                write_pair(&mut fixture, SLOT, [OLD_LOW, OLD_HIGH]);
                let mut before = input(&fixture, SLOT, old);
                match patch {
                    1 => {
                        before.flags = 0x202;
                        before.deferred = [0; 4];
                    }
                    2 => before.deferred[3] |= 0x1000 | 0x2000 | 0x4000 | 0x8000,
                    _ => {}
                }
                let (mut after, result) = expected(&before, [OLD_LOW, OLD_HIGH], bytes.len());
                let predicate = condition(after.flags, condition_code);
                write_width(&mut after, 2, u64::from(predicate), 1);
                let memory = expected_memory(&fixture, SLOT, result);
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "success={success} condition={condition_code} patch={patch}"
                );
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), memory);
            }
        }
    }
}

#[test]
fn unaligned_destinations_raise_gp_before_any_memory_or_register_commit() {
    for lse in [false, true] {
        let bytes = encoding(true);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.publish(artifact);
        for offset in [1, 2, 4, 8, 15] {
            let slot = SLOT + offset;
            write_pair(&mut fixture, slot, [OLD_LOW, OLD_HIGH]);
            let before = input(&fixture, slot, [OLD_LOW, OLD_HIGH]);
            let memory = fixture.bytes();
            let mut state = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
                panic!("lse={lse} offset={offset}: expected #GP")
            };
            assert_eq!(
                (fault.signal(), fault.code(), fault.address()),
                (libc::SIGSEGV, libc::SI_KERNEL, 0)
            );
            assert_eq!(
                (fault.native_pc, fault.syndrome),
                (None, Some(X64_SOFTWARE_GP_ESR))
            );
            let mut after = before;
            after.materialize_flags().unwrap();
            after.exit = ExitKind::X64GeneralProtection.encode(bytes.len() as u8);
            assert_eq!(state, after, "lse={lse} offset={offset}");
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn every_reachable_pair_word_commits_once_with_exact_128_bit_state() {
    let mut captured = 0;
    for lse in [false, true] {
        for success in [false, true] {
            let bytes = encoding(true);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(lse));
            let mut fixture = Fixture::new(CAPACITY);
            for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
                if index != 0 && index % 16 == 0 {
                    drop(fixture);
                    fixture = Fixture::new(CAPACITY);
                }
                write_pair(&mut fixture, SLOT, [OLD_LOW, OLD_HIGH]);
                let before = input(
                    &fixture,
                    SLOT,
                    if success {
                        [OLD_LOW, OLD_HIGH]
                    } else {
                        [OLD_LOW ^ 1, OLD_HIGH]
                    },
                );
                let (after, result) = expected(&before, [OLD_LOW, OLD_HIGH], bytes.len());
                let original_memory = fixture.bytes();
                let committed_memory = expected_memory(&fixture, SLOT, result);
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                match fixture.execute(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP);
                        let committed = state.pc == after.pc;
                        assert_eq!(
                            architectural(state.clone()),
                            architectural((if committed { &after } else { &before }).clone()),
                            "lse={lse} success={success} offset={offset}"
                        );
                        assert_eq!(
                            &fixture.bytes(),
                            if committed {
                                &committed_memory
                            } else {
                                &original_memory
                            },
                            "lse={lse} success={success} offset={offset}"
                        );
                        captured += 1;
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {}
                    other => panic!("unexpected CMPXCHG16B stop: {other:?}"),
                }
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 CMPXCHG16B BRK captured={captured}");
}

#[test]
fn real_threads_allow_only_one_initial_128_bit_swap() {
    const THREADS: u64 = 4;
    for _ in 0..32 {
        for lse in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(Fixture::artifact(
                PC,
                &encoding(true),
                Fixture::x64_target(lse),
            ));
            write_pair(&mut fixture, SLOT, [0, 0]);
            let base = fixture.memory.base();
            let barrier = std::sync::Barrier::new(THREADS as usize);
            let template = input(&fixture, SLOT, [0, 0]);
            let mut states = Vec::new();
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for thread in 0..THREADS {
                    let code = &code;
                    let barrier = &barrier;
                    let template = &template;
                    handles.push(scope.spawn(move || {
                        let token = [
                            0x1234_5678_0000_0000 | (thread + 1),
                            0xfedc_ba98_0000_0000 | (thread + 1),
                        ];
                        let mut execution = ExecutionThread::new().unwrap();
                        let mut state = template.clone();
                        state.gpr[3] = token[0];
                        state.gpr[1] = token[1];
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
            let memory = [fixture.read(SLOT), fixture.read(SLOT + 8)];
            let winners: Vec<_> = states
                .iter()
                .filter(|(state, _)| state.flags & 0x40 != 0)
                .collect();
            assert_eq!(winners.len(), 1, "lse={lse}");
            assert_eq!(memory, winners[0].1);
            for (state, token) in states {
                let old = [state.gpr[0], state.gpr[2]];
                if state.flags & 0x40 == 0 {
                    assert!(old == [0, 0] || old == memory, "stale pair {old:x?}");
                } else {
                    assert_eq!(old, [0, 0]);
                }
                assert_eq!([state.gpr[3], state.gpr[1]], token);
            }
        }
    }
}
