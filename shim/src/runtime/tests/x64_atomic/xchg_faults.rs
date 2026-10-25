use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

const OLD: u64 = 0x8000_0000_dead_beef;
const SOURCE: u64 = 0x1234_5678_9abc_def0;

fn encoding(width: usize) -> Vec<u8> {
    let mut bytes = match width {
        2 => vec![0x66],
        8 => vec![0x48],
        _ => Vec::new(),
    };
    bytes.extend([if width == 1 { 0x86 } else { 0x87 }, 0x13]);
    bytes
}

fn deferred() -> [u64; 4] {
    [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ]
}

fn input(fixture: &Fixture, slot: usize) -> Frame {
    let mut before = fixture.state(PC, STACK);
    before.gpr[2] = SOURCE;
    before.gpr[3] = slot as u64;
    before.deferred = deferred();
    before
}

fn expected(mut before: Frame, width: usize, old: u64, length: usize) -> Frame {
    write_width(&mut before, 2, old, width);
    before = finish(before, length);
    before.materialize_flags().unwrap();
    before
}

#[test]
fn load_faults_restore_old_source_and_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for lse in [false, true] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(width);
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let slot = SLOT as usize;
                let guard = Guard::new(&mut fixture.memory, slot, page);
                let before = input(&fixture, slot);
                let mut memory = fixture.bytes();
                memory[slot..slot + width].copy_from_slice(&OLD.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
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
                    panic!("lse={lse} width={width}: {stop:?}")
                };
                guard.check(&fault, &reference, SLOT, width, "xchg-load", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory);
                let retry = OLD ^ 0xffff;
                memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                let after = expected(before, width, retry, bytes.len());
                memory[slot..slot + width].copy_from_slice(&SOURCE.to_le_bytes()[..width]);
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

#[test]
fn readonly_and_cross_page_writes_do_not_partially_swap() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for lse in [false, true] {
        for width in [1, 2, 4, 8] {
            let bytes = encoding(width);
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            let mut positions = vec![(0x6180usize, 0x6000usize)];
            for prefix in 1..width {
                positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
            }
            for (slot, protected) in positions {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let before = input(&fixture, slot);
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
                    panic!("lse={lse} width={width} slot={slot:#x}: {stop:?}")
                };
                guard.check(&fault, &reference, slot as u64, width, "xchg-store", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial XCHG memory write");
                let retry = OLD ^ 0xffff;
                memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                let after = expected(before, width, retry, bytes.len());
                memory[slot..slot + width].copy_from_slice(&SOURCE.to_le_bytes()[..width]);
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
    eprintln!("x64 XCHG exact write faults and retries: {count}");
}
