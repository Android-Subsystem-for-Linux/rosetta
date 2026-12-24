//! 标志位、x87/SSE 浮点、ARM64EC/WoW64 上下文与 CPU 特性换算。

use crate::abi::{
    Arm64EcThreadState, Arm64NtContext, CONTEXT_AMD64_FULL, CONTEXT_AMD64_SEGMENTS,
    CONTEXT_AMD64_XSTATE, CONTEXT_ARM64_FULL, CONTEXT_I386, CONTEXT_I386_CONTROL,
    CONTEXT_I386_DEBUG_REGISTERS, CONTEXT_I386_EXTENDED_REGISTERS, CONTEXT_I386_FLOATING_POINT,
    CONTEXT_I386_INTEGER, CONTEXT_I386_SEGMENTS, ContextAmd64, ContextEx, STATUS_ACCESS_VIOLATION,
    STATUS_ASSERTION_FAILURE, STATUS_BREAKPOINT, STATUS_FLOAT_DENORMAL_OPERAND,
    STATUS_FLOAT_DIVIDE_BY_ZERO, STATUS_FLOAT_INEXACT_RESULT, STATUS_FLOAT_INVALID_OPERATION,
    STATUS_FLOAT_OVERFLOW, STATUS_FLOAT_STACK_CHECK, STATUS_FLOAT_UNDERFLOW,
    STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_STACK_BUFFER_OVERRUN, SystemCpuInformation, Wow64Context,
    Wow64ThreadState, XSTATE_MASK_AVX, XStateArea, XmmSaveArea32,
};
use asl_abi_shim::{
    EXECUTION_SEG_CS, EXECUTION_SEG_DS, EXECUTION_SEG_ES, EXECUTION_SEG_FS, EXECUTION_SEG_GS,
    EXECUTION_SEG_SS, ExecutionFloatingPoint, ExecutionRegisters,
};
use core::{mem::size_of, ptr};

const LINUX_FPE_INTDIV: u64 = 1;
const LINUX_FPE_FLTDIV: u64 = 3;
const LINUX_FPE_FLTOVF: u64 = 4;
const LINUX_FPE_FLTUND: u64 = 5;
const LINUX_FPE_FLTRES: u64 = 6;
const LINUX_FPE_FLTINV: u64 = 7;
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

pub fn context_amd64_to_state(ctx: &ContextAmd64, state: &mut Arm64EcThreadState) {
    state.registers.gpr = ctx.gpr;
    state.registers.pc = ctx.rip;
    state.registers.flags = u64::from(ctx.eflags | 2);
    state.segments.selectors = [
        ctx.seg_es, ctx.seg_cs, ctx.seg_ss, ctx.seg_ds, ctx.seg_fs, ctx.seg_gs,
    ];
    xmm_save_to_fp(
        &ctx.flt_save,
        16,
        &mut state.registers,
        &mut state.floating_point,
    );
    state.floating_point.mxcsr = ctx.mx_csr;
}

/// 若 `ctx` 紧随合法 `CONTEXT_EX` + `XSTATE` 区域，将 YMM 高 128 位导出至其中。
///
/// # Safety
///
/// 调用方须保证当 `ctx.context_flags & CONTEXT_AMD64_XSTATE != 0` 时，`ctx` 之后存在
/// Wine/Windows 分配的合法 `CONTEXT_EX` 与其指向的 `XStateArea`。
pub unsafe fn export_amd64_xstate(state: &Arm64EcThreadState, ctx: *mut ContextAmd64) {
    // SAFETY: 仅在调用方已声明 `CONTEXT_AMD64_XSTATE` 且长度覆盖 `XStateArea` 时写入。
    unsafe {
        if ((*ctx).context_flags & CONTEXT_AMD64_XSTATE) == 0 {
            return;
        }
        let ex = ctx.add(1).cast::<ContextEx>();
        if ((*ex).xstate.length as usize) < size_of::<XStateArea>() {
            return;
        }
        let xstate = (ex.cast::<u8>())
            .offset((*ex).xstate.offset as isize)
            .cast::<XStateArea>();
        (*xstate).mask |= XSTATE_MASK_AVX;
        (*xstate).ymm_high = *state.registers.vectors[16..32].as_ptr().cast();
    }
}

/// 将 `Arm64EcThreadState` 映射回 ARM64EC 寄存器布局的 `ARM64_NT_CONTEXT`。
pub fn state_to_arm64_context(state: &Arm64EcThreadState, teb: u64, out: &mut Arm64NtContext) {
    let g = &state.registers.gpr;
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

pub fn state_to_wow64_context(state: &Wow64ThreadState, ctx: &mut Wow64Context) {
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
    let fsw = ctx.float_save.status_word as u16;
    let top = ((fsw >> 11) & 7) as usize;
    state.floating_point.status = u64::from(ctx.float_save.control_word as u16)
        | (u64::from(fsw) << 16)
        | (u64::from(ctx.float_save.tag_word as u16) << 32)
        | (u64::from(fx.error_opcode) << 48);
    for k in 0..8 {
        let slot = &mut state.floating_point.values[(top + k) & 7];
        slot[..10].copy_from_slice(&ctx.float_save.register_area[k * 10..k * 10 + 10]);
        slot[10..16].fill(0);
    }
}

pub fn copy_wow64_context_masked(dst: &mut Wow64Context, src: &Wow64Context, flags: u32) {
    if (flags & CONTEXT_I386_CONTROL & !CONTEXT_I386) != 0 {
        dst.ebp = src.ebp;
        dst.eip = src.eip;
        dst.seg_cs = src.seg_cs;
        dst.eflags = src.eflags;
        dst.esp = src.esp;
        dst.seg_ss = src.seg_ss;
    }
    if (flags & CONTEXT_I386_INTEGER & !CONTEXT_I386) != 0 {
        dst.edi = src.edi;
        dst.esi = src.esi;
        dst.ebx = src.ebx;
        dst.edx = src.edx;
        dst.ecx = src.ecx;
        dst.eax = src.eax;
    }
    if (flags & CONTEXT_I386_SEGMENTS & !CONTEXT_I386) != 0 {
        dst.seg_gs = src.seg_gs;
        dst.seg_fs = src.seg_fs;
        dst.seg_es = src.seg_es;
        dst.seg_ds = src.seg_ds;
    }
    if (flags & CONTEXT_I386_FLOATING_POINT & !CONTEXT_I386) != 0 {
        dst.float_save = src.float_save;
    }
    if (flags & CONTEXT_I386_DEBUG_REGISTERS & !CONTEXT_I386) != 0 {
        dst.dr = src.dr;
    }
    if (flags & CONTEXT_I386_EXTENDED_REGISTERS & !CONTEXT_I386) != 0 {
        dst.extended_registers = src.extended_registers;
    }
}

/// 将 Windows 软件中断向量（`INT 0x29`/`0x2C`/`0x2D` 等）映射为 NTSTATUS。
#[inline]
pub const fn interrupt_vector_to_ntstatus(vector: u8) -> i32 {
    match vector {
        0x29 => STATUS_STACK_BUFFER_OVERRUN,
        0x2c => STATUS_ASSERTION_FAILURE,
        0x2d => STATUS_BREAKPOINT,
        _ => STATUS_ACCESS_VIOLATION,
    }
}

/// 将 Linux `FPE_*` `si_code` 映射为 Win32 `STATUS_FLOAT_*`。
#[inline]
pub const fn linux_fpe_to_ntstatus(si_code: u64) -> i32 {
    match si_code {
        LINUX_FPE_INTDIV => STATUS_INTEGER_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTDIV => STATUS_FLOAT_DIVIDE_BY_ZERO,
        LINUX_FPE_FLTOVF => STATUS_FLOAT_OVERFLOW,
        LINUX_FPE_FLTUND => STATUS_FLOAT_UNDERFLOW,
        LINUX_FPE_FLTRES => STATUS_FLOAT_INEXACT_RESULT,
        LINUX_FPE_FLTINV => STATUS_FLOAT_INVALID_OPERATION,
        LINUX_FPE_FLTSUB => STATUS_FLOAT_STACK_CHECK,
        _ => STATUS_FLOAT_DENORMAL_OPERAND,
    }
}

/// 与 `runtime/executor/rust/src/helpers/cpuid.rs` 一致的真实特性回报。
#[inline]
pub const fn is_processor_feature_present(feature: u32, is_64bit: bool) -> u8 {
    match feature {
        2 | 3 | 6 | 8 | 10 | 12 | 13 | 23 | 36 | 37 | 38 => 1,
        14 => is_64bit as u8,
        _ => 0,
    }
}

/// 按 `shim` CPUID 模型填充 `SYSTEM_CPU_INFORMATION`（保留 Wine 预填的 `maximum_processors`）。
pub fn update_processor_information(info: &mut SystemCpuInformation, is_64bit: bool) {
    info.processor_architecture = if is_64bit { 9 } else { 0 };
    info.processor_level = 6;
    info.processor_revision = 0x4501;
    const COMMON_BITS: u32 = 0x0000_0001 // VME
        | 0x0000_0002 // TSC
        | 0x0000_0004 // CMOV
        | 0x0000_0008 // PGE
        | 0x0000_0010 // PSE
        | 0x0000_0020 // MTRR
        | 0x0000_0040 // CX8
        | 0x0000_0080 // MMX
        | 0x0000_0100 // X86
        | 0x0000_0200 // PAT
        | 0x0000_0400 // FXSR
        | 0x0000_1000 // SSE
        | 0x0000_2000 // SSE2
        | 0x0000_8000 // PAE
        | 0x0001_0000 // NX
        | 0x0002_0000 // SSE3
        | 0x0004_0000 // SSSE3
        | 0x0008_0000 // SSE4.1
        | 0x0010_0000 // SSE4.2
        | 0x0020_0000; // POPCNT
    info.processor_feature_bits = if is_64bit {
        COMMON_BITS | 0x0000_0800 | 0x0040_0000 | 0x0080_0000
    } else {
        COMMON_BITS
    };
}
