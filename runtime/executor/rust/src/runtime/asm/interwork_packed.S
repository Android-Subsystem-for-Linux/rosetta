// ============================================================================
// 6. EXECUTION_ENTER_PACKED 纯汇编直通入场 & native_code_bitmap 快查快退
// ============================================================================
.p2align 4
shim_interwork_enter_packed:
// x0..x15 = x64 RAX..R15，q0..q15 = XMM0..15，x20 = target_pc，x21 = rflags，x22 = view_addr。
// 提交前绝不改写 x0..x15、q0..q15、x20..x22、x30、sp 或 Frame；x19 暂存原始 A64 NZCV。
mrs x19, nzcv
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_enter_packed_slow
// 外层存在未停放 bridge 调用时转 _slow 交 Gate::park 处理。
ldr x16, [x28, #{call}]
cbnz x16, shim_interwork_enter_packed_slow
ldr w16, [x28, #{allowed_isa}]
tbz w16, #{isa_x64_bit}, shim_interwork_enter_packed_slow
ldr x23, [x28, #{window_size}]
shim_interwork_bounds x22, {view_size}, x23, shim_interwork_enter_packed_slow
.global shim_interwork_enter_packed_guarded
.hidden shim_interwork_enter_packed_guarded
shim_interwork_enter_packed_guarded:
add x16, x27, x22
ldr x17, [x16, #0]
ldp x24, x25, [x16, #8]
ldp x26, x29, [x16, #24]
// 拒绝未知 view.flags 位、MODE_X86 以及 VOLATILE_YMM 与 ZERO_YMM 互斥组合。
mov x16, #{packed_view_flags_mask}
bic x16, x26, x16
cbnz x16, shim_interwork_enter_packed_slow
tbz x26, #{view_volatile_ymm_bit}, .Lpacked_flags_ok
tbnz x26, #{view_zero_ymm_bit}, shim_interwork_enter_packed_slow
.Lpacked_flags_ok:
shim_interwork_bounds x17, {registers_size}, x23, shim_interwork_enter_packed_slow
// 协作打断门铃（Acquire）：非零时写回实时寄存器至已校验 view.registers（x17）再返 Retry。
cbz x29, .Lpacked_doorbell_ok
tst x29, #3
b.ne shim_interwork_enter_packed_slow
shim_interwork_bounds x29, 4, x23, shim_interwork_enter_packed_slow
add x16, x27, x29
ldar w16, [x16]
cbnz w16, .Lpacked_doorbell_retry
.Lpacked_doorbell_ok:
shim_interwork_bounds x24, {segments_size}, x23, shim_interwork_enter_packed_slow
shim_interwork_bounds x25, {floating_size}, x23, shim_interwork_enter_packed_slow
// 边界校验全部完成后不再需要 x23（window_size），改存已校验 view.registers，绝不重读客体内存。
mov x23, x17
add x16, x27, x24
ldrb w17, [x16]
ldrb w17, [x16, #{segments_size}-1]
// 仅在 floating_point 跨越 4 KiB 页界时探测尾字节，否则单次首字节探测已覆盖整段且免拉尾缓存行。
add x16, x27, x25
ldrb w17, [x16]
and w17, w25, #0xfff
cmp w17, #{floating_page_limit}
b.ls .Lpacked_probe_fp_done
ldrb w17, [x16, #{floating_size}-1]
.Lpacked_probe_fp_done:
// VOLATILE_YMM 时入场零读取 view.registers[400..656)，跳过高半部探测。
tbnz x26, #{view_volatile_ymm_bit}, shim_interwork_enter_packed_guarded_end
add x16, x27, x23
ldrb w17, [x16, #400]
ldrb w17, [x16, #{registers_size}-1]
b shim_interwork_enter_packed_guarded_end
.Lpacked_doorbell_retry:
// 全局不变量：非 NativeTarget 返回前将实时寄存器落盘至已校验 view.registers（写故障转 _slow）。
add x16, x27, x17
stp x0, x1, [x16, #0]
stp x2, x3, [x16, #16]
stp x4, x5, [x16, #32]
stp x6, x7, [x16, #48]
stp x8, x9, [x16, #64]
stp x10, x11, [x16, #80]
stp x12, x13, [x16, #96]
stp x14, x15, [x16, #112]
stp x21, x20, [x16, #128]
stp q0, q1, [x16, #144]
stp q2, q3, [x16, #176]
stp q4, q5, [x16, #208]
stp q6, q7, [x16, #240]
stp q8, q9, [x16, #272]
stp q10, q11, [x16, #304]
stp q12, q13, [x16, #336]
stp q14, q15, [x16, #368]
tbz x26, #{view_volatile_ymm_bit}, .Lpacked_doorbell_return
movi v16.16b, #0
stp q16, q16, [x16, #400]
stp q16, q16, [x16, #432]
stp q16, q16, [x16, #464]
stp q16, q16, [x16, #496]
stp q16, q16, [x16, #528]
stp q16, q16, [x16, #560]
stp q16, q16, [x16, #592]
stp q16, q16, [x16, #624]
b .Lpacked_doorbell_return
.global shim_interwork_enter_packed_guarded_end
.hidden shim_interwork_enter_packed_guarded_end
shim_interwork_enter_packed_guarded_end:
// 提交点：保存 A64 调用方最小返回现场（sp/lr/flags/tls/fpcr/fpsr/x18/x27/x28）至 Frame.execution。
add x16, x28, #{call}
stp x23, x24, [x16, #0]
stp x25, x26, [x16, #16]
str x29, [x16, #32]
// 保留已校验 view.registers 到 x17，供下方 YMM 高半部载入（不重读客体内存）。
mov x17, x23
sub x23, sp, x27
stp x30, x23, [x16, #{call_resume_pc}]
ldr x23, [x28, #{flags}]
bic x23, x23, #0xf0000000
orr x23, x23, x19
str x23, [x16, #{call_resume_flags}]
ldp x23, x29, [x28, #{tls}]
stp x23, x29, [x16, #{call_resume_tls}]
ldp x23, x29, [x28, #{tls}+16]
stp x23, x29, [x16, #{call_resume_tls}+16]
mrs x19, fpcr
mrs x23, fpsr
stp x19, x23, [x16, #{call_resume_fpcr}]
cbz x23, 3f
msr fpsr, xzr
3:
ldp x23, x29, [x28, #216]
stp x23, x29, [x16, #{call_callee_gpr}+64]
ldr x23, [x28, #144]
str x23, [x16, #{call_callee_gpr}+88]
ldr x23, [x28, #{execution_binding}]
ldr x29, [x28, #{execution_binding}+8]
stp x23, x29, [x16, #{call_return_address}]
stp xzr, x22, [x16, #{call_stack_record}]

// 载入 x64 segments、floating_point 与可选 YMM 高半部；x0..x15 与 q0..q15 原地不动！
ldr x16, [x28, #{host_sp}]
mov sp, x16
add x16, x27, x24
ldp x22, x23, [x16]
stp x22, x23, [x28, #{tls}+16]
ldp x22, x23, [x16, #16]
mov w23, w23
add x29, x28, #{seg_selectors}
stp x22, x23, [x29]
str x21, [x28, #{flags}]
add x16, x27, x25
ldp x22, x23, [x16]
str x22, [x28, #{x87_status}]
mov w29, w23
str x29, [x28, #{x87_selectors}]
lsr x23, x23, #32
str x23, [x28, #{mxcsr}]
ldp x24, x29, [x16, #16]
add x30, x28, #{x87_ip}
stp x24, x29, [x30]
ldr x24, [x28, #{x64_features}]
ldar w24, [x24]
ldr w30, [x28, #{x64_dirty}]
// x87/MMX 128 B：FTW == 0xffff（空 x87 栈）免读客体 128 B，按需本地清零 Frame.x87；
// 否则沿用 ZERO_X87 && !FEATURE_X87 粘滞跳过。
ubfx x29, x22, #32, #16
add w29, w29, #1
tbnz w29, #16, .Lpacked_x87_empty
tbz x26, #{view_zero_x87_bit}, .Lpacked_x87_dirty
tbnz w24, #{feature_x87_bit}, .Lpacked_x87_dirty
.Lpacked_x87_empty:
tbnz w24, #{feature_x87_bit}, .Lpacked_x87_empty_feat
tbz w30, #{dirty_x87_bit}, .Lpacked_x87_done
bic w30, w30, #{dirty_x87_mask}
b .Lpacked_x87_zero_local
.Lpacked_x87_empty_feat:
tbz w30, #{dirty_x87_bit}, .Lpacked_x87_mark_dirty
b .Lpacked_x87_zero_local
.Lpacked_x87_mark_dirty:
orr w30, w30, #{dirty_x87_mask}
b .Lpacked_x87_done
.Lpacked_x87_zero_local:
movi v16.16b, #0
add x29, x28, #{x87}
stp q16, q16, [x29, #0]
stp q16, q16, [x29, #32]
stp q16, q16, [x29, #64]
stp q16, q16, [x29, #96]
b .Lpacked_x87_done
.Lpacked_x87_dirty:
orr w30, w30, #{dirty_x87_mask}
ldp q16, q17, [x16, #32]
ldp q18, q19, [x16, #64]
ldp q20, q21, [x16, #96]
ldp q22, q23, [x16, #128]
add x29, x28, #{x87}
stp q16, q17, [x29, #0]
stp q18, q19, [x29, #32]
stp q20, q21, [x29, #64]
stp q22, q23, [x29, #96]
.Lpacked_x87_done:
mov x25, x17
shim_interwork_fpcr_from_mxcsr w23
cmp x16, x19
b.eq 4f
msr fpcr, x16
4:
// YMM 高半部 256 B：VOLATILE_YMM 免读客体 256 B 并按需本地清零；
// 否则沿用 ZERO_YMM && !FEATURE_YMM 粘滞跳过。
tbnz x26, #{view_volatile_ymm_bit}, .Lpacked_ymm_empty
tbz x26, #{view_zero_ymm_bit}, .Lpacked_ymm_dirty
tbnz w24, #{feature_ymm_bit}, .Lpacked_ymm_dirty
.Lpacked_ymm_empty:
tbnz w24, #{feature_ymm_bit}, .Lpacked_ymm_empty_feat
tbz w30, #{dirty_ymm_bit}, .Lpacked_ymm_done
bic w30, w30, #{dirty_ymm_mask}
b .Lpacked_ymm_zero_local
.Lpacked_ymm_empty_feat:
tbz w30, #{dirty_ymm_bit}, .Lpacked_ymm_mark_dirty
b .Lpacked_ymm_zero_local
.Lpacked_ymm_mark_dirty:
orr w30, w30, #{dirty_ymm_mask}
b .Lpacked_ymm_done
.Lpacked_ymm_zero_local:
movi v16.16b, #0
stp q16, q16, [x28, #{q}+256]
stp q16, q16, [x28, #{q}+288]
stp q16, q16, [x28, #{q}+320]
stp q16, q16, [x28, #{q}+352]
stp q16, q16, [x28, #{q}+384]
stp q16, q16, [x28, #{q}+416]
stp q16, q16, [x28, #{q}+448]
stp q16, q16, [x28, #{q}+480]
b .Lpacked_ymm_done
.Lpacked_ymm_dirty:
orr w30, w30, #{dirty_ymm_mask}
add x25, x27, x25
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
.Lpacked_ymm_done:
str w30, [x28, #{x64_dirty}]
mov x26, x20
mov x19, #0
mov x20, #0
mov x21, #0
mov x22, #0
mov x16, #1
str x16, [x28, #{isa}]
shim_interwork_cached x26, x29, x24, {lookup}+8, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_interwork_enter_abort
b shim_interwork_enter_window

.Lpacked_doorbell_return:
msr nzcv, x19
mov x19, #0
mov x20, #0
shim_interwork_cached x30, x23, x24, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_interwork_leave_abort
b shim_interwork_leave_window

.global shim_interwork_enter_packed_slow
.hidden shim_interwork_enter_packed_slow
shim_interwork_enter_packed_slow:
msr nzcv, x19
shim_interwork_enter_packed_dit:
mov x16, #{execution_enter_packed}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

// ============================================================================
// 7. native_code_bitmap 热路径查验与零拷贝 NativeTarget 快退
// ============================================================================
.p2align 4
shim_interwork_native_check:
// Frame.pc = 规范目标 PC，Frame.exit = 原出口描述；保持 x0..x15、q0..q15、x19..x22 完好。
ldr x24, [x28, #{native_code_bitmap}]
cbz x24, shim_interwork_native_check_miss
ldr x23, [x28, #{pc}]
ldr x25, [x28, #{native_code_va_limit}]
cbz x25, shim_interwork_native_check_miss
cmp x23, x25
b.hs shim_interwork_native_check_miss
ldr x25, [x28, #{window_size}]
adds x16, x24, x23, lsr #15
b.cs shim_interwork_native_check_miss
cmp x16, x25
b.hs shim_interwork_native_check_miss
// 16 KiB 子页模式：若 Frame.page_table != 0，经平坦 4 KiB PTE 翻译位图字节地址；
// 未映射或已淘汰槽退回 miss，由 Rust `State::entry` 经 `is_native_code` 精确裁决。
ldr x26, [x28, #{page_table}]
cbz x26, shim_native_check_guarded
lsr x17, x16, #12
ldr x17, [x26, x17, lsl #3]
cbz x17, shim_native_check_guarded
tbz x17, #0, shim_interwork_native_check_miss
bic x17, x17, #0xfff
add x16, x16, x17
.global shim_native_check_guarded
.hidden shim_native_check_guarded
shim_native_check_guarded:
ldrb w17, [x27, x16]
.global shim_native_check_guarded_end
.hidden shim_native_check_guarded_end
shim_native_check_guarded_end:
ubfx w16, w23, #12, #3
lsr w17, w17, w16
tbz w17, #0, shim_interwork_native_check_miss
.Lnative_check_hit:
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_leave_native_slow
ldr x16, [x28, #{call}]
cbz x16, shim_interwork_leave_native_slow
ldr x16, [x28, #{call_packed}]
cbz x16, .Lleave_native_unpacked

// packed 快退：物化延迟标志至 x25，零 GPR/XMM 拷贝直返 A64。
shim_interwork_materialize_flags x25, shim_interwork_leave_native_slow
.global shim_interwork_leave_native_guarded
.hidden shim_interwork_leave_native_guarded
shim_interwork_leave_native_guarded:
// 1. 始终同步 32 B 浮点头（x87_status/x87_selectors/mxcsr/x87_ip/x87_dp，与 mxcsr 同缓存行），
//    确保 FCW/FSW/FTW/MXCSR 变更不会因 FTW==0xffff 或 ZERO_X87 跳过而滞留旧值。
ldr x26, [x28, #{call}+{view_floating}]
add x26, x27, x26
ldr x24, [x28, #{x87_status}]
ldr w16, [x28, #{x87_selectors}]
ldr w17, [x28, #{mxcsr}]
orr x16, x16, x17, lsl #32
stp x24, x16, [x26, #0]
add x29, x28, #{x87_ip}
ldp x16, x17, [x29]
stp x16, x17, [x26, #16]
ldr x16, [x28, #{view_flags}]
ldr x17, [x28, #{x64_features}]
ldar w17, [x17]
ldr w30, [x28, #{x64_dirty}]
// 2. YMM 高 128 位：VOLATILE_YMM 免写回 256 B（若 FEATURE_YMM!=0 仍置 dirty_ymm 供下次入场清零）；
//    ZERO_YMM && !FEATURE_YMM 免写回；其余写回 256 B 并置 dirty_ymm。
tbnz x16, #{view_volatile_ymm_bit}, .Lnative_ymm_volatile
tbz x16, #{view_zero_ymm_bit}, .Lnative_ymm_write
tbz w17, #{feature_ymm_bit}, .Lnative_ymm_done
.Lnative_ymm_write:
ldr x29, [x28, #{call}]
add x29, x27, x29
ldp q16, q17, [x28, #{q}+256]
ldp q18, q19, [x28, #{q}+288]
ldp q20, q21, [x28, #{q}+320]
ldp q22, q23, [x28, #{q}+352]
ldp q24, q25, [x28, #{q}+384]
ldp q26, q27, [x28, #{q}+416]
ldp q28, q29, [x28, #{q}+448]
ldp q30, q31, [x28, #{q}+480]
stp q16, q17, [x29, #400]
stp q18, q19, [x29, #432]
stp q20, q21, [x29, #464]
stp q22, q23, [x29, #496]
stp q24, q25, [x29, #528]
stp q26, q27, [x29, #560]
stp q28, q29, [x29, #592]
stp q30, q31, [x29, #624]
orr w30, w30, #{dirty_ymm_mask}
b .Lnative_ymm_done
.Lnative_ymm_volatile:
tbz w17, #{feature_ymm_bit}, .Lnative_ymm_done
orr w30, w30, #{dirty_ymm_mask}
.Lnative_ymm_done:
// 3. x87/MMX 128 B values：FTW == 0xffff（空 x87 栈）免写回 128 B（若 FEATURE_X87!=0 仍置 dirty_x87）；
//    ZERO_X87 && !FEATURE_X87 免写回；其余写回 128 B 并置 dirty_x87。
ubfx x29, x24, #32, #16
add w29, w29, #1
tbnz w29, #16, .Lnative_x87_empty
tbz x16, #{view_zero_x87_bit}, .Lnative_x87_write
tbz w17, #{feature_x87_bit}, .Lnative_x87_done
.Lnative_x87_write:
add x29, x28, #{x87}
ldp q16, q17, [x29, #0]
ldp q18, q19, [x29, #32]
ldp q20, q21, [x29, #64]
ldp q22, q23, [x29, #96]
stp q16, q17, [x26, #32]
stp q18, q19, [x26, #64]
stp q20, q21, [x26, #96]
stp q22, q23, [x26, #128]
orr w30, w30, #{dirty_x87_mask}
b .Lnative_x87_done
.Lnative_x87_empty:
tbz w17, #{feature_x87_bit}, .Lnative_x87_done
orr w30, w30, #{dirty_x87_mask}
.Lnative_x87_done:
.global shim_interwork_leave_native_guarded_end
.hidden shim_interwork_leave_native_guarded_end
shim_interwork_leave_native_guarded_end:
str w30, [x28, #{x64_dirty}]
mov x19, #{exit_native_target}
mov x20, x23
mov x21, x25
ldr x22, [x28, #{call_packed}]

// 供 packed NativeTarget 快退与 .Linterwork_leave_common 的 packed 冷退共用。
// 入口：x19=exit, x20=detail, x21=rflags, x22=view_addr；保持 x0..x15 与 q0..q15 不动。
.Lleave_packed_restore:
ldr w24, [x28, #{mxcsr}]
shim_interwork_fpcr_from_mxcsr w24
mov x23, x16
add x16, x28, #{call}
ldp x30, x17, [x16, #{call_resume_pc}]
add sp, x27, x17
ldp x24, x25, [x16, #{call_resume_tls}]
stp x24, x25, [x28, #{tls}]
ldp x24, x25, [x16, #{call_resume_tls}+16]
stp x24, x25, [x28, #{tls}+16]
ldp x24, x25, [x16, #{call_resume_fpcr}]
cmp x23, x24
b.eq 5f
msr fpcr, x24
5:
mrs x17, fpsr
cmp x17, x25
b.eq 6f
msr fpsr, x25
6:
ldp x24, x25, [x16, #{call_callee_gpr}+64]
stp x24, x25, [x28, #216]
ldr x24, [x16, #{call_callee_gpr}+88]
str x24, [x28, #144]
ldr x17, [x16, #{call_resume_flags}]
str x17, [x28, #{flags}]
msr nzcv, x17
str xzr, [x28, #{call}]
str xzr, [x28, #{call_packed}]
str xzr, [x28, #{isa}]
shim_interwork_cached x30, x24, x25, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_interwork_leave_abort
b shim_interwork_leave_window

.Lleave_native_unpacked:
mov x24, #{execution_native_target}
mov x30, #{exit_native_target}
b .Linterwork_leave_common

.global shim_interwork_leave_native_slow
.hidden shim_interwork_leave_native_slow
shim_interwork_leave_native_slow:
str x23, [x28, #{pc}]
mov x16, #{execution_native_target}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

.global shim_interwork_native_check_miss
.hidden shim_interwork_native_check_miss
shim_interwork_native_check_miss:
ldr x16, [x28, #{entry}]
br x16

// ============================================================================
// 8. 14 字节快进跳板热路径位图查验（命中直达 NativeTarget，未中返回原序言指令）
// ============================================================================
.p2align 4
shim_interwork_native_trampoline:
// x23 = 规范目标 PC，x24 = 产物内未命中续点（执行原 4 条序言指令），x25 = 14B 跳板入口 PC。
// 保持 x0..x15、q0..q15、x19..x22、x27、x28、sp 完好。
ldr x16, [x28, #{native_code_bitmap}]
cbz x16, shim_native_trampoline_window
ldr x17, [x28, #{native_code_va_limit}]
cbz x17, shim_native_trampoline_window
cmp x23, x17
b.hs shim_native_trampoline_window
ldr x17, [x28, #{window_size}]
adds x16, x16, x23, lsr #15
b.cs shim_native_trampoline_window
cmp x16, x17
b.hs shim_native_trampoline_window
// 16 KiB 子页模式：经平坦 4 KiB PTE 翻译位图字节地址；非驻留 M2 槽绝不误判为非原生而执行
// 序言覆盖调用方栈，须经 shim_native_trampoline_slow 交 Rust `is_native_code` 精确裁决。
ldr x26, [x28, #{page_table}]
cbz x26, shim_native_trampoline_guarded
lsr x17, x16, #12
ldr x17, [x26, x17, lsl #3]
cbz x17, .Lnative_trampoline_uniform
tbz x17, #0, shim_native_trampoline_slow
bic x17, x17, #0xfff
add x16, x16, x17
b shim_native_trampoline_guarded
.Lnative_trampoline_uniform:
mov x26, #0
.global shim_native_trampoline_guarded
.hidden shim_native_trampoline_guarded
shim_native_trampoline_guarded:
ldrb w17, [x27, x16]
.global shim_native_trampoline_guarded_end
.hidden shim_native_trampoline_guarded_end
shim_native_trampoline_guarded_end:
ubfx w16, w23, #12, #3
lsr w17, w17, w16
tbnz w17, #0, .Lnative_check_hit
.global shim_native_trampoline_window
.hidden shim_native_trampoline_window
shim_native_trampoline_window:
ldr x17, [x28, #{pending}]
cbz x17, 1f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_native_trampoline_abort
1:
br x24
.global shim_native_trampoline_window_end
.hidden shim_native_trampoline_window_end
shim_native_trampoline_window_end:
.global shim_native_trampoline_abort
.hidden shim_native_trampoline_abort
shim_native_trampoline_abort:
str x25, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

.global shim_native_trampoline_fault
.hidden shim_native_trampoline_fault
shim_native_trampoline_fault:
// 4 KiB 宿主或 16 KiB Uniform 未映射稀疏位图页（x26 == 0）直接回退原序言；
// 16 KiB M2 别名槽（x26 != 0）可能命中并发淘汰竞态，退回 Rust 精确核对。
cbz x26, shim_native_trampoline_window
.global shim_native_trampoline_slow
.hidden shim_native_trampoline_slow
shim_native_trampoline_slow:
str x25, [x28, #{pc}]
mov x16, #{execution_native_trampoline}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
