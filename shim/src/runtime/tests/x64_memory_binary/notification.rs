use super::recovery::Probe;
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::AtomicU32;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_memory_binary::notification --ignored"]
fn real_pipe_at_each_memory_alu_word_keeps_exactly_one_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.rsplit_once(':').unwrap();
        let probe = Probe::all()
            .into_iter()
            .find(|probe| probe.name == name)
            .unwrap();
        child(probe, offset.parse().unwrap());
    }
    for probe in Probe::all() {
        let artifact =
            Fixture::artifact(PC, &probe.case.bytes(), Fixture::x64_target(probe.case.lse));
        for offset in probe.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_pipe_at_each_memory_alu_word_keeps_exactly_one_commit",
                &format!("{}:{offset}", probe.name),
            );
        }
    }
}

fn child(probe: Probe, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let artifact = Fixture::artifact(PC, &probe.case.bytes(), Fixture::x64_target(probe.case.lse));
    let code = fixture.publish(artifact);
    let snapshot = probe.snapshot(&mut fixture);
    let after = fixture.code(snapshot.after.pc, &[0x90]);
    let mut state = snapshot.before.clone();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    let address = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, address, &message);
    // SAFETY: 本scope持有真实代码、窗口、控制pipe和message，snippet有限且无外部访存。
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &code,
                &mut state,
                fixture.memory.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Interrupted
    );
    let committed = snapshot.check(&fixture, &state, &format!("{} offset={offset}", probe.name));
    fixture.assert_pending_notice(&after, &mut state, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, snapshot.after);
        assert_eq!(fixture.bytes(), snapshot.after_memory);
    }
    assert_eq!(
        fixture.execute(&after, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = snapshot.after;
    expected.pc += 1;
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), snapshot.after_memory);
    drop(fixture);
    notice::finish(&format!(
        "memory ALU {} offset={offset}: commit/pending/ack",
        probe.name
    ));
}
