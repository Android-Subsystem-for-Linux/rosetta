# Android worker 内的原生 seccomp 路线

## 已验证的边界

Android 8.0 的 [bionic 应用白名单](https://android.googlesource.com/platform/bionic/+/android-8.0.0_r4/libc/SECCOMP_WHITELIST.TXT)包含 `seccomp` 系统调用。Linux 的 [seccomp 规则](https://man7.org/linux/man-pages/man2/seccomp.2.html)允许在已有过滤器上叠加线程过滤器；`SECCOMP_RET_TRAP` 阻止 syscall 并向触发线程发送 `SIGSYS`。

2026-09-25 在 arm64、API 36 模拟器的真实前台 Service 进程中，以应用 UID 安装一个只作用于原生测试线程的过滤器，结果如下：

- `PR_SET_NO_NEW_PRIVS` 成功；`seccomp(SECCOMP_SET_MODE_FILTER, flags=0)` 返回 0。另一原生线程调用 `getpid` 得到真实 PID，且没有额外 SIGSYS。
- 测试线程的 `getpid` 与原有应用策略也会限制的 `bpf` 均被新过滤器截获；`si_code=SYS_SECCOMP`、`si_arch=AUDIT_ARCH_AARCH64`、自定义过滤器标记与 syscall 编号正确。处理器改写 x0 后，两条指令都从原调用点后续跑，内核未执行 syscall。
- guest SP 位于可写页起点、下方为保护页时，SIGSYS 处理器运行在独立 altstack，写回 x0 后仍能续跑。这消除了 Gum 回调序言在此边界需要 guest 栈的特定问题。
- 此设备的 arm64 `si_call_addr` 与信号帧 PC 都指向 `svc` 后一条指令，`si_call_addr-4` 为 `svc` 编码。接线不能未经验证地套用其他架构的 PC 假设。
- 安装前进程已有非空 SIGSYS 处理器。原版 systrap 的 `sysmsgSigactions` 会覆盖 SIGSYS、SIGBUS、SIGFPE、SIGILL、SIGCHLD、SIGTRAP 和 SIGSEGV；在 ART/Go 进程中必须对非客体线程和非客体事件保留原处理链。

探针源码位于忽略的 `.tools/seccompprobe`；最后一次运行输出含 `isolated=true`、`tp_untrapped=true`、`traps=3`、`valid=true`。该结果证明**syscall 拦截接缝可行**，尚未证明完整 systrap 平台可用。尚无 API 26 实机验证，不能把 API 36 模拟器结果直接推广到所有设备。

## 尚未满足的架构要求

seccomp 只检查系统调用。客体 `MRS/MSR TPIDR_EL0` 不发起 syscall；同一 Service 中的探针直接读写原值，过滤器没有收到事件。bionic [使用 TPIDR_EL0 作为线程指针](https://android.googlesource.com/platform/bionic/+/54a7494/libc/arch-aarch64/bionic/__set_tls.c)。因此纯 seccomp 无法满足当前要求：硬件 TPIDR_EL0 永远属于 bionic，guest 的读写必须虚拟化。保留该要求时，需要另行证明对这些指令的完整虚拟化，包括动态代码、自修改代码、只读共享映射与信号中断；不能仅扫描一次 ELF 后宣布完成。

原版 systrap 的独立 stub 进程有独立地址空间和信号处理器；Android Service worker 自带 ART、Go、bionic 和继承的应用过滤器。适配还需要验证固定地址 stub 映射、受过滤线程仅运行可信 stub 代码、信号处理链、异步中断、worker 退出后的共享页清理，以及低地址 ELF 与 ART 映射的冲突。与 Stalker 相比，SIGSYS 可以直接提供原始 guest 现场，但这些宿主差异并不会自动消失。

目前只完成方向验证，未备份或重置 main，也未宣布放弃 Gum。下一步取决于 TPIDR_EL0 的既有约束是否维持。
