//! 真实 pipe 通知不会把未提交栈操作重放，也不会重复已提交的栈写入。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

struct Scenario {
    case: Case,
    lse: bool,
}

impl Scenario {
    fn new(case: Case, lse: bool) -> Self {
        Self { case, lse }
    }

    fn name(&self) -> String {
        format!("{}-lse-{}", self.case.name, self.lse)
    }

    fn parse(name: &str) -> Self {
        scenarios()
            .into_iter()
            .find(|scenario| scenario.name() == name)
            .unwrap_or_else(|| panic!("unknown x64 stack notification scenario {name}"))
    }

    fn artifact(&self) -> Artifact {
        Fixture::artifact(PC, &self.case.bytes, Fixture::x64_target(self.lse))
    }

    fn reachable(&self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let mut offsets = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let (before, mut memory) = prepare(&mut fixture, &self.case, DATA);
            let (after, after_memory) = self.case.expected(&before, &memory);
            let mut state = before.clone();
            let code = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        self.name()
                    );
                    check_recovered(
                        &fixture,
                        &before,
                        &after,
                        &after_memory,
                        &state,
                        &mut memory,
                    );
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                stop => panic!("{} offset={offset}: {stop:?}", self.name()),
            }
        }
        assert!(!offsets.is_empty());
        eprintln!(
            "{} notification candidates: reachable={}",
            self.name(),
            offsets.len()
        );
        offsets
    }
}

fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario::new(Case::push_memory(8), false),
        Scenario::new(Case::push_memory(8), true),
        Scenario::new(Case::pop_memory(8), false),
        Scenario::new(Case::leave(8), false),
        Scenario::new(Case::push_memory(2), false),
        Scenario::new(Case::pop_memory(2), false),
    ]
}

#[test]
#[ignore = "Android LSE/ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_stack::notification --ignored"]
fn real_pipe_notice_at_each_stack_word_keeps_one_complete_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        child(Scenario::parse(name), offset.parse().unwrap());
    }
    assert!(
        Arena::host_features().lse(),
        "LSE notification case requires hardware support"
    );
    for scenario in scenarios() {
        let artifact = scenario.artifact();
        for offset in scenario.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_stack_word_keeps_one_complete_commit",
                &format!("{}:{offset}", scenario.name()),
            );
        }
    }
}

fn child(scenario: Scenario, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(CAPACITY);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.publish(scenario.artifact());
    let (before, mut memory) = prepare(&mut fixture, &scenario.case, DATA);
    let (after, after_memory) = scenario.case.expected(&before, &memory);
    let probe = fixture.code(after.pc, &[0x90]);
    let mut state = before.clone();
    let message = AtomicU32::new(PREP);
    let target = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, target, &message);
    // SAFETY: All code, window and pipe owners remain live throughout the finite execution.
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
    let committed = check_recovered(
        &fixture,
        &before,
        &after,
        &after_memory,
        &state,
        &mut memory,
    );
    assert_eq!(message.load(Ordering::Acquire), PREP);
    pending(&mut fixture, &probe, &mut state, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, after);
    }
    assert_eq!(
        fixture.execute(&probe, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = after;
    expected.pc += 1;
    assert_eq!(state, expected);
    memory.copy_from_slice(&after_memory);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 stack {} offset={offset}: Frame/memory/commit/pending/ack",
        scenario.name()
    ));
}

fn pending(fixture: &mut Fixture, probe: &Executable, state: &mut Frame, message: &AtomicU32) {
    let mut expected = state.clone();
    expected.pc = probe.artifact().entry();
    // SAFETY: The live pipe has an unacknowledged notice; entry must stop before this NOP.
    assert_eq!(
        unsafe {
            fixture
                .thread
                .execute(probe, state, fixture.memory.base(), Some(message), None)
        }
        .unwrap(),
        Stop::Interrupted
    );
    assert_eq!(state, &expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(fixture.thread.acknowledge_interrupt().unwrap());
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
}
