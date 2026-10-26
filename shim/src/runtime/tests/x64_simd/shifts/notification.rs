use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::AtomicU32;

impl Case {
    fn notice_name(self) -> String {
        format!(
            "{:?}-{}-xmm{}-{:?}",
            self.kind.direction, self.kind.bits, self.destination, self.count
        )
    }
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::shifts::notification --ignored"]
fn real_notice_at_shift_words_preserves_unmasked_count_and_captured_memory() {
    if let Some(input) = notice::child_case() {
        let (name, offset) = input.rsplit_once(':').unwrap();
        child(
            Case::probes()
                .into_iter()
                .find(|case| case.notice_name() == name)
                .unwrap(),
            offset.parse().unwrap(),
        );
    }
    for case in Case::probes() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        for offset in case.reachable(&artifact, u64::MAX) {
            notice::run(
                module_path!(),
                "real_notice_at_shift_words_preserves_unmasked_count_and_captured_memory",
                &format!("{}:{offset}", case.notice_name()),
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
    let snapshot = case.snapshot(&mut fixture, u64::MAX);
    let mut actual = snapshot.trace[0].clone();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    notice::stop(
        &mut output,
        code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64,
        &message,
    );
    // SAFETY: 夹具保留完整窗口、Frame、代码、message和已绑定pipe；移位片段有限。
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
    let committed = snapshot.check(&fixture, &actual);
    if let Some(read) = read {
        assert_eq!(committed, offset >= read);
    }
    let nop = fixture.code(snapshot.after.pc, &[0x90]);
    let mut pending = actual.clone();
    fixture.assert_pending_notice(&nop, &mut pending, &message);
    let mut expected = snapshot.after.clone();
    if matches!(case.count, Count::Memory) {
        fixture.write(SLOT, 1);
        if !committed {
            expected = case.result(snapshot.trace.last().unwrap(), 1);
        }
    }
    let memory = fixture.bytes();
    if !committed {
        let start = (actual.pc - PC) as usize;
        let resume = fixture.code(actual.pc, &bytes[start..]);
        assert_eq!(
            fixture.execute(&resume, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    assert_eq!(actual, expected);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "SSE shift {case:?} offset={offset}: captured-count/resume"
    ));
}
