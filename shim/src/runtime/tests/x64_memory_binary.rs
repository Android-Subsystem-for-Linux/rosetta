//! 普通内存ALU的完整架构状态、故障和恢复；期望来自独立整数模型。
mod addresses;
mod faults;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::Fixture;
use super::x64_integer::{Alu, Lane, OPERATIONS};
use super::*;

const PC: u64 = 0x8000;
const SLOT: u64 = 0x6000;
const CAPACITY: usize = 128 * 1024;

#[derive(Clone, Copy, Debug)]
enum Form {
    MemoryLeft,
    MemoryRight,
    Immediate { value: u32, short: bool },
}

#[derive(Clone, Copy, Debug)]
struct Case {
    op: Alu,
    bits: u8,
    form: Form,
    lane: Lane,
    lse: bool,
}

impl Case {
    fn bytes(self) -> Vec<u8> {
        match self.form {
            Form::MemoryLeft => self.op.memory_register(self.bits, self.lane, false),
            Form::MemoryRight => self.op.memory_register(self.bits, self.lane, true),
            Form::Immediate { value, short } => self.op.memory_immediate(self.bits, value, short),
        }
    }

    fn input(self, fixture: &Fixture, slot: u64, value: u64) -> Frame {
        let mut state = fixture.state(PC, 0x10000);
        state.gpr[3] = slot;
        self.lane.write(&mut state, self.bits, value);
        state.deferred = [
            0,
            1,
            u64::from(u32::MAX),
            crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
        ];
        state
    }

    fn writes_memory(self) -> bool {
        self.op.writes() && !matches!(self.form, Form::MemoryRight)
    }

    fn expected(self, before: &Frame, memory: u64, length: usize) -> (Frame, u64) {
        let register = self.lane.read(before, self.bits);
        let (left, right) = match self.form {
            Form::MemoryLeft => (memory, register),
            Form::MemoryRight => (register, memory),
            Form::Immediate { value, short } => (
                memory,
                if short && self.bits != 8 {
                    (value as i8 as i64) as u64
                } else if self.bits == 64 {
                    (value as i32 as i64) as u64
                } else {
                    u64::from(value)
                },
            ),
        };
        let (result, flags) = self.op.outcome(self.bits, left, right, before.flags);
        let mut after = before.clone();
        if self.op.writes() && matches!(self.form, Form::MemoryRight) {
            self.lane.write(&mut after, self.bits, result);
        }
        after.flags = flags;
        after.deferred = [0; 4];
        after.pc = PC + length as u64;
        after.exit = ExitKind::Fallthrough.encode(0);
        (after, if self.writes_memory() { result } else { memory })
    }
}
