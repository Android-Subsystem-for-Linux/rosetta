//! Box64 信号处理器的包装。shim 交付信号前已写回公开状态，GPR 在 `x64emu_t`，
//! 段状态与 x87/MMX/MXCSR 可能还只在公开状态里（`RunState::floating_live`），
//! Box64 的处理器读写 emu 之前先导出。导出只读公开状态、只写 emu，被另一个信号
//! 打断后重做得到同样结果。Box64 的处理器可能 `siglongjmp` 回 `EmuRun`；包装的
//! 局部状态必须无需析构，导出完成后直接进入 C 处理器。

use crate::{ffi, floating, run};
use core::ffi::c_void;

/// # Safety
///
/// 由 Box64 的信号安装路径调用；`info` 与 `context` 是当前信号的有效指针。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn my_box64signalhandler(
    signal: i32,
    info: *mut ffi::signals::siginfo_t,
    context: *mut c_void,
) {
    synchronize();
    // SAFETY: 签名由 bindgen 从定义处（signals.c 改名后的处理器）生成。
    unsafe { ffi::signals::xta64_box64_signal_handler(signal, info, context) }
}

/// # Safety
///
/// 同 [`my_box64signalhandler`]。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn my_sigactionhandler(
    signal: i32,
    info: *mut ffi::signals::siginfo_t,
    context: *mut c_void,
) {
    synchronize();
    // SAFETY: 同 `my_box64signalhandler`。
    unsafe { ffi::signals::xta64_x64_signal_handler(signal, info, context) }
}

/// # Safety
///
/// 同 [`my_box64signalhandler`]，用于 Box32 的 32 位信号处理器（`signal32.c`）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn my32_sigactionhandler(
    signal: i32,
    info: *mut ffi::signal32::siginfo_t,
    context: *mut c_void,
) {
    synchronize();
    // SAFETY: 签名由 bindgen 从定义处（signal32.c 改名后的处理器）生成。
    unsafe { ffi::signal32::xta64_x86_signal_handler(signal, info, context) }
}

/// Box64 信号处理器在 `siglongjmp` 跳过内层 `Run` 栈帧前调用，按目标 `jmpbuf`
/// 回退本线程的 `CURRENT_RUN` 链，避免 `CURRENT_RUN` 悬空指向已销毁的栈帧。
///
/// # Safety
///
/// 仅由 `interop/signals.h` 的 `siglongjmp` 包装在真正跳转前调用。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xta64_before_siglongjmp(jmpbuf: *const c_void) {
    run::unwind_to_jmpbuf(jmpbuf);
}

fn synchronize() {
    run::with_current_run(|current| {
        // SAFETY: current 是本线程最内层 RunState；信号可在任意指令处到达，
        // 导出只使用公开状态和 x64emu_t 的普通字段。
        unsafe {
            if !current.is_null() && (*current).floating_live != 0 {
                run::sync_segments_out((*current).emu, &(*current).segments);
                floating::export((*current).emu, &(*current).floating, false, None);
            }
        }
    });
    // 信号处理器（ucontext）可能改写 emu->ymm 或 emu->fpu_ld，保守退出跳过快速路径。
    run::mark_ymm_dirty();
    floating::mark_fpu_ld_dirty();
}
