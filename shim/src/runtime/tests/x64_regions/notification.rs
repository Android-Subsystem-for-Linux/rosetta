use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::AtomicU32;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_regions::notification --ignored"]
fn real_notice_at_each_region_word_resumes_without_replaying_the_other_stream() {
    if let Some(case) = notice::child_case() {
        let mut fields = case.split(':');
        let taken = fields.next().unwrap().parse().unwrap();
        let tail = fields.next().unwrap().parse().unwrap();
        child(
            Case { taken, tail },
            fields.next().unwrap().parse().unwrap(),
        );
    }
    for case in Case::all() {
        for offset in case.reachable(&artifact(PC, case.bytes())) {
            notice::run(
                module_path!(),
                "real_notice_at_each_region_word_resumes_without_replaying_the_other_stream",
                &format!("{}:{}:{offset}", case.taken, case.tail),
            );
        }
    }
}

fn child(case: Case, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(65536);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.publish(artifact(PC, case.bytes()));
    let trace = case.trace(&fixture);
    let expected = trace.last().unwrap();
    let mut state = trace[0].clone();
    let memory = fixture.bytes();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    let address = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, address, &message);
    // SAFETY: 夹具拥有有限区域、完整窗口、消息与已绑定pipe；没有并发映射变化。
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
    case.check(&trace, &state);
    let nop = fixture.code(expected.pc, &[0x90]);
    let mut pending = state.clone();
    fixture.assert_pending_notice(&nop, &mut pending, &message);
    if state.pc != expected.pc {
        let resume = fixture.publish(artifact(state.pc, case.bytes()));
        assert_eq!(
            fixture.execute(&resume, &mut state),
            Stop::Boundary(case.kind())
        );
        assert_eq!(&state, expected);
    }
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 region {case:?} offset={offset}: state/pending/ack/resume"
    ));
}
