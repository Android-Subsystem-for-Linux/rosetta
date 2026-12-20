//! near JMP 的完整目标、真实读取与精确控制转移；不写 guest 栈。
mod cases;
mod faults;

use super::x64_fixture::{
    Fixture,
    boundary::TrapConfig,
    guard::{FaultCase, FaultPage},
};
use super::*;
use cases::Case;

const PC: u64 = 0x2003;
const STACK: u64 = 0x8000;
const DESTINATION: u64 = 0x4567;

impl Case {
    fn check(&self, before: &Frame, actual: &Frame) -> bool {
        let committed = actual.pc == self.target;
        let mut expected = if committed {
            self.jumped(before)
        } else if self.after_add && actual.pc == self.jump_pc() {
            self.before_jump(before)
        } else {
            before.clone()
        };
        assert!(actual.exit == 0 || actual.exit == ExitKind::Jump.encode(self.jump.len() as u8));
        expected.exit = actual.exit;
        assert_eq!(actual, &expected, "{}", self.name);
        committed
    }

    fn reachable(&self, fixture: &mut Fixture) {
        let artifact = Fixture::artifact(PC, &self.bytes(), target());
        let captured = fixture.for_each_trap_word(
            &artifact,
            TrapConfig::new(self.name).with_exit(ExitKind::Jump),
            |fixture| {
                let before = self.prepare(fixture);
                let memory = fixture.bytes();
                (before.clone(), (before, memory))
            },
            |fixture, offset, actual, (before, memory)| {
                self.check(&before, &actual);
                assert_eq!(fixture.bytes(), memory, "{} offset={offset}", self.name);
            },
            |fixture, offset, actual, (before, memory)| {
                assert_eq!(actual, self.jumped(&before));
                assert_eq!(fixture.bytes(), memory, "{} offset={offset}", self.name);
            },
        );
        eprintln!(
            "{} JMP BRK captured={captured} unreachable={}",
            self.name,
            artifact.code().len() / 4 - captured
        );
    }
}

#[test]
fn counter_branches_use_the_address_size_width() {
    let mut fixture = Fixture::new(65536);
    for (bytes, wide) in [(&[0xe3, 0x05][..], true), (&[0x67, 0xe3, 0x05][..], false)] {
        let code = fixture.code(PC, bytes);
        for count in [0, 1, 0x1_0000_0000, 0x1_0000_0001] {
            let mut before = fixture.state(PC, STACK);
            before.gpr[1] = count;
            let mut expected = before.clone();
            let taken = if wide { count == 0 } else { count as u32 == 0 };
            let (offset, exit) = if taken {
                (5, ExitKind::Jump)
            } else {
                (0, ExitKind::Fallthrough)
            };
            expected.pc = PC + bytes.len() as u64 + offset;
            expected.exit = exit.encode(if taken { bytes.len() as u8 } else { 0 });
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(exit),
                "wide={wide} count={count:#x}"
            );
            assert_eq!(actual, expected, "wide={wide} count={count:#x}");
        }
    }
}

#[test]
fn register_and_memory_targets_preserve_the_stack_flags_and_all_other_state() {
    let mut fixture = Fixture::new(128 * 1024);
    for case in Case::all() {
        let code = fixture.code(PC, &case.bytes());
        for deferred in [false, true] {
            let mut actual = case.prepare(&mut fixture);
            if deferred {
                actual.deferred = [
                    u64::from(u32::MAX),
                    1,
                    0,
                    crate::ir::Binary::Add.flag_tag(crate::ir::Width::Word),
                ];
            }
            let mut expected = case.jumped(&actual);
            expected.deferred = [0; 4];
            if deferred && !case.after_add {
                expected.flags = 0x257;
            }
            let memory = fixture.bytes();
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Jump)
            );
            assert_eq!(actual, expected, "{} deferred={deferred}", case.name);
            assert_eq!(fixture.bytes(), memory, "{}", case.name);
        }
    }
}

#[test]
fn register_jump_does_not_access_an_unmapped_stack() {
    let mut fixture = Fixture::new(128 * 1024);
    let code = fixture.code(PC, &[0xff, 0xe0]);
    let mut actual = fixture.state(PC, u64::MAX);
    actual.gpr[0] = DESTINATION;
    let mut expected = actual.clone();
    expected.pc = DESTINATION;
    expected.exit = ExitKind::Jump.encode(2);
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(actual, expected);
}

#[test]
fn every_reachable_jump_word_preserves_prefix_effects_and_the_commit_side() {
    let mut fixture = Fixture::new(128 * 1024);
    for case in Case::all() {
        case.reachable(&mut fixture);
    }
}
