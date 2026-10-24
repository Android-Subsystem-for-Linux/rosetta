//! 原机器码每个 CALL/RET 提交阶段的真实 pipe 通知；不替换指令或通用现场。
use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[derive(Clone, Copy, Debug)]
enum Scenario {
    RelativeCall,
    OverlappingCall,
    RipRelativeCall,
    ReturnImmediate,
    CrossPageCall { lse: bool },
}

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::RelativeCall => "relative-call",
            Self::OverlappingCall => "overlapping-call",
            Self::RipRelativeCall => "rip-relative-call",
            Self::ReturnImmediate => "return-immediate",
            Self::CrossPageCall { lse: true } => "cross-page-lse",
            Self::CrossPageCall { lse: false } => "cross-page-exclusive",
        }
    }

    fn parse(name: &str) -> Self {
        match name {
            "relative-call" => Self::RelativeCall,
            "overlapping-call" => Self::OverlappingCall,
            "rip-relative-call" => Self::RipRelativeCall,
            "return-immediate" => Self::ReturnImmediate,
            "cross-page-lse" => Self::CrossPageCall { lse: true },
            "cross-page-exclusive" => Self::CrossPageCall { lse: false },
            other => panic!("unknown x64 notification scenario {other}"),
        }
    }

    fn call(self) -> Option<CallCase> {
        match self {
            Self::RelativeCall | Self::CrossPageCall { .. } => Some(CallCase::direct()),
            Self::OverlappingCall => Some(CallCase::overlap()),
            Self::RipRelativeCall => Some(CallCase::rip_relative()),
            Self::ReturnImmediate => None,
        }
    }

    fn artifact(self) -> Artifact {
        let target = Fixture::x64_target(matches!(self, Self::CrossPageCall { lse: true }));
        match self.call() {
            Some(case) => Fixture::artifact(case.pc, &case.bytes, target),
            None => Fixture::artifact(PC, &[0xc2, 0xff, 0xff], target),
        }
    }

    fn prepare(self, fixture: &mut Fixture) -> Transfer {
        if let Some(case) = self.call() {
            let mut before = fixture.prepare(&case);
            if matches!(self, Self::CrossPageCall { .. }) {
                let slot = fixture.memory.page_size() as u64 * 2 - 1;
                fixture.write(slot, MARKER);
                before.gpr[4] = slot + 8;
            }
            let after = Fixture::called(&before, case.target);
            Transfer {
                before,
                after,
                kind: ExitKind::Call,
                length: case.bytes.len() as u8,
            }
        } else {
            fixture.write(STACK, 0x4321);
            let before = fixture.state(PC, STACK);
            let after = Fixture::returned(&before, 0x4321, 0xffff);
            Transfer {
                before,
                after,
                kind: ExitKind::Return,
                length: 3,
            }
        }
    }

    fn reachable(self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(65536);
        let mut offsets = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let transfer = self.prepare(&mut fixture);
            let mut state = transfer.before.clone();
            let mut memory = fixture.bytes();
            let trapped = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&trapped, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{self:?} offset={offset}");
                    transfer.check(&fixture, &state, &mut memory);
                    offsets.push(offset);
                }
                Stop::Boundary(kind) => assert_eq!(kind, transfer.kind),
                stop => panic!("{self:?} offset={offset}: {stop:?}"),
            }
        }
        assert!(!offsets.is_empty());
        eprintln!(
            "{self:?} notification candidates: reachable={} unreachable_not_passed={}",
            offsets.len(),
            artifact.code().len() / 4 - offsets.len()
        );
        offsets
    }
}

struct Transfer {
    before: Frame,
    after: Frame,
    kind: ExitKind,
    length: u8,
}

impl Transfer {
    fn check(&self, fixture: &Fixture, state: &Frame, memory: &mut [u8]) -> bool {
        let committed = if self.kind == ExitKind::Call {
            fixture.read(self.before.gpr[4] - 8) == PC + u64::from(self.length)
        } else {
            state.pc == self.after.pc
        };
        let expected = if committed { &self.after } else { &self.before };
        Fixture::recovered(state, expected, self.kind, self.length);
        if committed {
            self.commit_memory(memory);
        }
        assert_eq!(fixture.bytes(), memory);
        committed
    }

    fn commit_memory(&self, memory: &mut [u8]) {
        if self.kind == ExitKind::Call {
            let slot = self.before.gpr[4] as usize - 8;
            memory[slot..slot + 8].copy_from_slice(&(PC + u64::from(self.length)).to_le_bytes());
        }
    }
}

#[test]
#[ignore = "Android LSE/ptrace: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_control::notification --ignored"]
fn real_pipe_notice_at_each_control_word_keeps_one_stack_commit() {
    if let Some(case) = notice::child_case() {
        let (name, offset) = case.split_once(':').unwrap();
        child(Scenario::parse(name), offset.parse().unwrap());
    }
    assert!(
        Arena::host_features().lse(),
        "LSE notification case requires hardware support"
    );
    for scenario in [
        Scenario::RelativeCall,
        Scenario::OverlappingCall,
        Scenario::RipRelativeCall,
        Scenario::ReturnImmediate,
        Scenario::CrossPageCall { lse: false },
        Scenario::CrossPageCall { lse: true },
    ] {
        let artifact = scenario.artifact();
        for offset in scenario.reachable(&artifact) {
            notice::run(
                module_path!(),
                "real_pipe_notice_at_each_control_word_keeps_one_stack_commit",
                &format!("{}:{offset}", scenario.name()),
            );
        }
    }
}

fn child(scenario: Scenario, offset: usize) -> ! {
    let requested_mask = mask::install();
    let (receiver, mut output) = notice::child_io();
    let mut fixture = Fixture::new(65536);
    fixture.thread.bind_interrupt(receiver).unwrap();
    mask::verify(requested_mask);
    assert!(!fixture.thread.acknowledge_interrupt().unwrap());
    let code = fixture.publish(scenario.artifact());
    let transfer = scenario.prepare(&mut fixture);
    let probe = fixture.code(transfer.after.pc, &[0x90]);
    let mut state = transfer.before.clone();
    let mut memory = fixture.bytes();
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
    let committed = transfer.check(&fixture, &state, &mut memory);
    assert_eq!(message.load(Ordering::Acquire), PREP);
    pending(&mut fixture, &probe, &mut state, &message);
    if !committed {
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(transfer.kind)
        );
        assert_eq!(
            state,
            Fixture::boundary(transfer.after.clone(), transfer.kind, transfer.length)
        );
    }
    assert_eq!(
        fixture.execute(&probe, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = Fixture::boundary(transfer.after.clone(), ExitKind::Fallthrough, 0);
    expected.pc += 1;
    assert_eq!(state, expected);
    transfer.commit_memory(&mut memory);
    assert_eq!(fixture.bytes(), memory);
    drop(fixture);
    notice::finish(&format!(
        "x64 {scenario:?} offset={offset}: Frame/memory/commit/pending/ack"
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
