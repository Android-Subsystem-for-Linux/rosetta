// xta64 的 x64 执行入口。xta64 由 Box64 的兼容层（装载器、wrapping、ABI、信号、
// 线程）组成，Box64 的解释器与 dynarec 不参与构建；Box64 唯一的执行入口 Run()
// 在这里经 /dev/shim 的执行映像交给 shim，返回的事件按 Box64 解释器 Run()
// （src/emu/x64run.c）对同一事件的处理交回兼容层。

#include <stdint.h>
#include <stdlib.h>

#include "debug.h"
#include "emit_signals.h"
#include "os.h"
#include "regs.h"
#include "x64_signals.h"
#include "x64emu.h"
#include "x64run_private.h"
#include "floating.h"

// BOX32 不接入；Box64 的 mmap 封装读取它判断是否运行 32 位代码段。
int running32bits = 0;

__thread xta64_run_t* xta64_current_run;

// 同 x64run.c 对 0xCD 的 64 位 Linux 分支：INT 0x80 与 INT 3 先越过本指令。
static void xta64_interrupt(x64emu_t* emu, uint64_t detail)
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

static void xta64_dispatch(x64emu_t* emu, ExecutionEvent event)
{
    switch (event.exit) {
    case ExecutionExit_Retry:
        break;
    case ExecutionExit_Syscall:
        EmuX64Syscall(emu);
        break;
    case ExecutionExit_Breakpoint: {
        // R_RIP 已越过 0xCC；bridge 由 x64Int3 调用 A64 wrapper 并把 R_RIP 置于其 RET。
        uintptr_t address = R_RIP;
        xta64_note_bridge(emu);
        EmuInt3(emu, &address);
        break;
    }
    case ExecutionExit_Interrupt:
        xta64_interrupt(emu, event.detail);
        break;
    case ExecutionExit_GeneralProtection:
        EmitSignal(emu, X64_SIGSEGV, (void*)R_RIP, 0xbad0);
        break;
    case ExecutionExit_DivideError:
        EmitDiv0(emu, (void*)R_RIP, FPE_INTDIV);
        break;
    case ExecutionExit_FloatingPoint:
        EmitSignal(emu, X64_SIGFPE, (void*)R_RIP, (int)event.detail);
        break;
    case ExecutionExit_Unsupported:
        UnimpOpcode(emu, 0);
        EmitSignal(emu, X64_SIGILL, (void*)R_RIP, 0);
        break;
    default:
        printf_log(LOG_NONE, "xta64: unknown execution exit %llu at RIP=%p\n",
                   (unsigned long long)event.exit, (void*)R_RIP);
        abort();
    }
}

static void xta64_bind(xta64_run_t* run, x64emu_t* emu)
{
    run->emu = emu;
    run->view.registers = (uintptr_t)emu->regs;
    run->view.segments = (uintptr_t)&emu->segs_offs[_FS];
    run->view.floating_point = (uintptr_t)&run->floating;
}

// step 只由 Box64 的 dynarec 使用；本构建没有 dynarec，EmuRun 总以 0 调用。
int Run(x64emu_t* emu, int step)
{
    (void)step;
    if (emu->quit)
        return 0;
    CheckExec(emu, R_RIP);
    xta64_entry enter = xta64_execution();
    xta64_run_t run = {.outer = xta64_current_run};
    xta64_bind(&run, emu);
    xta64_current_run = &run;
    while (!emu->quit) {
        if (ACCESS_FLAG(F_TF)) {
            printf_log(LOG_NONE, "xta64: RFLAGS.TF single-step is not implemented (RIP=%p)\n",
                       (void*)R_RIP);
            abort();
        }
        // shim 只接收已物化的 RFLAGS。
        CHECK_FLAGS(emu);
        xta64_floating_import(emu, &run.floating);
        // 从这里到导出完成，信号处理器先把公开的 x87 状态导出到 emu（signals.c）。
        __atomic_signal_fence(__ATOMIC_SEQ_CST);
        run.floating_live = 1;
        __atomic_signal_fence(__ATOMIC_SEQ_CST);
        ExecutionEvent event = enter(&run.view);
        xta64_floating_export(emu, &run.floating);
        __atomic_signal_fence(__ATOMIC_SEQ_CST);
        run.floating_live = 0;
        __atomic_signal_fence(__ATOMIC_SEQ_CST);
        emu->old_ip = R_RIP;
        xta64_dispatch(emu, event);
        if (emu->fork) {
            int forktype = emu->fork;
            emu->quit = 0;
            emu->fork = 0;
            emu = EmuFork(emu, forktype);
            xta64_bind(&run, emu);
        }
    }
    xta64_current_run = run.outer;
    return 0;
}
