use super::*;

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
        let commit = self.commit_offset(artifact);
        let label = format!("{self:?}");
        fixture.for_each_trap_word(
            artifact,
            TrapConfig::new(&label).capture_trapped(),
            |fixture| {
                let snapshot = self.snapshot(fixture);
                (snapshot.trace[0].clone(), snapshot)
            },
            |fixture, offset, actual, snapshot| {
                snapshot.check(fixture, &actual);
                assert_eq!(
                    actual.pc == snapshot.after.pc,
                    offset >= commit,
                    "{self:?} offset={offset}"
                );
                reached.push(offset);
            },
            |_, _, actual, snapshot| assert_eq!(actual, snapshot.after),
        );
        reached
    }

    pub(super) fn commit_offset(self, artifact: &Artifact) -> usize {
        let exit = artifact
            .state_points()
            .iter()
            .find(|point| matches!(point.pc, crate::recovery::Pc::TargetConstant(_)))
            .expect("fallthrough exit")
            .start as usize;
        if self.memory() {
            let memory_points: Vec<_> = artifact
                .state_points()
                .iter()
                .filter(|point| point.memory)
                .collect();
            assert_eq!(memory_points.len(), 1, "{self:?}");
            assert_eq!(memory_points[0].end - memory_points[0].start, 4, "{self:?}");
            assert!((memory_points[0].end as usize) < exit, "{self:?}");
        }
        exit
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
    for group in Group::ALL {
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
                if matches!(protection, FaultPage::ReadOnly) {
                    let page = fixture.memory.page_size();
                    let guard =
                        Guard::new(&mut fixture.memory, SLOT as usize & !(page - 1), protection);
                    let mut snapshot = case.snapshot(&mut fixture);
                    guard.arm(&mut fixture.memory);
                    let mut actual = snapshot.trace[0].clone();
                    let stop = fixture.execute(&code, &mut actual);
                    guard.restore(&mut fixture.memory, &mut snapshot.memory);
                    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                    assert_eq!(actual, snapshot.after);
                    continue;
                }
                let mut ready = None;
                let (_, _, mut actual, _) = fixture.run_guarded_fault(
                    &code,
                    FaultCase::load(SLOT as usize, 1, protection, "shuffle"),
                    |fixture| {
                        let snapshot = case.snapshot(fixture);
                        ready = snapshot.trace.last().cloned();
                        (snapshot.trace[0].clone(), snapshot.memory)
                    },
                );
                assert_eq!(actual, ready.unwrap());
                let fresh = vector(9, 0x87);
                fixture.write_bytes(SLOT as usize, &fresh);
                let expected = case.apply(&actual, fresh);
                let resume = fixture.publish(Fixture::artifact(actual.pc, &case.bytes(), target()));
                assert_eq!(
                    fixture.execute(&resume, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected);
            }
        }
    }
}
