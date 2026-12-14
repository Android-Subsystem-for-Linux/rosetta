//! A64 ContextSlot 的寄存器、TLS、SIMD/FP 与故障载荷读写；唯一执行现场仍在 Frame。

use super::slot::Context;
use crate::runtime::{abi::*, signal::SignalInfo};
use std::mem;

#[cfg(target_os = "android")]
const FPCR: usize =
    mem::offset_of!(ndk_sys::fpsimd_context, fpcr) - mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "android")]
const Q: usize = mem::offset_of!(ndk_sys::fpsimd_context, vregs)
    - mem::offset_of!(ndk_sys::fpsimd_context, fpsr);

#[cfg(target_os = "linux")]
const FPCR: usize = mem::offset_of!(libc::user_fpsimd_struct, fpcr)
    - mem::offset_of!(libc::user_fpsimd_struct, fpsr);
#[cfg(target_os = "linux")]
const Q: usize = FPCR + mem::size_of::<u32>();

const Q_BYTES: usize = mem::size_of::<[[u8; 16]; 32]>();
const _: () = {
    assert!(FPCR == 4 && Q == 8 && Q + Q_BYTES == 520);
    assert!(CONTEXT_SLOT_FP_STATE_SIZE == FP_STATE_SIZE as usize);
    assert!(CONTEXT_SLOT_FP_STATE_SIZE >= Q + Q_BYTES);
    assert!(CONTEXT_SLOT_REGS_REGS_SIZE == mem::size_of::<[u64; 31]>());
    assert!(CONTEXT_SLOT_REGS_REGS_ARRAY_LEN == 31);
    assert!(CONTEXT_SLOT_REGS_REGS_ELEMENT_SIZE == mem::size_of::<u64>());
    assert!(CONTEXT_SLOT_REGS_SP_SIZE == mem::size_of::<u64>());
    assert!(CONTEXT_SLOT_REGS_PC_SIZE == mem::size_of::<u64>());
    assert!(CONTEXT_SLOT_REGS_PSTATE_SIZE == mem::size_of::<u64>());
    assert!(CONTEXT_SLOT_TLS_SIZE == mem::size_of::<u64>());
    assert!(CONTEXT_SLOT_SIG_ERROR_SIZE == mem::size_of::<u64>());
};

impl Context<'_, '_> {
    pub(super) fn load_regs(&mut self, load_fp: bool) {
        self.thread.frame.gpr = self.read(CONTEXT_SLOT_REGS_REGS_OFFSET);
        self.thread.frame.sp = self.read(CONTEXT_SLOT_REGS_SP_OFFSET);
        self.thread.frame.pc = self.read(CONTEXT_SLOT_REGS_PC_OFFSET);
        self.thread.frame.flags = self.read(CONTEXT_SLOT_REGS_PSTATE_OFFSET);
        self.thread.frame.tls[0] = self.read(CONTEXT_SLOT_TLS_OFFSET);
        if load_fp {
            self.thread.frame.fpsr = u64::from(self.read::<u32>(CONTEXT_SLOT_FP_STATE_OFFSET));
            self.thread.frame.fpcr =
                u64::from(self.read::<u32>(CONTEXT_SLOT_FP_STATE_OFFSET + FPCR));
            self.thread.frame.q = self.read(CONTEXT_SLOT_FP_STATE_OFFSET + Q);
        }
    }

    pub(super) fn store_syscall(&self) {
        self.write(CONTEXT_SLOT_REGS_REGS_OFFSET, self.thread.frame.gpr);
        self.write(CONTEXT_SLOT_REGS_SP_OFFSET, self.thread.frame.sp);
        self.write(CONTEXT_SLOT_REGS_PC_OFFSET, self.thread.frame.pc);
        self.write(CONTEXT_SLOT_REGS_PSTATE_OFFSET, self.thread.frame.flags);
        self.write(CONTEXT_SLOT_TLS_OFFSET, self.thread.frame.tls[0]);
        self.write(CONTEXT_SLOT_FP_STATE_OFFSET, self.thread.frame.fpsr as u32);
        self.write(
            CONTEXT_SLOT_FP_STATE_OFFSET + FPCR,
            self.thread.frame.fpcr as u32,
        );
        self.write(CONTEXT_SLOT_FP_STATE_OFFSET + Q, self.thread.frame.q);
    }

    pub(super) fn store_fault(&self, info: &SignalInfo, syndrome: u64) {
        self.store_syscall();
        self.write(CONTEXT_SLOT_SIGNAL_INFO_OFFSET, *info.bytes());
        self.write(CONTEXT_SLOT_SIG_ERROR_OFFSET, syndrome);
    }

    pub(super) fn read<T: Copy>(&self, offset: usize) -> T {
        // SAFETY: 有效槽指针与独占归属由 Context 构造方保证，偏移来自 wire 生成布局。
        unsafe { self.pointer().add(offset).cast::<T>().read_volatile() }
    }

    fn write<T: Copy>(&self, offset: usize, value: T) {
        // SAFETY: 同上。
        unsafe { self.pointer().add(offset).cast::<T>().write_volatile(value) };
    }
}
