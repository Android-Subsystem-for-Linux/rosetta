// 执行映像的 bridge 直接调用，对应 Box64 ARM64 dynarec 的 call_n：x64 INT3 出口命中
// 调用方的公开直接调用缓存时，把 x64 现场存到 A64 栈，按 AAPCS64 以 RDI..R9 调用
// 目标 A64 函数，LR 指向映像的返回点。返回点从记录恢复 x64，RAX/RDX 取 x0/x1，
// 直接完成缓存条目给出的续点（bridge 的 RET），回到 x64 调用方。缓存未命中时 INT3
// 照常作为 Breakpoint 事件返回。
//
// FPCR 在两侧不同时才切换。FPSR 与 call_n 相同由两侧共用：x64 不读取它（STMXCSR
// 取 MXCSR，精确路径先清累计位），读写 FPSR 要等待在途浮点指令，是往返中最贵的部分。
//
// A64 执行期间 Frame 的 A64 架构现场之外只有外层调用可能保留：A64 Frame 的
// execution.state.registers 非零即外层调用仍在 Frame 中；嵌套 enter 或 Context 交回
// Sentry 之前，Rust 把它和 x87/MXCSR 存入记录（Gate::park）。x64 的其余状态全部在记录里。
//
// 两段都不经 Rust：提交前只改 scratch，任何条件不满足或 guarded 段内的故障都按
// 原出口继续（INT3 交 gate，返回点交 Rust 的 Gate::bridge_return）；提交后现场已
// 是新 ISA，查表未命中或 window 内的控制通知以 Fallthrough 离场。提交到 window
// 之间的控制通知只置 pending，由 window 检查。A64 目标与 x64 续点的入口先查本线程的
// 出口查找缓存（shim_bridge_cached）。
//
// Frame.bridge 指向调用段，返回段在其后固定的 Frame::BRIDGE_RETURN 字节处，两段不必
// 先按 Frame.isa 分派。编译期已折叠缓存条目的 INT3 带着目标与续点从调用段的
// Frame::BRIDGE_DIRECT 字节处进入，跳过探测。出口不写出口类型，INT3 出口也不写
// Frame.pc，命中后同样不写：生成码不读它们，只有离场的路径按各自的出口写出。

// 按 Frame.tables 中偏移 tables 的根两级查表，目标入口留在 x16、表项地址留在 x17。
.macro shim_bridge_lookup target, tables, shift, bits, miss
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

// 先查本线程出口查找缓存（LookupCache，Frame.lookup 中偏移 lookup 的一半）里 target
// 的一项，不中按上一个宏查表并写回：先写入口再写 PC，DMB 后重读表项，变了就清空
// 这一项按 miss 离开，与生成码的动态出口相同（见 LookupCache::forget）。不改写
// NZCV；目标入口留在 x16，用 x16/x17/x24 与 slot。
.macro shim_bridge_cached target, slot, lookup, tables, shift, bits, miss
.if \shift == 0
// x64 的缓存按自身大小对齐，按字节 PC 索引：PC 低位直接插入基址。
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
shim_bridge_lookup \target, \tables, \shift, \bits, \miss
str x16, [\slot, #8]
mvn x24, \target
str x24, [\slot]
dmb ish
ldr x24, [x17]
eor x24, x24, x16
cbz x24, 2f
eor x24, \target, #(1 << \shift)
mvn x24, x24
str x24, [\slot]
b \miss
2:
.endm

.text
.p2align 4
.global shim_bridge_call
.hidden shim_bridge_call
shim_bridge_call:
// x64 现场在 x0–x15、x19–x22、q0–q15；x23 = INT3 的地址（单字节 INT3 出口给出）。
// x16/x17、x23–x26、x29/x30 与 q16–q31 不属于 x64 现场。SysV 的 XMM/YMM 全部由
// 调用方保存（真实 x64 libc 同样会改写它们），记录不保存向量寄存器。
ldr x16, [x28, #{cache}]
cbz x16, shim_bridge_call_slow
add x16, x27, x16
ubfx x26, x23, #2, #{slot_bits}
.global shim_bridge_call_guarded
.hidden shim_bridge_call_guarded
shim_bridge_call_guarded:
add x24, x26, x26, lsl #1
add x24, x16, x24, lsl #3
ldar x25, [x24]
cmp x25, x23
b.eq 2f
mov w17, #({probes} - 1)
1:
cbz x25, shim_bridge_call_slow
cbz w17, shim_bridge_call_slow
sub w17, w17, #1
add x26, x26, #1
and x26, x26, #{slot_mask}
add x24, x26, x26, lsl #1
add x24, x16, x24, lsl #3
ldar x25, [x24]
cmp x25, x23
b.ne 1b
2:
ldp x25, x26, [x24, #8]
b shim_bridge_call_direct
.org shim_bridge_call + {bridge_direct}
.global shim_bridge_call_direct
.hidden shim_bridge_call_direct
shim_bridge_call_direct:
// x23 = INT3 的地址，x25 = A64 目标，x26 = x64 续点。
ldr x29, [x28, #{return_address}]
ldr x30, [x28, #{resume_sp}]
sub x30, x30, #{record_size}
and x30, x30, #-16
add x30, x27, x30
ldr x16, [x28, #{flags}]
stp x26, x16, [x30, #{record_rip}]
// x24 在提交后不属于任一侧现场：留住调用方的 FPCR，提交时与目标的比较。
mrs x24, fpcr
str x24, [x30, #{record_fpcr}]
ldp x16, x17, [x28, #{tls}+16]
stp x16, x17, [x30, #{record_segments}]
// SysV 被调用方保存的 RBX、RSP、RBP、R12–R15（ExecutionBridgeRecord::CALLEE_SAVED）。
stp x3, x4, [x30, #{record_gpr}+0]
stp x5, x12, [x30, #{record_gpr}+16]
stp x13, x14, [x30, #{record_gpr}+32]
str x15, [x30, #{record_gpr}+48]
// 与 Box64 call_n 相同，公开寄存器写回 RSP/RBP/RIP：目标函数回调 x64 时以它们为栈与续点。
ldr x16, [x28, #{call}]
add x16, x27, x16
stp x4, x5, [x16, #{registers_gpr}+32]
str x26, [x16, #{registers_pc}]
sub x16, x30, x27
str x16, [x28, #{stack_record}]
.global shim_bridge_call_guarded_end
.hidden shim_bridge_call_guarded_end
shim_bridge_call_guarded_end:
// 提交 A64：参数 x0..x5 = RDI、RSI、RDX、RCX、R8、R9。Frame.flags 换回调用方的
// PSTATE；NZCV 按 AAPCS64 在函数入口没有约定的值，不写硬件。
str xzr, [x28, #{isa}]
ldr x17, [x28, #{resume_fpcr}]
cmp x24, x17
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
mov x30, x29
ldr x29, [x28, #{resume_sp}]
shim_bridge_cached x25, x23, {lookup}, {tables}, {a64_leaf_shift}, {a64_leaf_bits}, shim_bridge_call_abort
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
// 已是 A64 现场：与 gate 相同以 Fallthrough 离场，从目标继续。
str x25, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.global shim_bridge_call_slow
.hidden shim_bridge_call_slow
shim_bridge_call_slow:
// 尚未提交：按原 INT3 出口经 gate 离场，RIP 已越过 INT3。
add x16, x23, #1
str x16, [x28, #{pc}]
mov x16, #{breakpoint}
str x16, [x28, #{exit}]
ldr x16, [x28, #{gate}]
br x16

.org shim_bridge_call + {bridge_return}
.global shim_bridge_return
.hidden shim_bridge_return
shim_bridge_return:
// A64 现场：x0/x1 是返回值，SP 是记录。
ldr x16, [x28, #{ic_count}]
cbnz x16, shim_bridge_return_slow
mov x16, sp
.global shim_bridge_return_guarded
.hidden shim_bridge_return_guarded
shim_bridge_return_guarded:
// 记录不足一页，首尾可读即整块可读。
ldr x17, [x16, #{record_size}-8]
// Context 往返后，公开状态页可能尚未映射（尤其是 checkpoint 恢复）。
// 在提交 x64 前确认写回所需的页；故障交 Rust，以完整 A64 现场请求缺页。
ldr x17, [x28, #{call}]
cbnz x17, 5f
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
5:
// 记录首字（续点）可读，整块可读。续点是 bridge 的 RET：读出 x64 栈顶的返回地址，
// 在这里完成它；读取故障交 Rust，从续点重做。地址不低于 2^47（含非 canonical）时
// 停在续点，由那里的 RET 照常执行。只用 x16/x17，x16 为 0 表示已弹出返回地址。
ldr x17, [x16, #{record_rip}]
ldr x17, [x16, #{record_gpr}+8]
ldr x17, [x27, x17]
lsr x16, x17, #47
cbz x16, 7f
mov x16, sp
ldr x17, [x16, #{record_rip}]
7:
.global shim_bridge_return_guarded_end
.hidden shim_bridge_return_guarded_end
shim_bridge_return_guarded_end:
// 提交 x64；x19–x22 的延迟标志记录按 AAPCS64 由被调用方保持。x25 是 RET 弹出的
// 字数。
cmp x16, #0
cset x25, eq
mov x16, sp
mov x26, x17
// 调用方保存的 GPR 与 Box64 call_n 相同，保持 A64 函数返回时的值。
mov x2, x1
ldp x3, x4, [x16, #{record_gpr}+0]
add x4, x4, x25, lsl #3
ldp x5, x12, [x16, #{record_gpr}+16]
ldp x13, x14, [x16, #{record_gpr}+32]
ldr x15, [x16, #{record_gpr}+48]
ldp x23, x24, [x16, #{record_flags}]
str x23, [x28, #{flags}]
mrs x23, fpcr
cmp x23, x24
b.eq 6f
msr fpcr, x24
6:
ldp x23, x24, [x16, #{record_segments}]
stp x23, x24, [x28, #{tls}+16]
// 外层调用仍在 Frame 中（state.registers 非零）时不搬运。
ldr x23, [x28, #{call}]
cbnz x23, 4f
add x23, x16, #{record_call}
add x24, x28, #{call}
.irp offset, 0, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256
ldp x25, x17, [x23, #\offset]
stp x25, x17, [x24, #\offset]
.endr
ldr x25, [x23, #272]
str x25, [x24, #272]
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
4:
str xzr, [x28, #{stack_record}]
mov x23, #1
str x23, [x28, #{isa}]
ldr x23, [x28, #{host_sp}]
mov sp, x23
// 已提交 x64，x29/x30 是 x64 产物入口处尚未装入的基址影子，x29 可作查找缓存项地址。
shim_bridge_cached x26, x29, {lookup}+8, {tables}+8, {x64_leaf_shift}, {x64_leaf_bits}, shim_bridge_return_abort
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
str x26, [x28, #{pc}]
str xzr, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16
.global shim_bridge_return_slow
.hidden shim_bridge_return_slow
shim_bridge_return_slow:
// 尚未提交：按映像返回点的出口回 Rust（Gate::bridge_return），Frame.pc 已是返回点。
mov x16, #{execution_return}
str x16, [x28, #{exit}]
ldr x16, [x28, #{entry}]
br x16

// DIT 托管的入场（Frame.entry 为 shim_leave_dit）把 Frame.bridge 设为这里，布局与
// 调用段相同：调用交给 gate，返回交给 Rust，都不在原生代码里切换 ISA。
.p2align 4
.global shim_bridge_dit
.hidden shim_bridge_dit
shim_bridge_dit:
b shim_bridge_call_slow
.org shim_bridge_dit + {bridge_direct}
b shim_bridge_call_slow
.org shim_bridge_dit + {bridge_return}
b shim_bridge_return_slow
