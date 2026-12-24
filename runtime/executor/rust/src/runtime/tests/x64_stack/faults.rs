use super::*;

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

fn retry_state(fixture: &mut Fixture, case: &Case, before: &Frame) -> (Frame, Vec<u8>) {
    let mut memory = fixture.bytes();
    case.prepare(before, &mut memory, DATA ^ 0xffff);
    fixture.write_bytes(0, &memory);
    case.expected(before, &memory)
}

#[test]
fn source_load_faults_keep_original_rsp_destination_flags_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 8] {
        for case in source_cases(width) {
            let code = compile(&mut fixture, &case, false);
            for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
                let probe_before = case.input(fixture.state(PC, STACK));
                let address = case.read_address(&probe_before).unwrap() as usize;
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::load_at(address, 0x3000, case.width, kind, &case.name),
                    |fixture| prepare(fixture, &case, DATA),
                    |fixture, before| retry_state(fixture, &case, before),
                );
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
#[ignore = "Android LSE: ./gradlew device --args='shim -- x64_stack::faults::lse --ignored'"]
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
        for (slot, protected) in write_positions_at(0x3000, width) {
            for case in destination_cases(width, slot as u64) {
                let code = compile(&mut fixture, &case, lse);
                for kind in [
                    FaultPage::ReadOnly,
                    FaultPage::NoAccess,
                    FaultPage::EndOfFile,
                ] {
                    for marker in [0, 0xa5] {
                        fixture.assert_memory_fault_and_retry(
                            &code,
                            FaultCase::write_page(slot, protected, case.width, kind, &case.name),
                            |fixture| {
                                let (before, mut memory) = prepare(fixture, &case, DATA);
                                memory[slot..slot + case.width].fill(marker);
                                fixture.write_bytes(0, &memory);
                                (before, memory)
                            },
                            |fixture, before| retry_state(fixture, &case, before),
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 stack destination lse={lse}: {count} exact faults and retries");
}
