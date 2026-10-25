use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use model::{cmpxchg, xadd};

const OLD: u64 = 0x8000_0000_dead_beef;
const SOURCE: u64 = 0x1234_5678_9abc_def0;

fn expected(
    before: &Frame,
    xadd_op: bool,
    width: usize,
    old: u64,
    length: usize,
) -> (Frame, u64, bool) {
    let source = before.gpr[2];
    let expected = before.gpr[0];
    let matches = if width == 8 {
        expected == old
    } else {
        expected & ((1u64 << (width * 8)) - 1) == old & ((1u64 << (width * 8)) - 1)
    };
    let (result, flags) = if xadd_op {
        let (result, flags, _) = xadd(old, source, width, before.flags);
        (result, flags)
    } else {
        cmpxchg(expected, old, source, width, before.flags)
    };
    let mut after = before.clone();
    if xadd_op {
        write_width(&mut after, 2, old, width);
    } else if !matches {
        write_width(&mut after, 0, old, width);
    }
    after.flags = flags;
    after.deferred = [0; 4];
    (finish(after, length), result, matches)
}

fn input(fixture: &Fixture, xadd_op: bool, slot: usize, delta: u64) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = if xadd_op {
        DATA
    } else {
        OLD.wrapping_add(delta)
    };
    before.gpr[2] = SOURCE;
    before.gpr[3] = slot as u64;
    before.flags = 0xed7;
    before
}

fn commit_memory(memory: &mut [u8], slot: usize, width: usize, result: u64, commit: bool) {
    if commit {
        memory[slot..slot + width].copy_from_slice(&result.to_le_bytes()[..width]);
    }
}

#[test]
fn memory_load_faults_preserve_all_inputs_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [1, 2, 4, 8] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, width, true, true);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                        let slot = SLOT as usize;
                        let guard = Guard::new(&mut fixture.memory, slot, page);
                        let before = input(&fixture, xadd_op, slot, delta);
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
                            panic!("lse={lse} xadd={xadd_op} width={width}: {stop:?}")
                        };
                        guard.check(&fault, &reference, SLOT, width, "atomic-load", &maps);
                        assert_eq!(state, before);
                        assert_eq!(fixture.bytes(), memory);
                        let retry = OLD ^ 0xffff;
                        memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                        fixture.write_bytes(0, &memory);
                        let (after, result, matches) =
                            expected(&before, xadd_op, width, retry, bytes.len());
                        commit_memory(&mut memory, slot, width, result, xadd_op || matches);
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
}

#[test]
fn readonly_and_cross_page_writes_fault_even_when_cmpxchg_fails() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for xadd_op in [true, false] {
            for width in [1, 2, 4, 8] {
                for delta in [0, 1] {
                    if xadd_op && delta != 0 {
                        continue;
                    }
                    let bytes = encoding(xadd_op, width, true, true);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                    let mut positions = vec![(0x6180usize, 0x6000usize)];
                    for prefix in 1..width {
                        positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
                    }
                    for (slot, protected) in positions {
                        let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                        let before = input(&fixture, xadd_op, slot, delta);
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
                            panic!(
                                "lse={lse} xadd={xadd_op} width={width} delta={delta} slot={slot:#x}: {stop:?}"
                            )
                        };
                        guard.check(
                            &fault,
                            &reference,
                            slot as u64,
                            width,
                            "atomic-store",
                            &maps,
                        );
                        assert_eq!(state, before);
                        assert_eq!(fixture.bytes(), memory, "partial atomic memory write");
                        let retry = OLD ^ 0xffff;
                        memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                        fixture.write_bytes(0, &memory);
                        let (after, result, matches) =
                            expected(&before, xadd_op, width, retry, bytes.len());
                        commit_memory(&mut memory, slot, width, result, xadd_op || matches);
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
    }
    eprintln!("x64 XADD/CMPXCHG exact write faults and retries: {count}");
}
