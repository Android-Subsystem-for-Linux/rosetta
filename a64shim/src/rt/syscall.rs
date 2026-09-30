//! 客体 SVC callout:现场上行 sentry,同上下文可直返。

use core::{ffi::c_void, ptr, sync::atomic::{AtomicU64, Ordering}};

use super::{NZCV_MASK, WorkerRuntime, fatal};
use super::thread::current_thread;
use crate::{
    binding::RosettaSyscallFrame,
    cbinding::sysmsg as abi,
    guest_memory,
};

pub(super) unsafe extern "C" fn on_syscall(
    frame: *mut RosettaSyscallFrame,
    user: *mut c_void,
) {
    let frame = unsafe { &mut *frame };
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    let thread = current_thread();
    if !ptr::eq(worker, thread.worker) {
        fatal();
    }
    let Some(current) = thread.current.get() else {
        fatal();
    };
    let shared = unsafe { &mut *current.as_ptr() };
    let fpsr = crate::arch::read_fpsr();
    let fpcr = crate::arch::read_fpcr();
    let guest_tls = worker.stalker().guest_tls();
    let next_pc = guest_memory::logical_address(frame.pc)
        .and_then(|pc| pc.checked_add(4))
        .unwrap_or_else(|| fatal());
    let old_pstate = shared.ptregs.pstate;
    shared.ptregs.regs = frame.x;
    shared.ptregs.sp = frame.sp;
    shared.ptregs.pc = next_pc;
    shared.ptregs.pstate = (old_pstate & !NZCV_MASK) | (frame.nzcv & NZCV_MASK);
    let submitted_pstate = shared.ptregs.pstate;
    shared.fpstate[..4].copy_from_slice(&(fpsr as u32).to_le_bytes());
    shared.fpstate[4..8].copy_from_slice(&(fpcr as u32).to_le_bytes());
    for (index, vector) in frame.v.iter().enumerate() {
        shared.fpstate[8 + index * 16..8 + (index + 1) * 16].copy_from_slice(vector);
    }
    shared.fpstate_changed = 1;
    shared.tls = guest_tls;
    if worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_SYSCALL_TRAP,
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
    if next.id == current.id
        && can_resume_same(
            unsafe { &*next.as_ptr() },
            frame,
            next_pc,
            submitted_pstate,
            fpsr as u32,
            fpcr as u32,
            guest_tls,
        )
    {
        frame.x[0] = unsafe { (*next.as_ptr()).ptregs.regs[0] };
        return;
    }
    thread.pending.set(Some(next));
    if !worker.stalker().request_switch() {
        fatal();
    }
}

// 常驻低开销计数器(优化验收口径):快路径命中与逐字段未命中,
// 每 65536 次判定吐一次 logcat。
static RESUME_HITS: AtomicU64 = AtomicU64::new(0);
static RESUME_MISS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn resume_stats(hit: bool, miss_index: usize) {
    if hit {
        RESUME_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    RESUME_MISS[miss_index].fetch_add(1, Ordering::Relaxed);
    let total = RESUME_HITS.load(Ordering::Relaxed)
        + RESUME_MISS.iter().map(|c| c.load(Ordering::Relaxed)).sum::<u64>();
    if total % 65536 == 0 {
        let names = ["pc", "sp", "pstate", "regs", "tls", "signo", "interrupt", "fpsr", "fpcr", "vec"];
        let mut detail = std::string::String::new();
        for (i, c) in RESUME_MISS.iter().enumerate() {
            let n = c.load(Ordering::Relaxed);
            if n != 0 {
                detail.push_str(&format!(" {}={}", names[i], n));
            }
        }
        log::info!("resume_same: hits={} miss:{}", RESUME_HITS.load(Ordering::Relaxed), detail);
    }
}

fn can_resume_same(
    shared: &abi::thread_context,
    before: &RosettaSyscallFrame,
    next_pc: u64,
    pstate: u64,
    fpsr: u32,
    fpcr: u32,
    tls: u64,
) -> bool {
    let miss = if shared.ptregs.pc != next_pc {
        0
    } else if shared.ptregs.sp != before.sp {
        1
    } else if shared.ptregs.pstate != pstate {
        2
    } else if shared.ptregs.regs[1..] != before.x[1..] {
        3
    } else if shared.tls != tls {
        4
    } else if shared.signo != 0 {
        5
    } else if shared.interrupt != 0 {
        6
    } else if shared.fpstate[..4] != fpsr.to_le_bytes() {
        7
    } else if shared.fpstate[4..8] != fpcr.to_le_bytes() {
        8
    } else if !before.v.iter().enumerate().all(|(index, vector)| shared.fpstate[8 + index * 16..8 + (index + 1) * 16] == *vector) {
        9
    } else {
        resume_stats(true, 0);
        return true;
    };
    resume_stats(false, miss);
    false
}
