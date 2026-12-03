use super::*;
use crate::ir::Binary;
use crate::runtime::tests::context_faults::native::{self, Access};
use locked_binary::{KINDS, OLD, SOURCE, encoding, evaluate, input};

fn expected(before: &Frame, kind: Binary, old: u64, width: usize, length: usize) -> (Frame, u64) {
    let mut materialized = before.clone();
    materialized.materialize_flags().unwrap();
    let (result, flags) = evaluate(kind, old, before.gpr[2], width, materialized.flags);
    let mut after = before.clone();
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result)
}

#[test]
fn load_faults_preserve_old_memory_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for kind in KINDS {
            for width in [1, 2, 4, 8] {
                let bytes = encoding(kind, width, false);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let slot = SLOT as usize;
                    let guard = Guard::new(&mut fixture.memory, slot, page);
                    let before = input(&fixture, SLOT, SOURCE);
                    let mut memory = fixture.bytes();
                    memory[slot..slot + width].copy_from_slice(&OLD.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    guard.arm(&mut fixture.memory);
                    let maps = guard.mappings(&fixture.memory);
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    // SAFETY: The serial fixture retains the protected source page.
                    let reference = unsafe {
                        native::reference(
                            Access::Load,
                            (fixture.memory.base() + SLOT) as *mut u8,
                            0,
                        )
                    }
                    .unwrap();
                    guard.restore(&mut fixture.memory, &mut memory);
                    let Stop::Fault(fault) = stop else {
                        panic!("lse={lse} {kind:?} width={width}: {stop:?}")
                    };
                    guard.check(&fault, &reference, SLOT, width, "locked-binary-load", &maps);
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory);
                    let retry = OLD ^ 0xffff;
                    memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    let (after, result) = expected(&before, kind, retry, width, bytes.len());
                    memory[slot..slot + width].copy_from_slice(&result.to_le_bytes()[..width]);
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), memory);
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
                let mut positions = vec![(0x6180usize, 0x6000usize)];
                for prefix in 1..width {
                    positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
                }
                for (slot, protected) in positions {
                    let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                    let before = input(&fixture, slot as u64, SOURCE);
                    let mut memory = fixture.bytes();
                    memory[slot..slot + width].copy_from_slice(&OLD.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    guard.arm(&mut fixture.memory);
                    let maps = guard.mappings(&fixture.memory);
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    let reference = guard.write_fault_reference(&fixture.memory, slot as u64);
                    guard.restore(&mut fixture.memory, &mut memory);
                    let Stop::Fault(fault) = stop else {
                        panic!("lse={lse} {kind:?} width={width} slot={slot:#x}: {stop:?}")
                    };
                    guard.check(
                        &fault,
                        &reference,
                        slot as u64,
                        width,
                        "locked-binary-store",
                        &maps,
                    );
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory, "partial LOCK Binary write");
                    let retry = OLD ^ 0xffff;
                    memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    let (after, result) = expected(&before, kind, retry, width, bytes.len());
                    memory[slot..slot + width].copy_from_slice(&result.to_le_bytes()[..width]);
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), memory);
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 LOCK Binary exact write faults and retries: {count}");
}
