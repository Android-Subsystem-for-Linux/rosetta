// 冷路径 Rust Helper 通用汇编跳板：从 x64 生成码经 `ADR x16, ret; LDR x17, [x28, #HELPERS]; BR x17`
// 进入，完整保存 x0..x15、x19..x22、x23..x26、x29/x30、NZCV、FPCR/FPSR 与全部 128 位 q0..q16，
// 恢复宿主 Android x18（ShadowCallStack）与宿主 FPCR 后调用 `extern "C"` Rust Helper，
// 退出前在已登记的 `shim_helper_window` 中检查 `Frame.pending` 避免丢弃边沿 SIGCHLD 通知。
//
// 栈帧布局（528 字节，16 字节对齐）：
//   [sp, #0..#16]    AAPCS64 帧链记录（host_fp = host_sp + 80, lr = Arena 返回 PC）
//   [sp, #16..#32]   guest 基址影子 x29, x30
//   [sp, #32..#48]   Arena 返回 PC（x16）, guest NZCV
//   [sp, #48..#64]   guest FPSR, guest FPCR
//   [sp, #64..#528]  HelperContext（464 字节：gpr[16], deferred[4], scratch[4], q[17]）

.text
.p2align 4
.global shim_helper_trampoline
.hidden shim_helper_trampoline
shim_helper_trampoline:
hint #38
sub sp, sp, #528
stp x29, x30, [sp, #16]
mrs x17, nzcv
stp x16, x17, [sp, #32]
mrs x16, fpsr
mrs x17, fpcr
stp x16, x17, [sp, #48]
stp x0, x1, [sp, #64]
stp x2, x3, [sp, #80]
stp x4, x5, [sp, #96]
stp x6, x7, [sp, #112]
stp x8, x9, [sp, #128]
stp x10, x11, [sp, #144]
stp x12, x13, [sp, #160]
stp x14, x15, [sp, #176]
stp x19, x20, [sp, #192]
stp x21, x22, [sp, #208]
stp x23, x24, [sp, #224]
stp x25, x26, [sp, #240]
stp q0, q1, [sp, #256]
stp q2, q3, [sp, #288]
stp q4, q5, [sp, #320]
stp q6, q7, [sp, #352]
stp q8, q9, [sp, #384]
stp q10, q11, [sp, #416]
stp q12, q13, [sp, #448]
stp q14, q15, [sp, #480]
str q16, [sp, #512]
// 建立 AAPCS64 帧记录并恢复宿主 Android x18（ShadowCallStack）及按需切换宿主 FPCR。
ldr x19, [x28, #{host_sp}]
add x16, x19, #80
ldr x17, [sp, #32]
stp x16, x17, [sp, #0]
mov x29, sp
ldr x18, [x19, #96]
ldr x20, [x19, #120]
ldr x21, [sp, #56]
cmp x21, x20
b.eq .Lhelper_enter_fpcr_done
msr fpcr, x20
.Lhelper_enter_fpcr_done:
// 通过 Frame.helpers[1] 派发，不把 Rust 函数绝对地址编入 Arena/SHC3 代码。
ldr x16, [x28, #{helper_table}]
ldr x16, [x16, w26, uxtw #3]
mov x0, x28
add x1, sp, #64
blr x16
// Helper 返回值为 Arena 返回 PC 的字节增量（0 或 8），据此分流故障/成功提交点。
ldr x16, [sp, #32]
add x16, x16, x0
str x16, [sp, #32]
cmp x21, x20
b.eq .Lhelper_exit_fpcr_done
msr fpcr, x21
.Lhelper_exit_fpcr_done:
ldr x16, [sp, #48]
mrs x17, fpsr
cmp x17, x16
b.eq .Lhelper_exit_fpsr_done
msr fpsr, x16
.Lhelper_exit_fpsr_done:
ldp q0, q1, [sp, #256]
ldp q2, q3, [sp, #288]
ldp q4, q5, [sp, #320]
ldp q6, q7, [sp, #352]
ldp q8, q9, [sp, #384]
ldp q10, q11, [sp, #416]
ldp q12, q13, [sp, #448]
ldp q14, q15, [sp, #480]
ldr q16, [sp, #512]
ldp x0, x1, [sp, #64]
ldp x2, x3, [sp, #80]
ldp x4, x5, [sp, #96]
ldp x6, x7, [sp, #112]
ldp x8, x9, [sp, #128]
ldp x10, x11, [sp, #144]
ldp x12, x13, [sp, #160]
ldp x14, x15, [sp, #176]
ldp x19, x20, [sp, #192]
ldp x21, x22, [sp, #208]
ldp x23, x24, [sp, #224]
ldp x25, x26, [sp, #240]
ldp x29, x30, [sp, #16]
ldp x16, x17, [sp, #32]
msr nzcv, x17
add sp, sp, #528
.global shim_helper_window
.hidden shim_helper_window
shim_helper_window:
ldr x17, [x28, #{pending}]
cbz x17, .Lhelper_resume
// slot.pending 仅由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_helper_abort
.Lhelper_resume:
br x16
.global shim_helper_window_end
.hidden shim_helper_window_end
shim_helper_window_end:
.global shim_helper_abort
.hidden shim_helper_abort
shim_helper_abort:
// 控制通知落入 Helper 或待处理检查窗口：x16 为精确 Arena 续点，写回 exit_code 并
// 保存全部 guest 现场后返回 INTERRUPTED，由 signal/run.rs 按该续点的恢复表完成离场。
str x16, [x28, #{exit_code}]
shim_save_guest
mov x0, #-1
ldr x16, [x28, #{entry}]
adr x17, shim_leave_dit
cmp x16, x17
b.eq shim_restore_host_dit
b shim_restore_host
