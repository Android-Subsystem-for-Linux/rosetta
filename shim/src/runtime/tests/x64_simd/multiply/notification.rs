use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use recovery::RegisterCase;
use std::sync::atomic::AtomicU32;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::multiply::notification --ignored"]
fn real_notice_at_product_words_preserves_live_inputs_and_resumes_once() {
    if let Some(input) = notice::child_case() {
        let (name, offset) = input.rsplit_once(':').unwrap();
        child(
            RegisterCase::all()
                .find(|case| case.name() == name)
                .unwrap(),
            offset.parse().unwrap(),
        );
    }
    for case in RegisterCase::all() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        for offset in case.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_notice_at_product_words_preserves_live_inputs_and_resumes_once",
                &format!("{}:{offset}", case.name()),
            );
        }
    }
}

fn child(case: RegisterCase, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let bytes = case.program();
    let artifact = Fixture::artifact(PC, &bytes, target());
    let commit = RegisterCase::commit(&artifact);
    let code = fixture.publish(artifact);
    let snapshot = case.snapshot(&fixture);
    let mut actual = snapshot.trace[0].clone();
    let message = AtomicU32::new(crate::runtime::abi::SYSMSG__THREAD_STATE_PREP);
    notice::stop(
        &mut output,
        code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64,
        &message,
    );
    // SAFETY: 有限片段的代码、Frame、窗口、message与已绑定pipe都由夹具保持存活。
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
    assert_eq!(committed, offset >= commit);
    let nop = fixture.code(snapshot.after.pc, &[0x90]);
    let mut pending = actual.clone();
    fixture.assert_pending_notice(&nop, &mut pending, &message);
    if !committed {
        let start = (actual.pc - PC) as usize;
        let resume = fixture.code(actual.pc, &bytes[start..]);
        assert_eq!(
            fixture.execute(&resume, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    assert_eq!(actual, snapshot.after);
    assert_eq!(fixture.bytes(), snapshot.memory);
    drop(fixture);
    notice::finish(&format!(
        "{} offset={offset}: captured-product/resume",
        case.name()
    ));
}
