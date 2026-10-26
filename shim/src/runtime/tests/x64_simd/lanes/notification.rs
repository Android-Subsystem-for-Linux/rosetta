use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::AtomicU32;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::lanes::notification --ignored"]
fn real_notice_at_each_lane_word_preserves_live_sources_and_read_commit() {
    if let Some(input) = notice::child_case() {
        let (name, offset) = input.rsplit_once(':').unwrap();
        child(
            Case::probes()
                .into_iter()
                .find(|case| format!("{case:?}") == name)
                .unwrap(),
            offset.parse().unwrap(),
        );
    }
    for case in Case::probes() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        for offset in case.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_notice_at_each_lane_word_preserves_live_sources_and_read_commit",
                &format!("{case:?}:{offset}"),
            );
        }
    }
}

fn child(case: Case, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let bytes = case.program();
    let artifact = Fixture::artifact(PC, &bytes, target());
    let read = case.read_commit(&artifact);
    let code = fixture.publish(artifact);
    let snapshot = case.snapshot(&mut fixture);
    let mut actual = snapshot.trace[0].clone();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    let address = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, address, &message);
    // SAFETY: 有限片段的代码、窗口、Frame、message与控制pipe均由本夹具保留。
    assert_eq!(
        unsafe {
            fixture.thread.execute(
                &code,
                &mut actual,
                fixture.memory.base(),
                Some(&message),
                None,
            )
        }
        .unwrap(),
        Stop::Interrupted
    );
    snapshot.check(&fixture, &actual);
    let committed = actual.pc == snapshot.after.pc;
    if let Some(read) = read {
        assert_eq!(committed, offset >= read);
    }
    let nop = fixture.code(snapshot.after.pc, &[0x90]);
    let mut pending = actual.clone();
    fixture.assert_pending_notice(&nop, &mut pending, &message);
    let mut expected = snapshot.after.clone();
    if case.memory() {
        let fresh = vector(6, 0x4f);
        fixture.write_bytes(SLOT as usize, &fresh);
        if !committed {
            expected = case.apply(snapshot.trace.last().unwrap(), fresh);
        }
    }
    let memory = fixture.bytes();
    if !committed {
        let start = (actual.pc - PC) as usize;
        let resume = fixture.publish(Fixture::artifact(actual.pc, &bytes[start..], target()));
        assert_eq!(
            fixture.execute(&resume, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    assert_eq!(actual, expected);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "SIMD lane {case:?} offset={offset}: live-source/read-commit/resume"
    ));
}
