use super::*;
use bit_test::{KINDS, OLD, encoding, expected, memory_location};

#[test]
fn load_faults_preserve_old_memory_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for lse in [false, true] {
        for kind in KINDS {
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, true, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    fixture.assert_memory_fault_and_retry(
                        &code,
                        FaultCase::load(slot, width, page, "bit-test-load"),
                        |fixture| {
                            let mut before = fixture.state(PC, STACK);
                            before.gpr[2] = 0;
                            before.gpr[3] = SLOT;
                            before.deferred = DEFERRED_SUB;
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
                                expected(before, kind, retry, 0, width, bytes.len());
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
            for width in [2, 4, 8] {
                let bytes = encoding(kind, width, true, true);
                let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
                let page_size = fixture.memory.page_size();
                let base = 0x6000usize.next_multiple_of(page_size);
                let next = base + page_size;
                let mut positions = vec![(base + 0x180, false)];
                for prefix in 1..width {
                    positions.extend([(next - prefix, false), (next - prefix, true)]);
                }
                for (slot, protect_last) in positions {
                    for bit_offset in [-65, -1, 0, 1, 63, 65] {
                        let (address, bit) = memory_location(slot, bit_offset, width);
                        let first = address & !(page_size - 1);
                        let last = (address + width - 1) & !(page_size - 1);
                        let protected = if protect_last { last } else { first };
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::write(address, protected, width, "bit-test-store"),
                            |fixture| {
                                let mut before = fixture.state(PC, STACK);
                                before.gpr[2] = bit_offset as u64;
                                before.gpr[3] = slot as u64;
                                before.deferred = DEFERRED_SUB;
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, address, OLD, width);
                                fixture.write_bytes(0, &memory);
                                (before, memory)
                            },
                            |fixture, before| {
                                let retry = OLD ^ 0xffff;
                                let mut memory = fixture.bytes();
                                write_slot(&mut memory, address, retry, width);
                                fixture.write_bytes(0, &memory);
                                let (after, result) =
                                    expected(before, kind, retry, bit, width, bytes.len());
                                write_slot(&mut memory, address, result, width);
                                (after, memory)
                            },
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 bit test exact write faults and retries: {count}");
}
