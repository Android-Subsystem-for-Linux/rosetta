use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

const SLOT: usize = 0x6000;

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

#[test]
fn memory_load_faults_include_zero_count_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            for count in [0, 1] {
                let bytes = encoding(kind, width, true, Some(count));
                let code = fixture.code(PC, &bytes);
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let guard = Guard::new(&mut fixture.memory, SLOT, page);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.gpr[0] = 0xdead_beef;
                    before.flags = 0xed7;
                    let mut memory = fixture.bytes();
                    memory[SLOT..SLOT + width].copy_from_slice(&DATA.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    guard.arm(&mut fixture.memory);
                    let maps = guard.mappings(&fixture.memory);
                    let mut state = before.clone();
                    let stop = fixture.execute(&code, &mut state);
                    // SAFETY: The protected mapping remains owned by the serial fixture.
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
                        panic!("{kind:?} width={width} count={count}: {stop:?}")
                    };
                    guard.check(
                        &fault,
                        &reference,
                        SLOT as u64,
                        width,
                        "double-shift-load",
                        &maps,
                    );
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory);
                    let retry = DATA ^ 0xffff;
                    memory[SLOT..SLOT + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    let (result, flags) = double_shift(
                        kind,
                        width,
                        retry,
                        before.gpr[0],
                        u64::from(count),
                        before.flags,
                    );
                    let after = expected(before, flags, bytes.len());
                    memory[SLOT..SLOT + width].copy_from_slice(&result.to_le_bytes()[..width]);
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
fn exclusive_memory_write_faults_preserve_old_memory_and_allow_retry() {
    write_matrix(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_double_shift::faults::lse --ignored"]
fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
    assert!(Arena::host_features().lse(), "LSE device required");
    write_matrix(true);
}

fn write_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true, Some(1));
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            let mut positions = vec![(0x6180, 0x6000)];
            for prefix in 1..width {
                positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
            }
            for (slot, protected) in positions {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = slot as u64;
                before.gpr[0] = 0xdead_beef;
                before.flags = 0xed7;
                let mut memory = fixture.bytes();
                memory[slot..slot + width].copy_from_slice(&DATA.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                let reference = guard.write_fault_reference(&fixture.memory, slot as u64);
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("{kind:?} width={width} slot={slot:#x}: {stop:?}")
                };
                guard.check(
                    &fault,
                    &reference,
                    slot as u64,
                    width,
                    "double-shift-store",
                    &maps,
                );
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial SHLD/SHRD memory write");
                let retry = DATA ^ 0xffff;
                memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                let (result, flags) =
                    double_shift(kind, width, retry, before.gpr[0], 1, before.flags);
                let after = expected(before.clone(), flags, bytes.len());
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
    eprintln!("x64 SHLD/SHRD memory destination lse={lse}: {count} exact faults and retries");
}
