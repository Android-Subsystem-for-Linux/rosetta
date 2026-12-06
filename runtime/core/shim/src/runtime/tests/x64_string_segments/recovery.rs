//! 每个可达原生词都只能恢复为本条字符串指令的完整提交前或提交后状态。
use super::*;

impl Case {
    pub(super) fn recovery_cases() -> Vec<Self> {
        let mut cases = Vec::new();
        for kind in [Kind::Move, Kind::Load, Kind::Compare] {
            for segment in [Tls::Fs, Tls::Gs] {
                for width in [2, 8] {
                    cases.push(Self {
                        kind,
                        segment,
                        width,
                        repeat: false,
                        address32: true,
                        backward: false,
                    });
                }
            }
        }
        cases
    }

    pub(super) fn name(self) -> String {
        format!("{:?}-{:?}-{}", self.kind, self.segment, self.width)
    }

    pub(super) fn check(
        self,
        fixture: &Fixture,
        before: &Frame,
        before_memory: &[u8],
        actual: &Frame,
    ) -> bool {
        let committed = actual.pc == PC + self.bytes().len() as u64;
        let mut memory = before_memory.to_vec();
        let expected = if committed {
            self.expected(before, 3, &mut memory)
        } else {
            before.clone()
        };
        assert_eq!(actual, &expected, "{self:?}");
        assert_eq!(fixture.bytes(), memory, "{self:?}");
        committed
    }

    pub(super) fn reachable(self) -> Vec<usize> {
        let artifact = Fixture::artifact(PC, &self.bytes(), target());
        let mut fixture = Fixture::new(128 * 1024);
        let mut offsets = Vec::new();
        for offset in (0..artifact.code().len()).step_by(4) {
            let (before, memory) = self.prepare(&mut fixture, 3);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut actual = before.clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "{self:?} offset={offset}");
                    self.check(&fixture, &before, &memory, &actual);
                    offsets.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert!(self.check(&fixture, &before, &memory, &actual));
                }
                other => panic!("{self:?} offset={offset}: {other:?}"),
            }
        }
        assert!(!offsets.is_empty(), "{self:?}");
        eprintln!(
            "{} BRK captured={} unreachable={}",
            self.name(),
            offsets.len(),
            artifact.code().len() / 4 - offsets.len()
        );
        offsets
    }
}

#[test]
fn every_segmented_word_preserves_the_original_offset_and_commit_side() {
    for case in Case::recovery_cases() {
        case.reachable();
    }
}
