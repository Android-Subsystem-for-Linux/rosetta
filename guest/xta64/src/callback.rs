//! Box64 反向回调（`DynaCall`）直通入口：A64 包装库回调 x64 函数（如 `qsort` 比较器）
//! 时跳过 `EmuRun`/`SigSetJmp`/`PushExit`，直接经 `/dev/shim` 的 `EXECUTION_CALL` 压入
//! 哨兵返回地址切入 x64，命中 `EXECUTION_CALLBACK_RETURN` 后纯汇编快返。
//! 特殊标志（`quitonlongjmp`/`need_jmpbuf`/非空 x87 栈等）原样委托 Box64 `xta64_dyna_call`。

use crate::ffi;
use crate::ffi::box64::{x64emu_s, x64flags_t};
use crate::{execution, floating, run};
use core::{
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::{Ordering, compiler_fence},
};
use shim_abi::{ExecutionEvent, ExecutionExit, ExecutionStateView};

const TAGS_ALL_EMPTY: u16 = 0xffff;

#[derive(Clone, Copy)]
struct SavedCaller {
    rsp: u64,
    rbx: u64,
    rdi: u64,
    rsi: u64,
    rbp: u64,
    rip: u64,
    eflags: x64flags_t,
}

/// 拦截 Box64 `DynaCall(emu, addr, no_alt)`。
///
/// # Safety
///
/// `emu` 必须指向有效的 `x64emu_t`，并在整个回调期间保持有效。
pub unsafe fn dyna_call(emu: *mut x64emu_s, addr: usize, no_alt: c_int) {
    // SAFETY: 调用方保证 `emu` 有效；不满足快路径前提时直接转交原始 C 实现。
    unsafe {
        if (*emu).quit != 0
            || (*emu).flags.quitonlongjmp() != 0
            || (*emu).flags.need_jmpbuf() != 0
            || (*emu).jmpbuf.is_null()
            || ffi::single_step(emu)
            || (*emu).df != 0
            || ((*emu).fpu_tags as u16) != TAGS_ALL_EMPTY
            || (*emu).fork != 0
        {
            ffi::dynarec::xta64_dyna_call(emu.cast(), addr, no_alt);
            return;
        }
        let target = if no_alt == 0 {
            ffi::box64::getAlternate(addr as *mut c_void) as usize
        } else {
            addr
        };
        let saved = save_caller(emu);
        let mut state = run::RunState {
            emu,
            jmpbuf: ptr::null(),
            view: ExecutionStateView::default(),
            floating: run::empty_floating(),
            floating_live: 0,
            outer: run::current_run(),
        };
        run::bind(&mut state, emu);
        floating::import(emu, &mut state.floating);
        let init_status = state.floating.status;
        let init_mxcsr = state.floating.mxcsr;
        run::set_current_run(&mut state);
        compiler_fence(Ordering::SeqCst);
        state.floating_live = 1;
        compiler_fence(Ordering::SeqCst);

        let event = execution::call()(target as u64, &state.view);
        if event.exit == ExecutionExit::Returned {
            compiler_fence(Ordering::SeqCst);
            state.floating_live = 0;
            compiler_fence(Ordering::SeqCst);
            run::set_current_run(state.outer);
            sync_returned_floating(emu, &state.floating, init_status, init_mxcsr);
            // 无条件恢复 7 个外层寄存器，避免回调内 bridge/syscall 更新过 R_RSP/R_RIP。
            restore_caller(emu, saved);
            return;
        }
        dyna_call_slow(emu, &mut state, event, saved);
    }
}

unsafe fn dyna_call_slow(
    emu: *mut x64emu_s,
    state: &mut run::RunState,
    first_event: ExecutionEvent,
    saved: SavedCaller,
) {
    // SAFETY: 哨兵返回地址已由 `EXECUTION_CALL` 压入 x64 栈；按 `Run` 同一循环跑至
    // `Returned` 或 `quit != 0`，退出清理与原始 `DynaCall` 一致。
    unsafe {
        let mut current_emu = emu;
        floating::export(current_emu, &state.floating);
        compiler_fence(Ordering::SeqCst);
        state.floating_live = 0;
        compiler_fence(Ordering::SeqCst);
        (*current_emu).old_ip = ffi::rip(current_emu) as usize;
        run::dispatch(current_emu, first_event);
        current_emu = run::handle_fork(state, current_emu);
        let enter = execution::entry();
        while (*current_emu).quit == 0 {
            if ffi::single_step(current_emu) {
                run::fatal_single_step(current_emu);
            }
            if (*current_emu).df != 0 {
                ffi::box64::UpdateFlags(current_emu);
            }
            floating::import(current_emu, &mut state.floating);
            state.view.flags = run::view_flags(current_emu);
            compiler_fence(Ordering::SeqCst);
            state.floating_live = 1;
            compiler_fence(Ordering::SeqCst);
            let event = enter(&state.view);
            floating::export(current_emu, &state.floating);
            compiler_fence(Ordering::SeqCst);
            state.floating_live = 0;
            compiler_fence(Ordering::SeqCst);
            if event.exit == ExecutionExit::Returned {
                break;
            }
            (*current_emu).old_ip = ffi::rip(current_emu) as usize;
            run::dispatch(current_emu, event);
            current_emu = run::handle_fork(state, current_emu);
        }
        (*current_emu).quit = 0;
        (*current_emu).df = 0;
        run::set_current_run(state.outer);
        if (*current_emu).flags.quitonlongjmp() != 0 && (*current_emu).flags.longjmp() != 0 {
            if (*current_emu).flags.quitonlongjmp() == 1 {
                (*current_emu).flags.set_longjmp(0);
            }
        } else {
            restore_caller(current_emu, saved);
        }
    }
}

unsafe fn sync_returned_floating(
    emu: *mut x64emu_s,
    floating_state: &shim_abi::ExecutionFloatingPoint,
    init_status: u64,
    init_mxcsr: u32,
) {
    // SAFETY: `emu` 有效；FTW 非空（例如 long double 返回）时导出完整 x87 栈。
    unsafe {
        let tags = (floating_state.status >> 32) as u16;
        if tags != TAGS_ALL_EMPTY {
            floating::export(emu, floating_state);
            return;
        }
        if floating_state.status != init_status {
            (*emu).cw.x16 = floating_state.status as u16;
            (*emu).sw.x16 = (floating_state.status >> 16) as u16;
            (*emu).top = ((floating_state.status >> 27) & 7) as u32;
        }
        if floating_state.mxcsr != init_mxcsr {
            (*emu).mxcsr.x32 = floating_state.mxcsr;
        }
    }
}

unsafe fn save_caller(emu: *mut x64emu_s) -> SavedCaller {
    // SAFETY: `emu` 有效，各寄存器索引由 Box64 `regs.h` 绑定生成。
    unsafe {
        SavedCaller {
            rsp: (*emu).regs[ffi::box64::_RSP as usize].q[0],
            rbx: (*emu).regs[ffi::box64::_RBX as usize].q[0],
            rdi: (*emu).regs[ffi::box64::_RDI as usize].q[0],
            rsi: (*emu).regs[ffi::box64::_RSI as usize].q[0],
            rbp: (*emu).regs[ffi::box64::_RBP as usize].q[0],
            rip: ffi::rip(emu),
            eflags: (*emu).eflags,
        }
    }
}

unsafe fn restore_caller(emu: *mut x64emu_s, saved: SavedCaller) {
    // SAFETY: 同 `save_caller`。
    unsafe {
        (*emu).eflags = saved.eflags;
        (*emu).regs[ffi::box64::_RBX as usize].q[0] = saved.rbx;
        (*emu).regs[ffi::box64::_RDI as usize].q[0] = saved.rdi;
        (*emu).regs[ffi::box64::_RSI as usize].q[0] = saved.rsi;
        (*emu).regs[ffi::box64::_RBP as usize].q[0] = saved.rbp;
        (*emu).regs[ffi::box64::_RSP as usize].q[0] = saved.rsp;
        ffi::set_rip(emu, saved.rip);
    }
}
