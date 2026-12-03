//! 移位恢复按原始数据和计数重建；内存读取的提交点另外核对。
use super::*;

pub(super) struct Snapshot {
    pub trace: Vec<Frame>,
    pub after: Frame,
    pub memory: Vec<u8>,
}

impl Case {
    pub(super) fn program(self) -> Vec<u8> {
        let mut bytes = encoding(Some(0x66), 0x6f, self.destination, 5, false, false);
        bytes.extend([0x83, 0xc0, 1]);
        bytes.extend(self.bytes());
        bytes
    }

    pub(super) fn probes() -> Vec<Self> {
        let mut cases = Vec::new();
        for kind in Kind::all() {
            cases.push(Self {
                kind,
                destination: 2,
                count: Count::Immediate(if kind.bytes { 3 } else { 1 }),
            });
            if !kind.bytes {
                cases.push(Self {
                    kind,
                    destination: 2,
                    count: Count::Register(2),
                });
                cases.push(Self {
                    kind,
                    destination: 2,
                    count: Count::Memory,
                });
            }
        }
        cases
    }

    pub(super) fn snapshot(self, fixture: &mut Fixture, count: u64) -> Snapshot {
        let mut ready = self.input(fixture, count, 0x8000_0000_dead_beef);
        ready.gpr[0] = 3;
        if matches!(self.count, Count::Register(source) if source == self.destination) {
            ready.q[5] = ready.q[self.destination as usize];
            ready.q[self.destination as usize] = vector(13, 0x19);
        }
        let mut trace = vec![ready.clone()];
        ready.q[self.destination as usize] = ready.q[5];
        ready.pc += encoding(Some(0x66), 0x6f, self.destination, 5, false, false).len() as u64;
        trace.push(ready.clone());
        ready.gpr[0] = 4;
        ready.flags &= !0x8d5;
        ready.pc += 3;
        trace.push(ready.clone());
        Snapshot {
            trace,
            after: self.result(&ready, count),
            memory: fixture.bytes(),
        }
    }

    pub(super) fn read_commit(self, artifact: &Artifact) -> Option<usize> {
        if !matches!(self.count, Count::Memory) {
            return None;
        }
        let points: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (u32::from_le_bytes(*b) == 0x3dc0_0210).then_some(i * 4 + 4))
            .collect();
        assert_eq!(points.len(), 1);
        Some(points[0])
    }

    pub(super) fn reachable(self, artifact: &Artifact, count: u64) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let mut reached = Vec::new();
        let read = self.read_commit(artifact);
        for offset in (0..artifact.code().len()).step_by(4) {
            if fixture.arena.remaining() < artifact.code().len().next_multiple_of(16) {
                fixture.arena = Arena::new(4 << 20).unwrap();
            }
            let snapshot = self.snapshot(&mut fixture, count);
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = fixture.publish(trapped);
            let mut actual = snapshot.trace[0].clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    let committed = snapshot.check(&fixture, &actual);
                    if let Some(read) = read {
                        assert_eq!(committed, offset >= read, "{self:?} offset={offset}");
                    }
                    reached.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(actual, snapshot.after);
                    assert_eq!(fixture.bytes(), snapshot.memory);
                }
                other => panic!("{self:?} offset={offset}: {other:?}"),
            }
        }
        assert!(!reached.is_empty());
        reached
    }
}

impl Snapshot {
    pub(super) fn check(&self, fixture: &Fixture, actual: &Frame) -> bool {
        let committed = actual.pc == self.after.pc;
        assert!(
            self.trace
                .iter()
                .chain([&self.after])
                .any(|frame| frame == actual),
            "off-trace shift state {actual:#x?}"
        );
        assert_eq!(fixture.bytes(), self.memory);
        committed
    }
}

#[test]
fn every_reachable_shift_word_keeps_original_or_complete_architecture() {
    let mut captured = 0;
    for case in Case::probes() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        for count in [3, u64::MAX] {
            captured += case.reachable(&artifact, count).len();
        }
    }
    eprintln!("SSE shifts BRK captured={captured}");
}
