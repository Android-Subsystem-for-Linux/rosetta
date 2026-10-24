use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

const SLOT: usize = 0x6000;

#[test]
fn movbe_load_faults_preserve_destination_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        let bytes = movbe(width, false);
        let code = fixture.code(PC, &bytes);
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            let guard = Guard::new(&mut fixture.memory, SLOT, page);
            let mut before = fixture.state(PC, STACK);
            before.gpr[0] = 0;
            before.gpr[1] = SLOT as u64;
            before.flags = 0xed7;
            let mut memory = fixture.bytes();
            memory[SLOT..SLOT + width].copy_from_slice(&reversed(DATA, width));
            fixture.write_bytes(0, &memory);
            guard.arm(&mut fixture.memory);
            let maps = guard.mappings(&fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            // SAFETY: The protected source remains owned by the serial fixture.
            let reference = unsafe {
                native::reference(
                    Access::Load,
                    (fixture.memory.base() + SLOT as u64) as *mut u8,
                    0,
                )
            }
            .unwrap();
            guard.restore(&mut fixture.memory, &mut memory);
            let Stop::Fault(fault) = stop else {
                panic!("width={width}: {stop:?}")
            };
            guard.check(&fault, &reference, SLOT as u64, width, "movbe-load", &maps);
            assert_eq!(state, before);
            assert_eq!(fixture.bytes(), memory);
            memory[SLOT..SLOT + width].copy_from_slice(&reversed(DATA, width));
            fixture.write_bytes(0, &memory);
            let mut after = before;
            write_width(&mut after, 0, DATA, width);
            after = finish(after, bytes.len());
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn exclusive_movbe_store_faults_preserve_old_memory_and_allow_retry() {
    store_matrix(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_byteswap::faults::lse --ignored"]
fn lse_movbe_store_faults_preserve_old_memory_and_allow_retry() {
    assert!(Arena::host_features().lse(), "LSE device required");
    store_matrix(true);
}

fn store_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for width in [2, 4, 8] {
        let bytes = movbe(width, true);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
        let mut positions = vec![(0x6180, 0x6000)];
        for prefix in 1..width {
            positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
        }
        for (slot, protected) in positions {
            let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
            let mut before = fixture.state(PC, STACK);
            before.gpr[0] = DATA;
            before.gpr[1] = slot as u64;
            before.flags = 0xed7;
            let mut memory = fixture.bytes();
            fixture.write_bytes(0, &memory);
            guard.arm(&mut fixture.memory);
            let maps = guard.mappings(&fixture.memory);
            let mut state = before.clone();
            let stop = fixture.execute(&code, &mut state);
            let reference = guard.write_fault_reference(&fixture.memory, slot as u64);
            guard.restore(&mut fixture.memory, &mut memory);
            let Stop::Fault(fault) = stop else {
                panic!("width={width} slot={slot:#x}: {stop:?}")
            };
            guard.check(&fault, &reference, slot as u64, width, "movbe-store", &maps);
            assert_eq!(state, before);
            assert_eq!(fixture.bytes(), memory);
            memory[slot..slot + width].copy_from_slice(&reversed(DATA, width));
            fixture.write_bytes(0, &memory);
            let after = finish(before, bytes.len());
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), memory);
            count += 1;
        }
    }
    eprintln!("x64 MOVBE store lse={lse}: {count} exact faults and retries");
}
