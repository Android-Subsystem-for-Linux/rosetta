// Box64 信号处理器的包装。shim 交付信号前已写回公开状态，GPR 与段基址就在 x64emu_t；
// x87/MMX/MXCSR 可能还只在公开状态里（xta64_run_t.floating_live），Box64 的处理器读写
// emu 之前先导出。导出只读公开状态、只写 emu，被另一个信号打断后重做得到同样结果。
#include "floating.h"

void xta64_box64_signal_handler(int32_t signal, siginfo_t* info, void* context);
void xta64_x64_signal_handler(int32_t signal, siginfo_t* info, void* context);

static void synchronize(void)
{
    xta64_run_t* run = xta64_current_run;
    if (run && run->floating_live)
        xta64_floating_export(run->emu, &run->floating);
}

void my_box64signalhandler(int32_t signal, siginfo_t* info, void* context)
{
    synchronize();
    xta64_box64_signal_handler(signal, info, context);
}

void my_sigactionhandler(int32_t signal, siginfo_t* info, void* context)
{
    synchronize();
    xta64_x64_signal_handler(signal, info, context);
}
