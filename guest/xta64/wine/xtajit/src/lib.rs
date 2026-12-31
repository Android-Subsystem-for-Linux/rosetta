#![no_std]

use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ISA_X86, EXECUTION_SEG_CS, EXECUTION_SEG_FS, EXECUTION_SEG_SS,
    EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL, EXECUTION_VIEW_MODE_X86, ExecutionConfig,
    ExecutionEvent, ExecutionExit, ExecutionStateView, decode_segment_load,
};
use core::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use xta64_wine::{
    abi::{
        Arm64NtContext, CONTEXT_I386_FULL_EXT, CURRENT_PROCESS, ExceptionPointers, ExceptionRecord,
        MEM_COMMIT, STATUS_ACCESS_VIOLATION, STATUS_INVALID_PARAMETER, STATUS_NO_MEMORY,
        STATUS_SUCCESS, STATUS_UNSUCCESSFUL, SystemCpuInformation, TEB_TLS_SLOTS_OFFSET,
        TEB_WOW_TEB_OFFSET, THREAD_BASIC_INFORMATION_CLASS, THREAD_WOW64_CONTEXT,
        ThreadBasicInformation, WOW64_CPUFLAGS_SOFTWARE, WOW64_CPURESERVED_FLAG_RESET_STATE,
        WOW64_TLS_CPURESERVED, WOW64_TLS_EMU, WOW64_TLS_ENTRY_CONTEXT, WOW64_TLS_WOW64INFO,
        Wow64Context, Wow64CpuReserved, Wow64Info, Wow64ThreadState,
    },
    convert::{
        is_processor_feature_present, state_to_wow64_context, update_processor_information,
        with_paired_suspend, wow64_context_to_state,
    },
    env,
    exception::{
        WOW64_RAISE_USE_RECORD, Wow64ExceptionPlan, is_invalid_wow64_ss_selector,
        reconcile_wow64_retry_context, wow64_exception_plan, wow64_ss_fault_rollback,
    },
    ffi, xta64,
};

type EnterFn = unsafe extern "C" fn(*const ExecutionStateView) -> ExecutionEvent;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static BOP_PAGE: AtomicUsize = AtomicUsize::new(0);
static DISABLE_AVX: AtomicBool = AtomicBool::new(false);

const BOP_OFFSET: usize = 0x00;
const UNIX_OFFSET: usize = 0x10;
const WOW64_VIEW_FLAGS: u64 = EXECUTION_VIEW_MODE_X86 | EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL;

core::arch::global_asm!(
    include_str!("../../core/asm/chkstk_macro.S"),
    include_str!("../asm/chkstk_arm64.S"),
);

#[inline(always)]
unsafe fn tls_slot_ptr(slot: usize) -> *mut *mut c_void {
    let teb = xta64::current_teb();
    // SAFETY: Wine/Windows 64 位 TEB 的 `TlsSlots[0..64]` 位于固定偏移 `0x1480`。
    unsafe {
        teb.add(TEB_TLS_SLOTS_OFFSET)
            .cast::<*mut c_void>()
            .add(slot)
    }
}

#[inline(always)]
unsafe fn current_cpu_reserved() -> *mut Wow64CpuReserved {
    // SAFETY: `WOW64_TLS_CPURESERVED`（slot 1）由 Wine `wow64.dll` 分配并持有。
    unsafe { tls_slot_ptr(WOW64_TLS_CPURESERVED).read().cast() }
}

#[inline(always)]
unsafe fn cpu_context(cpu: *mut Wow64CpuReserved) -> *mut Wow64Context {
    // SAFETY: Wine/Windows 将 `WOW64_CONTEXT` 紧邻存放于 `WOW64_CPURESERVED` 之后（+4 B）。
    unsafe { cpu.add(1).cast() }
}

#[inline(always)]
unsafe fn calculate_wow64_fs() -> u64 {
    let teb = xta64::current_teb();
    // SAFETY: `TEB + 0x180c` 为有符号 `WowTebOffset`，指向 32 位 TEB32。
    unsafe {
        let offset = teb.add(TEB_WOW_TEB_OFFSET).cast::<i32>().read();
        teb.offset(offset as isize) as u64
    }
}

#[inline(always)]
unsafe fn sync_fs_base(state: &mut Wow64ThreadState, seg_fs: u32) {
    // SAFETY: 非零段选择子指向当前线程 TEB32。
    state.segments.fs = if seg_fs == 0 {
        0
    } else {
        unsafe { calculate_wow64_fs() }
    };
}

#[inline(always)]
unsafe fn pop_u32(state: &mut Wow64ThreadState) -> u32 {
    let esp = state.registers.gpr[4] as u32;
    state.registers.gpr[4] = u64::from(esp.wrapping_add(4));
    // SAFETY: 客体 x86 栈指针位于有效 32 位地址空间内。
    unsafe { (esp as usize as *const u32).read_unaligned() }
}

unsafe fn handle_bop_or_unix_call(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    expected_ctx: &mut Wow64Context,
    entry_ctx_ptr: *mut c_void,
    is_unix_call: bool,
) {
    // SAFETY: `cpu` 指向 Wine 当前线程 `WOW64_CPURESERVED`，后接 `WOW64_CONTEXT`；
    // 调用后显式恢复本帧 `WOW64_TLS_ENTRY_CONTEXT`，防止嵌套用户回调/APC 留下悬空指针。
    unsafe {
        let ctx = cpu_context(cpu);
        let service_id = state.registers.gpr[0] as u32;
        state.registers.pc = u64::from(pop_u32(state));
        state_to_wow64_context(state, &mut *ctx);
        (*cpu).flags = 0;

        let status = if is_unix_call {
            let handle_lo = u64::from(pop_u32(state));
            let handle_hi = u64::from(pop_u32(state));
            let code = pop_u32(state);
            let args = pop_u32(state);
            (*ctx).esp = state.registers.gpr[4] as u32;
            let slot = ptr::read_volatile(ptr::addr_of!(ffi::__imp___wine_unix_call_dispatcher));
            match (!slot.is_null())
                .then(|| ptr::read_volatile(slot))
                .flatten()
            {
                Some(f) => f(
                    handle_lo | (handle_hi << 32),
                    code,
                    args as usize as *mut c_void,
                ),
                None => STATUS_UNSUCCESSFUL,
            }
        } else {
            ffi::Wow64SystemServiceEx(service_id, (*ctx).esp.wrapping_add(4) as usize as *mut u32)
        };
        tls_slot_ptr(WOW64_TLS_ENTRY_CONTEXT).write(entry_ctx_ptr);

        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        let reset = ((*cpu).flags & WOW64_CPURESERVED_FLAG_RESET_STATE) != 0;
        (*cpu).flags &= !WOW64_CPURESERVED_FLAG_RESET_STATE;
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        let post_ctx = *ctx;
        // `NtContinue` 与 `NtSetContextThread(GetCurrentThread)` 置 RESET_STATE 时全量重载（含
        // `ctx.eax`）；常规返回同样从本帧 `post_ctx` 全量重载以还原被嵌套回调/APC 复用的状态，
        // 仅在未置位时覆盖返回值为 `status`。
        wow64_context_to_state(&post_ctx, state);
        sync_fs_base(state, post_ctx.seg_fs);
        if !reset {
            state.registers.gpr[0] = u64::from(status as u32);
        }
        *expected_ctx = post_ctx;
    }
}

unsafe fn raise_wow64_record(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    expected_ctx: &mut Wow64Context,
    entry_ctx_ptr: *mut c_void,
    code: i32,
    eip: u32,
    mut rec: ExceptionRecord,
) {
    // SAFETY: 同步寄存器至 `WOW64_CONTEXT` 后按 Wine 11.16 `Wow64RaiseException(code, rec)` 协议
    // 传递 x86 中断向量号（或 `-1` 搭配预填 `*rec`），恢复本帧 TLS 并重载修改后的 `WOW64_CONTEXT`。
    unsafe {
        let ctx = cpu_context(cpu);
        state.registers.pc = u64::from(eip);
        state_to_wow64_context(state, &mut *ctx);
        (*cpu).flags = 0;
        let _ = ffi::Wow64RaiseException(code, ptr::addr_of_mut!(rec).cast());
        tls_slot_ptr(WOW64_TLS_ENTRY_CONTEXT).write(entry_ctx_ptr);
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        (*cpu).flags &= !WOW64_CPURESERVED_FLAG_RESET_STATE;
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        let post_ctx = *ctx;
        wow64_context_to_state(&post_ctx, state);
        sync_fs_base(state, post_ctx.seg_fs);
        *expected_ctx = post_ctx;
    }
}

unsafe fn raise_wow64_exception(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    expected_ctx: &mut Wow64Context,
    entry_ctx_ptr: *mut c_void,
    plan: Wow64ExceptionPlan,
) {
    let mut rec = ExceptionRecord::default();
    if plan.code == WOW64_RAISE_USE_RECORD {
        rec.exception_code = plan.ntstatus;
        rec.exception_address = plan.eip as usize as *mut c_void;
    }
    // SAFETY: 透传给 `raise_wow64_record` 投递异常并恢复本帧上下文。
    unsafe {
        raise_wow64_record(
            state,
            cpu,
            expected_ctx,
            entry_ctx_ptr,
            plan.code,
            plan.eip,
            rec,
        );
    }
}

unsafe fn handle_segment_load(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    expected_ctx: &mut Wow64Context,
    entry_ctx_ptr: *mut c_void,
    detail: u64,
) {
    let (seg, sel) = decode_segment_load(detail);
    if seg == EXECUTION_SEG_SS
        && is_invalid_wow64_ss_selector(sel, state.segments.selectors[EXECUTION_SEG_CS as usize])
    {
        let next_pc = state.registers.pc as u32;
        let mut prev = [0u8; 3];
        let mut count = 0usize;
        for offset in (1u32..=3).rev() {
            if let Some(addr) = next_pc.checked_sub(offset) {
                let mut byte = 0u8;
                // SAFETY: `read_current_mem` 经 `NtReadVirtualMemory` 读取当前进程指令字节，绝不裸解引用。
                if unsafe { read_current_mem(u64::from(addr), &mut byte) } {
                    prev[count] = byte;
                    count += 1;
                } else {
                    count = 0;
                }
            }
        }
        let rollback =
            wow64_ss_fault_rollback(next_pc, state.registers.gpr[4] as u32, &prev[..count]);
        state.registers.gpr[4] = u64::from(rollback.rollback_esp);
        // `shim`（`runtime/execution.rs:357`）退出前已把 `selectors[SS]` 覆写为非法选择子，
        // 须恢复故障前 `*ctx` 中的合法 `seg_ss`（如 `0x2b`），避免 Wine `dlls/wow64/syscall.c:242`
        // 误判 16 位栈而访问 `SystemReserved1[0] == 0` 引发无限嵌套 `SIGSEGV`。
        // SAFETY: `cpu` 指向当前线程有效的 `WOW64_CPURESERVED`，其后紧邻合法 `WOW64_CONTEXT`。
        state.segments.selectors[EXECUTION_SEG_SS as usize] =
            unsafe { (*cpu_context(cpu)).seg_ss as u16 };
        let mut rec = ExceptionRecord::default();
        rec.exception_code = STATUS_ACCESS_VIOLATION;
        rec.exception_address = rollback.fault_eip as usize as *mut c_void;
        rec.number_parameters = 2;
        rec.exception_information[1] = 0xffff_ffff;
        // SAFETY: 对齐 Windows x86 / Wine `exception.c:568`，非法 `SS` 经 `-1` 抛 `STATUS_ACCESS_VIOLATION` (`[0, 0xffffffff]`)。
        unsafe {
            raise_wow64_record(
                state,
                cpu,
                expected_ctx,
                entry_ctx_ptr,
                WOW64_RAISE_USE_RECORD,
                rollback.fault_eip,
                rec,
            );
        }
        return;
    }
    state.segments.selectors[seg as usize] = sel;
    if seg == EXECUTION_SEG_SS {
        // SAFETY: 同步最新合法 `SS` 选择子至 `WOW64_CONTEXT`，确保后续拒绝非法 `SS` 时回退值准确。
        unsafe { (*cpu_context(cpu)).seg_ss = u32::from(sel) };
        expected_ctx.seg_ss = u32::from(sel);
    }
    if seg == EXECUTION_SEG_FS {
        // SAFETY: 当前线程 TEB 与 `Wow64ThreadState` 有效。
        unsafe { sync_fs_base(state, u32::from(sel)) };
    }
}

// ============================================================================
// Wine WoW64 23 导出（含 Wine 11 BTCpuSuspendLocalThread，逐项对齐 dlls/wow64/syscall.c）
// ============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessInit() -> i32 {
    if IMAGE_BASE.load(Ordering::Acquire) != 0 {
        return STATUS_SUCCESS;
    }
    const INT2E_RET: [u8; 3] = [0xCD, 0x2E, 0xC3];
    // SAFETY: 解析 PEB 环境变量、在 <4 GiB 分配 1 页写入 `bopcode`/`unxcode`（`CD 2E C3`），并映射 `/dev/xta64` x86 映像。
    unsafe {
        let Ok(runtime_cfg) = env::read_process_config() else {
            return STATUS_INVALID_PARAMETER;
        };
        DISABLE_AVX.store(runtime_cfg.disable_avx, Ordering::Release);
        let page = match xta64::alloc_rx_stub_page(
            0x7fff_ffff,
            &[(BOP_OFFSET, &INT2E_RET), (UNIX_OFFSET, &INT2E_RET)],
        ) {
            Ok(p) if (p as usize) < (1usize << 32) => p,
            Ok(p) => {
                xta64::free_page(p);
                return STATUS_NO_MEMORY;
            }
            Err(status) => return status,
        };
        let exec_cfg = ExecutionConfig {
            isa: EXECUTION_ISA_X86,
            tso_mode: runtime_cfg.tso_mode as u8,
            cpu_features: runtime_cfg.cpu_features(),
            ..ExecutionConfig::default()
        };
        let Ok(base) = xta64::open_prepare_map(&exec_cfg) else {
            xta64::free_page(page);
            return STATUS_UNSUCCESSFUL;
        };
        BOP_PAGE.store(page as usize, Ordering::Release);
        IMAGE_BASE.store(base, Ordering::Release);
        // 对齐 Wine 11.16 `dlls/wow64/syscall.c:252,1004,1050` 与 `wow64cpu/cpu.c:322`：
        // 声明软件 CPU 仿真标志，启用 WoW64 断点 Eip 校正与跨进程 SMC 工作队列。
        let wow64info = tls_slot_ptr(WOW64_TLS_WOW64INFO).read().cast::<Wow64Info>();
        if !wow64info.is_null() {
            (*wow64info).cpu_flags |= WOW64_CPUFLAGS_SOFTWARE;
        }
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessTerm(handle: *mut c_void, after: i32, _status: i32) {
    if after == 0 || !xta64::is_current_process(handle) {
        return;
    }
    let base = IMAGE_BASE.swap(0, Ordering::AcqRel);
    if base != 0 {
        // SAFETY: 当前进程终止后置回调，不再有线程执行该映像。
        unsafe { xta64::unmap_image(base) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuThreadInit() -> i32 {
    // SAFETY: 分配线程私有 `Wow64ThreadState` 存于 `WOW64_TLS_EMU`，绝不覆盖 `WOW64_TLS_CPURESERVED`。
    unsafe {
        if !tls_slot_ptr(WOW64_TLS_EMU).read().is_null() {
            return STATUS_SUCCESS;
        }
        let base = match xta64::alloc_rw_page(0) {
            Ok(page) => page,
            Err(status) => return status,
        };
        (*base.cast::<Wow64ThreadState>()).init(WOW64_VIEW_FLAGS);
        tls_slot_ptr(WOW64_TLS_EMU).write(base);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuThreadTerm(handle: *mut c_void, _exit_code: i32) {
    if !xta64::is_current_thread(handle) {
        return;
    }
    // SAFETY: 仅在终止当前线程时释放自身 `WOW64_TLS_EMU` 关联页。
    unsafe {
        let slot = tls_slot_ptr(WOW64_TLS_EMU);
        let base = slot.read();
        slot.write(ptr::null_mut());
        xta64::free_page(base);
    }
}

unsafe fn dispatch_wow64_exit(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    ctx: *mut Wow64Context,
    expected_ctx: &mut Wow64Context,
    entry_ctx_ptr: *mut c_void,
    bopcode: u64,
    unxcode: u64,
    event: ExecutionEvent,
) {
    let pc = state.registers.pc as u32;
    // SAFETY: 由 `BTCpuSimulate` 传入当前线程有效的 `cpu`/`ctx`/`entry_ctx_ptr`。
    unsafe {
        match event.exit {
            ExecutionExit::Retry | ExecutionExit::Returned | ExecutionExit::NativeTarget => {
                if reconcile_wow64_retry_context(&mut *cpu, &mut *ctx, expected_ctx, state, true) {
                    sync_fs_base(state, expected_ctx.seg_fs);
                }
            }
            ExecutionExit::SegmentLoad => {
                handle_segment_load(state, cpu, expected_ctx, entry_ctx_ptr, event.detail);
            }
            ExecutionExit::Interrupt => {
                let vector = (event.detail & 0xff) as u8;
                if vector == 0x2e && state.registers.pc == bopcode {
                    handle_bop_or_unix_call(state, cpu, expected_ctx, entry_ctx_ptr, false);
                } else if vector == 0x2e && state.registers.pc == unxcode {
                    handle_bop_or_unix_call(state, cpu, expected_ctx, entry_ctx_ptr, true);
                } else {
                    let plan = wow64_exception_plan(
                        event.exit,
                        event.detail,
                        pc,
                        state.floating_point.status,
                    );
                    raise_wow64_exception(state, cpu, expected_ctx, entry_ctx_ptr, plan);
                }
            }
            ExecutionExit::Breakpoint
            | ExecutionExit::DivideError
            | ExecutionExit::FloatingPoint
            | ExecutionExit::GeneralProtection
            | ExecutionExit::Unsupported
            | ExecutionExit::Syscall => {
                let plan =
                    wow64_exception_plan(event.exit, event.detail, pc, state.floating_point.status);
                raise_wow64_exception(state, cpu, expected_ctx, entry_ctx_ptr, plan);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSimulate() {
    // SAFETY: 校验 `BTCpuProcessInit`/`BTCpuThreadInit` 状态后经 `/dev/xta64` 循环运行 x86。
    unsafe {
        let image_base = IMAGE_BASE.load(Ordering::Acquire);
        let bop_base = BOP_PAGE.load(Ordering::Acquire) as u64;
        let cpu = current_cpu_reserved();
        let state_ptr = tls_slot_ptr(WOW64_TLS_EMU)
            .read()
            .cast::<Wow64ThreadState>();
        if image_base == 0 || bop_base == 0 || cpu.is_null() || state_ptr.is_null() {
            core::arch::asm!("brk #0xf010", options(noreturn, nostack));
        }

        let bopcode = bop_base + BOP_OFFSET as u64;
        let unxcode = bop_base + UNIX_OFFSET as u64;
        let enter: EnterFn = core::mem::transmute(image_base + EXECUTION_ENTER);
        let ctx = cpu_context(cpu);
        let state = &mut *state_ptr;

        let mut entry_ctx = Arm64NtContext::default();
        ffi::RtlCaptureContext(ptr::addr_of_mut!(entry_ctx).cast());
        let entry_ctx_ptr = ptr::addr_of_mut!(entry_ctx).cast::<c_void>();
        tls_slot_ptr(WOW64_TLS_ENTRY_CONTEXT).write(entry_ctx_ptr);

        let mut expected_ctx = Wow64Context::default();
        (*cpu).flags |= WOW64_CPURESERVED_FLAG_RESET_STATE;
        let _ =
            reconcile_wow64_retry_context(&mut *cpu, &mut *ctx, &mut expected_ctx, state, false);
        sync_fs_base(state, expected_ctx.seg_fs);
        state.segments.gs = xta64::current_teb() as u64;

        loop {
            if reconcile_wow64_retry_context(&mut *cpu, &mut *ctx, &mut expected_ctx, state, false)
            {
                sync_fs_base(state, expected_ctx.seg_fs);
            }
            state.in_simulation.store(1, Ordering::Release);
            let event = enter(&state.view);
            state.in_simulation.store(0, Ordering::Release);
            dispatch_wow64_exit(
                state,
                cpu,
                ctx,
                &mut expected_ctx,
                entry_ctx_ptr,
                bopcode,
                unxcode,
                event,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuGetBopCode() -> *const c_void {
    (BOP_PAGE.load(Ordering::Acquire) + BOP_OFFSET) as *const c_void
}

#[unsafe(no_mangle)]
pub extern "system" fn __wine_get_unix_opcode() -> *const c_void {
    (BOP_PAGE.load(Ordering::Acquire) + UNIX_OFFSET) as *const c_void
}

unsafe fn read_current_mem<T>(addr: u64, out: &mut T) -> bool {
    let mut read = 0u64;
    // SAFETY: 同进程 `NtReadVirtualMemory` 避免目标线程并发退出时直接解引用悬空 TEB/TLS 页。
    let st = unsafe {
        ffi::NtReadVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            addr as usize as *const c_void,
            ptr::from_mut(out).cast(),
            size_of::<T>() as u64,
            &mut read,
        )
    };
    st >= 0 && read as usize == size_of::<T>()
}

unsafe fn write_current_mem<T>(addr: u64, value: &T) -> bool {
    let mut written = 0u64;
    // SAFETY: 同进程 `NtWriteVirtualMemory` 避免目标线程并发终止时直接解引用悬空 TEB/TLS 页。
    let st = unsafe {
        ffi::NtWriteVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            addr as usize as *mut c_void,
            ptr::from_ref(value).cast(),
            size_of::<T>() as u64,
            &mut written,
        )
    };
    st >= 0 && written as usize == size_of::<T>()
}

/// 以 `NtReadVirtualMemory` 读取同进程目标线程的实时 `WOW64_TLS_EMU` 状态（仅当
/// `in_simulation != 0` 且无外部 `RESET_STATE` 覆写时返回 `Some((cpu_addr, cpu_flags, state))`）。
unsafe fn read_live_wow64_state(thread: *mut c_void) -> Option<(u64, u16, Wow64ThreadState)> {
    let mut tbi = ThreadBasicInformation::default();
    // SAFETY: `tbi` 为 48 B 栈槽，用于查询同进程目标线程的 TEB 地址。
    let st = unsafe {
        ffi::NtQueryInformationThread(
            thread,
            THREAD_BASIC_INFORMATION_CLASS,
            ptr::addr_of_mut!(tbi).cast(),
            size_of::<ThreadBasicInformation>() as u32,
            ptr::null_mut(),
        )
    };
    if st < 0 || tbi.teb_base_address == 0 || tbi.teb_base_address == xta64::current_teb() as u64 {
        return None;
    }
    let tls_base = tbi.teb_base_address + TEB_TLS_SLOTS_OFFSET as u64;
    let mut cpu_addr = 0u64;
    let mut emu_addr = 0u64;
    let mut cpu_flags = 0u16;
    // SAFETY: 全部跨线程内存读取经 `NtReadVirtualMemory` 完成，线程退出时安全返回失败。
    unsafe {
        if !read_current_mem(tls_base + (WOW64_TLS_CPURESERVED * 8) as u64, &mut cpu_addr)
            || cpu_addr == 0
            || !read_current_mem(cpu_addr, &mut cpu_flags)
            || (cpu_flags & WOW64_CPURESERVED_FLAG_RESET_STATE) != 0
            || !read_current_mem(tls_base + (WOW64_TLS_EMU * 8) as u64, &mut emu_addr)
            || emu_addr == 0
        {
            return None;
        }
        let mut state = Wow64ThreadState::default();
        if !read_current_mem(emu_addr, &mut state)
            || state.in_simulation.load(Ordering::Acquire) == 0
        {
            return None;
        }
        Some((cpu_addr, cpu_flags, state))
    }
}

unsafe fn sync_suspended_wow64_context(thread: *mut c_void) -> i32 {
    // 额外配对挂起防止并发 `NtResumeThread` 在读取 `WOW64_TLS_EMU` 与回写 wineserver 之间唤醒目标线程。
    with_paired_suspend(
        || {
            let mut guard_prev = 0u32;
            // SAFETY: 目标线程句柄由外层 `NtSuspendThread` 成功校验。
            let st = unsafe { ffi::NtSuspendThread(thread, &mut guard_prev) };
            if st < 0 { Err(st) } else { Ok(guard_prev) }
        },
        || {
            let mut live = Wow64Context {
                context_flags: CONTEXT_I386_FULL_EXT,
                ..Wow64Context::default()
            };
            // `wow64!wow64_NtGetContextThread` 对远端线程直调 `NtQueryInformationThread(29)` 而不经
            // `BTCpuGetContext`；先查询以等待目标线程进入 `usr1_handler`，再把实时状态回写 wineserver，
            // 并给目标 `WOW64_CPURESERVED.flags` 置位 `RESET_STATE`，确保恢复后加载最新/改写后的上下文。
            // SAFETY: `live` 为栈上 POD；若句柄缺少 GET/SET 权限则返回对应 NTSTATUS 而不破坏外层挂起。
            unsafe {
                let st = ffi::NtQueryInformationThread(
                    thread,
                    THREAD_WOW64_CONTEXT,
                    ptr::addr_of_mut!(live).cast(),
                    size_of::<Wow64Context>() as u32,
                    ptr::null_mut(),
                );
                if st < 0 {
                    return st;
                }
                let Some((cpu_addr, cpu_flags, state)) = read_live_wow64_state(thread) else {
                    return STATUS_SUCCESS;
                };
                state_to_wow64_context(&state, &mut live);
                let set_st = ffi::NtSetInformationThread(
                    thread,
                    THREAD_WOW64_CONTEXT,
                    ptr::addr_of!(live).cast(),
                    size_of::<Wow64Context>() as u32,
                );
                if set_st >= 0 {
                    let reset_flags = cpu_flags | WOW64_CPURESERVED_FLAG_RESET_STATE;
                    let _ = write_current_mem(cpu_addr, &reset_flags);
                }
                set_st
            }
        },
        || {
            let mut unused = 0u32;
            // SAFETY: 平衡上方配对获得的额外挂起计数。
            unsafe { ffi::NtResumeThread(thread, &mut unused) }
        },
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuGetContext(
    thread: *mut c_void,
    _process: *mut c_void,
    _unknown: *mut c_void,
    ctx: *mut c_void,
) -> i32 {
    if ctx.is_null() {
        return STATUS_ACCESS_VIOLATION;
    }
    // SAFETY: 遵循 `wowbox64.c` 统一委托 64 位 `ntdll!NtQueryInformationThread`，
    // 兼顾伪句柄与 `OpenThread` 真实句柄并由 Wine 自动同步 FloatSave/ExtendedRegisters。
    unsafe {
        ffi::NtQueryInformationThread(
            thread,
            THREAD_WOW64_CONTEXT,
            ctx,
            size_of::<Wow64Context>() as u32,
            ptr::null_mut(),
        )
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSetContext(
    thread: *mut c_void,
    _process: *mut c_void,
    _unknown: *mut c_void,
    ctx: *const c_void,
) -> i32 {
    if ctx.is_null() {
        return STATUS_ACCESS_VIOLATION;
    }
    // SAFETY: 遵循 `wowbox64.c` 统一委托 `ntdll!NtSetInformationThread`，自动规范段选择子与标志位。
    unsafe {
        ffi::NtSetInformationThread(
            thread,
            THREAD_WOW64_CONTEXT,
            ctx,
            size_of::<Wow64Context>() as u32,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSuspendLocalThread(thread: *mut c_void, count: *mut u32) -> i32 {
    let mut prev = 0u32;
    // SAFETY: Wine 11 `wow64!Wow64SuspendLocalThread` 尾跳至此，委托 64 位 `ntdll!NtSuspendThread`；
    // 仅在首次运行->挂起转换（`prev == 0`）且线程停在 `shim` 中断返回点时同步实时 `WOW64_TLS_EMU`。
    unsafe {
        let status = ffi::NtSuspendThread(thread, &mut prev);
        if status >= 0 {
            if !count.is_null() {
                count.write(prev);
            }
            if prev == 0 && !xta64::is_current_thread(thread) {
                // 目标句柄可能缺少上下文权限或并发退出；外层 `NtSuspendThread` 已生效，
                // 必须原样返回 `status` 以便调用方配对恢复挂起计数。
                let _ = sync_suspended_wow64_context(thread);
            }
        }
        status
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuResetToConsistentState(ptrs: *mut c_void) -> i32 {
    if ptrs.is_null() {
        return STATUS_SUCCESS;
    }
    // SAFETY: 仅在 `state.in_simulation != 0` 时同步故障 x86 状态并恢复入口 ARM64 帧供 SEH 展开。
    unsafe {
        let state = tls_slot_ptr(WOW64_TLS_EMU)
            .read()
            .cast::<Wow64ThreadState>();
        if state.is_null() || (*state).in_simulation.swap(0, Ordering::AcqRel) == 0 {
            return STATUS_SUCCESS;
        }
        let ep = &*ptrs.cast::<ExceptionPointers>();
        let cpu = current_cpu_reserved();
        if !cpu.is_null() {
            state_to_wow64_context(&*state, &mut *cpu_context(cpu));
        }
        if !ep.exception_record.is_null() {
            (*ep.exception_record).exception_address =
                ((*state).registers.pc as u32) as usize as *mut c_void;
        }
        let entry_ctx = tls_slot_ptr(WOW64_TLS_ENTRY_CONTEXT)
            .read()
            .cast::<Arm64NtContext>();
        if !ep.context_record.is_null() && !entry_ctx.is_null() {
            *ep.context_record.cast::<Arm64NtContext>() = *entry_ctx;
        }
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuIsProcessorFeaturePresent(feature: u32) -> u8 {
    is_processor_feature_present(feature, false, DISABLE_AVX.load(Ordering::Acquire))
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuUpdateProcessorInformation(info: *mut c_void) {
    if !info.is_null() {
        let disable_avx = DISABLE_AVX.load(Ordering::Acquire);
        // SAFETY: Wine 按 `SYSTEM_CPU_INFORMATION` 布局传入非空指针。
        unsafe {
            update_processor_information(
                &mut *info.cast::<SystemCpuInformation>(),
                false,
                disable_avx,
            )
        };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuFlushInstructionCache2(addr: *const c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuFlushInstructionCacheHeavy(addr: *const c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMapViewOfSection(
    _unk1: *mut c_void,
    addr: *mut c_void,
    _unk2: *mut c_void,
    size: usize,
    _alloc_type: u32,
    protect: u32,
) -> i32 {
    if xta64::is_readable_exec_protect(protect) {
        xta64::notify_code_range(addr, size);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryAlloc(
    base: *mut c_void,
    size: usize,
    alloc_type: u32,
    protect: u32,
    after: i32,
    status: i32,
) {
    if after != 0
        && status >= 0
        && (alloc_type & MEM_COMMIT) != 0
        && xta64::is_readable_exec_protect(protect)
    {
        xta64::notify_code_range(base, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryDirty(addr: *mut c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryFree(
    _base: *mut c_void,
    _size: usize,
    _free_type: u32,
    _after: i32,
    _status: i32,
) {
    // 解除映射或 DECOMMIT（PROT_NONE）已由 Sentry `HostMemory` 驱动 `shim` 自动回收代码缓存；
    // 释放后执行 `DC CVAU` 会对未映射/不可读页触发 SIGSEGV。
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryProtect(
    base: *mut c_void,
    size: usize,
    new_protect: u32,
    after: i32,
    status: i32,
) {
    if after != 0 && status >= 0 && xta64::is_readable_exec_protect(new_protect) {
        xta64::notify_code_range(base, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyProcessExecuteFlagsChange(_flags: u32) {}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyReadFile(
    _handle: *mut c_void,
    addr: *mut c_void,
    size: usize,
    after: i32,
    status: i32,
) {
    if after != 0 && status >= 0 {
        xta64::notify_code_range(addr, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyUnmapViewOfSection(
    _base: *mut c_void,
    _after: i32,
    _status: i32,
) {
    // 解除映射已由 Sentry `HostMemory` 驱动 `shim` 自动回收对应页代码缓存。
}
