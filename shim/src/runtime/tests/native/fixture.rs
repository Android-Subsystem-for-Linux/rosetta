use super::*;

pub(super) struct Fixture {
    pub file: Arc<OwnedFd>,
    pub space: AddressSpace,
    pub arena: Arena,
    pub tables: JumpTables,
    pub owners: Vec<Arc<Executable>>,
    pub control: RunControl,
    pub thread: ExecutionThread,
}

impl Fixture {
    pub fn new() -> Self {
        let file = Arc::new(
            rustix::fs::memfd_create(c"shim-native-source", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap(),
        );
        rustix::fs::ftruncate(&file, CAPACITY as u64).unwrap();
        let files = Arc::new(Table::seeded(7, 1, Arc::clone(&file)).unwrap());
        let mut space = AddressSpace::new(CAPACITY, 1 << 47..(1 << 47) + 2 * PAGE, files).unwrap();
        assert_eq!(
            unsafe {
                space.map([
                    0,
                    CAPACITY as u64,
                    (libc::PROT_READ | libc::PROT_EXEC) as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    7,
                    0,
                ])
            }
            .unwrap(),
            0
        );
        Self {
            file,
            space,
            arena: Arena::new(4 << 20).unwrap(),
            tables: JumpTables::new().unwrap(),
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

    pub fn install(&mut self, artifact: Artifact) -> Arc<Executable> {
        capture(&artifact);
        let executable = self.arena.publish(Arc::new(artifact)).unwrap();
        self.owners.push(Arc::clone(&executable));
        let permit = self.control.enter().unwrap().unwrap();
        assert!(executable.artifact().chain_offset().is_some());
        for segment in executable.artifact().source().segments() {
            assert!(unsafe { self.space.matches_code(segment.start(), segment.bytes()) });
        }
        // Fixture owners and the permit implement the same lifetime as Code:
        // no map edits or owner removal can occur during this native call.
        let isa = executable.artifact().source().isa();
        self.tables
            .insert(
                isa,
                executable.artifact().entry(),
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
                .execute(executable, state, base, None, Some(&self.tables))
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
        // No execute is alive when its exclusive Fixture borrow is returned.
        self.tables.clear().unwrap();
    }
}
