use super::*;

impl Case {
    pub(super) fn check(&self, before: &Frame, actual: &Frame) -> bool {
        let committed = actual.pc == self.target;
        let mut expected = if committed {
            self.jumped(before)
        } else if self.after_add && actual.pc == self.jump_pc() {
            self.before_jump(before)
        } else {
            before.clone()
        };
        // EXIT 是内部描述；架构 PC 与 GPR 决定是否已经完成跳转。
        assert!(actual.exit == 0 || actual.exit == ExitKind::Jump.encode(self.jump.len() as u8));
        expected.exit = actual.exit;
        assert_eq!(actual, &expected, "{}", self.name);
        committed
    }

    pub(super) fn reachable(&self) -> Vec<usize> {
        let artifact = Fixture::artifact(PC, &self.bytes(), target());
        let mut fixture = Fixture::new(128 * 1024);
        let mut offsets = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let before = self.prepare(&mut fixture);
            let memory = fixture.bytes();
            let code = fixture.publish(artifact.with_trap(offset));
            let mut actual = before.clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} offset={offset}",
                        self.name
                    );
                    self.check(&before, &actual);
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Jump) => assert_eq!(actual, self.jumped(&before)),
                other => panic!("{} offset={offset}: {other:?}", self.name),
            }
            assert_eq!(fixture.bytes(), memory, "{} offset={offset}", self.name);
        }
        assert!(!offsets.is_empty());
        eprintln!(
            "{} JMP BRK captured={} unreachable={}",
            self.name,
            offsets.len(),
            artifact.code().len() / 4 - offsets.len()
        );
        offsets
    }
}

#[test]
fn every_reachable_jump_word_preserves_prefix_effects_and_the_commit_side() {
    for case in Case::all() {
        case.reachable();
    }
}
