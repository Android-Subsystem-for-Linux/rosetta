.p2align 4
.global shim_enter
.hidden shim_enter
shim_enter:
hint #38
shim_save_host
str x2, [x0, #{control}]
adr x2, shim_leave
// 仅在 Arena.code_epoch 相对本线程上次观测推进（或首次入场）时执行 ISB；
// 稳态 syscall 复用同一代码区时跳过流水线冲刷。
cbz x3, .Lenter_no_isb
isb
.Lenter_no_isb:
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
// 原始测试入口没有执行线程登记，也就没有待处理字。
ldr x16, [x28, #{pending}]
cbz x16, .Lentry_pending_done
ldar w16, [x16]
cbnz w16, shim_abort_entry
.Lentry_pending_done:
// 进入 shim_load_guest 时硬件 FPCR/FPSR 恒等于宿主保存槽 [sp, #112..#128]
// （shim_gate_leave 冷路径重入前已恢复 fpsr），相等时跳过昂贵的 msr。
ldp x16, x17, [sp, #112]
ldr x0, [x28, #{fpsr}]
cmp x0, x16
b.eq .Lload_fpsr_done
msr fpsr, x0
.Lload_fpsr_done:
ldr x0, [x28, #{fpcr}]
cmp x0, x17
b.eq .Lload_fpcr_done
msr fpcr, x0
.Lload_fpcr_done:
mov x17, x1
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
ldp x0, x1, [x28, #0]
ldp x2, x3, [x28, #16]
ldp x4, x5, [x28, #32]
ldp x6, x7, [x28, #48]
ldp x8, x9, [x28, #64]
ldp x10, x11, [x28, #80]
ldp x12, x13, [x28, #96]
ldp x14, x15, [x28, #112]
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
ldp x20, x21, [x28, #160]
ldp x22, x23, [x28, #176]
ldp x24, x25, [x28, #192]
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
// 冷路径（故障、中断、gate 离场）：无条件恢复宿主 FPCR/FPSR，不依赖热路径保存的 guest 槽。
shim_restore_host:
ldr x16, [x28, #{host_sp}]
mov sp, x16
ldr x16, [sp, #112]
msr fpsr, x16
ldr x16, [sp, #120]
msr fpcr, x16
b .Lrestore_host_regs
.p2align 4
.global shim_leave
.hidden shim_leave
shim_leave:
hint #38
shim_save_guest
shim_restore_saved_host_fast:
ldr x16, [x28, #{host_sp}]
mov sp, x16
ldr x16, [sp, #112]
ldr x17, [x28, #{fpsr}]
cmp x16, x17
b.eq .Lleave_fpsr_done
msr fpsr, x16
.Lleave_fpsr_done:
ldr x16, [sp, #120]
ldr x17, [x28, #{fpcr}]
cmp x16, x17
b.eq .Lrestore_host_regs
msr fpcr, x16
.Lrestore_host_regs:
ldr x16, [sp, #104]
msr nzcv, x16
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
ldr x16, [x28, #{host_sp}]
ldr x16, [x16, #256]
msr S3_3_C4_C2_5, x16
b shim_restore_host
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
// 执行 msr DIT 后始终执行 ISB 同步（同时满足 need_isb 要求）。
isb
b shim_load_guest
.global shim_leave_dit
.hidden shim_leave_dit
shim_leave_dit:
hint #38
shim_save_guest
mrs x16, S3_3_C4_C2_5
orr x0, x0, x16
ldr x16, [x28, #{host_sp}]
ldr x16, [x16, #256]
msr S3_3_C4_C2_5, x16
b shim_restore_saved_host_fast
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
// 恢复宿主 fpsr 以维持 shim_load_guest“硬件 fpsr == [sp, #112]”的不变量。
ldr x16, [sp, #112]
msr fpsr, x16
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
b.eq shim_restore_host_dit
b shim_restore_host
