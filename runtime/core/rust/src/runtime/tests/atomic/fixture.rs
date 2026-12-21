use super::*;

pub(super) struct Fixture {
    pub window: Reservation,
    pub reference: Reservation,
    pub thread: ExecutionThread,
    arena: Arena,
}

impl Fixture {
    /// 含真实 guest 等待循环的测试由独立进程拥有，超时必须杀回并回收。
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated_with_args(
            &format!("runtime::tests::atomic::{name}"),
            &["--ignored"],
        )
    }

    pub fn require_lse() {
        support::require_lse("CAS device suite");
    }

    pub fn target() -> Target {
        support::lse_target()
    }

    pub fn new() -> Self {
        let page = support::page_size();
        Self {
            window: support::rw_reservation(page),
            reference: support::rw_reservation(page),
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

    pub fn reset(&self, old: u64) {
        for memory in [&self.window, &self.reference] {
            support::reset_reservation_page(memory, 0, OFFSET, old);
        }
    }

    pub fn bytes(memory: &Reservation) -> &[u8] {
        support::reservation_page(memory, 0)
    }

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: `self.window` stays mapped and writable for the duration of this run.
        unsafe { self.thread.run(code, state, self.window.base()) }.unwrap()
    }

    pub fn completed(&self, mut expected: Frame, end: u64) -> Frame {
        expected.pc = end;
        expected.window_base = self.window.base();
        expected.exit = ExitKind::Fallthrough.encode(0);
        expected
    }

    pub fn pressure(case: Case) -> Vec<u32> {
        support::pressure_words(case.word())
    }

    pub fn assert_lanes(artifact: &Artifact) {
        support::assert_has_vector_lane_spill(artifact.layouts());
    }
}
