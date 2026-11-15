.p2align 4
.global shim_enter
.hidden shim_enter
shim_enter:
hint #38
shim_save_host
str x2, [x0, #{control}]
adr x2, shim_leave
// 从 Rust 入场前同步上下文：代码区回收复用地址前已排空全部执行者，它们从这里重新
// 入场。gate 在同一原生调用内重新入场，期间不会发生回收，不再执行 ISB。
isb
shim_load_guest:
mov x28, x0
mov x16, sp
str x16, [x28, #{host_sp}]
str x2, [x28, #{entry}]
adr x16, shim_gate_leave
str x16, [x28, #{gate}]
adr x16, shim_bridge_call
adr x17, shim_leave_dit
cmp x2, x17
adr x17, shim_bridge_dit
csel x16, x17, x16, eq
str x16, [x28, #{bridge}]
.global shim_entry_abortable
.hidden shim_entry_abortable
shim_entry_abortable:
ldr x16, [x28, #{control}]
cbz x16, .Lentry_ready
ldr x3, [x16, #{control_message}]
cbz x3, .Lentry_ready
stlr wzr, [x3]
.Lentry_ready:
// 原始测试入口没有执行线程登记，也就没有待处理字。
ldr x16, [x28, #{pending}]
cbz x16, .Lentry_pending_done
ldar w16, [x16]
cbnz w16, shim_abort_entry
.Lentry_pending_done:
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
ldr x27, [x28, #{window_base}]
ldr x16, [x28, #{isa}]
cbnz x16, 1f
ldp q16, q17, [x28, #{q}+256]
ldp q18, q19, [x28, #{q}+288]
ldp q20, q21, [x28, #{q}+320]
ldp q22, q23, [x28, #{q}+352]
ldp q24, q25, [x28, #{q}+384]
ldp q26, q27, [x28, #{q}+416]
ldp q28, q29, [x28, #{q}+448]
ldp q30, q31, [x28, #{q}+480]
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
// A64 guest SP lives in the hardware SP as B+SP for the whole native call:
// stack accesses keep their original encoding, writeback and alignment check.
// Abort and fault paths restore the host stack from Frame.host_sp.
ldr x16, [x28, #{sp}]
add sp, x16, x27
b 2f
1:
ldp x19, x20, [x28, #{deferred}]
ldp x21, x22, [x28, #{deferred}+16]
2:
clrex
br x17
.global shim_entry_end
.hidden shim_entry_end
shim_entry_end:
// 这里尚未执行任何 guest 指令，Frame 仍是完整入口现场。
shim_abort_entry:
mov x0, #-1
ldr x16, [x28, #{entry}]
adr x17, shim_leave_dit
cmp x16, x17
b.eq shim_restore_host_dit
b shim_restore_host
.p2align 4
.global shim_restore_host
.hidden shim_restore_host
shim_restore_host:
shim_publish_prep
b shim_restore_saved_host
.p2align 4
.global shim_leave
.hidden shim_leave
shim_leave:
hint #38
shim_publish_prep
shim_save_guest
shim_restore_saved_host:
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
.global shim_restore_saved_host_end
.hidden shim_restore_saved_host_end
shim_restore_saved_host_end:
.p2align 4
.global shim_restore_host_dit
.hidden shim_restore_host_dit
shim_restore_host_dit:
shim_publish_prep
b shim_restore_saved_host_dit
.p2align 4
.global shim_enter_dit
.hidden shim_enter_dit
shim_enter_dit:
hint #38
shim_save_host
str x2, [x0, #{control}]
mrs x16, S3_3_C4_C2_5
str x16, [sp, #256]
ldr x16, [x0, #{flags}]
msr S3_3_C4_C2_5, x16
adr x2, shim_leave_dit
isb
b shim_load_guest
.global shim_leave_dit
.hidden shim_leave_dit
shim_leave_dit:
hint #38
shim_publish_prep
shim_save_guest
mrs x16, S3_3_C4_C2_5
orr x0, x0, x16
shim_restore_saved_host_dit:
ldr x16, [x28, #{host_sp}]
ldr x16, [x16, #256]
msr S3_3_C4_C2_5, x16
b shim_restore_saved_host
.global shim_asm_end
.hidden shim_asm_end
shim_asm_end:
// 执行映像入口与 x64 事件的 ISA 切换出口。Frame 保存完整现场后在宿主栈上调用 Gate::native：
// 返回目标入口时按新的 Frame 原路入场（含待处理检查），返回 0 时与普通
// 离场相同，x0 取 Frame.flags（Gate::native 已合并 A64 PSTATE）。
// 本段没有 guest 指令，控制信号只置 pending，由重新入场检查。
.p2align 4
.global shim_gate_leave
.hidden shim_gate_leave
shim_gate_leave:
hint #38
shim_publish_prep
shim_save_guest
ldr x16, [x28, #{host_sp}]
mov sp, x16
ldr x18, [sp, #96]
ldr x16, [sp, #120]
msr fpcr, x16
mov x1, x0
mov x2, #0
ldr x16, [x28, #{entry}]
adr x17, shim_leave_dit
cmp x16, x17
b.ne 1f
mrs x16, S3_3_C4_C2_5
orr x1, x1, x16
mov x2, #{dit_mask}
1:
mov x0, x28
mov x29, #0
bl {gate_native}
ldr x2, [x28, #{entry}]
adr x17, shim_leave_dit
cbz x0, 2f
mov x1, x0
mov x0, x28
cmp x2, x17
b.ne shim_load_guest
ldr x16, [x28, #{flags}]
msr S3_3_C4_C2_5, x16
// 与 shim_enter_dit 相同，生成码之前同步 DIT 的写入。
isb
b shim_load_guest
2:
ldr x0, [x28, #{flags}]
cmp x2, x17
b.eq shim_restore_saved_host_dit
b shim_restore_saved_host
