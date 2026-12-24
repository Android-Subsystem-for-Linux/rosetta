// 只对 Box64 的 libtools/signals.c 与 libtools/signal32.c 强制包含。函数式宏只改名
// 三个处理器的定义；取地址的用法（sa_sigaction 赋值、MY_SIGHANDLER 与 rt_sigaction 的
// syscall 封装）不展开，仍指向 Rust 导出的同名包装，所以每个安装路径都先同步浮点与段状态。
// 先于系统头文件生效，必须与 signals.c / signal32.c 首行的特性宏一致。
#define _GNU_SOURCE
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>

void my_box64signalhandler(int32_t, siginfo_t*, void*);
void my_sigactionhandler(int32_t, siginfo_t*, void*);
void my32_sigactionhandler(int32_t, siginfo_t*, void*);
void xta64_before_siglongjmp(const void*);

static inline __attribute__((noreturn)) void xta64_siglongjmp(sigjmp_buf env, int val) {
  xta64_before_siglongjmp((const void*)env);
  siglongjmp(env, val);
}

#define my_box64signalhandler(...) xta64_box64_signal_handler(__VA_ARGS__)
#define my_sigactionhandler(...) xta64_x64_signal_handler(__VA_ARGS__)
#define my32_sigactionhandler(...) xta64_x86_signal_handler(__VA_ARGS__)
#define siglongjmp(env, val) xta64_siglongjmp((env), (val))
