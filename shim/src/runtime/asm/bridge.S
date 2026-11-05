// x64rt bridge 的直接调用，对应 Box64 ARM64 dynarec 的 call_n：x64 INT3 出口在
// 已登记 wrapper 的 bridge 上把 x64 现场存到 A64 栈，按 AAPCS64 以 RDI..R9 调用
// 目标 A64 函数，LR 指向 X64rtBridges.return_address（HLT #0x725）。返回点从记录
// 恢复 x64，RAX/RDX 取 x0/x1，从 bridge 的 RET 继续。
//
// A64 执行期间 Frame 只有 A64 架构现场可靠（Context 经 Sentry 往返只重载这部分），
// x64 的其余状态全部在记录里。
//
// 两段都不经 Rust：提交前只改 scratch，任何条件不满足或 guarded 段内的故障都按
// 原出口继续（INT3 交 gate，返回点交 Rust 的 Gate::bridge_return）；提交后现场已
// 是新 ISA，查表未命中或 window 内的控制通知以 Fallthrough 离场。提交到 window
// 之间的控制通知只置 pending，由 window 检查。

// 按 Frame.tables 中偏移 tables 的根两级查表，目标入口留在 x16；只用 x16/x17。
.macro shim_bridge_lookup target, tables, shift, bits, miss
ldr x16, [x28, #\tables]
cbz x16, \miss
lsr x17, \target, #{guest_bits}
cbnz x17, \miss
ubfx x17, \target, #{root_shift}, #{root_bits}
ldr x16, [x16, x17, lsl #3]
cbz x16, \miss
ubfx x17, \target, #\shift, #\bits
ldr x16, [x16, x17, lsl #3]
cbz x16, \miss
.endm

// Frame 的 x64 会话状态（256 字节）在 Frame 与记录之间整块搬运。
.macro shim_bridge_copy source, destination, first, second
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240
ldp \first, \second, [\source, #\offset]
stp \first, \second, [\destination, #\offset]
.endr
.endm

.text
.p2align 4
.global shim_bridge
.hidden shim_bridge
shim_bridge:
ldr x16, [x28, #{isa}]
cbz x16, shim_bridge_return
shim_bridge_call:
// x64 现场在 x0–x15、x19–x22、q0–q15；Frame.pc = bridge+1，Frame.exit = INT3。
// x16/x17、x23–x26、x29/x30 与 q16–q31 不属于 x64 现场。
ldr x16, [x28, #{x64rt_bridges}]
cbz x16, shim_bridge_call_slow
ldr x17, [x28, #{entry}]
adr x23, shim_leave_dit
cmp x17, x23
b.eq shim_bridge_call_slow
ldr x23, [x28, #{pc}]
sub x23, x23, #1
add x24, x27, x23
add x16, x27, x16
.global shim_bridge_call_guarded
.hidden shim_bridge_call_guarded
shim_bridge_call_guarded:
// onebridge_t：CC 'S' 'C' wrapper(8) function(8) C3。
ldrh w25, [x24, #1]
mov w26, #0x4353
cmp w25, w26
b.ne shim_bridge_call_slow
ldrb w25, [x24, #19]
cmp w25, #0xc3
b.ne shim_bridge_call_slow
ldur x25, [x24, #3]
// wrapper 为 0 是 Box64 的 ExitEmulation，交 x64Int3 结束本次 x64 执行。
cbz x25, shim_bridge_call_slow
ubfx x26, x25, #2, #{slot_bits}
mov w17, #{probes}
1:
add x29, x16, x26, lsl #3
ldr x29, [x29, #{wrappers}]
cmp x29, x25
b.eq 2f
cbz x29, shim_bridge_call_slow
add x26, x26, #1
and x26, x26, #{slot_mask}
subs w17, w17, #1
b.ne 1b
b shim_bridge_call_slow
2:
ldur x25, [x24, #11]
ldr x29, [x16]
ldr x30, [x28, #{resume_sp}]
sub x30, x30, #{record_size}
and x30, x30, #-16
add x30, x27, x30
add x26, x23, #19
ldr x16, [x28, #{flags}]
stp x26, x16, [x30, #{record_rip}]
mrs x16, fpcr
mrs x17, fpsr
stp x16, x17, [x30, #{record_fpcr}]
ldp x16, x17, [x28, #{tls}+16]
stp x16, x17, [x30, #{record_segments}]
stp x0, x1, [x30, #{record_gpr}+0]
stp x2, x3, [x30, #{record_gpr}+16]
stp x4, x5, [x30, #{record_gpr}+32]
stp x6, x7, [x30, #{record_gpr}+48]
stp x8, x9, [x30, #{record_gpr}+64]
stp x10, x11, [x30, #{record_gpr}+80]
stp x12, x13, [x30, #{record_gpr}+96]
stp x14, x15, [x30, #{record_gpr}+112]
stp q0, q1, [x30, #{record_q}+0]
stp q2, q3, [x30, #{record_q}+32]
stp q4, q5, [x30, #{record_q}+64]
stp q6, q7, [x30, #{record_q}+96]
stp q8, q9, [x30, #{record_q}+128]
stp q10, q11, [x30, #{record_q}+160]
stp q12, q13, [x30, #{record_q}+192]
stp q14, q15, [x30, #{record_q}+224]
ldp q16, q17, [x28, #{q}+256]
ldp q18, q19, [x28, #{q}+288]
ldp q20, q21, [x28, #{q}+320]
ldp q22, q23, [x28, #{q}+352]
ldp q24, q25, [x28, #{q}+384]
ldp q26, q27, [x28, #{q}+416]
ldp q28, q29, [x28, #{q}+448]
ldp q30, q31, [x28, #{q}+480]
stp q16, q17, [x30, #{record_q}+256]
stp q18, q19, [x30, #{record_q}+288]
stp q20, q21, [x30, #{record_q}+320]
stp q22, q23, [x30, #{record_q}+352]
stp q24, q25, [x30, #{record_q}+384]
stp q26, q27, [x30, #{record_q}+416]
stp q28, q29, [x30, #{record_q}+448]
stp q30, q31, [x30, #{record_q}+480]
// Box64 call_n 同样写回 RSP/RBP：目标函数回调 x64 时 RunFunctionWithEmu 以它们为栈。
ldr x16, [x28, #{x64rt}]
add x16, x27, x16
stp x4, x5, [x16, #{emu_regs}+32]
str x26, [x16, #{emu_ip}]
add x16, x28, #{session}
add x17, x30, #{record_session}
shim_bridge_copy x16, x17, x24, x26
.global shim_bridge_call_guarded_end
.hidden shim_bridge_call_guarded_end
shim_bridge_call_guarded_end:
// 提交 A64：参数 x0..x5 = RDI、RSI、RDX、RCX、R8、R9。与 gate 相同，切换后的
// Frame.exit 为 Fallthrough。
str xzr, [x28, #{isa}]
str xzr, [x28, #{exit}]
str x25, [x28, #{pc}]
ldr x16, [x28, #{resume_flags}]
str x16, [x28, #{flags}]
msr nzcv, x16
ldr x16, [x28, #{resume_fpcr}]
msr fpcr, x16
ldr x16, [x28, #{resume_fpsr}]
msr fpsr, x16
mov x3, x1
mov x1, x6
mov x0, x7
mov x4, x8
mov x5, x9
mov sp, x30
mov x30, x29
ldr x29, [x28, #{resume_sp}]
shim_bridge_lookup x25, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_bridge_call_abort
.global shim_bridge_call_window
.hidden shim_bridge_call_window
shim_bridge_call_window:
ldr x17, [x28, #{pending}]
cbz x17, 3f
ldar w17, [x17]
cbnz w17, shim_bridge_call_abort
3:
br x16
.global shim_bridge_call_window_end
.hidden shim_bridge_call_window_end
shim_bridge_call_window_end:
.global shim_bridge_call_abort
.hidden shim_bridge_call_abort
shim_bridge_call_abort:
ldr x16, [x28, #{entry}]
br x16
.global shim_bridge_call_slow
.hidden shim_bridge_call_slow
shim_bridge_call_slow:
ldr x16, [x28, #{gate}]
br x16

shim_bridge_return:
// A64 现场：x0/x1 是返回值，SP 是记录；Frame.exit = X64rtReturn。
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_bridge_return_slow
ldr x16, [x28, #{entry}]
adr x17, shim_leave_dit
cmp x16, x17
b.eq shim_bridge_return_slow
mov x16, sp
.global shim_bridge_return_guarded
.hidden shim_bridge_return_guarded
shim_bridge_return_guarded:
// 记录不足一页，首尾可读即整块可读。
ldr x17, [x16, #{record_size}-8]
ldr x17, [x16, #{record_rip}]
.global shim_bridge_return_guarded_end
.hidden shim_bridge_return_guarded_end
shim_bridge_return_guarded_end:
// 提交 x64；x19–x22 的延迟标志记录按 AAPCS64 由被调用方保持。
str x17, [x28, #{pc}]
str xzr, [x28, #{exit}]
mov x26, x17
mov x2, x1
ldr x1, [x16, #{record_gpr}+8]
ldp x3, x4, [x16, #{record_gpr}+24]
ldp x5, x6, [x16, #{record_gpr}+40]
ldp x7, x8, [x16, #{record_gpr}+56]
ldp x9, x10, [x16, #{record_gpr}+72]
ldp x11, x12, [x16, #{record_gpr}+88]
ldp x13, x14, [x16, #{record_gpr}+104]
ldr x15, [x16, #{record_gpr}+120]
ldp q0, q1, [x16, #{record_q}+0]
ldp q2, q3, [x16, #{record_q}+32]
ldp q4, q5, [x16, #{record_q}+64]
ldp q6, q7, [x16, #{record_q}+96]
ldp q8, q9, [x16, #{record_q}+128]
ldp q10, q11, [x16, #{record_q}+160]
ldp q12, q13, [x16, #{record_q}+192]
ldp q14, q15, [x16, #{record_q}+224]
ldp q16, q17, [x16, #{record_q}+256]
ldp q18, q19, [x16, #{record_q}+288]
ldp q20, q21, [x16, #{record_q}+320]
ldp q22, q23, [x16, #{record_q}+352]
ldp q24, q25, [x16, #{record_q}+384]
ldp q26, q27, [x16, #{record_q}+416]
ldp q28, q29, [x16, #{record_q}+448]
ldp q30, q31, [x16, #{record_q}+480]
stp q16, q17, [x28, #{q}+256]
stp q18, q19, [x28, #{q}+288]
stp q20, q21, [x28, #{q}+320]
stp q22, q23, [x28, #{q}+352]
stp q24, q25, [x28, #{q}+384]
stp q26, q27, [x28, #{q}+416]
stp q28, q29, [x28, #{q}+448]
stp q30, q31, [x28, #{q}+480]
ldp x23, x24, [x16, #{record_flags}]
str x23, [x28, #{flags}]
msr fpcr, x24
ldr x23, [x16, #{record_fpsr}]
msr fpsr, x23
ldp x23, x24, [x16, #{record_segments}]
stp x23, x24, [x28, #{tls}+16]
add x23, x16, #{record_session}
add x24, x28, #{session}
shim_bridge_copy x23, x24, x25, x16
// 与 gate 离场相同，x64 目标产物入场时 Frame.deferred 等于 x19–x22。
stp x19, x20, [x28, #{deferred}]
stp x21, x22, [x28, #{deferred}+16]
mov x23, #1
str x23, [x28, #{isa}]
ldr x23, [x28, #{host_sp}]
mov sp, x23
shim_bridge_lookup x26, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_bridge_return_abort
.global shim_bridge_return_window
.hidden shim_bridge_return_window
shim_bridge_return_window:
ldr x17, [x28, #{pending}]
cbz x17, 3f
ldar w17, [x17]
cbnz w17, shim_bridge_return_abort
3:
br x16
.global shim_bridge_return_window_end
.hidden shim_bridge_return_window_end
shim_bridge_return_window_end:
.global shim_bridge_return_abort
.hidden shim_bridge_return_abort
shim_bridge_return_abort:
ldr x16, [x28, #{entry}]
br x16
.global shim_bridge_return_slow
.hidden shim_bridge_return_slow
shim_bridge_return_slow:
ldr x16, [x28, #{entry}]
br x16
