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

    /// 保持 `self.thread.frame` 仍在 `Isa::X64` 不变，仅把合成的 A64 系统调用与调用方
    /// callee-saved 现场写入共享 `ContextSlot`，供 Sentry 亲和直通执行及冷路径恢复。
    pub(super) fn store_x64_direct_syscall(&self, a64_nr: u16, sp_rec: u64, resume_pc: u64) {
        let frame = &self.thread.frame;
        let call = &frame.execution;
        let mut regs = [0u64; 31];
        // x64 SYSCALL 参数序 (RDI, RSI, RDX, R10, R8, R9) -> A64 (x0..x5)，x8 = a64_nr。
        regs[0] = frame.gpr[7];
        regs[1] = frame.gpr[6];
        regs[2] = frame.gpr[2];
        regs[3] = frame.gpr[10];
        regs[4] = frame.gpr[8];
        regs[5] = frame.gpr[9];
        regs[8] = u64::from(a64_nr);
        regs[18] = call.platform();
        regs[19..30].copy_from_slice(call.callee_gpr());
        regs[30] = call.resume.pc;
        let mut q = [[0u8; 16]; 32];
        for (dst, &saved) in q[8..16].iter_mut().zip(call.callee_d()) {
            dst[..8].copy_from_slice(&saved.to_le_bytes());
        }
        self.write(CONTEXT_SLOT_REGS_REGS_OFFSET, regs);
        self.write(CONTEXT_SLOT_REGS_SP_OFFSET, sp_rec);
        self.write(CONTEXT_SLOT_REGS_PC_OFFSET, resume_pc);
        self.write(CONTEXT_SLOT_REGS_PSTATE_OFFSET, call.resume.flags);
        self.write(CONTEXT_SLOT_TLS_OFFSET, call.resume.tls[0]);
        self.write(CONTEXT_SLOT_FP_STATE_OFFSET, call.resume.fpsr as u32);
        self.write(CONTEXT_SLOT_FP_STATE_OFFSET + FPCR, call.resume.fpcr as u32);
        self.write(CONTEXT_SLOT_FP_STATE_OFFSET + Q, q);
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
