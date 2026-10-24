//! x64 CALL/RET 的真实 guest 栈、完整现场和提交边界。
mod canonical;
mod cases;
mod notification;
mod pages;
mod recovery;
mod values;

use super::*;
use crate::runtime::memory::Reservation;
use cases::CallCase;

const PC: u64 = 0x1003;
const STACK: u64 = 0x8000;
const MARKER: u64 = 0xfeed_dead_cafe_beef;

struct Fixture {
    memory: Reservation,
    arena: Arena,
    thread: ExecutionThread,
}

impl Fixture {
    fn new() -> Self {
        let mut memory = Reservation::new(65536).unwrap();
        memory
            .protect(0, memory.capacity(), libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        Self {
            memory,
            arena: Arena::new(4 << 20).unwrap(),
            thread: ExecutionThread::new().unwrap(),
        }
    }

    fn artifact(pc: u64, bytes: &[u8], target: crate::target::Target) -> Artifact {
        let artifact = Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target)
            .unwrap_or_else(|error| panic!("pc={pc:#x} bytes={bytes:02x?}: {error}"));
        capture(&artifact);
        artifact
    }

    fn publish(&mut self, artifact: Artifact) -> Executable {
        self.arena.publish(Arc::new(artifact)).unwrap()
    }

    fn code(&mut self, pc: u64, bytes: &[u8]) -> Executable {
        self.publish(Self::artifact(pc, bytes, target()))
    }

    fn x64_target(lse: bool) -> crate::target::Target {
        let features = crate::target::A64Features::new(false, lse);
        crate::target::Target::new(features, features)
            .unwrap()
            .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
    }

    fn state(&self, pc: u64) -> Frame {
        let mut state = frame(Isa::X64);
        state.pc = pc;
        state.gpr[4] = STACK;
        state.flags = 0xed7;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0001;
        state.window_base = self.memory.base();
        state
    }

    fn write(&mut self, offset: u64, value: u64) {
        assert!(offset <= self.memory.capacity() as u64 - 8);
        // SAFETY: The fixture owns this writable window; guest execution is stopped.
        unsafe { ((self.memory.base() + offset) as *mut u64).write_unaligned(value) };
    }

    fn read(&self, offset: u64) -> u64 {
        assert!(offset <= self.memory.capacity() as u64 - 8);
        // SAFETY: The fixture owns this readable window; guest execution is stopped.
        unsafe { ((self.memory.base() + offset) as *const u64).read_unaligned() }
    }

    fn bytes(&self) -> Vec<u8> {
        // SAFETY: All callers restore page permissions before observing the owned window.
        unsafe {
            std::slice::from_raw_parts(self.memory.base() as *const u8, self.memory.capacity())
                .to_vec()
        }
    }

    fn execute(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: The fixture owns the full aligned address window; snippets terminate.
        unsafe { self.thread.run(code, state, self.memory.base()) }.unwrap()
    }

    fn prepare(&mut self, case: &CallCase) -> Frame {
        self.write(STACK - 8, MARKER);
        let mut state = self.state(case.pc);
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
