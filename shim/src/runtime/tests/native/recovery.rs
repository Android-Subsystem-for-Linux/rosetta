use super::*;

#[test]
fn each_reachable_target_prefix_word_recovers_the_new_owner_and_complete_guest_bank() {
    if Fixture::child(
        "recovery::each_reachable_target_prefix_word_recovers_the_new_owner_and_complete_guest_bank",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let caller = fixture.publish(
        CALLER,
        &[0x9100_1400, Fixture::branch(CALLER + 4, CALLEE, true)],
    );
    let artifact = fixture.artifact(CALLEE, &[0xd503_201f, 0xd503_201f, 0xd503_201f, SVC]);
    let prefix = artifact.chain_offset().unwrap() as usize;
    let input = fixture.input(CALLER);
    let mut at_entry = fixture.expected(&input, CALLEE, ExitKind::Call, 4);
    at_entry.gpr[0] += 5;
    at_entry.gpr[30] = CALLER + 8;
    let mut finished = at_entry.clone();
    finished.pc = CALLEE + 16;
    finished.exit = ExitKind::Syscall.encode(4);
    let (mut captured, mut unreachable) = (0, 0);
    for offset in (prefix..artifact.code().len()).step_by(4) {
        let target = fixture.install(artifact.with_trap(offset));
        let mut actual = input.clone();
        match fixture.execute(&caller, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "prefix {offset}");
                assert_eq!(fault.address(), CALLEE);
                assert_eq!(
                    fault.native_pc,
                    Some(
                        target.mapping.execute.as_ptr() as u64
                            + target.offset as u64
                            + offset as u64
                    )
                );
                assert_eq!(actual, at_entry, "prefix {offset}: complete target state");
                captured += 1;
            }
            Stop::Boundary(ExitKind::Syscall) => {
                // No artificial pending: its cold path is genuinely untaken.
                assert_eq!(actual, finished, "unreachable prefix {offset}");
                unreachable += 1;
            }
            other => panic!("prefix {offset}: {other:?}"),
        }
    }
    assert!(captured >= 5, "must trap every normal-path prefix word");
    assert_eq!(captured + unreachable, (artifact.code().len() - prefix) / 4);
    eprintln!(
        "native target-prefix BRK: captured={captured}, untaken-pending={unreachable}; new-owner native PC and full GP/SP/Q/TLS/NZCV/FP verified"
    );
    drop(fixture);
    Fixture::complete();
}
