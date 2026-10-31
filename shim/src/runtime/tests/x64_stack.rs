//! 普通 x64 栈指令：真实内存副作用、双重寄存器提交及完整现场。
mod cases;
mod faults;
mod flags;
mod model;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::{
    Fixture,
    guard::{FaultPage, Guard},
};
use super::*;
use model::{Case, Effect, Source as Input};

const PC: u64 = 0x1003;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x8877_6655_4433_2280;

fn prepare(fixture: &mut Fixture, case: &Case, value: u64) -> (Frame, Vec<u8>) {
    let before = case.input(fixture.state(PC, STACK));
    let mut memory = fixture.bytes();
    case.prepare(&before, &mut memory, value);
    fixture.write_bytes(0, &memory);
    (before, memory)
}

fn compile(fixture: &mut Fixture, case: &Case, lse: bool) -> Arc<Executable> {
    fixture.publish(Fixture::artifact(PC, &case.bytes, Fixture::x64_target(lse)))
}

fn recovered(actual: &Frame, expected: &Frame) {
    let mut expected = expected.clone();
    assert!(actual.exit == expected.exit || actual.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = actual.exit;
    assert_eq!(actual, &expected);
}

fn check_recovered(
    fixture: &Fixture,
    before: &Frame,
    after: &Frame,
    after_memory: &[u8],
    state: &Frame,
    memory: &mut [u8],
) -> bool {
    let committed = state.pc == after.pc;
    if committed {
        memory.copy_from_slice(after_memory);
    }
    recovered(state, if committed { after } else { before });
    assert_eq!(fixture.bytes(), memory);
    committed
}
