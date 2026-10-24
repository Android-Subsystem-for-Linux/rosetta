use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

const SLOT: usize = 0x6000;

fn source_encoding(kind: CarryBinaryKind, width: usize) -> Vec<u8> {
    let mut bytes = match width {
        2 => vec![0x66],
        8 => vec![0x48],
        _ => Vec::new(),
    };
    let opcode = match (kind, width == 1) {
        (CarryBinaryKind::Add, true) => 0x12,
        (CarryBinaryKind::Add, false) => 0x13,
        (CarryBinaryKind::Subtract, true) => 0x1a,
        (CarryBinaryKind::Subtract, false) => 0x1b,
    };
    bytes.extend([opcode, 0x03]);
    bytes
}

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

#[test]
fn source_and_destination_load_faults_preserve_old_state_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            for destination_memory in [false, true] {
                let bytes = if destination_memory {
                    immediate_encoding(kind, width, true, 1)
                } else {
                    source_encoding(kind, width)
                };
                let code = fixture.code(PC, &bytes);
                for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                    let guard = Guard::new(&mut fixture.memory, SLOT, page);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    if !destination_memory {
                        before.gpr[0] = DATA;
                    }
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
                        panic!(
                            "{kind:?} width={width} destination_memory={destination_memory}: {stop:?}"
                        )
                    };
                    guard.check(&fault, &reference, SLOT as u64, width, "carry-load", &maps);
                    assert_eq!(state, before);
                    assert_eq!(fixture.bytes(), memory);
                    let retry = DATA ^ 0xffff;
                    memory[SLOT..SLOT + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                    fixture.write_bytes(0, &memory);
                    let (left, right) = if destination_memory {
                        (retry, 1)
                    } else {
                        (DATA, retry)
                    };
                    let (result, flags) = carry(kind, width, left, right, before.flags);
                    let after = expected(before.clone(), flags, bytes.len());
                    if destination_memory {
                        memory[SLOT..SLOT + width].copy_from_slice(&result.to_le_bytes()[..width]);
                    } else {
                        let mut expected = after.clone();
                        expected.gpr[0] = result;
                        let mut state = before.clone();
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_eq!(state, expected);
                        assert_eq!(fixture.bytes(), memory);
                        continue;
                    }
                    let mut state = before;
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
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_carry::faults::lse --ignored"]
fn lse_memory_write_faults_preserve_old_memory_and_allow_retry() {
    assert!(Arena::host_features().lse(), "LSE device required");
    write_matrix(true);
}

fn write_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            let bytes = immediate_encoding(kind, width, true, 1);
            let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(lse)));
            let mut positions = vec![(0x6180, 0x6000)];
            for prefix in 1..width {
                positions.extend([(0x7000 - prefix, 0x6000), (0x7000 - prefix, 0x7000)]);
            }
            for (slot, protected) in positions {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let mut before = fixture.state(PC, STACK);
                before.gpr[3] = slot as u64;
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
                guard.check(&fault, &reference, slot as u64, width, "carry-store", &maps);
                assert_eq!(state, before);
                assert_eq!(fixture.bytes(), memory, "partial ADC/SBB memory write");
                let retry = DATA ^ 0xffff;
                memory[slot..slot + width].copy_from_slice(&retry.to_le_bytes()[..width]);
                fixture.write_bytes(0, &memory);
                let (result, flags) = carry(kind, width, retry, 1, before.flags);
                let after = expected(before, flags, bytes.len());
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
    eprintln!("x64 ADC/SBB memory destination lse={lse}: {count} exact faults and retries");
}
