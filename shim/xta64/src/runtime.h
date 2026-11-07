#ifndef XTA64_RUNTIME_H
#define XTA64_RUNTIME_H

// xta64 经 /dev/shim 的公开执行接口运行 x64：寄存器与 FS/GS 段基址直接使用 x64emu_t
// 的存储；x87/MMX 与 MXCSR 的表示不同，由 floating.h 在每次进入和返回时转换。

#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include "regs.h"
#include "x64emu_private.h"
#include "shim_execution.h"

_Static_assert(offsetof(x64emu_t, regs) == offsetof(ExecutionRegisters, gpr), "GPR view");
_Static_assert(offsetof(x64emu_t, eflags) == offsetof(ExecutionRegisters, flags), "RFLAGS view");
_Static_assert(offsetof(x64emu_t, ip) == offsetof(ExecutionRegisters, pc), "RIP view");
_Static_assert(offsetof(x64emu_t, xmm) == offsetof(ExecutionRegisters, vectors), "XMM view");
_Static_assert(offsetof(x64emu_t, ymm) == offsetof(ExecutionRegisters, vectors) + 16 * 16, "YMM view");
_Static_assert(offsetof(x64emu_t, segs_offs[_GS]) == offsetof(x64emu_t, segs_offs[_FS]) + 8, "FS/GS view");

typedef ExecutionEvent (*xta64_entry)(const ExecutionStateView* state);

// 一次 Run 的执行状态；嵌套的 Run（回调、x64 信号处理器）各有一份，经 outer 连成本线程的栈。
typedef struct xta64_run {
    x64emu_t* emu;
    ExecutionStateView view;
    ExecutionFloatingPoint floating;
    // 非 0 时 floating 比 emu 的 x87/MMX/MXCSR 新：从调用 enter 前一直到导出完成。
    volatile sig_atomic_t floating_live;
    struct xta64_run* outer;
} xta64_run_t;

extern __thread xta64_run_t* xta64_current_run;
extern ExecutionBridgeCache xta64_bridge_cache;

// 首次调用时打开 /dev/shim 并映射执行映像，返回 enter；之后进程内（含 fork 的子进程）不变。
xta64_entry xta64_execution(void);
void xta64_note_bridge(x64emu_t* emu);

#endif
