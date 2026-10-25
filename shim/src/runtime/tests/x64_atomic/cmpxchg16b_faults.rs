use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use cmpxchg16b::{OLD_HIGH, OLD_LOW, encoding, expected, expected_memory, input, write_pair};

#[test]
fn load_faults_preserve_128_bit_state_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        let bytes = encoding(true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
        for success in [false, true] {
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let guard = Guard::new(&mut fixture.memory, SLOT as usize, page);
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
                let mut memory = fixture.bytes();
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                // SAFETY: The serial fixture retains the protected source page.
                let reference = unsafe {
                    native::reference(Access::Load, (fixture.memory.base() + SLOT) as *mut u8, 0)
                }
                .unwrap();
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("lse={lse} success={success} page={page:?}: {stop:?}")
                };
                guard.check(&fault, &reference, SLOT, 16, "cmpxchg16b-load", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory);
                let retry = [OLD_LOW ^ 0xffff, OLD_HIGH ^ 0xffff];
                memory[SLOT as usize..SLOT as usize + 8].copy_from_slice(&retry[0].to_le_bytes());
                memory[SLOT as usize + 8..SLOT as usize + 16]
                    .copy_from_slice(&retry[1].to_le_bytes());
                fixture.write_bytes(0, &memory);
                let (after, result) = expected(&before, retry, bytes.len());
                let mut expected_memory = memory.clone();
                expected_memory[SLOT as usize..SLOT as usize + 8]
                    .copy_from_slice(&result[0].to_le_bytes());
                expected_memory[SLOT as usize + 8..SLOT as usize + 16]
                    .copy_from_slice(&result[1].to_le_bytes());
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

#[test]
fn readonly_destinations_never_partially_commit_even_on_compare_failure() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        let bytes = encoding(true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
        for slot in [SLOT, 0x7000 - 16] {
            for success in [false, true] {
                let guard = Guard::new(
                    &mut fixture.memory,
                    slot as usize & !0xfff,
                    FaultPage::ReadOnly,
                );
                write_pair(&mut fixture, slot, [OLD_LOW, OLD_HIGH]);
                let before = input(
                    &fixture,
                    slot,
                    if success {
                        [OLD_LOW, OLD_HIGH]
                    } else {
                        [OLD_LOW ^ 1, OLD_HIGH]
                    },
                );
                let mut memory = fixture.bytes();
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                let reference = guard.write_fault_reference(&fixture.memory, slot);
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("lse={lse} slot={slot:#x} success={success}: {stop:?}")
                };
                guard.check(&fault, &reference, slot, 16, "cmpxchg16b-store", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial CMPXCHG16B write");
                let (after, result) = expected(&before, [OLD_LOW, OLD_HIGH], bytes.len());
                let expected_memory = expected_memory(&fixture, slot, result);
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), expected_memory);
                count += 1;
            }
        }
    }
    eprintln!("x64 CMPXCHG16B exact write faults and retries: {count}");
}
