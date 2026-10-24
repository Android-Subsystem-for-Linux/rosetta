//! x64 CALL/RET 的真实 guest 栈、完整现场和提交边界。
mod canonical;
mod cases;
mod notification;
mod pages;
mod recovery;
mod values;

use super::x64_fixture::Fixture;
use super::*;
use cases::CallCase;

const PC: u64 = 0x1003;
const STACK: u64 = 0x8000;
const MARKER: u64 = 0xfeed_dead_cafe_beef;

impl Fixture {
    fn prepare(&mut self, case: &CallCase) -> Frame {
        self.write(STACK - 8, MARKER);
        let mut state = self.state(case.pc, STACK);
        for &(register, value) in &case.registers {
            state.gpr[register] = value;
        }
        for &(slot, value) in &case.tls {
            state.tls[slot] = value;
        }
        if let Some((offset, value)) = case.memory {
            self.write(offset, value);
        }
        state
    }

    fn called(before: &Frame, target: u64) -> Frame {
        let mut state = before.clone();
        state.gpr[4] = before.gpr[4].wrapping_sub(8);
        state.pc = target;
        state
    }

    fn returned(before: &Frame, target: u64, pop_bytes: u16) -> Frame {
        let mut state = before.clone();
        state.gpr[4] = before.gpr[4].wrapping_add(8 + u64::from(pop_bytes));
        state.pc = target;
        state
    }

    fn boundary(mut state: Frame, kind: ExitKind, length: u8) -> Frame {
        state.exit = kind.encode(length);
        state
    }

    fn recovered(actual: &Frame, expected: &Frame, kind: ExitKind, length: u8) {
        let mut expected = expected.clone();
        // EXIT is a private cold-exit descriptor, not a guest register. A signal can
        // arrive on either side of its store while the architectural state is equal.
        assert!(actual.exit == expected.exit || actual.exit == kind.encode(length));
        expected.exit = actual.exit;
        assert_eq!(actual, &expected);
    }
}
