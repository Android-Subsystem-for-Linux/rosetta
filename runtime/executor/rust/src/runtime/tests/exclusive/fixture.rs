use super::*;

pub(super) struct Fixture {
    pub guest: Reservation,
    pub native: Reservation,
    thread: ExecutionThread,
}

impl Fixture {
    /// 真实重试循环不能取得进展时，以子进程失败报告而不挂住整套设备验证。
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::exclusive::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new() -> Self {
        let page = support::page_size();
        Self {
            guest: support::rw_reservation(page),
            native: support::rw_reservation(page),
            thread: ExecutionThread::new().unwrap(),
        }
    }

    pub fn reset(&self) {
        for window in [&self.guest, &self.native] {
            support::reset_reservation_page(window, 0, OFFSET, INITIAL);
        }
    }

    pub fn input(&self, case: Case) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = PC;
        state.flags = 0xb000_0000;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        state.gpr[case.mask as usize] = MASK;
        if case.base == 31 {
            state.sp = OFFSET;
        } else {
            state.gpr[case.base as usize] = OFFSET;
        }
        state
    }

    pub fn code(words: &[u32]) -> Arc<Executable> {
        executable(Isa::A64, &support::a64_bytes(words))
    }

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) {
        // SAFETY: `self.guest` stays mapped and writable for this run.
        assert_eq!(
            unsafe { self.thread.run(code, state, self.guest.base()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
    }

    pub fn execute_raw(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: `self.guest` stays mapped with guard pages around it for this run.
        unsafe { self.thread.run(code, state, self.guest.base()) }.unwrap()
    }

    pub fn completed(&self, before: &Frame, words: &[u32]) -> Frame {
        let mut expected = before.clone();
        expected.pc = PC + words.len() as u64 * 4;
        expected.window_base = self.guest.base();
        expected.exit = ExitKind::Fallthrough.encode(0);
        expected
    }

    pub fn reference_address(&self) -> u64 {
        self.native.base() + OFFSET
    }

    pub fn assert_memory(&self) {
        assert_eq!(
            support::reservation_page(&self.guest, 0),
            support::reservation_page(&self.native, 0)
        );
    }

    pub fn assert_lanes(code: &Executable) {
        support::assert_has_vector_lane_spill(code.decode_recovery().unwrap().layouts());
    }
}
