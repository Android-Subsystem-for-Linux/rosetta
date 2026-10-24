use super::*;
use crate::runtime::tests::context_faults::native::{self, Access};

fn source_cases(width: usize) -> Vec<Case> {
    let slot = 0x3180;
    let mut push = Case::push_memory(width);
    push.registers = vec![(1, slot)];
    let mut pop = Case::pop_register(width, 5);
    pop.registers = vec![(4, slot)];
    let mut memory = Case::pop_memory(width);
    memory.registers = vec![(1, 0x600), (4, slot)];
    let mut leave = Case::leave(width);
    leave.registers = vec![(5, slot)];
    vec![push, pop, memory, leave]
}

#[test]
fn source_load_faults_keep_original_rsp_destination_flags_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 8] {
        for case in source_cases(width) {
            let code = compile(&mut fixture, &case, false);
            for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let guard = Guard::new(&mut fixture.memory, 0x3000, kind);
                let (before, mut memory) = prepare(&mut fixture, &case, DATA);
                let address = case.read_address(&before).unwrap();
                guard.arm(&mut fixture.memory);
                let maps = guard.mappings(&fixture.memory);
                let mut state = before.clone();
                let stop = fixture.execute(&code, &mut state);
                // SAFETY: The fixture retains this fully protected source page; guest
                // execution is stopped and the serial test exclusively owns the oracle.
                let reference = unsafe {
                    native::reference(
                        Access::Load,
                        (fixture.memory.base() + address) as *mut u8,
                        0,
                    )
                }
                .unwrap();
                guard.restore(&mut fixture.memory, &mut memory);
                let Stop::Fault(fault) = stop else {
                    panic!("{} {stop:?}", case.name)
                };
                guard.check(&fault, &reference, address, case.width, &case.name, &maps);
                assert_eq!(state, before, "{}", case.name);
                assert_eq!(fixture.bytes(), memory);
                retry(&mut fixture, &case, &code, before, state, memory);
            }
        }
    }
}

#[test]
fn readonly_sources_do_not_require_write_permission() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 8] {
        for case in source_cases(width) {
            let code = compile(&mut fixture, &case, false);
            let guard = Guard::new(&mut fixture.memory, 0x3000, FaultPage::ReadOnly);
            let (mut state, memory) = prepare(&mut fixture, &case, DATA);
            let (expected, mut expected_memory) = case.expected(&state, &memory);
            guard.arm(&mut fixture.memory);
            let stop = fixture.execute(&code, &mut state);
            guard.restore(&mut fixture.memory, &mut expected_memory);
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{}", case.name);
            assert_eq!(state, expected);
            assert_eq!(fixture.bytes(), expected_memory);
        }
    }
}

#[test]
fn exclusive_write_probe_preserves_both_widths_on_permissions_and_eof() {
    destination_matrix(false);
}

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_stack::faults::lse --ignored"]
fn lse_write_probe_preserves_both_widths_on_permissions_and_eof() {
    assert!(Arena::host_features().lse(), "LSE device required");
    destination_matrix(true);
}

fn destination_cases(width: usize, slot: u64) -> Vec<Case> {
    let mut register = Case::push_register(width, 0);
    register.registers = vec![(4, slot + width as u64)];
    let mut stack = Case::push_register(width, 4);
    stack.registers = vec![(4, slot + width as u64)];
    let mut push = Case::push_memory(width);
    push.registers = vec![(1, 0x400), (4, slot + width as u64)];
    let mut pop = Case::pop_memory(width);
    pop.registers = vec![(1, slot)];
    vec![register, stack, push, pop]
}

fn destination_matrix(lse: bool) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for width in [2, 8] {
        let mut positions = vec![(0x3180, 0x3000)];
        for prefix in 1..width {
            positions.extend([
                (0x4000 - prefix as u64, 0x3000),
                (0x4000 - prefix as u64, 0x4000),
            ]);
        }
        for (slot, protected) in positions {
            for case in destination_cases(width, slot) {
                let code = compile(&mut fixture, &case, lse);
                for kind in [
                    FaultPage::ReadOnly,
                    FaultPage::NoAccess,
                    FaultPage::EndOfFile,
                ] {
                    let guard = Guard::new(&mut fixture.memory, protected, kind);
                    for marker in [0, 0xa5] {
                        write_fault(&mut fixture, &case, &code, &guard, slot, marker);
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 stack destination lse={lse}: {count} exact faults and retries");
}

fn write_fault(
    fixture: &mut Fixture,
    case: &Case,
    code: &Executable,
    guard: &Guard,
    slot: u64,
    marker: u8,
) {
    let (before, mut memory) = prepare(fixture, case, DATA);
    memory[slot as usize..slot as usize + case.width].fill(marker);
    fixture.write_bytes(0, &memory);
    guard.arm(&mut fixture.memory);
    let maps = guard.mappings(&fixture.memory);
    let mut state = before.clone();
    let stop = fixture.execute(code, &mut state);
    let reference = guard.write_fault_reference(&fixture.memory, slot);
    guard.restore(&mut fixture.memory, &mut memory);
    let Stop::Fault(fault) = stop else {
        panic!("{} marker={marker:#x}: {stop:?}", case.name)
    };
    guard.check(&fault, &reference, slot, case.width, &case.name, &maps);
    assert_eq!(state, before, "{}", case.name);
    assert_eq!(fixture.bytes(), memory, "{} partial write", case.name);
    retry(fixture, case, code, before, state, memory);
}

fn retry(
    fixture: &mut Fixture,
    case: &Case,
    code: &Executable,
    before: Frame,
    mut state: Frame,
    mut memory: Vec<u8>,
) {
    // A changed readable input makes reusing a captured value from the failed
    // attempt observable, including POP-to-memory and memory-source PUSH.
    case.prepare(&before, &mut memory, DATA ^ 0xffff);
    fixture.write_bytes(0, &memory);
    let (expected, expected_memory) = case.expected(&before, &memory);
    assert_eq!(
        fixture.execute(code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough),
        "{}",
        case.name
    );
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), expected_memory);
}
