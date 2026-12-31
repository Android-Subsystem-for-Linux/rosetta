// 统一双 ISA 原生互调层：完全取代旧 bridge.S 与 shim_gate_leave/Gate::native。
//
// `shim_interwork` 首部是 11 槽 4 字节分支跳板表（与 `shim_interwork_dit` 一一对应），
// 覆盖全部跨 ISA 热路径：
//   +0  bridge_call       单字节 INT3 查直接调用缓存（未中直转 leave_breakpoint）
//   +4  bridge_direct     编译期折叠缓存条目的单字节 INT3 直接调用 A64
//   +8  bridge_return     EXECUTION_RETURN 映像返回点恢复 x64 并直弹 RET
//   +12 enter             EXECUTION_ENTER 映像入场（A64 -> x64，含内联 park）
//   +16 leave_breakpoint  复杂/带前缀 INT3 纯汇编切回 A64（含全宽内联标志物化）
//   +20 syscall           x64 SYSCALL 8 指令分流（命中直通表走 shim_leave，否则纯汇编切回 A64）
//   +24 callback_call     EXECUTION_CALL 反向回调入场（A64 -> x64）
//   +28 callback_return   EXECUTION_CALLBACK_RETURN 反向回调返回（x64 -> A64）
//   +32 enter_packed      EXECUTION_ENTER_PACKED 寄存器直通入场（A64 -> x64，零 GPR/XMM 拷贝）
//   +36 native_check      x64 出口未命中查 native_code_bitmap（置位直返 A64）
//   +40 native_trampoline x64 14 字节快进跳板查 native_code_bitmap（置位跳过序言直返 A64）
//
// 关键不变量：
// 1. A64 保留寄存器 x18/x27/x28 的 guest 值永远在 Frame.gpr[18/27/28]（内存到内存拷贝），
//    绝不读写宿主硬件 x18/x27/x28。
// 2. 所有受保护访存段（*_guarded..*_guarded_end）在提交前绝不破坏调用方现场，故障由
//    asm::source_read_fixup 重定向至对应 *_slow 交回 Rust 冷路径处理。
// 3. 提交后跳转前的待处理检查窗口（*_window..*_window_end）由 asm::bridge_abort 登记。

// 按 Frame.tables 中偏移 tables 的根两级查表，目标入口留在 x16、表项地址留在 x17。不改写 NZCV。
.macro shim_interwork_lookup target, tables, shift, bits, miss
ldr x16, [x28, #\tables]
cbz x16, \miss
lsr x17, \target, #{guest_bits}
cbnz x17, \miss
ubfx x17, \target, #{root_shift}, #{root_bits}
ldr x16, [x16, x17, lsl #3]
cbz x16, \miss
ubfx x17, \target, #\shift, #\bits
add x17, x16, x17, lsl #3
ldr x16, [x17]
cbz x16, \miss
.endm

// LookupCache 未命中：查两级表、写回本线程槽、DMB 后重读校验，结果留在 x16。
.macro shim_interwork_fill_cache target, slot, tmp, tables, shift, bits, miss
shim_interwork_lookup \target, \tables, \shift, \bits, \miss
str x16, [\slot, #8]
mvn \tmp, \target
str \tmp, [\slot]
dmb ish
ldr \tmp, [x17]
eor \tmp, \tmp, x16
cbz \tmp, 99f
eor \tmp, \target, #(1 << \shift)
mvn \tmp, \tmp
str \tmp, [\slot]
b \miss
99:
.endm

// 先查本线程出口查找缓存（LookupCache），不中查两级表并写回（DMB 后重读校验）。
// 不改写 NZCV；目标入口留在 x16，仅使用 x16/x17 与参数指定的 slot/tmp。
.macro shim_interwork_cached target, slot, tmp, lookup, tables, shift, bits, miss
.if \shift == 0
ldr \slot, [x28, #\lookup]
bfi \slot, \target, #4, #{lookup_bits}
.else
ubfx x16, \target, #\shift, #{lookup_bits}
ldr x17, [x28, #\lookup]
add \slot, x17, x16, lsl #4
.endif
ldp x16, x17, [\slot]
eon x16, x16, \target
cbnz x16, 1f
mov x16, x17
b 2f
1:
shim_interwork_fill_cache \target, \slot, \tmp, \tables, \shift, \bits, \miss
2:
.endm

// 检查非零指针 ptr..ptr+size 位于 guest 窗口 limit 内；不满足则跳 slow。破坏 x16 与 NZCV。
.macro shim_interwork_bounds ptr, size, limit, slow
cbz \ptr, \slow
adds x16, \ptr, #\size
b.cs \slow
cmp x16, \limit
b.hi \slow
.endm

// 将 MXCSR（32 位寄存器 mxcsr）换算为 A64 FPCR（输出至 x16，破坏 x17）。
.macro shim_interwork_fpcr_from_mxcsr mxcsr
ubfx w16, \mxcsr, #13, #2
mov w17, #0x3120
lsl w16, w16, #2
lsr w16, w17, w16
and w16, w16, #3
lsl x16, x16, #22
ubfx w17, \mxcsr, #15, #1
orr x16, x16, x17, lsl #24
.endm

// 搬运完整 ExecutionCall（304 B = 19 对 16 字节读写）。
.macro shim_interwork_copy_call src, dst, t0, t1
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 272, 288
ldp \t0, \t1, [\src, #\offset]
stp \t0, \t1, [\dst, #\offset]
.endr
.endm

// 内联物化 8/16/32/64 位 ADD/SUB/AND/OR/XOR 与 INC/DEC 延迟标志至 dst；
// 仅破坏 x16/x17/x26/x29 与 NZCV，绝不改写 x0..x15、x19..x22、x23、x24、x30、q0..q15 或 Frame.flags。
.macro shim_interwork_materialize_flags dst, slow
ldr \dst, [x28, #{flags}]
cbz x22, 85f
lsr x16, x22, #7
cbnz x16, \slow
and w16, w22, #7
cbz w16, \slow
cmp w16, #5
b.hi \slow
tst w22, #0x20
b.eq 81f
cmp w16, #2
b.hi \slow
b 82f
81:
tbnz w22, #6, \slow
82:
ubfx w17, w22, #3, #2
mov w29, #8
lsl w29, w29, w17
mov w17, #64
sub w29, w17, w29
mov w17, #0x8d5
bic \dst, \dst, x17
eor w17, w21, w21, lsr #4
and w17, w17, #0xf
mov w26, #0x9669
lsr w17, w26, w17
and w17, w17, #1
orr \dst, \dst, x17, lsl #2
cmp w16, #2
b.hi 84f
lsl x17, x19, x29
lsl x26, x20, x29
b.eq 83f
adds x17, x17, x26
cset w26, hs
b 86f
83:
subs x17, x17, x26
cset w26, lo
86:
cset w17, mi
orr \dst, \dst, x17, lsl #7
cset w17, eq
orr \dst, \dst, x17, lsl #6
cset w17, vs
orr \dst, \dst, x17, lsl #11
tst w22, #0x20
ubfx w17, w22, #6, #1
csel w26, w17, w26, ne
orr \dst, \dst, x26
eor w17, w19, w20
eor w17, w17, w21
and w17, w17, #0x10
orr \dst, \dst, x17
b 85f
84:
lsl x17, x21, x29
cmp x17, #0
cset w17, mi
orr \dst, \dst, x17, lsl #7
cset w17, eq
orr \dst, \dst, x17, lsl #6
85:
.endm

.text
.p2align 4
.global shim_interwork
.hidden shim_interwork
shim_interwork:
b shim_interwork_bridge_call
b shim_interwork_bridge_direct
b shim_interwork_bridge_return
b shim_interwork_enter
b shim_interwork_leave_breakpoint
b shim_interwork_syscall
b shim_interwork_callback_call
b shim_interwork_callback_return
b shim_interwork_enter_packed
b shim_interwork_native_check
b shim_interwork_native_trampoline

// DIT 托管的入场（Frame.entry 为 shim_leave_dit）把 Frame.interwork 设为这里，
// 11 个槽位与 shim_interwork 一一对齐，一律走各自慢路径回 Rust，不在原生代码里切换 ISA。
.p2align 4
.global shim_interwork_dit
.hidden shim_interwork_dit
shim_interwork_dit:
b shim_interwork_bridge_call_dit
b shim_interwork_bridge_call_dit
b shim_interwork_bridge_return_slow
b shim_interwork_enter_dit
b shim_interwork_leave_slow
b shim_interwork_leave_slow
b shim_interwork_callback_call_dit
b shim_interwork_callback_return_slow
b shim_interwork_enter_packed_dit
b shim_interwork_native_check_miss
b shim_native_trampoline_slow

// ============================================================================
// 1. 正向简单库 bridge（x64 单字节 INT3 <-> A64 目标函数）
// ============================================================================
.p2align 4
shim_interwork_bridge_call:
// x64 现场在 x0–x15、x19–x22、q0–q15；x23 = INT3 的地址。
ldr x16, [x28, #{cache}]
cbz x16, shim_interwork_bridge_call_miss
add x16, x27, x16
ubfx x26, x23, #2, #{slot_bits}
.global shim_bridge_call_guarded
.hidden shim_bridge_call_guarded
shim_bridge_call_guarded:
add x24, x16, x26, lsl #5
ldar x25, [x24]
cmp x25, x23
b.eq 2f
mov w17, #({probes} - 1)
1:
cbz x25, shim_interwork_bridge_call_miss
cbz w17, shim_interwork_bridge_call_miss
sub w17, w17, #1
add x26, x26, #1
and x26, x26, #{slot_mask}
add x24, x16, x26, lsl #5
ldar x25, [x24]
cmp x25, x23
b.ne 1b
2:
add x16, x24, #8
ldar x17, [x16]
tbnz x17, #0, shim_interwork_bridge_call_miss
ldp x25, x26, [x24, #16]
dmb ishld
ldr x16, [x24]
cmp x16, x23
b.ne shim_interwork_bridge_call_miss
ldr x16, [x24, #8]
cmp x16, x17
b.ne shim_interwork_bridge_call_miss
// 未折叠 INT3 的 x24 是桥接缓存项指针，落入 direct 前清零以走常规 A64 LookupCache。
mov x24, #0

shim_interwork_bridge_direct:
// x23 = INT3 的地址，x24 = 跨 ISA 出口槽预载的 A64 入口（未准入或未折叠为 0），
// x25 = A64 目标，x26 = x64 续点。
// 注意：直接跳入这里也位于 shim_bridge_call_guarded..shim_bridge_call_guarded_end 区间内。
ldr x30, [x28, #{resume_sp}]
sub x30, x30, #{record_size}
and x30, x30, #-16
ldr x16, [x28, #{page_table}]
cbz x16, 10f
ldr x17, [x28, #{window_size}]
adds x29, x30, #{record_size}
b.cs shim_bridge_call_slow
cmp x29, x17
b.hi shim_bridge_call_slow
sub x29, x29, #1
eor x17, x29, x30
lsr x17, x17, #12
cbnz x17, 9f
lsr x17, x30, #12
ldr x17, [x16, x17, lsl #3]
cbz x17, 10f
tbz x17, #1, shim_bridge_call_slow
bic x17, x17, #0xfff
add x30, x30, x17
b 10f
9:
// 16 KiB 跨 4 KiB 边界：首尾两子页均为 Uniform（PTE == 0）时直走主窗口热路径，否则交 Rust 慢路径。
lsr x29, x29, #12
ldr x29, [x16, x29, lsl #3]
cbnz x29, shim_bridge_call_slow
lsr x17, x30, #12
ldr x17, [x16, x17, lsl #3]
cbnz x17, shim_bridge_call_slow
10:
add x30, x27, x30
ldr x16, [x28, #{flags}]
stp x26, x16, [x30, #{record_rip}]
// 任意 x64 指令边界均有 FPCR == fpcr_from_mxcsr(Frame.mxcsr)，用纯整数指令代替串行 MRS FPCR。
ldr w29, [x28, #{mxcsr}]
shim_interwork_fpcr_from_mxcsr w29
mov x29, x16
str x29, [x30, #{record_fpcr}]
ldp x16, x17, [x28, #{tls}+16]
stp x16, x17, [x30, #{record_segments}]
// SysV 被调用方保存的 RBX、RSP、RBP、R12–R15（ExecutionBridgeRecord::CALLEE_SAVED）。
stp x3, x4, [x30, #{record_gpr}+0]
stp x5, x12, [x30, #{record_gpr}+16]
stp x13, x14, [x30, #{record_gpr}+32]
str x15, [x30, #{record_gpr}+48]
// 与 Box64 call_n 相同，公开寄存器写回 RSP/RBP/RIP：目标函数回调 x64 时以它们为栈与续点。
// x29 此时仍保存 FPCR，翻译 registers 仅使用 x16/x17/x30。
ldr x16, [x28, #{call}]
ldr x17, [x28, #{page_table}]
cbz x17, 12f
adds x30, x16, #{registers_pc} + 8
b.cs shim_bridge_call_slow
ldr x17, [x28, #{window_size}]
cmp x30, x17
b.hi shim_bridge_call_slow
sub x30, x30, #1
eor x17, x30, x16
lsr x17, x17, #12
cbnz x17, 11f
ldr x17, [x28, #{page_table}]
lsr x30, x16, #12
ldr x30, [x17, x30, lsl #3]
cbz x30, 12f
tbz x30, #1, shim_bridge_call_slow
bic x30, x30, #0xfff
add x16, x16, x30
b 12f
11:
ldr x17, [x28, #{page_table}]
lsr x30, x30, #12
ldr x30, [x17, x30, lsl #3]
cbnz x30, shim_bridge_call_slow
lsr x30, x16, #12
ldr x30, [x17, x30, lsl #3]
cbnz x30, shim_bridge_call_slow
12:
add x16, x27, x16
stp x4, x5, [x16, #{registers_gpr}+32]
str x26, [x16, #{registers_pc}]
ldr x16, [x28, #{resume_sp}]
sub x16, x16, #{record_size}
and x16, x16, #-16
str x16, [x28, #{stack_record}]
add x30, x27, x16
.global shim_bridge_call_guarded_end
.hidden shim_bridge_call_guarded_end
shim_bridge_call_guarded_end:
// 提交 A64：参数 x0..x5 = RDI、RSI、RDX、RCX、R8、R9。
str xzr, [x28, #{isa}]
ldr x17, [x28, #{resume_fpcr}]
cmp x29, x17
b.eq 4f
msr fpcr, x17
4:
ldr x16, [x28, #{resume_flags}]
str x16, [x28, #{flags}]
mov x3, x1
mov x1, x6
mov x0, x7
mov x4, x8
mov x5, x9
mov sp, x30
ldr x30, [x28, #{return_address}]
ldr x29, [x28, #{resume_sp}]
// 折叠 INT3 已从跨 ISA 出口槽拿到准入的 A64 入口时直落进 window，冷查表放末尾。
cbz x24, shim_bridge_call_lookup
mov x16, x24
.global shim_bridge_call_window
.hidden shim_bridge_call_window
shim_bridge_call_window:
ldr x17, [x28, #{pending}]
cbz x17, 3f
// slot.pending 严格由本线程信号处理函数或同线程初始化写入，普通 LDR 即可观察。
ldr w17, [x17]
cbnz w17, shim_bridge_call_abort
3:
br x16
.global shim_bridge_call_window_end
.hidden shim_bridge_call_window_end
shim_bridge_call_window_end:
.global shim_bridge_call_abort
.hidden shim_bridge_call_abort
shim_bridge_call_abort:
str x25, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

shim_bridge_call_lookup:
shim_interwork_cached x25, x23, x24, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_bridge_call_abort
b shim_bridge_call_window

// 单字节 INT3 缓存未命中：RIP 越过 0xCC，直接转纯汇编 leave_breakpoint，不经 Rust。
shim_interwork_bridge_call_miss:
add x23, x23, #1
mov x24, #{breakpoint_1}
b shim_interwork_leave_breakpoint

// guarded 故障、16 KiB M2 跨页或 DIT 回退：有执行视图与桥接缓存时交 Rust Gate::bridge_call，
// 否则保留原始单字节 INT3 断点语义。
.global shim_bridge_call_slow
.hidden shim_bridge_call_slow
shim_bridge_call_slow:
shim_interwork_bridge_call_dit:
ldr x16, [x28, #{call}]
cbz x16, 77f
ldr x16, [x28, #{cache}]
cbz x16, 77f
str x23, [x28, #{pc}]
mov x16, #{execution_bridge_call}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
77:
add x16, x23, #1
str x16, [x28, #{pc}]
mov x16, #{breakpoint_1}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

.p2align 4
.global shim_interwork_bridge_return
.hidden shim_interwork_bridge_return
shim_interwork_bridge_return:
// A64 现场：x0/x1 是返回值，SP 是记录。不触碰 NZCV，确保 _slow 保留完整 A64 PSTATE。
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_interwork_bridge_return_slow
mov x16, sp
.global shim_bridge_return_guarded
.hidden shim_bridge_return_guarded
shim_bridge_return_guarded:
// 先摸热头部尾字（+88 B），与下方 record_rip（+0 B）合围整个 96 B 头部，未停放时不碰 +536 B。
ldr x17, [x16, #{record_gpr}+48]
ldr x17, [x28, #{call}]
cbz x17, 8f
5:
ldr x17, [x16, #{record_rip}]
ldr x17, [x16, #{record_gpr}+8]
ldr x17, [x27, x17]
lsr x16, x17, #47
cbz x16, shim_bridge_return_guarded_end
mov x16, sp
ldr x17, [x16, #{record_rip}]
b shim_bridge_return_guarded_end
8:
ldr x17, [x16, #{record_size}-8]
.macro shim_bridge_resident pointer, size
ldr x17, [x16, #\pointer]
add x17, x27, x17
ldrb w16, [x17]
strb w16, [x17]
ldrb w16, [x17, #\size-1]
strb w16, [x17, #\size-1]
mov x16, sp
.endm
shim_bridge_resident {record_call}, {registers_size}
shim_bridge_resident {record_call}+{view_segments}, {segments_size}
shim_bridge_resident {record_call}+{view_floating}, {floating_size}
.purgem shim_bridge_resident
b 5b
.global shim_bridge_return_guarded_end
.hidden shim_bridge_return_guarded_end
shim_bridge_return_guarded_end:
cmp x16, #0
cset x25, eq
mov x16, sp
mov x26, x17
// 定位 16 项 L1D 驻留返回缓存槽（256 B = 4 缓存行），绕开 256 KiB LookupCache。
ldr x29, [x28, #{return_cache}]
eor x23, x26, x26, lsr #4
and x23, x23, #15
add x29, x29, x23, lsl #4
mov x2, x1
ldp x3, x4, [x16, #{record_gpr}+0]
add x4, x4, x25, lsl #3
ldp x5, x12, [x16, #{record_gpr}+16]
ldp x13, x14, [x16, #{record_gpr}+32]
ldr x15, [x16, #{record_gpr}+48]
ldp x23, x24, [x16, #{record_segments}]
stp x23, x24, [x28, #{tls}+16]
ldp x23, x24, [x16, #{record_flags}]
str x23, [x28, #{flags}]
// 外层调用仍在 Frame 中（state.registers 非零）时直落热路径：bridge_direct 已设 FPCR=resume_fpcr，
// 简单包装按 AAPCS64 保持 FPCR 不变，免除串行 MRS FPCR；停放/嵌套冷路径在 unpark 中读硬件 FPCR。
ldr x23, [x28, #{call}]
cbz x23, shim_bridge_return_unpark
ldr x23, [x28, #{resume_fpcr}]
cmp x23, x24
b.eq 4f
msr fpcr, x24
4:
str xzr, [x28, #{stack_record}]
mov x23, #1
str x23, [x28, #{isa}]
ldr x23, [x28, #{host_sp}]
mov sp, x23
ldp x16, x17, [x29]
eon x16, x16, x26
cbnz x16, shim_bridge_return_lookup_miss
mov x16, x17
.global shim_bridge_return_window
.hidden shim_bridge_return_window
shim_bridge_return_window:
ldr x17, [x28, #{pending}]
cbz x17, 3f
// slot.pending 严格由本线程写入，无需获取屏障。
ldr w17, [x17]
cbnz w17, shim_bridge_return_abort
3:
br x16
.global shim_bridge_return_window_end
.hidden shim_bridge_return_window_end
shim_bridge_return_window_end:
.global shim_bridge_return_abort
.hidden shim_bridge_return_abort
shim_bridge_return_abort:
str x26, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
shim_bridge_return_lookup_miss:
shim_interwork_lookup x26, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_bridge_return_abort
// 先清标签哨兵 0 再写入口与 !PC，防止中途信号留下（旧 !PC，新入口）撕裂项；DMB 后重读跳转表叶。
str xzr, [x29]
str x16, [x29, #8]
mvn x24, x26
str x24, [x29]
dmb ish
ldr x24, [x17]
eor x24, x24, x16
cbz x24, shim_bridge_return_window
str xzr, [x29]
b shim_bridge_return_abort
shim_bridge_return_unpark:
mrs x23, fpcr
cmp x23, x24
b.eq 7f
msr fpcr, x24
7:
mov w23, #{dirty_all}
str w23, [x28, #{x64_dirty}]
add x23, x16, #{record_call}
add x24, x28, #{call}
shim_interwork_copy_call x23, x24, x25, x17
// ExecutionFloatingPoint：status、selectors|mxcsr<<32、ip、dp、values[8]。
add x23, x16, #{record_floating}
ldp x24, x25, [x23]
str x24, [x28, #{x87_status}]
lsr x24, x25, #32
str x24, [x28, #{mxcsr}]
mov w25, w25
str x25, [x28, #{x87_selectors}]
ldp x24, x25, [x23, #16]
add x17, x28, #{x87_ip}
stp x24, x25, [x17]
add x23, x23, #32
add x24, x28, #{x87}
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112
ldp x25, x17, [x23, #\offset]
stp x25, x17, [x24, #\offset]
.endr
b 4b
.global shim_bridge_return_slow
.hidden shim_bridge_return_slow
shim_bridge_return_slow:
shim_interwork_bridge_return_slow:
// 从 JumpTables 直跳进入时跳过了 EXECUTION_RETURN 产物对 Frame.pc 的写入；全程不改写 NZCV。
ldr x16, [x28, #{execution_binding}]
cbnz x16, 9f
mov x16, x30
9:
str x16, [x28, #{pc}]
mov x16, #{execution_return}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
