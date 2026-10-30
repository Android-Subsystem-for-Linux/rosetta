// x64rt 的 x64 执行入口。x64rt 由 Box64 的兼容层（装载器、wrapping、ABI、信号、
// 线程）组成，Box64 的解释器与 dynarec 不参与构建；Box64 唯一的执行入口 Run()
// 在这里改为经 HLT gate 交给 shim 执行，gate 返回的事件按 Box64 解释器 Run()
// （src/emu/x64run.c）对同一事件的处理交回兼容层。

#include <stdint.h>
#include <stdlib.h>

#include "debug.h"
#include "emit_signals.h"
#include "os.h"
#include "regs.h"
#include "x64_signals.h"
#include "x64emu.h"
#include "x64emu_private.h"
#include "x64run_private.h"
#include "x64rt_gate.h"

// BOX32 不接入；Box64 的 mmap 封装读取它判断是否运行 32 位代码段。
int running32bits = 0;

#define X64RT_STRING(value) #value
#define X64RT_EXPAND(value) X64RT_STRING(value)

// shim 执行 x64 期间改写 A64 寄存器，只保留 SP、TPIDR 与 PSTATE；AAPCS64 的被调用方
// 保存寄存器、x18 与 FPCR 在这里保存到 A64 栈上并于返回时恢复。返回值由 x0/x1 承载。
__attribute__((naked, noinline)) static X64rtEvent x64rt_enter(x64emu_t* emu)
{
    __asm__ volatile(
        "stp x29, x30, [sp, #-176]!\n\t"
        "mov x29, sp\n\t"
        "stp x19, x20, [sp, #16]\n\t"
        "stp x21, x22, [sp, #32]\n\t"
        "stp x23, x24, [sp, #48]\n\t"
        "stp x25, x26, [sp, #64]\n\t"
        "stp x27, x28, [sp, #80]\n\t"
        "stp d8, d9, [sp, #96]\n\t"
        "stp d10, d11, [sp, #112]\n\t"
        "stp d12, d13, [sp, #128]\n\t"
        "stp d14, d15, [sp, #144]\n\t"
        "mrs x9, fpcr\n\t"
        "stp x9, x18, [sp, #160]\n\t"
        "hlt #" X64RT_EXPAND(X64RT_ENTER_HLT) "\n\t"
        "ldp x9, x18, [sp, #160]\n\t"
        "msr fpcr, x9\n\t"
        "ldp d14, d15, [sp, #144]\n\t"
        "ldp d12, d13, [sp, #128]\n\t"
        "ldp d10, d11, [sp, #112]\n\t"
        "ldp d8, d9, [sp, #96]\n\t"
        "ldp x27, x28, [sp, #80]\n\t"
        "ldp x25, x26, [sp, #64]\n\t"
        "ldp x23, x24, [sp, #48]\n\t"
        "ldp x21, x22, [sp, #32]\n\t"
        "ldp x19, x20, [sp, #16]\n\t"
        "ldp x29, x30, [sp], #176\n\t"
        "ret");
}

// 同 x64run.c 对 0xCD 的 64 位 Linux 分支：INT 0x80 与 INT 3 先越过本指令。
static void x64rt_interrupt(x64emu_t* emu, uint64_t detail)
{
    int vector = (int)(detail & 0xff);
    uint64_t length = (detail >> 8) & 0xff;
    if (box64_wine && (vector == 0x2d || vector == 0x2c || vector == 0x29)) {
        EmitInterruption(emu, vector, (void*)R_RIP);
    } else if (vector == 0x80) {
        R_RIP += length;
        EmuX86Syscall(emu);
    } else if (vector == 0x03) {
        R_RIP += length;
        EmitSignal(emu, X64_SIGTRAP, NULL, 3);
    } else {
        EmitInterruption(emu, vector, (void*)R_RIP);
    }
}

static void x64rt_dispatch(x64emu_t* emu, X64rtEvent event)
{
    switch (event.exit) {
    case X64rtExit_Retry:
        break;
    case X64rtExit_Syscall:
        EmuX64Syscall(emu);
        break;
    case X64rtExit_Breakpoint: {
        // R_RIP 已越过 0xCC；bridge 由 x64Int3 调用 A64 wrapper 并把 R_RIP 置于其 RET。
        uintptr_t address = R_RIP;
        EmuInt3(emu, &address);
        break;
    }
    case X64rtExit_Interrupt:
        x64rt_interrupt(emu, event.detail);
        break;
    case X64rtExit_GeneralProtection:
        EmitSignal(emu, X64_SIGSEGV, (void*)R_RIP, 0xbad0);
        break;
    case X64rtExit_StackFault:
        EmitSignal(emu, X64_SIGBUS, NULL, SI_KERNEL);
        break;
    case X64rtExit_DivideError:
        EmitDiv0(emu, (void*)R_RIP, FPE_INTDIV);
        break;
    case X64rtExit_FloatingPoint:
        EmitSignal(emu, X64_SIGFPE, (void*)R_RIP, (int)event.detail);
        break;
    case X64rtExit_Unsupported:
        UnimpOpcode(emu, 0);
        EmitSignal(emu, X64_SIGILL, (void*)R_RIP, 0);
        break;
    default:
        printf_log(LOG_NONE, "x64rt: unknown gate exit %llu at RIP=%p\n",
                   (unsigned long long)event.exit, (void*)R_RIP);
        abort();
    }
}

// step 只由 Box64 的 dynarec 使用；本构建没有 dynarec，EmuRun 总以 0 调用。
int Run(x64emu_t* emu, int step)
{
    (void)step;
    if (emu->quit)
        return 0;
    CheckExec(emu, R_RIP);
    while (!emu->quit) {
        if (ACCESS_FLAG(F_TF)) {
            printf_log(LOG_NONE, "x64rt: RFLAGS.TF single-step is not implemented (RIP=%p)\n",
                       (void*)R_RIP);
            abort();
        }
        // shim 只接收已物化的 RFLAGS。
        CHECK_FLAGS(emu);
        x64rt_dispatch(emu, x64rt_enter(emu));
        if (emu->fork) {
            int forktype = emu->fork;
            emu->quit = 0;
            emu->fork = 0;
            emu = EmuFork(emu, forktype);
        }
    }
    return 0;
}
