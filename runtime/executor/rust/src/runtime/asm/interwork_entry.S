// ============================================================================
// 2. EXECUTION_ENTER 纯汇编入场（A64 -> x64，含内联 park，取代 Gate::native）
// ============================================================================
.p2align 4
shim_interwork_enter:
// x0 = view_addr（提交前绝不改写）；x15 保存原始 A64 NZCV，故障回退时还原。
mrs x15, nzcv
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_enter_slow
ldr x14, [x28, #{window_size}]
shim_interwork_bounds x0, {view_size}, x14, shim_interwork_enter_slow
.global shim_interwork_enter_guarded
.hidden shim_interwork_enter_guarded
shim_interwork_enter_guarded:
add x16, x27, x0
ldp x1, x2, [x16, #0]
ldp x3, x4, [x16, #16]
// 拒绝未知 view.flags 位，并对称校验目标 ISA（X64/X86）是否获当前地址空间授权。
bic x16, x4, #{view_flags_mask}
cbnz x16, shim_interwork_enter_slow
ldr w16, [x28, #{allowed_isa}]
ubfx x17, x4, #{view_mode_x86_bit}, #1
lsr w16, w16, w17
tbz w16, #0, shim_interwork_enter_slow
shim_interwork_bounds x1, {registers_size}, x14, shim_interwork_enter_slow
shim_interwork_bounds x2, {segments_size}, x14, shim_interwork_enter_slow
shim_interwork_bounds x3, {floating_size}, x14, shim_interwork_enter_slow
// 读探测三段状态首尾字节（各段均 <= 4096 B），缺页无副作用回退 Rust。
add x16, x27, x1
ldrb w17, [x16]
ldrb w17, [x16, #{registers_size}-1]
add x16, x27, x2
ldrb w17, [x16]
ldrb w17, [x16, #{segments_size}-1]
add x16, x27, x3
ldrb w17, [x16]
ldrb w17, [x16, #{floating_size}-1]
// 若嵌套在未停放的 shim_bridge 内，写探测外层 stack_record 首尾字节供下方内联 park。
ldr x12, [x28, #{call}]
cbz x12, 1f
ldr x11, [x28, #{stack_record}]
shim_interwork_bounds x11, {record_size}, x14, shim_interwork_enter_slow
add x16, x27, x11
ldrb w17, [x16, #{record_call}]
strb w17, [x16, #{record_call}]
ldrb w17, [x16, #{record_size}-1]
strb w17, [x16, #{record_size}-1]
1:
.global shim_interwork_enter_guarded_end
.hidden shim_interwork_enter_guarded_end
shim_interwork_enter_guarded_end:
// 提交点：首先按需内联 park 外层 bridge 调用（不触碰 x1..x4、x15、x19..x30、sp、d8..d15）。
cbz x12, 2f
add x5, x28, #{call}
add x6, x27, x11
add x7, x6, #{record_call}
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 272
ldp x8, x9, [x5, #\offset]
stp x8, x9, [x7, #\offset]
.endr
add x7, x6, #{record_floating}
ldr x8, [x28, #{x87_status}]
ldr w9, [x28, #{x87_selectors}]
ldr w10, [x28, #{mxcsr}]
orr x9, x9, x10, lsl #32
stp x8, x9, [x7, #0]
add x5, x28, #{x87_ip}
ldp x8, x9, [x5]
stp x8, x9, [x7, #16]
add x5, x28, #{x87}
add x7, x7, #32
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112
ldp x8, x9, [x5, #\offset]
stp x8, x9, [x7, #\offset]
.endr
2:
// 保存 A64 调用方 callee-saved 至 Frame.execution；guest x18/x27/x28 从 Frame.gpr 拷贝。
add x16, x28, #{call}
stp x1, x2, [x16, #0]
stp x3, x4, [x16, #16]
sub x5, sp, x27
stp x30, x5, [x16, #{call_resume_pc}]
ldr x5, [x28, #{flags}]
bic x5, x5, #0xf0000000
orr x5, x5, x15
str x5, [x16, #{call_resume_flags}]
ldp x5, x6, [x28, #{tls}]
stp x5, x6, [x16, #{call_resume_tls}]
ldp x5, x6, [x28, #{tls}+16]
stp x5, x6, [x16, #{call_resume_tls}+16]
mrs x14, fpcr
mrs x5, fpsr
stp x14, x5, [x16, #{call_resume_fpcr}]
cbz x5, 3f
msr fpsr, xzr
3:
stp x19, x20, [x16, #{call_callee_gpr}+0]
stp x21, x22, [x16, #{call_callee_gpr}+16]
stp x23, x24, [x16, #{call_callee_gpr}+32]
stp x25, x26, [x16, #{call_callee_gpr}+48]
ldp x5, x6, [x28, #216]
stp x5, x6, [x16, #{call_callee_gpr}+64]
ldr x5, [x28, #144]
stp x29, x5, [x16, #{call_callee_gpr}+80]
stp d8, d9, [x16, #{call_callee_d}+0]
stp d10, d11, [x16, #{call_callee_d}+16]
stp d12, d13, [x16, #{call_callee_d}+32]
stp d14, d15, [x16, #{call_callee_d}+48]
ldr x5, [x28, #{execution_binding}]
ldr x6, [x28, #{execution_binding}+8]
stp x5, x6, [x16, #{call_return_address}]
str xzr, [x16, #{call_stack_record}]

// 载入 x86/x64 完整架构现场：sp 切宿主栈、32 B segments、160 B floating、656 B registers。
ldr x16, [x28, #{host_sp}]
mov sp, x16
add x16, x27, x2
ldp x5, x6, [x16]
stp x5, x6, [x28, #{tls}+16]
ldp x5, x6, [x16, #16]
mov w6, w6
add x17, x28, #{seg_selectors}
stp x5, x6, [x17]
add x16, x27, x3
ldp x5, x6, [x16]
str x5, [x28, #{x87_status}]
mov w7, w6
str x7, [x28, #{x87_selectors}]
lsr x6, x6, #32
str x6, [x28, #{mxcsr}]
ldp x5, x7, [x16, #16]
add x17, x28, #{x87_ip}
stp x5, x7, [x17]
ldr x10, [x28, #{x64_features}]
ldar w10, [x10]
ldr w11, [x28, #{x64_dirty}]
// x87/MMX 128 B：ZERO_X87=1 且未编译 x87/MMX 且本 Frame 已知干净时直接跳过。
tbz x4, #{view_zero_x87_bit}, .Lenter_x87_dirty
tbnz w10, #{feature_x87_bit}, .Lenter_x87_dirty
tbz w11, #{dirty_x87_bit}, .Lenter_x87_done
bic w11, w11, #{dirty_x87_mask}
b .Lenter_x87_copy
.Lenter_x87_dirty:
orr w11, w11, #{dirty_x87_mask}
.Lenter_x87_copy:
ldp q16, q17, [x16, #32]
ldp q18, q19, [x16, #64]
ldp q20, q21, [x16, #96]
ldp q22, q23, [x16, #128]
add x17, x28, #{x87}
stp q16, q17, [x17, #0]
stp q18, q19, [x17, #32]
stp q20, q21, [x17, #64]
stp q22, q23, [x17, #96]
.Lenter_x87_done:
shim_interwork_fpcr_from_mxcsr w6
cmp x16, x14
b.eq 4f
msr fpcr, x16
4:
add x25, x27, x1
ldp x5, x26, [x25, #128]
str x5, [x28, #{flags}]
// YMM 高半部 256 B：ZERO_YMM=1 且未编译 256 位 VEX/XSAVE 且本 Frame 已知干净时直接跳过。
tbz x4, #{view_zero_ymm_bit}, .Lenter_ymm_dirty
tbnz w10, #{feature_ymm_bit}, .Lenter_ymm_dirty
tbz w11, #{dirty_ymm_bit}, .Lenter_ymm_done
bic w11, w11, #{dirty_ymm_mask}
b .Lenter_ymm_copy
.Lenter_ymm_dirty:
orr w11, w11, #{dirty_ymm_mask}
.Lenter_ymm_copy:
ldp q16, q17, [x25, #400]
ldp q18, q19, [x25, #432]
ldp q20, q21, [x25, #464]
ldp q22, q23, [x25, #496]
ldp q24, q25, [x25, #528]
ldp q26, q27, [x25, #560]
ldp q28, q29, [x25, #592]
ldp q30, q31, [x25, #624]
stp q16, q17, [x28, #{q}+256]
stp q18, q19, [x28, #{q}+288]
stp q20, q21, [x28, #{q}+320]
stp q22, q23, [x28, #{q}+352]
stp q24, q25, [x28, #{q}+384]
stp q26, q27, [x28, #{q}+416]
stp q28, q29, [x28, #{q}+448]
stp q30, q31, [x28, #{q}+480]
.Lenter_ymm_done:
str w11, [x28, #{x64_dirty}]
ldp q0, q1, [x25, #144]
ldp q2, q3, [x25, #176]
ldp q4, q5, [x25, #208]
ldp q6, q7, [x25, #240]
ldp q8, q9, [x25, #272]
ldp q10, q11, [x25, #304]
ldp q12, q13, [x25, #336]
ldp q14, q15, [x25, #368]
ldp x0, x1, [x25, #0]
ldp x2, x3, [x25, #16]
ldp x4, x5, [x25, #32]
ldp x6, x7, [x25, #48]
ldp x8, x9, [x25, #64]
ldp x10, x11, [x25, #80]
ldp x12, x13, [x25, #96]
ldp x14, x15, [x25, #112]
mov x19, #0
mov x20, #0
mov x21, #0
mov x22, #0
// 此时 x4 已载入 guest RSP/ESP，必须从 Frame.execution.state.flags 读取模式位。
ldr x16, [x28, #{view_flags}]
tbnz x16, #{view_mode_x86_bit}, .Lenter_x86
mov x16, #1
str x16, [x28, #{isa}]
shim_interwork_cached x26, x29, x24, {lookup}+8, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_interwork_enter_abort
.global shim_interwork_enter_window
.hidden shim_interwork_enter_window
shim_interwork_enter_window:
ldr x17, [x28, #{pending}]
cbz x17, 5f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_interwork_enter_abort
5:
br x16
.global shim_interwork_enter_window_end
.hidden shim_interwork_enter_window_end
shim_interwork_enter_window_end:
.global shim_interwork_enter_abort
.hidden shim_interwork_enter_abort
shim_interwork_enter_abort:
str x26, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.Lenter_x86:
// 保留上方已载入的 x8..x15（防止退场写回破坏调用方视图），仅零扩展 32 位通用寄存器与 EIP。
mov w0, w0
mov w1, w1
mov w2, w2
mov w3, w3
mov w4, w4
mov w5, w5
mov w6, w6
mov w7, w7
mov w26, w26
mov x16, #2
str x16, [x28, #{isa}]
shim_interwork_cached x26, x29, x24, {lookup}+16, {tables}+16, {x86_leaf_shift}, {x86_leaf_bits}, shim_interwork_enter_abort
b shim_interwork_enter_window
.global shim_interwork_enter_slow
.hidden shim_interwork_enter_slow
shim_interwork_enter_slow:
msr nzcv, x15
shim_interwork_enter_dit:
mov x16, #{execution_enter}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

// ============================================================================
// 3. x64 SYSCALL 8 指令直通分流 + 纯汇编 leave（INT3 未中/带前缀 & 状态 syscall）
// ============================================================================
.p2align 4
shim_interwork_syscall:
// x0 = RAX (x64_nr)，x23 = next_pc，x24 = encoded ExitKind::Syscall。
ldr x16, [x28, #{call}]
cbz x16, shim_interwork_leave_slow
ldr x16, [x28, #{view_flags}]
tbnz x16, #0, shim_interwork_leave_syscall
ldr x16, [x28, #{syscall_map}]
cbz x16, shim_interwork_leave_syscall
cmp x0, #{syscall_slots}
b.hs shim_interwork_leave_syscall
ldrh w17, [x16, x0, lsl #1]
cbz w17, shim_interwork_leave_syscall
// 命中直通白名单：直接走 shim_leave 回 Rust State::run()，由亲和门铃直交 Sentry。
str x23, [x28, #{pc}]
str x24, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

shim_interwork_leave_syscall:
mov x30, #{exit_syscall}
b .Linterwork_leave_common

.p2align 4
shim_interwork_leave_breakpoint:
mov x30, #{exit_breakpoint}

.Linterwork_leave_common:
// x23 = next_pc，x24 = encoded ExitKind，x30 = ExecutionExit（1=Syscall / 2=Breakpoint）。
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_leave_slow
ldr x16, [x28, #{call}]
cbz x16, shim_interwork_leave_slow
// 内联物化 8/16/32/64 位 ADD/SUB/AND/OR/XOR 与 INC/DEC 延迟标志至 x25；
// 提交前绝不改写 x0..x15、x19..x22、q0..q15 或 Frame.flags。
ldr x25, [x28, #{flags}]
cbz x22, .Lleave_flags_ready
lsr x16, x22, #7
cbnz x16, shim_interwork_leave_slow
and w16, w22, #7
cbz w16, shim_interwork_leave_slow
cmp w16, #5
b.hi shim_interwork_leave_slow
tst w22, #0x20
b.eq 1f
cmp w16, #2
b.hi shim_interwork_leave_slow
b 2f
1:
tbnz w22, #6, shim_interwork_leave_slow
2:
ubfx w17, w22, #3, #2
mov w29, #8
lsl w29, w29, w17
mov w17, #64
sub w29, w17, w29
mov w17, #0x8d5
bic x25, x25, x17
eor w17, w21, w21, lsr #4
and w17, w17, #0xf
mov w26, #0x9669
lsr w17, w26, w17
and w17, w17, #1
orr x25, x25, x17, lsl #2
cmp w16, #2
b.hi .Lleave_flags_logic
lsl x17, x19, x29
lsl x26, x20, x29
b.eq .Lleave_flags_sub
adds x17, x17, x26
cset w26, hs
b .Lleave_flags_arith
.Lleave_flags_sub:
subs x17, x17, x26
cset w26, lo
.Lleave_flags_arith:
cset w17, mi
orr x25, x25, x17, lsl #7
cset w17, eq
orr x25, x25, x17, lsl #6
cset w17, vs
orr x25, x25, x17, lsl #11
tst w22, #0x20
ubfx w17, w22, #6, #1
csel w26, w17, w26, ne
orr x25, x25, x26
eor w17, w19, w20
eor w17, w17, w21
and w17, w17, #0x10
orr x25, x25, x17
b .Lleave_flags_ready
.Lleave_flags_logic:
lsl x17, x21, x29
cmp x17, #0
cset w17, mi
orr x25, x25, x17, lsl #7
cset w17, eq
orr x25, x25, x17, lsl #6
.Lleave_flags_ready:
.global shim_interwork_leave_guarded
.hidden shim_interwork_leave_guarded
shim_interwork_leave_guarded:
ldr x26, [x28, #{call}]
add x26, x27, x26
cmp x30, #{exit_syscall}
csel x16, x23, x1, eq
csel x17, x25, x11, eq
stp x0, x16, [x26, #0]
stp x2, x3, [x26, #16]
stp x4, x5, [x26, #32]
stp x6, x7, [x26, #48]
stp x8, x9, [x26, #64]
stp x10, x17, [x26, #80]
stp x12, x13, [x26, #96]
stp x14, x15, [x26, #112]
stp x25, x23, [x26, #128]
stp q0, q1, [x26, #144]
stp q2, q3, [x26, #176]
stp q4, q5, [x26, #208]
stp q6, q7, [x26, #240]
stp q8, q9, [x26, #272]
stp q10, q11, [x26, #304]
stp q12, q13, [x26, #336]
stp q14, q15, [x26, #368]
// YMM 高半部 256 B：view.flags 声明全零且未编译 256 位 VEX/XSAVE 时跳过写回。
// 将 *x64_features 暂存在 x25[32..63]、x64_dirty 在 x25[0..31]，单次 LDAR 供 YMM 与 x87 共用。
ldr x16, [x28, #{view_flags}]
ldr x17, [x28, #{x64_features}]
ldar w17, [x17]
ldr w25, [x28, #{x64_dirty}]
orr x25, x25, x17, lsl #32
tbz x16, #{view_zero_ymm_bit}, .Lleave_ymm_write
tbz x25, #{feature_ymm_hi_bit}, .Lleave_ymm_done
.Lleave_ymm_write:
ldp q16, q17, [x28, #{q}+256]
ldp q18, q19, [x28, #{q}+288]
ldp q20, q21, [x28, #{q}+320]
ldp q22, q23, [x28, #{q}+352]
ldp q24, q25, [x28, #{q}+384]
ldp q26, q27, [x28, #{q}+416]
ldp q28, q29, [x28, #{q}+448]
ldp q30, q31, [x28, #{q}+480]
stp q16, q17, [x26, #400]
stp q18, q19, [x26, #432]
stp q20, q21, [x26, #464]
stp q22, q23, [x26, #496]
stp q24, q25, [x26, #528]
stp q26, q27, [x26, #560]
stp q28, q29, [x26, #592]
stp q30, q31, [x26, #624]
orr x25, x25, #{dirty_ymm_mask}
.Lleave_ymm_done:
ldr x26, [x28, #{call}+{view_segments}]
add x26, x27, x26
ldp x16, x17, [x28, #{tls}+16]
stp x16, x17, [x26]
add x29, x28, #{seg_selectors}
ldp x16, x17, [x29]
mov w17, w17
stp x16, x17, [x26, #16]
ldr x26, [x28, #{call}+{view_floating}]
add x26, x27, x26
ldr x16, [x28, #{x87_status}]
ldr w17, [x28, #{x87_selectors}]
ldr w29, [x28, #{mxcsr}]
orr x17, x17, x29, lsl #32
stp x16, x17, [x26, #0]
add x29, x28, #{x87_ip}
ldp x16, x17, [x29]
stp x16, x17, [x26, #16]
// x87/MMX 128 B：view.flags 声明全零且未编译 x87/MMX 时跳过写回。
ldr x16, [x28, #{view_flags}]
tbz x16, #{view_zero_x87_bit}, .Lleave_x87_write
tbz x25, #{feature_x87_hi_bit}, .Lleave_x87_done
.Lleave_x87_write:
add x29, x28, #{x87}
ldp q16, q17, [x29, #0]
ldp q18, q19, [x29, #32]
ldp q20, q21, [x29, #64]
ldp q22, q23, [x29, #96]
stp q16, q17, [x26, #32]
stp q18, q19, [x26, #64]
stp q20, q21, [x26, #96]
stp q22, q23, [x26, #128]
orr x25, x25, #{dirty_x87_mask}
.Lleave_x87_done:
.global shim_interwork_leave_guarded_end
.hidden shim_interwork_leave_guarded_end
shim_interwork_leave_guarded_end:
str w25, [x28, #{x64_dirty}]
// 提交 A64：按 AAPCS64 返回 (x0=ExecutionExit, x1=0)，清 Frame.execution.state.registers。
mov x0, x30
mov x1, #0
// 任意 x64 指令边界均有 FPCR == fpcr_from_mxcsr(Frame.mxcsr)，用纯整数指令代替串行 MRS FPCR。
ldr w13, [x28, #{mxcsr}]
shim_interwork_fpcr_from_mxcsr w13
mov x13, x16
add x16, x28, #{call}
ldp x30, x17, [x16, #{call_resume_pc}]
add sp, x27, x17
ldp x14, x15, [x16, #{call_resume_tls}]
stp x14, x15, [x28, #{tls}]
ldp x14, x15, [x16, #{call_resume_tls}+16]
stp x14, x15, [x28, #{tls}+16]
ldp x14, x15, [x16, #{call_resume_fpcr}]
cmp x13, x14
b.eq 5f
msr fpcr, x14
5:
mrs x17, fpsr
cmp x17, x15
b.eq 6f
msr fpsr, x15
6:
ldp x19, x20, [x16, #{call_callee_gpr}+0]
ldp x21, x22, [x16, #{call_callee_gpr}+16]
ldp x23, x24, [x16, #{call_callee_gpr}+32]
ldp x25, x26, [x16, #{call_callee_gpr}+48]
ldp x14, x15, [x16, #{call_callee_gpr}+64]
stp x14, x15, [x28, #216]
ldp x29, x14, [x16, #{call_callee_gpr}+80]
str x14, [x28, #144]
ldp d8, d9, [x16, #{call_callee_d}+0]
ldp d10, d11, [x16, #{call_callee_d}+16]
ldp d12, d13, [x16, #{call_callee_d}+32]
ldp d14, d15, [x16, #{call_callee_d}+48]
ldr x17, [x16, #{call_resume_flags}]
str x17, [x28, #{flags}]
msr nzcv, x17
str xzr, [x28, #{call}]
str xzr, [x28, #{isa}]
shim_interwork_cached x30, x14, x15, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_interwork_leave_abort
.global shim_interwork_leave_window
.hidden shim_interwork_leave_window
shim_interwork_leave_window:
ldr x17, [x28, #{pending}]
cbz x17, 7f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_interwork_leave_abort
7:
br x16
.global shim_interwork_leave_window_end
.hidden shim_interwork_leave_window_end
shim_interwork_leave_window_end:
.global shim_interwork_leave_abort
.hidden shim_interwork_leave_abort
shim_interwork_leave_abort:
str x30, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.global shim_interwork_leave_slow
.hidden shim_interwork_leave_slow
shim_interwork_leave_slow:
str x23, [x28, #{pc}]
str x24, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
