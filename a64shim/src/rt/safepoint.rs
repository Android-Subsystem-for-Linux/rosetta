//! 安全点中断 callout 与原生调度慢路径入口。

use core::{ffi::c_void, ptr};

use super::{NZCV_MASK, WorkerRuntime, fatal};
use super::thread::current_thread;
use crate::{
    cbinding::{gum, sysmsg as abi},
    guest_memory,
};

pub(super) unsafe extern "C" fn on_safe_point_interrupt(
    cpu: *mut gum::GumCpuContext,
    user: *mut c_void,
) {
    if cpu.is_null() || user.is_null() {
        fatal();
    }
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    let thread = current_thread();
    if !ptr::eq(worker, thread.worker) {
        fatal();
    }
    let Some(current) = thread.current.get() else {
        fatal();
    };
    let cpu = unsafe { &*cpu };
    let shared = unsafe { &mut *current.as_ptr() };
    shared.ptregs.regs[..29].copy_from_slice(&cpu.x);
    shared.ptregs.regs[29] = cpu.fp;
    shared.ptregs.regs[30] = cpu.lr;
    shared.ptregs.sp = unsafe { ptr::read_volatile(thread.logical_sp_slot) };
    shared.ptregs.pc = guest_memory::logical_address(cpu.pc).unwrap_or_else(|| fatal());
    shared.ptregs.pstate = (shared.ptregs.pstate & !NZCV_MASK) | (cpu.nzcv & NZCV_MASK);
    let fpsr = crate::arch::read_fpsr();
    let fpcr = crate::arch::read_fpcr();
    shared.fpstate[..4].copy_from_slice(&(fpsr as u32).to_le_bytes());
    shared.fpstate[4..8].copy_from_slice(&(fpcr as u32).to_le_bytes());
    for (index, vector) in cpu.v.iter().enumerate() {
        shared.fpstate[8 + index * 16..8 + (index + 1) * 16].copy_from_slice(&unsafe { vector.q });
    }
    shared.fpstate_changed = 1;
    shared.tls = unsafe { ptr::read_volatile(thread.guest_tls_slot) };
    shared.siginfo = unsafe { core::mem::zeroed() };
    shared.siginfo.__bindgen_anon_1.__bindgen_anon_1.si_signo = libc::SIGCHLD;
    shared.signo = i64::from(libc::SIGCHLD);
    shared.err = 0;
    if worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_FAULT,
        )
        .is_err()
    {
        fatal();
    }
    let next = match worker
        .queue
        .wait_next(thread.systrap_thread_id, &worker.stop)
    {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    thread.pending.set(Some(next));
    if !worker.stalker().request_switch() {
        fatal();
    }
}

pub(super) extern "C" fn dispatch() -> ! {
    let thread = current_thread();
    let stalker = thread.worker.stalker();
    stalker.clear_switch();
    let Some(next) = thread.pending.take() else {
        fatal();
    };
    thread.worker.enter(thread, next)
}
