// xta64 的 x64 执行入口。xta64 由 Box64 的兼容层（装载器、wrapping、ABI、信号、
// 线程）组成，Box64 的解释器与 dynarec 不参与构建；Box64 唯一的执行入口 Run()
// 在这里改为经 HLT gate 交给 shim 执行，gate 返回的事件按 Box64 解释器 Run()
// （src/emu/x64run.c）对同一事件的处理交回兼容层。

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "debug.h"
#include "emit_signals.h"
#include "env.h"
#include "os.h"
#include "regs.h"
#include "x64_signals.h"
#include "x64emu.h"
#include "x64emu_private.h"
#include "x64run_private.h"
#include "wrapper.h"
#include "xta64_gate.h"
#include "xta64_wrappers.h"

// BOX32 不接入；Box64 的 mmap 封装读取它判断是否运行 32 位代码段。
int running32bits = 0;

#define XTA64_STRING(value) #value
#define XTA64_EXPAND(value) XTA64_STRING(value)

// bridge 直接调用的 A64 返回点：shim 在这里恢复调用前的 x64 现场，不返回本函数。
__attribute__((naked, noinline)) static void xta64_bridge_return(void)
{
    __asm__ volatile("hlt #" XTA64_EXPAND(XTA64_RETURN_HLT));
}

static Xta64Bridges xta64_bridges = {.return_address = (uintptr_t)xta64_bridge_return};

// Box64 ARM64 dynarec 的 isSimpleWrapper 取 1 的 wrapper：整数与指针参数按 AAPCS64 原样
// 传递，结果在 x0。本构建不定义 ARM64，Box64 自身的 isSimpleWrapper 恒为 0。
static int xta64_simple_wrapper(wrapper_t wrapper)
{
#define XTA64_SIMPLE(name) if (wrapper == &name) return 1;
    XTA64_SIMPLE_WRAPPERS(XTA64_SIMPLE)
#undef XTA64_SIMPLE
    return 0;
}

// 记下本次 bridge 的 wrapper 分类（布局见 Box64 onebridge_t：CC 'S' 'C' w f C3）。可直接
// 调用的 wrapper 以原值登记，其余以低位置 1 登记，每种 wrapper 只分类一次；与 Box64
// dynarec 选择 call_n 的条件相同，调用日志打开时一律不直接调用，保留 x64Int3 的追踪。
static void xta64_note_bridge(x64emu_t* emu)
{
    const uint8_t* bridge = (const uint8_t*)(R_RIP - 1);
    wrapper_t wrapper;
    memcpy(&wrapper, bridge + 3, sizeof(wrapper));
    if (!IsBridgeSignature(bridge[1], bridge[2]) || bridge[19] != 0xC3 || !wrapper)
        return;
    uint64_t key = (uintptr_t)wrapper;
    size_t start = (key >> 2) & (XTA64_BRIDGE_SLOTS - 1);
    size_t index = start;
    for (size_t probe = 0; probe < XTA64_BRIDGE_PROBES; ++probe) {
        uint64_t slot = __atomic_load_n(&xta64_bridges.wrappers[index], __ATOMIC_RELAXED);
        if (slot == key || slot == (key | 1))
            return;
        if (!slot)
            break;
        index = (index + 1) & (XTA64_BRIDGE_SLOTS - 1);
    }
    int direct = xta64_simple_wrapper(wrapper) && BOX64ENV(log) < LOG_DEBUG && !BOX64ENV(rolling_log);
    uint64_t value = direct ? key : (key | 1);
    index = start;
    for (size_t probe = 0; probe < XTA64_BRIDGE_PROBES; ++probe) {
        uint64_t expected = 0;
        if (__atomic_compare_exchange_n(&xta64_bridges.wrappers[index], &expected, value, 0,
                                        __ATOMIC_RELEASE, __ATOMIC_RELAXED)
            || expected == key || expected == (key | 1))
            return;
        index = (index + 1) & (XTA64_BRIDGE_SLOTS - 1);
    }
}

// shim 执行 x64 期间改写 A64 寄存器，只保留 SP、TPIDR 与 PSTATE；AAPCS64 的被调用方
// 保存寄存器、x18 与 FPCR 在这里保存到 A64 栈上并于返回时恢复。返回值由 x0/x1 承载；
// 进入时 x1、x2 原样交给 shim。
__attribute__((naked, noinline)) static Xta64Event xta64_enter(x64emu_t* emu, Xta64Bridges* bridges,
                                                               Xta64Options options)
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
        "hlt #" XTA64_EXPAND(XTA64_ENTER_HLT) "\n\t"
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

static void xta64_dispatch(x64emu_t* emu, Xta64Event event)
{
    switch (event.exit) {
    case Xta64Exit_Retry:
        break;
    case Xta64Exit_Syscall:
        EmuX64Syscall(emu);
        break;
    case Xta64Exit_Breakpoint: {
        // R_RIP 已越过 0xCC；bridge 由 x64Int3 调用 A64 wrapper 并把 R_RIP 置于其 RET。
        uintptr_t address = R_RIP;
        xta64_note_bridge(emu);
        EmuInt3(emu, &address);
        break;
    }
    case Xta64Exit_Interrupt:
        xta64_interrupt(emu, event.detail);
        break;
    case Xta64Exit_GeneralProtection:
        EmitSignal(emu, X64_SIGSEGV, (void*)R_RIP, 0xbad0);
        break;
    case Xta64Exit_DivideError:
        EmitDiv0(emu, (void*)R_RIP, FPE_INTDIV);
        break;
    case Xta64Exit_FloatingPoint:
        EmitSignal(emu, X64_SIGFPE, (void*)R_RIP, (int)event.detail);
        break;
    case Xta64Exit_Unsupported:
        UnimpOpcode(emu, 0);
        EmitSignal(emu, X64_SIGILL, (void*)R_RIP, 0);
        break;
    default:
        printf_log(LOG_NONE, "xta64: unknown gate exit %llu at RIP=%p\n",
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
    // shim 按 Box64 dynarec 的同名设置选择 x64 浮点的精确或原生路径。
    Xta64Options options = {
        .fast_nan = (uint8_t)BOX64ENV(dynarec_fastnan),
        .fast_round = (uint8_t)BOX64ENV(dynarec_fastround),
    };
    while (!emu->quit) {
        if (ACCESS_FLAG(F_TF)) {
            printf_log(LOG_NONE, "xta64: RFLAGS.TF single-step is not implemented (RIP=%p)\n",
                       (void*)R_RIP);
            abort();
        }
        // shim 只接收已物化的 RFLAGS。
        CHECK_FLAGS(emu);
        xta64_dispatch(emu, xta64_enter(emu, &xta64_bridges, options));
        if (emu->fork) {
            int forktype = emu->fork;
            emu->quit = 0;
            emu->fork = 0;
            emu = EmuFork(emu, forktype);
        }
    }
    return 0;
}
