use super::*;

pub(super) struct Fixture {
    pub memory: Reservation,
    pub thread: ExecutionThread,
    arena: Arena,
}

impl Fixture {
    pub fn require_lse() {
        support::require_lse("RMW device suite");
    }

    pub fn target() -> Target {
        support::lse_target()
    }

    pub fn new() -> Self {
        Self {
            memory: support::rw_reservation(support::page_size() * 3),
            thread: ExecutionThread::new().unwrap(),
            arena: Arena::new(4 << 20).unwrap(),
        }
    }

    pub fn artifact(words: &[u32]) -> Artifact {
        support::compile_a64_words(PC, words, Self::target())
    }

    pub fn publish(&mut self, artifact: Artifact) -> Arc<Executable> {
        support::publish_captured(&mut self.arena, &artifact)
    }

    pub fn reference_code(&self, case: Case) -> *const u8 {
        // SAFETY: The third page of `self.memory` is reserved exclusively for the native oracle.
        unsafe {
            Native::prepare(
                self.memory.base() + self.memory.page_size() as u64 * 2,
                self.memory.page_size(),
                case,
            )
        }
    }

    pub fn bytes(&self, reference: bool) -> &[u8] {
        let offset = if reference {
            self.memory.page_size()
        } else {
            0
        };
        support::reservation_page(&self.memory, offset)
    }

    pub fn reset(&self, value: u64) {
        for offset in [0, self.memory.page_size()] {
            support::reset_reservation_page(&self.memory, offset, OFFSET, value);
        }
    }

    pub fn reference(&self, case: Case, state: &Frame, code: *const u8) -> native::Observation {
        let mut observed = native::Observation {
            result: Case::read(state, case.destination),
            source: Case::read(state, case.source),
            address: self.memory.base() + self.memory.page_size() as u64 + OFFSET,
            flags: state.flags & Frame::NZCV_MASK,
        };
        // SAFETY: `code` was prepared on the third page and `observed.address` points to page 2.
        unsafe { Native::enter(&mut observed, code) };
        observed
    }

    pub fn run(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: `self.memory` stays mapped and writable for the duration of this run.
        unsafe { self.thread.run(code, state, self.memory.base()) }.unwrap()
    }

    pub fn completed(&self, mut state: Frame, end: u64) -> Frame {
        state.pc = end;
        state.window_base = self.memory.base();
        state.exit = ExitKind::Fallthrough.encode(0);
        state
    }

    pub fn pressure(case: Case) -> Vec<u32> {
        support::pressure_words(case.word())
    }

    pub fn lanes(artifact: &Artifact) {
        support::assert_has_vector_lane_spill(artifact.layouts());
    }
}
