use super::*;

pub(super) struct Probe {
    pub name: String,
    pub case: Case,
    pub slot: u64,
}

pub(super) struct Snapshot {
    pub before: Frame,
    pub after: Frame,
    pub memory: Vec<u8>,
    pub after_memory: Vec<u8>,
}

impl Probe {
    pub fn all() -> Vec<Self> {
        let mut probes = Vec::new();
        for op in OPERATIONS {
            for form in [Form::MemoryLeft, Form::MemoryRight] {
                for bits in [8, 64] {
                    let case = Case {
                        op,
                        bits,
                        form,
                        lane: Lane::low(2),
                        lse: false,
                    };
                    probes.push(Self {
                        name: format!("{op:?}-{form:?}-{bits}"),
                        case,
                        slot: if bits == 64 { 0x6ffd } else { SLOT + 1 },
                    });
                }
            }
        }
        probes.push(Self {
            name: "high-byte-load".into(),
            case: Case {
                op: Alu::Add,
                bits: 8,
                form: Form::MemoryRight,
                lane: Lane::high(0),
                lse: false,
            },
            slot: SLOT,
        });
        probes.push(Self {
            name: "lse-cross-page-immediate".into(),
            case: Case {
                op: Alu::Sub,
                bits: 32,
                form: Form::Immediate {
                    value: 0x80,
                    short: true,
                },
                lane: Lane::low(2),
                lse: true,
            },
            slot: 0x6fff,
        });
        probes
    }

    pub fn snapshot(&self, fixture: &mut Fixture) -> Snapshot {
        let old = 0x8000_0000_dead_beef;
        fixture.write(self.slot, old);
        let before = self.case.input(fixture, self.slot, 0x1234_5678_9abc_def0);
        let (after, result) = self.case.expected(&before, old, self.case.bytes().len());
        let memory = fixture.bytes();
        let mut after_memory = memory.clone();
        let width = usize::from(self.case.bits / 8);
        after_memory[self.slot as usize..self.slot as usize + width]
            .copy_from_slice(&result.to_le_bytes()[..width]);
        Snapshot {
            before,
            after,
            memory,
            after_memory,
        }
    }

    pub fn reachable(&self, artifact: &Artifact) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let mut offsets = Vec::new();
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            let snapshot = self.snapshot(&mut fixture);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = snapshot.before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        self.name
                    );
                    snapshot.check(&fixture, &state, &format!("{} offset={offset}", self.name));
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("{} offset={offset}: {other:?}", self.name),
            }
        }
        assert!(!offsets.is_empty());
        offsets
    }
}

impl Snapshot {
    pub fn check(&self, fixture: &Fixture, state: &Frame, details: &str) -> bool {
        let committed = state.pc == self.after.pc;
        let mut expected = if committed { &self.after } else { &self.before }.clone();
        assert!(state.exit == expected.exit || state.exit == ExitKind::Fallthrough.encode(0));
        expected.exit = state.exit;
        // 延迟记录与物化后的 RFLAGS 是同一架构状态；比较物化后的结果。
        let mut actual = state.clone();
        actual.materialize_flags().unwrap();
        expected.materialize_flags().unwrap();
        assert_eq!(actual, expected, "{details}");
        assert_eq!(
            &fixture.bytes(),
            if committed {
                &self.after_memory
            } else {
                &self.memory
            },
            "{details}"
        );
        committed
    }
}

#[test]
fn every_reachable_word_is_before_or_after_one_memory_alu_commit() {
    let mut count = 0;
    for probe in Probe::all() {
        let artifact =
            Fixture::artifact(PC, &probe.case.bytes(), Fixture::x64_target(probe.case.lse));
        count += probe.reachable(&artifact).len();
    }
    eprintln!("memory ALU reachable BRK points={count}");
}
