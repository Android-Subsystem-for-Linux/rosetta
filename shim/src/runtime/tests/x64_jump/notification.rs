use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_jump::notification --ignored"]
fn real_notice_at_each_jump_word_preserves_target_stack_and_prefix_effects() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = Case::all()
            .into_iter()
            .find(|case| case.name == name)
            .unwrap();
        child(case, offset.parse().unwrap());
    }
    for case in Case::all() {
        for offset in case.reachable() {
            notice::run(
                module_path!(),
                "real_notice_at_each_jump_word_preserves_target_stack_and_prefix_effects",
                &format!("{}:{offset}", case.name),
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
    let tail = fixture.code(case.jump_pc(), case.jump);
    let probe = fixture.code(case.target, &[0x90]);
    let before = case.prepare(&mut fixture);
    let memory = fixture.bytes();
    let mut actual = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: 有限跳转片段的源和目标槽均由fixture持有，控制pipe在调用期间存活。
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
    let committed = case.check(&before, &actual);
    let resume_pc = actual.pc;
    assert_eq!(fixture.bytes(), memory);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    fixture.assert_pending_notice(&probe, &mut actual, &message);
    if !committed {
        let resume = if resume_pc == PC { &code } else { &tail };
        assert_eq!(
            fixture.execute(resume, &mut actual),
            Stop::Boundary(ExitKind::Jump)
        );
        assert_eq!(actual, case.jumped(&before));
    }
    assert_eq!(
        fixture.execute(&probe, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = case.jumped(&before);
    expected.pc += 1;
    expected.exit = ExitKind::Fallthrough.encode(0);
    assert_eq!(actual, expected);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "JMP {} offset={offset}: target/stack/prefix/pending/ack",
        case.name
    ));
}
