//! Box64 唯一的 x86/x64 执行入口。Box64 的兼容层（装载器、wrapping、ABI、信号、线程）
//! 保持原样，Box64 的解释器与 dynarec 不参与构建；这里经 `/dev/xta64` 的执行映像
//! 运行 x86/x64，返回的事件按 Box64 解释器 `Run` 对同一事件的处理交回兼容层。

use crate::ffi;
use crate::ffi::box64::x64emu_s;
use crate::{bridges, execution, floating};
use asl_abi_shim::{
    EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, EXECUTION_VIEW_MODE_X86, EXECUTION_VIEW_ZERO_X87,
    EXECUTION_VIEW_ZERO_YMM, ExecutionEvent, ExecutionExit, ExecutionFloatingPoint,
    ExecutionSegments, ExecutionStateView,
};
use core::{
    cell::Cell,
    ffi::{c_int, c_void},
    ptr,
    sync::atomic::{AtomicI32, Ordering, compiler_fence},
};

/// 一次 Run 的执行状态。Box64 的信号处理器可以 `siglongjmp` 回 `EmuRun` 的 jmpbuf，
/// 从而跳过本次 `Run` 的 Rust 帧；因此这里只能放无析构的 POD 状态，不能加入需要
/// `Drop` 的字段。TLS 链的恢复与 Box64 原来的 C 实现一致。
#[repr(C)]
pub struct RunState {
    pub emu: *mut x64emu_s,
    pub jmpbuf: *const c_void,
    pub view: ExecutionStateView,
    pub segments: ExecutionSegments,
    pub floating: ExecutionFloatingPoint,
    pub floating_values_zero: bool,
    pub floating_live: ffi::box64::sig_atomic_t,
    pub outer: *mut RunState,
}

// Cell<*mut RunState> 与 Cell<bool> 无析构，const 初始化不注册析构器；信号处理器经 get/set
// 访问它们不会分配或加锁。
thread_local! {
    static CURRENT_RUN: Cell<*mut RunState> = const { Cell::new(ptr::null_mut()) };
    /// 本线程 `emu->ymm` 尚未被信号 ucontext / fork / 非简单包装改写；若 shim 编译过 256 位
    /// VEX/XSAVE，shim 会凭 `Frame.x64_features` 自动切回全拷，绝不丢失 YMM 状态。
    static YMM_CLEAN: Cell<bool> = const { Cell::new(true) };
}

pub(crate) fn mark_ymm_dirty() {
    YMM_CLEAN.set(false);
}

pub(crate) fn current_run() -> *mut RunState {
    CURRENT_RUN.get()
}

pub(crate) fn set_current_run(state: *mut RunState) {
    CURRENT_RUN.set(state);
}

pub(crate) fn with_current_run<R>(f: impl FnOnce(*mut RunState) -> R) -> R {
    f(CURRENT_RUN.get())
}

/// 在 `siglongjmp(jmpbuf, ..)` 跳过一个或多个 `run()` 栈帧前，将 `CURRENT_RUN`
/// 回退到最外层匹配该 `jmpbuf` 的 `RunState` 的 `outer`。若链表中不包含该
/// `jmpbuf`（例如 `signals.c` 内部局部 `SIG_JMPBUF`），则保持 `CURRENT_RUN` 不变。
pub(crate) fn unwind_to_jmpbuf(jmpbuf: *const c_void) {
    if jmpbuf.is_null() {
        return;
    }
    let mut cursor = CURRENT_RUN.get();
    let mut last_match: *mut RunState = ptr::null_mut();
    while !cursor.is_null() {
        // SAFETY: `CURRENT_RUN` 链上的节点均为当前线程仍在栈上的活动 `RunState`。
        let (node_jmpbuf, outer) = unsafe { ((*cursor).jmpbuf, (*cursor).outer) };
        if node_jmpbuf == jmpbuf {
            last_match = cursor;
        }
        cursor = outer;
    }
    if !last_match.is_null() {
        // SAFETY: `last_match` 来自上面的链表遍历，有效且仍在栈上。
        let restored = unsafe { (*last_match).outer };
        CURRENT_RUN.set(restored);
        compiler_fence(Ordering::SeqCst);
    }
}

#[inline]
unsafe fn any_ymm_nonzero(emu: *const x64emu_s) -> bool {
    // SAFETY: 调用方保证 `emu` 指向当前线程有效的 `x64emu_t`。
    unsafe { (*emu).ymm.iter().any(|reg| (reg.q[0] | reg.q[1]) != 0) }
}

/// Box64 的执行入口。
///
/// # Safety
///
/// `emu` 必须指向有效的 x64emu_t，并在整个调用期间保持有效；Box64 保证同一
/// x64emu_t 不会被并发执行。
pub unsafe fn run(emu: *mut x64emu_s, _step: c_int) -> c_int {
    // SAFETY: Box64 只在合法 x64emu_t 上调用 Run；进入后所有字段访问都按它的布局。
    unsafe {
        if (*emu).quit != 0 {
            return 0;
        }
        ffi::box64::CheckExec(emu, ffi::rip(emu) as usize);
        let enter = execution::entry();
        let mut current_emu = emu;
        let outer = CURRENT_RUN.get();
        if YMM_CLEAN.get() && any_ymm_nonzero(emu) {
            mark_ymm_dirty();
        }
        floating::mark_fpu_ld_dirty();
        let mut state = RunState {
            emu,
            jmpbuf: ptr::null(),
            view: ExecutionStateView::default(),
            segments: ExecutionSegments::default(),
            floating: empty_floating(),
            floating_values_zero: true,
            floating_live: 0,
            outer,
        };
        bind(&mut state, current_emu);
        CURRENT_RUN.set(&mut state);
        while (*current_emu).quit == 0 {
            let event = step_execution(enter, &mut state, current_emu);
            current_emu = handle_event(&mut state, current_emu, event);
        }
        CURRENT_RUN.set(state.outer);
        0
    }
}

/// 执行单步 shim 进入并在清除 `floating_live` 前完整导出浮点状态，供 `run` 与
/// `callback::dyna_call_slow` 共用，保证两条路径的信号同步顺序一致。
pub(crate) unsafe fn step_execution(
    enter: execution::Entry,
    state: &mut RunState,
    current_emu: *mut x64emu_s,
) -> ExecutionEvent {
    // SAFETY: 调用方保证 `current_emu` 与 `state` 有效且已完成绑定。
    unsafe {
        if ffi::single_step(current_emu) {
            fatal_single_step(current_emu);
        }
        // shim 只接收已物化的 RFLAGS。
        if (*current_emu).df != 0 {
            ffi::box64::UpdateFlags(current_emu);
        }
        let is_32bits = ffi::is_32bits(current_emu);
        if is_32bits {
            AtomicI32::from_ptr(ptr::addr_of_mut!(crate::exports::running32bits))
                .store(1, Ordering::Relaxed);
        }
        sync_segments_in(current_emu, &mut state.segments, is_32bits);
        let x87_zero = floating::import(
            current_emu,
            &mut state.floating,
            &mut state.floating_values_zero,
        );
        state.view.flags = view_flags(current_emu, x87_zero, is_32bits);
        // 从这里到导出完成，信号处理器先把公开的段与浮点状态导出到 emu。
        compiler_fence(Ordering::SeqCst);
        state.floating_live = 1;
        compiler_fence(Ordering::SeqCst);
        let event = enter(&state.view);
        sync_segments_out(current_emu, &state.segments);
        floating::export(
            current_emu,
            &state.floating,
            x87_zero,
            Some(&mut state.floating_values_zero),
        );
        compiler_fence(Ordering::SeqCst);
        state.floating_live = 0;
        compiler_fence(Ordering::SeqCst);
        event
    }
}

/// 分派一次 shim 退出事件并处理 `fork` 后的 `x64emu_t` 切换。
pub(crate) unsafe fn handle_event(
    state: &mut RunState,
    current_emu: *mut x64emu_s,
    event: ExecutionEvent,
) -> *mut x64emu_s {
    // SAFETY: 调用方保证 `current_emu` 有效且浮点状态已同步回 `emu`。
    unsafe {
        (*current_emu).old_ip = ffi::rip(current_emu) as usize;
        dispatch(current_emu, event);
        handle_fork(state, current_emu)
    }
}

unsafe fn handle_fork(state: &mut RunState, emu: *mut x64emu_s) -> *mut x64emu_s {
    // SAFETY: 调用方保证 `emu` 有效；`EmuFork` 是 Box64 公开分叉接口。
    unsafe {
        if (*emu).fork == 0 {
            return emu;
        }
        let forktype = (*emu).fork;
        (*emu).quit = 0;
        (*emu).fork = 0;
        let next = ffi::box64::EmuFork(emu.cast(), forktype).cast();
        mark_ymm_dirty();
        floating::mark_fpu_ld_dirty();
        bind(state, next);
        next
    }
}

pub(crate) unsafe fn sync_segments_in(
    emu: *mut x64emu_s,
    segments: &mut ExecutionSegments,
    is_32bits: bool,
) {
    // SAFETY: 调用方保证 `emu` 有效；32 位模式通过 `GetSegmentBaseEmu` 刷新 GDT/LDT 派生基址。
    unsafe {
        if is_32bits {
            ffi::box64::GetSegmentBaseEmu(emu, ffi::box64::_FS as c_int);
            ffi::box64::GetSegmentBaseEmu(emu, ffi::box64::_GS as c_int);
        }
        segments.fs = (*emu).segs_offs[ffi::box64::_FS as usize] as u64;
        segments.gs = (*emu).segs_offs[ffi::box64::_GS as usize] as u64;
        segments.selectors = (*emu).segs;
    }
}

pub(crate) unsafe fn sync_segments_out(emu: *mut x64emu_s, segments: &ExecutionSegments) {
    // SAFETY: 调用方保证 `emu` 有效；只写普通标量与定长数组字段，信号处理器可安全重入调用。
    unsafe {
        (*emu).segs_offs[ffi::box64::_FS as usize] = segments.fs as usize;
        (*emu).segs_offs[ffi::box64::_GS as usize] = segments.gs as usize;
        (*emu).segs = segments.selectors;
    }
}

pub(crate) fn empty_floating() -> ExecutionFloatingPoint {
    ExecutionFloatingPoint {
        status: 0,
        selectors: 0,
        mxcsr: 0,
        ip: 0,
        dp: 0,
        values: [[0; 16]; 8],
    }
}

pub(crate) unsafe fn view_flags(emu: *const x64emu_s, x87_zero: bool, is_32bits: bool) -> u64 {
    let mut flags = 0u64;
    if is_32bits {
        flags |= EXECUTION_VIEW_MODE_X86 | EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL;
    }
    // SAFETY: `emu` 有效；`sud_enabled` 仅由当前线程经 prctl 修改。
    if unsafe { (*emu).sud_enabled } != 0 {
        flags |= EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL;
    }
    if YMM_CLEAN.get() {
        flags |= EXECUTION_VIEW_ZERO_YMM;
    }
    if x87_zero {
        flags |= EXECUTION_VIEW_ZERO_X87;
    }
    flags
}

pub(crate) unsafe fn bind(state: &mut RunState, emu: *mut x64emu_s) {
    // SAFETY: `emu` 有效；公开寄存器视图直接指向 x64emu_t 的存储，布局由编译期断言核对。
    unsafe {
        state.emu = emu;
        state.jmpbuf = (*emu).jmpbuf.cast();
        state.view = ExecutionStateView {
            registers: ptr::addr_of!((*emu).regs) as u64,
            segments: ptr::addr_of_mut!(state.segments) as u64,
            floating_point: ptr::addr_of_mut!(state.floating) as u64,
            flags: 0,
            doorbell: 0,
        };
    }
}

unsafe fn dispatch(emu: *mut x64emu_s, event: ExecutionEvent) {
    // SAFETY: 事件由 shim 按契约产生；各处理函数属于 Box64 的公开执行接口。
    unsafe {
        let is_32bits = ffi::is_32bits(emu);
        let rip = || ffi::rip(emu) as usize as *mut c_void;
        match event.exit {
            ExecutionExit::Retry | ExecutionExit::Returned | ExecutionExit::NativeTarget => {}
            ExecutionExit::Syscall => {
                // x86_64 rt_sigreturn (15) 仅由 sa_restorer 桩在 Box64 `RunFunctionHandler`
                // (`quitonlongjmp == 2`) 中调用；Box64 已在 `my_sigactionhandler_oldcode` 恢复现场
                // 并依赖宿主内核 rt_sigreturn 返回，上游 x64syscall.c 透传宿主 __NR_rt_sigreturn 会崩溃。
                if !is_32bits
                    && (*emu).flags.quitonlongjmp() == 2
                    && ((*emu).regs[ffi::box64::_RAX as usize].q[0] as u32) == 15
                {
                    (*emu).quit = 1;
                } else {
                    ffi::box64::EmuX64Syscall(emu.cast());
                }
            }
            ExecutionExit::Breakpoint => {
                // R_RIP 已越过 0xCC；64 位 bridge 登记直调缓存，32 位交由 EmuInt3 -> x86Int3 处理。
                let mut address = ffi::rip(emu);
                if !is_32bits {
                    bridges::note_bridge(emu);
                }
                ffi::box64::EmuInt3(emu.cast(), ptr::addr_of_mut!(address).cast());
                if YMM_CLEAN.get() && any_ymm_nonzero(emu) {
                    mark_ymm_dirty();
                }
            }
            ExecutionExit::Interrupt => interrupt(emu, event.detail, is_32bits),
            ExecutionExit::SegmentLoad => {
                let load = asl_abi_shim::decode_segment_load(event.detail);
                let idx = usize::from(load.segment);
                (*emu).segs[idx] = load.selector;
                if load.selector == 0 {
                    (*emu).segs_offs[idx] = 0;
                } else if idx == ffi::box64::_FS as usize || idx == ffi::box64::_GS as usize {
                    ffi::box64::GetSegmentBaseEmu(emu, c_int::from(load.segment));
                }
                let advance = |val: u64, delta: u8| {
                    if is_32bits {
                        u64::from((val as u32).wrapping_add(u32::from(delta)))
                    } else {
                        val.wrapping_add(u64::from(delta))
                    }
                };
                ffi::set_rip(emu, advance(ffi::rip(emu), load.length));
                if load.pop_bytes != 0 {
                    let sp = &mut (*emu).regs[ffi::box64::_RSP as usize].q[0];
                    *sp = advance(*sp, load.pop_bytes);
                }
            }
            ExecutionExit::GeneralProtection => {
                ffi::box64::EmitSignal(emu, ffi::box64::X64_SIGSEGV as c_int, rip(), 0xbad0);
            }
            ExecutionExit::DivideError => {
                ffi::box64::EmitDiv0(emu, rip(), ffi::box64::FPE_INTDIV as c_int);
            }
            ExecutionExit::FloatingPoint => {
                ffi::box64::EmitSignal(
                    emu,
                    ffi::box64::X64_SIGFPE as c_int,
                    rip(),
                    event.detail as c_int,
                );
            }
            ExecutionExit::Unsupported => {
                ffi::box64::UnimpOpcode(emu, c_int::from(is_32bits));
                ffi::box64::EmitSignal(emu, ffi::box64::X64_SIGILL as c_int, rip(), 0);
            }
        }
    }
}

unsafe fn interrupt(emu: *mut x64emu_s, detail: u64, is_32bits: bool) {
    // SAFETY: 同 `dispatch`；INT 0x80/INT3 的 RIP/EIP 前进规则与 Box64 解释器一致。
    unsafe {
        let vector = (detail & 0xff) as c_int;
        let length = (detail >> 8) & 0xff;
        let advance = |pc: u64| {
            if is_32bits {
                u64::from((pc as u32).wrapping_add(length as u32))
            } else {
                pc.wrapping_add(length)
            }
        };
        if ffi::wine() != 0 && matches!(vector, 0x2d | 0x2c | 0x29) {
            ffi::box64::EmitInterruption(emu, vector, ffi::rip(emu) as usize as *mut c_void);
        } else if vector == 0x80 {
            ffi::set_rip(emu, advance(ffi::rip(emu)));
            // 32 位 sigreturn (119) / rt_sigreturn (173) 经 `RunFunctionHandler32` (`quitonlongjmp == 2`)
            // 调用；上游 `x86syscall_32.c` 注释掉了这两个调用并落入 `-ENOSYS` 而不置 `quit = 1`，
            // 会越过 `int 0x80` 踩踏后续字节。
            if is_32bits
                && (*emu).flags.quitonlongjmp() == 2
                && matches!(
                    (*emu).regs[ffi::box64::_RAX as usize].q[0] as u32,
                    119 | 173
                )
            {
                (*emu).quit = 1;
            } else {
                ffi::box64::EmuX86Syscall(emu.cast());
            }
        } else if vector == 0x03 {
            ffi::set_rip(emu, advance(ffi::rip(emu)));
            ffi::box64::EmitSignal(emu, ffi::box64::X64_SIGTRAP as c_int, ptr::null_mut(), 3);
        } else {
            ffi::box64::EmitInterruption(emu, vector, ffi::rip(emu) as usize as *mut c_void);
        }
    }
}

fn fatal_single_step(emu: *mut x64emu_s) -> ! {
    // SAFETY: 仅用于报告未实现的单步并终止；PrintfFtrace 与 abort 都可在此调用。
    unsafe {
        ffi::box64::PrintfFtrace(
            crate::ffi::LOG_NONE_PREFIX,
            c"xta64: RFLAGS.TF single-step is not implemented (RIP=%p)\n".as_ptr(),
            ffi::rip(emu) as usize as *const c_void,
        );
        libc::abort();
    }
}
