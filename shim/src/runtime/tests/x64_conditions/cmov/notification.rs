//! 真实通知中断 CMOV 时，已完成的读取前滚，未完成的读取只从 CMOV 本身续跑。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_conditions::cmov::notification --ignored"]
fn real_notice_keeps_the_loaded_value_and_does_not_reexecute_the_prefix() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        let case = Scenario::all()
            .into_iter()
            .find(|case| case.name() == name)
            .unwrap();
        child(case, offset.parse().unwrap());
    }
    for case in Scenario::all().into_iter().filter(|case| {
        case.memory
            && (case.width == 4
                || (case.carry
                    && ((case.width == 2 && !case.inverted) || (case.width == 8 && case.inverted))))
    }) {
        for offset in reachable(case) {
            notice::run(
                module_path!(),
                "real_notice_keeps_the_loaded_value_and_does_not_reexecute_the_prefix",
                &format!("{}:{offset}", case.name()),
            );
        }
    }
}

fn reachable(case: Scenario) -> Vec<usize> {
    let artifact = Fixture::artifact(PC, &case.bytes(), Fixture::x64_target(false));
    let mut fixture = Fixture::new(CAPACITY);
    let mut offsets = Vec::new();
    for point in artifact
        .state_points()
        .iter()
        .filter(|point| matches!(point.pc, crate::recovery::Pc::Guest(pc) if pc >= PC + 2))
    {
        for offset in (point.start as usize..point.end as usize).step_by(4) {
            let states = case.prepare(&mut fixture);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut actual = states.initial.clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    states.check(&actual, &format!("{} offset={offset}", case.name()));
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual, states.after),
                other => panic!("{} offset={offset}: {other:?}", case.name()),
            }
        }
    }
    assert!(!offsets.is_empty());
    eprintln!(
        "{} CMOV notification candidates: {}",
        case.name(),
        offsets.len()
    );
    offsets
}

fn child(case: Scenario, offset: usize) -> ! {
    let requested = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested);
    let bytes = case.bytes();
    let code = fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(false)));
    let states = case.prepare(&mut fixture);
    let tail = fixture.code(PC + 2, &bytes[2..]);
    let probe = fixture.code(states.after.pc, &[0x90]);
    let mut actual = states.initial.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: 有限程序使用 fixture 持有的可读窗口；代码与 pipe 在调用期间存活。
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
    states.check(&actual, &format!("{} offset={offset}", case.name()));
    let committed = actual.pc == states.after.pc;
    assert_eq!(message.load(Ordering::Acquire), PREP);
    super::super::notification::pending(&mut fixture, &probe, &mut actual, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&tail, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, states.after);
    }
    // 若 load 已成功，撤去源页后仍可直接执行下一条；不能为恢复再读一次源。
    let guard = Guard::new(&mut fixture.memory, 0x4000, FaultPage::NoAccess);
    guard.arm(&mut fixture.memory);
    assert_eq!(
        fixture.execute(&probe, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = states.after;
    expected.pc += 1;
    assert_eq!(actual, expected);
    let mut memory = states.memory;
    guard.restore(&mut fixture.memory, &mut memory);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "CMOV {} offset={offset}: prefix/load/pending/ack",
        case.name()
    ));
}
