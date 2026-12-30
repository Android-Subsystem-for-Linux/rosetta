use super::*;

pub(super) struct PackedFixture {
    pub(super) space: AddressSpace,
    pub(super) tables: Arc<JumpTables>,
    pub(super) arena: Arena,
    pub(super) published: Vec<Arc<Executable>>,
    pub(super) thread: ExecutionThread,
}

impl PackedFixture {
    pub(super) fn new() -> Self {
        let state_fd =
            rustix::fs::memfd_create(c"shim-packed-state", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        let host_page = rustix::param::page_size() as u64;
        rustix::fs::ftruncate(&state_fd, host_page).unwrap();
        let table = Arc::new(Table::seeded(1, 1, Arc::new(state_fd)).unwrap());
        let mut space =
            AddressSpace::new(CAPACITY, (1 << 47)..(1 << 47) + 4 * PAGE, table).unwrap();
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let shared = (libc::MAP_FIXED | libc::MAP_SHARED) as u64;
        // SAFETY: 夹具独占本地址空间，尚无运行中执行者。
        unsafe {
            space.map([STATE, host_page, rw, shared, 1, 0]).unwrap();
        }
        let tables = Arc::new(JumpTables::new().unwrap());
        let arena = Arena::linked(256 * 1024, Arc::clone(&tables)).unwrap();
        let thread = ExecutionThread::new().unwrap();
        let mut fixture = Self {
            space,
            tables,
            arena,
            published: Vec::new(),
            thread,
        };
        fixture.write(REGISTERS, ExecutionRegisters::default().as_bytes());
        fixture.write(SEGMENTS, ExecutionSegments::default().as_bytes());
        fixture.write(FLOATING, ExecutionFloatingPoint::default().as_bytes());
        fixture.write(DOORBELL, &0u32.to_le_bytes());
        fixture.write(MXCSR_SLOT, &0xdf80u32.to_le_bytes());
        fixture.write(VIEW, Self::default_view().as_bytes());
        fixture.publish(Source::new(Isa::A64, LAST, &0xd420_0000u32.to_le_bytes()[..]).unwrap());
        fixture
    }

    pub(super) fn default_view() -> ExecutionStateView {
        ExecutionStateView {
            registers: REGISTERS,
            segments: SEGMENTS,
            floating_point: FLOATING,
            flags: EXECUTION_VIEW_ZERO_YMM | EXECUTION_VIEW_ZERO_X87,
            doorbell: DOORBELL,
        }
    }

    pub(super) fn map_native_bitmap(&mut self) {
        let host_page = self.space.host_page_size();
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let anon = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
        // SAFETY: 夹具独占窗口。
        unsafe { self.space.map([BITMAP, host_page, rw, anon, 0, 0]) }.unwrap();
        let byte_off = NATIVE_TARGET >> 15;
        let bit = 1u8 << ((NATIVE_TARGET >> 12) & 7);
        self.write(BITMAP + byte_off, &[bit]);
    }

    pub(super) fn restore_state_writable(&mut self) {
        let host_page = self.space.host_page_size();
        let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
        let shared = (libc::MAP_FIXED | libc::MAP_SHARED) as u64;
        // SAFETY: 夹具独占 STATE 页，通过同一 memfd 恢复可写映射以保留原页字节。
        unsafe { self.space.map([STATE, host_page, rw, shared, 1, 0]) }.unwrap();
    }

    pub(super) fn base(&self) -> u64 {
        self.space.window_base().unwrap()
    }

    pub(super) fn write(&self, addr: u64, bytes: &[u8]) {
        // SAFETY: 调用方确保 `addr..addr+bytes.len()` 位于已映射可写 guest 页内。
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (self.base() + addr) as *mut u8,
                bytes.len(),
            );
        }
    }

    pub(super) fn read<T: FromBytes>(&self, addr: u64) -> T {
        let mut bytes = vec![0u8; size_of::<T>()];
        // SAFETY: 调用方确保 `addr..addr+size_of::<T>()` 位于已映射可读 guest 页内。
        unsafe {
            std::ptr::copy_nonoverlapping(
                (self.base() + addr) as *const u8,
                bytes.as_mut_ptr(),
                bytes.len(),
            );
        }
        T::read_from_bytes(&bytes).unwrap()
    }

    pub(super) fn publish(&mut self, source: Source) -> Arc<Executable> {
        let artifact = Compiler::compile(source, target()).unwrap();
        let code = self.arena.publish(&artifact).unwrap();
        if code.native_entry() != 0 {
            self.arena
                .admit(code.isa(), code.entry(), code.native_entry())
                .unwrap();
        }
        self.published.push(Arc::clone(&code));
        code
    }

    pub(super) fn publish_entry(&mut self, offset: usize) -> Arc<Executable> {
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            native_code_bitmap: BITMAP,
            native_code_va_limit: CAPACITY as u64,
            ..ExecutionConfig::default()
        };
        let binding = ExecutionBinding::at(IMAGE, offset as u64, &config).unwrap();
        self.publish(Source::for_execution_entry(IMAGE + offset as u64, binding).unwrap())
    }

    pub(super) fn publish_unpacked_entry(&mut self, offset: usize) -> Arc<Executable> {
        let config = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            ..ExecutionConfig::default()
        };
        let binding = ExecutionBinding::at(IMAGE, offset as u64, &config).unwrap();
        self.publish(Source::for_execution_entry(IMAGE + offset as u64, binding).unwrap())
    }

    pub(super) fn publish_x64(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        self.publish(Source::new(Isa::X64, pc, bytes).unwrap())
    }

    pub(super) fn execute(&mut self, entry: &Executable, state: &mut Frame) -> Stop {
        let base = self.base();
        // SAFETY: 夹具独占窗口、产物与跳转表。
        unsafe {
            self.thread
                .execute(entry, state, base, Some(&self.tables))
                .unwrap()
        }
    }

    pub(super) fn packed_caller(&self, pc: u64, features: &AtomicU32) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = IMAGE + EXECUTION_ENTER_PACKED as u64;
        state.sp = STATE + 0x900;
        state.gpr[0] = 0x10;
        state.gpr[1] = NATIVE_TARGET;
        state.gpr[2] = 0x22;
        state.gpr[7] = MXCSR_SLOT;
        state.gpr[11] = 0xbbbb_bbbb;
        state.gpr[14] = 0x1414_1414;
        state.gpr[15] = 0x1515_1515;
        state.gpr[18] = 0x1818_1818;
        state.gpr[20] = pc;
        state.gpr[21] = 0x202;
        state.gpr[22] = VIEW;
        state.gpr[27] = 0x2727_2727;
        state.gpr[28] = 0x2828_2828;
        state.gpr[30] = LAST;
        state.q[0] = [0x33; 16];
        state.q[15] = [0x77; 16];
        state.window_size = CAPACITY as u64;
        state.x64_features = std::ptr::from_ref(features) as u64;
        state.native_code_bitmap = BITMAP;
        state.native_code_va_limit = CAPACITY as u64;
        state
    }
}
