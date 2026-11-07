#ifndef XTA64_FLOATING_H
#define XTA64_FLOATING_H

// x87/MMX 与 MXCSR 在 Box64 表示与公开状态之间的转换，每次进入与返回各执行一次。不用
// x87 的程序栈始终为空，只搬控制字与 MMX 槽；这条路径内联进执行循环，不经函数调用——
// 它们本身也由 shim 翻译执行，每次调用与返回都要查跳转表。
#include <string.h>
#include "runtime.h"

#define XTA64_TAGS_ALL_EMPTY 0xffff

void xta64_floating_import_stack(const x64emu_t* emu, ExecutionFloatingPoint* floating);
void xta64_floating_export_stack(x64emu_t* emu, const ExecutionFloatingPoint* floating);

static inline void xta64_floating_import(const x64emu_t* emu, ExecutionFloatingPoint* floating)
{
    unsigned top = emu->top & 7;
    uint16_t tags = (uint16_t)emu->fpu_tags;
    uint64_t status = (emu->sw.x16 & ~0x3800u) | (top << 11);
    // Box64 不保存 FOP、FIP/FDP 与选择子，它们保留上一次返回时的值。
    floating->status = (floating->status & 0xffff000000000000ULL) | emu->cw.x16 | (status << 16)
                       | ((uint64_t)tags << 32);
    floating->mxcsr = emu->mxcsr.x32;
    if (tags != XTA64_TAGS_ALL_EMPTY) {
        xta64_floating_import_stack(emu, floating);
        return;
    }
    for (unsigned index = 0; index < 8; ++index) {
        uint64_t value[2] = {emu->mmx[index].q, 0};
        memcpy(floating->values[index], value, 16);
    }
}

static inline void xta64_floating_export(x64emu_t* emu, const ExecutionFloatingPoint* floating)
{
    uint16_t tags = (uint16_t)(floating->status >> 32);
    emu->top = (floating->status >> 27) & 7;
    emu->cw.x16 = (uint16_t)floating->status;
    emu->sw.x16 = (uint16_t)(floating->status >> 16);
    emu->fpu_tags = tags;
    emu->mxcsr.x32 = floating->mxcsr;
    if (tags != XTA64_TAGS_ALL_EMPTY) {
        xta64_floating_export_stack(emu, floating);
        return;
    }
    emu->fpu_stack = 0;
    for (unsigned index = 0; index < 8; ++index) {
        memcpy(&emu->mmx[index].q, floating->values[index], 8);
        emu->fpu_ld[index].uref = 0;
    }
}

#endif
