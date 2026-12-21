use super::*;

pub(super) struct Probe {
    window: Reservation,
    thread: ExecutionThread,
    arena: Arena,
}

impl Probe {
    pub fn new() -> Self {
        Self {
            window: support::rw_reservation(support::page_size()),
            thread: ExecutionThread::new().unwrap(),
            arena: Arena::new(4 << 20).unwrap(),
        }
    }

    pub fn base(&self) -> u64 {
        self.window.base()
    }
    pub fn address(&self) -> u64 {
        self.base() + OFFSET
    }

    pub fn reset(&self) {
        support::reset_reservation_page(&self.window, 0, OFFSET, INITIAL);
    }

    pub fn publish(&mut self, artifact: Artifact) -> Arc<Executable> {
        self.arena.publish(&artifact).unwrap()
    }

    pub fn run(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        let base = self.base();
        unsafe { self.thread.run(code, state, base) }.unwrap()
    }

    pub fn stored(&self) -> bool {
        let value = unsafe { (self.address() as *const u64).read() };
        assert!(value == INITIAL || value == (INITIAL | MASK));
        let stored = value != INITIAL;
        let expected = value.to_le_bytes();
        for offset in 0..self.window.page_size() {
            let byte = if (OFFSET as usize..OFFSET as usize + 8).contains(&offset) {
                expected[offset - OFFSET as usize]
            } else {
                ((offset * 73) ^ (offset >> 3)) as u8
            };
            assert_eq!(
                unsafe { (self.base() as *const u8).add(offset).read() },
                byte,
                "unexpected store outside the architectural target: offset={offset}"
            );
        }
        stored
    }

    pub fn record(
        &self,
        scenario: Scenario,
        offset: usize,
        state: &Frame,
        stop: Stop,
        stored: bool,
    ) {
        crate::runtime::tests::with_emit_dir(|directory| {
            let path = directory.join(format!(
                "exclusive-recovery-{}-{scenario:?}-{offset:04}.capture",
                std::process::id()
            ));
            std::fs::write(
                path,
                format!("stop={stop:#?}\nstored={stored}\nstate={state:#?}\n"),
            )
            .unwrap();
        });
    }
}
