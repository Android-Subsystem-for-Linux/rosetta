use super::*;
use std::sync::Barrier;

const OLD: u64 = 0x8000_0000_dead_beef;
const SOURCE: u64 = 0x1234_5678_9abc_def0;

fn encoding(width: usize, memory: bool, locked: bool) -> Vec<u8> {
    legacy(
        locked,
        width,
        &[if width == 1 { 0x86 } else { 0x87 }],
        modrm(2, 3, memory),
    )
}

#[test]
fn register_and_memory_values_preserve_deferred_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for memory in [false, true] {
            for width in [1, 2, 4, 8] {
                for locked in [false, true] {
                    if locked && !memory {
                        continue;
                    }
                    let bytes = encoding(width, memory, locked);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for old in [0, 1, 0x80, 0xdead_beef, OLD, u64::MAX] {
                        for source in [0, 1, SOURCE, u64::MAX] {
                            fixture.write(SLOT, old);
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[0] = DATA;
                            before.gpr[2] = source;
                            before.gpr[3] = if memory { SLOT } else { old };
                            before.flags = 0xed7;
                            before.deferred = DEFERRED_SUB;
                            let mut after = before.clone();
                            write_width(&mut after, 2, old, width);
                            if !memory {
                                write_width(&mut after, 3, source, width);
                            }
                            after = finish(after, bytes.len());
                            after.materialize_flags().unwrap();
                            let mut expected_memory = fixture.bytes();
                            if memory {
                                expected_memory[SLOT as usize..SLOT as usize + width]
                                    .copy_from_slice(&source.to_le_bytes()[..width]);
                            }
                            let mut state = before;
                            assert_eq!(
                                fixture.execute(&code, &mut state),
                                Stop::Boundary(ExitKind::Fallthrough),
                                "lse={lse} memory={memory} width={width} locked={locked} old={old:#x} source={source:#x}"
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
fn unaligned_and_cross_page_values_preserve_neighbors() {
    for lse in [false, true] {
        for width in [2, 4, 8] {
            let bytes = encoding(width, true, false);
            let code = fixture_code(lse, &bytes);
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(code);
            for slot in (0x6100usize..0x6120).chain([0x7000 - width + 1]) {
                fixture.write_bytes(slot, &OLD.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = SOURCE;
                before.gpr[3] = slot as u64;
                before.deferred = DEFERRED_SUB;
                let mut after = before.clone();
                write_width(&mut after, 2, OLD, width);
                after = finish(after, bytes.len());
                after.materialize_flags().unwrap();
                let mut expected_memory = fixture.bytes();
                expected_memory[slot..slot + width].copy_from_slice(&SOURCE.to_le_bytes()[..width]);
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

fn fixture_code(lse: bool, bytes: &[u8]) -> Artifact {
    Fixture::artifact(PC, bytes, Fixture::x64_target(lse))
}

#[test]
fn every_reachable_xchg_word_preserves_one_swap_and_old_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for lse in [false, true] {
        for memory in [false, true] {
            for unaligned in [false, true] {
                if unaligned && !memory {
                    continue;
                }
                let bytes = encoding(4, memory, false);
                let artifact = fixture_code(lse, &bytes);
                let slot = if unaligned { SLOT + 1 } else { SLOT };
                let label = format!("lse={lse} memory={memory} unaligned={unaligned}");
                captured += fixture.every_word_matches_boundary(
                    &artifact,
                    BoundaryOptions::architectural(&label),
                    |fixture| {
                        fixture.write_bytes(slot as usize, &OLD.to_le_bytes()[..4]);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = SOURCE;
                        before.gpr[3] = if memory { slot } else { OLD };
                        before.flags = 0xed7;
                        before.deferred = DEFERRED_SUB;
                        let mut after = before.clone();
                        write_width(&mut after, 2, OLD, 4);
                        if !memory {
                            write_width(&mut after, 3, SOURCE, 4);
                        }
                        after = finish(after, bytes.len());
                        after.materialize_flags().unwrap();
                        let original_memory = fixture.bytes();
                        let mut committed_memory = original_memory.clone();
                        if memory {
                            write_slot(&mut committed_memory, slot as usize, SOURCE, 4);
                        }
                        BoundarySnapshot::memory(before, after, original_memory, committed_memory)
                    },
                );
            }
        }
    }
    eprintln!("x64 XCHG BRK captured={captured}");
}

fn fault_input(fixture: &Fixture, slot: usize) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[2] = SOURCE;
    before.gpr[3] = slot as u64;
    before.deferred = DEFERRED_SUB;
    before
}

fn fault_expected(mut before: Frame, width: usize, old: u64, length: usize) -> Frame {
    write_width(&mut before, 2, old, width);
    before = finish(before, length);
    before.materialize_flags().unwrap();
    before
}

#[test]
fn load_faults_restore_old_source_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for lse in [false, true] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(width, true, false);
            let code = fixture.publish(fixture_code(lse, &bytes));
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::load(slot, width, page, "xchg-load"),
                    |fixture| {
                        let before = fault_input(fixture, slot);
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
                        write_slot(&mut memory, slot, SOURCE, width);
                        (
                            fault_expected(before.clone(), width, retry, bytes.len()),
                            memory,
                        )
                    },
                );
            }
        }
    }
}

#[test]
fn readonly_and_cross_page_writes_do_not_partially_swap() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(width, true, false);
            let code = fixture.publish(fixture_code(lse, &bytes));
            for (slot, protected) in write_positions(width) {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::write(slot, protected, width, "xchg-store"),
                    |fixture| {
                        let before = fault_input(fixture, slot);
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
                        write_slot(&mut memory, slot, SOURCE, width);
                        (
                            fault_expected(before.clone(), width, retry, bytes.len()),
                            memory,
                        )
                    },
                );
                count += 1;
            }
        }
    }
    eprintln!("x64 XCHG exact write faults and retries: {count}");
}

#[test]
fn real_thread_exchanges_are_a_permutation_of_unique_tokens() {
    const THREADS: u64 = 4;
    const ROUNDS: u64 = 400;
    for lse in [false, true] {
        for slot in [SLOT, SLOT + 1] {
            let mut fixture = Fixture::new(CAPACITY);
            let code = fixture.publish(fixture_code(lse, &encoding(8, true, false)));
            fixture.write(slot, 0);
            let base = fixture.memory.base();
            let barrier = Barrier::new(THREADS as usize);
            let returned = std::thread::scope(|scope| {
                let mut workers = Vec::new();
                for thread in 0..THREADS {
                    let code = &code;
                    let barrier = &barrier;
                    workers.push(scope.spawn(move || {
                        let mut execution = ExecutionThread::new().unwrap();
                        barrier.wait();
                        let mut returned = Vec::new();
                        for round in 0..ROUNDS {
                            let token = 1 + thread * ROUNDS + round;
                            let mut state = frame(Isa::X64);
                            state.pc = PC;
                            state.gpr[2] = token;
                            state.gpr[3] = slot;
                            state.gpr[4] = STACK;
                            state.flags = 0x202;
                            state.window_base = base;
                            assert_eq!(
                                unsafe { execution.run(code, &mut state, base) }.unwrap(),
                                Stop::Boundary(ExitKind::Fallthrough)
                            );
                            returned.push(state.gpr[2]);
                        }
                        returned
                    }));
                }
                workers
                    .into_iter()
                    .flat_map(|worker| worker.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let final_token = fixture.read(slot);
            assert!((1..=THREADS * ROUNDS).contains(&final_token));
            let mut expected = vec![0];
            expected.extend((1..=THREADS * ROUNDS).filter(|token| *token != final_token));
            let mut returned = returned;
            returned.sort_unstable();
            expected.sort_unstable();
            assert_eq!(returned, expected, "lse={lse} slot={slot:#x}");
            eprintln!(
                "x64 XCHG concurrency lse={lse} slot={slot:#x}: {} unique exchanges",
                THREADS * ROUNDS
            );
        }
    }
}

#[derive(Clone, Copy)]
struct Part {
    index: usize,
    shift: u32,
}

const LOW_RAX: Part = Part { index: 0, shift: 0 };
const HIGH_AH: Part = Part { index: 0, shift: 8 };

struct AliasCase {
    name: &'static str,
    bytes: &'static [u8],
    width: usize,
    destination: Part,
    source: Part,
}

fn read_part(state: &Frame, part: Part, width: usize) -> u64 {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    (state.gpr[part.index] >> part.shift) & mask
}

fn write_part(state: &mut Frame, part: Part, value: u64, width: usize) {
    if part.shift == 0 {
        write_width(state, part.index, value, width);
    } else {
        state.gpr[part.index] = (state.gpr[part.index] & !0xff00) | ((value & 0xff) << part.shift);
    }
}

#[test]
fn high_byte_and_accumulator_short_forms_execute() {
    let cases = [
        AliasCase {
            name: "al-ah",
            bytes: &[0x86, 0xe0],
            width: 1,
            destination: LOW_RAX,
            source: HIGH_AH,
        },
        AliasCase {
            name: "ah-al",
            bytes: &[0x86, 0xc4],
            width: 1,
            destination: HIGH_AH,
            source: LOW_RAX,
        },
        AliasCase {
            name: "ah-ah",
            bytes: &[0x86, 0xe4],
            width: 1,
            destination: HIGH_AH,
            source: HIGH_AH,
        },
        AliasCase {
            name: "eax-eax",
            bytes: &[0x87, 0xc0],
            width: 4,
            destination: LOW_RAX,
            source: LOW_RAX,
        },
        AliasCase {
            name: "eax-edx",
            bytes: &[0x87, 0xd0],
            width: 4,
            destination: LOW_RAX,
            source: Part { index: 2, shift: 0 },
        },
        AliasCase {
            name: "short-ecx",
            bytes: &[0x91],
            width: 4,
            destination: LOW_RAX,
            source: Part { index: 1, shift: 0 },
        },
        AliasCase {
            name: "short-r8",
            bytes: &[0x41, 0x90],
            width: 4,
            destination: LOW_RAX,
            source: Part { index: 8, shift: 0 },
        },
        AliasCase {
            name: "short-rcx-qword",
            bytes: &[0x48, 0x91],
            width: 8,
            destination: LOW_RAX,
            source: Part { index: 1, shift: 0 },
        },
    ];
    let mut fixture = Fixture::new(CAPACITY);
    for case in cases {
        let code = fixture.code(PC, case.bytes);
        for delta in [0, 1, 1u64 << 63] {
            let mut before = fixture.state(PC, STACK);
            before.gpr[0] = 0x1122_3344_5566_7788u64.wrapping_add(delta);
            before.gpr[1] = 0x0102_0304_0506_0708;
            before.gpr[2] = OLD;
            before.gpr[3] = SOURCE;
            before.gpr[8] = 0xfeed_face_dead_beef;
            before.deferred = DEFERRED_SUB;
            let old = read_part(&before, case.destination, case.width);
            let source = read_part(&before, case.source, case.width);
            let mut after = before.clone();
            write_part(&mut after, case.source, old, case.width);
            write_part(&mut after, case.destination, source, case.width);
            after = finish(after, case.bytes.len());
            after.materialize_flags().unwrap();
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{} delta={delta:#x}",
                case.name
            );
            assert_eq!(state, after, "{} delta={delta:#x}", case.name);
        }
    }
}
