//! 逻辑 guest 现场和宿主 ABI 的完整边界。所有 guest 执行入口都经过
//! 同一个帧,退出前恢复宿主 x18、原生栈、callee-save 和浮点环境。

use crate::{
    abi::{GuestImage, HostAddress, engine::EngineTlb},
    translate::RuntimeSymbol,
};
use core::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Boundary {
    Dispatch = 1,
    Syscall = 2,
    Safepoint = 3,
    Switch = 4,
    Fault = 5,
    CacheInvalidate = 6,
    Stop = 7,
    SourceCheck = 8,
    InstructionSync = 9,
    Profile = 10,
    ProfilePage = 11,
}

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(r#"
    .text
    .p2align 4
    .global a64_dbt_enter_impl
a64_dbt_enter_impl:
    hint #38
    sub sp, sp, #272
    stp x19, x20, [sp, #0]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    str x0, [sp, #96]
    mrs x16, nzcv
    str x16, [sp, #104]
    mrs x16, fpsr
    str x16, [sp, #112]
    mrs x16, fpcr
    str x16, [sp, #120]
    stp q8, q9, [sp, #144]
    stp q10, q11, [sp, #176]
    stp q12, q13, [sp, #208]
    stp q14, q15, [sp, #240]
    ldr x16, [x0, #{cpu_flags}]
    tbz x16, #0, 1f
    mrs x16, S3_3_C4_C2_5
    str x16, [sp, #128]
1:
    mov x28, x0
    mov x16, sp
    str x16, [x28, #{host_sp}]
    b a64_dbt_restore_guest

    .global a64_dbt_restore_guest
a64_dbt_restore_guest:
    hint #38
    // 标记覆盖整个架构现场恢复区间。信号入口据此使用仍有效的
    // 宿主帧链,不能在 guest x29 已恢复而标记仍为零时进入 Rust。
    add x17, x28, #{in_guest}
    mov w16, #1
    stlr w16, [x17]
    ldr x17, [x28, #{cpu_flags}]
    tbz x17, #0, 2f
    ldr x17, [x28, #264]
    msr S3_3_C4_C2_5, x17
2:
    ldr w17, [x28, #272]
    msr fpsr, x17
    ldr w17, [x28, #276]
    msr fpcr, x17
    ldp q0, q1, [x28, #288]
    ldp q2, q3, [x28, #320]
    ldp q4, q5, [x28, #352]
    ldp q6, q7, [x28, #384]
    ldp q8, q9, [x28, #416]
    ldp q10, q11, [x28, #448]
    ldp q12, q13, [x28, #480]
    ldp q14, q15, [x28, #512]
    ldp q16, q17, [x28, #544]
    ldp q18, q19, [x28, #576]
    ldp q20, q21, [x28, #608]
    ldp q22, q23, [x28, #640]
    ldp q24, q25, [x28, #672]
    ldp q26, q27, [x28, #704]
    ldp q28, q29, [x28, #736]
    ldp q30, q31, [x28, #768]
    ldr x17, [x28, #264]
    msr nzcv, x17
    ldp x0, x1, [x28, #0]
    ldp x2, x3, [x28, #16]
    ldp x4, x5, [x28, #32]
    ldp x6, x7, [x28, #48]
    ldp x8, x9, [x28, #64]
    ldp x10, x11, [x28, #80]
    ldp x12, x13, [x28, #96]
    ldp x14, x15, [x28, #112]
    ldp x18, x19, [x28, #144]
    ldp x20, x21, [x28, #160]
    ldp x22, x23, [x28, #176]
    ldp x24, x25, [x28, #192]
    ldp x26, x27, [x28, #208]
    ldp x29, x30, [x28, #232]
    ldr x17, [x28, #248]
    ldr x16, [x28, #{window_base}]
    add x17, x17, x16
    mov sp, x17
    ldr x16, [x28, #{pin}]
    ldr x17, [x28, #{resume}]
    // 新登记的线程以及从 Rust 冷边界返回的执行者也同步取指。
    // 已执行的块间链接不会经过此处。
    isb
    br x17

    .global a64_dbt_save_syscall
a64_dbt_save_syscall:
    hint #38
    str w17, [x28, #{kind}]
    ldr x17, [x28, #{current}]
    add x16, x17, #{ptregs}
    stp x0, x1, [x16, #0]
    stp x2, x3, [x16, #16]
    stp x4, x5, [x16, #32]
    stp x6, x7, [x16, #48]
    stp x8, x9, [x16, #64]
    stp x10, x11, [x16, #80]
    stp x12, x13, [x16, #96]
    stp x14, x15, [x16, #112]
    stp x18, x19, [x16, #144]
    stp x20, x21, [x16, #160]
    stp x22, x23, [x16, #176]
    stp x24, x25, [x16, #192]
    stp x26, x27, [x16, #208]
    stp x29, x30, [x16, #232]
    ldp x0, x1, [x28, #128]
    stp x0, x1, [x16, #128]
    ldr x0, [x28, #224]
    str x0, [x16, #224]
    mov x0, sp
    ldr x1, [x28, #{window_base}]
    sub x0, x0, x1
    str x0, [x16, #248]
    ldr x0, [x28, #{requested_pc}]
    str x0, [x16, #256]
    mrs x0, nzcv
    ldr x1, [x28, #264]
    and x1, x1, #0xffffffff0fffffff
    orr x1, x1, x0
    ldr x0, [x28, #{cpu_flags}]
    tbz x0, #0, 5f
    mrs x0, S3_3_C4_C2_5
    ubfx x0, x0, #24, #1
    bfi x1, x0, #24, #1
5:
    str x1, [x16, #264]
    ldr x16, [x28, #{current}]
    mrs x0, fpsr
    mrs x1, fpcr
    stp w0, w1, [x16, #0]
    add x17, x16, #8
    stp q0, q1, [x17, #0]
    stp q2, q3, [x17, #32]
    stp q4, q5, [x17, #64]
    stp q6, q7, [x17, #96]
    stp q8, q9, [x17, #128]
    stp q10, q11, [x17, #160]
    stp q12, q13, [x17, #192]
    stp q14, q15, [x17, #224]
    stp q16, q17, [x17, #256]
    stp q18, q19, [x17, #288]
    stp q20, q21, [x17, #320]
    stp q22, q23, [x17, #352]
    stp q24, q25, [x17, #384]
    stp q26, q27, [x17, #416]
    stp q28, q29, [x17, #448]
    stp q30, q31, [x17, #480]
    ldr x0, [x28, #800]
    str x0, [x16, #{tls}]
    mov x0, #1
    str x0, [x16, #{fp_changed}]
    str xzr, [x16, #{signo}]
    str xzr, [x16, #{error}]
    add x17, x16, #{siginfo}
    stp xzr, xzr, [x17, #0]
    stp xzr, xzr, [x17, #16]
    stp xzr, xzr, [x17, #32]
    stp xzr, xzr, [x17, #48]
    stp xzr, xzr, [x17, #64]
    stp xzr, xzr, [x17, #80]
    stp xzr, xzr, [x17, #96]
    stp xzr, xzr, [x17, #112]
    ldr x17, [x28, #{syscall_hook}]
    cbz x17, a64_dbt_return_host
    // 等待期间仍需保存完整现场,快路径比较不允许字段抵消。
    // 共享 payload 在发布前复制到线程私有 image,不改上游 ABI。
    ldr x16, [x28, #{current}]
    add x16, x16, #{ptregs}
    ldp q0, q1, [x16, #0]
    stp q0, q1, [x28, #0]
    ldp q0, q1, [x16, #32]
    stp q0, q1, [x28, #32]
    ldp q0, q1, [x16, #64]
    stp q0, q1, [x28, #64]
    ldp q0, q1, [x16, #96]
    stp q0, q1, [x28, #96]
    ldp q0, q1, [x16, #128]
    stp q0, q1, [x28, #128]
    ldp q0, q1, [x16, #160]
    stp q0, q1, [x28, #160]
    ldp q0, q1, [x16, #192]
    stp q0, q1, [x28, #192]
    ldp q0, q1, [x16, #224]
    stp q0, q1, [x28, #224]
    ldr q0, [x16, #256]
    str q0, [x28, #256]
    ldr x16, [x28, #{current}]
    ldp w0, w1, [x16, #0]
    str w0, [x28, #272]
    str w1, [x28, #276]
    add x16, x16, #8
    ldp q0, q1, [x16, #0]
    stp q0, q1, [x28, #288]
    ldp q0, q1, [x16, #32]
    stp q0, q1, [x28, #320]
    ldp q0, q1, [x16, #64]
    stp q0, q1, [x28, #352]
    ldp q0, q1, [x16, #96]
    stp q0, q1, [x28, #384]
    ldp q0, q1, [x16, #128]
    stp q0, q1, [x28, #416]
    ldp q0, q1, [x16, #160]
    stp q0, q1, [x28, #448]
    ldp q0, q1, [x16, #192]
    stp q0, q1, [x28, #480]
    ldp q0, q1, [x16, #224]
    stp q0, q1, [x28, #512]
    ldp q0, q1, [x16, #256]
    stp q0, q1, [x28, #544]
    ldp q0, q1, [x16, #288]
    stp q0, q1, [x28, #576]
    ldp q0, q1, [x16, #320]
    stp q0, q1, [x28, #608]
    ldp q0, q1, [x16, #352]
    stp q0, q1, [x28, #640]
    ldp q0, q1, [x16, #384]
    stp q0, q1, [x28, #672]
    ldp q0, q1, [x16, #416]
    stp q0, q1, [x28, #704]
    ldp q0, q1, [x16, #448]
    stp q0, q1, [x28, #736]
    ldp q0, q1, [x16, #480]
    stp q0, q1, [x28, #768]
    clrex
    ldr x18, [x28, #{host_x18}]
    ldr x17, [x28, #{host_sp}]
    mov sp, x17
    // Rust 的宿主帧链不能链接到逻辑 guest FP。guest x29 已在私有
    // image 中,快续跑时与 x30 一起恢复。
    ldr x29, [sp, #80]
    ldr x17, [x28, #{cpu_flags}]
    tbz x17, #0, 6f
    ldr x16, [sp, #128]
    msr S3_3_C4_C2_5, x16
6:
    ldr x16, [sp, #112]
    msr fpsr, x16
    ldr x16, [sp, #120]
    msr fpcr, x16
    add x17, x28, #{in_guest}
    stlr wzr, [x17]
    ldr x0, [x28, #{syscall_data}]
    ldr x16, [x28, #{syscall_hook}]
    blr x16
    cbz w0, a64_dbt_return_host
    add x17, x28, #{in_guest}
    mov w16, #1
    stlr w16, [x17]
    // Rust C ABI 保留 x19-x28;同现场快续跑恢复 caller-saved GPR、
    // guest x29、逻辑 SP、NZCV/DIT 和完整 FP 环境,保留宿主入口帧。
    ldr x17, [x28, #{cpu_flags}]
    tbz x17, #0, 7f
    ldr x17, [x28, #264]
    msr S3_3_C4_C2_5, x17
7:
    ldr w17, [x28, #272]
    msr fpsr, x17
    ldr w17, [x28, #276]
    msr fpcr, x17
    ldp q0, q1, [x28, #288]
    ldp q2, q3, [x28, #320]
    ldp q4, q5, [x28, #352]
    ldp q6, q7, [x28, #384]
    ldp q8, q9, [x28, #416]
    ldp q10, q11, [x28, #448]
    ldp q12, q13, [x28, #480]
    ldp q14, q15, [x28, #512]
    ldp q16, q17, [x28, #544]
    ldp q18, q19, [x28, #576]
    ldp q20, q21, [x28, #608]
    ldp q22, q23, [x28, #640]
    ldp q24, q25, [x28, #672]
    ldp q26, q27, [x28, #704]
    ldp q28, q29, [x28, #736]
    ldp q30, q31, [x28, #768]
    ldr x17, [x28, #264]
    msr nzcv, x17
    ldp x0, x1, [x28, #0]
    ldp x2, x3, [x28, #16]
    ldp x4, x5, [x28, #32]
    ldp x6, x7, [x28, #48]
    ldp x8, x9, [x28, #64]
    ldp x10, x11, [x28, #80]
    ldp x12, x13, [x28, #96]
    ldp x14, x15, [x28, #112]
    ldr x18, [x28, #144]
    ldp x29, x30, [x28, #232]
    ldr x17, [x28, #248]
    ldr x16, [x28, #{window_base}]
    add x17, x17, x16
    mov sp, x17
    ldr x16, [x28, #{pin}]
    ldr x17, [x28, #{resume}]
    isb
    br x17

    .global a64_dbt_save_guest
a64_dbt_save_guest:
    hint #38
    str w17, [x28, #{kind}]
    stp x0, x1, [x28, #0]
    stp x2, x3, [x28, #16]
    stp x4, x5, [x28, #32]
    stp x6, x7, [x28, #48]
    stp x8, x9, [x28, #64]
    stp x10, x11, [x28, #80]
    stp x12, x13, [x28, #96]
    stp x14, x15, [x28, #112]
    stp x18, x19, [x28, #144]
    stp x20, x21, [x28, #160]
    stp x22, x23, [x28, #176]
    stp x24, x25, [x28, #192]
    stp x26, x27, [x28, #208]
    stp x29, x30, [x28, #232]
    mov x17, sp
    ldr x16, [x28, #{window_base}]
    sub x17, x17, x16
    str x17, [x28, #248]
    ldr x17, [x28, #{requested_pc}]
    str x17, [x28, #256]
    mrs x17, nzcv
    ldr x16, [x28, #264]
    and x16, x16, #0xffffffff0fffffff
    orr x16, x16, x17
    str x16, [x28, #264]
    ldr x17, [x28, #{cpu_flags}]
    tbz x17, #0, 3f
    mrs x17, S3_3_C4_C2_5
    ubfx x17, x17, #24, #1
    ldr x16, [x28, #264]
    bfi x16, x17, #24, #1
    str x16, [x28, #264]
3:
    mrs x17, fpsr
    str w17, [x28, #272]
    mrs x17, fpcr
    str w17, [x28, #276]
    stp q0, q1, [x28, #288]
    stp q2, q3, [x28, #320]
    stp q4, q5, [x28, #352]
    stp q6, q7, [x28, #384]
    stp q8, q9, [x28, #416]
    stp q10, q11, [x28, #448]
    stp q12, q13, [x28, #480]
    stp q14, q15, [x28, #512]
    stp q16, q17, [x28, #544]
    stp q18, q19, [x28, #576]
    stp q20, q21, [x28, #608]
    stp q22, q23, [x28, #640]
    stp q24, q25, [x28, #672]
    stp q26, q27, [x28, #704]
    stp q28, q29, [x28, #736]
    stp q30, q31, [x28, #768]
    b a64_dbt_return_host

    // 只借引擎 x16/x17 和暂存的 x0/x1，不改变 guest NZCV。
    .global a64_dbt_profile_counter
 a64_dbt_profile_counter:
    hint #38
    str x0, [x28, #{profile_values}]
    str x1, [x28, #{profile_values_second}]
    ldr w16, [x28, #{profile_index}]
    lsr x17, x16, #15
    cbnz x17, 24f
    lsr x17, x16, #7
    add x1, x28, #{profile_roots}
    ldr x1, [x1, x17, lsl #3]
    cbz x1, 24f
    and x16, x16, #127
    add x1, x1, x16, lsl #5
    ldr x0, [x28, #{profile_identity}]
    ldr x16, [x1, #0]
    eor x16, x16, x0
    cbz x16, 20f
    str x0, [x1, #0]
    ldr x0, [x28, #{requested_pc}]
    str x0, [x1, #8]
    stp xzr, xzr, [x1, #16]
20:
    ldr w16, [x1, #16]
    sub w17, w16, #64
    cbz w17, 23f
    add w16, w16, #1
    str w16, [x1, #16]
    ldr x0, [x28, #{requested_pc}]
    ldr x17, [x1, #8]
    eor x17, x17, x0
    cbnz x17, 21f
    ldr w17, [x1, #20]
    add w17, w17, #1
    str w17, [x1, #20]
21:
    sub w16, w16, #64
    cbnz w16, 23f
    ldr x0, [x28, #{profile_values}]
    ldr x1, [x28, #{profile_values_second}]
    mov w17, #10
    b a64_dbt_save_guest
23:
    ldr x0, [x28, #{profile_values}]
    ldr x1, [x28, #{profile_values_second}]
    ldr x17, [x28, #{profile_resume}]
    br x17
24:
    ldr x0, [x28, #{profile_values}]
    ldr x1, [x28, #{profile_values_second}]
    mov w17, #11
    b a64_dbt_save_guest

    .global a64_dbt_return_host
a64_dbt_return_host:
    hint #38
    // 上游 guest 任务切换不继承前一个任务的硬件独占预约。
    // 这里只在原生边界退出执行,不进入独占区域的正常热路径。
    clrex
    ldr w0, [x28, #{kind}]
    ldr x18, [x28, #{host_x18}]
    ldr x17, [x28, #{host_sp}]
    mov sp, x17
    ldr x17, [x28, #{cpu_flags}]
    tbz x17, #0, 4f
    ldr x16, [sp, #128]
    msr S3_3_C4_C2_5, x16
4:
    ldr x16, [sp, #104]
    msr nzcv, x16
    ldr x16, [sp, #112]
    msr fpsr, x16
    ldr x16, [sp, #120]
    msr fpcr, x16
    ldp q8, q9, [sp, #144]
    ldp q10, q11, [sp, #176]
    ldp q12, q13, [sp, #208]
    ldp q14, q15, [sp, #240]
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldr x29, [sp, #80]
    add x17, x28, #{in_guest}
    stlr wzr, [x17]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    add sp, sp, #272
    ret
"#,
host_sp=const crate::abi::engine::HOST_SP,host_x18=const crate::abi::engine::HOST_X18,
pin=const crate::abi::engine::PIN,in_guest=const crate::abi::engine::IN_GUEST,
resume=const crate::abi::engine::RESUME_NATIVE,requested_pc=const crate::abi::engine::REQUESTED_PC,
kind=const crate::abi::engine::BOUNDARY_KIND,cpu_flags=const crate::abi::engine::CPU_FLAGS,
syscall_hook=const crate::abi::engine::SYSCALL_HOOK,syscall_data=const crate::abi::engine::SYSCALL_DATA,
window_base=const crate::abi::engine::WINDOW_BASE,current=const crate::abi::engine::CURRENT,
ptregs=const crate::abi::shm::PTREGS,tls=const crate::abi::shm::TLS,
fp_changed=const crate::abi::shm::FP_CHANGED,signo=const crate::abi::shm::SIGNO,
error=const crate::abi::shm::ERROR,siginfo=const crate::abi::shm::SIGINFO,
profile_values=const crate::abi::engine::PROFILE_VALUES,
profile_values_second=const crate::abi::engine::PROFILE_VALUES+8,
profile_identity=const crate::abi::engine::PROFILE_IDENTITY,
profile_resume=const crate::abi::engine::PROFILE_RESUME,
profile_index=const crate::abi::engine::PROFILE_INDEX,
profile_roots=const crate::abi::engine::PROFILE_ROOTS);

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn entry(_tlb: *const EngineTlb) -> u32 {
    core::arch::naked_asm!("hint #38", "b a64_dbt_enter_impl");
}

macro_rules! boundary {
    ($name:ident,$value:literal) => {
        #[cfg(target_arch = "aarch64")]
        #[unsafe(naked)]
        unsafe extern "C" fn $name() -> ! {
            core::arch::naked_asm!(
                "hint #38",
                concat!("mov w17, #", $value),
                "b a64_dbt_save_guest"
            );
        }
    };
}
boundary!(dispatch, "1");
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn syscall() -> ! {
    core::arch::naked_asm!("hint #38", "mov w17, #2", "b a64_dbt_save_syscall");
}
boundary!(safepoint, "3");
boundary!(switch, "4");
boundary!(fault, "5");
boundary!(invalidate, "6");
boundary!(source_check, "8");
boundary!(instruction_sync, "9");
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn profile_counter() -> ! {
    core::arch::naked_asm!("hint #38", "b a64_dbt_profile_counter");
}

/// 信号侧已回译 image,这个入口只恢复宿主帧,不会用辅助寄存器覆盖它。
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn fault_return() -> ! {
    core::arch::naked_asm!("hint #38","mov w17, #5","str w17, [x28, #{kind}]","b a64_dbt_return_host",kind=const crate::abi::engine::BOUNDARY_KIND);
}

#[cfg(target_arch = "aarch64")]
pub fn symbol(symbol: RuntimeSymbol) -> Option<HostAddress> {
    Some(HostAddress(match symbol {
        RuntimeSymbol::Dispatch => dispatch as *const () as u64,
        RuntimeSymbol::Syscall => syscall as *const () as u64,
        RuntimeSymbol::Safepoint => safepoint as *const () as u64,
        RuntimeSymbol::Switch => switch as *const () as u64,
        RuntimeSymbol::FaultReenter => fault as *const () as u64,
        RuntimeSymbol::Entry => entry as *const () as u64,
        RuntimeSymbol::CacheInvalidate => invalidate as *const () as u64,
        RuntimeSymbol::SourceCheck => source_check as *const () as u64,
        RuntimeSymbol::InstructionSync => instruction_sync as *const () as u64,
        RuntimeSymbol::ProfileCounter | RuntimeSymbol::RegionMissCounter => {
            profile_counter as *const () as u64
        }
        _ => return None,
    }))
}

#[cfg(not(target_arch = "aarch64"))]
pub fn symbol(_symbol: RuntimeSymbol) -> Option<HostAddress> {
    None
}

#[cfg(target_arch = "aarch64")]
pub fn run(tlb: &EngineTlb) -> Boundary {
    let value = unsafe { entry(tlb) };
    match value {
        1 => Boundary::Dispatch,
        2 => Boundary::Syscall,
        3 => Boundary::Safepoint,
        4 => Boundary::Switch,
        5 => Boundary::Fault,
        6 => Boundary::CacheInvalidate,
        8 => Boundary::SourceCheck,
        9 => Boundary::InstructionSync,
        10 => Boundary::Profile,
        11 => Boundary::ProfilePage,
        _ => Boundary::Stop,
    }
}

#[cfg(not(target_arch = "aarch64"))]
pub fn run(_tlb: &EngineTlb) -> Boundary {
    Boundary::Stop
}

struct SyscallHook<'a> {
    callback: &'a mut dyn FnMut() -> bool,
}

unsafe extern "C" fn invoke_syscall_hook(data: u64) -> u32 {
    let hook = unsafe { &mut *(data as *mut SyscallHook<'_>) };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (hook.callback)())) {
        Ok(resume) => u32::from(resume),
        Err(_) => super::sys::fatal("syscall 交接发生 panic"),
    }
}

/// 回调仅在宿主 TLS/x18/栈及 FP 环境恢复后执行。hook 指向当前
/// 原生线程的 Rust 栈,生命周期严格覆盖同步 run,不会进入共享代码。
pub fn run_with_syscalls(tlb: &EngineTlb, callback: &mut dyn FnMut() -> bool) -> Boundary {
    let mut hook = SyscallHook { callback };
    tlb.syscall_data
        .store(&mut hook as *mut SyscallHook<'_> as u64, Ordering::Relaxed);
    tlb.syscall_hook
        .store(invoke_syscall_hook as *const () as u64, Ordering::Release);
    let result = run(tlb);
    tlb.syscall_hook.store(0, Ordering::Release);
    tlb.syscall_data.store(0, Ordering::Relaxed);
    result
}

pub fn can_resume_same(tlb: &EngineTlb, image: &GuestImage) -> bool {
    assert_eq!(tlb.in_guest.load(Ordering::Acquire), 0);
    unsafe { (&*tlb.image.get()).can_resume_same(image) }
}

pub fn prepare_same(
    tlb: &EngineTlb,
    image: &GuestImage,
    context: &crate::abi::shm::Context,
    block: &crate::arena::lifecycle::Block,
) {
    assert_eq!(block.emission.entry.id.0, 0);
    assert!(can_resume_same(tlb, image));
    unsafe {
        (*tlb.image.get()).regs[0] = image.regs[0];
        *tlb.pin_value.get() = 0;
    }
    tlb.current_context
        .store(context.address().0, Ordering::Release);
    tlb.context_id.store(context.id().0, Ordering::Release);
    tlb.interrupt
        .store(context.interrupt_address().0, Ordering::Release);
    tlb.resume_native
        .store(block.address().0, Ordering::Release);
    tlb.requested_contract.store(0, Ordering::Relaxed);
    tlb.fault_signo.store(0, Ordering::Relaxed);
    tlb.code_write_fault.store(0, Ordering::Relaxed);
}

pub fn load_image(tlb: &EngineTlb, image: &GuestImage) {
    assert_eq!(tlb.in_guest.load(Ordering::Acquire), 0);
    // 当前原生线程拥有 tlb,且引擎已经从汇编边界返回。
    unsafe {
        *tlb.image.get() = image.clone();
    }
}
pub fn image(tlb: &EngineTlb) -> GuestImage {
    assert_eq!(tlb.in_guest.load(Ordering::Acquire), 0);
    unsafe { (*tlb.image.get()).clone() }
}
pub fn prepare(
    tlb: &EngineTlb,
    image: &GuestImage,
    context: &crate::abi::shm::Context,
    block: &crate::arena::lifecycle::Block,
) {
    load_image(tlb, image);
    tlb.current_context
        .store(context.address().0, Ordering::Release);
    tlb.context_id.store(context.id().0, Ordering::Release);
    tlb.interrupt
        .store(context.interrupt_address().0, Ordering::Release);
    tlb.requested_pc.store(image.pc, Ordering::Relaxed);
    tlb.requested_contract
        .store(block.emission.entry.id.0, Ordering::Relaxed);
    let pin = match block.emission.entry.pin.map(|pin| pin.logical_base) {
        Some(crate::isa::Base::Gpr(reg)) => tlb
            .window_base
            .wrapping_add(image.regs[reg.index() as usize]),
        Some(crate::isa::Base::Sp) => tlb.window_base.wrapping_add(image.sp),
        None => 0,
    };
    unsafe {
        *tlb.pin_value.get() = pin;
    }
    tlb.resume_native
        .store(block.address().0, Ordering::Release);
    tlb.fault_signo.store(0, Ordering::Relaxed);
    tlb.code_write_fault.store(0, Ordering::Relaxed);
}
pub fn cache_target(tlb: &EngineTlb) -> crate::abi::GuestPc {
    crate::abi::GuestPc(unsafe { *tlb.pin_value.get() })
}
pub fn signal_state(tlb: &EngineTlb) -> ([u8; 128], u64) {
    (
        unsafe { *tlb.signal_info.get() },
        tlb.fault_error.load(Ordering::Acquire),
    )
}
pub fn fault_info(signo: i32, code: i32, address: u64) -> [u8; 128] {
    let mut info = [0u8; 128];
    info[..4].copy_from_slice(&signo.to_ne_bytes());
    info[8..12].copy_from_slice(&code.to_ne_bytes());
    info[16..24].copy_from_slice(&address.to_ne_bytes());
    info
}

#[cfg(target_arch = "aarch64")]
pub fn host_x18() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {value}, x18",value=out(reg)value,options(nostack,nomem,preserves_flags));
    }
    value
}
#[cfg(not(target_arch = "aarch64"))]
pub fn host_x18() -> u64 {
    0
}

#[cfg(target_arch = "aarch64")]
pub fn fault_return_address() -> HostAddress {
    HostAddress(fault_return as *const () as u64)
}
#[cfg(not(target_arch = "aarch64"))]
pub fn fault_return_address() -> HostAddress {
    HostAddress(0)
}

/// 执行差分探针的未翻译入口。只准备私有现场,不使用替代 guest 协议。
#[cfg(any(feature = "probe", test))]
pub fn prepare_reference(tlb: &EngineTlb, image: &GuestImage, address: HostAddress) {
    load_image(tlb, image);
    tlb.resume_native.store(address.0, Ordering::Release);
    tlb.requested_pc.store(image.pc, Ordering::Relaxed);
    unsafe {
        *tlb.pin_value.get() = 0;
    }
    tlb.fault_signo.store(0, Ordering::Relaxed);
    tlb.code_write_fault.store(0, Ordering::Relaxed);
}

/// 原生执行已返回宿主，当前线程独占读取自己的有限采样槽。
pub fn profile_snapshot(tlb: &EngineTlb) -> (u64, u64, u32, u32) {
    assert_eq!(tlb.in_guest.load(Ordering::Acquire), 0);
    let identity = tlb.profile_identity.load(Ordering::Relaxed);
    let index = tlb.profile_index.load(Ordering::Relaxed) as usize;
    let pages = unsafe { &*tlb.profile_pages.get() };
    let Some(page) = pages.as_ref().and_then(|pages| {
        pages
            .pages
            .get(&(index / crate::abi::engine::PROFILE_PAGE_SLOTS))
    }) else {
        return (0, 0, 0, 0);
    };
    let slot = &page[index % crate::abi::engine::PROFILE_PAGE_SLOTS];
    if slot.identity.load(Ordering::Relaxed) != identity {
        return (0, 0, 0, 0);
    }
    (
        identity,
        slot.target.load(Ordering::Relaxed),
        slot.samples.load(Ordering::Relaxed),
        slot.hits.load(Ordering::Relaxed),
    )
}

/// 本线程已离开原生执行；叶页发布后直到线程关闭都不移动。
pub fn prepare_profile_page(
    tlb: &EngineTlb,
    index: u32,
    budget: &std::sync::Arc<std::sync::Mutex<usize>>,
) -> bool {
    use crate::abi::engine::{
        PROFILE_PAGE_LIMIT, PROFILE_PAGE_SLOTS, PROFILE_TOTAL_PAGES, ProfilePages, ProfileSlot,
    };
    assert_eq!(tlb.in_guest.load(Ordering::Acquire), 0);
    assert!(
        (index as usize) < PROFILE_PAGE_LIMIT * PROFILE_PAGE_SLOTS,
        "无效采样索引"
    );
    let page_index = index as usize / PROFILE_PAGE_SLOTS;
    if tlb.profile_roots[page_index].load(Ordering::Relaxed) != 0 {
        return true;
    }
    let mut used = budget.lock().expect("采样页预算损坏");
    if *used >= PROFILE_TOTAL_PAGES {
        return false;
    }
    let pages = unsafe { &mut *tlb.profile_pages.get() };
    let pages = pages.get_or_insert_with(|| ProfilePages {
        pages: std::collections::BTreeMap::new(),
        budget: std::sync::Arc::clone(budget),
    });
    assert!(pages.pages.len() < PROFILE_PAGE_LIMIT);
    let page = Box::new(core::array::from_fn::<_, PROFILE_PAGE_SLOTS, _>(|_| {
        ProfileSlot::default()
    }));
    let address = std::ptr::from_ref(page.as_ref()) as u64;
    assert!(pages.pages.insert(page_index, page).is_none());
    *used += 1;
    tlb.profile_roots[page_index].store(address, Ordering::Release);
    true
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use crate::{
        abi::{
            GuestPc, ThreadHandle,
            engine::{PROFILE_PAGE_LIMIT, PROFILE_PAGE_SLOTS, PROFILE_TOTAL_PAGES},
        },
        arena::{
            lifecycle::{ExecutableCache, Symbols},
            table::Geometry,
        },
        translate::{EntryContract, block},
    };
    use std::sync::{Arc, Mutex};

    fn tlb(root: HostAddress) -> EngineTlb {
        EngineTlb::new(
            0,
            1 << 20,
            root,
            ThreadHandle {
                sysmsg_id: 1,
                native_tid: 1,
            },
            host_x18(),
        )
    }

    #[test]
    fn private_pages_are_sparse_bounded_and_return_the_executor_budget_on_drop() {
        let budget = Arc::new(Mutex::new(0));
        let threads: Vec<_> = (0..8).map(|_| Box::new(tlb(HostAddress(0)))).collect();
        for thread in &threads {
            for page in 0..PROFILE_PAGE_LIMIT {
                let index = (page * PROFILE_PAGE_SLOTS) as u32;
                assert!(prepare_profile_page(thread, index, &budget));
                assert!(prepare_profile_page(thread, index + 127, &budget));
            }
        }
        assert_eq!(*budget.lock().unwrap(), PROFILE_TOTAL_PAGES);
        let extra = tlb(HostAddress(0));
        assert!(!prepare_profile_page(&extra, 0, &budget));
        drop(threads);
        assert_eq!(*budget.lock().unwrap(), 0);
        assert!(prepare_profile_page(&extra, 128, &budget));
        assert_eq!(*budget.lock().unwrap(), 1);
        drop(extra);
        assert_eq!(*budget.lock().unwrap(), 0);
    }

    #[test]
    fn prepared_private_counter_preserves_live_exclusive_progress_and_full_state() {
        struct Runtime;
        impl Symbols for Runtime {
            fn window_base(&self) -> u64 {
                0
            }
            fn address(&self, symbol: RuntimeSymbol) -> Option<HostAddress> {
                super::symbol(symbol)
            }
        }
        let cache = ExecutableCache::new(1 << 20).unwrap();
        let geometry = Geometry::for_capacity(1 << 20).unwrap();
        let entry = EntryContract::canonical(None);
        let words = [0x91000484, 0xc85f7c40, 0x9400003e]; // add x4; ldxr x0,[x2]; bl 0x10100
        let source = block::DecodedBlock::new(GuestPc(0x10000), &words);
        let execution = cache.execution();
        let root = execution
            .publish(
                source.compile_profiled(entry, geometry, false).unwrap(),
                &Runtime,
            )
            .unwrap();
        execution
            .publish(
                block::compile(GuestPc(0x10100), &[0xd65f03c0], entry, geometry).unwrap(),
                &Runtime,
            )
            .unwrap();
        execution
            .publish(
                block::compile(GuestPc(0x1000c), &[0xc8017c40, 0xd61f0120], entry, geometry)
                    .unwrap(),
                &Runtime,
            )
            .unwrap();
        let tlb = tlb(cache.root());
        let data = Box::new(core::cell::UnsafeCell::new(0x1234u64));
        let stack = vec![0u128; 256];
        let mut input = GuestImage {
            regs: core::array::from_fn(|index| 0x1000 + index as u64),
            sp: stack.as_ptr() as u64 + (stack.len() * 16) as u64,
            pc: 0x10000,
            pstate: 0xa0000000,
            ..GuestImage::default()
        };
        input.regs[2] = data.get() as u64;
        input.regs[9] = 0x20000;
        prepare_reference(&tlb, &input, root.address());
        assert_eq!(run(&tlb), Boundary::ProfilePage);
        let first = image(&tlb);
        let mut expected = input.clone();
        expected.regs[0] = 0x1234;
        expected.regs[4] += 1;
        expected.regs[30] = 0x1000c;
        expected.pc = 0x10100;
        assert_eq!(first.regs, expected.regs);
        assert!(first.can_resume_same(&expected));
        let budget = Arc::new(Mutex::new(0));
        assert!(prepare_profile_page(
            &tlb,
            root.profile_index.unwrap(),
            &budget
        ));
        let mut successes = 0;
        for _ in 0..32 {
            prepare_reference(&tlb, &input, root.address());
            assert_eq!(run(&tlb), Boundary::Dispatch);
            let actual = image(&tlb);
            successes += usize::from(actual.regs[1] == 0);
            expected.regs[1] = actual.regs[1];
            expected.pc = 0x20000;
            assert_eq!(actual.regs, expected.regs);
            assert!(actual.can_resume_same(&expected));
        }
        assert!(successes != 0, "采样 helper 确定性破坏了 guest reservation");
        assert_eq!(profile_snapshot(&tlb).2, 32);
        assert_eq!(*budget.lock().unwrap(), 1);
        drop(tlb);
        assert_eq!(*budget.lock().unwrap(), 0);
    }
}
