//! 标志位、x87/SSE 浮点、ARM64EC/WoW64 上下文与 CPU 特性换算。

use crate::abi::{
    Arm64EcThreadState, Arm64NtContext, CONTEXT_AMD64_CONTROL, CONTEXT_AMD64_FLOATING_POINT,
    CONTEXT_AMD64_FULL, CONTEXT_AMD64_INTEGER, CONTEXT_AMD64_SEGMENTS, CONTEXT_AMD64_XSTATE,
    CONTEXT_ARM64_FULL, CONTEXT_I386_EXTENDED_REGISTERS, CONTEXT_I386_FLOATING_POINT,
    CONTEXT_I386_FULL_EXT, ContextAmd64, ContextEx, STATUS_FLOAT_DENORMAL_OPERAND,
    STATUS_FLOAT_DIVIDE_BY_ZERO, STATUS_FLOAT_INEXACT_RESULT, STATUS_FLOAT_INVALID_OPERATION,
    STATUS_FLOAT_OVERFLOW, STATUS_FLOAT_STACK_CHECK, STATUS_FLOAT_UNDERFLOW,
    STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_SUCCESS, SystemCpuInformation,
    WOW64_CPURESERVED_FLAG_RESET_STATE, Wow64Context, Wow64CpuReserved, Wow64ThreadState,
    XSTATE_MASK_AVX, XStateArea, XmmSaveArea32,
};
use asl_abi_shim::{
    EXECUTION_SEG_CS, EXECUTION_SEG_DS, EXECUTION_SEG_ES, EXECUTION_SEG_FS, EXECUTION_SEG_GS,
    EXECUTION_SEG_SS, ExecutionFloatingPoint, ExecutionRegisters, decode_segment_load,
};
use core::{mem::size_of, ptr};

const LINUX_FPE_INTDIV: u64 = 1;
pub(crate) const LINUX_FPE_FLTDIV: u64 = 3;
const LINUX_FPE_FLTOVF: u64 = 4;
const LINUX_FPE_FLTUND: u64 = 5;
const LINUX_FPE_FLTRES: u64 = 6;
pub(crate) const LINUX_FPE_FLTINV: u64 = 7;
const LINUX_FPE_FLTSUB: u64 = 8;

/// x64 `RFLAGS`（CF=0, ZF=6, SF=7, OF=11）-> ARM64 `CPSR/NZCV`（N=31, Z=30, C=29, V=28）。
#[inline]
pub const fn rflags_to_nzcv(rflags: u64) -> u32 {
    let cf = (rflags & 1) as u32;
    let zf = ((rflags >> 6) & 1) as u32;
    let sf = ((rflags >> 7) & 1) as u32;
    let of = ((rflags >> 11) & 1) as u32;
    (sf << 31) | (zf << 30) | (cf << 29) | (of << 28)
}

/// ARM64 `CPSR/NZCV` -> x64 `RFLAGS`（保留位 bit 1 = 1，清 `DF = 0`）。
#[inline]
pub const fn nzcv_to_rflags(nzcv: u32) -> u64 {
    let cf = ((nzcv >> 29) & 1) as u64;
    let zf = ((nzcv >> 30) & 1) as u64;
    let sf = ((nzcv >> 31) & 1) as u64;
    let of = ((nzcv >> 28) & 1) as u64;
    0x2 | cf | (zf << 6) | (sf << 7) | (of << 11)
}

/// `FXSAVE` 8 位缩写 FTW（1=非空, 0=空）-> 物理 16 位 FTW（`0b11`=空, `0b00`=有效）。
#[inline]
pub const fn abridged_to_full_ftw(abridged: u8) -> u16 {
    let mut full = 0u16;
    let mut i = 0u32;
    while i < 8 {
        if ((abridged >> i) & 1) == 0 {
            full |= 0b11u16 << (i * 2);
        }
        i += 1;
    }
    full
}

/// 物理 16 位 FTW -> `FXSAVE` 8 位缩写 FTW。
#[inline]
pub const fn full_to_abridged_ftw(full: u16) -> u8 {
    let mut abridged = 0u8;
    let mut i = 0u32;
    while i < 8 {
        if ((full >> (i * 2)) & 0b11) != 0b11 {
            abridged |= 1u8 << i;
        }
        i += 1;
    }
    abridged
}

pub fn fp_to_xmm_save(
    regs: &ExecutionRegisters,
    fp: &ExecutionFloatingPoint,
    xmm_count: usize,
    out: &mut XmmSaveArea32,
) {
    let fcw = fp.status as u16;
    let fsw = (fp.status >> 16) as u16;
    let ftw = (fp.status >> 32) as u16;
    let fop = (fp.status >> 48) as u16;
    let top = ((fsw >> 11) & 7) as usize;
    out.control_word = fcw;
    out.status_word = fsw;
    out.tag_word = full_to_abridged_ftw(ftw);
    out.error_opcode = fop;
    out.error_offset = fp.ip as u32;
    out.error_selector = fp.selectors as u16;
    out.data_offset = fp.dp as u32;
    out.data_selector = (fp.selectors >> 16) as u16;
    out.mx_csr = fp.mxcsr;
    out.mx_csr_mask = 0xffff;
    for k in 0..8 {
        out.float_registers[k] = fp.values[(top + k) & 7];
    }
    out.xmm_registers[..xmm_count].copy_from_slice(&regs.vectors[..xmm_count]);
}

pub fn xmm_save_to_fp(
    src: &XmmSaveArea32,
    xmm_count: usize,
    regs: &mut ExecutionRegisters,
    fp: &mut ExecutionFloatingPoint,
) {
    let top = ((src.status_word >> 11) & 7) as usize;
    let full_ftw = abridged_to_full_ftw(src.tag_word);
    fp.status = u64::from(src.control_word)
        | (u64::from(src.status_word) << 16)
        | (u64::from(full_ftw) << 32)
        | (u64::from(src.error_opcode) << 48);
    fp.selectors = u32::from(src.error_selector) | (u32::from(src.data_selector) << 16);
    fp.mxcsr = src.mx_csr;
    fp.ip = u64::from(src.error_offset);
    fp.dp = u64::from(src.data_offset);
    for k in 0..8 {
        fp.values[(top + k) & 7] = src.float_registers[k];
    }
    regs.vectors[..xmm_count].copy_from_slice(&src.xmm_registers[..xmm_count]);
}

pub fn state_to_context_amd64(state: &Arm64EcThreadState, ctx: &mut ContextAmd64) {
    ctx.context_flags |= CONTEXT_AMD64_FULL | CONTEXT_AMD64_SEGMENTS;
    ctx.gpr = state.registers.gpr;
    ctx.rip = state.registers.pc;
    ctx.eflags = (state.registers.flags as u32) | 2;
    ctx.mx_csr = state.floating_point.mxcsr;
    ctx.seg_es = state.segments.selectors[EXECUTION_SEG_ES as usize];
    ctx.seg_cs = state.segments.selectors[EXECUTION_SEG_CS as usize];
    ctx.seg_ss = state.segments.selectors[EXECUTION_SEG_SS as usize];
    ctx.seg_ds = state.segments.selectors[EXECUTION_SEG_DS as usize];
    ctx.seg_fs = state.segments.selectors[EXECUTION_SEG_FS as usize];
    ctx.seg_gs = state.segments.selectors[EXECUTION_SEG_GS as usize];
    fp_to_xmm_save(
        &state.registers,
        &state.floating_point,
        16,
        &mut ctx.flt_save,
    );
}

/// 校验 Windows `ContextFlags` 是否同时含架构基位与目标子段位（严禁仅判 `& MASK != 0`）。
#[inline]
const fn has_context_flag(flags: u32, mask: u32) -> bool {
    (flags & mask) == mask
}

pub fn context_amd64_to_state(ctx: &ContextAmd64, state: &mut Arm64EcThreadState) {
    let flags = ctx.context_flags;
    let load_all = flags == 0;
    if load_all || has_context_flag(flags, CONTEXT_AMD64_INTEGER) {
        state.registers.gpr = ctx.gpr;
    }
    if load_all || has_context_flag(flags, CONTEXT_AMD64_CONTROL) {
        state.registers.gpr[4] = ctx.gpr[4];
        state.registers.pc = ctx.rip;
        state.registers.flags = u64::from(ctx.eflags | 2);
        state.segments.selectors[EXECUTION_SEG_CS as usize] = ctx.seg_cs;
        state.segments.selectors[EXECUTION_SEG_SS as usize] = ctx.seg_ss;
    }
    if load_all || has_context_flag(flags, CONTEXT_AMD64_SEGMENTS) {
        state.segments.selectors[EXECUTION_SEG_ES as usize] = ctx.seg_es;
        state.segments.selectors[EXECUTION_SEG_DS as usize] = ctx.seg_ds;
        state.segments.selectors[EXECUTION_SEG_FS as usize] = ctx.seg_fs;
        state.segments.selectors[EXECUTION_SEG_GS as usize] = ctx.seg_gs;
    }
    if load_all || has_context_flag(flags, CONTEXT_AMD64_FLOATING_POINT) {
        xmm_save_to_fp(
            &ctx.flt_save,
            16,
            &mut state.registers,
            &mut state.floating_point,
        );
        state.floating_point.mxcsr = ctx.mx_csr;
    }
}

/// 载入 ARM64EC `ContextAmd64` 至 `state`；当 Wine 11.16 `ntdll!context_arm_to_x64`
/// 仅填充 `MxCsr` 并将 `FltSave` 清零（`control_word == 0`）时，保留完整既有 x87 状态
/// （`status`/`selectors`/`ip`/`dp`/`values[0..8]`），避免 `FTW`/`TOP` 与零值栈撕裂，
/// 同时仍导入 `ctx.mx_csr` 与 `xmm0..15`。
pub fn load_arm64ec_entry_context(ctx: &ContextAmd64, state: &mut Arm64EcThreadState) {
    let flags = ctx.context_flags;
    let loads_fp = flags == 0 || has_context_flag(flags, CONTEXT_AMD64_FLOATING_POINT);
    let preserve_x87 = loads_fp && ctx.flt_save.control_word == 0;
    let prev_fp = preserve_x87.then(|| state.floating_point.clone());
    context_amd64_to_state(ctx, state);
    if let Some(prev) = prev_fp {
        let new_mxcsr = state.floating_point.mxcsr;
        state.floating_point = prev;
        state.floating_point.mxcsr = new_mxcsr;
    }
}

/// 在额外配对挂起保护下执行远端 WoW64 上下文同步，消除与并发 `NtResumeThread` 的竞态。
///
/// 若 `suspend()` 返回 `Ok(0)`，说明目标线程已在两次挂起之间被并发恢复，此时跳过读/写并
/// 立即执行配对 `resume()`；否则在 `guard_prev >= 1` 期间完成 `sync()` 后再配对 `resume()`。
pub fn with_paired_suspend(
    mut suspend: impl FnMut() -> Result<u32, i32>,
    sync: impl FnOnce() -> i32,
    resume: impl FnOnce() -> i32,
) -> i32 {
    let guard_prev = match suspend() {
        Ok(prev) => prev,
        Err(status) => return status,
    };
    let result = if guard_prev != 0 {
        sync()
    } else {
        STATUS_SUCCESS
    };
    let resume_st = resume();
    if result < 0 { result } else { resume_st }
}

/// 定位 `ContextAmd64` 后附的合法 AVX `XStateArea`（校验正偏移、长度与 compaction 掩码）。
///
/// # Safety
///
/// 调用方须保证 `ctx` 非空，且当 `(ctx.context_flags & CONTEXT_AMD64_XSTATE) == CONTEXT_AMD64_XSTATE`
/// 时其后存在合法 `CONTEXT_EX`。
unsafe fn locate_avx_xstate(ctx: *const ContextAmd64) -> Option<*mut XStateArea> {
    // SAFETY: 见函数前提；同时校验架构基位与 XSTATE 子位（避免仅命中 `CONTEXT_AMD64` 越界），
    // 并校验正偏移、容量与 compaction 掩码。
    unsafe {
        if !has_context_flag((*ctx).context_flags, CONTEXT_AMD64_XSTATE) {
            return None;
        }
        let ex = ctx.add(1).cast::<ContextEx>();
        let offset = (*ex).xstate.offset;
        if offset <= 0 || ((*ex).xstate.length as usize) < size_of::<XStateArea>() {
            return None;
        }
        let xstate = (ex.cast::<u8>())
            .offset(offset as isize)
            .cast::<XStateArea>();
        let compaction = (*xstate).compaction_mask;
        if compaction != 0 && (compaction & XSTATE_MASK_AVX) == 0 {
            return None;
        }
        Some(xstate.cast_mut())
    }
}

/// 若 `ctx` 紧随合法 `CONTEXT_EX` + `XSTATE` 区域，将 YMM 高 128 位导出至其中。
///
/// # Safety
///
/// 调用方须保证当 `(ctx.context_flags & CONTEXT_AMD64_XSTATE) == CONTEXT_AMD64_XSTATE` 时，`ctx` 之后存在
/// Wine/Windows 分配的合法 `CONTEXT_EX` 与其指向的 `XStateArea`。
pub unsafe fn export_amd64_xstate(state: &Arm64EcThreadState, ctx: *mut ContextAmd64) {
    // SAFETY: `locate_avx_xstate` 已校验正偏移、容量与 compaction 掩码。
    unsafe {
        if let Some(xstate) = locate_avx_xstate(ctx.cast_const()) {
            (*xstate).mask |= XSTATE_MASK_AVX;
            (*xstate).ymm_high = *state.registers.vectors[16..32].as_ptr().cast();
        }
    }
}

/// 若 `ctx` 紧随合法 `CONTEXT_EX` + `XSTATE` 区域，对称导入 YMM 高 128 位（未置 AVX 位时清零）。
///
/// # Safety
///
/// 与 [`export_amd64_xstate`] 相同。
pub unsafe fn import_amd64_xstate(ctx: *const ContextAmd64, state: &mut Arm64EcThreadState) {
    // SAFETY: `locate_avx_xstate` 已校验正偏移、容量与 compaction 掩码。
    unsafe {
        if let Some(xstate) = locate_avx_xstate(ctx) {
            if ((*xstate).mask & XSTATE_MASK_AVX) != 0 {
                state.registers.vectors[16..32].copy_from_slice(&(*xstate).ymm_high);
            } else {
                state.registers.vectors[16..32].fill([0; 16]);
            }
        }
    }
}

/// 将 `Arm64EcThreadState` 映射回 ARM64EC 寄存器布局的 `ARM64_NT_CONTEXT`（先清零避免残留宿主帧）。
pub fn state_to_arm64_context(state: &Arm64EcThreadState, teb: u64, out: &mut Arm64NtContext) {
    let g = &state.registers.gpr;
    *out = Arm64NtContext::default();
    out.context_flags = CONTEXT_ARM64_FULL;
    out.cpsr = rflags_to_nzcv(state.registers.flags);
    out.x[0] = g[1]; // RCX
    out.x[1] = g[2]; // RDX
    out.x[2] = g[8]; // R8
    out.x[3] = g[9]; // R9
    out.x[4] = g[10]; // R10
    out.x[5] = g[11]; // R11
    out.x[8] = g[0]; // RAX
    out.x[18] = teb;
    out.x[19] = g[12]; // R12
    out.x[20] = g[13]; // R13
    out.x[21] = g[14]; // R14
    out.x[22] = g[15]; // R15
    out.x[25] = g[6]; // RSI
    out.x[26] = g[7]; // RDI
    out.x[27] = g[3]; // RBX
    out.fp = g[5]; // RBP
    out.sp = g[4]; // RSP
    out.pc = state.registers.pc;
    out.v[..16].copy_from_slice(&state.registers.vectors[..16]);
}

/// 处理 64 位 ARM64EC 的 `ExecutionExit::SegmentLoad`（如 `mov %eax, %es/%ds/%gs` 或 `pop %fs/%gs`）：
/// 提交新段选择子、`RIP += length`、`RSP += pop_bytes`，并始终保持 `segments.gs` 指向当前线程 TEB（绝不清零）。
pub fn apply_arm64ec_segment_load(state: &mut Arm64EcThreadState, detail: u64, teb: u64) {
    let load = decode_segment_load(detail);
    if let Some(slot) = state.segments.selectors.get_mut(usize::from(load.segment)) {
        *slot = load.selector;
    }
    state.registers.pc = state.registers.pc.wrapping_add(u64::from(load.length));
    if load.pop_bytes != 0 {
        state.registers.gpr[4] = state.registers.gpr[4].wrapping_add(u64::from(load.pop_bytes));
    }
    state.segments.gs = teb;
}

/// 当故障恰落在 `ExitFunctionEC` 受保护访存窗口内时，从实时 `native_ctx` 重建 `state.registers`。
pub fn arm64_exit_fault_to_state(native_ctx: &Arm64NtContext, state: &mut Arm64EcThreadState) {
    let g = &mut state.registers.gpr;
    g[0] = native_ctx.x[8]; // RAX
    g[1] = native_ctx.x[0]; // RCX
    g[2] = native_ctx.x[1]; // RDX
    g[3] = native_ctx.x[27]; // RBX
    g[4] = native_ctx.x[16]; // RSP (saved in x16 before sp switch)
    g[5] = native_ctx.fp; // RBP
    g[6] = native_ctx.x[25]; // RSI
    g[7] = native_ctx.x[26]; // RDI
    g[8] = native_ctx.x[2]; // R8
    g[9] = native_ctx.x[3]; // R9
    g[10] = native_ctx.x[4]; // R10
    g[11] = native_ctx.x[5]; // R11
    g[12] = native_ctx.x[19]; // R12
    g[13] = native_ctx.x[20]; // R13
    g[14] = native_ctx.x[21]; // R14
    g[15] = native_ctx.x[22]; // R15
    state.registers.pc = native_ctx.x[9];
    state.registers.flags = nzcv_to_rflags(native_ctx.x[6] as u32);
    state.registers.vectors[..16].copy_from_slice(&native_ctx.v[..16]);
}

pub fn state_to_wow64_context(state: &Wow64ThreadState, ctx: &mut Wow64Context) {
    ctx.context_flags |= CONTEXT_I386_FULL_EXT;
    let g = &state.registers.gpr;
    ctx.eax = g[0] as u32;
    ctx.ecx = g[1] as u32;
    ctx.edx = g[2] as u32;
    ctx.ebx = g[3] as u32;
    ctx.esp = g[4] as u32;
    ctx.ebp = g[5] as u32;
    ctx.esi = g[6] as u32;
    ctx.edi = g[7] as u32;
    ctx.eip = state.registers.pc as u32;
    ctx.eflags = (state.registers.flags as u32) | 2;
    ctx.seg_es = u32::from(state.segments.selectors[EXECUTION_SEG_ES as usize]);
    ctx.seg_cs = u32::from(state.segments.selectors[EXECUTION_SEG_CS as usize]);
    ctx.seg_ss = u32::from(state.segments.selectors[EXECUTION_SEG_SS as usize]);
    ctx.seg_ds = u32::from(state.segments.selectors[EXECUTION_SEG_DS as usize]);
    ctx.seg_fs = u32::from(state.segments.selectors[EXECUTION_SEG_FS as usize]);
    ctx.seg_gs = u32::from(state.segments.selectors[EXECUTION_SEG_GS as usize]);

    let fp = &state.floating_point;
    let fsw = (fp.status >> 16) as u16;
    let top = ((fsw >> 11) & 7) as usize;
    ctx.float_save.control_word = u32::from(fp.status as u16);
    ctx.float_save.status_word = u32::from(fsw);
    ctx.float_save.tag_word = u32::from((fp.status >> 32) as u16);
    ctx.float_save.error_offset = fp.ip as u32;
    ctx.float_save.error_selector = u32::from(fp.selectors as u16);
    ctx.float_save.data_offset = fp.dp as u32;
    ctx.float_save.data_selector = u32::from((fp.selectors >> 16) as u16);
    for k in 0..8 {
        ctx.float_save.register_area[k * 10..k * 10 + 10]
            .copy_from_slice(&fp.values[(top + k) & 7][..10]);
    }
    let mut fx = XmmSaveArea32::default();
    fp_to_xmm_save(&state.registers, fp, 8, &mut fx);
    // SAFETY: `XmmSaveArea32` 为 512 字节 POD，与 `extended_registers` 尺寸一致。
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::addr_of!(fx).cast::<u8>(),
            ctx.extended_registers.as_mut_ptr(),
            size_of::<XmmSaveArea32>(),
        );
    }
}

/// 消费 `WOW64_CPURESERVED_FLAG_RESET_STATE` 并将 `*ctx` 载入 `state`。
///
/// 供 `BTCpuSimulate` 入场与 `Retry`/系统调用重载路径共用，避免入场残留 `RESET_STATE`
/// 导致后续信号中断 `ExecutionExit::Retry` 将线程回滚至初始上下文（如 `LdrInitializeThunk`）。
pub fn consume_wow64_reset_state(
    cpu: &mut Wow64CpuReserved,
    ctx: &Wow64Context,
    state: &mut Wow64ThreadState,
) {
    cpu.flags &= !WOW64_CPURESERVED_FLAG_RESET_STATE;
    wow64_context_to_state(ctx, state);
}

pub fn wow64_context_to_state(ctx: &Wow64Context, state: &mut Wow64ThreadState) {
    state.registers.gpr[0] = u64::from(ctx.eax);
    state.registers.gpr[1] = u64::from(ctx.ecx);
    state.registers.gpr[2] = u64::from(ctx.edx);
    state.registers.gpr[3] = u64::from(ctx.ebx);
    state.registers.gpr[4] = u64::from(ctx.esp);
    state.registers.gpr[5] = u64::from(ctx.ebp);
    state.registers.gpr[6] = u64::from(ctx.esi);
    state.registers.gpr[7] = u64::from(ctx.edi);
    state.registers.pc = u64::from(ctx.eip);
    state.registers.flags = u64::from(ctx.eflags | 2);
    state.segments.selectors = [
        ctx.seg_es as u16,
        ctx.seg_cs as u16,
        ctx.seg_ss as u16,
        ctx.seg_ds as u16,
        ctx.seg_fs as u16,
        ctx.seg_gs as u16,
    ];
    wow64_fpu_to_state(ctx, state);
}

pub fn wow64_fpu_to_state(ctx: &Wow64Context, state: &mut Wow64ThreadState) {
    let flags = ctx.context_flags;
    let load_ext = flags == 0 || has_context_flag(flags, CONTEXT_I386_EXTENDED_REGISTERS);
    let mut fop = (state.floating_point.status >> 48) as u16;
    if load_ext {
        let mut fx = XmmSaveArea32::default();
        // SAFETY: `extended_registers` 为 512 字节字节数组，`XmmSaveArea32` 为同尺寸 POD。
        unsafe {
            ptr::copy_nonoverlapping(
                ctx.extended_registers.as_ptr(),
                ptr::addr_of_mut!(fx).cast::<u8>(),
                size_of::<XmmSaveArea32>(),
            );
        }
        xmm_save_to_fp(&fx, 8, &mut state.registers, &mut state.floating_point);
        fop = fx.error_opcode;
    }
    if flags == 0 || has_context_flag(flags, CONTEXT_I386_FLOATING_POINT) {
        let fsw = ctx.float_save.status_word as u16;
        let top = ((fsw >> 11) & 7) as usize;
        state.floating_point.status = u64::from(ctx.float_save.control_word as u16)
            | (u64::from(fsw) << 16)
            | (u64::from(ctx.float_save.tag_word as u16) << 32)
            | (u64::from(fop) << 48);
        state.floating_point.ip = u64::from(ctx.float_save.error_offset);
        state.floating_point.dp = u64::from(ctx.float_save.data_offset);
        state.floating_point.selectors = u32::from(ctx.float_save.error_selector as u16)
            | (u32::from(ctx.float_save.data_selector as u16) << 16);
        for k in 0..8 {
            let slot = &mut state.floating_point.values[(top + k) & 7];
            slot[..10].copy_from_slice(&ctx.float_save.register_area[k * 10..k * 10 + 10]);
            slot[10..16].fill(0);
        }
    }
}

const X87_FCW_IM: u16 = 0x0001;
const X87_FSW_IE_SF: u16 = 0x0041;

/// 将 Linux `FPE_*` `si_code` 与打包 x87 状态（低 16 位 FCW、次低 16 位 FSW）映射为 Win32 `STATUS_FLOAT_*`。
///
/// 对齐 Wine 11.16 `signal_i386.c:1782-1790` / `signal_x86_64.c:2450`：当 `FPE_FLTINV` 由未屏蔽
/// x87 栈溢出/下溢触发（`FCW.IM == 0` 且 `FSW.IE | FSW.SF` 同时置位）时回报 `STATUS_FLOAT_STACK_CHECK`。
#[inline]
pub const fn linux_fpe_to_ntstatus(si_code: u64, fp_status: u64) -> i32 {
    let fcw = fp_status as u16;
    let fsw = (fp_status >> 16) as u16;
    match si_code {
        LINUX_FPE_INTDIV => STATUS_INTEGER_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTDIV => STATUS_FLOAT_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTOVF => STATUS_FLOAT_OVERFLOW,
        LINUX_FPE_FLTUND => STATUS_FLOAT_UNDERFLOW,
        LINUX_FPE_FLTRES => STATUS_FLOAT_INEXACT_RESULT,
        LINUX_FPE_FLTINV if (fcw & X87_FCW_IM) == 0 && (fsw & X87_FSW_IE_SF) == X87_FSW_IE_SF => {
            STATUS_FLOAT_STACK_CHECK
        }
        LINUX_FPE_FLTINV => STATUS_FLOAT_INVALID_OPERATION,
        LINUX_FPE_FLTSUB => STATUS_FLOAT_STACK_CHECK,
        _ => STATUS_FLOAT_DENORMAL_OPERAND,
    }
}

/// 与 `runtime/executor/rust/src/helpers/cpuid.rs` 及 Wine 11.16 `include/winnt.h` `PF_*`
/// 精确位号一致的真实特性回报（`PF_XSAVE_ENABLED=17`/`PF_AVX=39`/`PF_AVX2=40` 受 `disable_avx` 门控）。
#[inline]
pub const fn is_processor_feature_present(feature: u32, is_64bit: bool, disable_avx: bool) -> u8 {
    match feature {
        // CX8(2), MMX(3), SSE(6), RDTSC(8), SSE2(10), NX(12), SSE3(13), FASTFAIL(23),
        // RDTSCP(32), SSSE3(36), SSE4.1(37), SSE4.2(38), BMI2(60)
        2 | 3 | 6 | 8 | 10 | 12 | 13 | 23 | 32 | 36 | 37 | 38 | 60 => 1,
        // CMPXCHG16B(14) 仅 64 位
        14 => is_64bit as u8,
        // XSAVE(17), AVX(39), AVX2(40) 受 ASL_XTA64_DISABLE_AVX 门控
        17 | 39 | 40 => (!disable_avx) as u8,
        _ => 0,
    }
}

/// 按 Wine 11.16 `dlls/ntdll/unix/system.c` 与 `shim` CPUID 模型填充 `SYSTEM_CPU_INFORMATION`
/// （保留 Wine 预填的 `maximum_processors`；32 位 `ProcessorFeatureBits` 中仅 `CPU_FEATURE_XSAVE`
/// `0x0080_0000` / `KF_XSTATE` 受 `disable_avx` 门控，AVX/AVX2 由 `PF_AVX`/`PF_AVX2` 与 `CPUID` 广告）。
pub fn update_processor_information(
    info: &mut SystemCpuInformation,
    is_64bit: bool,
    disable_avx: bool,
) {
    info.processor_architecture = if is_64bit { 9 } else { 0 };
    info.processor_level = 6;
    info.processor_revision = 0x4501;
    // Wine / Windows `SYSTEM_CPU_INFORMATION.ProcessorFeatureBits`（`CPU_FEATURE_*`）精确位定义：
    const CPU_FEATURE_VME: u32 = 0x0000_0005;
    const CPU_FEATURE_TSC: u32 = 0x0000_0002;
    const CPU_FEATURE_CMOV: u32 = 0x0000_0008;
    const CPU_FEATURE_PGE: u32 = 0x0000_0014;
    const CPU_FEATURE_PSE: u32 = 0x0000_0024;
    const CPU_FEATURE_MTRR: u32 = 0x0000_0040;
    const CPU_FEATURE_CX8: u32 = 0x0000_0080;
    const CPU_FEATURE_MMX: u32 = 0x0000_0100;
    const CPU_FEATURE_X86: u32 = 0x0000_0200;
    const CPU_FEATURE_PAT: u32 = 0x0000_0400;
    const CPU_FEATURE_FXSR: u32 = 0x0000_0800;
    const CPU_FEATURE_SEP: u32 = 0x0000_1000;
    const CPU_FEATURE_SSE: u32 = 0x0000_2000;
    const CPU_FEATURE_SSSE3: u32 = 0x0000_8000;
    const CPU_FEATURE_SSE2: u32 = 0x0001_0000;
    const CPU_FEATURE_SSE3: u32 = 0x0008_0000;
    const CPU_FEATURE_CX128: u32 = 0x0010_0000;
    const CPU_FEATURE_PAE: u32 = 0x0020_0000;
    const CPU_FEATURE_XSAVE: u32 = 0x0080_0000;
    const CPU_FEATURE_SSE41: u32 = 0x0100_0000;
    const CPU_FEATURE_SSE42: u32 = 0x0200_0000;
    const CPU_FEATURE_NX: u32 = 0x2000_0000;

    const COMMON_BITS: u32 = CPU_FEATURE_VME
        | CPU_FEATURE_TSC
        | CPU_FEATURE_CMOV
        | CPU_FEATURE_PGE
        | CPU_FEATURE_PSE
        | CPU_FEATURE_MTRR
        | CPU_FEATURE_CX8
        | CPU_FEATURE_MMX
        | CPU_FEATURE_X86
        | CPU_FEATURE_PAT
        | CPU_FEATURE_FXSR
        | CPU_FEATURE_SSE
        | CPU_FEATURE_SSSE3
        | CPU_FEATURE_SSE2
        | CPU_FEATURE_SSE3
        | CPU_FEATURE_PAE
        | CPU_FEATURE_SSE41
        | CPU_FEATURE_SSE42
        | CPU_FEATURE_NX;
    let mut bits = if is_64bit {
        COMMON_BITS | CPU_FEATURE_SEP | CPU_FEATURE_CX128
    } else {
        COMMON_BITS
    };
    if !disable_avx {
        bits |= CPU_FEATURE_XSAVE;
    }
    info.processor_feature_bits = bits;
}
