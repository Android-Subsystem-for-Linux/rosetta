// 16 KiB 子页跨 4 KiB 边界慢路径全寄存器保存/恢复跳板（A64 / x64 / x86 共用）。
//
// 入口约定（由 `.Lslow_cross` 发射）：
//   Frame.soft_mmu_ea = guest_ea（首字节有效访问地址）
//   x16               = .Lret（紧跟 8 字节对齐 `.u64 DESC` 之后的返回点）
//   x17               = 本跳板入口地址（已用于 `br x17`，可自由作 scratch）
//   x27               = window_base
//   x28               = &mut Frame
//
// 宿主栈帧布局（832 字节，16 字节对齐，从 `[x28, #host_sp]` 向下分配）：
//   [sp, #0..#16]    AAPCS64 帧链记录（host_fp = host_sp + 80, lr = .Lret）
//   [sp, #16..#32]   saved host_sp, .Lret（返回后更新为 .Lret + ret_delta）
//   [sp, #32..#48]   saved guest NZCV, saved guest FPSR
//   [sp, #48..#64]   saved guest FPCR, reserved
//   [sp, #64..#832]  SoftMmuContext（768 字节：gpr[31] @ +64..+312, guest_sp @ +312, q[32] @ +320..+832）

.text
.p2align 4
.global shim_soft_mmu_trampoline
.hidden shim_soft_mmu_trampoline
shim_soft_mmu_trampoline:
hint #38
// 保存原硬件 sp（A64 为 window_base + guest_sp，x64/x86 为 host_sp），不触碰 NZCV 与 Android x18。
mov x17, sp
str x16, [x28, #{exit_code}]
ldr x16, [x28, #{host_sp}]
sub sp, x16, #832

// 保存全部活跃 guest GPR 到 SoftMmuContext.gpr（+64..+312），不触碰 NZCV。
stp x0, x1, [sp, #64]
stp x2, x3, [sp, #80]
stp x4, x5, [sp, #96]
stp x6, x7, [sp, #112]
stp x8, x9, [sp, #128]
stp x10, x11, [sp, #144]
stp x12, x13, [sp, #160]
stp x14, x15, [sp, #176]
stp xzr, xzr, [sp, #192]
stp xzr, x19, [sp, #208]
stp x20, x21, [sp, #224]
stp x22, x23, [sp, #240]
stp x24, x25, [sp, #256]
stp x26, xzr, [sp, #272]
stp xzr, x29, [sp, #288]
str x30, [sp, #304]

// 在修改标志位前保存 guest NZCV / FPSR / FPCR。
mrs x19, nzcv
mrs x20, fpsr
mrs x21, fpcr
stp x19, x20, [sp, #32]
stp x21, xzr, [sp, #48]

// 计算 A64 逻辑 guest_sp（x64/x86 写 0）并写入 SoftMmuContext.guest_sp（+312）。
ldr x22, [x28, #{isa}]
sub x17, x17, x27
cmp x22, #0
csel x17, x17, xzr, eq
str x17, [sp, #312]

// 保存完整 32 个 128 位 SIMD/FP 寄存器 q0..q31 到 SoftMmuContext.q（+320..+832）。
stp q0, q1, [sp, #320]
stp q2, q3, [sp, #352]
stp q4, q5, [sp, #384]
stp q6, q7, [sp, #416]
stp q8, q9, [sp, #448]
stp q10, q11, [sp, #480]
stp q12, q13, [sp, #512]
stp q14, q15, [sp, #544]
stp q16, q17, [sp, #576]
stp q18, q19, [sp, #608]
stp q20, q21, [sp, #640]
stp q22, q23, [sp, #672]
stp q24, q25, [sp, #704]
stp q26, q27, [sp, #736]
stp q28, q29, [sp, #768]
stp q30, q31, [sp, #800]

// 取回 .Lret 并清零 Frame.exit_code，建立 AAPCS64 帧记录、恢复宿主 x18 与宿主 FPCR。
ldr x23, [x28, #{exit_code}]
str xzr, [x28, #{exit_code}]
stp x16, x23, [sp, #16]
add x19, x16, #80
stp x19, x23, [sp, #0]
mov x29, sp
ldr x18, [x16, #96]
ldr x20, [x16, #120]
cmp x21, x20
b.eq .Lsoft_mmu_enter_fpcr_done
msr fpcr, x20
.Lsoft_mmu_enter_fpcr_done:

// 调用 Rust 跨 4 KiB 传输助手：返回 0（故障，回 .Lret）或 4（已提交，回 .Lret + 4）。
mov x0, x28
add x1, sp, #64
ldr x2, [x28, #{soft_mmu_ea}]
ldr x3, [x23, #-8]
bl shim_helper_soft_mmu_cross

// 计算最终返回地址（.Lret + ret_delta）并按需恢复 guest FPCR / FPSR。
add x23, x23, x0
str x23, [sp, #24]
cmp x21, x20
b.eq .Lsoft_mmu_exit_fpcr_done
msr fpcr, x21
.Lsoft_mmu_exit_fpcr_done:
ldr x16, [sp, #40]
mrs x17, fpsr
cmp x17, x16
b.eq .Lsoft_mmu_exit_fpsr_done
msr fpsr, x16
.Lsoft_mmu_exit_fpsr_done:

// 恢复完整 q0..q31 与全部活跃 guest GPR（含 helper 提交的目标寄存器与基址写回）。
ldp q0, q1, [sp, #320]
ldp q2, q3, [sp, #352]
ldp q4, q5, [sp, #384]
ldp q6, q7, [sp, #416]
ldp q8, q9, [sp, #448]
ldp q10, q11, [sp, #480]
ldp q12, q13, [sp, #512]
ldp q14, q15, [sp, #544]
ldp q16, q17, [sp, #576]
ldp q18, q19, [sp, #608]
ldp q20, q21, [sp, #640]
ldp q22, q23, [sp, #672]
ldp q24, q25, [sp, #704]
ldp q26, q27, [sp, #736]
ldp q28, q29, [sp, #768]
ldp q30, q31, [sp, #800]

ldp x0, x1, [sp, #64]
ldp x2, x3, [sp, #80]
ldp x4, x5, [sp, #96]
ldp x6, x7, [sp, #112]
ldp x8, x9, [sp, #128]
ldp x10, x11, [sp, #144]
ldp x12, x13, [sp, #160]
ldp x14, x15, [sp, #176]
ldr x19, [sp, #216]
ldp x20, x21, [sp, #224]
ldp x22, x23, [sp, #240]
ldp x24, x25, [sp, #256]
ldr x26, [sp, #272]
ldr x29, [sp, #296]
ldr x30, [sp, #304]

// 以下指令绝不改写 NZCV：恢复 NZCV、装入最终返回地址 x17、还原硬件 sp 后进入中断检查窗。
ldr x16, [sp, #32]
msr nzcv, x16
ldr x17, [sp, #24]
ldr x16, [x28, #{isa}]
cbnz x16, .Lsoft_mmu_sp_x64
ldr x16, [sp, #312]
add sp, x27, x16
b shim_soft_mmu_window
.Lsoft_mmu_sp_x64:
add sp, sp, #832

.global shim_soft_mmu_window
.hidden shim_soft_mmu_window
shim_soft_mmu_window:
ldr x16, [x28, #{pending}]
cbz x16, .Lsoft_mmu_resume
ldr w16, [x16]
cbnz w16, shim_soft_mmu_abort
.Lsoft_mmu_resume:
ldr x16, [x28, #{soft_mmu_ea}]
br x17
.global shim_soft_mmu_window_end
.hidden shim_soft_mmu_window_end
shim_soft_mmu_window_end:

.global shim_soft_mmu_abort
.hidden shim_soft_mmu_abort
shim_soft_mmu_abort:
// 控制通知落入助手或返回窗口：x17 为精确 JIT 续点（.Lret 或 .Lret + 4），交 x16 由 SIGTRAP 恢复。
mov x16, x17
.global shim_soft_mmu_abort_brk
.hidden shim_soft_mmu_abort_brk
shim_soft_mmu_abort_brk:
brk #{soft_mmu_brk_abort}
