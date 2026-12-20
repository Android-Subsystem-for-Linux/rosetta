use super::*;

pub(super) struct Fixture {
    pub file: Arc<OwnedFd>,
    pub space: AddressSpace,
    pub arena: Arena,
    pub tables: Arc<JumpTables>,
    pub owners: Vec<Arc<Executable>>,
    pub control: RunControl,
    pub thread: ExecutionThread,
}

impl Fixture {
    /// [`Self::switch_loop`] 末尾 BRK 的地址。
    pub const SWITCH_STOP: u64 = CALLER + 16;

    /// 原生链接错误可能形成真实循环，独立子进程保留有界失败与完整输出。
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::native::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new() -> Self {
        Self::with_capacity(CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let file = Arc::new(
            rustix::fs::memfd_create(c"shim-native-source", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap(),
        );
        rustix::fs::ftruncate(&file, capacity as u64).unwrap();
        let files = Arc::new(Table::seeded(7, 1, Arc::clone(&file)).unwrap());
        let mut space = AddressSpace::new(capacity, 1 << 47..(1 << 47) + 2 * PAGE, files).unwrap();
        assert_eq!(
            // SAFETY: 新夹具独占窗口，文件覆盖全部范围，尚无执行者或借用视图。
            unsafe {
                space.map([
                    0,
                    capacity as u64,
                    (libc::PROT_READ | libc::PROT_EXEC) as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    7,
                    0,
                ])
            }
            .unwrap(),
            0
        );
        let tables = Arc::new(JumpTables::new().unwrap());
        Self {
            file,
            space,
            arena: Arena::linked(4 << 20, Arc::clone(&tables)).unwrap(),
            tables,
            owners: Vec::new(),
            control: RunControl::default(),
            thread: ExecutionThread::new().unwrap(),
        }
    }

    pub fn base(&self) -> u64 {
        self.space.window_base().unwrap()
    }

    pub fn input(&self, pc: u64) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = pc;
        state.sp = self.space.capacity().unwrap() - 0x800;
        state.flags = 0x8246_1357_aa00_0067;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0001;
        state
    }

    pub fn words(&self, pc: u64, words: &[u32]) {
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert_eq!(
            rustix::io::pwrite(&self.file, &bytes, pc).unwrap(),
            bytes.len()
        );
    }

    pub fn artifact(&self, pc: u64, words: &[u32]) -> Artifact {
        self.words(pc, words);
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        Compiler::compile(Source::new(Isa::A64, pc, bytes).unwrap(), target()).unwrap()
    }

    pub fn publish_x64(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        assert_eq!(
            rustix::io::pwrite(&self.file, bytes, pc).unwrap(),
            bytes.len()
        );
        let artifact =
            Compiler::compile(Source::new(Isa::X64, pc, bytes.to_vec()).unwrap(), target())
                .unwrap();
        self.install(artifact)
    }

    pub fn publish(&mut self, pc: u64, words: &[u32]) -> Arc<Executable> {
        let artifact = self.artifact(pc, words);
        self.install(artifact)
    }

    pub fn publish_source(&mut self, source: Source) -> Arc<Executable> {
        for segment in source.segments() {
            assert_eq!(
                rustix::io::pwrite(&self.file, segment.bytes(), segment.start()).unwrap(),
                segment.bytes().len()
            );
        }
        self.install(Compiler::compile(source, target()).unwrap())
    }

    /// x19 轮：`x0 = x20; BL entry`，返回后递减 x19，归零时停在 SWITCH_STOP 的 BRK。
    pub fn switch_loop(&mut self, entry: u64) -> Arc<Executable> {
        use dynasmrt::{DynasmApi, VecAssembler, aarch64::Aarch64Relocation, dynasm};
        let mut caller = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(caller; .arch aarch64; mov x0, x20);
        caller.push_u32(Self::branch(CALLER + 4, entry, true));
        let mut continuation = VecAssembler::<Aarch64Relocation>::new(0);
        dynasm!(continuation; .arch aarch64; subs x19, x19, #1);
        let delta = ((CALLER as i64 - (Self::SWITCH_STOP - 4) as i64) / 4) as u32;
        continuation.push_u32(0x5400_0001 | ((delta & 0x7ffff) << 5)); // B.NE CALLER.
        continuation.push_u32(0xd420_0000); // BRK.
        self.publish_source(
            Source::new(Isa::A64, CALLER + 8, continuation.finalize().unwrap()).unwrap(),
        );
        self.publish_source(Source::new(Isa::A64, CALLER, caller.finalize().unwrap()).unwrap())
    }

    pub fn install(&mut self, artifact: Artifact) -> Arc<Executable> {
        capture(&artifact);
        assert!(artifact.chain_offset().is_some());
        let executable = self.arena.publish(&artifact).unwrap();
        self.owners.push(Arc::clone(&executable));
        let permit = self.control.enter().unwrap().unwrap();
        for (start, bytes) in executable.source_segments() {
            assert!(unsafe { self.space.matches_code(start, bytes) });
        }
        // Fixture owners and the permit implement the same lifetime as Code:
        // no map edits or owner removal can occur during this native call.
        self.arena
            .admit(
                executable.isa(),
                executable.entry(),
                executable.native_entry(),
            )
            .unwrap();
        drop(permit);
        executable
    }

    pub fn execute(&mut self, executable: &Executable, state: &mut Frame) -> Stop {
        let permit = self.control.enter().unwrap().unwrap();
        let base = self.base();
        let result = unsafe {
            self.thread
                .execute(executable, state, base, Some(&self.tables))
        }
        .unwrap();
        drop(permit);
        result
    }

    pub fn expected(&self, input: &Frame, pc: u64, kind: ExitKind, length: u8) -> Frame {
        let mut expected = input.clone();
        expected.pc = pc;
        expected.window_base = self.base();
        expected.exit = kind.encode(length);
        expected
    }

    pub fn branch(from: u64, to: u64, call: bool) -> u32 {
        (if call { 0x9400_0000 } else { 0x1400_0000 })
            | ((((to as i64 - from as i64) / 4) as u32) & 0x03ff_ffff)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: No execute is alive when its exclusive Fixture borrow is returned.
        unsafe { self.tables.clear() }.unwrap();
    }
}
