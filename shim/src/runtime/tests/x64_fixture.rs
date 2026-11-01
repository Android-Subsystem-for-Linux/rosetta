//! x64 指令设备测试的执行者与独占地址窗口，不包含指令族语义。
pub(super) mod guard;

use super::*;
use crate::runtime::memory::Reservation;
use std::sync::atomic::{AtomicU32, Ordering};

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

    pub fn execute(&mut self, code: &Executable, state: &mut Frame) -> Stop {
        // SAFETY: The fixture owns the aligned window and every snippet is finite.
        unsafe { self.thread.run(code, state, self.memory.base()) }.unwrap()
    }

    pub fn assert_pending_notice(
        &mut self,
        probe: &Executable,
        state: &mut Frame,
        message: &AtomicU32,
    ) {
        let mut expected = state.clone();
        expected.pc = probe.artifact().entry();
        // SAFETY: 调用方已绑定存活的 pipe 并保留未确认通知；此入口必须在 NOP 前停止。
        assert_eq!(
            unsafe {
                self.thread
                    .execute(probe, state, self.memory.base(), Some(message), None)
            }
            .unwrap(),
            Stop::Interrupted
        );
        assert_eq!(state, &expected);
        assert_eq!(
            message.load(Ordering::Acquire),
            crate::runtime::abi::SYSMSG__THREAD_STATE_PREP
        );
        assert!(self.thread.acknowledge_interrupt().unwrap());
        assert!(!self.thread.acknowledge_interrupt().unwrap());
    }
}
