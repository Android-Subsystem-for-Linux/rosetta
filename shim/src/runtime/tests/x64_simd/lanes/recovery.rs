use super::*;
use crate::runtime::tests::x64_fixture::guard::{FaultPage, Guard};

pub(super) struct Snapshot {
    pub trace: Vec<Frame>,
    pub after: Frame,
    pub memory: Vec<u8>,
}

impl Case {
    pub(super) fn program(self) -> Vec<u8> {
        let mut bytes = vec![0x66, 0x0f, 0x6f, 0xdf, 0x83, 0xc0, 1];
        bytes.extend(self.bytes());
        bytes
    }

    pub(super) fn snapshot(self, fixture: &mut Fixture) -> Snapshot {
        let input = vector(8, 0x37);
        fixture.write_bytes(SLOT as usize, &input);
        let mut ready = state(fixture);
        ready.gpr[0] = 3;
        let mut trace = vec![ready.clone()];
        ready.q[3] = ready.q[7];
        ready.pc += 4;
        trace.push(ready.clone());
        ready.gpr[0] = 4;
        ready.flags &= !0x8d5;
        ready.pc += 3;
        trace.push(ready.clone());
        Snapshot {
            after: self.apply(&ready, input),
            trace,
            memory: fixture.bytes(),
        }
    }

    pub(super) fn reachable(self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let mut reached = Vec::new();
        let read = self.read_commit(artifact);
        for offset in (0..artifact.code().len()).step_by(4) {
            if fixture.arena.remaining() < artifact.code().len().next_multiple_of(16) {
                fixture.arena = Arena::new(4 << 20).unwrap();
            }
            let snapshot = self.snapshot(&mut fixture);
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = fixture.publish(trapped);
            let mut actual = snapshot.trace[0].clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{self:?} offset={offset}");
                    snapshot.check(&fixture, &actual);
                    if let Some(read) = read {
                        assert_eq!(
                            actual.pc == snapshot.after.pc,
                            offset >= read,
                            "{self:?} offset={offset}"
                        );
                    }
                    reached.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual, snapshot.after),
                other => panic!("{self:?} offset={offset}: {other:?}"),
            }
        }
        assert!(!reached.is_empty());
        reached
    }

    pub(super) fn read_commit(self, artifact: &Artifact) -> Option<usize> {
        if !self.memory() {
            return None;
        }
        let offsets: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, word)| (u32::from_le_bytes(*word) == 0x3dc0_0210).then_some(i * 4 + 4))
            .collect();
        assert_eq!(offsets.len(), 1);
        Some(offsets[0])
    }
}

impl Snapshot {
    pub(super) fn check(&self, fixture: &Fixture, actual: &Frame) {
        assert!(
            self.trace
                .iter()
                .chain([&self.after])
                .any(|expected| expected == actual),
            "off-trace {actual:#x?}"
        );
        assert_eq!(fixture.bytes(), self.memory);
    }
}

#[test]
fn every_lane_operation_word_recovers_live_inputs_and_complete_results() {
    let mut count = 0;
    for case in Case::probes() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        count += case.reachable(&artifact).len();
    }
    eprintln!("SIMD lane recovery BRK points={count}");
}

#[test]
fn shuffle_reads_the_full_operand_and_keeps_prefix_on_real_memory_faults() {
    for group in [Group::Dwords, Group::LowWords, Group::HighWords] {
        for control in [0, 0xe4, 0x1b] {
            for protection in [
                FaultPage::NoAccess,
                FaultPage::EndOfFile,
                FaultPage::ReadOnly,
            ] {
                let case = Case::Shuffle {
                    group,
                    control,
                    destination: 3,
                    source: Input::Memory,
                };
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &case.program());
                let guard = Guard::new(&mut fixture.memory, SLOT as usize, protection);
                let mut snapshot = case.snapshot(&mut fixture);
                guard.arm(&mut fixture.memory);
                let mut actual = snapshot.trace[0].clone();
                let stop = fixture.execute(&code, &mut actual);
                guard.restore(&mut fixture.memory, &mut snapshot.memory);
                if matches!(protection, FaultPage::ReadOnly) {
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    assert_eq!(actual, snapshot.after);
                } else {
                    let Stop::Fault(fault) = stop else {
                        panic!("real shuffle read fault");
                    };
                    assert_eq!(
                        fault.signal(),
                        if matches!(protection, FaultPage::EndOfFile) {
                            libc::SIGBUS
                        } else {
                            libc::SIGSEGV
                        }
                    );
                    assert_eq!(fault.address(), SLOT);
                    assert_eq!(&actual, snapshot.trace.last().unwrap());
                    let fresh = vector(9, 0x87);
                    fixture.write_bytes(SLOT as usize, &fresh);
                    let expected = case.apply(&actual, fresh);
                    let resume =
                        fixture.publish(Fixture::artifact(actual.pc, &case.bytes(), target()));
                    assert_eq!(
                        fixture.execute(&resume, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
