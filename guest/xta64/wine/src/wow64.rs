#![no_std]

use asl_abi_shim::{
    EXECUTION_ENTER, EXECUTION_ISA_X86, EXECUTION_SEG_FS, EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL,
    EXECUTION_VIEW_MODE_X86, ExecutionEvent, ExecutionExit, ExecutionStateView,
    decode_segment_load,
};
use core::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use xta64_wine::{
    abi::{
        Arm64NtContext, CURRENT_PROCESS, CURRENT_THREAD, ExceptionPointers, ExceptionRecord,
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_MASK, PAGE_EXECUTE_READ, PAGE_READWRITE,
        STATUS_ACCESS_VIOLATION, STATUS_ASSERTION_FAILURE, STATUS_BREAKPOINT,
        STATUS_ILLEGAL_INSTRUCTION, STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_NO_MEMORY,
        STATUS_STACK_BUFFER_OVERRUN, STATUS_SUCCESS, STATUS_UNSUCCESSFUL, SystemCpuInformation,
        TEB_TLS_SLOTS_OFFSET, TEB_WOW_TEB_OFFSET, THREAD_WOW64_CONTEXT,
        WOW64_CPURESERVED_FLAG_RESET_STATE, WOW64_TLS_CPURESERVED, WOW64_TLS_EMU,
        WOW64_TLS_ENTRY_CONTEXT, Wow64Context, Wow64CpuReserved, Wow64ThreadState,
        copy_wow64_context_masked, is_processor_feature_present, linux_fpe_to_ntstatus,
        state_to_wow64_context, update_processor_information, wow64_context_to_state,
        wow64_fpu_to_state,
    },
    ffi, xta64,
};

type EnterFn = unsafe extern "C" fn(*const ExecutionStateView) -> ExecutionEvent;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static BOP_PAGE: AtomicUsize = AtomicUsize::new(0);

const BOP_OFFSET: usize = 0x00;
const UNIX_OFFSET: usize = 0x10;
const WOW64_VIEW_FLAGS: u64 = EXECUTION_VIEW_MODE_X86 | EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL;

core::arch::global_asm!(include_str!("../asm/chkstk_arm64.S"));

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
unsafe fn pop_u32(state: &mut Wow64ThreadState) -> u32 {
    let esp = state.registers.gpr[4] as u32;
    state.registers.gpr[4] = u64::from(esp.wrapping_add(4));
    // SAFETY: 客体 x86 栈指针位于有效 32 位地址空间内。
    unsafe { (esp as usize as *const u32).read_unaligned() }
}

unsafe fn handle_bop_or_unix_call(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    is_unix_call: bool,
) {
    // SAFETY: `cpu` 指向 Wine 当前线程 `WOW64_CPURESERVED`，后接 `WOW64_CONTEXT`。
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
            let dispatcher_slot =
                ptr::read_volatile(ptr::addr_of!(ffi::__imp___wine_unix_call_dispatcher));
            let dispatcher = if dispatcher_slot.is_null() {
                None
            } else {
                ptr::read_volatile(dispatcher_slot)
            };
            match dispatcher {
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

        state.registers.gpr[0] = u64::from(status as u32);
        wow64_fpu_to_state(&*ctx, state);
        state.registers.gpr[3] = u64::from((*ctx).ebx);
        state.registers.gpr[6] = u64::from((*ctx).esi);
        state.registers.gpr[7] = u64::from((*ctx).edi);
        state.registers.gpr[5] = u64::from((*ctx).ebp);
        state.registers.gpr[4] = u64::from((*ctx).esp);
        state.registers.pc = u64::from((*ctx).eip);

        if ((*cpu).flags & WOW64_CPURESERVED_FLAG_RESET_STATE) != 0 {
            (*cpu).flags &= !WOW64_CPURESERVED_FLAG_RESET_STATE;
            state.registers.gpr[1] = u64::from((*ctx).ecx);
            state.registers.gpr[2] = u64::from((*ctx).edx);
            state.segments.selectors[EXECUTION_SEG_FS as usize] = (*ctx).seg_fs as u16;
            state.segments.fs = if (*ctx).seg_fs == 0 {
                0
            } else {
                calculate_wow64_fs()
            };
            state.registers.flags = u64::from((*ctx).eflags | 2);
        }
    }
}

unsafe fn raise_wow64_exception(
    state: &mut Wow64ThreadState,
    cpu: *mut Wow64CpuReserved,
    code: i32,
    pc: u32,
) {
    // SAFETY: 同步寄存器至 `WOW64_CONTEXT` 后转交 `wow64!Wow64RaiseException`，
    // 若异常处理返回继续执行则重新载入修改后的 `WOW64_CONTEXT`。
    unsafe {
        let ctx = cpu_context(cpu);
        state.registers.pc = u64::from(pc);
        state_to_wow64_context(state, &mut *ctx);
        let mut rec = ExceptionRecord::default();
        rec.exception_code = code;
        rec.exception_address = pc as usize as *mut c_void;
        let _ = ffi::Wow64RaiseException(code, ptr::addr_of!(rec).cast());
        wow64_context_to_state(&*ctx, state);
        state.segments.fs = calculate_wow64_fs();
    }
}

// ============================================================================
// Wine WoW64 22 导出（逐项对齐 Wine 10/11 dlls/wow64/syscall.c）
// ============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessInit() -> i32 {
    if IMAGE_BASE.load(Ordering::Acquire) != 0 {
        return STATUS_SUCCESS;
    }
    // SAFETY: 在 <4 GiB 分配 1 页写入 `bopcode`/`unxcode`（`CD 2E C3`），并映射 `/dev/xta64` x86 映像。
    unsafe {
        let mut page: *mut c_void = ptr::null_mut();
        let mut size: u64 = 4096;
        let st = ffi::NtAllocateVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut page,
            0x7fff_ffff,
            &mut size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if st < 0 || page.is_null() || (page as usize) >= (1usize << 32) {
            return if st < 0 { st } else { STATUS_NO_MEMORY };
        }
        let stub: [u8; 3] = [0xCD, 0x2E, 0xC3]; // int 0x2e; ret
        ptr::copy_nonoverlapping(stub.as_ptr(), page.cast::<u8>().add(BOP_OFFSET), stub.len());
        ptr::copy_nonoverlapping(
            stub.as_ptr(),
            page.cast::<u8>().add(UNIX_OFFSET),
            stub.len(),
        );
        let mut old_prot = 0u32;
        let st = ffi::NtProtectVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut page,
            &mut size,
            PAGE_EXECUTE_READ,
            &mut old_prot,
        );
        if st < 0 {
            return st;
        }
        xta64::flush_icache_range(page, 64);

        let Ok(base) = xta64::open_prepare_map(EXECUTION_ISA_X86, 0) else {
            return STATUS_UNSUCCESSFUL;
        };
        BOP_PAGE.store(page as usize, Ordering::Release);
        IMAGE_BASE.store(base, Ordering::Release);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuProcessTerm(_handle: *mut c_void, after: u8, _status: i32) {
    if after == 0 {
        return;
    }
    let base = IMAGE_BASE.swap(0, Ordering::AcqRel);
    if base != 0 {
        // SAFETY: 进程终止后置回调，不再有线程执行该映像。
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
        let mut base: *mut c_void = ptr::null_mut();
        let mut size: u64 = 4096;
        let st = ffi::NtAllocateVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            0,
            &mut size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if st < 0 || base.is_null() {
            return if st < 0 { st } else { STATUS_NO_MEMORY };
        }
        let state = base.cast::<Wow64ThreadState>();
        (*state).init(WOW64_VIEW_FLAGS);
        tls_slot_ptr(WOW64_TLS_EMU).write(base);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuThreadTerm(handle: *mut c_void, _exit_code: i32) {
    if !handle.is_null() && handle as isize != CURRENT_THREAD {
        return;
    }
    // SAFETY: 仅在终止当前线程时释放自身 `WOW64_TLS_EMU` 关联页。
    unsafe {
        let slot = tls_slot_ptr(WOW64_TLS_EMU);
        let mut base = slot.read();
        if base.is_null() {
            return;
        }
        slot.write(ptr::null_mut());
        let mut size: u64 = 0;
        let _ = ffi::NtFreeVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            &mut size,
            MEM_RELEASE,
        );
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuSimulate() {
    // SAFETY: `BTCpuProcessInit` 与 `BTCpuThreadInit` 已完成初始化；循环经 `/dev/xta64` 运行 x86。
    unsafe {
        let image_base = IMAGE_BASE.load(Ordering::Acquire);
        let bop_base = BOP_PAGE.load(Ordering::Acquire) as u64;
        let bopcode = bop_base + BOP_OFFSET as u64;
        let unxcode = bop_base + UNIX_OFFSET as u64;
        let enter: EnterFn = core::mem::transmute(image_base + EXECUTION_ENTER);

        let cpu = current_cpu_reserved();
        let ctx = cpu_context(cpu);
        let state = &mut *tls_slot_ptr(WOW64_TLS_EMU)
            .read()
            .cast::<Wow64ThreadState>();

        let mut entry_ctx = Arm64NtContext::default();
        ffi::RtlCaptureContext(ptr::addr_of_mut!(entry_ctx).cast());
        tls_slot_ptr(WOW64_TLS_ENTRY_CONTEXT).write(ptr::addr_of_mut!(entry_ctx).cast());

        wow64_context_to_state(&*ctx, state);
        state.segments.fs = calculate_wow64_fs();
        state.segments.gs = xta64::current_teb() as u64;

        loop {
            state.in_simulation.store(1, Ordering::Release);
            let event = enter(&state.view);
            state.in_simulation.store(0, Ordering::Release);

            match event.exit {
                ExecutionExit::Retry | ExecutionExit::Returned | ExecutionExit::NativeTarget => {}
                ExecutionExit::SegmentLoad => {
                    let (seg, sel) = decode_segment_load(event.detail);
                    state.segments.selectors[seg as usize] = sel;
                    if seg == EXECUTION_SEG_FS {
                        state.segments.fs = if sel == 0 { 0 } else { calculate_wow64_fs() };
                    }
                }
                ExecutionExit::Interrupt => {
                    let vector = (event.detail & 0xff) as u8;
                    if vector == 0x2e && state.registers.pc == bopcode {
                        handle_bop_or_unix_call(state, cpu, false);
                    } else if vector == 0x2e && state.registers.pc == unxcode {
                        handle_bop_or_unix_call(state, cpu, true);
                    } else {
                        let code = match vector {
                            0x29 => STATUS_STACK_BUFFER_OVERRUN,
                            0x2c => STATUS_ASSERTION_FAILURE,
                            0x2d => STATUS_BREAKPOINT,
                            _ => STATUS_ACCESS_VIOLATION,
                        };
                        raise_wow64_exception(state, cpu, code, state.registers.pc as u32);
                    }
                }
                ExecutionExit::Breakpoint => {
                    let pc = (state.registers.pc as u32).wrapping_sub(1);
                    raise_wow64_exception(state, cpu, STATUS_BREAKPOINT, pc);
                }
                ExecutionExit::DivideError => {
                    raise_wow64_exception(
                        state,
                        cpu,
                        STATUS_INTEGER_DIVIDE_BY_ZERO,
                        state.registers.pc as u32,
                    );
                }
                ExecutionExit::FloatingPoint => {
                    raise_wow64_exception(
                        state,
                        cpu,
                        linux_fpe_to_ntstatus(event.detail),
                        state.registers.pc as u32,
                    );
                }
                ExecutionExit::GeneralProtection => {
                    raise_wow64_exception(
                        state,
                        cpu,
                        STATUS_ACCESS_VIOLATION,
                        state.registers.pc as u32,
                    );
                }
                ExecutionExit::Unsupported | ExecutionExit::Syscall => {
                    raise_wow64_exception(
                        state,
                        cpu,
                        STATUS_ILLEGAL_INSTRUCTION,
                        state.registers.pc as u32,
                    );
                }
            }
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
    // SAFETY: 当前线程直接读 `WOW64_TLS_CPURESERVED` 避免递归；跨线程委托 `NtQueryInformationThread`。
    unsafe {
        if thread.is_null() || thread as isize == CURRENT_THREAD {
            let mut cur: *mut c_void = ptr::null_mut();
            let st = ffi::RtlWow64GetCurrentCpuArea(ptr::null_mut(), &mut cur, ptr::null_mut());
            if st < 0 || cur.is_null() {
                return if st < 0 { st } else { STATUS_UNSUCCESSFUL };
            }
            let dst = &mut *ctx.cast::<Wow64Context>();
            let flags = dst.context_flags;
            copy_wow64_context_masked(dst, &*cur.cast::<Wow64Context>(), flags);
            return STATUS_SUCCESS;
        }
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
    // SAFETY: 当前线程直接写 `WOW64_TLS_CPURESERVED` 并置 `RESET_STATE`；跨线程委托 `NtSetInformationThread`。
    unsafe {
        if thread.is_null() || thread as isize == CURRENT_THREAD {
            let cpu = current_cpu_reserved();
            if cpu.is_null() {
                return STATUS_UNSUCCESSFUL;
            }
            let src = &*ctx.cast::<Wow64Context>();
            copy_wow64_context_masked(&mut *cpu_context(cpu), src, src.context_flags);
            (*cpu).flags |= WOW64_CPURESERVED_FLAG_RESET_STATE;
            return STATUS_SUCCESS;
        }
        ffi::NtSetInformationThread(
            thread,
            THREAD_WOW64_CONTEXT,
            ctx,
            size_of::<Wow64Context>() as u32,
        )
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
    is_processor_feature_present(feature, false)
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuUpdateProcessorInformation(info: *mut c_void) {
    if !info.is_null() {
        // SAFETY: Wine 按 `SYSTEM_CPU_INFORMATION` 布局传入非空指针。
        unsafe { update_processor_information(&mut *info.cast::<SystemCpuInformation>(), false) };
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
    _section: *mut c_void,
    _base: *mut c_void,
    view_base: *mut c_void,
    size: usize,
    _alloc_type: u32,
    protect: u32,
) -> i32 {
    if (protect & PAGE_EXECUTE_MASK) != 0 {
        xta64::notify_code_range(view_base, size);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryAlloc(
    base: *mut c_void,
    size: usize,
    _alloc_type: u32,
    protect: u32,
    after: u8,
    status: i32,
) {
    if after != 0 && status >= 0 && (protect & PAGE_EXECUTE_MASK) != 0 {
        xta64::notify_code_range(base, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryDirty(addr: *mut c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryFree(
    base: *mut c_void,
    size: usize,
    _free_type: u32,
    after: u8,
    status: i32,
) {
    if after != 0 && status >= 0 {
        xta64::notify_code_range(base, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyMemoryProtect(
    base: *mut c_void,
    size: usize,
    new_protect: u32,
    after: u8,
    status: i32,
) {
    if after != 0 && status >= 0 && (new_protect & PAGE_EXECUTE_MASK) != 0 {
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
    after: u8,
    status: i32,
) {
    if after != 0 && status >= 0 {
        xta64::notify_code_range(addr, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpuNotifyUnmapViewOfSection(_base: *mut c_void, _after: u8, _status: i32) {
    // 解除映射已由 Sentry `HostMemory` 驱动 `shim` 自动回收对应页代码缓存。
}
