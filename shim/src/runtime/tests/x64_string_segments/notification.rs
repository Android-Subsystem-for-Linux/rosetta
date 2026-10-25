//! FS/GS 地址形成与访存期间的真实 pipe 通知，保留完整现场和一次提交。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_string_segments::notification --ignored"]
fn real_notice_at_segmented_words_keeps_guest_offsets_and_one_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = Case::recovery_cases()
            .into_iter()
            .find(|case| case.name() == name)
            .unwrap();
        child(case, offset.parse().unwrap());
    }
    for case in Case::recovery_cases() {
        for offset in case.reachable() {
            notice::run(
                module_path!(),
                "real_notice_at_segmented_words_keeps_guest_offsets_and_one_commit",
                &format!("{}:{offset}", case.name()),
            );
        }
    }
}

fn child(case: Case, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(128 * 1024);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    let code = fixture.code(PC, &case.bytes());
    let (before, memory) = case.prepare(&mut fixture, 3);
    let probe = fixture.code(PC + case.bytes().len() as u64, &[0x90]);
    let mut actual = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: 源、目的、代码和控制pipe均由fixture持有，指令没有无界循环。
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
    let committed = case.check(&fixture, &before, &memory, &actual);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    fixture.assert_pending_notice(&probe, &mut actual, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }
    assert_eq!(
        fixture.execute(&probe, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected_memory = memory;
    let mut expected = case.expected(&before, 3, &mut expected_memory);
    expected.pc += 1;
    assert_eq!(actual, expected);
    assert_eq!(fixture.bytes(), expected_memory);
    drop(fixture);
    notice::finish(&format!(
        "{} offset={offset}: segment/offset/commit/pending/ack",
        case.name()
    ));
}
