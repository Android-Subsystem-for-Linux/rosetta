//! 多指令寄存器乘积只在最后一次向量写入提交，前序现场不能回到入口快照。
use super::*;

#[derive(Clone, Copy)]
pub(super) struct RegisterCase {
    pub operation: OperationCase,
    pub source: u8,
}

pub(super) struct Snapshot {
    pub trace: Vec<Frame>,
    pub after: Frame,
    pub memory: Vec<u8>,
}

impl RegisterCase {
    pub fn all() -> impl Iterator<Item = Self> {
        OperationCase::products().into_iter().flat_map(|operation| {
            [
                Self {
                    operation,
                    source: 2,
                },
                Self {
                    operation,
                    source: 3,
                },
            ]
        })
    }

    pub fn name(self) -> String {
        format!("mul-{:x}-xmm{}", self.operation.opcode, self.source)
    }

    pub fn program(self) -> Vec<u8> {
        let mut bytes = vec![0x66, 0x0f, 0x6f, 0xd5, 0x83, 0xc0, 1];
        bytes.extend(encoding(
            self.operation.prefix,
            self.operation.opcode,
            2,
            self.source,
            false,
            false,
        ));
        bytes
    }

    pub fn snapshot(self, fixture: &Fixture) -> Snapshot {
        let Kind::Multiply(product) = self.operation.kind else {
            unreachable!()
        };
        let mut ready = state(fixture);
        ready.gpr[0] = 3;
        ready.fpsr = 0x0800_0081;
        ready.q[2] = product.input(0);
        ready.q[3] = product.input(6);
        ready.q[5] = product.input(3);
        let mut trace = vec![ready.clone()];
        ready.q[2] = ready.q[5];
        ready.pc += 4;
        trace.push(ready.clone());
        ready.gpr[0] = 4;
        ready.flags &= !0x8d5;
        ready.pc += 3;
        trace.push(ready.clone());
        let mut after = finish(&ready, self.program().len() - 7);
        after.q[2] = product.apply(ready.q[2], ready.q[self.source as usize]);
        Snapshot {
            trace,
            after,
            memory: fixture.bytes(),
        }
    }

    pub fn commit(artifact: &Artifact) -> usize {
        // 此片段的乘积写回紧邻出口；前缀ADD的常数只写x20/x22，不写x16。
        artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|word| u32::from_le_bytes(*word) & 0xffe0_001f == 0xd280_0010)
            .unwrap()
            * 4
    }

    pub fn reachable(self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let snapshot = self.snapshot(&fixture);
        let commit = Self::commit(artifact);
        let mut reached = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = fixture.publish(trapped);
            let mut actual = snapshot.trace[0].clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    snapshot.check(&fixture, &actual);
                    assert_eq!(
                        actual.pc == snapshot.after.pc,
                        offset >= commit,
                        "{} offset={offset}",
                        self.name()
                    );
                    reached.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(actual, snapshot.after);
                    assert_eq!(fixture.bytes(), snapshot.memory);
                }
                other => panic!("{} offset={offset}: {other:?}", self.name()),
            }
        }
        assert!(!reached.is_empty());
        reached
    }
}

impl Snapshot {
    pub fn check(&self, fixture: &Fixture, actual: &Frame) {
        assert!(
            self.trace
                .iter()
                .chain([&self.after])
                .any(|state| state == actual),
            "off-trace multiply {actual:#x?}"
        );
        assert_eq!(fixture.bytes(), self.memory);
    }
}

#[test]
fn every_product_word_recovers_the_live_source_or_the_complete_result() {
    let mut captured = 0;
    for case in RegisterCase::all() {
        let artifact = Fixture::artifact(PC, &case.program(), target());
        captured += case.reachable(&artifact).len();
    }
    eprintln!("SIMD register multiply BRK captured={captured}");
}
