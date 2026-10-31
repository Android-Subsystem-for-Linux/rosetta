use super::*;

pub(super) struct Fixture {
    pub window: Reservation,
    pub reference: Reservation,
    pub thread: ExecutionThread,
    arena: Arena,
}

impl Fixture {
    pub fn require_lse() {
        let available = unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_ATOMICS != 0;
        assert!(available, "CAS device suite requires real HWCAP_ATOMICS");
    }

    pub fn target() -> Target {
        let features = A64Features::new(false, true);
        Target::new(features, features).unwrap()
    }

    pub fn new() -> Self {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let mut window = Reservation::new(page).unwrap();
        let mut reference = Reservation::new(page).unwrap();
        for memory in [&mut window, &mut reference] {
            memory
                .protect(0, page, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap();
        }
        Self {
            window,
            reference,
            thread: ExecutionThread::new().unwrap(),
            arena: Arena::new(4 << 20).unwrap(),
        }
    }

    pub fn artifact(words: &[u32]) -> Artifact {
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        Compiler::compile(Source::new(Isa::A64, PC, bytes).unwrap(), Self::target()).unwrap()
    }

    pub fn publish(&mut self, artifact: Artifact) -> Arc<Executable> {
        capture(&artifact);
        self.arena.publish(Arc::new(artifact)).unwrap()
    }

    pub fn reset(&self, old: u64) {
        for memory in [&self.window, &self.reference] {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(memory.base() as *mut u8, memory.page_size())
            };
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = (index.wrapping_mul(73) ^ (index >> 3)) as u8;
            }
            bytes[OFFSET as usize..OFFSET as usize + 8].copy_from_slice(&old.to_le_bytes());
        }
    }

    pub fn bytes(memory: &Reservation) -> &[u8] {
        unsafe { std::slice::from_raw_parts(memory.base() as *const u8, memory.page_size()) }
    }

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        unsafe { self.thread.run(code, state, self.window.base()) }.unwrap()
    }

    pub fn completed(&self, mut expected: Frame, end: u64) -> Frame {
        expected.pc = end;
        expected.window_base = self.window.base();
        expected.exit = ExitKind::Fallthrough.encode(0);
        expected
    }

    pub fn pressure(case: Case) -> Vec<u32> {
        let mut words = vec![0xc85f_7c7f, 0xd503_3f5f]; // LDXR XZR,[X3]; CLREX.
        // Every ordinary GPR is genuinely used, forcing protected slots into Q lanes.
        words.extend((0..31u32).map(|index| 0x9100_0000 | (index << 5) | index));
        words.push(case.word());
        words
    }

    pub fn assert_lanes(artifact: &Artifact) {
        assert!(
            artifact
                .layouts()
                .iter()
                .any(|layout| layout.saved_vectors != 0
                    && layout.bindings.iter().any(|binding| {
                        matches!(
                            binding.location,
                            crate::recovery::Location::VectorLane { .. }
                        )
                    }))
        );
    }
}
