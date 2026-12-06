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
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        let mut guest = Reservation::new(page).unwrap();
        let mut native = Reservation::new(page).unwrap();
        for window in [&mut guest, &mut native] {
            window
                .protect(0, page, libc::PROT_READ | libc::PROT_WRITE)
                .unwrap();
        }
        Self {
            guest,
            native,
            thread: ExecutionThread::new().unwrap(),
        }
    }

    pub fn reset(&self) {
        for window in [&self.guest, &self.native] {
            for offset in 0..window.page_size() {
                unsafe {
                    (window.base() as *mut u8)
                        .add(offset)
                        .write(((offset * 73) ^ (offset >> 3)) as u8)
                };
            }
            unsafe { ((window.base() + OFFSET) as *mut u64).write(INITIAL) };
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
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        executable(Isa::A64, &bytes)
    }

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) {
        assert_eq!(
            unsafe { self.thread.run(code, state, self.guest.base()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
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
        let contents = |window: &Reservation| unsafe {
            std::slice::from_raw_parts(window.base() as *const u8, window.page_size()).to_vec()
        };
        assert_eq!(contents(&self.guest), contents(&self.native));
    }

    pub fn assert_lanes(code: &Executable) {
        let recovery = code.decode_recovery().unwrap();
        assert!(recovery.layouts().iter().any(|layout| {
            layout.saved_vectors != 0
                && layout
                    .bindings
                    .iter()
                    .any(|binding| matches!(binding.location, Location::VectorLane { .. }))
        }));
    }
}
