//! Gum 异常入口:客体故障点回译为 systrap 上行帧。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::Ordering,
};

use super::{NZCV_MASK, WorkerRuntime, fatal};
use super::thread::{current_thread, registered_thread};
use crate::{
    binding::fault_sites::{self, FaultKind},
    cbinding::{gum, ndk_signals as ndk},
    guest_memory,
    guest_memory::logical_address,
};
use crate::cbinding::sysmsg as abi;

const GUM_EXCEPTION_BREAKPOINT: u32 = 7; // GumExceptionType 公开枚举值(钉 Frida 17.17.0)。

pub(super) fn can_fetch_first_instruction(host_pc: u64) -> bool {
    // 只在完整现场入口探测首条指令。跨进程读接口在页面不可读或空
    // memfd 越界时返回错误，不让 Gum 的解码器先触发无法回译的信号。
    let mut instruction = 0u32;
    let local = libc::iovec {
        iov_base: ptr::addr_of_mut!(instruction).cast(),
        iov_len: 4,
    };
    let remote = libc::iovec {
        iov_base: host_pc as usize as *mut c_void,
        iov_len: 4,
    };
    let pid = crate::sys::raw_syscall(libc::SYS_getpid as u64, [0; 6]);
    crate::sys::raw_syscall(
        libc::SYS_process_vm_readv as u64,
        [
            pid as u64,
            ptr::addr_of!(local) as u64,
            1,
            ptr::addr_of!(remote) as u64,
            1,
            0,
        ],
    ) == 4
}

extern "C" fn fault_resume() -> ! {
    let thread = current_thread();
    let stalker = thread.worker.stalker();
    stalker.unfollow_current();
    let next = match thread
        .worker
        .queue
        .wait_next(thread.systrap_thread_id, &thread.worker.stop)
    {
        Ok(Some(next)) => next,
        _ => fatal(),
    };
    if !stalker.follow_current() {
        fatal();
    }
    thread.worker.enter(thread, next)
}

pub(super) unsafe extern "C" fn on_guest_exception(
    details: *mut gum::GumExceptionDetails,
    user: *mut c_void,
) -> i32 {
    if details.is_null() || user.is_null() {
        return 0;
    }
    let details = unsafe { &mut *details };
    let tid = crate::sys::raw_syscall(libc::SYS_gettid as u64, [0; 6]) as i32;
    let Some(thread) = registered_thread(tid) else {
        return 0;
    };
    if !ptr::eq(thread.worker, unsafe { &*user.cast::<WorkerRuntime>() }) {
        return 0;
    }
    let code_target = if details.type_ == GUM_EXCEPTION_BREAKPOINT {
        thread.code_fault_target.swap(u64::MAX, Ordering::AcqRel)
    } else {
        u64::MAX
    };
    let site = if code_target == u64::MAX {
        match fault_sites::lookup(details.context.pc) {
            Some(site) => Some(site),
            None => return 0,
        }
    } else {
        None
    };
    let Some(current) = thread.current.get() else {
        return 0;
    };
    if details.native_context.is_null()
        || thread.logical_sp_slot.is_null()
        || thread.guest_tls_slot.is_null()
        || thread.bad_guest_address_slot.is_null()
    {
        return 0;
    }
    let fault_addr = if code_target != u64::MAX {
        code_target
    } else {
        match site.unwrap().kind {
            FaultKind::Memory { .. } => {
                // 临时诊断(P0):宿主故障地址与基址原值。
                let host = details.memory.address as u64;
                log::info!("diag.fault host={:#x} hpc={:#x} base={:#x}",
                    host, details.context.pc, crate::guest_memory::host_bounds().map(|b| b.0).unwrap_or(0));
                match logical_address(host) {
                    Some(address) => address,
                    None => return 0,
                }
            }
            FaultKind::Bounds { .. } => unsafe {
                ptr::read_volatile(thread.bad_guest_address_slot)
            },
            FaultKind::Unsupported => site.unwrap().source_pc,
            FaultKind::Code => site.unwrap().source_pc,
        }
    };
    let uc = unsafe { &*details.native_context.cast::<ndk::ucontext_t>() };
    let fp = uc
        .uc_mcontext
        .__reserved
        .as_ptr()
        .cast::<ndk::fpsimd_context>();
    if unsafe { (*fp).head.magic } != ndk::FPSIMD_MAGIC
        || unsafe { (*fp).head.size } as usize != core::mem::size_of::<ndk::fpsimd_context>()
    {
        return 0;
    }
    let shared = unsafe { &mut *current.as_ptr() };
    for index in 0..29 {
        shared.ptregs.regs[index] = details.context.x[index];
    }
    shared.ptregs.regs[29] = details.context.fp;
    shared.ptregs.regs[30] = details.context.lr;
    if let Some(fault_sites::FaultSite {
        kind:
            FaultKind::Memory {
                scratch_a,
                scratch_b,
                scratch_c,
                ..
            },
        ..
    }) = site
    {
        let saved = details.context.sp as *const u64;
        shared.ptregs.regs[scratch_a] = unsafe { ptr::read_volatile(saved) };
        shared.ptregs.regs[scratch_b] = unsafe { ptr::read_volatile(saved.add(1)) };
        if scratch_c != 31 {
            shared.ptregs.regs[scratch_c] = unsafe { ptr::read_volatile(saved.add(2)) };
        }
    }
    shared.ptregs.sp = unsafe { ptr::read_volatile(thread.logical_sp_slot) };
    shared.ptregs.pc = site.map_or(code_target, |site| site.source_pc);
    // Gum 的 Linux ARM64 ucontext 解析目前把 context.nzcv 固定为零。
    // 同步故障时以内核信号帧中的 PSTATE 为准，保留客体故障点的条件码。
    shared.ptregs.pstate =
        (shared.ptregs.pstate & !NZCV_MASK) | (uc.uc_mcontext.pstate & NZCV_MASK);
    shared.fpstate_changed = 1;
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::addr_of!((*fp).fpsr).cast::<u8>(),
            shared.fpstate.as_mut_ptr(),
            8 + 32 * 16,
        );
    }
    shared.tls = unsafe { ptr::read_volatile(thread.guest_tls_slot) };
    let unsupported = site.is_some_and(|site| matches!(site.kind, FaultKind::Unsupported));
    let signal = if unsupported {
        libc::SIGILL
    } else {
        libc::SIGSEGV
    };
    shared.siginfo = unsafe { core::mem::zeroed() };
    unsafe {
        let common = &mut shared.siginfo.__bindgen_anon_1.__bindgen_anon_1;
        common.si_signo = signal;
        common.si_code = crate::consts::SEGV_MAPERR;
        common._sifields._sigfault._addr = fault_addr as *mut c_void;
    }
    shared.signo = i64::from(signal);
    shared.err = if let Some(site) = site {
        match site.kind {
            FaultKind::Memory { write, .. } | FaultKind::Bounds { write } => {
                crate::consts::ESR_DATA_ABORT | if write { crate::consts::ESR_WRITE } else { 0 }
            }
            FaultKind::Unsupported => 0,
            FaultKind::Code => crate::consts::ESR_INSN_ABORT,
        }
    } else {
        crate::consts::ESR_INSN_ABORT
    };
    if thread
        .worker
        .queue
        .complete(
            &current,
            thread.systrap_thread_id,
            abi::context_state_CONTEXT_STATE_FAULT,
        )
        .is_err()
    {
        return 0;
    }
    details.context.pc = fault_resume as *const () as u64;
    details.context.sp = thread._native_stack.top;
    details.context.x[18] = thread.host_x18;
    1
}

pub(super) unsafe extern "C" fn on_code_mapping_fault(
    source: u64,
    target: u64,
    _data: *mut c_void,
) {
    let thread = current_thread();
    thread.code_fault_source.store(source, Ordering::Release);
    thread.code_fault_target.store(target, Ordering::Release);
}

pub(super) unsafe extern "C" fn validate_guest_code(
    native_target: u64,
    user: *mut c_void,
) -> i32 {
    if user.is_null() || guest_memory::logical_address(native_target).is_none() {
        return 0;
    }
    let worker = unsafe { &*user.cast::<WorkerRuntime>() };
    i32::from(
        worker.stalker().is_registered_code(native_target)
            && can_fetch_first_instruction(native_target),
    )
}
