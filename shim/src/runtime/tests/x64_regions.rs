//! 变长、重叠入口的真实执行与独立架构轨迹。
mod notification;
mod values;

use super::x64_fixture::Fixture;
use super::*;
use crate::frontend::{Block, Scan};

const PC: u64 = 0x1000;
const OVERLAP: &[u8] = &[
    0x74, 2, 0xb8, 1, 0xff, 0xc0, 0x90, 0xb9, 7, 0, 0, 0, 0xeb, 0x40,
];
const TAIL: &[u8] = &[0x74, 2, 0x48, 0xb8, 0x90, 0x06, 0, 0, 0, 0, 0, 0];

fn artifact(entry: u64, bytes: &[u8]) -> Artifact {
    let Scan::Complete(block) = Block::scan(
        entry,
        Source::new(Isa::X64, PC, bytes).unwrap(),
        target().guest_a64(),
    )
    .unwrap() else {
        panic!("complete x64 region");
    };
    let artifact = Compiler::compile_block(block, target()).unwrap();
    capture(&artifact);
    artifact
}

#[derive(Clone, Copy, Debug)]
struct Case {
    taken: bool,
    tail: bool,
}

impl Case {
    fn all() -> [Self; 4] {
        [
            Self {
                taken: false,
                tail: false,
            },
            Self {
                taken: true,
                tail: false,
            },
            Self {
                taken: false,
                tail: true,
            },
            Self {
                taken: true,
                tail: true,
            },
        ]
    }

    fn bytes(self) -> &'static [u8] {
        if self.tail { TAIL } else { OVERLAP }
    }

    fn kind(self) -> ExitKind {
        if self.tail {
            ExitKind::Fallthrough
        } else {
            ExitKind::Jump
        }
    }

    fn trace(self, fixture: &Fixture) -> Vec<Frame> {
        let mut state = fixture.state(PC, 0x8000);
        state.gpr[0] = 3;
        state.flags = 0x203 | if self.taken { 0x40 } else { 0 };
        let mut trace = vec![state.clone()];
        state.pc = PC + if self.taken { 4 } else { 2 };
        trace.push(state.clone());
        if self.tail {
            if self.taken {
                state.pc = PC + 5; // NOP; the next byte is invalid, so it stays cold.
            } else {
                state.gpr[0] = 0x690;
                state.pc = PC + 12;
            }
        } else {
            if self.taken {
                state.gpr[0] = 4;
                state.flags = 0x203; // INC 3: preserves CF, clears the other status bits.
                state.pc = PC + 6;
                trace.push(state.clone());
            } else {
                state.gpr[0] = 0x90c0_ff01;
            }
            state.pc = PC + 7;
            trace.push(state.clone());
            state.gpr[1] = 7;
            state.pc = PC + 12;
            trace.push(state.clone());
            state.pc = PC + 14 + 0x40;
            state.exit = ExitKind::Jump.encode(2);
        }
        trace.push(state);
        trace
    }

    fn check(self, trace: &[Frame], state: &Frame) {
        let end = trace.last().unwrap();
        assert!(
            state.exit == 0 || state.exit == end.exit,
            "{self:?}: exit={:#x}",
            state.exit
        );
        let mut actual = state.clone();
        actual.exit = 0;
        assert!(
            trace.iter().any(|candidate| {
                let mut expected = candidate.clone();
                expected.exit = 0;
                expected == actual
            }),
            "{self:?}: off-trace state {actual:#x?}"
        );
    }

    fn reachable(self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(65536);
        let trace = self.trace(&fixture);
        let memory = fixture.bytes();
        let mut reached = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            if fixture.arena.remaining() < artifact.code().len().next_multiple_of(16) {
                fixture.arena = Arena::new(4 << 20).unwrap();
            }
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = fixture.publish(trapped);
            let mut state = trace[0].clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{self:?} offset={offset}");
                    self.check(&trace, &state);
                    reached.push(offset);
                }
                Stop::Boundary(kind) => {
                    assert_eq!(kind, self.kind());
                    assert_eq!(&state, trace.last().unwrap());
                }
                other => panic!("{self:?} offset={offset}: {other:?}"),
            }
            assert_eq!(fixture.bytes(), memory);
        }
        assert!(!reached.is_empty());
        reached
    }
}

#[test]
fn each_reachable_native_word_restores_an_independent_architectural_boundary() {
    let mut reached = 0;
    for case in Case::all() {
        reached += case.reachable(&artifact(PC, case.bytes())).len();
    }
    eprintln!("x64 overlapping regions: BRK captured={reached}");
}
