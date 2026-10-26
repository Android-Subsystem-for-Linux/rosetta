use super::recovery::{Effect, Probe};
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::AtomicU32;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::notification --ignored"]
fn real_notice_at_each_sse_word_keeps_capture_commit_and_prefix_once() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.rsplit_once(':').unwrap();
        child(
            Probe::all().into_iter().find(|p| p.name == name).unwrap(),
            offset.parse().unwrap(),
        );
    }
    for probe in Probe::all() {
        let artifact = Fixture::artifact(PC, &probe.program(true), target());
        for offset in probe.reachable(&artifact, true) {
            notice::run(
                module_path!(),
                "real_notice_at_each_sse_word_keeps_capture_commit_and_prefix_once",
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
    let bytes = probe.program(true);
    let artifact = Fixture::artifact(PC, &bytes, target());
    let commit = probe.commit_offset(&artifact);
    let code = fixture.publish(artifact);
    let snapshot = probe.snapshot(&mut fixture, true, probe.slot());
    let mut state = snapshot.trace[0].clone();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    let address = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, address, &message);
    // SAFETY: 夹具保留完整窗口、代码、Frame、控制pipe与message；此片段有限。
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
    let committed = snapshot.check(&fixture, &state, probe.name);
    assert_eq!(
        committed,
        offset >= commit,
        "{} offset={offset}",
        probe.name
    );
    let nop = fixture.code(snapshot.after.pc, &[0x90]);
    let mut pending = state.clone();
    fixture.assert_pending_notice(&nop, &mut pending, &message);
    let mut expected = snapshot.after.clone();
    if !matches!(probe.effect, Effect::Store) {
        let fresh = vector(4, 0x23);
        fixture.write_bytes(probe.slot() as usize, &fresh);
        if !committed {
            expected = probe.apply(snapshot.trace.last().unwrap(), fresh);
        }
    }
    let memory = probe.memory_after(
        snapshot.trace.last().unwrap(),
        probe.slot(),
        &fixture.bytes(),
    );
    if !committed {
        let offset = (state.pc - PC) as usize;
        let resume = fixture.publish(Fixture::artifact(state.pc, &bytes[offset..], target()));
        assert_eq!(
            fixture.execute(&resume, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    assert_eq!(state, expected);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "SSE2 {} offset={offset}: snapshot/pending/ack/resume",
        probe.name
    ));
}
