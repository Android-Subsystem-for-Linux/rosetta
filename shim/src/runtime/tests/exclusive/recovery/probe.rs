use super::*;

pub(super) struct Probe {
    window: Reservation,
    thread: ExecutionThread,
    arena: Arena,
}

impl Probe {
    pub fn new() -> Self {
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        let mut window = Reservation::new(page).unwrap();
        window
            .protect(0, page, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        Self {
            window,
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
        for offset in 0..self.window.page_size() {
            unsafe {
                (self.base() as *mut u8)
                    .add(offset)
                    .write(((offset * 73) ^ (offset >> 3)) as u8)
            };
        }
        unsafe { (self.address() as *mut u64).write(INITIAL) };
    }

    pub fn publish(&mut self, artifact: Artifact) -> Arc<Executable> {
        self.arena.publish(Arc::new(artifact)).unwrap()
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
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let path = std::path::Path::new(&directory).join(format!(
                "exclusive-recovery-{}-{scenario:?}-{offset:04}.capture",
                std::process::id()
            ));
            std::fs::write(
                path,
                format!("stop={stop:#?}\nstored={stored}\nstate={state:#?}\n"),
            )
            .unwrap();
        }
    }
}
