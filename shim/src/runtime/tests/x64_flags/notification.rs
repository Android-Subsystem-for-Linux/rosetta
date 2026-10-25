//! 在原发射词送达真实 pipe 通知；BRK 只用于父进程先识别该输入的可达 PC。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;
const INPUTS: [&str; 13] = [
    "materialized clear",
    "materialized set",
    "add32 carry and zero",
    "add64 signed overflow",
    "sub32 borrow",
    "and64 negative",
    "add8 signed overflow",
    "sub16 borrow",
    "or8 negative",
    "and16 negative",
    "adc-byte-overflow",
    "rol-preserves-status",
    "shrd-word-overflow",
];

struct Scenario {
    condition: Condition,
    input: &'static str,
}

impl Scenario {
    fn parse(name: &str) -> (Self, usize) {
        let mut parts = name.split(':');
        let condition = parts.next().unwrap();
        let condition = CONDITIONS
            .into_iter()
            .find(|case| case.name == condition)
            .unwrap();
        let input = parts.next().unwrap();
        let input = INPUTS.into_iter().find(|name| *name == input).unwrap();
        let offset = parts.next().unwrap().parse().unwrap();
        assert!(parts.next().is_none());
        (Self { condition, input }, offset)
    }

    fn artifact(&self) -> Artifact {
        Compiler::compile(
            Source::new(Isa::X64, 0x1000, self.condition.bytes(&[])).unwrap(),
            target(),
        )
        .unwrap()
    }

    fn state(&self) -> (Frame, Frame) {
        let mut before = frame(Isa::X64);
        before.pc = 0x1000;
        before.flags = OPAQUE;
        let flags = match self.input {
            "materialized clear" => OPAQUE,
            "materialized set" => {
                before.flags |= 0x8d5;
                before.flags
            }
            name => {
                if let Some(case) = DEFERRED.into_iter().find(|case| case.name == name) {
                    before.flags |= 0x8d5;
                    before.deferred = case.record;
                    OPAQUE | case.flags
                } else {
                    let case = records::RECORDS
                        .iter()
                        .find(|case| case.name == name)
                        .unwrap();
                    before = case.frame();
                    before.pc = 0x1000;
                    OPAQUE | case.flags
                }
            }
        };
        let (expected, _) = self.condition.expected(&before, 0, flags);
        (before, expected)
    }
}

#[test]
#[ignore = "Android ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::notification --ignored"]
fn real_notice_at_each_reachable_condition_word_keeps_flags_and_pending() {
    if let Some(name) = notice::child_case() {
        let (scenario, offset) = Scenario::parse(&name);
        child(scenario, offset);
    }
    let mut thread = ExecutionThread::new().unwrap();
    let mut delivered = 0;
    for condition in CONDITIONS {
        for input in INPUTS {
            let mut arena = Arena::new(4 << 20).unwrap();
            let scenario = Scenario { condition, input };
            let artifact = scenario.artifact();
            let (before, expected) = scenario.state();
            let offsets = artifact
                .state_points()
                .iter()
                .filter(|point| matches!(point.pc, crate::recovery::Pc::Guest(_)))
                .flat_map(|point| (point.start as usize..point.end as usize).step_by(4));
            for offset in offsets {
                let trapped = arena.publish(Arc::new(artifact.with_trap(offset))).unwrap();
                let mut state = before.clone();
                // SAFETY: The finite Jcc fragment touches no guest memory; BRK uses the managed handler.
                match unsafe { thread.run(&trapped, &mut state, 0) }.unwrap() {
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP);
                        notice::run(
                            module_path!(),
                            "real_notice_at_each_reachable_condition_word_keeps_flags_and_pending",
                            &format!("{}:{input}:{offset}", condition.name),
                        );
                        delivered += 1;
                    }
                    Stop::Boundary(kind) => {
                        let (_, exit) = condition.expected(&before, 0, expected.flags);
                        assert_eq!(kind, exit);
                        assert_architecture(&state, &expected);
                    }
                    other => panic!("{} {input} offset={offset}: {other:?}", condition.name),
                }
            }
        }
    }
    assert!(delivered > 100);
    eprintln!("x64 Jcc real pipe notices delivered={delivered}");
}

fn child(scenario: Scenario, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut thread = ExecutionThread::new().unwrap();
    thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!thread.acknowledge_interrupt().unwrap());
    let mut arena = Arena::new(65536).unwrap();
    let artifact = scenario.artifact();
    capture(&artifact);
    let code = arena.publish(Arc::new(artifact)).unwrap();
    let probe = Compiler::compile(
        Source::new(Isa::X64, 0x2000, [0x90].as_slice()).unwrap(),
        target(),
    )
    .unwrap();
    let probe = arena.publish(Arc::new(probe)).unwrap();
    let (mut state, mut expected) = scenario.state();
    let message = AtomicU32::new(PREP);
    let address = code.mapping.execute.as_ptr() as u64 + code.offset as u64 + offset as u64;
    notice::stop(&mut output, address, &message);
    // SAFETY: The finite original Jcc code, registered pipe and message remain live; it has no guest memory accesses.
    assert_eq!(
        unsafe { thread.execute(&code, &mut state, 0, Some(&message), None) }.unwrap(),
        Stop::Interrupted
    );
    assert!(state.pc == 0x1000 || state.pc == expected.pc);
    expected.pc = state.pc;
    assert_architecture(&state, &expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    pending(&mut thread, &probe, &mut state, &message);
    drop(thread);
    notice::finish(&format!(
        "Jcc {} {} offset={offset}: architecture/flags/pending/ack",
        scenario.condition.name, scenario.input
    ));
}

fn pending(
    thread: &mut ExecutionThread,
    probe: &Executable,
    state: &mut Frame,
    message: &AtomicU32,
) {
    let mut expected = state.clone();
    expected.pc = 0x2000;
    // SAFETY: The unacknowledged pipe must abort entry before this finite, memory-free NOP.
    assert_eq!(
        unsafe { thread.execute(probe, state, 0, Some(message), None) }.unwrap(),
        Stop::Interrupted
    );
    assert_architecture(state, &expected);
    assert!(thread.acknowledge_interrupt().unwrap());
    // SAFETY: The acknowledged finite NOP accesses no guest memory and all owners remain live.
    assert_eq!(
        unsafe { thread.execute(probe, state, 0, Some(message), None) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    expected.pc = 0x2001;
    assert_architecture(state, &expected);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    assert!(!thread.acknowledge_interrupt().unwrap());
}
