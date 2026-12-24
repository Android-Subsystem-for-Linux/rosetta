// ============================================================================
// 4. 反向回调 EXECUTION_CALL / EXECUTION_CALLBACK_RETURN 纯汇编热路径
// ============================================================================
.p2align 4
shim_interwork_callback_call:
// x0 = target_pc，x1 = view_addr（提交前绝不改写）；x15 保存原始 A64 NZCV，故障回退时还原。
mrs x15, nzcv
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_callback_call_slow
lsr x16, x0, #47
cbnz x16, shim_interwork_callback_call_slow
ldr x14, [x28, #{window_size}]
shim_interwork_bounds x1, {view_size}, x14, shim_interwork_callback_call_slow
.global shim_interwork_callback_call_guarded
.hidden shim_interwork_callback_call_guarded
shim_interwork_callback_call_guarded:
add x16, x27, x1
ldp x2, x3, [x16, #0]
ldp x4, x5, [x16, #16]
ldr x13, [x16, #32]
// 反向回调仅支持 Isa::X64：拒绝未知 view.flags 位、MODE_X86 与未授权 X64。
bic x16, x5, #{callback_view_flags_mask}
cbnz x16, shim_interwork_callback_call_slow
ldr w16, [x28, #{allowed_isa}]
tbz w16, #{isa_x64_bit}, shim_interwork_callback_call_slow
// 协作打断门铃（Acquire）：非零时零副作用返回 Retry（尚未压入哨兵返回地址）。
cbz x13, .Lcb_doorbell_ok
tst x13, #3
b.ne shim_interwork_callback_call_slow
shim_interwork_bounds x13, 4, x14, shim_interwork_callback_call_slow
add x16, x27, x13
ldar w17, [x16]
cbnz w17, .Lenter_doorbell_retry
.Lcb_doorbell_ok:
shim_interwork_bounds x2, {registers_size}, x14, shim_interwork_callback_call_slow
shim_interwork_bounds x3, {segments_size}, x14, shim_interwork_callback_call_slow
shim_interwork_bounds x4, {floating_size}, x14, shim_interwork_callback_call_slow
// 读探测三段状态首尾字节，并核对 x87 FTW == 0xffff（非空栈走冷路径）。
add x16, x27, x2
ldrb w17, [x16]
ldrb w17, [x16, #{registers_size}-1]
ldr x6, [x16, #32]
add x16, x27, x3
ldrb w17, [x16]
ldrb w17, [x16, #{segments_size}-1]
add x16, x27, x4
ldr x17, [x16]
ldrb w7, [x16, #{floating_size}-1]
ubfx x17, x17, #32, #16
mov w16, #0xffff
cmp w17, w16
b.ne shim_interwork_callback_call_slow
// 计算新 x64 栈顶 new_rsp = gpr[4] - 8，校验栈边界。
sub x6, x6, #8
shim_interwork_bounds x6, 8, x14, shim_interwork_callback_call_slow
// 若嵌套在未停放的 shim_bridge 内，写探测外层 stack_record 首尾字节供下方内联 park。
ldr x12, [x28, #{call}]
cbz x12, 1f
ldr x11, [x28, #{stack_record}]
shim_interwork_bounds x11, {record_size}, x14, shim_interwork_callback_call_slow
add x16, x27, x11
ldrb w17, [x16, #{record_call}]
strb w17, [x16, #{record_call}]
ldrb w17, [x16, #{record_size}-1]
strb w17, [x16, #{record_size}-1]
1:
// 最后一条受保护访存：把 EXECUTION_CALLBACK_RETURN 哨兵压入 x64 栈；缺页或监视页写故障
// 无副作用退回 _slow，由 Gate::callback_call 处理栈增长/解监视后重试。
ldr x7, [x28, #{execution_binding}]
add x7, x7, #{callback_return_delta}
str x7, [x27, x6]
.global shim_interwork_callback_call_guarded_end
.hidden shim_interwork_callback_call_guarded_end
shim_interwork_callback_call_guarded_end:
// 提交点：按需内联 park 外层 bridge（只用 x1/x7..x10/x16，不碰 x0/x2..x6/x13/x15/x19..x30/sp/d8..d15）。
cbz x12, 2f
add x16, x28, #{call}
add x1, x27, x11
add x7, x1, #{record_call}
shim_interwork_copy_call x16, x7, x8, x9
add x7, x1, #{record_floating}
ldr x8, [x28, #{x87_status}]
ldr w9, [x28, #{x87_selectors}]
ldr w10, [x28, #{mxcsr}]
orr x9, x9, x10, lsl #32
stp x8, x9, [x7, #0]
add x16, x28, #{x87_ip}
ldp x8, x9, [x16]
stp x8, x9, [x7, #16]
add x16, x28, #{x87}
add x7, x7, #32
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112
ldp x8, x9, [x16, #\offset]
stp x8, x9, [x7, #\offset]
.endr
2:
// 保存 A64 调用方 callee-saved 至 Frame.execution；guest x18/x27/x28 经 Frame.gpr 内存拷贝。
add x16, x28, #{call}
stp x2, x3, [x16, #0]
stp x4, x5, [x16, #16]
str x13, [x16, #32]
sub x7, sp, x27
stp x30, x7, [x16, #{call_resume_pc}]
ldr x7, [x28, #{flags}]
bic x7, x7, #0xf0000000
orr x7, x7, x15
str x7, [x16, #{call_resume_flags}]
ldp x7, x8, [x28, #{tls}]
stp x7, x8, [x16, #{call_resume_tls}]
ldp x7, x8, [x28, #{tls}+16]
stp x7, x8, [x16, #{call_resume_tls}+16]
mrs x14, fpcr
mrs x7, fpsr
stp x14, x7, [x16, #{call_resume_fpcr}]
cbz x7, 3f
msr fpsr, xzr
3:
stp x19, x20, [x16, #{call_callee_gpr}+0]
stp x21, x22, [x16, #{call_callee_gpr}+16]
stp x23, x24, [x16, #{call_callee_gpr}+32]
stp x25, x26, [x16, #{call_callee_gpr}+48]
ldp x7, x8, [x28, #216]
stp x7, x8, [x16, #{call_callee_gpr}+64]
ldr x7, [x28, #144]
stp x29, x7, [x16, #{call_callee_gpr}+80]
stp d8, d9, [x16, #{call_callee_d}+0]
stp d10, d11, [x16, #{call_callee_d}+16]
stp d12, d13, [x16, #{call_callee_d}+32]
stp d14, d15, [x16, #{call_callee_d}+48]
ldr x7, [x28, #{execution_binding}]
ldr x8, [x28, #{execution_binding}+8]
stp x7, x8, [x16, #{call_return_address}]
stp xzr, xzr, [x16, #{call_stack_record}]

// 载入 x64 完整架构现场：x26 = target_pc，x24 = new_x64_rsp。
mov x26, x0
mov x24, x6
ldr x16, [x28, #{host_sp}]
mov sp, x16
add x16, x27, x3
ldp x7, x8, [x16]
stp x7, x8, [x28, #{tls}+16]
ldp x7, x8, [x16, #16]
mov w8, w8
add x17, x28, #{seg_selectors}
stp x7, x8, [x17]
add x16, x27, x4
ldp x7, x8, [x16]
str x7, [x28, #{x87_status}]
mov w9, w8
str x9, [x28, #{x87_selectors}]
lsr x8, x8, #32
str x8, [x28, #{mxcsr}]
ldp x7, x9, [x16, #16]
add x17, x28, #{x87_ip}
stp x7, x9, [x17]
ldr x10, [x28, #{x64_features}]
ldar w10, [x10]
ldr w11, [x28, #{x64_dirty}]
// x87/MMX 128 B：ZERO_X87=1 且未编译 x87/MMX 且本 Frame 已知干净时直接跳过。
tbz x5, #{view_zero_x87_bit}, .Lcb_x87_dirty
tbnz w10, #{feature_x87_bit}, .Lcb_x87_dirty
tbz w11, #{dirty_x87_bit}, .Lcb_x87_done
bic w11, w11, #{dirty_x87_mask}
b .Lcb_x87_copy
.Lcb_x87_dirty:
orr w11, w11, #{dirty_x87_mask}
.Lcb_x87_copy:
ldp q16, q17, [x16, #32]
ldp q18, q19, [x16, #64]
ldp q20, q21, [x16, #96]
ldp q22, q23, [x16, #128]
add x17, x28, #{x87}
stp q16, q17, [x17, #0]
stp q18, q19, [x17, #32]
stp q20, q21, [x17, #64]
stp q22, q23, [x17, #96]
.Lcb_x87_done:
shim_interwork_fpcr_from_mxcsr w8
cmp x16, x14
b.eq 4f
msr fpcr, x16
4:
add x25, x27, x2
ldr x7, [x25, #128]
str x7, [x28, #{flags}]
// YMM 高半部 256 B：ZERO_YMM=1 且未编译 256 位 VEX/XSAVE 且本 Frame 已知干净时直接跳过。
tbz x5, #{view_zero_ymm_bit}, .Lcb_ymm_dirty
tbnz w10, #{feature_ymm_bit}, .Lcb_ymm_dirty
tbz w11, #{dirty_ymm_bit}, .Lcb_ymm_done
bic w11, w11, #{dirty_ymm_mask}
b .Lcb_ymm_copy
.Lcb_ymm_dirty:
orr w11, w11, #{dirty_ymm_mask}
.Lcb_ymm_copy:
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
.Lcb_ymm_done:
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
mov x4, x24
mov x19, #0
mov x20, #0
mov x21, #0
mov x22, #0
mov x16, #1
str x16, [x28, #{isa}]
shim_interwork_cached x26, x29, x24, {lookup}+8, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_interwork_callback_call_abort
.global shim_interwork_callback_call_window
.hidden shim_interwork_callback_call_window
shim_interwork_callback_call_window:
ldr x17, [x28, #{pending}]
cbz x17, 5f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_interwork_callback_call_abort
5:
br x16
.global shim_interwork_callback_call_window_end
.hidden shim_interwork_callback_call_window_end
shim_interwork_callback_call_window_end:
.global shim_interwork_callback_call_abort
.hidden shim_interwork_callback_call_abort
shim_interwork_callback_call_abort:
str x26, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.global shim_interwork_callback_call_slow
.hidden shim_interwork_callback_call_slow
shim_interwork_callback_call_slow:
msr nzcv, x15
shim_interwork_callback_call_dit:
mov x16, #{execution_call}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

// ============================================================================
// 5. EXECUTION_CALLBACK_RETURN 纯汇编快返（x64 哨兵 RET -> A64 调用方）
// ============================================================================
.p2align 4
shim_interwork_callback_return:
// 提交前只使用 x16/x17/x25/x26，保持 x0..x15、q0..q15、x19..x22 与 Frame 完整。
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_callback_return_slow
ldr x26, [x28, #{call}]
cbz x26, shim_interwork_callback_return_slow
ldr x16, [x28, #{call_packed}]
cbnz x16, shim_interwork_callback_return_slow
ldr x16, [x28, #{x87_status}]
ubfx x17, x16, #32, #16
mov w25, #0xffff
cmp w17, w25
b.ne shim_interwork_callback_return_slow
.global shim_interwork_callback_return_guarded
.hidden shim_interwork_callback_return_guarded
shim_interwork_callback_return_guarded:
// 写回 SysV AMD64 返回值（RAX/RDX/XMM0/XMM1）、被调用方保存的 R12..R15（防止中途慢退
// 在 view 中留下临时值）以及 x87 控制/状态字与 MXCSR。
add x26, x27, x26
str x0, [x26, #0]
str x2, [x26, #16]
stp x12, x13, [x26, #96]
stp x14, x15, [x26, #112]
stp q0, q1, [x26, #144]
ldr x26, [x28, #{call}+{view_floating}]
add x26, x27, x26
ldr w17, [x28, #{x87_selectors}]
ldr w25, [x28, #{mxcsr}]
orr x17, x17, x25, lsl #32
stp x16, x17, [x26, #0]
.global shim_interwork_callback_return_guarded_end
.hidden shim_interwork_callback_return_guarded_end
shim_interwork_callback_return_guarded_end:
// 提交 A64：x0 = ExecutionExit::Returned (8)，x1 = RAX；恢复完整 A64 调用方现场。
mov x1, x0
mov x0, #{exit_returned}
// 任意 x64 指令边界均有 FPCR == fpcr_from_mxcsr(Frame.mxcsr)，复用上方 w25 代替串行 MRS FPCR。
shim_interwork_fpcr_from_mxcsr w25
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
b.eq 6f
msr fpcr, x14
6:
mrs x17, fpsr
cmp x17, x15
b.eq 7f
msr fpsr, x15
7:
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
shim_interwork_cached x30, x14, x15, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_interwork_callback_return_abort
.global shim_interwork_callback_return_window
.hidden shim_interwork_callback_return_window
shim_interwork_callback_return_window:
ldr x17, [x28, #{pending}]
cbz x17, 8f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_interwork_callback_return_abort
8:
br x16
.global shim_interwork_callback_return_window_end
.hidden shim_interwork_callback_return_window_end
shim_interwork_callback_return_window_end:
.global shim_interwork_callback_return_abort
.hidden shim_interwork_callback_return_abort
shim_interwork_callback_return_abort:
str x30, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.global shim_interwork_callback_return_slow
.hidden shim_interwork_callback_return_slow
shim_interwork_callback_return_slow:
mov x16, #{execution_callback_return}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
