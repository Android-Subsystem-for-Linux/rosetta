#![no_std]

use asl_abi_shim::{EXECUTION_ENTER_PACKED, EXECUTION_ISA_X64, ExecutionExit};
use core::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use xta64_wine::{
    abi::{
        Arm64EcThreadState, Arm64NtContext, CONTEXT_AMD64_CONTROL, CONTEXT_AMD64_INTEGER,
        CURRENT_PROCESS, CURRENT_THREAD, ChpeV2CpuAreaInfo, ContextAmd64, ExceptionRecord,
        KiExceptionFrame, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_MASK,
        PAGE_EXECUTE_READ, PAGE_READWRITE, PEB_EC_CODE_BITMAP_OFFSET, STATUS_ACCESS_VIOLATION,
        STATUS_ASSERTION_FAILURE, STATUS_BREAKPOINT, STATUS_EMULATION_SYSCALL,
        STATUS_ILLEGAL_INSTRUCTION, STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_NO_MEMORY,
        STATUS_STACK_BUFFER_OVERRUN, STATUS_SUCCESS, STATUS_UNSUCCESSFUL, SystemCpuInformation,
        TEB_CHPE_V2_OFFSET, TEB_PEB_OFFSET, context_amd64_to_state, export_amd64_xstate,
        is_processor_feature_present, linux_fpe_to_ntstatus, state_to_arm64_context,
        state_to_context_amd64, update_processor_information,
    },
    ffi, xta64,
};

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static ARM64EC_ENTER_PACKED: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
static ARM64EC_X64_RET_STUB: AtomicU64 = AtomicU64::new(0);

core::arch::global_asm!(include_str!("../asm/load_config_arm64ec.S"));
core::arch::global_asm!(
    include_str!("../asm/arm64ec_entry.S"),
    enter_packed = sym ARM64EC_ENTER_PACKED,
    ret_stub = sym ARM64EC_X64_RET_STUB,
    cold_exit = sym arm64ec_handle_cold_exit,
    yield_suspend = sym arm64ec_yield_via_ntcontinue,
);

#[inline(always)]
unsafe fn current_chpe() -> *mut ChpeV2CpuAreaInfo {
    let teb = xta64::current_teb();
    // SAFETY: Wine/Windows ARM64EC 保证 TEB + 0x1788 指向当前线程的 CHPE_V2_CPU_AREA_INFO。
    unsafe {
        teb.add(TEB_CHPE_V2_OFFSET)
            .cast::<*mut ChpeV2CpuAreaInfo>()
            .read()
    }
}

#[inline(always)]
unsafe fn current_ec_bitmap() -> u64 {
    let teb = xta64::current_teb();
    // SAFETY: Wine/Windows 保证 TEB + 0x60 为 PEB，PEB + 0x368 为 EcCodeBitMap。
    unsafe {
        let peb = teb.add(TEB_PEB_OFFSET).cast::<*const u8>().read();
        if peb.is_null() {
            0
        } else {
            peb.add(PEB_EC_CODE_BITMAP_OFFSET).cast::<u64>().read()
        }
    }
}

#[inline(always)]
unsafe fn doorbell_nonzero(chpe: *mut ChpeV2CpuAreaInfo) -> bool {
    // SAFETY: `chpe` 有效；`suspend_doorbell` 非空时指向 Wine 线程门铃 u32。
    unsafe {
        let ptr = (*chpe).suspend_doorbell;
        !ptr.is_null() && AtomicU32::from_ptr(ptr).load(Ordering::Acquire) != 0
    }
}

#[inline(always)]
unsafe fn reenter_packed(state: *mut Arm64EcThreadState, emu_stack: u64) -> ! {
    // SAFETY: `arm64ec_reenter_packed` 定义于同 crate `arm64ec_entry.S`，切至 `emu_stack` 进入 shim。
    unsafe {
        core::arch::asm!(
            "b arm64ec_reenter_packed",
            in("x0") state,
            in("x1") emu_stack,
            options(noreturn),
        );
    }
}

/// 分配 1 页非 EC 区域的 x64 `RET` (`0xC3`) 桩，供非对齐 Win64 栈调用 EntryThunk 返回时使用。
unsafe fn alloc_x64_ret_stub() -> Result<u64, i32> {
    let mut base: *mut c_void = ptr::null_mut();
    let mut size: u64 = 4096;
    // SAFETY: 调用 ntdll 虚拟内存 API 分配一页并切为只读可执行。
    unsafe {
        let st = ffi::NtAllocateVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            0,
            &mut size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if st < 0 {
            return Err(st);
        }
        base.cast::<u8>().write(0xC3); // x64 near RET
        let mut old_prot = 0u32;
        let st = ffi::NtProtectVirtualMemory(
            CURRENT_PROCESS as *mut c_void,
            &mut base,
            &mut size,
            PAGE_EXECUTE_READ,
            &mut old_prot,
        );
        if st < 0 {
            return Err(st);
        }
        xta64::flush_icache_range(base, 16);
        Ok(base as u64)
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm64ec_yield_via_ntcontinue(saved_sp: u64) -> ! {
    let resume_pc: u64;
    // SAFETY: 读取同 crate 汇编符号 `arm64ec_suspend_resume_trampoline` 地址。
    unsafe {
        core::arch::asm!(
            "adrp {0}, arm64ec_suspend_resume_trampoline",
            "add {0}, {0}, #:lo12:arm64ec_suspend_resume_trampoline",
            out(reg) resume_pc,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    let mut ctx = ContextAmd64::default();
    ctx.context_flags = CONTEXT_AMD64_CONTROL | CONTEXT_AMD64_INTEGER;
    ctx.rip = resume_pc;
    ctx.gpr[4] = saved_sp;
    // SAFETY: `InSimulation` 已在汇编清零；`NtContinue` 交付挂起/APC 后跳回 `resume_pc`。
    unsafe {
        ffi::NtContinue(ptr::addr_of!(ctx).cast(), 0);
        core::arch::asm!("brk #0xf003", options(noreturn, nostack));
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm64ec_handle_cold_exit(
    state: *mut Arm64EcThreadState,
    exit_raw: u64,
    detail: u64,
) -> ! {
    // SAFETY: 仅由 `arm64ec_entry.S` 冷退分支以有效 `state` 与 `EmulatorStackBase` 调用。
    unsafe {
        let chpe = current_chpe();
        if exit_raw == ExecutionExit::Retry as u64 {
            if !doorbell_nonzero(chpe) {
                reenter_packed(state, (*chpe).emulator_stack_base);
            }
            let mut ctx = ContextAmd64::default();
            state_to_context_amd64(&*state, &mut ctx);
            (*chpe).in_simulation.store(0, Ordering::Release);
            ffi::NtContinue(ptr::addr_of!(ctx).cast(), 0);
            core::arch::asm!("brk #0xf004", options(noreturn, nostack));
        }

        if exit_raw == ExecutionExit::Syscall as u64
            || (exit_raw == ExecutionExit::Interrupt as u64 && (detail & 0xff) == 0x2e)
        {
            if exit_raw == ExecutionExit::Interrupt as u64 {
                let len = (detail >> 8) & 0xff;
                (*state).registers.pc = (*state).registers.pc.wrapping_add(len);
            }
            dispatch_emulation_syscall(&*state, chpe);
        }

        let mut rec = ExceptionRecord::default();
        let mut pc = (*state).registers.pc;
        rec.exception_code = match exit_raw {
            x if x == ExecutionExit::Breakpoint as u64 => {
                pc = pc.wrapping_sub(1);
                STATUS_BREAKPOINT
            }
            x if x == ExecutionExit::DivideError as u64 => STATUS_INTEGER_DIVIDE_BY_ZERO,
            x if x == ExecutionExit::FloatingPoint as u64 => linux_fpe_to_ntstatus(detail),
            x if x == ExecutionExit::GeneralProtection as u64 => STATUS_ACCESS_VIOLATION,
            x if x == ExecutionExit::Interrupt as u64 => match detail & 0xff {
                0x29 => STATUS_STACK_BUFFER_OVERRUN,
                0x2c => STATUS_ASSERTION_FAILURE,
                0x2d => STATUS_BREAKPOINT,
                _ => STATUS_ACCESS_VIOLATION,
            },
            _ => STATUS_ILLEGAL_INSTRUCTION,
        };
        rec.exception_address = pc as usize as *mut c_void;

        let mut ctx = ContextAmd64::default();
        state_to_context_amd64(&*state, &mut ctx);
        ctx.rip = pc;
        (*chpe).in_simulation.store(0, Ordering::Release);
        ffi::NtRaiseException(ptr::addr_of!(rec).cast(), ptr::addr_of!(ctx).cast(), 1);
        ffi::RtlRaiseException(ptr::addr_of!(rec).cast());
        core::arch::asm!("brk #0xf005", options(noreturn, nostack));
    }
}

unsafe fn dispatch_emulation_syscall(
    state: &Arm64EcThreadState,
    chpe: *mut ChpeV2CpuAreaInfo,
) -> ! {
    // SAFETY: 在客体栈上 16 字节对齐构造 Wine `signal_arm64ec.c` `KiExceptionFrame`，
    // 清零 `InSimulation` 后切栈尾跳 `ntdll!KiUserExceptionDispatcher`。
    unsafe {
        let frame_addr =
            (state.registers.gpr[4] as usize).saturating_sub(size_of::<KiExceptionFrame>()) & !0xf;
        let frame = frame_addr as *mut KiExceptionFrame;
        frame.write_bytes(0, 1);
        state_to_arm64_context(state, xta64::current_teb() as u64, &mut (*frame).context);
        (*frame).record.exception_code = STATUS_EMULATION_SYSCALL;
        (*frame).record.exception_address = state.registers.pc as usize as *mut c_void;
        (*chpe).in_simulation.store(0, Ordering::Release);
        let dispatcher = ffi::KiUserExceptionDispatcher as *const () as usize;
        core::arch::asm!(
            "b arm64ec_dispatch_syscall_to_ki",
            in("x0") frame_addr,
            in("x1") dispatcher,
            options(noreturn),
        );
    }
}

// ============================================================================
// Wine ARM64EC 17 函数导出（另 3 个 DATA 汇编入口见 asm/arm64ec_entry.S）
// ============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn ProcessInit() -> i32 {
    if IMAGE_BASE.load(Ordering::Acquire) != 0 {
        return STATUS_SUCCESS;
    }
    // SAFETY: 读取当前进程 PEB->EcCodeBitMap，打开 `/dev/xta64` 并分配 1 页 x64 RET 桩。
    unsafe {
        let bitmap = current_ec_bitmap();
        let Ok(base) = xta64::open_prepare_map(EXECUTION_ISA_X64, bitmap) else {
            return STATUS_UNSUCCESSFUL;
        };
        let stub = match alloc_x64_ret_stub() {
            Ok(addr) => addr,
            Err(status) => {
                xta64::unmap_image(base);
                return status;
            }
        };
        ARM64EC_X64_RET_STUB.store(stub, Ordering::Release);
        ARM64EC_ENTER_PACKED.store((base + EXECUTION_ENTER_PACKED) as u64, Ordering::Release);
        IMAGE_BASE.store(base, Ordering::Release);
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn ProcessTerm(_handle: *mut c_void, after: u8, _status: i32) {
    if after == 0 {
        return;
    }
    let base = IMAGE_BASE.swap(0, Ordering::AcqRel);
    if base != 0 {
        ARM64EC_ENTER_PACKED.store(0, Ordering::Release);
        // SAFETY: 进程终止后置回调，不再有线程调用该映像。
        unsafe { xta64::unmap_image(base) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ThreadInit() -> i32 {
    // SAFETY: 为当前线程分配 `Arm64EcThreadState` 并登记到 `ChpeV2CpuAreaInfo.emulator_data[0]`。
    unsafe {
        let chpe = current_chpe();
        if chpe.is_null() {
            return STATUS_UNSUCCESSFUL;
        }
        if !(*chpe).emulator_data[0].is_null() {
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
        let state = base.cast::<Arm64EcThreadState>();
        (*state).init(xta64::current_teb() as u64, (*chpe).suspend_doorbell as u64);
        (*chpe).emulator_data[0] = base;
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn ThreadTerm(handle: *mut c_void, _exit_code: i32) {
    if !handle.is_null() && handle as isize != CURRENT_THREAD {
        return;
    }
    // SAFETY: 仅在终止当前线程时释放自身 `emulator_data[0]` 关联页。
    unsafe {
        let chpe = current_chpe();
        if chpe.is_null() {
            return;
        }
        let mut base = (*chpe).emulator_data[0];
        if base.is_null() {
            return;
        }
        (*chpe).emulator_data[0] = ptr::null_mut();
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
pub extern "system" fn BeginSimulation() {
    // SAFETY: 读取 Wine 填入的 `ChpeV2CpuAreaInfo->ContextAmd64` 切入 x64 执行，不返回。
    unsafe {
        let chpe = current_chpe();
        let state = (*chpe).emulator_data[0].cast::<Arm64EcThreadState>();
        (*state).segments.gs = xta64::current_teb() as u64;
        (*state).view.doorbell = (*chpe).suspend_doorbell as u64;
        context_amd64_to_state(&*(*chpe).context_amd64, &mut *state);
        (*chpe).in_simulation.store(1, Ordering::Release);
        reenter_packed(state, (*chpe).emulator_stack_base);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn ResetToConsistentState(
    rec: *mut c_void,
    guest_ctx: *mut c_void,
    native_ctx: *mut c_void,
) {
    // SAFETY: 仅在 `InSimulation != 0` 时由 Wine 异常/信号分发器调用，从 `ThreadState` 精确恢复。
    unsafe {
        let chpe = current_chpe();
        if chpe.is_null() || (*chpe).in_simulation.load(Ordering::Acquire) == 0 {
            return;
        }
        let state = (*chpe).emulator_data[0].cast::<Arm64EcThreadState>();
        if state.is_null() {
            (*chpe).in_simulation.store(0, Ordering::Release);
            return;
        }
        if !guest_ctx.is_null() {
            let ctx = guest_ctx.cast::<ContextAmd64>();
            state_to_context_amd64(&*state, &mut *ctx);
            export_amd64_xstate(&*state, ctx);
        }
        if !native_ctx.is_null() {
            state_to_arm64_context(
                &*state,
                xta64::current_teb() as u64,
                &mut *native_ctx.cast::<Arm64NtContext>(),
            );
        }
        if !rec.is_null() {
            (*rec.cast::<ExceptionRecord>()).exception_address =
                (*state).registers.pc as usize as *mut c_void;
        }
        (*chpe).in_simulation.store(0, Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn UpdateProcessorInformation(info: *mut c_void) {
    if !info.is_null() {
        // SAFETY: Wine 按 `SYSTEM_CPU_INFORMATION` 布局传入非空指针。
        unsafe { update_processor_information(&mut *info.cast::<SystemCpuInformation>(), true) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64IsProcessorFeaturePresent(feature: u32) -> u8 {
    is_processor_feature_present(feature, true)
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64FlushInstructionCache(addr: *const c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn FlushInstructionCacheHeavy(addr: *const c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64NotifyMemoryDirty(addr: *mut c_void, size: usize) {
    xta64::notify_code_range(addr, size);
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64NotifyReadFile(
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
pub extern "system" fn NotifyMapViewOfSection(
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
pub extern "system" fn NotifyMemoryAlloc(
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
pub extern "system" fn NotifyMemoryFree(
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
pub extern "system" fn NotifyMemoryProtect(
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
pub extern "system" fn NotifyUnmapViewOfSection(_base: *mut c_void, _after: u8, _status: i32) {
    // 解除映射已由 Sentry `HostMemory` 驱动 `shim` 自动回收对应页代码缓存。
}
