//! A64 TC 的 GP/TLS 与 headerless FPSIMD 载荷；唯一执行现场仍在 Frame。

use super::*;
use std::mem;

#[cfg(target_os = "android")]
const FPCR: usize =
    mem::offset_of!(ndk_sys::fpsimd_context, fpcr) - mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "android")]
const Q: usize = mem::offset_of!(ndk_sys::fpsimd_context, vregs)
    - mem::offset_of!(ndk_sys::fpsimd_context, fpsr);

// libc 的 Linux 声明仅有 ptrace FP 结构，不能将其 Q@0 布局套进 TC。
// 信号 UAPI 的 headerless payload 依次为 FPSR、FPCR、Q；复用现有字段
// 尺寸派生相邻控制字距离，不在这里手写另一份 fpsimd_context struct。
#[cfg(target_os = "linux")]
const FPCR: usize = mem::offset_of!(libc::user_fpsimd_struct, fpcr)
    - mem::offset_of!(libc::user_fpsimd_struct, fpsr);
#[cfg(target_os = "linux")]
const Q: usize = FPCR + mem::size_of::<u32>();

const Q_BYTES: usize = mem::size_of::<[[u8; 16]; 32]>();
const _: () = {
    assert!(FPCR == 4 && Q == 8 && Q + Q_BYTES == 520);
    assert!(Q + Q_BYTES <= THREAD_CONTEXT_FP_STATE_SIZE);
    assert!(THREAD_CONTEXT_REGS__REGS_SIZE == mem::size_of::<[u64; 31]>());
    assert!(THREAD_CONTEXT_REGS__REGS_ARRAY_LEN == 31);
    assert!(THREAD_CONTEXT_REGS__REGS_ELEMENT_SIZE == mem::size_of::<u64>());
    assert!(THREAD_CONTEXT_REGS__SP_SIZE == mem::size_of::<u64>());
    assert!(THREAD_CONTEXT_REGS__PC_SIZE == mem::size_of::<u64>());
    assert!(THREAD_CONTEXT_REGS__PSTATE_SIZE == mem::size_of::<u64>());
    assert!(THREAD_CONTEXT_TLS_SIZE == mem::size_of::<u64>());
};

impl Context<'_, '_> {
    pub(super) fn load(&mut self) {
        self.thread.frame.gpr = self.read(THREAD_CONTEXT_REGS__REGS_OFFSET);
        self.thread.frame.sp = self.read(THREAD_CONTEXT_REGS__SP_OFFSET);
        self.thread.frame.pc = self.read(THREAD_CONTEXT_REGS__PC_OFFSET);
        self.thread.frame.flags = self.read(THREAD_CONTEXT_REGS__PSTATE_OFFSET);
        self.thread.frame.tls[0] = self.read(THREAD_CONTEXT_TLS_OFFSET);
        self.thread.frame.fpsr = u64::from(self.read::<u32>(THREAD_CONTEXT_FP_STATE_OFFSET));
        self.thread.frame.fpcr = u64::from(self.read::<u32>(THREAD_CONTEXT_FP_STATE_OFFSET + FPCR));
        self.thread.frame.q = self.read(THREAD_CONTEXT_FP_STATE_OFFSET + Q);
    }

    pub(super) fn store(&self, info: &SignalInfo, syndrome: u64) {
        self.write(THREAD_CONTEXT_REGS__REGS_OFFSET, self.thread.frame.gpr);
        self.write(THREAD_CONTEXT_REGS__SP_OFFSET, self.thread.frame.sp);
        self.write(THREAD_CONTEXT_REGS__PC_OFFSET, self.thread.frame.pc);
        self.write(THREAD_CONTEXT_REGS__PSTATE_OFFSET, self.thread.frame.flags);
        self.write(THREAD_CONTEXT_TLS_OFFSET, self.thread.frame.tls[0]);
        self.write(
            THREAD_CONTEXT_FP_STATE_OFFSET,
            self.thread.frame.fpsr as u32,
        );
        self.write(
            THREAD_CONTEXT_FP_STATE_OFFSET + FPCR,
            self.thread.frame.fpcr as u32,
        );
        self.write(THREAD_CONTEXT_FP_STATE_OFFSET + Q, self.thread.frame.q);
        self.wide(THREAD_CONTEXT_FP_STATE_CHANGED_OFFSET)
            .store(1, Ordering::Release);
        self.write(THREAD_CONTEXT_SIGNAL_INFO_OFFSET, *info.bytes());
        self.write(THREAD_CONTEXT_SIGNO_OFFSET, i64::from(info.signal()));
        self.write(THREAD_CONTEXT_SIG_ERROR_OFFSET, syndrome);
    }

    fn read<T: Copy>(&self, offset: usize) -> T {
        // 有效 TC 和 payload 唯一归属由 from_slot 的调用方保证。偏移来自
        // Go 编译器生成布局；FP 数组只读520字节，不包含未定义的尾部。
        unsafe { self.pointer().add(offset).cast::<T>().read_volatile() }
    }

    fn write<T: Copy>(&self, offset: usize, value: T) {
        unsafe { self.pointer().add(offset).cast::<T>().write_volatile(value) };
    }
}
