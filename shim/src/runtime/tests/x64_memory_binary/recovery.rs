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

/// 读改写之后紧跟覆盖全部标志的 `ADD RBX,RCX`：标志已死，读改写不建记录。每个可达
/// 字仍只在唯一一次内存提交之前或之后，跨页写入在提交前不改两页任何字节。
#[test]
fn an_elided_memory_destination_commits_once_and_keeps_the_record() {
    let mut count = 0;
    for op in [Alu::Add, Alu::Sub, Alu::And, Alu::Or, Alu::Xor] {
        for (bits, form, slot) in [
            (8, Form::MemoryLeft, SLOT + 1),
            (16, Form::MemoryLeft, 0x6fff),
            (
                32,
                Form::Immediate {
                    value: 0x80,
                    short: true,
                },
                0x6ffe,
            ),
            (64, Form::MemoryLeft, 0x6ffd),
            (
                64,
                Form::Immediate {
                    value: 0x8000_0001,
                    short: false,
                },
                SLOT + 8,
            ),
        ] {
            let case = Case {
                op,
                bits,
                form,
                lane: Lane::low(2),
                lse: true,
            };
            let mut bytes = case.bytes();
            let length = bytes.len();
            bytes.extend_from_slice(&[0x48, 0x01, 0xcb]);
            let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(true));
            let mut fixture = Fixture::new(CAPACITY);
            let old = 0x8000_0000_dead_beef;
            for offset in (0..artifact.code().len()).step_by(4) {
                if offset != 0 && offset % 64 == 0 {
                    drop(fixture);
                    fixture = Fixture::new(CAPACITY);
                }
                fixture.write(slot, old);
                let before = case.input(&fixture, slot, 0x1234_5678_9abc_def0);
                let (after, result) = case.expected(&before, old, length);
                let memory = fixture.bytes();
                let mut after_memory = memory.clone();
                let width = usize::from(bits / 8);
                after_memory[slot as usize..][..width]
                    .copy_from_slice(&result.to_le_bytes()[..width]);
                let code = fixture.publish(artifact.with_trap(offset));
                let mut state = before.clone();
                let name = format!("{op:?}-{bits}-{form:?} offset={offset}");
                match fixture.execute(&code, &mut state) {
                    Stop::Fault(fault) => {
                        assert_eq!(fault.signal(), libc::SIGTRAP, "{name}");
                        count += 1;
                        // 被打断时还在读改写之内（PC 未前进），已到 ADD RBX,RCX，或已执行完。
                        let committed = state.pc != PC;
                        let expected_memory = if committed { &after_memory } else { &memory };
                        assert_eq!(&fixture.bytes(), expected_memory, "{name}");
                        if committed {
                            let mut gpr = before.gpr;
                            if state.pc == after.pc + 3 {
                                gpr[3] += before.gpr[1];
                            } else {
                                assert_eq!(state.pc, after.pc, "{name}");
                            }
                            assert_eq!(state.gpr, gpr, "{name}");
                        } else {
                            // 延迟记录原样保留：物化出与入场相同的 RFLAGS。
                            let mut actual = state.clone();
                            let mut expected = before.clone();
                            actual.materialize_flags().unwrap();
                            expected.materialize_flags().unwrap();
                            expected.exit = actual.exit;
                            assert_eq!(actual, expected, "{name}");
                        }
                    }
                    Stop::Boundary(ExitKind::Fallthrough) => {
                        assert_eq!(&fixture.bytes(), &after_memory, "{name}");
                        assert_eq!(state.gpr[3], slot + before.gpr[1], "{name}");
                    }
                    other => panic!("{name}: {other:?}"),
                }
            }
        }
    }
    assert!(count > 0);
    eprintln!("elided memory ALU BRK points={count}");
}
