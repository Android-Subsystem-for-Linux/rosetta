//! 宿主 ABI 与固定寄存器契约；偏移从 Rust 布局生成。
use crate::state::Frame;

core::arch::global_asm!(r#"
.text
// 两个入口按目标特性展开同一保存序列，普通路径不增加模式分支。
.macro shim_save_host
sub sp, sp, #272
stp x19, x20, [sp, #0]
stp x21, x22, [sp, #16]
stp x23, x24, [sp, #32]
stp x25, x26, [sp, #48]
stp x27, x28, [sp, #64]
stp x29, x30, [sp, #80]
str x18, [sp, #96]
mrs x16, nzcv
str x16, [sp, #104]
mrs x16, fpsr
str x16, [sp, #112]
mrs x16, fpcr
str x16, [sp, #120]
stp q8, q9, [sp, #128]
stp q10, q11, [sp, #160]
stp q12, q13, [sp, #192]
stp q14, q15, [sp, #224]
.endm
// 不通过 BL 共享保存代码；x30 仍是 guest 状态，源码只有一个所有者。
.macro shim_save_guest
str x0, [x28, #0]
str x1, [x28, #8]
str x2, [x28, #16]
str x3, [x28, #24]
str x4, [x28, #32]
str x5, [x28, #40]
str x6, [x28, #48]
str x7, [x28, #56]
str x8, [x28, #64]
str x9, [x28, #72]
str x10, [x28, #80]
str x11, [x28, #88]
str x12, [x28, #96]
str x13, [x28, #104]
str x14, [x28, #112]
str x15, [x28, #120]
str x19, [x28, #152]
str x20, [x28, #160]
str x21, [x28, #168]
str x22, [x28, #176]
str x23, [x28, #184]
str x24, [x28, #192]
str x25, [x28, #200]
str x26, [x28, #208]
str x29, [x28, #232]
str x30, [x28, #240]
ldr x16, [x28, #{isa}]
cbnz x16, 2f
mrs x0, nzcv
b 3f
2:
stp x19, x20, [x28, #{deferred}]
stp x21, x22, [x28, #{deferred}+16]
3:
mrs x16, fpcr
str x16, [x28, #{fpcr}]
mrs x16, fpsr
str x16, [x28, #{fpsr}]
stp q0, q1, [x28, #{q}+0]
stp q2, q3, [x28, #{q}+32]
stp q4, q5, [x28, #{q}+64]
stp q6, q7, [x28, #{q}+96]
stp q8, q9, [x28, #{q}+128]
stp q10, q11, [x28, #{q}+160]
stp q12, q13, [x28, #{q}+192]
stp q14, q15, [x28, #{q}+224]
stp q16, q17, [x28, #{q}+256]
stp q18, q19, [x28, #{q}+288]
stp q20, q21, [x28, #{q}+320]
stp q22, q23, [x28, #{q}+352]
stp q24, q25, [x28, #{q}+384]
stp q26, q27, [x28, #{q}+416]
stp q28, q29, [x28, #{q}+448]
stp q30, q31, [x28, #{q}+480]
.endm
.p2align 4
.global shim_enter
.hidden shim_enter
shim_enter:
hint #38
shim_save_host
adr x2, shim_leave
shim_load_guest:
mov x28, x0
mov x16, sp
str x16, [x28, #{host_sp}]
str x2, [x28, #{entry}]
mov x17, x1
ldr x16, [x28, #{fpcr}]
msr fpcr, x16
ldr x16, [x28, #{fpsr}]
msr fpsr, x16
ldr x16, [x28, #{flags}]
msr nzcv, x16
ldp q0, q1, [x28, #{q}+0]
ldp q2, q3, [x28, #{q}+32]
ldp q4, q5, [x28, #{q}+64]
ldp q6, q7, [x28, #{q}+96]
ldp q8, q9, [x28, #{q}+128]
ldp q10, q11, [x28, #{q}+160]
ldp q12, q13, [x28, #{q}+192]
ldp q14, q15, [x28, #{q}+224]
ldp q16, q17, [x28, #{q}+256]
ldp q18, q19, [x28, #{q}+288]
ldp q20, q21, [x28, #{q}+320]
ldp q22, q23, [x28, #{q}+352]
ldp q24, q25, [x28, #{q}+384]
ldp q26, q27, [x28, #{q}+416]
ldp q28, q29, [x28, #{q}+448]
ldp q30, q31, [x28, #{q}+480]
ldr x0, [x28, #0]
ldr x1, [x28, #8]
ldr x2, [x28, #16]
ldr x3, [x28, #24]
ldr x4, [x28, #32]
ldr x5, [x28, #40]
ldr x6, [x28, #48]
ldr x7, [x28, #56]
ldr x8, [x28, #64]
ldr x9, [x28, #72]
ldr x10, [x28, #80]
ldr x11, [x28, #88]
ldr x12, [x28, #96]
ldr x13, [x28, #104]
ldr x14, [x28, #112]
ldr x15, [x28, #120]
ldr x19, [x28, #152]
ldr x20, [x28, #160]
ldr x21, [x28, #168]
ldr x22, [x28, #176]
ldr x23, [x28, #184]
ldr x24, [x28, #192]
ldr x25, [x28, #200]
ldr x26, [x28, #208]
ldr x29, [x28, #232]
ldr x30, [x28, #240]
ldr x16, [x28, #{isa}]
cbz x16, 1f
ldp x19, x20, [x28, #{deferred}]
ldp x21, x22, [x28, #{deferred}+16]
1:
ldr x27, [x28, #{window_base}]
isb
br x17
.p2align 4
shim_leave:
hint #38
shim_save_guest
.global shim_restore_host
.hidden shim_restore_host
shim_restore_host:
ldr x16, [x28, #{host_sp}]
mov sp, x16
ldr x16, [sp, #104]
msr nzcv, x16
ldr x16, [sp, #112]
msr fpsr, x16
ldr x16, [sp, #120]
msr fpcr, x16
ldp q8, q9, [sp, #128]
ldp q10, q11, [sp, #160]
ldp q12, q13, [sp, #192]
ldp q14, q15, [sp, #224]
ldr x18, [sp, #96]
ldp x19, x20, [sp, #0]
ldp x21, x22, [sp, #16]
ldp x23, x24, [sp, #32]
ldp x25, x26, [sp, #48]
ldp x27, x28, [sp, #64]
ldp x29, x30, [sp, #80]
add sp, sp, #272
ret
.p2align 4
.global shim_enter_dit
.hidden shim_enter_dit
shim_enter_dit:
hint #38
shim_save_host
mrs x16, S3_3_C4_C2_5
str x16, [sp, #256]
ldr x16, [x0, #{flags}]
msr S3_3_C4_C2_5, x16
adr x2, shim_leave_dit
b shim_load_guest
shim_leave_dit:
hint #38
shim_save_guest
mrs x16, S3_3_C4_C2_5
orr x0, x0, x16
.global shim_restore_host_dit
.hidden shim_restore_host_dit
shim_restore_host_dit:
ldr x16, [x28, #{host_sp}]
ldr x16, [x16, #256]
msr S3_3_C4_C2_5, x16
b shim_restore_host

"#,
host_sp = const Frame::HOST_SP, entry = const Frame::ENTRY, fpcr = const Frame::FPCR, fpsr = const Frame::FPSR, flags = const Frame::FLAGS, q = const Frame::Q, isa = const Frame::ISA, deferred = const Frame::DEFERRED, window_base = const Frame::WINDOW_BASE,
);

unsafe extern "C" {
    fn shim_enter(frame: *mut Frame, code: u64) -> u64;
    fn shim_enter_dit(frame: *mut Frame, code: u64) -> u64;
    fn shim_restore_host();
    fn shim_restore_host_dit();
}

pub(super) fn fault_return_address(dit: bool) -> u64 {
    if dit {
        shim_restore_host_dit as *const () as u64
    } else {
        shim_restore_host as *const () as u64
    }
}

/// 只在正常 A64 离场时返回当前托管 PSTATE；dit=true 还托管真实 DIT。
/// 调用方保证该模式已经过发布时的实际宿主能力校验，x64 不启用 DIT。
/// 故障恢复入口跳过 guest 保存，
/// 其返回位模式不得当作 guest 状态；调用方须先检查故障结果。
pub(super) unsafe fn enter(frame: *mut Frame, code: u64, dit: bool) -> u64 {
    unsafe {
        if dit {
            shim_enter_dit(frame, code)
        } else {
            shim_enter(frame, code)
        }
    }
}

pub(super) unsafe fn publish(write: *mut u8, execute: *mut u8, length: usize) {
    let ctr: u64;
    unsafe {
        core::arch::asm!("mrs {ctr}, ctr_el0", ctr = out(reg) ctr, options(nomem, nostack, preserves_flags));
    }
    let data_line = 4usize << ((ctr >> 16) & 15);
    let instruction_line = 4usize << (ctr & 15);
    let first = write as usize;
    let end = first + length;
    for line in ((first & !(data_line - 1))..end).step_by(data_line) {
        unsafe {
            core::arch::asm!("dc cvau, {line}", line = in(reg) line, options(nostack, preserves_flags));
        }
    }
    unsafe {
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
    let first = execute as usize;
    let end = first + length;
    for line in ((first & !(instruction_line - 1))..end).step_by(instruction_line) {
        unsafe {
            core::arch::asm!("ic ivau, {line}", line = in(reg) line, options(nostack, preserves_flags));
        }
    }
    unsafe {
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}
