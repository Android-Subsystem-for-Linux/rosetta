//! x64 指令设备测试的执行者与独占地址窗口，不包含指令族语义。
pub(super) mod guard;

use super::*;
use crate::runtime::memory::Reservation;

pub(super) struct Fixture {
    pub memory: Reservation,
    pub arena: Arena,
    pub thread: ExecutionThread,
}

impl Fixture {
    pub fn new(capacity: usize) -> Self {
        let mut memory = Reservation::new(capacity).unwrap();
        memory
            .protect(0, capacity, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
        Self {
            memory,
            arena: Arena::new(4 << 20).unwrap(),
            thread: ExecutionThread::new().unwrap(),
        }
    }

    pub fn artifact(pc: u64, bytes: &[u8], target: crate::target::Target) -> Artifact {
        let artifact = Compiler::compile(Source::new(Isa::X64, pc, bytes).unwrap(), target)
            .unwrap_or_else(|error| panic!("pc={pc:#x} bytes={bytes:02x?}: {error}"));
        capture(&artifact);
        artifact
    }

    pub fn publish(&mut self, artifact: Artifact) -> Arc<Executable> {
        self.arena.publish(Arc::new(artifact)).unwrap()
    }

    pub fn code(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        self.publish(Self::artifact(pc, bytes, target()))
    }

    /// `BOX64_DYNAREC_FASTROUND=0`：转换与 ROUND 逐条提交 MXCSR 并交付未屏蔽异常。
    pub fn precise_round_code(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        self.publish(Self::artifact(pc, bytes, Self::precise_round()))
    }

    pub fn precise_round() -> crate::target::Target {
        target().with_x64_fast_round(crate::target::X64FastRound::Precise)
    }

    pub fn crypto_code(&mut self, pc: u64, bytes: &[u8]) -> Arc<Executable> {
        let native = crate::target::A64Features::new(false, false)
            .with_crypto(true, true)
            .with_crc(true);
        let guest = crate::target::A64Features::new(false, false);
        let target = crate::target::Target::new(native, guest)
            .unwrap()
            .with_x64_address_width(crate::target::X64AddressWidth::Bits48);
        self.publish(Self::artifact(pc, bytes, target))
    }

    pub fn x64_target(lse: bool) -> crate::target::Target {
        let features = crate::target::A64Features::new(false, lse);
        crate::target::Target::new(features, features)
            .unwrap()
            .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
    }

    /// MXCSR 写入后 FPCR 的 RMode/FZ 跟随新值，其余位不变。
    pub fn mxcsr_fpcr(fpcr: u64, mxcsr: u64) -> u64 {
        let rounding = ((mxcsr >> 13) & 1) << 1 | ((mxcsr >> 14) & 1);
        (fpcr & !(7 << 22)) | (rounding << 22) | (((mxcsr >> 15) & 1) << 24)
    }

    pub fn state(&self, pc: u64, stack: u64) -> Frame {
        let mut state = frame(Isa::X64);
        state.pc = pc;
        state.gpr[4] = stack;
        state.flags = 0xed7;
        // x64 执行期间 FPCR 与 MXCSR 一致；默认 MXCSR（RC=最近）对应 FPCR=0。
        state.fpcr = 0;
        state.fpsr = 0x0800_0001;
        state.window_base = self.memory.base();
        state
    }

    pub fn write(&mut self, offset: u64, value: u64) {
        self.write_bytes(offset as usize, &value.to_le_bytes());
    }

    pub fn write_bytes(&mut self, offset: usize, bytes: &[u8]) {
        assert!(offset <= self.memory.capacity() && bytes.len() <= self.memory.capacity() - offset);
        // SAFETY: Callers keep the owned window writable and execution stopped;
        // bytes is independent input storage, not a reference into the window.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (self.memory.base() as usize + offset) as *mut u8,
                bytes.len(),
            )
        };
    }

    pub fn read(&self, offset: u64) -> u64 {
        assert!(offset <= self.memory.capacity() as u64 - 8);
        // SAFETY: Callers keep this owned slot readable and guest execution stopped.
        unsafe { ((self.memory.base() + offset) as *const u64).read_unaligned() }
    }

    pub fn bytes(&self) -> Vec<u8> {
        // SAFETY: Callers restore page permissions/backing before observing the window.
        unsafe {
            std::slice::from_raw_parts(self.memory.base() as *const u8, self.memory.capacity())
        }
        .to_vec()
    }

    /// 每个原生字注入 BRK：恢复到某条指令边界并从那里续跑，Frame 与窗口内存都必须
    /// 与不打断执行完全一致。返回实际打断的次数。
    pub fn every_word_resumes(
        capacity: usize,
        pc: u64,
        stack: u64,
        bytes: &[u8],
        prepare: impl Fn(&mut Self, &mut Frame),
    ) -> usize {
        fn architectural(mut state: Frame) -> Frame {
            state.materialize_flags().unwrap();
            state.exit = 0;
            state.window_base = 0;
            state
        }
        fn run(fixture: &mut Fixture, pc: u64, bytes: &[u8], state: &mut Frame) -> Stop {
            let code = fixture.code(pc, bytes);
            fixture.execute(&code, state)
        }
        // 每个线程只能登记一个执行者：同一时刻只保留一个夹具，并定期换新的代码区。
        let mut fixture = Self::new(capacity);
        let mut expected = fixture.state(pc, stack);
        prepare(&mut fixture, &mut expected);
        let end = run(&mut fixture, pc, bytes, &mut expected);
        let expected = (architectural(expected), fixture.bytes());
        let artifact = Self::artifact(pc, bytes, Self::x64_target(false));
        let mut captured = 0;
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index % 16 == 0 {
                drop(fixture);
                fixture = Self::new(capacity);
            }
            let mut state = fixture.state(pc, stack);
            prepare(&mut fixture, &mut state);
            let code = fixture.publish(artifact.with_trap(offset));
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) if fault.signal() == libc::SIGTRAP => {
                    let resumed = (state.pc - pc) as usize;
                    let mut stop = end;
                    // 续跑的产物从恢复点开始；跳回它之前的指令时像运行时一样重新入场。
                    while let Some(rest) = state
                        .pc
                        .checked_sub(pc)
                        .and_then(|offset| bytes.get(offset as usize..))
                        && !rest.is_empty()
                    {
                        stop = run(&mut fixture, state.pc, rest, &mut state);
                        if stop != Stop::Boundary(ExitKind::Jump) {
                            break;
                        }
                    }
                    assert_eq!(stop, end, "offset={offset} resumed at {:#x}", state.pc);
                    assert_eq!(
                        (architectural(state), fixture.bytes()),
                        expected,
                        "offset={offset} resumed at PC+{resumed}"
                    );
                    captured += 1;
                }
                stop => assert_eq!(stop, end, "offset={offset}"),
            }
        }
        assert!(captured > 0);
        captured
    }

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: The fixture owns the aligned window and every snippet is finite.
        unsafe { self.thread.run(code, state, self.memory.base()) }.unwrap()
    }
}
