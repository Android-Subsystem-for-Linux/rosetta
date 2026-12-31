#![no_std]

use asl_abi_shim::{
    EXECUTION_ENTER_PACKED, EXECUTION_ISA_X64, EXECUTION_VIEW_VOLATILE_YMM, ExecutionConfig,
    ExecutionExit, ExecutionStateView,
};
use core::{
    ffi::c_void,
    mem::{offset_of, size_of},
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use xta64_wine::{
    abi::{
        Arm64EcThreadState, Arm64NtContext, ChpeV2CpuAreaInfo, ContextAmd64, ExceptionRecord,
        KiExceptionFrame, MEM_COMMIT, PEB_EC_CODE_BITMAP_OFFSET, STATUS_EMULATION_SYSCALL,
        STATUS_INVALID_PARAMETER, STATUS_SUCCESS, STATUS_UNSUCCESSFUL,
        SYSTEM_BASIC_INFORMATION_CLASS, SystemBasicInformation, SystemCpuInformation,
        TEB_CHPE_V2_OFFSET, TEB_PEB_OFFSET,
    },
    convert::{
        apply_arm64ec_segment_load, arm64_exit_fault_to_state, export_amd64_xstate,
        import_amd64_xstate, is_processor_feature_present, load_arm64ec_entry_context,
        state_to_arm64_context, state_to_context_amd64, update_processor_information,
    },
    env,
    exception::{Arm64EcColdAction, Arm64EcExceptionDesc, arm64ec_cold_exit_action},
    ffi, pe, xta64,
};

const MAX_USER_VA_CAP: u64 = 1u64 << 47;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static KI_USER_EXCEPTION_DISPATCHER: AtomicU64 = AtomicU64::new(0);
static DISABLE_AVX: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
static ARM64EC_ENTER_PACKED: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
static ARM64EC_X64_RET_STUB: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
static ARM64EC_VA_LIMIT: AtomicU64 = AtomicU64::new(MAX_USER_VA_CAP);

core::arch::global_asm!(
    include_str!("../../core/asm/chkstk_macro.S"),
    include_str!("../asm/load_config_arm64ec.S"),
);
core::arch::global_asm!(
    include_str!("../asm/arm64ec_entry.S"),
    enter_packed = sym ARM64EC_ENTER_PACKED,
    ret_stub = sym ARM64EC_X64_RET_STUB,
    ec_va_limit = sym ARM64EC_VA_LIMIT,
    cold_exit = sym arm64ec_handle_cold_exit,
    yield_suspend = sym arm64ec_yield_via_ntcontinue,
    view_flags_off = const offset_of!(ExecutionStateView, flags),
    volatile_ymm = const EXECUTION_VIEW_VOLATILE_YMM,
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

#[inline(always)]
fn exit_load_range() -> (u64, u64) {
    let start: u64;
    let end: u64;
    // SAFETY: 读取同 crate 汇编符号 `arm64ec_exit_load_{start,end}` 静态地址。
    unsafe {
        core::arch::asm!(
            "adrp {0}, arm64ec_exit_load_start",
            "add {0}, {0}, #:lo12:arm64ec_exit_load_start",
            "adrp {1}, arm64ec_exit_load_end",
            "add {1}, {1}, #:lo12:arm64ec_exit_load_end",
            out(reg) start,
            out(reg) end,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    (start, end)
}

#[unsafe(no_mangle)]
extern "C" fn arm64ec_yield_via_ntcontinue(state: *const Arm64EcThreadState) -> ! {
    // SAFETY: `state` 由 `arm64ec_entry.S` 写入完整实时寄存器，`InSimulation` 已清零，`sp` 在 EmulatorStackBase。
    unsafe {
        let mut ctx = ContextAmd64::default();
        state_to_context_amd64(&*state, &mut ctx);
        let [target_x9, branch_x17, _, _] = (*state).suspend_native;
        if branch_x17 == target_x9 {
            ctx.rip = target_x9;
        } else {
            let resume_pc: u64;
            core::arch::asm!(
                "adrp {0}, arm64ec_suspend_resume_trampoline",
                "add {0}, {0}, #:lo12:arm64ec_suspend_resume_trampoline",
                out(reg) resume_pc,
                options(pure, nomem, nostack, preserves_flags),
            );
            ctx.rip = resume_pc;
        }
        ffi::NtContinue(ptr::addr_of!(ctx).cast(), 0);
        core::arch::asm!("brk #0xf003", options(noreturn, nostack));
    }
}

unsafe fn raise_arm64ec_exception(
    state: *mut Arm64EcThreadState,
    chpe: *mut ChpeV2CpuAreaInfo,
    debug_pc: u64,
    seh_pc: u64,
    rec_pc: u64,
    desc: Arm64EcExceptionDesc,
) -> ! {
    // SAFETY: `(*state)` 保留 `seh_pc`（供 `ResetToConsistentState` 无损导出给 VEH/SEH），
    // `ctx.rip` 填 `debug_pc`（供 `NtRaiseException -> send_debug_event`/`DBG_CONTINUE`）。
    // 对全部 `first_chance` 保持 `InSimulation = 1`：调试器 `DBG_CONTINUE` 经 `NtContinue ->
    // usr2_handler -> BeginSimulation` 从 `debug_pc` 续跑；`DBG_EXCEPTION_NOT_HANDLED` 或无调试器
    // 经 `prepare_exception_arm64ec -> ResetToConsistentState` 完整导出 `EFLAGS.DF`/x87/YMM 与 `seh_pc`。
    unsafe {
        let mut rec = ExceptionRecord::default();
        rec.exception_code = desc.code;
        rec.exception_flags = desc.flags;
        rec.exception_address = rec_pc as usize as *mut c_void;
        rec.number_parameters = desc.num_params;
        rec.exception_information[0] = desc.params[0];
        rec.exception_information[1] = desc.params[1];

        (*state).registers.pc = seh_pc;
        let mut ctx = ContextAmd64::default();
        state_to_context_amd64(&*state, &mut ctx);
        ctx.rip = debug_pc;
        if desc.first_chance {
            ffi::NtRaiseException(ptr::addr_of!(rec).cast(), ptr::addr_of!(ctx).cast(), 1);
            (*chpe).in_simulation.store(0, Ordering::Release);
        } else {
            (*chpe).in_simulation.store(0, Ordering::Release);
            ffi::NtRaiseException(ptr::addr_of!(rec).cast(), ptr::addr_of!(ctx).cast(), 0);
        }
        ffi::RtlRaiseException(ptr::addr_of!(rec).cast());
        core::arch::asm!("brk #0xf005", options(noreturn, nostack));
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

        if exit_raw == ExecutionExit::SegmentLoad as u64 {
            apply_arm64ec_segment_load(&mut *state, detail, xta64::current_teb() as u64);
            reenter_packed(state, (*chpe).emulator_stack_base);
        }

        if exit_raw == ExecutionExit::Syscall as u64
            || (exit_raw == ExecutionExit::Interrupt as u64 && (detail & 0xff) == 0x2e)
        {
            if exit_raw == ExecutionExit::Interrupt as u64 {
                (*state).registers.pc = (*state).registers.pc.wrapping_add((detail >> 8) & 0xff);
            }
            dispatch_emulation_syscall(&*state, chpe);
        }

        match arm64ec_cold_exit_action(
            exit_raw,
            detail,
            (*state).registers.pc,
            (*state).registers.gpr[0],
            (*state).registers.gpr[1],
            (*state).floating_point.status,
        ) {
            Arm64EcColdAction::ResumeAt(next_pc) => {
                (*state).registers.pc = next_pc;
                reenter_packed(state, (*chpe).emulator_stack_base);
            }
            Arm64EcColdAction::Raise {
                debug_pc,
                seh_pc,
                rec_pc,
                desc,
            } => raise_arm64ec_exception(state, chpe, debug_pc, seh_pc, rec_pc, desc),
        }
    }
}

unsafe fn dispatch_emulation_syscall(
    state: &Arm64EcThreadState,
    chpe: *mut ChpeV2CpuAreaInfo,
) -> ! {
    // SAFETY: 先清零 `InSimulation` 再写客体栈（避免守卫页栈扩展误入 ResetToConsistentState），
    // 并经 AuxiliaryIAT 读取真实原生 ARM64 `ntdll!KiUserExceptionDispatcher` 地址后切栈尾跳。
    unsafe {
        (*chpe).in_simulation.store(0, Ordering::Release);
        let frame_addr =
            (state.registers.gpr[4] as usize).saturating_sub(size_of::<KiExceptionFrame>()) & !0xf;
        let frame = frame_addr as *mut KiExceptionFrame;
        frame.write_bytes(0, 1);
        state_to_arm64_context(state, xta64::current_teb() as u64, &mut (*frame).context);
        (*frame).record.exception_code = STATUS_EMULATION_SYSCALL;
        (*frame).record.exception_address = state.registers.pc as usize as *mut c_void;
        let dispatcher = KI_USER_EXCEPTION_DISPATCHER.load(Ordering::Acquire) as usize;
        if dispatcher == 0 {
            core::arch::asm!("brk #0xf006", options(noreturn, nostack));
        }
        core::arch::asm!(
            "b arm64ec_dispatch_syscall_to_ki",
            in("x0") frame_addr,
            in("x1") dispatcher,
            options(noreturn),
        );
    }
}

unsafe fn query_user_va_limit() -> u64 {
    let mut basic = SystemBasicInformation::default();
    let mut ret_len = 0u32;
    // SAFETY: 查询 `SystemBasicInformation` 获取当前内核/Wine 的 `MaximumUserModeAddress`。
    let st = unsafe {
        ffi::NtQuerySystemInformation(
            SYSTEM_BASIC_INFORMATION_CLASS,
            ptr::addr_of_mut!(basic).cast(),
            size_of::<SystemBasicInformation>() as u32,
            &mut ret_len,
        )
    };
    if st >= 0 && basic.maximum_user_mode_address != 0 {
        // `MaximumUserModeAddress` 为含端点地址（如 0x7fff_fffe_ffff），先钳位再转为排他 4 KiB 对齐上界。
        basic
            .maximum_user_mode_address
            .min(MAX_USER_VA_CAP - 1)
            .saturating_add(1)
            .next_multiple_of(4096)
    } else {
        MAX_USER_VA_CAP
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
    // SAFETY: 查询用户态 VA 上界、解析 `ntdll!#KiUserExceptionDispatcher`、读取 PEB->EcCodeBitMap，
    // 打开 `/dev/xta64` 并分配非 EC `RET` 桩。
    unsafe {
        let teb = xta64::current_teb();
        let peb = teb.add(TEB_PEB_OFFSET).cast::<*const u8>().read();
        let aux = ptr::read_volatile(ptr::addr_of!(ffi::__imp_KiUserExceptionDispatcher)) as u64;
        let resolved = pe::find_loaded_module(peb, b"ntdll.dll").and_then(|(nt_base, nt_size)| {
            let slice = core::slice::from_raw_parts(nt_base as *const u8, nt_size);
            pe::resolve_arm64ec_export(slice, nt_base as u64, b"KiUserExceptionDispatcher", aux)
        });
        KI_USER_EXCEPTION_DISPATCHER.store(resolved.unwrap_or(aux), Ordering::Release);

        let Ok(runtime_cfg) = env::read_process_config() else {
            return STATUS_INVALID_PARAMETER;
        };
        DISABLE_AVX.store(runtime_cfg.disable_avx, Ordering::Release);

        let va_limit = query_user_va_limit();
        ARM64EC_VA_LIMIT.store(va_limit, Ordering::Release);
        let bitmap = current_ec_bitmap();
        if bitmap == 0 {
            return STATUS_UNSUCCESSFUL;
        }
        let exec_cfg = ExecutionConfig {
            isa: EXECUTION_ISA_X64,
            tso_mode: runtime_cfg.tso_mode as u8,
            cpu_features: runtime_cfg.cpu_features(),
            native_code_bitmap: bitmap,
            native_code_va_limit: va_limit,
            ..ExecutionConfig::default()
        };
        let Ok(base) = xta64::open_prepare_map(&exec_cfg) else {
            return STATUS_UNSUCCESSFUL;
        };
        let stub = match xta64::alloc_rx_stub_page(0, &[(0, &[0xC3])]) {
            Ok(page) => page as u64,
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
pub extern "system" fn ProcessTerm(handle: *mut c_void, after: i32, _status: i32) {
    if after == 0 || !xta64::is_current_process(handle) {
        return;
    }
    let base = IMAGE_BASE.swap(0, Ordering::AcqRel);
    if base != 0 {
        ARM64EC_ENTER_PACKED.store(0, Ordering::Release);
        // SAFETY: 当前进程终止后置回调，不再有线程调用该映像。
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
        let base = match xta64::alloc_rw_page(0) {
            Ok(page) => page,
            Err(status) => return status,
        };
        let state = base.cast::<Arm64EcThreadState>();
        let doorbell_ptr = if (*chpe).suspend_doorbell.is_null() {
            let ptr = ptr::addr_of_mut!((*state).doorbell);
            (*chpe).suspend_doorbell = ptr;
            ptr
        } else {
            (*chpe).suspend_doorbell
        };
        (*state).init(xta64::current_teb() as u64, doorbell_ptr as u64);
        (*chpe).emulator_data[0] = base;
    }
    STATUS_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn ThreadTerm(handle: *mut c_void, _exit_code: i32) {
    if !xta64::is_current_thread(handle) {
        return;
    }
    // SAFETY: 仅在终止当前线程时释放自身 `emulator_data[0]` 关联页。
    unsafe {
        let chpe = current_chpe();
        if !chpe.is_null() {
            let base = (*chpe).emulator_data[0];
            if !base.is_null()
                && (*chpe).suspend_doorbell
                    == ptr::addr_of_mut!((*base.cast::<Arm64EcThreadState>()).doorbell)
            {
                (*chpe).suspend_doorbell = ptr::null_mut();
            }
            (*chpe).emulator_data[0] = ptr::null_mut();
            xta64::free_page(base);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BeginSimulation() {
    // SAFETY: 读取 Wine 填入的 `ChpeV2CpuAreaInfo->ContextAmd64`（含可选 XSTATE YMM 高位）切入 x64。
    unsafe {
        let chpe = current_chpe();
        if chpe.is_null() || (*chpe).context_amd64.is_null() || (*chpe).emulator_data[0].is_null() {
            core::arch::asm!("brk #0xf007", options(noreturn, nostack));
        }
        if ARM64EC_ENTER_PACKED.load(Ordering::Acquire) == 0 {
            core::arch::asm!("brk #0xf008", options(noreturn, nostack));
        }
        let state = (*chpe).emulator_data[0].cast::<Arm64EcThreadState>();
        (*state).segments.gs = xta64::current_teb() as u64;
        (*state).view.doorbell = (*chpe).suspend_doorbell as u64;
        load_arm64ec_entry_context(&*(*chpe).context_amd64, &mut *state);
        import_amd64_xstate((*chpe).context_amd64.cast_const(), &mut *state);
        // `arm64ec_reenter_packed` 负责以 Release 语义置位 `chpe->InSimulation = 1`。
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
        if !native_ctx.is_null() {
            let nctx = &*native_ctx.cast::<Arm64NtContext>();
            let (start, end) = exit_load_range();
            if (start..end).contains(&nctx.pc) {
                arm64_exit_fault_to_state(nctx, &mut *state);
            }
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
        let disable_avx = DISABLE_AVX.load(Ordering::Acquire);
        // SAFETY: Wine 按 `SYSTEM_CPU_INFORMATION` 布局传入非空指针。
        unsafe {
            update_processor_information(
                &mut *info.cast::<SystemCpuInformation>(),
                true,
                disable_avx,
            )
        };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn BTCpu64IsProcessorFeaturePresent(feature: u32) -> u8 {
    is_processor_feature_present(feature, true, DISABLE_AVX.load(Ordering::Acquire))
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
    after: i32,
    status: i32,
) {
    if after != 0 && status >= 0 {
        xta64::notify_code_range(addr, size);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn NotifyMapViewOfSection(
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
pub extern "system" fn NotifyMemoryAlloc(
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
pub extern "system" fn NotifyMemoryFree(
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
pub extern "system" fn NotifyMemoryProtect(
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
pub extern "system" fn NotifyUnmapViewOfSection(_base: *mut c_void, _after: i32, _status: i32) {
    // 解除映射已由 Sentry `HostMemory` 驱动 `shim` 自动回收对应页代码缓存。
}
