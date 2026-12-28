//! 普通 x64 栈指令：真实内存副作用、双重寄存器提交及完整现场。
mod cases;
mod faults;
mod flags;
mod model;
mod values;

use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    guard::{FaultCase, FaultPage, Guard, write_positions_at},
};
use super::*;
use model::{Case, Effect, Source as Input};

const PC: u64 = 0x1003;
const STACK: u64 = 0x1_0000;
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

#[test]
fn every_reachable_stack_word_recovers_one_complete_instruction_boundary() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    let mut unreached = 0;
    for case in [
        Case::push_register(8, 4),
        Case::push_memory(8),
        Case::pop_register(8, 5),
        Case::pop_memory(8),
        Case::leave(8),
        Case::push_memory(2),
        Case::pop_memory(2),
        Case::leave(2),
    ] {
        let artifact = Fixture::artifact(PC, &case.bytes, Fixture::x64_target(false));
        let hit = fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::exact(&case.name),
            |fixture| {
                let (before, memory) = prepare(fixture, &case, DATA);
                let (after, after_memory) = case.expected(&before, &memory);
                BoundarySnapshot::memory(before, after, memory, after_memory)
            },
        );
        captured += hit;
        unreached += artifact.code().len() / 4 - hit;
    }
    eprintln!("x64 stack BRK captured={captured}; unreachable_not_passed={unreached}");
}
