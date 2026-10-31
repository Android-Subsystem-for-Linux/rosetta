use super::*;

pub(super) struct Fixture {
    pub memory: Reservation,
    pub thread: ExecutionThread,
    arena: Arena,
}
impl Fixture {
    pub fn require_lse() {
        assert_ne!(
            unsafe { libc::getauxval(libc::AT_HWCAP) } & libc::HWCAP_ATOMICS,
            0,
            "RMW device suite requires real HWCAP_ATOMICS"
        );
    }
    pub fn target() -> Target {
        let features = A64Features::new(false, true);
        Target::new(features, features).unwrap()
    }
    pub fn new() -> Self {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let mut memory = Reservation::new(page * 3).unwrap();
        memory
            .protect(0, page * 3, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        Self {
            memory,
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
    pub fn reference_code(&self, case: Case) -> *const u8 {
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
            self.memory.page_size() as u64
        } else {
            0
        };
        unsafe {
            std::slice::from_raw_parts(
                (self.memory.base() + offset) as *const u8,
                self.memory.page_size(),
            )
        }
    }
    pub fn reset(&self, value: u64) {
        for offset in [0, self.memory.page_size()] {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    (self.memory.base() + offset as u64) as *mut u8,
                    self.memory.page_size(),
                )
            };
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = (index.wrapping_mul(73) ^ (index >> 3)) as u8;
            }
            bytes[OFFSET as usize..OFFSET as usize + 8].copy_from_slice(&value.to_le_bytes());
        }
    }
    pub fn reference(&self, case: Case, state: &Frame, code: *const u8) -> native::Observation {
        let mut observed = native::Observation {
            result: Case::read(state, case.destination),
            source: Case::read(state, case.source),
            address: self.memory.base() + self.memory.page_size() as u64 + OFFSET,
            flags: state.flags & Frame::NZCV_MASK,
        };
        unsafe { Native::enter(&mut observed, code) };
        observed
    }
    pub fn run(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        unsafe { self.thread.run(code, state, self.memory.base()) }.unwrap()
    }
    pub fn completed(&self, mut state: Frame, end: u64) -> Frame {
        state.pc = end;
        state.window_base = self.memory.base();
        state.exit = ExitKind::Fallthrough.encode(0);
        state
    }
    pub fn pressure(case: Case) -> Vec<u32> {
        let mut words = vec![0xc85f_7c7f, 0xd503_3f5f];
        words.extend((0..31u32).map(|index| 0x9100_0000 | (index << 5) | index));
        words.push(case.word());
        words
    }
    pub fn lanes(artifact: &Artifact) {
        assert!(
            artifact
                .layouts()
                .iter()
                .any(|layout| layout.saved_vectors != 0
                    && layout.bindings.iter().any(|binding| matches!(
                        binding.location,
                        crate::recovery::Location::VectorLane { .. }
                    )))
        );
    }
}
