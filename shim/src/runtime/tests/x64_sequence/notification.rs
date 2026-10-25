//! REP 的真实控制通知：逐词恢复后从恢复的 PC 继续，结果必须等于未中断执行。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_sequence::notification --ignored"]
fn real_pipe_at_each_rep_word_resumes_the_remaining_work() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = CASES.iter().find(|case| case.name == name).unwrap();
        child(case, offset.parse().unwrap());
    }
    let mut count = 0;
    for case in CASES.iter().filter(|case| case.repeat) {
        let mut instructions = prefix(case);
        instructions.push(case.bytes.to_vec());
        let boundaries = boundaries(case, &instructions);
        for offset in first_mismatch(case, false, &instructions.concat(), &boundaries).unwrap() {
            notice::run(
                module_path!(),
                "real_pipe_at_each_rep_word_resumes_the_remaining_work",
                &format!("{}:{offset}", case.name),
            );
            count += 1;
        }
    }
    eprintln!("x64 REP real pipe/resume captured={count}");
    assert!(count > 0);
}

fn child(case: &Case, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut instructions = prefix(case);
    instructions.push(case.bytes.to_vec());
    let boundaries = boundaries(case, &instructions);
    let bytes = instructions.concat();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.code(PC, &bytes);
    let (mut state, _) = initial(&mut fixture, case);
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: 产物、地址窗口与通知 pipe 在本次有限执行期间均由夹具持有。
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
    assert_eq!(message.load(Ordering::Acquire), PREP);
    let memory = fixture.bytes();
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let recovered = check_boundary(&mut fixture, case, &boundaries, state, &memory).unwrap();
    resume(
        &mut fixture,
        &bytes,
        recovered,
        &memory,
        boundaries.last().unwrap(),
    )
    .unwrap();
    drop(fixture);
    notice::finish(&format!("{} offset={offset}: precise resume", case.name));
}
