// ARM64EC 零拷贝跨界汇编入口、退场与冷路径跳板。
//
// 寄存器映射（ARM64EC <-> shim EXECUTION_ENTER_PACKED x0..x15）：
//   RAX: x8 <-> x0   RCX: x0  <-> x1   RDX: x1  <-> x2   RBX: x27 <-> x3
//   RSP: sp <-> x4   RBP: x29 <-> x5   RSI: x25 <-> x6   RDI: x26 <-> x7
//   R8:  x2 <-> x8   R9:  x3  <-> x9   R10: x4  <-> x10  R11: x5  <-> x11
//   R12: x19 <-> x12 R13: x20 <-> x13  R14: x21 <-> x14  R15: x22 <-> x15
//   XMM0..15: q0..q15 <-> q0..q15（原地零拷贝）
//   TEB: x18（shim 保留）；x13/x14/x23/x24/x28 在 ARM64EC ABI 中禁用（x13/x14 仅作 shim 接口槽）

.text

// 校验 \target 位于有效用户空间上界内且 PEB->EcCodeBitMap 对应 4 KiB 页位为 1；
// 否则跳转 \on_x64。仅破坏 x16/x17 与 NZCV（调用方为 ABI 边界，标志位易失）。
.macro check_ec_bitmap target, on_x64
    adrp x16, {ec_va_limit}
    ldr  x16, [x16, #:lo12:{ec_va_limit}]
    cbz  x16, \on_x64
    cmp  \target, x16
    b.hs \on_x64
    ldr  x16, [x18, #0x60]          // PEB
    cbz  x16, \on_x64
    ldr  x16, [x16, #0x368]         // PEB->EcCodeBitMap
    cbz  x16, \on_x64
    lsr  x17, \target, #15
    ldrb w16, [x16, x17]
    ubfx x17, \target, #12, #3
    lsr  w16, w16, w17
    tbz  w16, #0, \on_x64
.endm

// 1. ExitToX64（__os_arm64x_dispatch_call_no_redirect）：
//    由 $iexit_thunk 通过 `blr x16` 调用，目标 x64 地址在 x9。
//    禁止对 sp 执行 8 字节负变址（避免 AArch64 SP 对齐异常 SIGBUS）。
//    函数跨界调用：按 Win64/ARM64EC ABI，YMM0..15[255:128] 为 volatile，置 EXECUTION_VIEW_VOLATILE_YMM。
.balign 16
.globl ExitToX64
ExitToX64:
    sub  x16, sp, #8
    str  x30, [x16]
    mov  x17, #{volatile_ymm}
    b    .Lenter_x64_from_ec

// 2. RetToEntryThunk（__os_arm64x_dispatch_ret）：
//    由 $ientry_thunk 尾跳进入，返回目标在 x30 (lr)，返回值在 x8 (RAX)，不压栈。
//    函数返回边界：保留位图查验防 ARM64EC->ARM64EC 误入 x64；回 x64 时置 EXECUTION_VIEW_VOLATILE_YMM。
.balign 16
.globl RetToEntryThunk
RetToEntryThunk:
    mov  x9, x30
    check_ec_bitmap x9, .Lret_to_x64
    br   x9
.Lret_to_x64:
    mov  x16, sp
    mov  x17, #{volatile_ymm}
    b    .Lenter_x64_from_ec

// 3. DispatchJump（__os_arm64x_dispatch_fptr / __os_arm64x_x64_jump）：
//    无压栈直接跳至目标 x9（如 RtlRestoreContext/longjmp/SEH）；位图置位直接 br x9
//    （保留原始 x4/x30/sp），清零则以当前 sp 切入 x64 并保留完整 256 位 YMM。
.balign 16
.globl DispatchJump
DispatchJump:
    check_ec_bitmap x9, .Ljump_to_x64
    br   x9
.Ljump_to_x64:
    mov  x16, sp
    mov  x17, #0

// 公共入场：x9 = target_pc，x16 = guest_rsp，x17 = view.flags，其余寄存器为 ARM64EC 原生布局。
.Lenter_x64_from_ec:
    mov  x12, x19                   // R12
    mov  x13, x20                   // R13 (shim packed slot)
    mov  x14, x21                   // R14 (shim packed slot)
    mov  x15, x22                   // R15

    ldr  x19, [x18, #0x1788]        // chpe = TEB->ChpeV2CpuAreaInfo
    ldr  x22, [x19, #0x30]          // x22 = Arm64EcThreadState* (&view)
    str  x17, [x22, #{view_flags_off}]
    ldr  x17, [x19, #0x08]          // EmulatorStackBase
    mov  sp, x17
    mov  x20, x9                    // x20 = target_pc

    // NZCV -> x64 RFLAGS (bit 1 = 1, DF = 0)
    mrs  x17, nzcv
    mov  x21, #0x2
    ubfx x10, x17, #29, #1          // C -> CF (bit 0)
    orr  x21, x21, x10
    ubfx x10, x17, #30, #2          // [N:Z] -> [SF:ZF] (bits 7:6)
    orr  x21, x21, x10, lsl #6
    ubfx x10, x17, #28, #1          // V -> OF (bit 11)
    orr  x21, x21, x10, lsl #11

    mov  w17, #1
    stlrb w17, [x19, #0x00]         // chpe->InSimulation = 1 (Release)

    // ARM64EC GPR -> x0..x11（x12..x15 已就位，q0..q15 原地不动）
    mov  x10, x4                    // R10
    mov  x11, x5                    // R11
    mov  x4, x16                    // RSP
    mov  x5, x29                    // RBP
    mov  x6, x25                    // RSI
    mov  x7, x26                    // RDI
    mov  x17, x8                    // temp RAX
    mov  x8, x2                     // R8
    mov  x9, x3                     // R9
    mov  x3, x27                    // RBX
    mov  x2, x1                     // RDX
    mov  x1, x0                     // RCX
    mov  x0, x17                    // RAX

    adrp x16, {enter_packed}
    ldr  x16, [x16, #:lo12:{enter_packed}]
    blr  x16
    b    ExitFunctionEC

// 4. 从 Arm64EcThreadState 全量装载并切入 EXECUTION_ENTER_PACKED（BeginSimulation 与 Retry 共用）。
//    x0 = Arm64EcThreadState*，x1 = EmulatorStackBase。必须清零 view.flags 避免 Retry 重入丢失活 YMM 高半。
.balign 16
.globl arm64ec_reenter_packed
arm64ec_reenter_packed:
    ldr  x16, [x18, #0x1788]        // chpe = TEB->ChpeV2CpuAreaInfo
    mov  w17, #1
    stlrb w17, [x16, #0x00]         // chpe->InSimulation = 1 (Release)
    mov  sp, x1
    mov  x22, x0
    str  xzr, [x22, #{view_flags_off}]
    add  x16, x22, #0x30            // &state.registers
    ldp  q0, q1, [x16, #144]
    ldp  q2, q3, [x16, #176]
    ldp  q4, q5, [x16, #208]
    ldp  q6, q7, [x16, #240]
    ldp  q8, q9, [x16, #272]
    ldp  q10, q11, [x16, #304]
    ldp  q12, q13, [x16, #336]
    ldp  q14, q15, [x16, #368]
    ldp  x21, x20, [x16, #128]      // x21 = flags, x20 = pc
    ldp  x0, x1, [x16, #0]
    ldp  x2, x3, [x16, #16]
    ldp  x4, x5, [x16, #32]
    ldp  x6, x7, [x16, #48]
    ldp  x8, x9, [x16, #64]
    ldp  x10, x11, [x16, #80]
    ldp  x12, x13, [x16, #96]
    ldp  x14, x15, [x16, #112]
    adrp x16, {enter_packed}
    ldr  x16, [x16, #:lo12:{enter_packed}]
    blr  x16

// 5. EXECUTION_ENTER_PACKED 返回点：
//    x19 = ExecutionExit，x20 = detail/target_pc，x21 = rflags，x22 = Arm64EcThreadState*。
.balign 16
.globl ExitFunctionEC
ExitFunctionEC:
    cmp  x19, #10                   // ExecutionExit::NativeTarget
    b.ne .Larm64ec_cold_exit

    mov  x25, x6                    // RSI -> x25（先腾出 ARM64EC 未映射的 x6 暂存 NZCV）
    // RFLAGS (x21) -> NZCV 暂存于 x6，待所有分支 cmp/and 结束后于 .Lexit_ec_commit 写回硬件 NZCV。
    ubfx x6, x21, #11, #1           // OF -> bit 0
    bfi  x6, x21, #1, #1            // CF -> bit 1
    lsr  x16, x21, #6               // [SF:ZF] -> bits 1:0
    bfi  x6, x16, #2, #2            // ZF -> bit 2, SF -> bit 3
    lsl  x6, x6, #28

    mov  x17, x20                   // target_pc
    mov  x19, x12                   // R12 -> x19
    mov  x20, x13                   // R13 -> x20
    mov  x21, x14                   // R14 -> x21
    mov  x22, x15                   // R15 -> x22

    mov  x26, x7                    // RDI -> x26
    mov  x27, x3                    // RBX -> x27
    mov  x29, x5                    // RBP -> x29
    mov  x16, x4                    // RSP -> x16
    mov  x12, x8                    // temp R8
    mov  x15, x9                    // temp R9
    mov  x8, x0                     // RAX -> x8
    mov  x9, x17                    // target_pc -> x9（$ientry_thunk 强依赖 blr x9）
    mov  x0, x1                     // RCX -> x0
    mov  x1, x2                     // RDX -> x1
    mov  x2, x12                    // R8  -> x2
    mov  x3, x15                    // R9  -> x3
    mov  x4, x10                    // R10 -> x4
    mov  x5, x11                    // R11 -> x5

// 受保护访存窗口：若以下任一客体读触发 SIGSEGV，此时全部实时寄存器仍在 ARM64EC 槽与
// x16(RSP)/x9(RIP)/x6(NZCV) 中，ResetToConsistentState 据此区间精确重建现场。
.globl arm64ec_exit_load_start
arm64ec_exit_load_start:
    // ARM64EC ABI：仅当 [x9 - 4] 低 2 位为 0b01 时为 $ientry_thunk 相对偏移；
    // 其余（含 `blr x16` 0xd63f0200 等普通指令）一律视为 ExitThunk/直接原生目标。
    ldursw x17, [x9, #-4]
    and  w10, w17, #3
    cmp  w10, #1
    b.ne .Lexit_ec_return

    // EntryThunk 调用：目标 = x9 + (sign_extend([x9 - 4]) & -4)
    and  x17, x17, #-4
    add  x17, x9, x17
    and  x10, x16, #15
    cbz  x10, .Lexit_ec_unaligned8_call
    cmp  x10, #8
    b.ne .Lexit_ec_unaligned4_call
    // 标准 Win64 CALL（RSP % 16 == 8）：弹出返回地址到 lr，x4 = sp = RSP + 8
    ldr  x30, [x16], #8
    b    .Lexit_ec_aligned_done
.Lexit_ec_unaligned4_call:
    // 极端非 8B 对齐栈（RSP % 8 != 0）：弹出返回地址后将 sp 向下 16B 对齐防 SIGBUS。
    ldr  x30, [x16], #8
.globl arm64ec_exit_load_end
arm64ec_exit_load_end:
    mov  x4, x16
    and  x10, x16, #-16
    mov  sp, x10
    b    .Lexit_ec_commit

.Lexit_ec_aligned_done:
    mov  x4, x16
    mov  sp, x16
    b    .Lexit_ec_commit

.Lexit_ec_unaligned8_call:
    // 非对齐 Win64 CALL（RSP % 16 == 0）：保留返回地址在栈上以维持 SP 16B 对齐，
    // 设 x4 = RSP + 8 对齐 32B shadow space，lr 指向非 EC 页的 1 字节 x64 `RET` 桩。
    add  x4, x16, #8
    mov  sp, x16
    adrp x30, {ret_stub}
    ldr  x30, [x30, #:lo12:{ret_stub}]
    b    .Lexit_ec_commit

.Lexit_ec_return:
    mov  sp, x16
    mov  x17, x9

.Lexit_ec_commit:
    ldr  x10, [x18, #0x1788]        // chpe = TEB->ChpeV2CpuAreaInfo
    // 恢复硬件 NZCV 后按 SeqCst（stlrb + dmb ish + ldar）发布 InSimulation = 0 并检查门铃，
    // 消除 Dekker 丢失挂起死锁；若 SIGUSR1 在 stlrb 后到达，usr1_handler 看到完整原生现场。
    msr  nzcv, x6
    stlrb wzr, [x10, #0x00]         // chpe->InSimulation = 0 (Release)
    dmb  ish
    ldr  x11, [x10, #0x20]          // chpe->SuspendDoorbell
    cbz  x11, .Lexit_ec_go
    ldar w16, [x11]
    cbnz w16, .Lexit_ec_suspend
.Lexit_ec_go:
    br   x17

// 协作挂起冷分支（零客体栈占用）：将实时寄存器写入 Arm64EcThreadState 并切回
// EmulatorStackBase，经完整 ContextAmd64 调用 NtContinue 交付挂起/APC。
.Lexit_ec_suspend:
    ldr  x11, [x10, #0x30]          // state = chpe->emulator_data[0]
    mov  x12, sp                    // guest_sp
    ldr  x16, [x10, #0x08]          // EmulatorStackBase
    mov  sp, x16
    sub  x16, x4, x12               // x4_delta (0 或 8)
    add  x15, x11, #0x380           // &state->suspend_native
    stp  x9,  x17, [x15, #0]
    stp  x30, x16, [x15, #16]
    add  x15, x11, #0x30            // &state->registers
    stp  x8,  x0,  [x15, #0]        // RAX, RCX
    stp  x1,  x27, [x15, #16]       // RDX, RBX
    stp  x12, x29, [x15, #32]       // RSP, RBP
    stp  x25, x26, [x15, #48]       // RSI, RDI
    stp  x2,  x3,  [x15, #64]       // R8,  R9
    stp  x4,  x5,  [x15, #80]       // R10, R11
    stp  x19, x20, [x15, #96]       // R12, R13
    stp  x21, x22, [x15, #112]      // R14, R15
    mov  x16, #0x2
    ubfx x12, x6, #29, #1
    orr  x16, x16, x12
    ubfx x12, x6, #30, #2
    orr  x16, x16, x12, lsl #6
    ubfx x12, x6, #28, #1
    orr  x16, x16, x12, lsl #11
    stp  x16, x9,  [x15, #128]      // flags, pc = x9
    stp  q0,  q1,  [x15, #144]
    stp  q2,  q3,  [x15, #176]
    stp  q4,  q5,  [x15, #208]
    stp  q6,  q7,  [x15, #240]
    stp  q8,  q9,  [x15, #272]
    stp  q10, q11, [x15, #304]
    stp  q12, q13, [x15, #336]
    stp  q14, q15, [x15, #368]
    mov  x0, x11                    // Arm64EcThreadState*
    bl   {yield_suspend}
    brk  #0xf002

// 仅 EntryThunk 边界协作挂起由 NtContinue 唤醒至此：NtContinue 已按 ContextAmd64
//（含 SetThreadContext 修改）恢复全部 GPR/XMM/NZCV/SP，此处仅还原 (x9, x17, x30, x4)。
.balign 16
.globl arm64ec_suspend_resume_trampoline
arm64ec_suspend_resume_trampoline:
    ldr  x16, [x18, #0x1788]
    ldr  x16, [x16, #0x30]
    add  x16, x16, #0x380
    ldp  x9,  x17, [x16, #0]
    ldp  x30, x16, [x16, #16]
    add  x4,  sp,  x16
    br   x17

// 6. 冷退分派（ExecutionStateView 已由 shim 精确落盘，sp 仍在 EmulatorStackBase）。
.Larm64ec_cold_exit:
    mov  x0, x22                    // Arm64EcThreadState*
    mov  x1, x19                    // ExecutionExit
    mov  x2, x20                    // detail
    bl   {cold_exit}
    brk  #0xf001

// 7. 切至客体栈并尾跳 ntdll!KiUserExceptionDispatcher（STATUS_EMULATION_SYSCALL）。
//    x0 = KiExceptionFrame*（16B 对齐），x1 = 原生 ARM64 KiUserExceptionDispatcher 地址。
.balign 16
.globl arm64ec_dispatch_syscall_to_ki
arm64ec_dispatch_syscall_to_ki:
    mov  sp, x0
    mov  x16, x1
    mov  x1, sp                     // &ARM64_NT_CONTEXT
    add  x0, sp, #0x3b0             // &EXCEPTION_RECORD
    br   x16
