use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};
use cmpxchg8b::{OLD, encoding, expected, input};

#[test]
fn load_faults_preserve_pair_state_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        let bytes = encoding(true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
        for success in [false, true] {
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let guard = Guard::new(&mut fixture.memory, SLOT as usize, page);
                fixture.write(SLOT, OLD);
                let before = input(&fixture, SLOT, if success { OLD } else { OLD ^ 1 });
                let mut memory = fixture.bytes();
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                // SAFETY: The serial fixture retains the protected eight-byte source.
                let reference = unsafe {
                    native::reference(Access::Load, (fixture.memory.base() + SLOT) as *mut u8, 0)
                }
                .unwrap();
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("lse={lse} success={success} page={page:?}: {stop:?}")
                };
                guard.check(&fault, &reference, SLOT, 8, "cmpxchg8b-load", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory);
                let retry = OLD ^ 0xffff;
                memory[SLOT as usize..SLOT as usize + 8].copy_from_slice(&retry.to_le_bytes());
                fixture.write_bytes(0, &memory);
                let (after, result) = expected(&before, retry, bytes.len());
                let mut expected_memory = memory.clone();
                expected_memory[SLOT as usize..SLOT as usize + 8]
                    .copy_from_slice(&result.to_le_bytes());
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
fn readonly_and_cross_page_pairs_never_partially_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        let bytes = encoding(true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
        for (slot, protect_last) in [
            (SLOT, false),
            (SLOT + 1, false),
            (0x7000 - 1, false),
            (0x7000 - 1, true),
            (0x7000 - 3, false),
            (0x7000 - 3, true),
            (0x7000 - 7, false),
            (0x7000 - 7, true),
        ] {
            for success in [false, true] {
                let first = slot as usize & !0xfff;
                let last = (slot as usize + 7) & !0xfff;
                let protected = if protect_last { last } else { first };
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                fixture.write(slot, OLD);
                let before = input(&fixture, slot, if success { OLD } else { OLD ^ 1 });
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
                guard.check(&fault, &reference, slot, 8, "cmpxchg8b-store", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial CMPXCHG8B write");
                let (after, result) = expected(&before, OLD, bytes.len());
                let mut expected_memory = memory.clone();
                expected_memory[slot as usize..slot as usize + 8]
                    .copy_from_slice(&result.to_le_bytes());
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
    eprintln!("x64 CMPXCHG8B exact write faults and retries: {count}");
}
