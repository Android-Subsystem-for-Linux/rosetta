use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use bit_test::{KINDS, OLD, deferred, encoding, expected, memory_location};

#[test]
fn load_faults_preserve_old_memory_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, true, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let slot = SLOT as usize;
                    let guard = Guard::new(&mut fixture.memory, slot, page);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = 0;
                    before.gpr[3] = SLOT;
                    before.deferred = deferred();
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
                    guard.check(&fault, &reference, SLOT, width, "bit-test-load", &maps);
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory);
                    let retry = OLD ^ 0xffff;
                    memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    let (after, result) = expected(&before, kind, retry, 0, width, bytes.len());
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
fn readonly_and_cross_page_writes_never_partially_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, true, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                let mut positions = vec![(0x6180usize, false)];
                for prefix in 1..width {
                    positions.extend([(0x7000 - prefix, false), (0x7000 - prefix, true)]);
                }
                for (slot, protect_last) in positions {
                    for bit_offset in [-65, -1, 0, 1, 63, 65] {
                        let (address, bit) = memory_location(slot, bit_offset, width);
                        let first = address & !0xfff;
                        let last = (address + width - 1) & !0xfff;
                        let protected = if protect_last { last } else { first };
                        let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[2] = bit_offset as u64;
                        before.gpr[3] = slot as u64;
                        before.deferred = deferred();
                        let mut memory = fixture.bytes();
                        memory[address..address + width]
                            .copy_from_slice(&OLD.to_le_bytes()[..width]);
                        fixture.write_bytes(0, &memory);
                        guard.arm(&mut fixture.memory);
                        let maps = guard.mappings(&fixture.memory);
                        let mut state = before.clone();
                        let stop = fixture.execute(&code, &mut state);
                        let reference =
                            guard.write_fault_reference(&fixture.memory, address as u64);
                        guard.restore(&mut fixture.memory, &mut memory);
                        let Stop::Fault(fault) = stop else {
                            panic!(
                                "lse={lse} {kind:?} width={width} slot={slot:#x} offset={bit_offset}: {stop:?}"
                            )
                        };
                        guard.check(
                            &fault,
                            &reference,
                            address as u64,
                            width,
                            "bit-test-store",
                            &maps,
                        );
                        assert_eq!(state, before);
                        assert_eq!(fixture.bytes(), memory, "partial bit test write");
                        let retry = OLD ^ 0xffff;
                        memory[address..address + width]
                            .copy_from_slice(&retry.to_le_bytes()[..width]);
                        fixture.write_bytes(0, &memory);
                        let (after, result) =
                            expected(&before, kind, retry, bit, width, bytes.len());
                        memory[address..address + width]
                            .copy_from_slice(&result.to_le_bytes()[..width]);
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
    eprintln!("x64 bit test exact write faults and retries: {count}");
}
