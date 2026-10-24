//! 跨页 CALL 的写权限与 backing 故障；所有可观察字节与完整 Frame 保持独立预期。
mod oracle;
use super::*;
use crate::runtime::tests::x64_fixture::guard::{FaultPage, Guard};

#[derive(Clone, Copy, Debug)]
enum Call {
    Relative,
    Register,
    Memory,
}

impl Call {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Relative => &[0xe8, 0x10, 0, 0, 0],
            Self::Register => &[0xff, 0xd0],
            Self::Memory => &[0xff, 0x10],
        }
    }

    fn prepare(self, fixture: &mut Fixture, slot: u64) -> (Frame, u64) {
        let mut state = fixture.state(PC, STACK);
        state.gpr[4] = slot + 8;
        let destination = match self {
            Self::Relative => PC + 21,
            Self::Register => {
                state.gpr[0] = 0x4321;
                0x4321
            }
            Self::Memory => {
                state.gpr[0] = 0x400;
                fixture.write(0x400, 0x4321);
                0x4321
            }
        };
        (state, destination)
    }
}

#[test]
fn exclusive_cross_page_push_checks_both_pages_before_committing() {
    fault_matrix(false);
    success_matrix(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_control::pages::lse --ignored"]
fn lse_cross_page_push_checks_both_pages_before_committing() {
    assert!(Arena::host_features().lse(), "LSE device is required");
    fault_matrix(true);
    success_matrix(true);
}

fn fault_matrix(lse: bool) {
    let mut fixture = Fixture::new(65536);
    let boundary = fixture.memory.page_size() as u64 * 2;
    let mut count = 0;
    for call in [Call::Relative, Call::Register, Call::Memory] {
        let code = fixture.publish(Fixture::artifact(
            PC,
            call.bytes(),
            Fixture::x64_target(lse),
        ));
        for kind in [
            FaultPage::ReadOnly,
            FaultPage::NoAccess,
            FaultPage::EndOfFile,
        ] {
            for offset in [boundary - fixture.memory.page_size() as u64, boundary] {
                let guard = Guard::new(&mut fixture.memory, offset as usize, kind);
                for prefix in 1..8 {
                    for value in [0, MARKER] {
                        verify_fault(&mut fixture, &code, call, &guard, boundary - prefix, value);
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "x64 cross-page push lse={lse}: {count} permission/backing faults and successful retries"
    );
}

fn verify_fault(
    fixture: &mut Fixture,
    code: &Executable,
    call: Call,
    guard: &Guard,
    slot: u64,
    value: u64,
) {
    fixture.write(slot, value);
    let (mut state, destination) = call.prepare(fixture, slot);
    let before = state.clone();
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let stop = fixture.execute(code, &mut state);
    let native = guard.write_fault_reference(&fixture.memory, slot);
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("call={call:?} slot={slot:#x} value={value:#x}: {stop:?}")
    };
    let native_start = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
    guard.check(
        &fault,
        &native,
        slot,
        8,
        &format!(
            "{call:?} value={value:#x} native_start={native_start:#x} lse={}",
            code.artifact().target().native().lse()
        ),
        &maps,
    );
    assert_eq!(
        state, before,
        "call={call:?} slot={slot:#x} value={value:#x}"
    );
    assert_eq!(
        fixture.bytes(),
        memory,
        "failed push changed bytes outside truncated payload"
    );
    assert_eq!(
        fixture.execute(code, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    let expected = Fixture::boundary(
        Fixture::called(&before, destination),
        ExitKind::Call,
        call.bytes().len() as u8,
    );
    assert_eq!(state, expected);
    memory[slot as usize..slot as usize + 8]
        .copy_from_slice(&(PC + call.bytes().len() as u64).to_le_bytes());
    assert_eq!(
        fixture.bytes(),
        memory,
        "retry must commit exactly one guest stack slot"
    );
}

fn success_matrix(lse: bool) {
    let mut fixture = Fixture::new(65536);
    let boundary = fixture.memory.page_size() as u64 * 2;
    let mut count = 0;
    for call in [Call::Relative, Call::Register, Call::Memory] {
        let code = fixture.publish(Fixture::artifact(
            PC,
            call.bytes(),
            Fixture::x64_target(lse),
        ));
        for prefix in 1..8 {
            for value in [0, MARKER] {
                let slot = boundary - prefix;
                fixture.write(slot, value);
                let (mut state, destination) = call.prepare(&mut fixture, slot);
                let expected = Fixture::boundary(
                    Fixture::called(&state, destination),
                    ExitKind::Call,
                    call.bytes().len() as u8,
                );
                let mut memory = fixture.bytes();
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Call)
                );
                assert_eq!(state, expected);
                memory[slot as usize..slot as usize + 8]
                    .copy_from_slice(&(PC + call.bytes().len() as u64).to_le_bytes());
                assert_eq!(fixture.bytes(), memory);
                count += 1;
            }
        }
    }
    eprintln!("x64 cross-page push lse={lse}: {count} successful zero/nonzero slots");
}

#[test]
fn cross_page_target_reads_and_returns_fault_before_changing_guest_state() {
    let mut fixture = Fixture::new(65536);
    let boundary = fixture.memory.page_size() as u64 * 2;
    for returning in [false, true] {
        let bytes: &[u8] = if returning {
            &[0xc2, 0xff, 0xff]
        } else {
            &[0xff, 0x10]
        };
        let code = fixture.code(PC, bytes);
        for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            for offset in [boundary - fixture.memory.page_size() as u64, boundary] {
                let guard = Guard::new(&mut fixture.memory, offset as usize, kind);
                for prefix in 1..8 {
                    read_fault(&mut fixture, &code, returning, &guard, boundary - prefix);
                }
            }
        }
    }
}

fn read_fault(fixture: &mut Fixture, code: &Executable, returning: bool, guard: &Guard, slot: u64) {
    let destination = 0x4321;
    fixture.write(slot, destination);
    fixture.write(STACK - 8, MARKER);
    let mut state = fixture.state(PC, STACK);
    if returning {
        state.gpr[4] = slot
    } else {
        state.gpr[0] = slot
    };
    let before = state.clone();
    let mut memory = fixture.bytes();
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let stop = fixture.execute(code, &mut state);
    // SAFETY: The full load lies in the fixture's live reservation, with deliberate
    // protection/EOF faults; the serial test has no active guest or other oracle.
    let native = unsafe {
        crate::runtime::tests::context_faults::native::reference(
            crate::runtime::tests::context_faults::native::Access::Load,
            (fixture.memory.base() + slot) as *mut u8,
            0,
        )
    }
    .unwrap();
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("returning={returning} slot={slot:#x}: {stop:?}")
    };
    let native_start = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
    guard.check(
        &fault,
        &native,
        slot,
        8,
        &format!("returning={returning} native_start={native_start:#x}"),
        &maps,
    );
    assert_eq!(native.address, fixture.memory.base() + fault.address());
    assert_eq!(state, before);
    assert_eq!(fixture.bytes(), memory);
    fixture.write(slot, destination);
    memory[slot as usize..slot as usize + 8].copy_from_slice(&destination.to_le_bytes());
    let (kind, length, expected) = if returning {
        (
            ExitKind::Return,
            3,
            Fixture::returned(&before, destination, 0xffff),
        )
    } else {
        memory[STACK as usize - 8..STACK as usize].copy_from_slice(&(PC + 2).to_le_bytes());
        (ExitKind::Call, 2, Fixture::called(&before, destination))
    };
    assert_eq!(fixture.execute(code, &mut state), Stop::Boundary(kind));
    assert_eq!(state, Fixture::boundary(expected, kind, length));
    assert_eq!(fixture.bytes(), memory);
}
